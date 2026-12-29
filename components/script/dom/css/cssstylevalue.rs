/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSBinding::CSSMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::USVString;
use crate::dom::window::Window;
use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::CSSStyleValueBinding::CSSStyleValueMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
pub(crate) struct CSSStyleValue {
    reflector: Reflector,
    value: String,
}

impl CSSStyleValue {
    pub(super) fn new_inherited(value: String) -> CSSStyleValue {
        CSSStyleValue {
            reflector: Reflector::new(),
            value,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        value: String,
    ) -> DomRoot<CSSStyleValue> {
        reflect_dom_object(cx, Box::new(CSSStyleValue::new_inherited(value)), global)
    }
}

impl CSSStyleValueMethods<crate::DomTypeHolder> for CSSStyleValue {
    fn Parse(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: USVString,
        text: USVString,
    ) -> Fallible<DomRoot<Self>> {
        let window = global
            .downcast::<Window>()
            .ok_or(Error::InvalidState(None))?;
        if !super::css::CSS::Supports(window, property.0.clone().into(), text.0.clone().into()) {
            return Err(Error::Type(c"Invalid CSS declaration".to_owned()));
        }
        if !property.0.starts_with("--")
            && let Some(unit) = super::cssunitvalue::CSSUnitValue::parse_unit(cx, window, &text.0)
        {
            return Ok(DomRoot::upcast(unit));
        }
        Ok(Self::new(cx, global, text.0))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#CSSStyleValue-stringification-behavior>
    fn Stringifier(&self) -> DOMString {
        if let Some(numeric) = self.downcast::<super::cssnumericvalue::CSSNumericValue>() {
            return numeric.serialize_numeric().into();
        }
        DOMString::from(&*self.value)
    }
}

impl CSSStyleValue {
    /// Parse the value as a `url()`.
    /// TODO: This should really always be an absolute URL, but we currently
    /// return relative URLs for computed values, so we pass in a base.
    /// <https://github.com/servo/servo/issues/17625>
    pub(crate) fn get_url(&self, base_url: ServoUrl) -> Option<ServoUrl> {
        let mut parser = Parser::new(&self.value);
        parser
            .expect_url()
            .ok()
            .and_then(|string| base_url.join(&string).ok())
    }
}
