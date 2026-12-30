/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::SchedulerBinding::TaskPriority;
use crate::dom::bindings::codegen::Bindings::TaskPriorityChangeEventBinding::{
    TaskPriorityChangeEventInit, TaskPriorityChangeEventMethods,
};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct TaskPriorityChangeEvent {
    event: Event,
    previous: TaskPriority,
}
impl TaskPriorityChangeEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        previous: TaskPriority,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                previous,
            }),
            global,
            proto,
        )
    }
}
impl TaskPriorityChangeEventMethods<crate::DomTypeHolder> for TaskPriorityChangeEvent {
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &TaskPriorityChangeEventInit,
    ) -> DomRoot<Self> {
        let event = Self::new(cx, global, proto, init.previousPriority);
        event.upcast::<Event>().init_event(
            Atom::from(name),
            init.parent.bubbles,
            init.parent.cancelable,
        );
        event.upcast::<Event>().set_composed(init.parent.composed);
        event
    }
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
    fn PreviousPriority(&self) -> TaskPriority {
        self.previous
    }
}
