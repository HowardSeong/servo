/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMathValueBinding::{
    CSSMathOperator, CSSMathValueMethods,
};
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{CSSNumericValue, CSSUnitValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::root::DomRoot;

#[dom_struct]
pub(crate) struct CSSMathValue {
    numeric: CSSNumericValue,
    operator: CSSMathOperator,
    dimension: Option<CSSNumericBaseType>,
    hint: Option<CSSNumericBaseType>,
}

impl CSSMathValue {
    pub(super) fn new_inherited(
        operator: CSSMathOperator,
        dimension: Option<CSSNumericBaseType>,
        hint: Option<CSSNumericBaseType>,
    ) -> Self {
        Self {
            numeric: CSSNumericValue::new_inherited(),
            operator,
            dimension,
            hint,
        }
    }

    pub(super) fn rectify(
        cx: &mut JSContext,
        window: &Window,
        value: Number,
    ) -> DomRoot<CSSNumericValue> {
        match value {
            Number::Double(number) => {
                DomRoot::upcast(CSSUnitValue::new(cx, window, None, number, "number"))
            },
            Number::CSSNumericValue(numeric) => numeric,
        }
    }
}

impl CSSMathValueMethods<crate::DomTypeHolder> for CSSMathValue {
    fn Operator(&self) -> CSSMathOperator {
        self.operator
    }
}

impl CSSMathValue {
    pub(super) fn dimensions(&self) -> (Option<CSSNumericBaseType>, Option<CSSNumericBaseType>) {
        (self.dimension, self.hint)
    }
}
