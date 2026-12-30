/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::csstransformcomponent::require;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType as Base;
use crate::dom::bindings::codegen::Bindings::CSSRotateBinding::CSSRotateMethods;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutDom};
use crate::dom::types::CSSMathValue;
use crate::dom::types::{CSSNumericValue, CSSTransformComponent, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{ErrorResult, Fallible};
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
#[dom_struct]
pub(crate) struct CSSRotate {
    component: CSSTransformComponent,
    x: MutDom<CSSNumericValue>,
    y: MutDom<CSSNumericValue>,
    z: MutDom<CSSNumericValue>,
    angle: MutDom<CSSNumericValue>,
}

impl CSSRotateMethods<crate::DomTypeHolder> for CSSRotate {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        angle: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        let zero = || Number::Double(Finite::new(0.).unwrap());
        let result = Self::Constructor_(
            cx,
            window,
            proto,
            zero(),
            zero(),
            Number::Double(Finite::new(1.).unwrap()),
            angle,
        )?;
        result.component.set_dimension(true);
        Ok(result)
    }
    fn Constructor_(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        x: Number,
        y: Number,
        z: Number,
        angle: &CSSNumericValue,
    ) -> Fallible<DomRoot<Self>> {
        let two_dimensional = false;
        let x = CSSMathValue::rectify(cx, window, x);
        require(&x, None, false)?;
        let y = CSSMathValue::rectify(cx, window, y);
        require(&y, None, false)?;
        let z = CSSMathValue::rectify(cx, window, z);
        require(&z, None, false)?;
        require(angle, Some(Base::Angle), false)?;
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                component: CSSTransformComponent::new_inherited(two_dimensional),
                x: MutDom::new(&x),
                y: MutDom::new(&y),
                z: MutDom::new(&z),
                angle: MutDom::new(angle),
            }),
            window,
            proto,
        ))
    }
    fn X(&self) -> Number {
        Number::CSSNumericValue(self.x())
    }
    fn SetX(&self, cx: &mut JSContext, value: Number) -> ErrorResult {
        let value = CSSMathValue::rectify(cx, self.global().as_window(), value);
        require(&value, None, false)?;
        self.x.set(&value);
        Ok(())
    }
    fn Y(&self) -> Number {
        Number::CSSNumericValue(self.y())
    }
    fn SetY(&self, cx: &mut JSContext, value: Number) -> ErrorResult {
        let value = CSSMathValue::rectify(cx, self.global().as_window(), value);
        require(&value, None, false)?;
        self.y.set(&value);
        Ok(())
    }
    fn Z(&self) -> Number {
        Number::CSSNumericValue(self.z())
    }
    fn SetZ(&self, cx: &mut JSContext, value: Number) -> ErrorResult {
        let value = CSSMathValue::rectify(cx, self.global().as_window(), value);
        require(&value, None, false)?;
        self.z.set(&value);
        Ok(())
    }
    fn Angle(&self) -> DomRoot<CSSNumericValue> {
        self.angle.get()
    }
    fn SetAngle(&self, value: &CSSNumericValue) -> ErrorResult {
        require(value, Some(Base::Angle), false)?;
        self.angle.set(value);
        Ok(())
    }
}

impl CSSRotate {
    pub(super) fn x(&self) -> DomRoot<CSSNumericValue> {
        self.x.get()
    }
    pub(super) fn y(&self) -> DomRoot<CSSNumericValue> {
        self.y.get()
    }
    pub(super) fn z(&self) -> DomRoot<CSSNumericValue> {
        self.z.get()
    }
}
