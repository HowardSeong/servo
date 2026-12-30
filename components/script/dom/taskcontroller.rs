/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::abortcontroller::AbortController;
use crate::dom::bindings::codegen::Bindings::SchedulerBinding::TaskPriority;
use crate::dom::bindings::codegen::Bindings::TaskControllerBinding::{
    TaskControllerInit, TaskControllerMethods,
};
use crate::dom::bindings::error::ErrorResult;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use crate::dom::tasksignal::TaskSignal;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;

#[dom_struct]
pub(crate) struct TaskController {
    controller: AbortController,
}

impl TaskControllerMethods<crate::DomTypeHolder> for TaskController {
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        init: &TaskControllerInit,
    ) -> DomRoot<Self> {
        let signal = TaskSignal::new(cx, global, init.priority);
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                controller: AbortController::new_inherited(signal.upcast()),
            }),
            global,
            proto,
        )
    }

    fn SetPriority(&self, cx: &mut JSContext, priority: TaskPriority) -> ErrorResult {
        self.controller
            .signal()
            .downcast::<TaskSignal>()
            .unwrap()
            .change_priority(cx, priority)
    }
}
