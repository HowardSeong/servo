/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSPerspectiveBinding::CSSPerspectiveMethods;
use crate::dom::bindings::root::{DomRoot, MutDom};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{ErrorResult, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;

use super::csstransformcomponent::require;
use crate::dom::bindings::codegen::Bindings::CSSKeywordValueBinding::CSSKeywordValueMethods;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericBaseType as Base;
use crate::dom::bindings::codegen::UnionTypes::CSSNumericValueOrCSSKeywordValueOrUSVString as Length;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::types::{
    CSSKeywordValue, CSSNumericValue, CSSStyleValue, CSSTransformComponent, Window,
};
use script_bindings::error::Error;
use script_bindings::inheritance::Castable;
#[dom_struct]
pub(crate) struct CSSPerspective {
    component: CSSTransformComponent,
    length: MutDom<CSSStyleValue>,
}
fn validate(
    cx: &mut JSContext,
    window: &Window,
    value: Length,
) -> Fallible<DomRoot<CSSStyleValue>> {
    let keyword = match value {
        Length::CSSNumericValue(v) => {
            require(&v, Some(Base::Length), false)?;
            return Ok(DomRoot::upcast(v));
        },
        Length::CSSKeywordValue(v) => v,
        Length::USVString(text) => CSSKeywordValue::Constructor(cx, window, None, text)?,
    };
    if !keyword.Value().0.eq_ignore_ascii_case("none") {
        return Err(Error::Type(c"Expected a length or none".to_owned()));
    }
    Ok(DomRoot::upcast(keyword))
}
impl CSSPerspectiveMethods<crate::DomTypeHolder> for CSSPerspective {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        length: Length,
    ) -> Fallible<DomRoot<Self>> {
        let length = validate(cx, window, length)?;
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                component: CSSTransformComponent::new_inherited(false),
                length: MutDom::new(&length),
            }),
            window,
            proto,
        ))
    }
    fn Length(&self) -> Length {
        let value = self.length.get();
        if let Some(length) = value.downcast::<CSSNumericValue>() {
            Length::CSSNumericValue(DomRoot::from_ref(length))
        } else {
            Length::CSSKeywordValue(DomRoot::from_ref(
                value.downcast::<CSSKeywordValue>().unwrap(),
            ))
        }
    }
    fn SetLength(&self, cx: &mut JSContext, value: Length) -> ErrorResult {
        let value = validate(cx, self.global().as_window(), value)?;
        self.length.set(&value);
        Ok(())
    }
}

impl CSSPerspective {
    pub(super) fn length(&self) -> DomRoot<CSSStyleValue> {
        self.length.get()
    }
}
