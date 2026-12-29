/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMathSumBinding::CSSMathSumMethods;
use crate::dom::bindings::codegen::Bindings::CSSMathValueBinding::CSSMathOperator;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{CSSMathValue, CSSNumericArray, CSSNumericValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{Error, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};

#[dom_struct]
pub(crate) struct CSSMathSum {
    math: CSSMathValue,
    values: Dom<CSSNumericArray>,
}

impl CSSMathSum {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        values: &[DomRoot<CSSNumericValue>],
    ) -> Fallible<DomRoot<Self>> {
        let (first, rest) = values.split_first().ok_or(Error::Syntax(None))?;
        let (mut dimension, mut hint) = first.dimension();
        for item in rest {
            let (next, next_hint) = item.dimension();
            if dimension == next {
                hint = hint.or(next_hint);
                continue;
            }
            match (dimension, next) {
                (Some(CSSNumericBaseType::Percent), Some(base))
                | (Some(base), Some(CSSNumericBaseType::Percent)) => {
                    dimension = Some(base);
                    hint = Some(base);
                },
                _ => {
                    return Err(Error::Type(
                        c"Incompatible dimensions in CSS sum".to_owned(),
                    ));
                },
            }
        }
        let array = CSSNumericArray::new(cx, window, values);
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                math: CSSMathValue::new_inherited(CSSMathOperator::Sum, dimension, hint),
                values: Dom::from_ref(&*array),
            }),
            window,
            proto,
        ))
    }
}

impl CSSMathSumMethods<crate::DomTypeHolder> for CSSMathSum {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        args: Vec<Number>,
    ) -> Fallible<DomRoot<Self>> {
        let values: Vec<_> = args
            .into_iter()
            .map(|value| CSSMathValue::rectify(cx, window, value))
            .collect();
        Self::new(cx, window, proto, &values)
    }
    fn Values(&self) -> DomRoot<CSSNumericArray> {
        self.values.as_rooted()
    }
}

impl CSSMathSum {
    pub(super) fn terms(&self) -> &CSSNumericArray {
        &self.values
    }
}
