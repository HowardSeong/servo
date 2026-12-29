/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::SVGRectBinding::SVGRectMethods;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct SVGRect {
    reflector_: Reflector,
    x: Cell<f32>,
    y: Cell<f32>,
    width: Cell<f32>,
    height: Cell<f32>,
}
impl SVGRect {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                x: Cell::new(0.0),
                y: Cell::new(0.0),
                width: Cell::new(0.0),
                height: Cell::new(0.0),
            }),
            global,
        )
    }
}

impl SVGRectMethods<crate::DomTypeHolder> for SVGRect {
    fn X(&self) -> Finite<f32> {
        Finite::wrap(self.x.get())
    }
    fn SetX(&self, value: Finite<f32>) {
        self.x.set(*value);
    }

    fn Y(&self) -> Finite<f32> {
        Finite::wrap(self.y.get())
    }
    fn SetY(&self, value: Finite<f32>) {
        self.y.set(*value);
    }

    fn Width(&self) -> Finite<f32> {
        Finite::wrap(self.width.get())
    }
    fn SetWidth(&self, value: Finite<f32>) {
        self.width.set(*value);
    }

    fn Height(&self) -> Finite<f32> {
        Finite::wrap(self.height.get())
    }
    fn SetHeight(&self, value: Finite<f32>) {
        self.height.set(*value);
    }
}
