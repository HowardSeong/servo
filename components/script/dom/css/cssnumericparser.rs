/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Parse the arithmetic subset of CSS numeric expressions into live Typed OM values.
use crate::dom::bindings::codegen::Bindings::CSSMathInvertBinding::CSSMathInvertMethods;
use crate::dom::bindings::codegen::Bindings::CSSMathNegateBinding::CSSMathNegateMethods;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Number;
use crate::dom::types::{
    CSSMathClamp, CSSMathInvert, CSSMathMax, CSSMathMin, CSSMathNegate, CSSMathProduct, CSSMathSum,
    CSSNumericValue, CSSUnitValue, Window,
};
use cssparser::{Parser, Token};
use js::context::JSContext;
use script_bindings::inheritance::Castable;
use script_bindings::root::DomRoot;

type Numeric = DomRoot<CSSNumericValue>;

pub(super) fn parse(cx: &mut JSContext, window: &Window, text: &str) -> Option<Numeric> {
    let mut input = Parser::new(text);
    let value = atom(cx, window, &mut input, 0)?;
    input.expect_exhausted().ok()?;
    Some(value)
}

fn atom(cx: &mut JSContext, window: &Window, input: &mut Parser, depth: u32) -> Option<Numeric> {
    if depth > 64 {
        return None;
    }
    input.skip_whitespace();
    let start = input.position();
    let name = match input.next().ok()? {
        Token::Function(name) => name.to_ascii_lowercase(),
        Token::ParenthesisBlock if depth > 0 => String::new(),
        Token::Number { .. } | Token::Percentage { .. } | Token::Dimension { .. } => {
            let unit = CSSUnitValue::parse_unit(cx, window, input.slice_from(start))?;
            if depth > 0 {
                let (canonical, ratio) = super::cssnumericvalue::canonical_unit(unit.unit());
                if ratio != 1. {
                    return unit
                        .upcast::<CSSNumericValue>()
                        .unit_result(cx, unit.number() * ratio, canonical)
                        .ok();
                }
            }
            return Some(DomRoot::upcast(unit));
        },
        _ => return None,
    };
    let values = input
        .parse_nested_block(|block| {
            block.parse_comma_separated(|arg| {
                sum(cx, window, arg, depth + 1).ok_or_else(|| arg.new_error_for_next_token::<()>())
            })
        })
        .ok()?;
    match name.as_str() {
        "" | "calc" if values.len() == 1 => {
            if name == "calc" && values[0].is::<CSSUnitValue>() {
                Some(DomRoot::upcast(
                    CSSMathSum::new(cx, window, None, &values).ok()?,
                ))
            } else {
                values.into_iter().next()
            }
        },
        "min" => Some(DomRoot::upcast(
            CSSMathMin::new(cx, window, None, &values).ok()?,
        )),
        "max" => Some(DomRoot::upcast(
            CSSMathMax::new(cx, window, None, &values).ok()?,
        )),
        "clamp" if values.len() == 3 => Some(DomRoot::upcast(
            CSSMathClamp::new(cx, window, None, &values).ok()?,
        )),
        _ => None,
    }
}

fn product(cx: &mut JSContext, window: &Window, input: &mut Parser, depth: u32) -> Option<Numeric> {
    let mut factors = vec![atom(cx, window, input, depth)?];
    loop {
        let inverse = if input.try_parse(|p| p.expect_delim('*')).is_ok() {
            false
        } else if input.try_parse(|p| p.expect_delim('/')).is_ok() {
            true
        } else {
            break;
        };
        let value = atom(cx, window, input, depth)?;
        factors.push(if inverse {
            DomRoot::upcast(CSSMathInvert::Constructor(
                cx,
                window,
                None,
                Number::CSSNumericValue(value),
            ))
        } else {
            value
        });
    }
    if factors.len() == 1 {
        return factors.pop();
    }
    Some(DomRoot::upcast(
        CSSMathProduct::new(cx, window, None, &factors).ok()?,
    ))
}

fn sum(cx: &mut JSContext, window: &Window, input: &mut Parser, depth: u32) -> Option<Numeric> {
    let mut terms = vec![product(cx, window, input, depth)?];
    while !input.is_exhausted() {
        input.expect_whitespace().ok()?;
        let negative = match input.next().ok()? {
            Token::Delim('+') => false,
            Token::Delim('-') => true,
            _ => return None,
        };
        input.expect_whitespace().ok()?;
        let value = product(cx, window, input, depth)?;
        terms.push(if negative {
            DomRoot::upcast(CSSMathNegate::Constructor(
                cx,
                window,
                None,
                Number::CSSNumericValue(value),
            ))
        } else {
            value
        });
    }
    if terms.len() == 1 {
        return terms.pop();
    }
    if let Some(first) = terms[0].downcast::<CSSUnitValue>()
        && terms.iter().all(|term| {
            term.downcast::<CSSUnitValue>()
                .is_some_and(|v| v.unit() == first.unit())
        })
    {
        let total = terms
            .iter()
            .map(|term| term.downcast::<CSSUnitValue>().unwrap().number())
            .sum();
        return terms[0].unit_result(cx, total, first.unit()).ok();
    }
    Some(DomRoot::upcast(
        CSSMathSum::new(cx, window, None, &terms).ok()?,
    ))
}
