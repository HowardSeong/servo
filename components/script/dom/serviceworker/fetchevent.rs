/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use http::StatusCode;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use net_traits::{CustomResponse, CustomResponseRequest, WorkerBodyCommand, WorkerResponse};
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_base::generic_channel::GenericCallback;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::ExtendableEventMethods;
use crate::dom::bindings::codegen::Bindings::FetchEventBinding::{
    FetchEventInit, FetchEventMethods,
};
use crate::dom::bindings::codegen::Bindings::ResponseBinding::{ResponseMethods, ResponseType};
use crate::dom::bindings::conversions::{ConversionResult, FromJSValConvertible};
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::extendableevent::ExtendableEvent;
use crate::dom::fetch::request::Request;
use crate::dom::fetch::response::Response;
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;
use crate::dom::{Promise, TracedPromise};
use script_bindings::cell::DomRefCell;

type FetchResult = Result<Option<WorkerResponse>, ()>;

#[derive(Clone, MallocSizeOf)]
struct Reply {
    channel: GenericCallback<FetchResult>,
    complete: crate::dom::serviceworkerglobalscope::ResponseCompletion,
}

impl Reply {
    fn send(&self, result: FetchResult) {
        let _ = self.channel.send(result);
        self.complete.finish();
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct FetchRejected(#[no_trace] Reply);

impl Callback for FetchRejected {
    fn callback(&self, _: &mut CurrentRealm, _: HandleValue) {
        self.0.send(Err(()));
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct FetchFulfilled(#[no_trace] Reply);

impl Callback for FetchFulfilled {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let Ok(ConversionResult::Success(response)) =
            DomRoot::<Response>::from_jsval(cx, value, ())
        else {
            self.0.send(Err(()));
            return;
        };
        if response.Type() == ResponseType::Opaque {
            match response.for_cache(cx) {
                Ok((snapshot, None, Some(body))) => {
                    self.0.send(Ok(Some(WorkerResponse::Opaque(
                        Box::new(snapshot.to_actual()),
                        body,
                    ))));
                },
                _ => self.0.send(Err(())),
            }
            return;
        }
        let wrap = if response.Type() == ResponseType::Cors {
            WorkerResponse::Cors
        } else {
            WorkerResponse::Basic
        };
        if response.BodyUsed()
            || !matches!(
                response.Type(),
                ResponseType::Basic | ResponseType::Default | ResponseType::Cors
            )
        {
            self.0.send(Err(()));
            return;
        }
        let Ok(status) = StatusCode::from_u16(response.Status()) else {
            self.0.send(Err(()));
            return;
        };
        let mut headers = response.Headers(cx).get_headers_list();
        headers.remove("set-cookie");
        headers.remove("set-cookie2");
        let raw_status =
            net_traits::http_status::HttpStatus::new(status, response.StatusText().into());
        let metadata = CustomResponse::new(headers, raw_status, vec![]);
        let Some(stream) = response.GetBody() else {
            self.0.send(Ok(Some(wrap(metadata, None))));
            return;
        };
        if stream.acquire_default_reader(cx).is_err() {
            self.0.send(Err(()));
            return;
        }
        let source = stream
            .global()
            .task_manager()
            .networking_task_source()
            .to_sendable();
        let target = Trusted::new(&*stream);
        let mut completion = Some(self.0.complete.clone());
        let Ok(commands) = GenericCallback::new(move |command| {
            let stream = target.clone();
            let close = if matches!(command, Ok(WorkerBodyCommand::Pull(_))) {
                None
            } else {
                completion.take()
            };
            source.queue(task!(pull_worker_response: move |cx| {
                let stream = stream.root();
                if let Ok(WorkerBodyCommand::Pull(reply)) = command {
                    stream.get_default_reader().read_byte_chunk(cx, reply);
                } else if let Some(completion) = close {
                    if stream.is_readable() {
                        let global = stream.global();
                        rooted!(&in(cx) let reason = js::jsval::UndefinedValue());
                        stream.cancel(cx, &global, reason.handle());
                    }
                    completion.finish();
                }
            }));
        }) else {
            self.0.send(Err(()));
            return;
        };
        // Keep this event alive until the network finishes consuming the body.
        if self
            .0
            .channel
            .send(Ok(Some(wrap(metadata, Some(commands)))))
            .is_err()
        {
            self.0.complete.finish();
        }
    }
}

/// <https://w3c.github.io/ServiceWorker/#fetch-event-section>
#[dom_struct]
pub(crate) struct FetchEvent {
    event: ExtendableEvent,
    request: Dom<Request>,
    client_id: DOMString,
    resulting_client_id: DOMString,
    response: DomRefCell<Option<TracedPromise>>,
}

impl FetchEvent {
    fn new(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        client_id: DOMString,
        resulting_client_id: DOMString,
        request: &Request,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: ExtendableEvent::new_inherited(),
                client_id,
                resulting_client_id,
                request: Dom::from_ref(request),
                response: DomRefCell::new(None),
            }),
            worker,
            proto,
        )
    }

    pub(crate) fn dispatch_request(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        message: CustomResponseRequest,
    ) {
        let mut realm = crate::realms::enter_auto_realm(cx, worker);
        let cx = &mut realm.current_realm();
        // The response body can outlive both dispatch and waitUntil promises.
        let reply = Reply {
            channel: message.response_chan,
            complete: worker.response_completion(),
        };
        let request = Request::from_immutable_request(cx, worker.upcast(), *message.request);
        if let Some(bytes) = message.body
            && request.attach_worker_body(cx, &bytes).is_err()
        {
            reply.send(Err(()));
            worker.lifecycle_settled(
                crate::dom::extendableevent::LifecycleEvent::Functional,
                true,
            );
            return;
        }
        let (client, resulting) = match message.client {
            net_traits::ServiceWorkerFetchClient::Existing(id) => {
                (id.to_string().into(), DOMString::new())
            },
            net_traits::ServiceWorkerFetchClient::Navigation { previous, reserved } => (
                previous.map(|id| id.to_string().into()).unwrap_or_default(),
                reserved.to_string().into(),
            ),
        };
        let event = Self::new(cx, worker, None, client, resulting, &request);
        let base = event.upcast::<Event>();
        base.init_event(Atom::from("fetch"), false, true);
        let fallback = base.fire(cx, worker.upcast());
        event
            .event
            .wait_for_extensions(crate::dom::extendableevent::LifecycleEvent::Functional);
        let Some(promise) = event
            .response
            .borrow()
            .as_ref()
            .map(|promise| promise.root(cx))
        else {
            reply.send(if fallback { Ok(None) } else { Err(()) });
            return;
        };
        let handler = PromiseNativeHandler::new(
            cx,
            worker.upcast(),
            Some(Box::new(FetchFulfilled(reply.clone()))),
            Some(Box::new(FetchRejected(reply))),
        );
        promise.append_native_handler(cx, &handler);
    }
}

impl FetchEventMethods<crate::DomTypeHolder> for FetchEvent {
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &FetchEventInit,
    ) -> DomRoot<Self> {
        let event = Self::new(
            cx,
            worker,
            proto,
            init.clientId.clone(),
            init.resultingClientId.clone(),
            &init.request,
        );
        event.upcast::<Event>().init_event(
            Atom::from(type_),
            init.parent.parent.bubbles,
            init.parent.parent.cancelable,
        );
        event
    }
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
    fn ClientId(&self) -> DOMString {
        self.client_id.clone()
    }
    fn ResultingClientId(&self) -> DOMString {
        self.resulting_client_id.clone()
    }
    fn Request(&self) -> DomRoot<Request> {
        self.request.as_rooted()
    }
    fn RespondWith(&self, cx: &mut JSContext, response: &Promise) -> ErrorResult {
        let base = self.upcast::<Event>();
        if !base.dispatching() || self.response.borrow().is_some() {
            return Err(Error::InvalidState(None));
        }
        base.StopImmediatePropagation();
        *self.response.borrow_mut() = Some(response.duplicate(cx).to_traced());
        Ok(())
    }
}
