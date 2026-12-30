/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::time::{Duration, Instant};

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::IdleDeadlineBinding::IdleDeadlineMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;

/// <https://w3c.github.io/requestidlecallback/#idledeadline-interface>
#[dom_struct]
pub(crate) struct IdleDeadline {
    reflector_: Reflector,
    #[ignore_malloc_size_of = "Monotonic timestamp"]
    deadline: Cell<Option<Instant>>,
}

impl IdleDeadline {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        deadline: Option<Instant>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                deadline: Cell::new(deadline),
            }),
            global,
        )
    }
}

impl IdleDeadlineMethods<crate::DomTypeHolder> for IdleDeadline {
    fn DidTimeout(&self) -> bool {
        self.deadline.get().is_none()
    }

    fn TimeRemaining(&self) -> Finite<f64> {
        let remaining = self.deadline.get().map_or(Duration::ZERO, |end| {
            // A callback may have scheduled a new timer or an animation since
            // the idle period began. Remaining time must never increase.
            let end = crate::event_loop::script_thread::with_script_thread(|thread| {
                Some(thread.idle_deadline(end))
            })
            .unwrap_or(end);
            self.deadline.set(Some(end));
            end.saturating_duration_since(Instant::now())
        });
        Finite::wrap(remaining.as_millis() as f64)
    }
}
