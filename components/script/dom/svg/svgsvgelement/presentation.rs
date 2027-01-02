// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The rasterizer of SVG images only sees the SVG subtree. It knows nothing of the values that
//! the subtree inherits from the document, nor of the style sheets outside it. Write the computed
//! values that matter for painting on the copy that it gets.

use html5ever::{LocalName, local_name};
use js::context::JSContext;
use style::attr::AttrValue;
use style::color::{AbsoluteColor, ColorSpace};
use style::computed_values::visibility::T as Visibility;
use style::properties::generated::LonghandId;
use style::properties::{ComputedValues, PropertyDeclarationId};
use style::values::computed::SVGPaint;
use style::values::generics::svg::{SVGPaintFallback, SVGPaintKind};
use style_traits::ToCss;

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::element::Element;

const INHERITED: [(LonghandId, &str); 9] = [
    (LonghandId::FillOpacity, "1"),
    (LonghandId::FillRule, "nonzero"),
    (LonghandId::StrokeDasharray, "none"),
    (LonghandId::StrokeDashoffset, "0px"),
    (LonghandId::StrokeLinecap, "butt"),
    (LonghandId::StrokeLinejoin, "miter"),
    (LonghandId::StrokeMiterlimit, "4"),
    (LonghandId::StrokeOpacity, "1"),
    (LonghandId::StrokeWidth, "1px"),
];

fn color(color: AbsoluteColor) -> String {
    let color = color.to_color_space(ColorSpace::Srgb);
    let [r, g, b] = [color.components.0, color.components.1, color.components.2]
        .map(|value| (value.clamp(0., 1.) * 255.).round());
    format!("rgba({r}, {g}, {b}, {})", color.alpha.clamp(0., 1.))
}

fn paint(style: &ComputedValues, paint: &SVGPaint) -> Option<String> {
    Some(match &paint.kind {
        SVGPaintKind::None => "none".into(),
        // Shapes that are used elsewhere take the color of that place.
        SVGPaintKind::Color(value) if value.is_currentcolor() => "currentColor".into(),
        SVGPaintKind::Color(value) => color(style.resolve_color(value)),
        SVGPaintKind::PaintServer(url) => {
            let url = url.to_css_string();
            let fragment = url.rsplit_once('#')?.1.trim_end_matches(['"', ')']);
            let fallback = match &paint.fallback {
                SVGPaintFallback::Unset => String::new(),
                SVGPaintFallback::None => " none".into(),
                SVGPaintFallback::Color(value) => {
                    format!(" {}", color(style.resolve_color(value)))
                },
            };
            format!("url(#{fragment}){fallback}")
        },
        SVGPaintKind::ContextFill => "context-fill".into(),
        SVGPaintKind::ContextStroke => "context-stroke".into(),
    })
}

fn is_graphics(name: &str) -> bool {
    matches!(
        name,
        "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "image" | "use"
            | "switch" | "svg"
    )
}

/// Write the values that the rasterizer cannot find out by itself. Inherited values are only
/// written where they change, so that shapes inside `<use>` still inherit from it.
pub(super) fn write_computed_style(
    cx: &mut JSContext,
    source: &Element,
    parent: Option<&Element>,
    target: &Element,
    has_style_sheet: bool,
    for_paint: bool,
) {
    let Some(style) = source.style_without_reflow() else {
        return;
    };
    let parent = parent.and_then(|parent| parent.style_without_reflow());
    let parent = parent.as_deref();
    let mut values: Vec<(&'static str, String)> = Vec::new();
    let svg = style.get_inherited_svg();
    let parent_svg = parent.map(|parent| parent.get_inherited_svg());
    if parent_svg.is_none_or(|parent| parent != svg) {
        if parent_svg.is_none_or(|parent| parent.fill != svg.fill) &&
            let Some(value) = paint(&style, &svg.fill)
        {
            values.push(("fill", value));
        }
        if parent_svg.is_none_or(|parent| parent.stroke != svg.stroke) &&
            let Some(value) = paint(&style, &svg.stroke)
        {
            values.push(("stroke", value));
        }
        for (property, initial) in INHERITED {
            let id = PropertyDeclarationId::Longhand(property);
            let value = style.computed_value_to_string(id);
            let inherited = parent.map_or_else(
                || initial.to_owned(),
                |parent| parent.computed_value_to_string(id),
            );
            if value != inherited {
                values.push((property.name(), value));
            }
        }
    }
    if for_paint {
        let text_color = style.get_inherited_text().color;
        if parent.is_none_or(|parent| parent.get_inherited_text().color != text_color) {
            values.push(("color", color(text_color)));
        }
        let visibility = style.get_inherited_box().visibility;
        if parent.map_or(Visibility::Visible, |parent| parent.get_inherited_box().visibility) !=
            visibility
        {
            values.push(("visibility", visibility.to_css_string()));
        }
        // The box of the outer element is not part of the image.
        if parent.is_some() {
            let opacity = style.get_effects().opacity;
            if opacity != 1. {
                values.push(("opacity", opacity.to_string()));
            }
            if is_graphics(source.local_name()) && style.get_display().is_none() {
                values.push(("display", "none".into()));
            }
        }
    }
    if values.is_empty() {
        return;
    }
    // The rasterizer prefers the declarations inside the subtree to attributes.
    let inline = target.GetAttribute("style".into());
    if has_style_sheet || inline.is_some() {
        // The parser of the rasterizer stops at empty declarations.
        let inline = inline.map(String::from).unwrap_or_default();
        let mut text = inline.trim().trim_end_matches(';').to_owned();
        for (name, value) in values {
            let separator = if text.is_empty() { "" } else { ";" };
            text.push_str(&format!("{separator}{name}:{value}!important"));
        }
        target.set_attribute(cx, &local_name!("style"), AttrValue::String(text.into()));
        return;
    }
    for (name, value) in values {
        target.set_attribute(cx, &LocalName::from(name), AttrValue::String(value.into()));
    }
}
