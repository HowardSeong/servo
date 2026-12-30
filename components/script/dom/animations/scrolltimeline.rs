/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::viewtimeline::{Insets, ViewGeometry, ViewOptions, ViewTimeline};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::gc::HandleObject;
use script_bindings::codegen::GenericBindings::ScrollTimelineBinding::{
    ScrollAxis, ScrollTimelineOptions,
};
use script_bindings::inheritance::Castable;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::{Dom, DomRoot};
use style::rule_tree::ShadowCascadeOrder;
use style::selector_parser::PseudoElement;
use style::values::computed::{AnimationTimeline as CssTimeline, ScrollAxis as Axis, TimelineName};
use style::values::computed::{LengthPercentageOrAuto, ViewTimelineInset};
use style::values::specified::animation::Scroller;
use time::Duration;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ScrollTimelineBinding::ScrollTimelineMethods;
use crate::dom::bindings::codegen::Bindings::ShadowRootBinding::ShadowRoot_Binding::ShadowRootMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::NodeTraits;
use crate::dom::types::{AnimationTimeline, Element, Node, ShadowRoot, Window};

#[derive(Default, PartialEq)]
pub(crate) struct ScrollOptions {
    pub resolved_axis: Option<ScrollAxis>,
    pub pseudo: Option<PseudoElement>,
}

#[dom_struct]
pub(crate) struct ScrollTimeline {
    timeline: AnimationTimeline,
    source: Option<Dom<Element>>,
    axis: ScrollAxis,
    // A skipped single-axis container may have a different writing mode
    // from the selected source. Keep the public logical axis unchanged.
    #[no_trace]
    #[ignore_malloc_size_of = "Scroll axis and pseudo-element"]
    options: ScrollOptions,
}

fn css_insets(inset: ViewTimelineInset) -> Insets {
    [inset.start, inset.end].map(|v| match v {
        LengthPercentageOrAuto::Auto => None,
        LengthPercentageOrAuto::LengthPercentage(length) => Some(length),
    })
}

// Map the declaration's cascade level to its tree, as in Stylo's
// get_shadow_root_for_scoped, using rooted script DOM references.
fn declaration_tree(element: &Element, order: ShadowCascadeOrder) -> Option<DomRoot<ShadowRoot>> {
    let node = element.upcast::<Node>();
    if order < ShadowCascadeOrder::for_same_tree() {
        let mut level = ShadowCascadeOrder::for_outermost_shadow_tree();
        let mut slot = node.assigned_slot();
        while let Some(current) = slot {
            if level == order {
                return current.upcast::<Node>().containing_shadow_root();
            }
            level.dec();
            slot = current.upcast::<Node>().assigned_slot();
        }
        return element.shadow_root();
    }
    // A pseudo implemented by a UA shadow node takes its author rules
    // from the originating element's tree, like a generated pseudo.
    let mut tree = node.containing_shadow_root();
    if node.implemented_pseudo_element().is_some() {
        tree = tree?.Host().upcast::<Node>().containing_shadow_root();
    }
    let mut level = ShadowCascadeOrder::for_same_tree();
    while level < order {
        tree = tree?.Host().upcast::<Node>().containing_shadow_root();
        level.inc();
    }
    tree
}

fn visible_from(reference: Option<&ShadowRoot>, declaration: Option<DomRoot<ShadowRoot>>) -> bool {
    let Some(declaration) = declaration else {
        return true;
    };
    let mut current = reference.map(DomRoot::from_ref);
    while let Some(tree) = current {
        if tree == declaration {
            return true;
        }
        current = tree.Host().upcast::<Node>().containing_shadow_root();
    }
    false
}

fn named_axis(
    reference: Option<&ShadowRoot>,
    element: &Element,
    name: &TimelineName,
    pseudo: Option<PseudoElement>,
) -> Option<(Axis, Option<ViewOptions>)> {
    let style = match pseudo.clone() {
        Some(pseudo) => element.pseudo_style_without_reflow(pseudo)?,
        None => element.style_without_reflow()?,
    };
    let ui = style.get_ui();
    if !matches!(pseudo, Some(PseudoElement::Marker))
        && let Some(index) = ui
            .scroll_timeline_name_iter()
            .enumerate()
            .filter(|(_, candidate)| {
                candidate.value == name.value
                    && visible_from(
                        reference,
                        declaration_tree(element, candidate.scope.shadow_order()),
                    )
            })
            .map(|(index, _)| index)
            .last()
    {
        return Some((ui.scroll_timeline_axis_mod(index), None));
    }
    let index = ui
        .view_timeline_name_iter()
        .enumerate()
        .filter(|(_, candidate)| {
            candidate.value == name.value
                && visible_from(
                    reference,
                    declaration_tree(element, candidate.scope.shadow_order()),
                )
        })
        .map(|(index, _)| index)
        .last()?;
    Some((
        ui.view_timeline_axis_mod(index),
        Some(ViewOptions {
            insets: css_insets(ui.view_timeline_inset_mod(index)),
            pseudo,
        }),
    ))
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

fn resolve_name(
    cx: &mut JSContext,
    element: &Element,
    name: &TimelineName,
    target_pseudo: Option<PseudoElement>,
) -> Option<(
    DomRoot<Element>,
    (Axis, Option<ViewOptions>),
    Option<PseudoElement>,
)> {
    if name.value.is_none() {
        return None;
    }
    let reference = declaration_tree(element, name.scope.shadow_order());
    if let Some(pseudo) = target_pseudo {
        if let Some(axis) = named_axis(reference.as_deref(), element, name, Some(pseudo.clone())) {
            return Some((DomRoot::from_ref(element), axis, Some(pseudo)));
        }
        if element
            .pseudo_style_without_reflow(pseudo)
            .is_some_and(|style| {
                style
                    .get_ui()
                    .timeline_scope
                    .value
                    .includes(name.value.atom())
            })
        {
            return None;
        }
    }
    let mut scope = None;
    for node in element
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::Yes)
    {
        if let Some(ancestor) = node.downcast::<Element>() {
            // Prefer an ancestor declaration even if more sources exist in the scope.
            if let Some(axis) = named_axis(reference.as_deref(), ancestor, name, None) {
                return Some((DomRoot::from_ref(ancestor), axis, None));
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
    // A duplicate name resolves to the last matching source in flat tree
    // order. Nested scopes own their entire subtree, including the root.
    let no_gc = cx.no_gc();
    let mut pending = Vec::new();
    let mut found = None;
    pending.extend(root.first_flat_tree_child_unrooted(no_gc));
    while let Some(descendant) = pending.pop() {
        pending.extend(descendant.next_flat_tree_sibling_unrooted(no_gc));
        if let Some(candidate) = descendant.downcast::<Element>() {
            if scopes_name(candidate, name) {
                continue;
            }
            for pseudo in [
                None,
                Some(PseudoElement::Before),
                Some(PseudoElement::After),
                Some(PseudoElement::Marker),
            ] {
                let Some(axis) = named_axis(reference.as_deref(), candidate, name, pseudo.clone())
                else {
                    continue;
                };
                found = Some((DomRoot::from_ref(candidate), axis, pseudo));
            }
        }
        pending.extend(descendant.first_flat_tree_child_unrooted(no_gc));
    }
    found
}

fn physical_axis(axis: ScrollAxis, vertical: bool) -> ScrollAxis {
    match axis {
        ScrollAxis::Block if vertical => ScrollAxis::X,
        ScrollAxis::Inline if !vertical => ScrollAxis::X,
        ScrollAxis::Block | ScrollAxis::Inline => ScrollAxis::Y,
        _ => axis,
    }
}

pub(crate) struct ScrollSource {
    pub(crate) element: DomRoot<Element>,
    pub(crate) resolved: Option<ScrollAxis>,
    pub(crate) origin_shift: f64,
}

pub(crate) fn nearest_scroller(
    cx: &mut JSContext,
    node: &Node,
    include_self: bool,
    axis: ScrollAxis,
) -> Option<ScrollSource> {
    let mut origin_shift = 0.;
    let viewport = node.owner_doc().GetScrollingElement(cx);
    let first = if include_self {
        Some(DomRoot::from_ref(node))
    } else {
        node.containing_block_node_without_reflow()
    };
    let mut resolved = None;
    for ancestor in std::iter::successors(first, |ancestor| {
        ancestor.containing_block_node_without_reflow()
    }) {
        let Some(element) = ancestor.downcast::<Element>() else {
            continue;
        };
        if viewport.as_deref() == Some(element) {
            break;
        }
        let Some(overflow) = ancestor.effective_overflow_without_reflow() else {
            continue;
        };
        if !overflow.establishes_scroll_container() {
            continue;
        }
        let mode = element.style_without_reflow()?.writing_mode;
        let physical = resolved.unwrap_or(physical_axis(axis, mode.is_vertical()));
        let scrollable = if physical == ScrollAxis::X {
            overflow.x
        } else {
            overflow.y
        };
        if scrollable.is_scrollable() {
            return Some(ScrollSource {
                element: DomRoot::from_ref(element),
                resolved,
                origin_shift,
            });
        }
        // A clipped RTL or vertical-rl scroller has a negative overflow
        // origin. Map its descendants into the outer scroll coordinate space.
        let horizontal = physical == ScrollAxis::X;
        let reversed = if horizontal {
            if mode.is_vertical() {
                mode.is_vertical_rl()
            } else {
                !mode.is_bidi_ltr()
            }
        } else {
            mode.is_vertical() && !mode.is_inline_tb()
        };
        if reversed && let Some((_, extent)) = scroll_frame(cx, &ancestor, false, horizontal) {
            origin_shift += extent;
        }
        resolved = Some(physical);
    }
    Some(ScrollSource {
        element: viewport?,
        resolved,
        origin_shift,
    })
}

pub(crate) fn resolve(
    cx: &mut JSContext,
    owner: &Element,
    timeline: &CssTimeline,
    pseudo: Option<PseudoElement>,
) -> Option<(
    DomRoot<Element>,
    ScrollAxis,
    Option<ViewOptions>,
    ScrollOptions,
)> {
    let mut options = ScrollOptions::default();
    let node = owner.upcast::<Node>();
    let (source, (axis, insets)) = match timeline {
        CssTimeline::Timeline(name) => {
            let (source, timeline, source_pseudo) = resolve_name(cx, owner, name, pseudo)?;
            options.pseudo = source_pseudo;
            (source, timeline)
        },
        CssTimeline::Scroll(function) => {
            let source = match function.scroller {
                Scroller::SelfElement => DomRoot::from_ref(owner),
                Scroller::Root => node.owner_doc().GetScrollingElement(cx)?,
                // A positioned descendant may skip a scrolling DOM parent.
                // Use the layout containing block chain, including shadow hosts.
                Scroller::Nearest => {
                    let source = nearest_scroller(cx, node, false, public_axis(function.axis))?;
                    options.resolved_axis = source.resolved;
                    source.element
                },
            };
            (source, (function.axis, None))
        },
        CssTimeline::View(function) => (
            DomRoot::from_ref(owner),
            (
                function.axis,
                Some(ViewOptions {
                    insets: css_insets(function.inset.clone()),
                    pseudo,
                }),
            ),
        ),
        _ => return None,
    };
    Some((source, public_axis(axis), insets, options))
}

fn public_axis(axis: Axis) -> ScrollAxis {
    match axis {
        Axis::X => ScrollAxis::X,
        Axis::Y => ScrollAxis::Y,
        Axis::Block => ScrollAxis::Block,
        Axis::Inline => ScrollAxis::Inline,
    }
}

pub(crate) fn range_progress(offset: f64, start: f64, end: f64) -> f64 {
    if start == end {
        if offset < start {
            -1.
        } else if offset > end {
            2.
        } else {
            1.
        }
    } else {
        (offset - start) / (end - start)
    }
}

pub(crate) fn progress(
    cx: &mut JSContext,
    source: &Element,
    axis: ScrollAxis,
    options: &ScrollOptions,
    attachment: Option<&style::animation::AttachmentRange>,
) -> Option<f64> {
    let (offset, extent) = geometry(cx, source, axis, options)?;
    Some(match attachment {
        Some(attachment) => attachment.progress(offset, extent),
        None => offset / extent,
    })
}

fn geometry(
    cx: &mut JSContext,
    source: &Element,
    axis: ScrollAxis,
    options: &ScrollOptions,
) -> Option<(f64, f64)> {
    source.style(cx)?;
    let node = source.upcast::<Node>();
    let axis = options.resolved_axis.unwrap_or(axis);
    if let Some(pseudo) = options.pseudo.clone() {
        let style = source.pseudo_style_without_reflow(pseudo.clone())?;
        let horizontal = physical_axis(axis, style.writing_mode.is_vertical()) == ScrollAxis::X;
        return fragment_scroll_frame(cx, node, false, horizontal, Some(pseudo));
    }
    let viewport = node.owner_doc().GetScrollingElement(cx).as_deref() == Some(source);
    let (overflow, vertical) = if viewport {
        let layout_api::ScrollContainerResponse::Viewport(overflow, mode) = node
            .owner_window()
            .scroll_container_query(cx, None, layout_api::ScrollContainerQueryFlags::empty())?
        else {
            return None;
        };
        (overflow, mode.is_vertical())
    } else {
        (
            node.effective_overflow_without_reflow()?,
            source.style_without_reflow()?.writing_mode.is_vertical(),
        )
    };
    let horizontal = physical_axis(axis, vertical) == ScrollAxis::X;
    if !(if horizontal { overflow.x } else { overflow.y }).is_scrollable() {
        return None;
    }
    scroll_frame(cx, node, viewport, horizontal)
}

pub(crate) fn scroll_frame(
    cx: &mut JSContext,
    node: &Node,
    viewport: bool,
    horizontal: bool,
) -> Option<(f64, f64)> {
    fragment_scroll_frame(cx, node, viewport, horizontal, None)
}

fn fragment_scroll_frame(
    cx: &mut JSContext,
    node: &Node,
    viewport: bool,
    horizontal: bool,
    pseudo: Option<PseudoElement>,
) -> Option<(f64, f64)> {
    // scrollHeight and clientHeight round independently to integers.
    // A fractional maximum offset must still produce exactly 100%.
    let (offset, extent) =
        node.owner_window()
            .scroll_timeline_geometry(cx, node, viewport, pseudo.into())?;
    let (position, range) = if horizontal {
        (offset.x, extent.x)
    } else {
        (offset.y, extent.y)
    };
    if range <= 0. {
        return None;
    }
    Some((f64::from(position.abs().min(range)), f64::from(range)))
}

impl ScrollTimeline {
    pub(crate) fn new_inherited(source: Option<&Element>, axis: ScrollAxis) -> Self {
        Self {
            timeline: AnimationTimeline::new_inherited(Duration::ZERO),
            source: source.map(Dom::from_ref),
            axis,
            options: ScrollOptions::default(),
        }
    }
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        source: Option<&Element>,
        axis: ScrollAxis,
        options: ScrollOptions,
    ) -> DomRoot<Self> {
        let mut timeline = Self::new_inherited(source, axis);
        timeline.options = options;
        reflect_dom_object_with_proto(cx, Box::new(timeline), window, proto)
    }

    pub(crate) fn matches(
        &self,
        source: &Element,
        axis: ScrollAxis,
        options: &ScrollOptions,
    ) -> bool {
        self.options == *options && self.axis == axis && self.source.as_deref() == Some(source)
    }

    pub(crate) fn geometry(&self, cx: &mut JSContext) -> Option<(f64, f64, Option<ViewGeometry>)> {
        if let Some(view) = self.downcast::<ViewTimeline>() {
            let geometry = view.measure(cx)?;
            let extent = geometry.end - geometry.start;
            return (extent > 0.).then_some((
                geometry.offset - geometry.start,
                extent,
                Some(geometry),
            ));
        }
        let (offset, extent) = geometry(cx, self.source.as_deref()?, self.axis, &self.options)?;
        Some((offset, extent, None))
    }
    pub(crate) fn position(&self, cx: &mut JSContext) -> Option<f64> {
        let (offset, extent, _) = self.geometry(cx)?;
        Some(offset / extent)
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
        Self::new(
            cx,
            window,
            proto,
            source.as_deref(),
            options.axis,
            ScrollOptions::default(),
        )
    }

    fn GetSource(&self, cx: &mut JSContext) -> Option<DomRoot<Element>> {
        if let Some(view) = self.downcast::<ViewTimeline>() {
            return view.source(cx);
        }
        let source = self.source.as_ref()?.as_rooted();
        let node = source.upcast::<Node>();
        if node.implemented_pseudo_element().is_some()
            && let Some(root) = node.containing_shadow_root()
        {
            return Some(root.Host());
        }
        Some(source)
    }

    fn Axis(&self) -> ScrollAxis {
        self.axis
    }
}
