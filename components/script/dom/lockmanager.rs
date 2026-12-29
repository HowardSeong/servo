/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! <https://w3c.github.io/web-locks/>
mod queue;

use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::codegen::Bindings::AbortSignalBinding::AbortSignalMethods;
use crate::dom::bindings::codegen::Bindings::LockManagerBinding::{
    LockGrantedCallback, LockManagerMethods, LockMode, LockOptions,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::{BorrowedDOMString, DOMString};
use crate::dom::globalscope::GlobalScope;
use crate::dom::lock::Lock;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use queue::Decision;
use script_bindings::callback::{ExceptionHandling, RootedCallback, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::domstring::TracedDOMString;
use script_bindings::inheritance::Castable;
use script_bindings::js::JS_IsExceptionPending;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(JSTraceable, MallocSizeOf)]
struct Request {
    id: u64,
    name: TracedDOMString,
    mode: LockMode,
    callback: Option<TracedCallback<LockGrantedCallback>>,
    signal: Option<Dom<AbortSignal>>,
    promise: TracedPromise,
    holding: Option<TracedPromise>,
}

#[dom_struct]
pub(crate) struct LockManager {
    reflector_: Reflector,
    client: String,
    closed: Cell<bool>,
    requests: DomRefCell<Vec<Request>>,
}

#[derive(JSTraceable, MallocSizeOf)]
struct Settlement {
    manager: Dom<LockManager>,
    id: u64,
    rejected: bool,
}

impl Callback for Settlement {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        if let Some(promise) = self.manager.finish(cx, self.id) {
            if self.rejected {
                promise.reject(cx, value);
            } else {
                promise.resolve(cx, value);
            }
        }
    }
}

impl LockManager {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                client: Uuid::new_v4().to_string(),
                closed: Cell::new(false),
                requests: Default::default(),
            }),
            global,
        )
    }

    fn storage_key(&self) -> Result<servo_url::ImmutableOrigin, Error> {
        let global = self.global();
        if self.closed.get()
            || global
                .downcast::<Window>()
                .is_some_and(|window| !window.Document().is_fully_active())
        {
            return Err(Error::InvalidState(None));
        }
        global.obtain_storage_key().ok_or(Error::Security(None))
    }

    pub(crate) fn close(&self) {
        self.closed.set(true);
        self.release_all();
    }

    pub(crate) fn release_all(&self) {
        queue::remove_matching(|entry| entry.client == self.client);
        for request in self.requests.borrow_mut().drain(..) {
            if let Some(signal) = request.signal {
                signal.remove(
                    |algo| matches!(algo, AbortAlgorithm::Lock(_, id) if *id == request.id),
                );
            }
        }
    }

    fn finish(&self, cx: &JSContext, id: u64) -> Option<RootedPromise> {
        let mut requests = self.requests.borrow_mut();
        let index = requests.iter().position(|entry| entry.id == id)?;
        let promise = requests[index].promise.root(cx);
        requests.swap_remove(index);
        drop(requests);
        queue::remove_matching(|entry| entry.id == id);
        Some(promise)
    }

    pub(crate) fn abort(&self, cx: &mut JSContext, id: u64, reason: HandleValue) {
        if let Some(promise) = self.finish(cx, id) {
            promise.reject(cx, reason);
        }
    }

    fn deliver(&self, cx: &mut JSContext, id: u64, decision: Decision) {
        if matches!(decision, Decision::Revoked) {
            if let Some(promise) = self.finish(cx, id) {
                promise.reject_error(cx, Error::Abort(None));
            }
            return;
        }
        let (callback, name, mode) = {
            let mut requests = self.requests.borrow_mut();
            let Some(entry) = requests.iter_mut().find(|entry| entry.id == id) else {
                return;
            };
            if let Some(signal) = entry.signal.take() {
                signal.remove(|algo| matches!(algo, AbortAlgorithm::Lock(_, key) if *key == id));
            }
            let Some(callback) = entry.callback.take() else {
                return;
            };
            let callback = callback.root(cx);
            (callback, entry.name.clone().root(), entry.mode)
        };
        let global = self.global();
        let mut realm = crate::realms::enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        let lock = matches!(decision, Decision::Grant).then(|| Lock::new(cx, &global, name, mode));
        match callback.Call__(cx, lock.as_deref(), ExceptionHandling::Rethrow) {
            Ok(result) => {
                if let Some(entry) = self
                    .requests
                    .borrow_mut()
                    .iter_mut()
                    .find(|entry| entry.id == id)
                {
                    entry.holding = Some(result.to_traced());
                }
                let settle = |rejected| {
                    Box::new(Settlement {
                        manager: Dom::from_ref(self),
                        id,
                        rejected,
                    })
                };
                let handler =
                    PromiseNativeHandler::new(cx, &global, Some(settle(false)), Some(settle(true)));
                result.append_native_handler(cx, &handler);
            },
            Err(error) => {
                if let Some(promise) = self.finish(cx, id) {
                    // Terminating a worker interrupts JS without throwing. The
                    // request must release its lock, but there is no exception
                    // to convert into a rejection in the closing realm.
                    if matches!(error, Error::JSFailed) &&
                        !global.can_continue_running() &&
                        !JS_IsExceptionPending(cx)
                    {
                        return;
                    }
                    promise.reject_error(cx, error);
                }
            },
        }
    }
}

impl LockManagerMethods<crate::DomTypeHolder> for LockManager {
    fn Request(
        &self,
        cx: &mut CurrentRealm,
        name: BorrowedDOMString<'_>,
        callback: RootedCallback<LockGrantedCallback>,
    ) -> RootedPromise {
        self.Request_(cx, name, &LockOptions::default(), callback)
    }

    fn Request_(
        &self,
        cx: &mut CurrentRealm,
        name: BorrowedDOMString<'_>,
        options: &LockOptions,
        callback: RootedCallback<LockGrantedCallback>,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let origin = match self.storage_key() {
            Ok(origin) => origin,
            Err(error) => {
                promise.reject_error(cx, error);
                return promise;
            },
        };
        let key = name.to_code_units(cx);
        if key.first() == Some(&u16::from(b'-'))
            || (options.steal && (options.ifAvailable || options.mode == LockMode::Shared))
            || (options.signal.is_some() && (options.steal || options.ifAvailable))
        {
            promise.reject_error(cx, Error::NotSupported(None));
            return promise;
        }
        let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        if let Some(signal) = &options.signal {
            if signal.aborted() {
                rooted!(&in(cx) let mut reason = js::jsval::UndefinedValue());
                signal.Reason(reason.handle_mut());
                promise.reject(cx, reason.handle());
                return promise;
            }
            signal.add(&AbortAlgorithm::Lock(Dom::from_ref(self), id));
        }
        self.requests.borrow_mut().push(Request {
            id,
            name: DOMString::from_code_units(&key).traced(),
            mode: options.mode,
            signal: options.signal.clone(),
            callback: Some(callback.to_traced()),
            promise: promise.to_traced(),
            holding: None,
        });
        let manager = Trusted::new(self);
        let source = self
            .global()
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let entry = queue::Entry {
            id,
            client: self.client.clone(),
            mode: options.mode,
            notify: Box::new(move |decision| {
                let manager = manager.clone();
                source.queue(task!(web_lock_notification: move |cx| {
                    manager.root().deliver(cx, id, decision);
                }));
            }),
        };
        queue::request(origin, key, entry, options.ifAvailable, options.steal);
        promise
    }

    fn Query(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        match self.storage_key() {
            Ok(origin) => promise.resolve_native(cx, &queue::snapshot(&origin)),
            Err(error) => promise.reject_error(cx, error),
        }
        promise
    }
}
