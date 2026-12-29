/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::codegen::GenericBindings::ScrollTimelineBinding::{
    ScrollAxis, ScrollTimelineOptions,
};
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};
use style::values::computed::{AnimationTimeline as CssTimeline, ScrollAxis as Axis, TimelineName};
use style::values::specified::animation::Scroller;
use time::Duration;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::ScrollTimelineBinding::ScrollTimelineMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::types::{AnimationTimeline, Element, Node, Window};

#[dom_struct]
pub(crate) struct ScrollTimeline {
    timeline: AnimationTimeline,
    source: Option<Dom<Element>>,
    axis: ScrollAxis,
}

fn named_axis(element: &Element, name: &TimelineName) -> Option<Axis> {
    let style = element.style_without_reflow()?;
    let ui = style.get_ui();
    let index = ui
        .scroll_timeline_name_iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.value == name.value)
        .map(|(index, _)| index)
        .last()?;
    Some(ui.scroll_timeline_axis_mod(index))
}

fn scopes_name(element: &Element, name: &TimelineName) -> bool {
    element.style_without_reflow().is_some_and(|style| {
        style
            .get_ui()
            .timeline_scope
            .value
            .includes(name.value.atom())
    })
}

fn resolve_name(element: &Element, name: &TimelineName) -> Option<(DomRoot<Element>, Axis)> {
    if name.value.is_none() {
        return None;
    }
    let mut scope = None;
    for node in element
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::Yes)
    {
        if let Some(ancestor) = node.downcast::<Element>() {
            // Prefer an ancestor declaration even if more sources exist in the scope.
            if let Some(axis) = named_axis(ancestor, name) {
                return Some((DomRoot::from_ref(ancestor), axis));
            }
            if scopes_name(ancestor, name) {
                scope = Some(node);
                break;
            }
        }
        // Lookup can cross a shadow host for ancestor declarations. Keep
        // fallback traversal within the original tree when no scope was set.
        if node.is::<crate::dom::types::ShadowRoot>() {
            scope.get_or_insert(node);
        }
    }

    // Without an explicit boundary the root of this tree is the lookup scope.
    // An inner matching scope owns its entire subtree, including its root.
    let root = scope.or_else(|| {
        element
            .upcast::<Node>()
            .inclusive_ancestors(ShadowIncluding::No)
            .last()
    })?;
    let mut descendants = root.traverse_preorder(ShadowIncluding::No);
    descendants.next();
    let mut found = None;
    while let Some(descendant) = descendants.peek() {
        if let Some(candidate) = descendant.downcast::<Element>() {
            if scopes_name(candidate, name) {
                descendants.next_skipping_children();
                continue;
            }
            if let Some(axis) = named_axis(candidate, name) {
                if found.is_some() {
                    return None;
                }
                found = Some((DomRoot::from_ref(candidate), axis));
            }
        }
        descendants.next();
    }
    found
}

pub(crate) fn resolve(
    cx: &mut JSContext,
    owner: &Element,
    timeline: &CssTimeline,
) -> Option<(DomRoot<Element>, ScrollAxis)> {
    let node = owner.upcast::<Node>();
    let (source, axis) = match timeline {
        CssTimeline::Timeline(name) => resolve_name(owner, name)?,
        CssTimeline::Scroll(function) => {
            let source = match function.scroller {
                Scroller::SelfElement => DomRoot::from_ref(owner),
                Scroller::Root => node.owner_doc().GetScrollingElement(cx)?,
                // A positioned descendant may skip a scrolling DOM parent.
                // Use the layout containing block chain, including shadow hosts.
                Scroller::Nearest => {
                    std::iter::successors(node.containing_block_node_without_reflow(), |ancestor| {
                        ancestor.containing_block_node_without_reflow()
                    })
                    .filter_map(|node| node.downcast::<Element>().map(DomRoot::from_ref))
                    .find(|element| element.establishes_scroll_container_without_reflow())
                    .or_else(|| node.owner_doc().GetScrollingElement(cx))?
                },
            };
            (source, function.axis)
        },
        _ => return None,
    };
    let axis = match axis {
        Axis::X => ScrollAxis::X,
        Axis::Y => ScrollAxis::Y,
        Axis::Block => ScrollAxis::Block,
        Axis::Inline => ScrollAxis::Inline,
    };
    Some((source, axis))
}

pub(crate) fn progress(
    cx: &mut JSContext,
    source: &Element,
    axis: ScrollAxis,
    attachment: Option<&style::animation::AttachmentRange>,
) -> Option<f64> {
    let (offset, extent) = geometry(cx, source, axis)?;
    Some(match attachment {
        Some(attachment) => attachment.progress(offset, extent),
        None => offset / extent,
    })
}

fn geometry(cx: &mut JSContext, source: &Element, axis: ScrollAxis) -> Option<(f64, f64)> {
    let vertical = source.style(cx)?.writing_mode.is_vertical();
    // A viewport scroller can have visible overflow. A regular element with
    // visible overflow has no scroll timeline even if its content is larger.
    if !source.establishes_scroll_container_without_reflow()
        && source
            .upcast::<Node>()
            .owner_doc()
            .GetScrollingElement(cx)
            .as_deref()
            != Some(source)
    {
        return None;
    }
    let horizontal = match axis {
        ScrollAxis::X => true,
        ScrollAxis::Y => false,
        ScrollAxis::Inline => !vertical,
        ScrollAxis::Block => vertical,
    };
    let (offset, range) = if horizontal {
        (
            source.ScrollLeft(cx),
            source.ScrollWidth(cx) - source.ClientWidth(cx),
        )
    } else {
        (
            source.ScrollTop(cx),
            source.ScrollHeight(cx) - source.ClientHeight(cx),
        )
    };
    if range <= 0 {
        return None;
    }
    let extent = f64::from(range);
    Some((offset.abs().min(extent), extent))
}

impl ScrollTimeline {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        source: Option<&Element>,
        axis: ScrollAxis,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                timeline: AnimationTimeline::new_inherited(Duration::ZERO),
                source: source.map(Dom::from_ref),
                axis,
            }),
            window,
            proto,
        )
    }

    pub(crate) fn matches(&self, source: &Element, axis: ScrollAxis) -> bool {
        self.axis == axis && self.source.as_deref() == Some(source)
    }

    pub(crate) fn geometry(&self, cx: &mut JSContext) -> Option<(f64, f64)> {
        geometry(cx, self.source.as_deref()?, self.axis)
    }

    pub(crate) fn position(
        &self,
        cx: &mut JSContext,
        attachment: Option<&style::animation::AttachmentRange>,
    ) -> Option<f64> {
        progress(cx, self.source.as_deref()?, self.axis, attachment)
    }
}

impl ScrollTimelineMethods<crate::DomTypeHolder> for ScrollTimeline {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        options: &ScrollTimelineOptions<crate::DomTypeHolder>,
    ) -> DomRoot<Self> {
        let source = match &options.source {
            Some(source) => source.as_ref().map(|element| element.as_rooted()),
            None => window.Document().GetScrollingElement(cx),
        };
        Self::new(cx, window, proto, source.as_deref(), options.axis)
    }

    fn GetSource(&self) -> Option<DomRoot<Element>> {
        self.source.as_ref().map(|source| source.as_rooted())
    }

    fn Axis(&self) -> ScrollAxis {
        self.axis
    }
}
