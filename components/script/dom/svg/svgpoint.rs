/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::DOMMatrixBinding::DOMMatrix2DInit;
use crate::dom::bindings::codegen::Bindings::SVGPointBinding::SVGPointMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::geometry::dommatrixreadonly::dommatrix2dinit_to_matrix;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use euclid::default::Point2D;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct SVGPoint {
    reflector_: Reflector,
    x: Cell<f32>,
    y: Cell<f32>,
}
impl SVGPoint {
    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                x: Cell::new(0.0),
                y: Cell::new(0.0),
            }),
            global,
        )
    }
}

impl SVGPointMethods<crate::DomTypeHolder> for SVGPoint {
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

    fn MatrixTransform(
        &self,
        cx: &mut JSContext,
        matrix: &DOMMatrix2DInit,
    ) -> Fallible<DomRoot<Self>> {
        let matrix = dommatrix2dinit_to_matrix(matrix)?;
        let mapped = matrix.transform_point(Point2D::new(self.x.get() as f64, self.y.get() as f64));
        let result = Self::new(cx, &self.global());
        result.SetX(Finite::new(mapped.x as f32).ok_or(Error::InvalidState(None))?);
        result.SetY(Finite::new(mapped.y as f32).ok_or(Error::InvalidState(None))?);
        Ok(result)
    }
}
