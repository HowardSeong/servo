/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::root::DomRoot;
use crate::dom::window::Window;
use crate::dom::worklet::{Worklet, WorkletPool};
use crate::dom::workletglobalscope::WorkletGlobalScopeType;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use std::rc::Rc;

#[dom_struct]
pub(crate) struct AudioWorklet {
    worklet: Worklet,
}

impl AudioWorklet {
    pub(crate) fn new(cx: &mut JSContext, window: &Window, rate: f32) -> DomRoot<Self> {
        let init = window.into();
        reflect_dom_object(
            cx,
            Box::new(Self {
                worklet: Worklet::new_inherited(
                    window,
                    WorkletGlobalScopeType::Audio(rate),
                    Box::new(move || Rc::new(WorkletPool::dedicated(init))),
                ),
            }),
            window,
        )
    }
}
