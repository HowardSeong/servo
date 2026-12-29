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
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::{
    CSSNumericBaseType as Base, CSSNumericType, CSSNumericValueMethods,
};
use crate::dom::types::{CSSMathNegate, CSSMathSum, CSSMathValue};

#[dom_struct]
pub(crate) struct CSSNumericValue {
    style: CSSStyleValue,
}

impl CSSNumericValue {
    pub(super) fn dimension(&self) -> (Option<Base>, Option<Base>) {
        if let Some(math) = self.downcast::<CSSMathValue>() {
            return math.dimensions();
        }
        let unit = self.downcast::<CSSUnitValue>().expect("numeric unit");
        let dimension = match canonical_unit(unit.unit()).0 {
            "number" => None,
            "percent" => Some(Base::Percent),
            "deg" => Some(Base::Angle),
            "s" => Some(Base::Time),
            "hz" => Some(Base::Frequency),
            "dppx" => Some(Base::Resolution),
            "fr" => Some(Base::Flex),
            _ => Some(Base::Length),
        };
        (dimension, None)
    }

    pub(crate) fn serialize_numeric(&self) -> String {
        if let Some(unit) = self.downcast::<CSSUnitValue>() {
            return unit.serialize().to_string();
        }
        format!("calc({})", self.expression())
    }

    fn expression(&self) -> String {
        if let Some(unit) = self.downcast::<CSSUnitValue>() {
            return unit.serialize().to_string();
        }
        if let Some(negate) = self.downcast::<CSSMathNegate>() {
            let inner = negate.operand().expression();
            return if negate.operand().is::<CSSUnitValue>() && !inner.starts_with('-') {
                format!("-{inner}")
            } else {
                format!("-1 * ({inner})")
            };
        }
        let sum = self.downcast::<CSSMathSum>().expect("CSS sum");
        let mut result = String::new();
        for term in sum.terms().entries() {
            let mut operand = &**term;
            if !result.is_empty() {
                if let Some(negative) = term.downcast::<CSSMathNegate>() {
                    result.push_str(" - ");
                    operand = negative.operand();
                } else {
                    result.push_str(" + ");
                }
            }
            if operand.is::<CSSMathSum>() {
                result.push_str(&format!("({})", operand.expression()));
            } else {
                result.push_str(&operand.expression());
            }
        }
        result
    }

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
    fn Type(&self) -> CSSNumericType {
        let (dimension, hint) = self.dimension();
        let mut result = CSSNumericType::empty();
        result.percentHint = hint;
        match dimension {
            None => {},
            Some(Base::Percent) => result.percent = Some(1),
            Some(Base::Angle) => result.angle = Some(1),
            Some(Base::Time) => result.time = Some(1),
            Some(Base::Frequency) => result.frequency = Some(1),
            Some(Base::Resolution) => result.resolution = Some(1),
            Some(Base::Flex) => result.flex = Some(1),
            Some(Base::Length) => result.length = Some(1),
        }
        result
    }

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
