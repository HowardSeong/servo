/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::ScrollTimelineBinding::ScrollTimelineMethods;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::node::NodeTraits;
use app_units::Au;
use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use layout_api::BoxAreaType;
use script_bindings::codegen::GenericBindings::ScrollTimelineBinding::ScrollAxis;
use script_bindings::codegen::GenericBindings::ViewTimelineBinding::ViewTimelineOptions;
use script_bindings::reflector::reflect_dom_object_with_proto;
use style::animation::AttachmentRange;
use style::parser::Parse;
use style::selector_parser::PseudoElement;
use style::stylesheets::CssRuleType;
use style::values::specified::animation::TimelineRangeName;
use style::values::{computed, specified};
use style_traits::ParsingMode;

use crate::css::css::parser_context_for_document;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::ViewTimelineBinding::ViewTimelineMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::codegen::UnionTypes::{
    StringOrCSSNumericValue as Item, StringOrStringOrCSSNumericValueSequence as Input,
};
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::types::{CSSNumericValue, CSSUnitValue, Element, Node, ScrollTimeline, Window};

pub(crate) type Insets = [Option<computed::LengthPercentage>; 2];

#[derive(PartialEq)]
pub(crate) struct ViewOptions {
    pub insets: Insets,
    pub pseudo: Option<PseudoElement>,
}

#[dom_struct]
pub(crate) struct ViewTimeline {
    timeline: ScrollTimeline,
    subject: Option<Dom<Element>>,
    #[no_trace]
    #[ignore_malloc_size_of = "Stylo length values"]
    options: ViewOptions,
}

pub(crate) struct ViewGeometry {
    pub offset: f64,
    pub(crate) scroll_extent: f64,
    pub start: f64,
    pub end: f64,
    contain_start: f64,
    contain_end: f64,
    entry_crossing_end: f64,
    exit_crossing_start: f64,
}

impl ViewGeometry {
    pub(crate) fn interval(&self, name: TimelineRangeName) -> (f64, f64) {
        use TimelineRangeName::*;
        let cover = self.end - self.start;
        match name {
            Scroll => (-self.start, self.scroll_extent - self.start),
            Contain => (self.contain_start, self.contain_end),
            Entry => (0., self.contain_start),
            Exit => (self.contain_end, cover),
            EntryCrossing => (0., self.entry_crossing_end),
            ExitCrossing => (self.exit_crossing_start, cover),
            _ => (0., cover),
        }
    }

    pub(crate) fn keyframe_intervals(
        &self,
        start: f64,
        end: f64,
    ) -> Option<style::animation::KeyframeIntervals> {
        use TimelineRangeName::*;
        if end <= start {
            return Option::None;
        }
        let names = [Cover, Contain, Entry, Exit, EntryCrossing, ExitCrossing, Scroll];
        Some(style::animation::KeyframeIntervals(names.map(|name| {
            let (first, last) = self.interval(name);
            (name, (first - start) / (end - start), (last - start) / (end - start))
        })))
    }

    pub(crate) fn bounds(&self, range: &AttachmentRange) -> (f64, f64) {
        let resolve = |name, lp: &computed::LengthPercentage| {
            let (start, end) = self.interval(name);
            // Avoid rounding exact edges through a second f32 conversion.
            if let Some(percent) = lp.to_percentage() {
                if percent.0 == 1. {
                    return end;
                }
                return start + (end - start) * f64::from(percent.0);
            }
            start + f64::from(lp.resolve(computed::Length::new((end - start) as f32)).px())
        };
        (
            resolve(range.start.0.name, &range.start.0.lp),
            resolve(range.end.0.name, &range.end.0.lp),
        )
    }
}

fn invalid() -> Error {
    Error::Type(c"Invalid view timeline inset".to_owned())
}

fn parse_insets(window: &Window, input: &Input) -> Fallible<Insets> {
    let text = match input {
        Input::String(text) => text.to_string(),
        Input::StringOrCSSNumericValueSequence(items) => {
            if !(1..=2).contains(&items.len()) {
                return Err(invalid());
            }
            let mut tokens = Vec::new();
            for item in items {
                tokens.push(match item {
                    Item::String(text) if text.str().eq_ignore_ascii_case("auto") => {
                        "auto".to_owned()
                    },
                    Item::CSSNumericValue(value) => value.serialize_numeric(),
                    _ => return Err(invalid()),
                });
            }
            tokens.join(" ")
        },
    };
    let document = window.Document();
    let url = document.url().into_url().into();
    let context =
        parser_context_for_document(&document, CssRuleType::Style, ParsingMode::DEFAULT, &url);
    let mut parser = Parser::new(&text);
    let read = |parser: &mut Parser<'_>| {
        if parser
            .try_parse(|p| p.expect_ident_matching("auto"))
            .is_ok()
        {
            return Ok(None);
        }
        let length = specified::LengthPercentage::parse(&context, parser).map_err(|_| invalid())?;
        Ok(Some(length.compute_without_context().ok_or_else(invalid)?))
    };
    let first = read(&mut parser)?;
    let last = if parser.is_exhausted() {
        first.clone()
    } else {
        read(&mut parser)?
    };
    parser.expect_exhausted().map_err(|_| invalid())?;
    Ok([first, last])
}

impl ViewTimeline {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        subject: Option<Dom<Element>>,
        axis: ScrollAxis,
        options: ViewOptions,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                timeline: ScrollTimeline::new_inherited(None, axis),
                subject,
                options,
            }),
            window,
            proto,
        )
    }

    pub(crate) fn matches(
        &self,
        subject: &Element,
        axis: ScrollAxis,
        options: &ViewOptions,
    ) -> bool {
        self.subject.as_deref() == Some(subject)
            && self.timeline.Axis() == axis
            && &self.options == options
    }

    pub(crate) fn source(&self, cx: &mut JSContext) -> Option<DomRoot<Element>> {
        Self::source_for(
            cx,
            self.subject.as_deref()?,
            self.options.pseudo.clone(),
            self.timeline.Axis(),
        )
        .map(|source| source.element)
    }
    fn source_for(
        cx: &mut JSContext,
        subject: &Element,
        pseudo: Option<PseudoElement>,
        axis: ScrollAxis,
    ) -> Option<crate::dom::scrolltimeline::ScrollSource> {
        subject.style(cx)?;
        let node = subject.upcast::<Node>();
        if !node.is_connected() {
            return None;
        }
        // Inner SVG graphics share one CSS layout box. Follow the containing
        // block chain from the outer viewport, not the graphics element.
        let viewport = node.outer_svg_viewport();
        let node = viewport.as_deref().map_or(node, |svg| svg.upcast::<Node>());
        node.border_box_without_reflow()?;
        crate::dom::scrolltimeline::nearest_scroller(cx, node, pseudo.is_some(), axis)
    }

    pub(crate) fn measure(&self, cx: &mut JSContext) -> Option<ViewGeometry> {
        Self::measure_for(
            cx,
            self.subject.as_deref()?,
            self.timeline.Axis(),
            &self.options,
        )
    }

    pub(crate) fn measure_for(
        cx: &mut JSContext,
        subject: &Element,
        axis: ScrollAxis,
        options: &ViewOptions,
    ) -> Option<ViewGeometry> {
        let scroll = Self::source_for(cx, subject, options.pseudo.clone(), axis)?;
        let axis = scroll.resolved.unwrap_or(axis);
        let source = scroll.element;
        let node = source.upcast::<Node>();
        let root = node.owner_doc().GetScrollingElement(cx).as_deref() == Some(&*source);
        let style = source.style_without_reflow()?;
        let mode = style.writing_mode;
        let horizontal = match axis {
            ScrollAxis::X => true,
            ScrollAxis::Y => false,
            ScrollAxis::Inline => !mode.is_vertical(),
            ScrollAxis::Block => mode.is_vertical(),
        };
        let reverse = if horizontal {
            if mode.is_vertical() {
                mode.is_vertical_rl()
            } else {
                !mode.is_bidi_ltr()
            }
        } else {
            mode.is_vertical() && !mode.is_inline_tb()
        };
        let window = node.owner_window();
        let subject_node = subject.upcast::<Node>();
        let subject_box = if options.pseudo.is_none()
            && let Some(svg) = subject_node.outer_svg_viewport()
        {
            let area = svg.graphics_viewport_area(cx, subject_node)?;
            window.timeline_box_after_reflow(svg.upcast(), None, area)?
        } else {
            window.timeline_box_after_reflow(
                subject_node,
                options.pseudo.clone(),
                BoxAreaType::Border,
            )?
        };
        let rect = subject_box.rect;
        let (origin, size) = if horizontal {
            (rect.origin.x, rect.size.width)
        } else {
            (rect.origin.y, rect.size.height)
        };
        let origin = origin + Au::from_f64_px(scroll.origin_shift);
        let (port_start, port_size) = if root {
            (
                Au(0),
                Au::from_px(if horizontal {
                    source.ClientWidth(cx)
                } else {
                    source.ClientHeight(cx)
                }),
            )
        } else {
            let port = window
                .timeline_box_after_reflow(node, None, BoxAreaType::Scrollport)?
                .rect;
            if horizontal {
                (port.origin.x, port.size.width)
            } else {
                (port.origin.y, port.size.height)
            }
        };
        // A view can have nonzero visibility bounds even on a stationary axis.
        let (offset, scroll_extent) =
            crate::dom::scrolltimeline::scroll_frame(cx, node, root, horizontal)
                .unwrap_or_default();
        let padding = style.get_padding();
        let mut defaults = if horizontal {
            [&padding.scroll_padding_left, &padding.scroll_padding_right]
        } else {
            [&padding.scroll_padding_top, &padding.scroll_padding_bottom]
        };
        if reverse {
            defaults.swap(0, 1)
        }
        let inset = |index: usize| {
            options.insets[index]
                .as_ref()
                .map(|value| value.to_used_value(port_size))
                .or_else(|| defaults[index].to_used_value(port_size))
                .unwrap_or_default()
                .to_f64_px()
        };
        let position = if reverse {
            port_start + port_size - origin - size
        } else {
            origin - port_start
        };
        let start = position.to_f64_px() - port_size.to_f64_px() + inset(1);
        let end = (position + size).to_f64_px() - inset(0);
        let entry_end = start + size.to_f64_px();
        let exit_start = end - size.to_f64_px();

        // Invert sticky positioning from the innermost frame outward. A
        // coincident edge can stay there for an interval of scroll offsets.
        // Containment uses the outer endpoints, crossing uses the inner ones.
        // A block inside a split inline can be attached to an empty line
        // fragment. Its border box still occupies room in the containing block.
        let split_inline = !subject_box.sticky.is_empty()
            && options.pseudo.is_none()
            && subject
                .upcast::<Node>()
                .GetParentElement()
                .and_then(|parent| parent.style_without_reflow())
                .is_some_and(|style| {
                    style.get_box().display.is_inline_flow()
                        && style.get_box().position == style::computed_values::position::T::Sticky
                });
        let crossing = |mut distance: f64, latest: bool| {
            for (index, frame) in subject_box.sticky.iter().enumerate() {
                let (near, far, low, high, bounds) = if horizontal {
                    (
                        frame.frame_rect.min.x,
                        frame.frame_rect.max.x,
                        frame.margins.left,
                        frame.margins.right,
                        &frame.horizontal_offset_bounds,
                    )
                } else {
                    (
                        frame.frame_rect.min.y,
                        frame.frame_rect.max.y,
                        frame.margins.top,
                        frame.margins.bottom,
                        &frame.vertical_offset_bounds,
                    )
                };
                let port = port_size.to_f64_px();
                let (start_edge, end_edge, start_inset, end_inset, min, max) = if reverse {
                    (
                        port - f64::from(far),
                        port - f64::from(near),
                        high,
                        low,
                        -bounds.max,
                        -bounds.min,
                    )
                } else {
                    (
                        f64::from(near),
                        f64::from(far),
                        low,
                        high,
                        bounds.min,
                        bounds.max,
                    )
                };
                let (min, max) = if split_inline && index == 0 && near == far {
                    let before = (start_edge - position.to_f64_px()).max(0.) as f32;
                    let after = ((position + size).to_f64_px() - end_edge).max(0.) as f32;
                    ((min + before).min(0.), (max - after).max(0.))
                } else {
                    (min, max)
                };
                if start_inset.is_some_and(|inset| {
                    let stop = start_edge - f64::from(inset);
                    distance > stop || (latest && distance == stop)
                }) {
                    distance += f64::from(max);
                } else if end_inset.is_some_and(|inset| {
                    let stop = end_edge - port + f64::from(inset);
                    distance < stop || (!latest && distance == stop)
                }) {
                    distance += f64::from(min);
                }
            }
            distance
        };
        let start = crossing(start, false);
        Some(ViewGeometry {
            offset,
            scroll_extent,
            start,
            end: crossing(end, true),
            contain_start: crossing(entry_end.min(exit_start), false) - start,
            contain_end: crossing(entry_end.max(exit_start), true) - start,
            entry_crossing_end: crossing(entry_end, false) - start,
            exit_crossing_start: crossing(exit_start, true) - start,
        })
    }

    fn pixels(&self, cx: &mut JSContext, value: f64) -> Option<DomRoot<CSSNumericValue>> {
        Some(DomRoot::upcast(CSSUnitValue::new(
            cx,
            self.global().as_window(),
            None,
            Finite::new(value)?,
            "px",
        )))
    }
}

impl ViewTimelineMethods<crate::DomTypeHolder> for ViewTimeline {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        options: &ViewTimelineOptions<crate::DomTypeHolder>,
    ) -> Fallible<DomRoot<Self>> {
        let insets = parse_insets(window, &options.inset)?;
        Ok(Self::new(
            cx,
            window,
            proto,
            options.subject.clone(),
            options.axis,
            ViewOptions {
                insets,
                pseudo: None,
            },
        ))
    }
    fn GetCurrentTime(
        &self,
        cx: &mut JSContext,
        range: script_bindings::str::DOMString,
    ) -> Option<DomRoot<CSSNumericValue>> {
        let (offset, _, view) = self.timeline.geometry(cx)?;
        let input = range.str();
        let name = Parser::new(&input)
            .parse_entirely(TimelineRangeName::parse)
            .ok()?;
        let (start, end) = view?.interval(name);
        let progress = (offset - start) / (end - start);
        let value = Finite::new(progress * 100.)?;
        Some(DomRoot::upcast(CSSUnitValue::new(
            cx,
            self.global().as_window(),
            None,
            value,
            "percent",
        )))
    }

    fn GetSubject(&self) -> Option<DomRoot<Element>> {
        self.subject.as_ref().map(Dom::as_rooted)
    }
    fn GetStartOffset(&self, cx: &mut JSContext) -> Option<DomRoot<CSSNumericValue>> {
        let value = self.measure(cx)?.start;
        self.pixels(cx, value)
    }
    fn GetEndOffset(&self, cx: &mut JSContext) -> Option<DomRoot<CSSNumericValue>> {
        let value = self.measure(cx)?.end;
        self.pixels(cx, value)
    }
}
