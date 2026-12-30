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

use super::cssmathvalue::Dimensions;
use super::cssstylevalue::CSSStyleValue;
use super::cssunitvalue::CSSUnitValue;
use crate::dom::bindings::codegen::Bindings::CSSMathInvertBinding::CSSMathInvertMethods;
use crate::dom::bindings::codegen::Bindings::CSSMathNegateBinding::CSSMathNegateMethods;
use crate::dom::bindings::codegen::Bindings::CSSMathValueBinding::CSSMathOperator as Op;
use crate::dom::bindings::codegen::Bindings::CSSNumericValueBinding::{
    CSSNumericBaseType as Base, CSSNumericType, CSSNumericValueMethods,
};
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{
    CSSMathClamp, CSSMathInvert, CSSMathMax, CSSMathMin, CSSMathNegate, CSSMathProduct, CSSMathSum,
    CSSMathValue, CSSNumericArray,
};
use std::collections::BTreeMap;

#[dom_struct]
pub(crate) struct CSSNumericValue {
    style: CSSStyleValue,
}

impl CSSNumericValue {
    pub(super) fn dimension(&self) -> Dimensions {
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
        Dimensions::unit(dimension)
    }

    fn operation(&self) -> Option<Op> {
        self.downcast::<CSSMathValue>().map(CSSMathValue::operation)
    }

    fn terms(&self) -> Option<&CSSNumericArray> {
        self.downcast::<CSSMathSum>()
            .map(CSSMathSum::terms)
            .or_else(|| self.downcast::<CSSMathProduct>().map(CSSMathProduct::terms))
            .or_else(|| self.downcast::<CSSMathMin>().map(CSSMathMin::terms))
            .or_else(|| self.downcast::<CSSMathMax>().map(CSSMathMax::terms))
            .or_else(|| self.downcast::<CSSMathClamp>().map(CSSMathClamp::terms))
    }

    fn operand(&self) -> Option<&CSSNumericValue> {
        self.downcast::<CSSMathNegate>()
            .map(CSSMathNegate::operand)
            .or_else(|| self.downcast::<CSSMathInvert>().map(CSSMathInvert::operand))
    }

    fn equal_expression(&self, other: &Self) -> bool {
        if self.operation() != other.operation() {
            return false;
        }
        if let (Some(a), Some(b)) = (
            self.downcast::<CSSUnitValue>(),
            other.downcast::<CSSUnitValue>(),
        ) {
            return a.unit() == b.unit() && a.number() == b.number();
        }
        if let (Some(a), Some(b)) = (self.operand(), other.operand()) {
            return a.equal_expression(b);
        }
        let (Some(a), Some(b)) = (self.terms(), other.terms()) else {
            return false;
        };
        a.entries().len() == b.entries().len()
            && a.entries()
                .iter()
                .zip(b.entries())
                .all(|(a, b)| a.equal_expression(b))
    }

    pub(super) fn unit_result(
        &self,
        cx: &mut JSContext,
        value: f64,
        unit: &str,
    ) -> Fallible<DomRoot<Self>> {
        let value =
            Finite::new(value).ok_or_else(|| Error::Type(c"CSS arithmetic overflow".to_owned()))?;
        Ok(DomRoot::upcast(CSSUnitValue::new(
            cx,
            self.global().as_window(),
            None,
            value,
            unit,
        )))
    }

    fn inverse(&self, cx: &mut JSContext, product: bool) -> Fallible<DomRoot<Self>> {
        if let Some(unit) = self.downcast::<CSSUnitValue>() {
            if !product {
                return self.unit_result(cx, -unit.number(), unit.unit());
            }
            if unit.unit() == "number" {
                if unit.number() == 0. {
                    return Err(Error::Range(c"Cannot divide by zero".to_owned()));
                }
                return self.unit_result(cx, unit.number().recip(), "number");
            }
        }
        if self.operation() == Some(if product { Op::Invert } else { Op::Negate }) {
            return Ok(DomRoot::from_ref(self.operand().unwrap()));
        }
        let global = self.global();
        let value = Number::CSSNumericValue(DomRoot::from_ref(self));
        Ok(if product {
            DomRoot::upcast(CSSMathInvert::Constructor(
                cx,
                global.as_window(),
                None,
                value,
            ))
        } else {
            DomRoot::upcast(CSSMathNegate::Constructor(
                cx,
                global.as_window(),
                None,
                value,
            ))
        })
    }

    fn arithmetic(
        &self,
        cx: &mut JSContext,
        values: Vec<Number>,
        op: Op,
        inverse: bool,
    ) -> Fallible<DomRoot<Self>> {
        let global = self.global();
        let window = global.as_window();
        let mut terms: Vec<_> = if self.operation() == Some(op) {
            self.terms()
                .unwrap()
                .entries()
                .iter()
                .map(|v| v.as_rooted())
                .collect()
        } else {
            vec![DomRoot::from_ref(self)]
        };
        for value in values {
            let term = CSSMathValue::rectify(cx, window, value);
            terms.push(if inverse {
                term.inverse(cx, op == Op::Product)?
            } else {
                term
            });
        }
        // Only simplify like units, or a single dimension multiplied by numbers.
        // Relative lengths and percentages retain their original expression tree.
        if let Some(units) = terms
            .iter()
            .map(|v| v.downcast::<CSSUnitValue>())
            .collect::<Option<Vec<_>>>()
        {
            let first = units[0];
            if op == Op::Product {
                let mut dimensions = units.iter().filter(|v| v.unit() != "number");
                let unit = dimensions.next().map_or("number", |v| v.unit());
                if dimensions.next().is_none() {
                    return self.unit_result(cx, units.iter().map(|v| v.number()).product(), unit);
                }
            } else if units.iter().all(|v| v.unit() == first.unit()) {
                let result = units[1..].iter().fold(first.number(), |a, v| match op {
                    Op::Min => a.min(v.number()),
                    Op::Max => a.max(v.number()),
                    _ => a + v.number(),
                });
                return self.unit_result(cx, result, first.unit());
            }
        }
        Ok(match op {
            Op::Sum => DomRoot::upcast(CSSMathSum::new(cx, window, None, &terms)?),
            Op::Product => DomRoot::upcast(CSSMathProduct::new(cx, window, None, &terms)?),
            Op::Min => DomRoot::upcast(CSSMathMin::new(cx, window, None, &terms)?),
            Op::Max => DomRoot::upcast(CSSMathMax::new(cx, window, None, &terms)?),
            _ => unreachable!(),
        })
    }

    // Reduce to one canonical value only when all relative units can be
    // accounted for without layout. Keep exponents so px / px cancels.
    fn reduce(&self) -> Option<(f64, UnitMap)> {
        if let Some(unit) = self.downcast::<CSSUnitValue>() {
            let (name, scale) = canonical_unit(unit.unit());
            return Some((unit.number() * scale, unit_map(name)));
        }
        let op = self.operation()?;
        if let Some(operand) = self.operand() {
            let (value, mut units) = operand.reduce()?;
            if op == Op::Negate {
                return Some((-value, units));
            }
            for exponent in units.values_mut() {
                *exponent = exponent.checked_neg()?;
            }
            return Some((value.recip(), units));
        }
        let mut values = self.terms()?.entries().iter().map(|term| term.reduce());
        let (mut value, mut units) = values.next()??;
        if op == Op::Clamp {
            let (middle, middle_units) = values.next()??;
            let (upper, upper_units) = values.next()??;
            return (units == middle_units && units == upper_units)
                .then(|| (value.max(middle.min(upper)), units));
        }
        for term in values {
            let (next, other) = term?;
            if op == Op::Product {
                value *= next;
                for (name, exponent) in other {
                    let power = units.entry(name).or_default();
                    *power = power.checked_add(exponent)?;
                }
                units.retain(|_, v| *v != 0);
            } else {
                if units != other {
                    return None;
                }
                value = match op {
                    Op::Sum => value + next,
                    Op::Min => value.min(next),
                    Op::Max => value.max(next),
                    _ => return None,
                };
            }
        }
        Some((value, units))
    }

    pub(crate) fn serialize_numeric(&self) -> String {
        self.serialize_expression(false)
    }

    /// Transform arguments serialize as CSS calculations. Keep the original
    /// units and order for standalone Typed OM objects and their value lists.
    pub(super) fn serialize_transform_argument(&self) -> String {
        self.serialize_expression(self.operation().is_some())
    }

    fn serialize_expression(&self, canonical: bool) -> String {
        let text = self.expression(canonical);
        match self.operation() {
            None | Some(Op::Min | Op::Max | Op::Clamp) => text,
            _ => format!("calc({text})"),
        }
    }

    fn nested_expression(&self, canonical: bool) -> String {
        let value = self.expression(canonical);
        if matches!(
            self.operation(),
            Some(Op::Sum | Op::Product | Op::Invert | Op::Negate)
        ) {
            format!("({value})")
        } else {
            value
        }
    }

    fn expression(&self, canonical: bool) -> String {
        if let Some(unit) = self.downcast::<CSSUnitValue>() {
            if canonical {
                let (suffix, factor) = canonical_unit(unit.unit());
                if factor != 1. {
                    return format!("{}{suffix}", unit.number() * factor);
                }
            }
            return unit.serialize().to_string();
        }
        if let Some(negate) = self.downcast::<CSSMathNegate>() {
            let inner = negate.operand().expression(canonical);
            return if negate.operand().is::<CSSUnitValue>() && !inner.starts_with('-') {
                format!("-{inner}")
            } else {
                format!("-({inner})")
            };
        }
        if let Some(invert) = self.downcast::<CSSMathInvert>() {
            return format!("1 / {}", invert.operand().nested_expression(canonical));
        }
        let op = self.operation().unwrap();
        let terms = self.terms().unwrap().entries();
        if matches!(op, Op::Min | Op::Max | Op::Clamp) {
            let name = match op {
                Op::Min => "min",
                Op::Max => "max",
                _ => "clamp",
            };
            let args = terms
                .iter()
                .map(|term| term.expression(canonical))
                .collect::<Vec<_>>()
                .join(", ");
            return format!("{name}({args})");
        }
        let mut result = String::new();
        let mut ordered: Vec<_> = terms.iter().map(|term| &**term).collect();
        if canonical {
            ordered.sort_by_cached_key(|term| match term.downcast::<CSSUnitValue>() {
                Some(unit) => match canonical_unit(unit.unit()).0 {
                    "number" => (0, String::new()),
                    "percent" => (1, String::new()),
                    unit => (2, unit.to_owned()),
                },
                None => (3, String::new()),
            });
        }
        for term in ordered {
            let mut operand = term;
            if !result.is_empty() {
                let product = op == Op::Product;
                if term.operation() == Some(if product { Op::Invert } else { Op::Negate }) {
                    result.push_str(if product { " / " } else { " - " });
                    operand = term.operand().unwrap();
                } else {
                    result.push_str(if product { " * " } else { " + " });
                }
            }
            result.push_str(&operand.nested_expression(canonical));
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
pub(super) fn canonical_unit(unit: &str) -> (&str, f64) {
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
        self.dimension().dictionary()
    }
    fn Equals(&self, values: Vec<Number>) -> bool {
        values.iter().all(|value| match value {
            Number::Double(n) => self
                .downcast::<CSSUnitValue>()
                .is_some_and(|v| v.unit() == "number" && v.number() == **n),
            Number::CSSNumericValue(v) => self.equal_expression(v),
        })
    }
    fn Add(&self, cx: &mut JSContext, values: Vec<Number>) -> Fallible<DomRoot<Self>> {
        self.arithmetic(cx, values, Op::Sum, false)
    }
    fn Sub(&self, cx: &mut JSContext, values: Vec<Number>) -> Fallible<DomRoot<Self>> {
        self.arithmetic(cx, values, Op::Sum, true)
    }
    fn Mul(&self, cx: &mut JSContext, values: Vec<Number>) -> Fallible<DomRoot<Self>> {
        self.arithmetic(cx, values, Op::Product, false)
    }
    fn Div(&self, cx: &mut JSContext, values: Vec<Number>) -> Fallible<DomRoot<Self>> {
        self.arithmetic(cx, values, Op::Product, true)
    }
    fn Min(&self, cx: &mut JSContext, values: Vec<Number>) -> Fallible<DomRoot<Self>> {
        self.arithmetic(cx, values, Op::Min, false)
    }
    fn Max(&self, cx: &mut JSContext, values: Vec<Number>) -> Fallible<DomRoot<Self>> {
        self.arithmetic(cx, values, Op::Max, false)
    }
    fn Parse(
        cx: &mut JSContext,
        window: &crate::dom::window::Window,
        text: USVString,
    ) -> Fallible<DomRoot<Self>> {
        super::cssnumericparser::parse(cx, window, &text.0).ok_or(Error::Syntax(None))
    }

    fn To(&self, cx: &mut JSContext, unit: USVString) -> Fallible<DomRoot<CSSUnitValue>> {
        let unit = unit.0.to_ascii_lowercase();
        if !super::css::is_valid_unit(&unit) {
            return Err(Error::Syntax(None));
        }
        let (canonical, divisor) = canonical_unit(&unit);
        let (value, _) = self
            .reduce()
            .filter(|(_, units)| *units == unit_map(canonical))
            .ok_or_else(|| Error::Type(c"Incompatible CSS units".to_owned()))?;
        let value = Finite::new(value / divisor)
            .ok_or_else(|| Error::Type(c"CSS conversion overflow".to_owned()))?;
        Ok(CSSUnitValue::new(
            cx,
            self.global().as_window(),
            None,
            value,
            &unit,
        ))
    }
}

type UnitMap = BTreeMap<String, i32>;
fn unit_map(unit: &str) -> UnitMap {
    if unit == "number" {
        UnitMap::new()
    } else {
        BTreeMap::from([(unit.to_owned(), 1)])
    }
}
