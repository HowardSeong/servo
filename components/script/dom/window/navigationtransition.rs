/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::NavigationCurrentEntryChangeEventBinding::NavigationType;
use crate::dom::bindings::codegen::Bindings::NavigationTransitionBinding::NavigationTransitionMethods;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::types::{NavigationDestination, NavigationHistoryEntry, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

#[dom_struct]
pub(crate) struct NavigationTransition {
    reflector: Reflector,
    from: Dom<NavigationHistoryEntry>,
    to: Dom<NavigationDestination>,
    kind: NavigationType,
    committed: TracedPromise,
    finished: TracedPromise,
}

impl NavigationTransition {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        from: &NavigationHistoryEntry,
        to: &NavigationDestination,
        kind: NavigationType,
    ) -> DomRoot<Self> {
        let committed = Promise::new(cx, window.as_global_scope());
        let finished = Promise::new(cx, window.as_global_scope());
        committed.set_promise_is_handled(cx);
        finished.set_promise_is_handled(cx);
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                from: Dom::from_ref(from),
                to: Dom::from_ref(to),
                kind,
                committed: committed.to_traced(),
                finished: finished.to_traced(),
            }),
            window,
        )
    }
}

impl NavigationTransitionMethods<crate::DomTypeHolder> for NavigationTransition {
    fn NavigationType(&self) -> NavigationType {
        self.kind
    }
    fn From(&self) -> DomRoot<NavigationHistoryEntry> {
        DomRoot::from_ref(&self.from)
    }
    fn To(&self) -> DomRoot<NavigationDestination> {
        DomRoot::from_ref(&self.to)
    }
    fn Committed(&self, cx: &mut JSContext) -> RootedPromise {
        self.committed.root(cx)
    }
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        self.finished.root(cx)
    }
}
