/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::abortsignal::{AbortAlgorithm, AbortSignal};
use crate::dom::bindings::codegen::Bindings::AbortSignalBinding::AbortSignalMethods;
use crate::dom::bindings::codegen::Bindings::SchedulerBinding::{
    SchedulerMethods, SchedulerPostTaskCallback, SchedulerPostTaskOptions, TaskPriority,
};
use crate::dom::bindings::codegen::Bindings::TaskSignalBinding::TaskSignalMethods;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::tasksignal::TaskSignal;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use script_bindings::callback::{ExceptionHandling, RootedCallback, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::inheritance::Castable;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

#[derive(JSTraceable, MallocSizeOf)]
struct ScheduledTask {
    id: u64,
    callback: Option<TracedCallback<SchedulerPostTaskCallback>>,
    promise: TracedPromise,
    priority: Option<TaskPriority>,
    signal: Option<Dom<AbortSignal>>,
    ready: bool,
}

impl ScheduledTask {
    fn order(&self) -> (u8, bool, u64) {
        let priority = self.priority.or_else(|| {
            self.signal
                .as_ref()?
                .downcast::<TaskSignal>()
                .map(|s| s.Priority())
        });
        let rank = match priority.unwrap_or(TaskPriority::User_visible) {
            TaskPriority::User_blocking => 0,
            TaskPriority::User_visible => 1,
            TaskPriority::Background => 2,
        };
        (rank, self.callback.is_some(), self.id)
    }
}

/// <https://wicg.github.io/scheduling-apis/>
#[dom_struct]
pub(crate) struct Scheduler {
    reflector_: Reflector,
    tasks: DomRefCell<Vec<ScheduledTask>>,
    next_id: Cell<u64>,
    queued: Cell<bool>,
}

impl Scheduler {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                tasks: Default::default(),
                next_id: Cell::new(0),
                queued: Cell::new(false),
            }),
            global,
        )
    }

    fn enqueue(
        &self,
        cx: &mut CurrentRealm,
        callback: Option<RootedCallback<SchedulerPostTaskCallback>>,
        signal: Option<&AbortSignal>,
        priority: Option<TaskPriority>,
        delay: u64,
    ) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        if self
            .global()
            .downcast::<crate::dom::window::Window>()
            .is_some_and(|window| !window.is_alive() || window.undiscarded_window_proxy().is_none())
        {
            promise.reject_error(cx, crate::dom::bindings::error::Error::NotSupported(None));
            return promise;
        }
        let id = self.next_id.get();
        self.next_id.set(id.wrapping_add(1));
        if let Some(signal) = signal {
            if signal.aborted() {
                rooted!(&in(cx) let mut reason = js::jsval::UndefinedValue());
                signal.Reason(reason.handle_mut());
                promise.reject(cx, reason.handle());
                return promise;
            }
            signal.add(&AbortAlgorithm::ScheduledTask(Dom::from_ref(self), id));
        }
        self.tasks.borrow_mut().push(ScheduledTask {
            id,
            callback: callback.map(|cb| cb.to_traced()),
            promise: promise.to_traced(),
            priority,
            signal: signal.map(Dom::from_ref),
            ready: delay == 0,
        });
        if delay == 0 {
            self.queue_next();
        } else {
            self.global().run_steps_after_a_timeout(
                DOMString::from("scheduler.postTask"),
                delay.min(i32::MAX as u64) as i64,
                move |_, global| {
                    if let Some(scheduler) = global.task_scheduler().get() {
                        if let Some(task) =
                            scheduler.tasks.borrow_mut().iter_mut().find(|t| t.id == id)
                        {
                            task.ready = true;
                        }
                        scheduler.queue_next();
                    }
                },
            );
        }
        promise
    }

    pub(crate) fn has_foreground_continuation(&self) -> bool {
        self.tasks
            .borrow()
            .iter()
            .any(|task| task.ready && task.callback.is_none() && task.order().0 < 2)
    }

    pub(crate) fn abort(&self, cx: &mut JSContext, id: u64, reason: HandleValue) {
        let promise = {
            let mut tasks = self.tasks.borrow_mut();
            let Some(index) = tasks.iter().position(|task| task.id == id) else {
                return;
            };
            tasks.remove(index).promise.root(cx)
        };
        promise.reject(cx, reason);
    }

    fn queue_next(&self) {
        if self.queued.get() || !self.tasks.borrow().iter().any(|task| task.ready) {
            return;
        }
        self.queued.set(true);
        let scheduler = Trusted::new(self);
        self.global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(run_scheduled_task: move |cx| {
                scheduler.root().run_next(cx);
            }));
    }

    fn run_next(&self, cx: &mut JSContext) {
        self.queued.set(false);
        let (callback, promise, priority, signal) = {
            let mut tasks = self.tasks.borrow_mut();
            let Some((index, _)) = tasks
                .iter()
                .enumerate()
                .filter(|(_, task)| task.ready)
                .min_by_key(|(_, task)| task.order())
            else {
                return;
            };
            let task = tasks.remove(index);
            if let Some(signal) = &task.signal {
                signal.remove(|algorithm| matches!(algorithm, AbortAlgorithm::ScheduledTask(owner, id) if *id == task.id && &**owner == self));
            }
            (
                task.callback.map(|cb| cb.root(cx)),
                task.promise.root(cx),
                task.priority,
                task.signal.as_deref().map(DomRoot::from_ref),
            )
        };
        let global = self.global();
        let state = crate::dom::schedulingstate::SchedulingState::new(
            cx,
            &global,
            priority,
            signal.as_deref(),
        );
        global.with_scheduling_state(Some(&state), || {
            let mut realm = crate::realms::enter_auto_realm(cx, &*global);
            let cx = &mut realm.current_realm();
            if let Some(callback) = callback {
                rooted!(&in(cx) let mut result: js::jsval::JSVal);
                match callback.Call__(cx, result.handle_mut(), ExceptionHandling::Rethrow) {
                    Ok(_) if signal.as_ref().is_some_and(|signal| signal.aborted()) => {
                        rooted!(&in(cx) let mut reason = js::jsval::UndefinedValue());
                        signal.as_ref().unwrap().Reason(reason.handle_mut());
                        promise.reject(cx, reason.handle());
                    },
                    Ok(_) => promise.resolve(cx, result.handle()),
                    Err(error) => {
                        if global.can_continue_running()
                            || script_bindings::js::JS_IsExceptionPending(cx)
                        {
                            promise.reject_error(cx, error);
                        }
                    },
                }
            } else {
                promise.resolve_native(cx, &());
            }
            global.perform_a_microtask_checkpoint(cx);
        });
        self.queue_next();
    }
}

impl SchedulerMethods<crate::DomTypeHolder> for Scheduler {
    fn PostTask(
        &self,
        cx: &mut CurrentRealm,
        callback: RootedCallback<SchedulerPostTaskCallback>,
        options: &SchedulerPostTaskOptions,
    ) -> RootedPromise {
        self.enqueue(
            cx,
            Some(callback),
            options.signal.as_deref(),
            options.priority,
            options.delay,
        )
    }
    fn Yield(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let state = self.global().scheduling_state().get();
        self.enqueue(
            cx,
            None,
            state.as_ref().and_then(|state| state.signal()),
            state.as_ref().and_then(|state| state.priority()),
            0,
        )
    }
}
