/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSKeywordValueBinding::CSSKeywordValueMethods;
use crate::dom::types::{CSSStyleValue, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::USVString;

#[dom_struct]
pub(crate) struct CSSKeywordValue {
    style: CSSStyleValue,
    value: DomRefCell<String>,
}

impl CSSKeywordValueMethods<crate::DomTypeHolder> for CSSKeywordValue {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        value: USVString,
    ) -> Fallible<DomRoot<Self>> {
        if value.0.is_empty() {
            return Err(Error::Type(c"Empty CSS keyword".to_owned()));
        }
        Ok(reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                style: CSSStyleValue::new_inherited(String::new()),
                value: DomRefCell::new(value.0),
            }),
            window,
            proto,
        ))
    }
    fn Value(&self) -> USVString {
        USVString(self.value.borrow().clone())
    }
    fn SetValue(&self, value: USVString) -> ErrorResult {
        if value.0.is_empty() {
            return Err(Error::Type(c"Empty CSS keyword".to_owned()));
        }
        *self.value.borrow_mut() = value.0;
        Ok(())
    }
}
