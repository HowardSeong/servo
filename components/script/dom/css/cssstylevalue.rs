/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::CSSBinding::CSSMethods;
use crate::dom::bindings::codegen::Bindings::CSSKeywordValueBinding::CSSKeywordValueMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::USVString;
use crate::dom::types::{CSSKeywordValue, CSSUnparsedValue};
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
    associated_property: Option<String>,
}

impl CSSStyleValue {
    pub(super) fn new_inherited(value: String) -> CSSStyleValue {
        CSSStyleValue {
            reflector: Reflector::new(),
            value,
            associated_property: None,
        }
    }

    pub(super) fn for_property(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: &str,
        value: String,
    ) -> DomRoot<Self> {
        let mut result = Self::new_inherited(value);
        result.associated_property = Some(property.to_ascii_lowercase());
        reflect_dom_object(cx, Box::new(result), global)
    }

    pub(super) fn accepts_property(&self, name: &str) -> bool {
        self.associated_property
            .as_ref()
            .is_none_or(|property| property == name)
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
        Ok(Self::reify(cx, global, &property.0, &text.0))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#CSSStyleValue-stringification-behavior>
    fn Stringifier(&self) -> DOMString {
        if let Some(transforms) = self.downcast::<super::csstransformvalue::CSSTransformValue>() {
            return transforms.serialize().into();
        }
        if let Some(numeric) = self.downcast::<super::cssnumericvalue::CSSNumericValue>() {
            return numeric.serialize_numeric().into();
        }
        if let Some(unparsed) = self.downcast::<CSSUnparsedValue>() {
            return unparsed.serialize().into();
        }
        if let Some(keyword) = self.downcast::<CSSKeywordValue>() {
            let mut escaped = String::new();
            let _ = cssparser::serialize_identifier(&keyword.Value().0, &mut escaped);
            return escaped.into();
        }
        DOMString::from(&*self.value)
    }
}

impl CSSStyleValue {
    pub(super) fn reify(
        cx: &mut JSContext,
        global: &GlobalScope,
        property: &str,
        text: &str,
    ) -> DomRoot<Self> {
        let window = global.as_window();
        if property.starts_with("--") || text.contains("var(") {
            return DomRoot::upcast(CSSUnparsedValue::from_text(cx, window, text));
        } else {
            if property.eq_ignore_ascii_case("transform")
                && let Some(value) = super::csstransformparser::parse(cx, window, text)
            {
                return DomRoot::upcast(value);
            }
            if let Some(unit) = super::cssunitvalue::CSSUnitValue::parse_unit(cx, window, text) {
                return DomRoot::upcast(unit);
            }
            let mut input = Parser::new(text);
            if let Ok(keyword) = input.expect_ident_cloned()
                && input.expect_exhausted().is_ok()
                && let Ok(keyword) =
                    CSSKeywordValue::Constructor(cx, window, None, USVString(keyword.to_string()))
            {
                return DomRoot::upcast(keyword);
            }
        }
        Self::for_property(cx, global, property, text.to_owned())
    }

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
