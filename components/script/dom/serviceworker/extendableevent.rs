/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue};
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

use crate::dom::Promise;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::ExtendableEventBinding::{
    ExtendableEventInit, ExtendableEventMethods,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::serviceworkerglobalscope::ServiceWorkerGlobalScope;

#[derive(Clone, Copy, JSTraceable, MallocSizeOf)]
pub(crate) enum LifecycleEvent {
    Install,
    Activate,
    Functional,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct ExtensionSettled {
    event: Dom<ExtendableEvent>,
    rejected: bool,
}

impl Callback for ExtensionSettled {
    fn callback(&self, _: &mut CurrentRealm, _: HandleValue) {
        self.event.pending.set(self.event.pending.get() - 1);
        if self.rejected {
            self.event.failed.set(true);
        }
        self.event.finish_if_idle();
    }
}

// https://w3c.github.io/ServiceWorker/#extendable-event
#[dom_struct]
pub(crate) struct ExtendableEvent {
    event: Event,
    pending: Cell<usize>,
    failed: Cell<bool>,
    completion: Cell<Option<LifecycleEvent>>,
}

impl ExtendableEvent {
    pub(crate) fn wait_for_extensions(&self, event: LifecycleEvent) {
        self.completion.set(Some(event));
        self.finish_if_idle();
    }

    fn finish_if_idle(&self) {
        if self.pending.get() == 0
            && let Some(event) = self.completion.take()
            && let Some(worker) = self.global().downcast::<ServiceWorkerGlobalScope>()
        {
            worker.lifecycle_settled(event, self.failed.get());
        }
    }

    pub(crate) fn new_inherited() -> ExtendableEvent {
        ExtendableEvent {
            event: Event::new_inherited(),
            pending: Cell::new(0),
            failed: Cell::new(false),
            completion: Cell::new(None),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        Self::new_with_proto(cx, worker, None, type_, bubbles, cancelable)
    }

    fn new_with_proto(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: Atom,
        bubbles: bool,
        cancelable: bool,
    ) -> DomRoot<ExtendableEvent> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(ExtendableEvent::new_inherited()),
            worker,
            proto,
        );
        {
            let event = ev.upcast::<Event>();
            event.init_event(type_, bubbles, cancelable);
        }
        ev
    }
}

impl ExtendableEventMethods<crate::DomTypeHolder> for ExtendableEvent {
    /// <https://w3c.github.io/ServiceWorker/#dom-extendableevent-extendableevent>
    fn Constructor(
        cx: &mut JSContext,
        worker: &ServiceWorkerGlobalScope,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &ExtendableEventInit,
    ) -> Fallible<DomRoot<ExtendableEvent>> {
        Ok(ExtendableEvent::new_with_proto(
            cx,
            worker,
            proto,
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
        ))
    }

    /// <https://w3c.github.io/ServiceWorker/#wait-until-method>
    fn WaitUntil(&self, cx: &mut CurrentRealm, promise: &Promise) -> ErrorResult {
        if !self.event.IsTrusted() || (!self.event.dispatching() && self.pending.get() == 0) {
            return Err(Error::InvalidState(None));
        }
        self.pending.set(self.pending.get() + 1);
        let handler = PromiseNativeHandler::new(
            cx,
            &self.global(),
            Some(Box::new(ExtensionSettled {
                event: Dom::from_ref(self),
                rejected: false,
            })),
            Some(Box::new(ExtensionSettled {
                event: Dom::from_ref(self),
                rejected: true,
            })),
        );
        promise.append_native_handler(cx, &handler);
        Ok(())
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
