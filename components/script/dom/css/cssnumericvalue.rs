/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::reflector::DomGlobal;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::error::{Error, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::root::DomRoot;
use script_bindings::str::USVString;

use super::cssstylevalue::CSSStyleValue;
use super::cssunitvalue::CSSUnitValue;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::CSSNumericValueMethods;

#[dom_struct]
pub(crate) struct CSSNumericValue {
    style: CSSStyleValue,
}

impl CSSNumericValue {
    pub(super) fn new_inherited() -> Self {
        Self {
            style: CSSStyleValue::new_inherited(String::new()),
        }
    }
}

// Relative units cannot be resolved without layout. Only convert units with
// fixed ratios in a common dimension.
fn canonical_unit(unit: &str) -> (&str, f64) {
    match unit {
        "in" => ("px", 96.),
        "cm" => ("px", 96. / 2.54),
        "mm" => ("px", 96. / 25.4),
        "q" => ("px", 96. / 101.6),
        "pt" => ("px", 96. / 72.),
        "pc" => ("px", 16.),
        "rad" => ("deg", 180. / std::f64::consts::PI),
        "turn" => ("deg", 360.),
        "grad" => ("deg", 0.9),
        "ms" => ("s", 0.001),
        "khz" => ("hz", 1000.),
        "dpi" => ("dppx", 1. / 96.),
        "dpcm" => ("dppx", 2.54 / 96.),
        _ => (unit, 1.),
    }
}

impl CSSNumericValueMethods<crate::DomTypeHolder> for CSSNumericValue {
    fn Parse(
        cx: &mut JSContext,
        window: &crate::dom::window::Window,
        text: USVString,
    ) -> Fallible<DomRoot<Self>> {
        CSSUnitValue::parse_unit(cx, window, &text.0)
            .map(DomRoot::upcast)
            .ok_or(Error::Syntax(None))
    }

    fn To(&self, cx: &mut JSContext, unit: USVString) -> Fallible<DomRoot<CSSUnitValue>> {
        let source = self
            .downcast::<CSSUnitValue>()
            .ok_or_else(|| Error::Type(c"Expected a single CSS unit".to_owned()))?;
        let unit = unit.0.to_ascii_lowercase();
        let (from, scale) = canonical_unit(source.unit());
        let (to, divisor) = canonical_unit(&unit);
        if from != to {
            return Err(Error::Type(c"Incompatible CSS units".to_owned()));
        }
        let value = Finite::new(source.number() * (scale / divisor))
            .ok_or_else(|| Error::Type(c"CSS unit conversion overflow".to_owned()))?;
        Ok(CSSUnitValue::new(
            cx,
            self.global().as_window(),
            None,
            value,
            &unit,
        ))
    }
}
