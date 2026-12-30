/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSMathProductBinding::CSSMathProductMethods;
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
pub(crate) struct CSSMathProduct {
    math: CSSMathValue,
    values: Dom<CSSNumericArray>,
}

super::cssmathvalue::variadic_math!(CSSMathProduct, CSSMathProductMethods, Product);
