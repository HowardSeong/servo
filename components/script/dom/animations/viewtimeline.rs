/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::ScrollTimelineBinding::ScrollTimelineMethods;
use crate::dom::bindings::reflector::DomGlobal;
use app_units::Au;
use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::codegen::GenericBindings::ScrollTimelineBinding::ScrollAxis;
use script_bindings::codegen::GenericBindings::ViewTimelineBinding::ViewTimelineOptions;
use script_bindings::reflector::reflect_dom_object_with_proto;
use style::animation::AttachmentRange;
use style::parser::Parse;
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

#[dom_struct]
pub(crate) struct ViewTimeline {
    timeline: ScrollTimeline,
    subject: Option<Dom<Element>>,
    #[no_trace]
    #[ignore_malloc_size_of = "Stylo length values"]
    insets: Insets,
}

pub(crate) struct ViewGeometry {
    pub offset: f64,
    pub start: f64,
    pub end: f64,
    subject_size: f64,
}

impl ViewGeometry {
    fn interval(&self, name: TimelineRangeName) -> (f64, f64) {
        use TimelineRangeName::*;
        let cover = self.end - self.start;
        let port = cover - self.subject_size;
        let first = port.min(self.subject_size);
        let last = port.max(self.subject_size);
        match name {
            Contain => (first, last),
            Entry => (0., first),
            Exit => (last, cover),
            EntryCrossing => (0., self.subject_size),
            ExitCrossing => (port, cover),
            _ => (0., cover),
        }
    }

    pub(crate) fn bounds(&self, range: &AttachmentRange) -> (f64, f64) {
        let resolve = |name, lp: &computed::LengthPercentage| {
            let (start, end) = self.interval(name);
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
                    Item::CSSNumericValue(value) => value
                        .downcast::<CSSUnitValue>()
                        .ok_or_else(invalid)?
                        .serialize()
                        .to_string(),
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
        insets: Insets,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                timeline: ScrollTimeline::new_inherited(None, axis),
                subject,
                insets,
            }),
            window,
            proto,
        )
    }

    pub(crate) fn matches(&self, subject: &Element, axis: ScrollAxis, insets: &Insets) -> bool {
        self.subject.as_deref() == Some(subject)
            && self.timeline.Axis() == axis
            && &self.insets == insets
    }

    pub(crate) fn source(&self, cx: &mut JSContext) -> Option<DomRoot<Element>> {
        Self::source_for(cx, self.subject.as_deref()?)
    }
    fn source_for(cx: &mut JSContext, subject: &Element) -> Option<DomRoot<Element>> {
        subject.style(cx)?;
        let node = subject.upcast::<Node>();
        if !node.is_connected() || node.border_box_without_reflow().is_none() {
            return None;
        }
        std::iter::successors(node.containing_block_node_without_reflow(), |ancestor| {
            ancestor.containing_block_node_without_reflow()
        })
        .filter_map(|node| node.downcast::<Element>().map(DomRoot::from_ref))
        .find(|element| element.establishes_scroll_container_without_reflow())
        .or_else(|| node.owner_doc().GetScrollingElement(cx))
    }

    pub(crate) fn measure(&self, cx: &mut JSContext) -> Option<ViewGeometry> {
        Self::measure_for(
            cx,
            self.subject.as_deref()?,
            self.timeline.Axis(),
            &self.insets,
        )
    }

    pub(crate) fn measure_for(
        cx: &mut JSContext,
        subject: &Element,
        axis: ScrollAxis,
        insets: &Insets,
    ) -> Option<ViewGeometry> {
        let source = Self::source_for(cx, subject)?;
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
        let rect = subject.upcast::<Node>().border_box(cx)?;
        let (origin, size) = if horizontal {
            (rect.origin.x, rect.size.width)
        } else {
            (rect.origin.y, rect.size.height)
        };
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
            let port = node.padding_box(cx)?;
            if horizontal {
                (port.origin.x, port.size.width)
            } else {
                (port.origin.y, port.size.height)
            }
        };
        let offset = if horizontal {
            source.ScrollLeft(cx)
        } else {
            source.ScrollTop(cx)
        }
        .abs();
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
            insets[index]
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
        let position = position.to_f64_px() + offset;
        let start = position - port_size.to_f64_px() + inset(1);
        let end = position + size.to_f64_px() - inset(0);
        Some(ViewGeometry {
            offset,
            start,
            end,
            subject_size: size.to_f64_px(),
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
            insets,
        ))
    }
    fn GetCurrentTime(
        &self,
        cx: &mut JSContext,
        range: script_bindings::str::DOMString,
    ) -> Option<DomRoot<CSSNumericValue>> {
        use TimelineRangeName::*;
        let (offset, _, view) = self.timeline.geometry(cx)?;
        let progress = if range.str() == "scroll" {
            let source = self.source(cx)?;
            crate::dom::scrolltimeline::progress(cx, &source, self.timeline.Axis(), Option::None)?
        } else {
            let name = match range.to_string().as_str() {
                "entry" => Entry,
                "exit" => Exit,
                "entry-crossing" => EntryCrossing,
                "exit-crossing" => ExitCrossing,
                "contain" => Contain,
                "cover" => Cover,
                _ => return Option::None,
            };
            let (start, end) = view?.interval(name);
            (offset - start) / (end - start)
        };
        let value = Finite::new(progress * 100.)?;
        Some(DomRoot::upcast(CSSUnitValue::new(
            cx,
            self.global().as_window(),
            Option::None,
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
