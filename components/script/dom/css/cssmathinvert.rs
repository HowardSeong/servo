/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMathInvertBinding::CSSMathInvertMethods;
use crate::dom::bindings::codegen::Bindings::CSSMathValueBinding::CSSMathOperator;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{CSSMathValue, CSSNumericValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};

#[dom_struct]
pub(crate) struct CSSMathInvert {
    math: CSSMathValue,
    value: Dom<CSSNumericValue>,
}

impl CSSMathInvertMethods<crate::DomTypeHolder> for CSSMathInvert {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        arg: Number,
    ) -> DomRoot<Self> {
        let value = CSSMathValue::rectify(cx, window, arg);
        let dimensions = value.dimension().invert();
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                math: CSSMathValue::new_inherited(CSSMathOperator::Invert, dimensions),
                value: Dom::from_ref(&*value),
            }),
            window,
            proto,
        )
    }
    fn Value(&self) -> DomRoot<CSSNumericValue> {
        self.value.as_rooted()
    }
}

impl CSSMathInvert {
    pub(super) fn operand(&self) -> &CSSNumericValue {
        &self.value
    }
}
