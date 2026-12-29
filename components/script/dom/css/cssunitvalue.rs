/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::error::{Error, Fallible};
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::{DOMString, USVString};

use super::cssnumericvalue::CSSNumericValue;
use crate::dom::bindings::codegen::Bindings::CSSUnitValueBinding::CSSUnitValueMethods;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct CSSUnitValue {
    numeric: CSSNumericValue,
    value: Cell<Finite<f64>>,
    unit: String,
}

impl CSSUnitValue {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        value: Finite<f64>,
        unit: &str,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                numeric: CSSNumericValue::new_inherited(),
                value: Cell::new(value),
                unit: unit.to_owned(),
            }),
            window,
            proto,
        )
    }

    /// Accept a single numeric CSS token. The tokenizer rejects trailing text
    /// and resolves escaped unit names. Keep double precision for plain numbers.
    pub(super) fn parse_unit(
        cx: &mut JSContext,
        window: &Window,
        text: &str,
    ) -> Option<DomRoot<Self>> {
        use cssparser::{Parser, Token};
        let mut input = Parser::new(text);
        input.skip_whitespace();
        let start = input.position();
        let (fallback, unit, suffix) = match input.next().ok()? {
            Token::Number { value, .. } => (f64::from(*value), "number".to_owned(), 0),
            Token::Percentage { unit_value, .. } => {
                (f64::from(*unit_value) * 100., "percent".to_owned(), 1)
            },
            Token::Dimension { value, unit, .. } => {
                let unit = unit.to_ascii_lowercase();
                if !super::css::is_valid_unit(&unit)
                    || matches!(unit.as_str(), "number" | "percent")
                {
                    return None;
                }
                (f64::from(*value), unit.clone(), unit.len())
            },
            _ => return None,
        };
        let token = input.slice_from(start);
        let value = token
            .get(..token.len().saturating_sub(suffix))
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(fallback);
        input.expect_exhausted().ok()?;
        Some(Self::new(cx, window, None, Finite::new(value)?, &unit))
    }

    pub(super) fn serialize(&self) -> DOMString {
        let suffix = match self.unit.as_str() {
            "number" => "",
            "percent" => "%",
            unit => unit,
        };
        let number = *self.value.get();
        let number = if number == 0. { 0. } else { number };
        format!("{number}{suffix}").into()
    }

    pub(crate) fn unit(&self) -> &str {
        &self.unit
    }

    pub(crate) fn number(&self) -> f64 {
        *self.value.get()
    }
}

impl CSSUnitValueMethods<crate::DomTypeHolder> for CSSUnitValue {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        value: Finite<f64>,
        unit: USVString,
    ) -> Fallible<DomRoot<Self>> {
        let unit = unit.0.to_ascii_lowercase();
        if !super::css::is_valid_unit(&unit) {
            return Err(Error::Type(c"Unknown CSS unit".to_owned()));
        }
        Ok(Self::new(cx, window, proto, value, &unit))
    }

    fn Value(&self) -> Finite<f64> {
        self.value.get()
    }

    fn SetValue(&self, value: Finite<f64>) {
        self.value.set(value);
    }

    fn Unit(&self) -> USVString {
        USVString(self.unit.clone())
    }
}
