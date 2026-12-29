/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::SVGLengthBinding::SVGLengthMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::Node;
use crate::dom::node::NodeTraits;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use dom_struct::dom_struct;
use fonts::TypographicMode;
use html5ever::LocalName;
use html5ever::{local_name, ns};
use js::context::JSContext;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_arc::Arc as ServoArc;
use std::cell::Cell;
use style::properties::style_structs::Font;
use style::values::generics::font::LineHeight;

#[dom_struct]
pub(crate) struct SVGLength {
    reflector_: Reflector,
    element: Option<Dom<Element>>,
    standalone_value: Cell<(f32, usize)>,
    #[no_trace]
    name: LocalName,
    read_only: bool,
}

// Indices correspond to the SVG_LENGTHTYPE constants. Relative units need a
// viewport or font context and must not silently convert to user units.
const QUARTER_MM: usize = 11;
const CH: usize = 12;
const LH: usize = 13;
const REM: usize = 14;
const RLH: usize = 15;
const IC: usize = 16;
const UNITS: [&str; 17] = [
    "?", "", "%", "em", "ex", "px", "cm", "mm", "in", "pt", "pc", "q", "ch", "lh", "rem", "rlh",
    "ic",
];

fn parse_length(input: &str) -> Option<(f32, usize)> {
    let input = input.trim().to_ascii_lowercase();
    for (index, suffix) in UNITS.iter().enumerate().skip(1) {
        if let Some(number) = input.strip_suffix(suffix) {
            if let Ok(number) = number.parse::<f32>() {
                if number.is_finite() {
                    return Some((number, index));
                }
            }
        }
    }
    None
}

fn scale(unit: usize) -> Fallible<f32> {
    match unit {
        1 | 5 => Ok(1.0),
        6 => Ok(96.0 / 2.54),
        7 => Ok(96.0 / 25.4),
        8 => Ok(96.0),
        9 => Ok(96.0 / 72.0),
        10 => Ok(16.0),
        QUARTER_MM => Ok(96.0 / 101.6),
        _ => Err(Error::NotSupported(None)),
    }
}

impl SVGLength {
    pub(crate) fn new(
        cx: &mut JSContext,
        element: &Element,
        name: LocalName,
        read_only: bool,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: Some(Dom::from_ref(element)),
                standalone_value: Cell::new((0.0, 1)),
                name,
                read_only,
            }),
            &*element.global(),
        )
    }

    pub(crate) fn standalone(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                element: None,
                standalone_value: Cell::new((0.0, 1)),
                name: LocalName::default(),
                read_only: false,
            }),
            global,
        )
    }

    fn percentage_scale(&self, cx: &mut JSContext) -> Option<f32> {
        let Some(element) = &self.element else {
            return Some(1.0);
        };
        let viewport = element
            .upcast::<Node>()
            .ancestors()
            .find_map(|node| node.downcast::<SVGSVGElement>().map(DomRoot::from_ref))?;
        let root = viewport.upcast::<Element>();
        let view_box = root.get_string_attribute(&local_name!("viewBox"));
        let (width, height) = viewport.view_box_dimensions(&view_box).or_else(|| {
            let bounds = root.upcast::<Node>().content_box(cx)?;
            Some((
                bounds.size.width.to_f32_px(),
                bounds.size.height.to_f32_px(),
            ))
        })?;
        let basis = match &*self.name {
            "x" | "cx" | "rx" | "width" => width,
            "y" | "cy" | "ry" | "height" => height,
            _ => width.hypot(height) / std::f32::consts::SQRT_2,
        };
        Some(basis / 100.0)
    }

    fn unit_scale(&self, cx: &mut JSContext, unit: usize) -> Fallible<f32> {
        match unit {
            2 => self.percentage_scale(cx).ok_or(Error::NotSupported(None)),
            3 | 4 | CH | LH | REM | RLH | IC => {
                // Both getters and setters must observe pending font changes.
                let style = self.element.as_ref().and_then(|element| {
                    if matches!(unit, REM | RLH) {
                        element.owner_document().GetDocumentElement()?.style(cx)
                    } else {
                        element.style(cx)
                    }
                });
                let font = style
                    .as_ref()
                    .map(|style| style.get_font().clone())
                    .unwrap_or_else(Font::initial_values);
                let size = font.font_size.computed_size().px();
                if matches!(unit, 3 | REM) {
                    return Ok(size);
                }
                if matches!(unit, LH | RLH) {
                    match font.line_height {
                        LineHeight::Number(number) => return Ok(size * number.0),
                        LineHeight::Length(length) => return Ok(length.0.px()),
                        LineHeight::Normal => {},
                    }
                }
                let context = self.global().font_context();
                let group = context.font_group(ServoArc::new(font));
                let first = group.first(&context).ok_or(Error::NotSupported(None))?;
                let metrics = first.metrics(TypographicMode::Horizontal);
                Ok(match unit {
                    LH | RLH => metrics.line_height.to_f32_px(),
                    CH => metrics
                        .zero_advance
                        .map(|length| length.to_f32_px())
                        .unwrap_or(size * 0.5),
                    IC => metrics
                        .ic_advance
                        .map(|length| length.to_f32_px())
                        .unwrap_or(size),
                    _ if metrics.x_height.to_f32_px() > 0.0 => metrics.x_height.to_f32_px(),
                    _ => size * 0.5,
                })
            },
            _ => scale(unit),
        }
    }

    fn specified(&self) -> (f32, usize) {
        let Some(element) = &self.element else {
            return self.standalone_value.get();
        };
        let attribute = element.get_string_attribute(&self.name);
        let text = attribute.str();
        if let Some(length) = parse_length(&text) {
            return length;
        }
        // DOM lengths also work on detached nodes before style hints exist.
        let mut parser = cssparser::Parser::new(&text);
        if parser.expect_function_matching("var").is_ok()
            && parser
                .parse_nested_block(|args| -> Result<(), cssparser::ParseError<()>> {
                    let name = args.expect_ident()?;
                    if !name.starts_with("--") || name.len() <= 2 {
                        return Err(args.new_error_for_next_token());
                    }
                    if !args.is_exhausted() {
                        args.expect_comma()?;
                        while args.next_including_whitespace_and_comments().is_ok() {}
                    }
                    Ok(())
                })
                .is_ok()
            && parser.is_exhausted()
        {
            return (0.0, 0);
        }
        (0.0, 1)
    }

    fn ensure_writable(&self) -> Fallible<()> {
        if self.read_only {
            return Err(Error::NoModificationAllowed(None));
        }
        Ok(())
    }

    fn write(&self, cx: &mut JSContext, number: f32, unit: usize) -> Fallible<()> {
        self.ensure_writable()?;
        if !(1..UNITS.len()).contains(&unit) {
            return Err(Error::NotSupported(None));
        }
        if !number.is_finite() {
            return Err(Error::NotSupported(None));
        }
        let Some(element) = &self.element else {
            self.standalone_value.set((number, unit));
            return Ok(());
        };
        // Preserve typed storage, notably the root SVG width and height.
        let text = format!("{}{}", number, UNITS[unit]);
        let parsed = element.parse_attribute(&ns!(), &self.name, text.into());
        element.set_attribute(cx, &self.name, parsed);
        Ok(())
    }
}

impl SVGLengthMethods<crate::DomTypeHolder> for SVGLength {
    fn UnitType(&self) -> u16 {
        let unit = self.specified().1;
        if unit >= QUARTER_MM { 0 } else { unit as u16 }
    }
    fn GetValue(&self, cx: &mut JSContext) -> Fallible<Finite<f32>> {
        let (number, unit) = self.specified();
        Finite::new(number * self.unit_scale(cx, unit.max(1))?).ok_or(Error::NotSupported(None))
    }
    fn SetValue(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.ensure_writable()?;
        let unit = self.specified().1.max(1);
        let factor = self.unit_scale(cx, unit)?;
        self.write(cx, *value / factor, unit)
    }
    fn ValueInSpecifiedUnits(&self) -> Finite<f32> {
        Finite::wrap(self.specified().0)
    }
    fn SetValueInSpecifiedUnits(&self, cx: &mut JSContext, value: Finite<f32>) -> Fallible<()> {
        self.write(cx, *value, self.specified().1.max(1))
    }
    fn ValueAsString(&self) -> DOMString {
        let (number, unit) = self.specified();
        if unit == 0 {
            if let Some(element) = &self.element {
                return element.get_string_attribute(&self.name);
            }
        }
        format!("{}{}", number, UNITS[unit]).into()
    }
    fn SetValueAsString(&self, cx: &mut JSContext, value: DOMString) -> Fallible<()> {
        self.ensure_writable()?;
        let (number, unit) = parse_length(&value.str()).ok_or(Error::Syntax(None))?;
        self.write(cx, number, unit)
    }

    fn NewValueSpecifiedUnits(
        &self,
        cx: &mut JSContext,
        unit: u16,
        value: Finite<f32>,
    ) -> Fallible<()> {
        self.ensure_writable()?;
        if usize::from(unit) >= QUARTER_MM {
            return Err(Error::NotSupported(None));
        }
        self.write(cx, *value, usize::from(unit))
    }

    fn ConvertToSpecifiedUnits(&self, cx: &mut JSContext, unit: u16) -> Fallible<()> {
        self.ensure_writable()?;
        let unit = usize::from(unit);
        if unit >= QUARTER_MM {
            return Err(Error::NotSupported(None));
        }
        let factor = self.unit_scale(cx, unit)?;
        let value = self.GetValue(cx)?;
        self.write(cx, *value / factor, unit)
    }
}
