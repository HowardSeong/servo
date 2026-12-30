/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::NavigateEventBinding::{
    NavigateEventInit, NavigateEventMethods,
};
use crate::dom::bindings::codegen::Bindings::NavigateEventBinding::{
    NavigationInterceptHandler, NavigationInterceptOptions,
};
use crate::dom::bindings::codegen::Bindings::NavigationCurrentEntryChangeEventBinding::NavigationType;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::promise::RootedPromise;
use crate::dom::types::{AbortSignal, Element, Event, FormData, NavigationDestination, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::JSVal;
use js::rust::{HandleObject, HandleValue, MutableHandleValue};
use script_bindings::callback::{ExceptionHandling, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object_with_proto;
use std::cell::Cell;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct NavigateEvent {
    event: Event,
    destination: Dom<NavigationDestination>,
    kind: NavigationType,
    signal: Dom<AbortSignal>,
    user_initiated: bool,
    hash_change: bool,
    can_intercept: bool,
    intercepted: Cell<bool>,
    handlers: DomRefCell<Vec<TracedCallback<NavigationInterceptHandler>>>,
    visual: bool,
    form_data: Option<Dom<FormData>>,
    download: Option<DOMString>,
    source: Option<Dom<Element>>,
    #[ignore_malloc_size_of = "mozjs"]
    info: Heap<JSVal>,
}

impl NavigateEvent {
    pub(crate) fn intercepted(&self) -> bool {
        self.intercepted.get()
    }

    pub(crate) fn run_handlers(&self, cx: &mut JSContext) -> Fallible<Vec<RootedPromise>> {
        let handlers: Vec<_> = self
            .handlers
            .borrow_mut()
            .drain(..)
            .map(|handler| handler.root(cx))
            .collect();
        handlers
            .into_iter()
            .map(|handler| handler.Call__(cx, ExceptionHandling::Rethrow))
            .collect()
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        destination: &NavigationDestination,
        kind: NavigationType,
        hash_change: bool,
        can_intercept: bool,
        info: HandleValue,
    ) -> DomRoot<Self> {
        let signal = AbortSignal::new_with_proto(cx, window.as_global_scope(), None);
        let result = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                intercepted: Cell::new(false),
                handlers: DomRefCell::new(Vec::new()),
                destination: Dom::from_ref(destination),
                kind,
                signal: Dom::from_ref(&*signal),
                user_initiated: false,
                hash_change,
                can_intercept,
                visual: false,
                form_data: None,
                download: None,
                source: None,
                info: Heap::default(),
            }),
            window,
            None,
        );
        result.info.set(info.get());
        result.event.init_event(
            Atom::from("navigate"),
            false,
            kind != NavigationType::Traverse,
        );
        result
    }
}

impl NavigateEventMethods<crate::DomTypeHolder> for NavigateEvent {
    fn Intercept(&self, options: &NavigationInterceptOptions) -> ErrorResult {
        if !self.event.IsTrusted() {
            return Err(Error::Security(None));
        }
        if self.event.DefaultPrevented() {
            return Err(Error::InvalidState(None));
        }
        if !self.can_intercept {
            return Err(Error::Security(None));
        }
        if !self.event.dispatching() {
            return Err(Error::InvalidState(None));
        }
        self.intercepted.set(true);
        if let Some(handler) = &options.handler {
            self.handlers.borrow_mut().push(handler.clone());
        }
        Ok(())
    }
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &NavigateEventInit,
    ) -> Fallible<DomRoot<Self>> {
        let result = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                intercepted: Cell::new(false),
                handlers: DomRefCell::new(Vec::new()),
                destination: init.destination.clone(),
                kind: init.navigationType,
                signal: init.signal.clone(),
                user_initiated: init.userInitiated,
                hash_change: init.hashChange,
                can_intercept: init.canIntercept,
                visual: init.hasUAVisualTransition,
                form_data: init.formData.clone(),
                download: init.downloadRequest.clone(),
                source: init.sourceElement.clone(),
                info: Heap::default(),
            }),
            window,
            proto,
        );
        result.info.set(init.info.get());
        result.event.init_event(
            Atom::from(name),
            init.parent.bubbles,
            init.parent.cancelable,
        );
        result.event.set_composed(init.parent.composed);
        Ok(result)
    }
    fn NavigationType(&self) -> NavigationType {
        self.kind
    }
    fn Destination(&self) -> DomRoot<NavigationDestination> {
        DomRoot::from_ref(&self.destination)
    }
    fn Signal(&self) -> DomRoot<AbortSignal> {
        DomRoot::from_ref(&self.signal)
    }
    fn CanIntercept(&self) -> bool {
        self.can_intercept
    }
    fn UserInitiated(&self) -> bool {
        self.user_initiated
    }
    fn HashChange(&self) -> bool {
        self.hash_change
    }
    fn HasUAVisualTransition(&self) -> bool {
        self.visual
    }
    fn GetFormData(&self) -> Option<DomRoot<FormData>> {
        self.form_data.as_deref().map(DomRoot::from_ref)
    }
    fn GetSourceElement(&self) -> Option<DomRoot<Element>> {
        self.source.as_deref().map(DomRoot::from_ref)
    }
    fn GetDownloadRequest(&self) -> Option<DOMString> {
        self.download.clone()
    }
    fn Info(&self, mut value: MutableHandleValue) {
        value.set(self.info.get());
    }
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
