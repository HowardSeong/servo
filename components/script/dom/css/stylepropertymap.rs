/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::css::CSS;
use super::stylepropertymapreadonly::is_list;
use crate::dom::bindings::codegen::Bindings::CSSBinding::CSSMethods;
use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::codegen::Bindings::CSSStyleValueBinding::CSSStyleValueMethods;
use crate::dom::bindings::codegen::Bindings::StylePropertyMapBinding::StylePropertyMapMethods;
use crate::dom::bindings::codegen::UnionTypes::CSSStyleValueOrUSVString as Value;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::types::CSSUnparsedValue;
use crate::dom::types::{CSSStyleDeclaration, StylePropertyMapReadOnly, Window};
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::error::{Error, ErrorResult};
use script_bindings::reflector::reflect_dom_object;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;

#[dom_struct]
pub(crate) struct StylePropertyMap {
    map: StylePropertyMapReadOnly,
}

impl StylePropertyMap {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        declaration: &CSSStyleDeclaration,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                map: StylePropertyMapReadOnly::live(declaration),
            }),
            window,
        )
    }
    fn update(
        &self,
        cx: &mut JSContext,
        property: DOMString,
        values: Vec<Value>,
        append: bool,
    ) -> ErrorResult {
        let id = StylePropertyMapReadOnly::validate(&property)?;
        let name = property.to_string().to_ascii_lowercase();
        if append && values.is_empty() && is_list(&name) {
            return Ok(());
        }
        if values.is_empty() || ((append || values.len() > 1) && !is_list(&name)) {
            return Err(Error::Type(c"Invalid number of CSS values".to_owned()));
        }
        let style = self.map.declaration();
        let mut parts = Vec::new();
        if append {
            let current = style.get_property_value(cx, id);
            if !current.is_empty() {
                parts.push(current.to_string());
            }
        }
        let list_update = append || values.len() > 1;
        for value in values {
            let text = match value {
                Value::CSSStyleValue(value) => {
                    if !value.accepts_property(&name)
                        || (name.starts_with("--") && !value.is::<CSSUnparsedValue>())
                        || (list_update && value.is::<CSSUnparsedValue>())
                    {
                        return Err(Error::Type(c"Incompatible CSS value".to_owned()));
                    }
                    value.Stringifier().to_string()
                },
                Value::USVString(text) => text.0,
            };
            if list_update
                && (matches!(
                    text.trim().to_ascii_lowercase().as_str(),
                    "initial" | "inherit" | "unset" | "revert" | "revert-layer"
                ) || !CSS::Supports(
                    self.global().as_window(),
                    property.clone(),
                    text.clone().into(),
                ))
            {
                return Err(Error::Type(c"Invalid CSS list item".to_owned()));
            }
            parts.push(text);
        }
        let text = parts.join(", ");
        if (list_update && parts.iter().any(|part| part.contains("var(")))
            || !CSS::Supports(
                self.global().as_window(),
                property.clone(),
                text.clone().into(),
            )
        {
            return Err(Error::Type(c"Invalid CSS property value".to_owned()));
        }
        style.SetProperty(cx, property, text.into(), DOMString::new())
    }
}
impl StylePropertyMapMethods<crate::DomTypeHolder> for StylePropertyMap {
    fn Set(&self, cx: &mut JSContext, property: DOMString, values: Vec<Value>) -> ErrorResult {
        self.update(cx, property, values, false)
    }
    fn Append(&self, cx: &mut JSContext, property: DOMString, values: Vec<Value>) -> ErrorResult {
        self.update(cx, property, values, true)
    }
    fn Delete(&self, cx: &mut JSContext, property: DOMString) -> ErrorResult {
        StylePropertyMapReadOnly::validate(&property)?;
        self.map
            .declaration()
            .RemoveProperty(cx, property)
            .map(|_| ())
    }
    fn Clear(&self, cx: &mut JSContext) -> ErrorResult {
        self.map.declaration().SetCssText(cx, DOMString::new())
    }
}
