/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::abortsignal::AbortSignal;
use crate::dom::bindings::codegen::Bindings::SchedulerBinding::TaskPriority;
use crate::dom::bindings::codegen::Bindings::TaskSignalBinding::{
    TaskSignalAnyInit, TaskSignalMethods,
};
use crate::dom::bindings::codegen::UnionTypes::TaskPriorityOrTaskSignal;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::event::Event;
use crate::dom::globalscope::GlobalScope;
use crate::dom::taskprioritychangeevent::TaskPriorityChangeEvent;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_weak_referenceable_dom_object_with_proto;
use script_bindings::weakref::WeakRef;
use std::cell::Cell;
use std::rc::Rc;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct TaskSignal {
    signal: AbortSignal,
    priority: Cell<TaskPriority>,
    changing: Cell<bool>,
    priority_source: crate::dom::bindings::root::MutNullableDom<TaskSignal>,
    #[no_trace]
    dependents: DomRefCell<indexmap::IndexSet<WeakRef<TaskSignal>>>,
}

impl TaskSignal {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        priority: TaskPriority,
    ) -> DomRoot<Self> {
        reflect_weak_referenceable_dom_object_with_proto(
            cx,
            Rc::new(Self {
                signal: AbortSignal::new_inherited(),
                priority: Cell::new(priority),
                changing: Cell::new(false),
                priority_source: Default::default(),
                dependents: Default::default(),
            }),
            global,
            None,
        )
    }

    pub(crate) fn change_priority(
        &self,
        cx: &mut JSContext,
        priority: TaskPriority,
    ) -> ErrorResult {
        if self.changing.get() {
            return Err(Error::NotAllowed(None));
        }
        let previous = self.priority.replace(priority);
        if previous == priority {
            return Ok(());
        }
        self.changing.set(true);
        let event = TaskPriorityChangeEvent::new(cx, &self.global(), None, previous);
        event
            .upcast::<Event>()
            .init_event(Atom::from("prioritychange"), false, false);
        event.upcast::<Event>().fire(cx, self.upcast());
        self.dependents.borrow_mut().retain(|weak| weak.is_alive());
        let children: Vec<_> = self
            .dependents
            .borrow()
            .iter()
            .filter_map(|weak| weak.root())
            .collect();
        for child in children {
            let _ = child.change_priority(cx, priority);
        }
        self.changing.set(false);
        Ok(())
    }
}

impl TaskSignalMethods<crate::DomTypeHolder> for TaskSignal {
    fn Priority(&self) -> TaskPriority {
        self.priority.get()
    }
    fn Any(
        cx: &mut JSContext,
        global: &GlobalScope,
        signals: Vec<DomRoot<AbortSignal>>,
        init: &TaskSignalAnyInit,
    ) -> DomRoot<Self> {
        let result = match &init.priority {
            TaskPriorityOrTaskSignal::TaskPriority(priority) => Self::new(cx, global, *priority),
            TaskPriorityOrTaskSignal::TaskSignal(source) => {
                let result = Self::new(cx, global, source.Priority());
                // Link directly to the controller signal so propagation follows creation order.
                let root = source.priority_source.get();
                let source = root.as_deref().unwrap_or(source);
                result.priority_source.set(Some(source));
                source
                    .dependents
                    .borrow_mut()
                    .insert(WeakRef::new(&*result));
                result
            },
        };
        AbortSignal::initialize_dependent(cx, signals, global, DomRoot::from_ref(result.upcast()));
        result
    }
    event_handler!(prioritychange, GetOnprioritychange, SetOnprioritychange);
}
