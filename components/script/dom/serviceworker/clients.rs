/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel::GenericCallback;

use crate::dom::bindings::codegen::Bindings::ClientsBinding::{
    ClientQueryOptions, ClientType, ClientsMethods,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::TrustedPromise;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

#[dom_struct]
pub(crate) struct Clients {
    reflector_: Reflector,
}

impl Clients {
    fn query(
        &self,
        cx: &mut CurrentRealm,
        id: Option<String>,
        include_uncontrolled: bool,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let global = self.global();
        let worker = global.downcast::<ServiceWorkerGlobalScope>().unwrap();
        let source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let mut pending = Some(TrustedPromise::new(&promise));
        let mut id = id;
        let reply = GenericCallback::<Vec<servo_constellation_traits::ServiceWorkerClient>>::new(
            move |result| {
                let Some(pending) = pending.take() else {
                    return;
                };
                let id = id.take();
                source.queue(task!(finish_query: move |cx| {
                    let promise = pending.root(cx);
                    let global = promise.global();
                    let worker = global.downcast::<ServiceWorkerGlobalScope>().unwrap();
                    let Ok(clients) = result else {
                        promise.reject_error(cx, Error::InvalidState(None));
                        return;
                    };
                    if let Some(id) = id {
                        if let Some(client) = clients.into_iter().find(|client| client.id == id) {
                            let object = worker.client_object(cx, client);
                            promise.resolve_native(cx, &object);
                        } else {
                            promise.resolve_native(cx, &());
                        }
                    } else {
                        let objects = clients.into_iter()
                            .map(|client| worker.client_object(cx, client))
                            .collect::<Vec<_>>();
                        promise.resolve_native(cx, &objects);
                    }
                }));
            },
        );
        if !reply.is_ok_and(|reply| worker.query_clients(include_uncontrolled, reply)) {
            promise.reject_error(cx, Error::InvalidState(None));
        }
        promise
    }

    pub(crate) fn new(cx: &mut JSContext, worker: &ServiceWorkerGlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
            }),
            worker,
        )
    }
}

impl ClientsMethods<crate::DomTypeHolder> for Clients {
    fn Get(&self, cx: &mut CurrentRealm, id: script_bindings::str::DOMString) -> RootedPromise {
        self.query(cx, Some(id.to_string()), true)
    }

    fn MatchAll(&self, cx: &mut CurrentRealm, options: &ClientQueryOptions) -> RootedPromise {
        if !matches!(options.type_, ClientType::Window | ClientType::All) {
            let promise = Promise::new_in_realm(cx);
            promise.resolve_native(cx, &Vec::<DomRoot<crate::dom::client::Client>>::new());
            return promise;
        }
        self.query(cx, None, options.includeUncontrolled)
    }

    /// <https://w3c.github.io/ServiceWorker/#clients-claim>
    fn Claim(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let global = self.global();
        let worker = global.downcast::<ServiceWorkerGlobalScope>().unwrap();
        let source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let mut pending = Some(TrustedPromise::new(&promise));
        let reply = GenericCallback::new(move |result| {
            let Some(pending) = pending.take() else {
                return;
            };
            source.queue(task!(finish_claim: move |cx| {
                let promise = pending.root(cx);
                if matches!(result, Ok(true)) {
                    promise.resolve_native(cx, &());
                } else {
                    promise.reject_error(cx, Error::InvalidState(None));
                }
            }));
        });
        if !reply.is_ok_and(|reply| worker.claim_clients(reply)) {
            promise.reject_error(cx, Error::InvalidState(None));
        }
        promise
    }
}
