/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::*;
use crate::css::css::parser_context_for_document;
use crate::dom::bindings::codegen::UnionTypes::StringOrTimelineRangeOffsetOrCSSNumericValue as Boundary;
use crate::dom::cssnumericvalue::CSSNumericValue;
use cssparser::Parser;
use js::conversions::{ConversionResult, FromJSValConvertible, ToJSValConvertible};
use js::gc::HandleValue;
use js::rust::MutableHandleValue;
use script_bindings::codegen::GenericBindings::AnimationBinding::TimelineRangeOffset;
use style::animation::AttachmentRange;
use style::parser::Parse;
use style::stylesheets::CssRuleType;
use style::values::generics::animation::{
    AnimationRangeEnd, AnimationRangeStart, AnimationRangeValue,
};
use style::values::{computed, specified};
use style_traits::{ParsingMode, ToCss};

fn invalid() -> Error {
    Error::Type(c"Invalid animation range boundary".to_owned())
}

fn boundary_text(boundary: &Boundary) -> String {
    match boundary {
        Boundary::String(text) => text.to_string(),
        Boundary::CSSNumericValue(value) => value.serialize_numeric(),
        Boundary::TimelineRangeOffset(dict) => {
            let mut text = dict
                .rangeName
                .as_ref()
                .and_then(|v| v.as_ref())
                .map(|name| name.to_string())
                .unwrap_or_default();
            if let Some(value) = &dict.offset {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&value.serialize_numeric());
            }
            text
        },
    }
}

impl Animation {
    // Use Stylo's grammar for both setters and animate(). Unlike CSS style
    // resolution the script API rejects lengths that require a style context.
    pub(crate) fn set_attachment(&self, value: &Boundary, start: bool) -> Fallible<()> {
        let text = boundary_text(value);
        let mut input = Parser::new(&text);
        let doc = self.global().as_window().Document();
        let url = doc.url().into_url().into();
        let context =
            parser_context_for_document(&doc, CssRuleType::Style, ParsingMode::DEFAULT, &url);
        let specified = if start {
            specified::AnimationRangeStart::parse(&context, &mut input)
                .map_err(|_| invalid())?
                .0
        } else {
            specified::AnimationRangeEnd::parse(&context, &mut input)
                .map_err(|_| invalid())?
                .0
        };
        input.expect_exhausted().map_err(|_| invalid())?;
        let offset = specified.lp.compute_without_context().ok_or_else(invalid)?;
        let boundary = AnimationRangeValue::new(specified.name, offset);
        let mut slot = self.attachment_range.borrow_mut();
        let range = slot.get_or_insert_with(|| AttachmentRange {
            start: computed::AnimationRangeStart::normal(),
            end: computed::AnimationRangeEnd::normal(),
        });
        if start {
            range.start = AnimationRangeStart(boundary);
            self.ignore_css_range_start.set(true);
        } else {
            range.end = AnimationRangeEnd(boundary);
            self.ignore_css_range_end.set(true);
        }
        Ok(())
    }

    pub(super) fn update_attachment(
        &self,
        cx: &mut JSContext,
        input: HandleValue,
        start: bool,
    ) -> Fallible<()> {
        let ConversionResult::Success(boundary) =
            Boundary::from_jsval(cx, input, ()).map_err(|_| Error::JSFailed)?
        else {
            return Err(invalid());
        };
        self.set_attachment(&boundary, start)?;
        self.take_css_control(cx);
        self.sample_clock(cx);
        self.resample(cx);
        Ok(())
    }

    pub(super) fn expose_attachment(
        &self,
        cx: &mut JSContext,
        start: bool,
        out: MutableHandleValue,
    ) {
        self.refresh_css_owner(cx);
        let value = self.attachment_range.borrow().as_ref().map(|r| {
            if start {
                r.start.0.clone()
            } else {
                r.end.0.clone()
            }
        });
        let Some(value) = value.filter(|v| !v.is_normal()) else {
            DOMString::from_static("normal").to_jsval(cx, out);
            return;
        };
        let Some(offset) = typed_offset(cx, self.global().as_window(), &value.lp) else {
            // Preserve expressions such as min() until their Typed OM classes exist.
            DOMString::from(value.lp.to_css_string()).to_jsval(cx, out);
            return;
        };
        let result = TimelineRangeOffset::<crate::DomTypeHolder> {
            rangeName: Some((!value.name.is_none()).then(|| value.name.to_css_string().into())),
            offset: Some(Dom::from_ref(&*offset)),
        };
        result.to_jsval(cx, out);
    }
}

fn typed_offset(
    cx: &mut JSContext,
    window: &Window,
    value: &computed::LengthPercentage,
) -> Option<DomRoot<CSSNumericValue>> {
    use crate::dom::bindings::codegen::Bindings::CSSMathNegateBinding::CSSMathNegateMethods;
    use crate::dom::types::{CSSMathNegate, CSSMathSum};
    use computed::length_percentage::{CalcNode, ComputedLeaf};

    // Move the decimal point on the shortest round-trip spelling of the
    // f32 ratio before exposing a double to Typed OM.
    let percent = |ratio: f32| {
        format!("{ratio}e2")
            .parse::<f64>()
            .unwrap_or_else(|_| f64::from(ratio) * 100.)
    };
    let unit = |cx: &mut JSContext, number, suffix| {
        Some(DomRoot::upcast(CSSUnitValue::new(
            cx,
            window,
            None,
            Finite::new(number)?,
            suffix,
        )))
    };
    if let Some(length) = value.to_length() {
        return unit(cx, f64::from(length.px()), "px");
    }
    if let Some(ratio) = value.to_percentage() {
        return unit(cx, percent(ratio.0), "percent");
    }
    // Inspect the simplified tree directly. Sampling at two widths would
    // incorrectly linearize a min(), max() or clamp() expression.
    let mut pixels = 0.;
    let mut ratio = 0.;
    value
        .try_map_calc_nodes(|node| {
            match node {
                CalcNode::Sum(_) => {},
                CalcNode::Leaf(ComputedLeaf::Length(length)) => pixels += f64::from(length.px()),
                CalcNode::Leaf(ComputedLeaf::Percentage(p)) => ratio += p.get(),
                _ => return Err(()),
            }
            Ok(None)
        })
        .ok()?;
    let percentage = unit(cx, percent(ratio), "percent")?;
    let mut length = unit(cx, pixels.abs(), "px")?;
    if pixels < 0. {
        length = DomRoot::upcast(CSSMathNegate::Constructor(
            cx,
            window,
            None,
            TimeValue::CSSNumericValue(length),
        ));
    }
    CSSMathSum::new(cx, window, None, &[percentage, length])
        .ok()
        .map(DomRoot::upcast)
}
