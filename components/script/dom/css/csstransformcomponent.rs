/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMatrixComponentBinding::CSSMatrixComponentMethods;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::{
    CSSNumericBaseType as Base, CSSNumericValueMethods,
};
use crate::dom::bindings::codegen::Bindings::CSSRotateBinding::CSSRotateMethods;
use crate::dom::bindings::codegen::Bindings::CSSSkewBinding::CSSSkewMethods;
use crate::dom::bindings::codegen::Bindings::CSSSkewXBinding::CSSSkewXMethods;
use crate::dom::bindings::codegen::Bindings::CSSSkewYBinding::CSSSkewYMethods;
use crate::dom::bindings::codegen::Bindings::CSSTransformComponentBinding::CSSTransformComponentMethods;
use crate::dom::bindings::codegen::Bindings::CSSTranslateBinding::CSSTranslateMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::types::{
    CSSMatrixComponent, CSSNumericValue, CSSPerspective, CSSRotate, CSSScale, CSSSkew, CSSSkewX,
    CSSSkewY, CSSTranslate, CSSUnitValue, DOMMatrix, DOMMatrixReadOnly,
};
use dom_struct::dom_struct;
use euclid::default::Transform3D;
use js::context::JSContext;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::reflector::Reflector;
use script_bindings::root::DomRoot;
use script_bindings::str::{DOMString, USVString};
use std::cell::Cell;

#[dom_struct]
pub(crate) struct CSSTransformComponent {
    reflector: Reflector,
    two_dimensional: Cell<bool>,
}

pub(super) fn require(value: &CSSNumericValue, base: Option<Base>, percent: bool) -> ErrorResult {
    if value.dimension().matches_unit(base, percent) {
        Ok(())
    } else {
        Err(Error::Type(
            c"Incompatible CSS transform dimension".to_owned(),
        ))
    }
}
fn convert(cx: &mut JSContext, value: &CSSNumericValue, unit: &str) -> Fallible<f64> {
    Ok(value.To(cx, USVString(unit.to_owned()))?.number())
}
impl CSSTransformComponent {
    pub(super) fn new_inherited(two_dimensional: bool) -> Self {
        Self {
            reflector: Reflector::new(),
            two_dimensional: Cell::new(two_dimensional),
        }
    }
    pub(super) fn set_dimension(&self, value: bool) {
        self.two_dimensional.set(value)
    }
    fn matrix_entries(&self) -> Transform3D<f64> {
        let component = self.downcast::<CSSMatrixComponent>().unwrap();
        let matrix = component.Matrix();
        let m = *matrix.upcast::<DOMMatrixReadOnly>().matrix();
        if self.Is2D() {
            Transform3D::new(
                m.m11, m.m12, 0., 0., m.m21, m.m22, 0., 0., 0., 0., 1., 0., m.m41, m.m42, 0., 1.,
            )
        } else {
            m
        }
    }
    pub(super) fn transform(&self, cx: &mut JSContext) -> Fallible<Transform3D<f64>> {
        let two = self.Is2D();
        let mut m = Transform3D::identity();
        if let Some(t) = self.downcast::<CSSTranslate>() {
            m.m41 = convert(cx, &t.X(), "px")?;
            m.m42 = convert(cx, &t.Y(), "px")?;
            if !two {
                m.m43 = convert(cx, &t.Z(), "px")?;
            }
        } else if let Some(t) = self.downcast::<CSSScale>() {
            m.m11 = convert(cx, &t.x(), "number")?;
            m.m22 = convert(cx, &t.y(), "number")?;
            if !two {
                m.m33 = convert(cx, &t.z(), "number")?;
            }
        } else if let Some(t) = self.downcast::<CSSRotate>() {
            let (x, y, z) = if two {
                (0., 0., 1.)
            } else {
                (
                    convert(cx, &t.x(), "number")?,
                    convert(cx, &t.y(), "number")?,
                    convert(cx, &t.z(), "number")?,
                )
            };
            let angle = convert(cx, &t.Angle(), "deg")?;
            if (x, y, z) != (0., 0., 0.) {
                let matrix = DOMMatrix::new(cx, &self.global(), two, m);
                let ro = matrix.upcast::<DOMMatrixReadOnly>();
                ro.rotate_axis_angle_self(x, y, z, angle);
                m = *ro.matrix();
            }
        } else if let Some(t) = self.downcast::<CSSSkew>() {
            m.m21 = convert(cx, &t.Ax(), "rad")?.tan();
            m.m12 = convert(cx, &t.Ay(), "rad")?.tan();
        } else if let Some(t) = self.downcast::<CSSSkewX>() {
            m.m21 = convert(cx, &t.Ax(), "rad")?.tan();
        } else if let Some(t) = self.downcast::<CSSSkewY>() {
            m.m12 = convert(cx, &t.Ay(), "rad")?.tan();
        } else if let Some(t) = self.downcast::<CSSPerspective>() {
            if let Some(value) = t.length().downcast::<CSSNumericValue>() {
                let px = value.To(cx, USVString("px".into()))?.number();
                m.m34 = -1. / px.max(1.);
            }
        } else {
            m = self.matrix_entries();
        }
        Ok(m)
    }
    pub(super) fn serialize(&self) -> String {
        let two = self.Is2D();
        if let Some(t) = self.downcast::<CSSTranslate>() {
            if two {
                format!(
                    "translate({}, {})",
                    t.X().serialize_transform_argument(),
                    t.Y().serialize_transform_argument()
                )
            } else {
                format!(
                    "translate3d({}, {}, {})",
                    t.X().serialize_transform_argument(),
                    t.Y().serialize_transform_argument(),
                    t.Z().serialize_transform_argument()
                )
            }
        } else if let Some(t) = self.downcast::<CSSScale>() {
            if two {
                format!(
                    "scale({}, {})",
                    t.x().serialize_transform_argument(),
                    t.y().serialize_transform_argument()
                )
            } else {
                format!(
                    "scale3d({}, {}, {})",
                    t.x().serialize_transform_argument(),
                    t.y().serialize_transform_argument(),
                    t.z().serialize_transform_argument()
                )
            }
        } else if let Some(t) = self.downcast::<CSSRotate>() {
            if two {
                format!("rotate({})", t.Angle().serialize_transform_argument())
            } else {
                format!(
                    "rotate3d({}, {}, {}, {})",
                    t.x().serialize_transform_argument(),
                    t.y().serialize_transform_argument(),
                    t.z().serialize_transform_argument(),
                    t.Angle().serialize_transform_argument()
                )
            }
        } else if let Some(t) = self.downcast::<CSSSkew>() {
            if t.Ay()
                .downcast::<CSSUnitValue>()
                .is_some_and(|v| v.number() == 0.)
            {
                format!("skew({})", t.Ax().serialize_transform_argument())
            } else {
                format!(
                    "skew({}, {})",
                    t.Ax().serialize_transform_argument(),
                    t.Ay().serialize_transform_argument()
                )
            }
        } else if let Some(t) = self.downcast::<CSSSkewX>() {
            format!("skewX({})", t.Ax().serialize_transform_argument())
        } else if let Some(t) = self.downcast::<CSSSkewY>() {
            format!("skewY({})", t.Ay().serialize_transform_argument())
        } else if let Some(t) = self.downcast::<CSSPerspective>() {
            let length = t.length();
            if let Some(v) = length.downcast::<CSSNumericValue>() {
                let value = v.serialize_transform_argument();
                if v.downcast::<CSSUnitValue>()
                    .is_some_and(|n| n.number() < 0.)
                {
                    format!("perspective(calc({value}))")
                } else {
                    format!("perspective({value})")
                }
            } else {
                "perspective(none)".into()
            }
        } else {
            let m = self.matrix_entries();
            let (name, entries) = if two {
                ("matrix", vec![m.m11, m.m12, m.m21, m.m22, m.m41, m.m42])
            } else {
                ("matrix3d", m.to_array().to_vec())
            };
            format!(
                "{name}({})",
                entries
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}
impl CSSTransformComponentMethods<crate::DomTypeHolder> for CSSTransformComponent {
    fn Is2D(&self) -> bool {
        self.two_dimensional.get()
    }
    fn SetIs2D(&self, value: bool) {
        if self.is::<CSSTranslate>()
            || self.is::<CSSScale>()
            || self.is::<CSSRotate>()
            || self.is::<CSSMatrixComponent>()
        {
            self.set_dimension(value);
        }
    }
    fn ToMatrix(&self, cx: &mut JSContext) -> Fallible<DomRoot<DOMMatrix>> {
        let matrix = self.transform(cx)?;
        Ok(DOMMatrix::new(cx, &self.global(), self.Is2D(), matrix))
    }
    fn Stringifier(&self) -> DOMString {
        self.serialize().into()
    }
}
