/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMathClampBinding::CSSMathClampMethods;
use crate::dom::bindings::codegen::Bindings::CSSMathValueBinding::CSSMathOperator;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{CSSMathValue, CSSNumericArray, CSSNumericValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::Fallible;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};

#[dom_struct]
pub(crate) struct CSSMathClamp {
    math: CSSMathValue,
    values: Dom<CSSNumericArray>,
}

impl CSSMathClamp {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        values: &[DomRoot<CSSNumericValue>],
    ) -> Fallible<DomRoot<Self>> {
        let dimensions = CSSMathValue::combine_dimensions(values, CSSMathOperator::Clamp)?;
        let array = CSSNumericArray::new(cx, window, values);
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                math: CSSMathValue::new_inherited(CSSMathOperator::Clamp, dimensions),
                values: Dom::from_ref(&*array),
            }),
            window,
            proto,
        ))
    }
}

impl CSSMathClampMethods<crate::DomTypeHolder> for CSSMathClamp {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        lower: Number,
        value: Number,
        upper: Number,
    ) -> Fallible<DomRoot<Self>> {
        let values: Vec<_> = [lower, value, upper]
            .into_iter()
            .map(|value| CSSMathValue::rectify(cx, window, value))
            .collect();
        Self::new(cx, window, proto, &values)
    }
    fn Lower(&self) -> DomRoot<CSSNumericValue> {
        self.values.entries()[0].as_rooted()
    }
    fn Value(&self) -> DomRoot<CSSNumericValue> {
        self.values.entries()[1].as_rooted()
    }
    fn Upper(&self) -> DomRoot<CSSNumericValue> {
        self.values.entries()[2].as_rooted()
    }
}

impl CSSMathClamp {
    pub(super) fn terms(&self) -> &CSSNumericArray {
        &self.values
    }
}
