/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::abortsignal::AbortSignal;
use crate::dom::bindings::codegen::Bindings::SchedulerBinding::TaskPriority;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

/// Captured at reaction registration, independently of the task settling the promise.
#[dom_struct]
pub(crate) struct SchedulingState {
    reflector: Reflector,
    priority: Option<TaskPriority>,
    signal: Option<Dom<AbortSignal>>,
}
impl SchedulingState {
    pub(crate) fn priority(&self) -> Option<TaskPriority> {
        self.priority
    }
    pub(crate) fn signal(&self) -> Option<&AbortSignal> {
        self.signal.as_deref()
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        priority: Option<TaskPriority>,
        signal: Option<&AbortSignal>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                priority,
                signal: signal.map(Dom::from_ref),
            }),
            global,
        )
    }
}
impl GlobalScope {
    pub(crate) fn with_scheduling_state<T>(
        &self,
        state: Option<&SchedulingState>,
        run: impl FnOnce() -> T,
    ) -> T {
        let previous = self.scheduling_state().get();
        self.scheduling_state().set(state);
        let result = run();
        self.scheduling_state().set(previous.as_deref());
        result
    }
}
