/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGNumberBinding::SVGNumberMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct SVGNumber {
    reflector_: Reflector,
    value: Cell<f32>,
}
impl SVGNumber {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                value: Cell::new(0.0),
            }),
            global,
        )
    }
}

impl SVGNumberMethods<crate::DomTypeHolder> for SVGNumber {
    fn Value(&self) -> Finite<f32> {
        Finite::wrap(self.value.get())
    }
    fn SetValue(&self, value: Finite<f32>) {
        self.value.set(*value);
    }
}
