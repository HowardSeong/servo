/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Reify a validated declaration without flattening its transform functions.
use crate::dom::bindings::codegen::Bindings::CSSMatrixComponentBinding::{
    CSSMatrixComponentMethods, CSSMatrixComponentOptions,
};
use crate::dom::bindings::codegen::Bindings::CSSPerspectiveBinding::CSSPerspectiveMethods;
use crate::dom::bindings::codegen::Bindings::CSSRotateBinding::CSSRotateMethods;
use crate::dom::bindings::codegen::Bindings::CSSScaleBinding::CSSScaleMethods;
use crate::dom::bindings::codegen::Bindings::CSSSkewBinding::CSSSkewMethods;
use crate::dom::bindings::codegen::Bindings::CSSSkewXBinding::CSSSkewXMethods;
use crate::dom::bindings::codegen::Bindings::CSSSkewYBinding::CSSSkewYMethods;
use crate::dom::bindings::codegen::Bindings::CSSTransformValueBinding::CSSTransformValueMethods;
use crate::dom::bindings::codegen::Bindings::CSSTranslateBinding::CSSTranslateMethods;
use crate::dom::bindings::codegen::UnionTypes::{
    CSSNumericValueOrCSSKeywordValueOrUSVString as Length, DoubleOrCSSNumericValue as Number,
};
use crate::dom::types::{
    CSSMatrixComponent, CSSNumericValue, CSSPerspective, CSSRotate, CSSScale, CSSSkew, CSSSkewX,
    CSSSkewY, CSSTransformComponent, CSSTransformValue, CSSTranslate, CSSUnitValue, DOMMatrix,
    Window,
};
use cssparser::Parser;
use js::context::JSContext;
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::root::DomRoot;
use script_bindings::str::USVString;

pub(super) fn parse(
    cx: &mut JSContext,
    window: &Window,
    text: &str,
) -> Option<DomRoot<CSSTransformValue>> {
    let mut parser = Parser::new(text);
    let mut transforms = Vec::new();
    while !parser.is_exhausted() {
        let name = parser.expect_function().ok()?.to_ascii_lowercase();
        let args = parser
            .parse_nested_block(|block| {
                block.parse_comma_separated(|p| {
                    let start = p.position();
                    while p.next_including_whitespace_and_comments().is_ok() {}
                    Ok::<_, cssparser::ParseError<()>>(p.slice_from(start).trim().to_owned())
                })
            })
            .ok()?;
        transforms.push(component(cx, window, &name, &args)?);
    }
    CSSTransformValue::Constructor(cx, window, None, transforms).ok()
}

fn component(
    cx: &mut JSContext,
    window: &Window,
    name: &str,
    args: &[String],
) -> Option<DomRoot<CSSTransformComponent>> {
    let number = |n| Number::Double(Finite::new(n).unwrap());
    let numeric =
        |cx: &mut JSContext, text: &str, default: &str| -> Option<DomRoot<CSSNumericValue>> {
            let v = super::cssnumericparser::parse(cx, window, text)?;
            if v.downcast::<CSSUnitValue>()
                .is_some_and(|u| u.unit() == "number" && u.number() == 0.)
                && default != "number"
            {
                return Some(DomRoot::upcast(CSSUnitValue::new(
                    cx,
                    window,
                    None,
                    Finite::new(0.).unwrap(),
                    default,
                )));
            }
            Some(v)
        };
    let arg = |i: usize| args.get(i).map(String::as_str);
    let first = arg(0)?;
    let axis = |cx: &mut JSContext, value: &str| -> Option<Number> {
        let value = numeric(cx, value, "number")?;
        if let Some(unit) = value.downcast::<CSSUnitValue>()
            && unit.unit() == "percent"
        {
            return Some(number(unit.number() / 100.));
        }
        Some(Number::CSSNumericValue(value))
    };
    Some(match name {
        "translate" | "translate3d" | "translatex" | "translatey" | "translatez" => {
            let (x, y, z) = match name {
                "translatey" => ("0", first, None),
                "translatez" => ("0", "0", Some(first)),
                _ => (first, arg(1).unwrap_or("0"), arg(2)),
            };
            let x = numeric(cx, x, "px")?;
            let y = numeric(cx, y, "px")?;
            let z = match z {
                Some(z) => Some(numeric(cx, z, "px")?),
                None => None,
            };
            DomRoot::upcast(CSSTranslate::Constructor(cx, window, None, &x, &y, z.as_deref()).ok()?)
        },
        "scale" | "scale3d" | "scalex" | "scaley" | "scalez" => {
            let (x, y, z) = match name {
                "scalex" => (first, "1", None),
                "scaley" => ("1", first, None),
                "scalez" => ("1", "1", Some(first)),
                _ => (first, arg(1).unwrap_or(first), arg(2)),
            };
            let x = axis(cx, x)?;
            let y = axis(cx, y)?;
            let z = match z {
                Some(z) => Some(axis(cx, z)?),
                None => None,
            };
            DomRoot::upcast(CSSScale::Constructor(cx, window, None, x, y, z).ok()?)
        },
        "rotate" | "rotatex" | "rotatey" | "rotatez" | "rotate3d" => {
            let angle = numeric(cx, args.last()?, "deg")?;
            let rotation = if name == "rotate" {
                CSSRotate::Constructor(cx, window, None, &angle)
            } else {
                let (x, y, z) = match name {
                    "rotatex" => (number(1.), number(0.), number(0.)),
                    "rotatey" => (number(0.), number(1.), number(0.)),
                    "rotatez" => (number(0.), number(0.), number(1.)),
                    _ => (axis(cx, first)?, axis(cx, arg(1)?)?, axis(cx, arg(2)?)?),
                };
                CSSRotate::Constructor_(cx, window, None, x, y, z, &angle)
            };
            DomRoot::upcast(rotation.ok()?)
        },
        "skew" | "skewx" | "skewy" => {
            let angle = numeric(cx, first, "deg")?;
            match name {
                "skewx" => DomRoot::upcast(CSSSkewX::Constructor(cx, window, None, &angle).ok()?),
                "skewy" => DomRoot::upcast(CSSSkewY::Constructor(cx, window, None, &angle).ok()?),
                _ => {
                    let y = numeric(cx, arg(1).unwrap_or("0"), "deg")?;
                    DomRoot::upcast(CSSSkew::Constructor(cx, window, None, &angle, &y).ok()?)
                },
            }
        },
        "perspective" => {
            let value = if first.eq_ignore_ascii_case("none") {
                Length::USVString(USVString(first.to_owned()))
            } else {
                Length::CSSNumericValue(numeric(cx, first, "px")?)
            };
            DomRoot::upcast(CSSPerspective::Constructor(cx, window, None, value).ok()?)
        },
        "matrix" | "matrix3d" => {
            let entries = args
                .iter()
                .map(|s| s.parse::<f64>().ok().filter(|n| n.is_finite()))
                .collect::<Option<Vec<_>>>()?;
            let (two, m) = crate::dom::dommatrixreadonly::entries_to_matrix(&entries).ok()?;
            let matrix = DOMMatrix::new(cx, window.upcast(), two, m);
            DomRoot::upcast(CSSMatrixComponent::Constructor(
                cx,
                window,
                None,
                matrix.upcast(),
                &CSSMatrixComponentOptions::empty(),
            ))
        },
        _ => return None,
    })
}
