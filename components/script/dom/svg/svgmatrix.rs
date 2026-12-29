/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::DOMMatrixBinding::DOMMatrix2DInit;
use crate::dom::bindings::codegen::Bindings::SVGMatrixBinding::SVGMatrixMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::geometry::dommatrixreadonly::dommatrix2dinit_to_matrix;
use crate::dom::globalscope::GlobalScope;
use dom_struct::dom_struct;
use euclid::Angle;
use euclid::default::Transform2D;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct SVGMatrix {
    reflector_: Reflector,
    #[no_trace]
    #[ignore_malloc_size_of = "Inline matrix"]
    matrix: Cell<Transform2D<f64>>,
}

impl SVGMatrix {
    fn from_matrix(
        cx: &mut JSContext,
        global: &GlobalScope,
        matrix: Transform2D<f64>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                matrix: Cell::new(matrix),
            }),
            global,
        )
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        Self::from_matrix(cx, global, Transform2D::identity())
    }

    fn compose(&self, cx: &mut JSContext, other: Transform2D<f64>) -> DomRoot<Self> {
        // SVG post-multiplies, so the argument acts on a point first.
        Self::from_matrix(cx, &self.global(), other.then(&self.matrix.get()))
    }
}

impl SVGMatrixMethods<crate::DomTypeHolder> for SVGMatrix {
    fn A(&self) -> f64 {
        self.matrix.get().m11
    }
    fn SetA(&self, value: f64) {
        let mut matrix = self.matrix.get();
        matrix.m11 = value;
        self.matrix.set(matrix);
    }
    fn B(&self) -> f64 {
        self.matrix.get().m12
    }
    fn SetB(&self, value: f64) {
        let mut matrix = self.matrix.get();
        matrix.m12 = value;
        self.matrix.set(matrix);
    }
    fn C(&self) -> f64 {
        self.matrix.get().m21
    }
    fn SetC(&self, value: f64) {
        let mut matrix = self.matrix.get();
        matrix.m21 = value;
        self.matrix.set(matrix);
    }
    fn D(&self) -> f64 {
        self.matrix.get().m22
    }
    fn SetD(&self, value: f64) {
        let mut matrix = self.matrix.get();
        matrix.m22 = value;
        self.matrix.set(matrix);
    }
    fn E(&self) -> f64 {
        self.matrix.get().m31
    }
    fn SetE(&self, value: f64) {
        let mut matrix = self.matrix.get();
        matrix.m31 = value;
        self.matrix.set(matrix);
    }
    fn F(&self) -> f64 {
        self.matrix.get().m32
    }
    fn SetF(&self, value: f64) {
        let mut matrix = self.matrix.get();
        matrix.m32 = value;
        self.matrix.set(matrix);
    }

    fn Multiply(&self, cx: &mut JSContext, other: &DOMMatrix2DInit) -> Fallible<DomRoot<Self>> {
        Ok(self.compose(cx, dommatrix2dinit_to_matrix(other)?))
    }

    fn Inverse(&self, cx: &mut JSContext) -> Fallible<DomRoot<Self>> {
        let inverse = self
            .matrix
            .get()
            .inverse()
            .ok_or(Error::InvalidState(None))?;
        Ok(Self::from_matrix(cx, &self.global(), inverse))
    }

    fn Translate(&self, cx: &mut JSContext, x: Finite<f32>, y: Finite<f32>) -> DomRoot<Self> {
        self.compose(cx, Transform2D::translation(*x as f64, *y as f64))
    }

    fn Scale(&self, cx: &mut JSContext, factor: Finite<f32>) -> DomRoot<Self> {
        self.ScaleNonUniform(cx, factor, factor)
    }

    fn ScaleNonUniform(&self, cx: &mut JSContext, x: Finite<f32>, y: Finite<f32>) -> DomRoot<Self> {
        self.compose(cx, Transform2D::scale(*x as f64, *y as f64))
    }

    fn Rotate(&self, cx: &mut JSContext, angle: Finite<f32>) -> DomRoot<Self> {
        self.compose(cx, Transform2D::rotation(Angle::degrees(*angle as f64)))
    }

    fn RotateFromVector(
        &self,
        cx: &mut JSContext,
        x: Finite<f32>,
        y: Finite<f32>,
    ) -> Fallible<DomRoot<Self>> {
        if *x == 0.0 || *y == 0.0 {
            return Err(Error::InvalidAccess(None));
        }
        let radians = (*y as f64).atan2(*x as f64);
        Ok(self.compose(cx, Transform2D::rotation(Angle::radians(radians))))
    }

    fn FlipX(&self, cx: &mut JSContext) -> DomRoot<Self> {
        self.compose(cx, Transform2D::scale(-1.0, 1.0))
    }

    fn FlipY(&self, cx: &mut JSContext) -> DomRoot<Self> {
        self.compose(cx, Transform2D::scale(1.0, -1.0))
    }

    fn SkewX(&self, cx: &mut JSContext, angle: Finite<f32>) -> DomRoot<Self> {
        let mut matrix = Transform2D::identity();
        matrix.m21 = (*angle as f64).to_radians().tan();
        self.compose(cx, matrix)
    }

    fn SkewY(&self, cx: &mut JSContext, angle: Finite<f32>) -> DomRoot<Self> {
        let mut matrix = Transform2D::identity();
        matrix.m12 = (*angle as f64).to_radians().tan();
        self.compose(cx, matrix)
    }
}
