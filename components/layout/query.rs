/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Utilities for querying the layout, as needed by layout.
use std::borrow::Cow;
use std::cell::LazyCell;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::Arc;

use app_units::Au;
use bitflags::bitflags;
use embedder_traits::UntrustedNodeAddress;
use euclid::{Point2D, Rect, Size2D};
use layout_api::{
    AxesOverflow, BoxAreaType, CSSPixelRectVec, DangerousStyleElementOf, LayoutElement,
    LayoutElementType, LayoutNode, LayoutNodeType, OffsetParentResponse, ScrollContainerQueryFlags,
    ScrollContainerResponse,
};
use paint_api::display_list::ScrollTree;
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc as ServoArc;
use servo_base::text::Utf32CodeUnits;
use servo_geometry::{FastLayoutTransform, au_rect_to_f32_rect, f32_rect_to_au_rect};
use servo_url::ServoUrl;
use style::Zero;
use style::computed_values::display::T as Display;
use style::computed_values::position::T as Position;
use style::computed_values::visibility::T as Visibility;
use style::computed_values::white_space_collapse::T as WhiteSpaceCollapseValue;
use style::context::{QuirksMode, SharedStyleContext, StyleContext, ThreadLocalStyleContext};
use style::dom::{NodeInfo, OpaqueNode};
use style::logical_geometry::WritingMode;
use style::properties::style_structs::Font;
use style::properties::{
    ComputedValues, Importance, LonghandId, PropertyDeclarationBlock, PropertyDeclarationId,
    PropertyId, ShorthandId, SourcePropertyDeclaration, parse_one_declaration_into,
};
use style::selector_parser::PseudoElement;
use style::shared_lock::SharedRwLock;
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::stylist::RuleInclusion;
use style::traversal::resolve_style;
use style::values::computed::transform::Matrix3D;
use style::values::computed::{Float, Size};
use style::values::generics::font::LineHeight;
use style::values::generics::position::AspectRatio;
use style::values::specified::GenericGridTemplateComponent;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use style_traits::{CSSPixel, ParsingMode, ToCss};
use web_atoms::{local_name, ns};
use webrender_api::units::LayoutPixel;

use crate::cell::RefOrAtomicRef;
use crate::display_list::{ClosestFragmentSearch, StackingContextTree, au_rect_to_length_rect};
use crate::dom::NodeExt;
use crate::flow::inline::construct::first_letter_range;
use crate::flow::inline::text_transform::TextTransformationIterator;
use crate::fragment_tree::{
    BoxFragment, Fragment, FragmentFlags, FragmentTree, SpecificLayoutInfo,
};
use crate::geom::{AuOrAuto, LengthPercentageOrAuto, PhysicalRect, PhysicalSides};
use crate::layout_impl::LayoutThread;
use crate::style_ext::ComputedValuesExt;
use crate::taffy::SpecificTaffyGridInfo;

/// Calculate the cumulative transform from the root scroll node for `fragments`.
fn root_transform_for_fragments(
    scroll_tree: &ScrollTree,
    fragments: &[Fragment],
) -> Option<FastLayoutTransform> {
    let scroll_tree_node_id = fragments.first()?.spatial_tree_node()?;
    Some(scroll_tree.cumulative_node_to_root_transform(scroll_tree_node_id))
}

pub(crate) fn process_padding_request(node: ServoLayoutNode<'_>) -> Option<PhysicalSides<Au>> {
    node.with_fragments(|fragments| {
        let fragment = fragments.first()?;
        Some(
            fragment
                .retrieve_box_fragment()
                .map(|box_fragment| box_fragment.padding())
                .unwrap_or_default(),
        )
    })
}

bitflags! {
    #[derive(Clone, Copy)]
    pub(crate) struct BoxAreaInclusion: u8 {
        const Transforms = 1 << 0;
        const Inlines = 1 << 1;
    }
}

/// A single in-flow box needs only ancestor content origins when no scroll
/// offsets or spatial transforms apply. Require the actual fragment chain
/// to match every parent edge, including the root. Only a single anonymous
/// line box may intervene. Fragmentation and out-of-flow placement still
/// use the general query.
fn in_flow_border_rect(
    tree: &FragmentTree,
    mut node: ServoLayoutNode<'_>,
    relative_parent: Option<&Arc<BoxFragment>>,
) -> Option<PhysicalRect<Au>> {
    fn single_box(node: ServoLayoutNode<'_>) -> Option<Arc<BoxFragment>> {
        node.with_fragments(|fragments| match fragments {
            [Fragment::Box(fragment)] => Some(fragment.clone()),
            _ => None,
        })
    }

    const SCAN_QUERIES: u8 = 4;
    const SMALL_LIST: usize = 16;
    let relative_key = relative_parent.map(|parent| Arc::as_ptr(parent) as usize);
    let mut relative_rect = None;
    let queries = tree.in_flow_border_box_queries.get();
    let mut index_parent: Option<Arc<BoxFragment>> = None;
    let mut origins = Vec::new();
    let mut current = single_box(node)?;
    let mut rect = current.border_rect();
    loop {
        let flags = current.base.flags;
        {
            let style = current.style();
            let is_origin = relative_parent.is_some_and(|parent| Arc::ptr_eq(parent, &current));
            let expected = if is_origin {
                Position::Relative
            } else {
                Position::Static
            };
            if style.get_box().position != expected
                || style.has_transform_or_perspective_style()
                || style.establishes_scroll_container(flags)
                || style.in_top_layer()
                || flags
                    .intersects(FragmentFlags::IS_COLLAPSED | FragmentFlags::IS_SVG_FOREIGN_OBJECT)
            {
                return None;
            }
            if is_origin {
                // Continue validating the path to the root, but only record
                // translations up to the offset parent's padding edge.
                let shift = -current.padding_rect().origin.to_vector();
                relative_rect = Some(rect.translate(shift));
                if index_parent.is_some() {
                    origins.push(shift.to_point());
                }
            }
        }
        if queries > SCAN_QUERIES {
            let rect = tree.indexed_border_rect(&current, rect, relative_key)?;
            return Some(rect);
        }
        if current.is_root_element() {
            if !Arc::ptr_eq(&tree.root_box_fragment()?, &current) {
                return None;
            }
            if relative_parent.is_some() && relative_rect.is_none() {
                return None;
            }
            if let Some(parent) = index_parent {
                if relative_rect.is_none() {
                    origins.push(tree.initial_containing_block.origin);
                }
                tree.index_siblings(&parent, origins, relative_key);
            }
            tree.in_flow_border_box_queries.set(queries + 1);
            if relative_rect.is_some() {
                return relative_rect;
            }
            rect = rect.translate(tree.initial_containing_block.origin.to_vector());
            return Some(rect);
        }

        node = node.offset_parent_candidate()?;
        let parent = single_box(node)?;
        let is_current = |child: &Fragment| matches!(child, Fragment::Box(fragment) if Arc::ptr_eq(fragment, &current));
        // PositioningFragment::build_stacking_context_tree passes through
        // the containing scroll node and adds the physical line origin.
        // Check identity even for inline boxes whose DOM and layout parents
        // can differ, e.g. after anonymous block construction.
        if queries == SCAN_QUERIES && relative_rect.is_none() && parent.children.len() > SMALL_LIST
        {
            // Only index direct children. Validate the entire path before
            // publishing anything, including the ancestor styles above it.
            if index_parent.is_some() || !parent.children.iter().any(is_current) {
                return None;
            }
            index_parent = Some(parent.clone());
        } else if !parent.children.last().is_some_and(is_current) {
            let mut found = false;
            for child in &parent.children {
                if is_current(child) {
                    found = true;
                    break;
                }
                if let Fragment::Positioning(line) = child
                    && line.is_line_box()
                    && line.base.is_anonymous()
                    && line.children.iter().any(is_current)
                {
                    if index_parent.is_some() && relative_rect.is_none() {
                        origins.push(line.base.rect().origin);
                    }
                    rect = rect.translate(line.base.rect().origin.to_vector());
                    found = true;
                    break;
                }
            }
            if !found {
                return None;
            }
        }
        if index_parent.is_some() && relative_rect.is_none() {
            origins.push(parent.content_rect().origin);
        }
        rect = rect.translate(parent.content_rect().origin.to_vector());
        current = parent;
    }
}

pub(crate) fn in_flow_border_box(
    tree: &FragmentTree,
    node: ServoLayoutNode<'_>,
) -> Option<PhysicalRect<Au>> {
    transform_au_rectangle(
        in_flow_border_rect(tree, node, None)?,
        FastLayoutTransform::identity(),
    )
}

pub(crate) fn process_box_area_request(
    layout_thread: &LayoutThread,
    stacking_context_tree: &StackingContextTree,
    node: ServoLayoutNode<'_>,
    area: BoxAreaType,
    inclusion: BoxAreaInclusion,
) -> Option<Rect<Au, CSSPixel>> {
    // Borrow fragments to avoid cloning on this hot path for accessibility and
    // `getBoundingClientRect()`.
    node.with_fragments(|fragments| {
        let mut rects = fragments
            .iter()
            .filter(|fragment| {
                inclusion.contains(BoxAreaInclusion::Inlines) ||
                    fragment
                        .retrieve_box_fragment()
                        .is_none_or(|fragment| !fragment.with_style().is_inline_box())
            })
            .filter_map(|node| node.cumulative_box_area_rect(area, layout_thread.into()))
            .peekable();

        rects.peek()?;
        let rect_union = rects.fold(Rect::zero(), |unioned_rect, rect| rect.union(&unioned_rect));

        if !inclusion.contains(BoxAreaInclusion::Transforms) {
            return Some(rect_union);
        }

        let Some(transform) =
            root_transform_for_fragments(&stacking_context_tree.paint_info.scroll_tree, fragments)
        else {
            return Some(Rect::new(rect_union.origin, Size2D::zero()));
        };

        transform_au_rectangle(rect_union, transform)
    })
}

/// Map the origin of an area of the first box of an element to client coordinates.
/// Unlike an axis-aligned bounding box this preserves rotation and skew.
pub(crate) fn process_box_transform(
    layout_thread: &LayoutThread,
    tree: &StackingContextTree,
    node: ServoLayoutNode<'_>,
    area: BoxAreaType,
) -> Option<euclid::default::Transform3D<f32>> {
    use euclid::default::Transform3D;
    node.with_fragments(|fragments| {
        let origin = fragments.first()?
            .cumulative_box_area_rect(area, layout_thread.into())?.origin;
        let root = root_transform_for_fragments(&tree.paint_info.scroll_tree, fragments)?;
        let transform = match root {
            FastLayoutTransform::Offset(offset) => Transform3D::translation(offset.x, offset.y, 0.),
            FastLayoutTransform::Transform { transform, .. } => transform.to_untyped(),
        };
        Some(Transform3D::translation(origin.x.to_f32_px(), origin.y.to_f32_px(), 0.).then(&transform))
    })
}

#[expect(unsafe_code)]
fn text_range_rects(
    layout_thread: &LayoutThread,
    tree: &StackingContextTree,
    node: ServoLayoutNode<'_>,
    range: servo_base::text::RangeAny<Utf32CodeUnits>,
) -> CSSPixelRectVec {
    use crate::flow::inline::TypesetOrientation;
    // Text runs do not have their own layout box base. Their fragments
    // belong to the containing inline or block, potentially across lines.
    let parent = node
        .inner_layout_data()
        .and_then(|data| data.self_box.borrow().as_ref()?.parent());
    let mut result = Vec::new();
    let mut nearest_caret: Option<(u32, PhysicalRect<Au>)> = None;
    let mut collect = |fragments: &[Fragment]| {
        for container in fragments {
            let Some(origin) =
                container.cumulative_box_area_rect(BoxAreaType::Content, layout_thread.into())
            else {
                continue;
            };
            let Some(transform) = root_transform_for_fragments(
                &tree.paint_info.scroll_tree,
                std::slice::from_ref(container),
            ) else {
                continue;
            };
            let Some(children) = container.children() else {
                continue;
            };
            let mut pieces: Vec<PhysicalRect<Au>> = Vec::new();
            for child in children.iter() {
                // Anonymous line and positioning fragments can intervene
                // between a text run and its containing layout box.
                child.find(&origin, 0, &mut |child, _, origin| -> Option<()> {
                    let Fragment::Text(text) = child else {
                        return None;
                    };
                    if !text.base.tag.as_ref().is_some_and(|tag| {
                        tag.node == node.opaque() && tag.pseudo_element_chain.is_empty()
                    }) {
                        return None;
                    }
                    let selected = text.run_data.map_dom_range_to_transformed_range(range);
                    let covered = &text.character_range_in_dom_node;
                    if !selected.is_empty()
                        && (selected.start >= covered.end || selected.end <= covered.start)
                    {
                        return None;
                    }
                    let mut rect = text.base.rect().translate(origin.origin.to_vector());
                    let orientation = text.orientation;
                    let line_origin = orientation.line_left_and_line_over_corner(&rect);
                    let point = |offset| {
                        line_origin
                            + orientation.line_right_advance_to_physical(
                                text.inline_advance_of_selection_offset(offset),
                            )
                    };
                    let start = point(selected.start);
                    let end = point(selected.end);
                    if orientation == TypesetOrientation::Horizontal {
                        rect.origin.x = start.x.min(end.x);
                        rect.size.width = start.x.max(end.x) - rect.origin.x;
                    } else {
                        rect.origin.y = start.y.min(end.y);
                        rect.size.height = start.y.max(end.y) - rect.origin.y;
                    }
                    if selected.is_empty() {
                        // A ligature can start in a previous DOM node, leaving fewer
                        // shaped offsets in this node. Use the closest caret edge.
                        let boundary = selected.start.clamp(covered.start, covered.end);
                        let distance = boundary.0.abs_diff(selected.start.0);
                        if nearest_caret.is_none_or(|(best, _)| distance < best)
                            && let Some(client) = transform_au_rectangle(rect, transform)
                        {
                            nearest_caret = Some((distance, client));
                        }
                        return None;
                    }
                    // Shaping may split one continuous line at a word boundary.
                    // Join touching pieces before transforming to viewport space.
                    if let Some(previous) = pieces.last_mut() {
                        let adjacent = if orientation == TypesetOrientation::Horizontal {
                            previous.min_y() == rect.min_y()
                                && previous.max_y() == rect.max_y()
                                && (previous.max_x() == rect.min_x()
                                    || rect.max_x() == previous.min_x())
                        } else {
                            previous.min_x() == rect.min_x()
                                && previous.max_x() == rect.max_x()
                                && (previous.max_y() == rect.min_y()
                                    || rect.max_y() == previous.min_y())
                        };
                        if adjacent {
                            *previous = previous.union(&rect);
                            return None;
                        }
                    }
                    pieces.push(rect);
                    None
                });
            }
            result.extend(
                pieces
                    .into_iter()
                    .filter_map(|rect| transform_au_rectangle(rect, transform)),
            );
        }
    };
    if let Some(parent) = parent {
        parent.with_base(|base| collect(&base.fragments()));
    } else {
        // Out-of-flow text can lack a parent box link. The DOM is stable
        // during a synchronous layout query with script suspended.
        // SAFETY: No concurrent mutation can invalidate this parent.
        if let Some(parent) = unsafe { node.dangerous_flat_tree_parent() } {
            collect(&parent.fragments_for_pseudo(None));
        }
    }
    if result.is_empty()
        && let Some((_, caret)) = nearest_caret
    {
        result.push(caret);
    }
    result
}

pub(crate) fn process_box_areas_request(
    layout_thread: &LayoutThread,
    stacking_context_tree: &StackingContextTree,
    node: ServoLayoutNode<'_>,
    area: BoxAreaType,
) -> CSSPixelRectVec {
    if let BoxAreaType::TextRange(range) = area {
        return text_range_rects(layout_thread, stacking_context_tree, node, range);
    }
    node.with_fragments(|fragments| {
        let transform =
            root_transform_for_fragments(&stacking_context_tree.paint_info.scroll_tree, fragments);

        let rects = fragments.iter().filter_map(move |fragment| {
            fragment.cumulative_box_area_rect(area, layout_thread.into())
        });

        let Some(transform) = transform else {
            return rects
                .map(|rect| Rect::new(rect.origin, Size2D::zero()))
                .collect();
        };

        rects
            .filter_map(move |rect| transform_au_rectangle(rect, transform))
            .collect()
    })
}

pub fn process_client_rect_request(
    node: ServoLayoutNode<'_>,
    unzoomed: bool,
) -> Rect<i32, CSSPixel> {
    let scale = if unzoomed { unzoom_factor(node) } else { 1. };
    node.with_fragments(|fragments| {
        fragments
            .first()
            .map(|fragment| fragment.client_rect(scale))
            .unwrap_or_default()
    })
}

/// Process a query for the current CSS zoom of an element.
/// <https://drafts.csswg.org/cssom-view/#dom-element-currentcsszoom>
///
/// Returns the effective zoom of the element, which is the product of all zoom
/// values from the element up to the root. Returns 1.0 if the element is not
/// being rendered (has no associated box).
pub fn process_current_css_zoom_query(node: ServoLayoutNode<'_>) -> f32 {
    let Some(layout_data) = node.inner_layout_data() else {
        return 1.0;
    };
    let layout_box = layout_data.self_box.borrow();
    let Some(layout_box) = layout_box.as_ref() else {
        return 1.0;
    };
    layout_box
        .with_base(|base| base.style.effective_zoom.value())
        .unwrap_or(1.0)
}

/// The factor that turns lengths of the layout into the ones that scripts see for an element.
fn unzoom_factor(node: ServoLayoutNode<'_>) -> f32 {
    process_current_css_zoom_query(node).recip()
}

pub(crate) fn unzoomed_offset_size(
    node: ServoLayoutNode<'_>,
    size: Size2D<Au, CSSPixel>,
) -> Size2D<Au, CSSPixel> {
    match unzoom_factor(node) {
        1. => size,
        scale => Size2D::new(size.width.scale_by(scale), size.height.scale_by(scale)),
    }
}

pub(crate) fn unzoomed_offset_parent_response(
    node: ServoLayoutNode<'_>,
    mut response: OffsetParentResponse,
) -> OffsetParentResponse {
    let scale = unzoom_factor(node);
    if scale != 1. {
        response.rect = Rect::new(
            response.rect.origin.map(|length| length.scale_by(scale)),
            unzoomed_offset_size(node, response.rect.size),
        );
    }
    response
}

/// <https://drafts.csswg.org/cssom-view/#scrolling-area>
pub fn process_node_scroll_area_request(
    layout_thread: &LayoutThread,
    requested_node: Option<ServoLayoutNode<'_>>,
    fragment_tree: Option<Rc<FragmentTree>>,
    unzoomed: bool,
) -> Rect<i32, CSSPixel> {
    let Some(tree) = fragment_tree else {
        return Rect::zero();
    };

    let rect = match requested_node {
        Some(node) => node.with_fragments(|fragments| {
            fragments
                .first()
                .map(|fragment| fragment.scrolling_area(layout_thread))
                .unwrap_or_default()
        }),
        None => tree
            .scrollable_overflow()
            .union(&tree.initial_containing_block),
    };
    let scale = match requested_node {
        Some(node) if unzoomed => unzoom_factor(node),
        _ => 1.,
    };
    let to_px = |length: Au| length.to_f32_px() * scale;

    // Note that with `Rect::round()`, the resulting size would depend on
    // the position (and change when both the origin and size are not whole
    // integers). To avoid that, round origin and size separately.
    Rect::new(
        rect.origin.map(to_px).round(),
        rect.size.to_vector().map(to_px).to_size().round(),
    )
    .to_i32()
}

// From <https://drafts.csswg.org/css-transforms-2/#serialization-of-the-computed-value>
fn serialize_transform_value(
    style: &ComputedValues,
    box_fragment: Option<&BoxFragment>,
) -> Result<String, ()> {
    let transform_list = &style.get_box().transform;

    // > When the computed value is a <transform-list>, the resolved value is one
    // > <matrix()> function or one <matrix3d()> function computed by the following
    // > algorithm:
    if transform_list.0.is_empty() {
        return Ok("none".into());
    }

    // > 1. Let transform be a 4x4 matrix initialized to the identity matrix. The
    // >    elements m11, m22, m33 and m44 of transform must be set to 1; all other
    // >    elements of transform must be set to 0.
    // > 2. Post-multiply all <transform-function>s in <transform-list> to transform.
    let length_rect = box_fragment
        .map(|box_fragment| au_rect_to_length_rect(&box_fragment.border_rect()).to_untyped());
    let (transform, is_3d) = transform_list.to_transform_3d_matrix(length_rect.as_ref())?;

    // > 3. Chose between <matrix()> or <matrix3d()> serialization:
    // >   ↪ If transform is a 2D matrix: Serialize transform to a <matrix()> function.
    // >   ↪ Otherwise: Serialize transform to a <matrix3d()> function. Chose between
    // >     <matrix()> or <matrix3d()> serialization:
    let mut matrix = Matrix3D::from(transform);
    let zoom = style.effective_zoom.value();
    if zoom != 1. {
        // Scripts see lengths without the effect of `zoom`.
        for length in [&mut matrix.m41, &mut matrix.m42, &mut matrix.m43] {
            *length /= zoom;
        }
        for inverse_length in [&mut matrix.m14, &mut matrix.m24, &mut matrix.m34] {
            *inverse_length *= zoom;
        }
    }
    if !is_3d {
        Ok(matrix.into_2d()?.to_css_string())
    } else {
        Ok(matrix.to_css_string())
    }
}

/// Return the resolved value of property for a given (pseudo)element.
/// <https://drafts.csswg.org/cssom/#resolved-value>
pub fn process_resolved_style_request(
    context: &SharedStyleContext,
    initial_containing_block: Option<&PhysicalRect<Au>>,
    node: ServoLayoutNode<'_>,
    pseudo: &Option<PseudoElement>,
    property: &PropertyId,
) -> String {
    if node
        .as_element()
        .is_none_or(|element| element.style_data().is_none())
    {
        return process_resolved_style_request_for_unstyled_node(context, node, pseudo, property);
    }

    // We call process_resolved_style_request after performing a whole-document
    // traversal, so in the common case, the element is styled.
    let layout_element = node.as_element().unwrap();
    if let Some(pseudo) = pseudo
        && (matches!(pseudo, PseudoElement::ViewTransition) || pseudo.transition_name().is_some())
    {
        // SAFETY: the originating node remains rooted throughout this layout query.
        #[expect(unsafe_code)]
        let originating = unsafe { layout_element.dangerous_style_element() };
        let captured = originating.transition_group_rule(pseudo);
        let Some(mut style) = context.stylist.transition_style(
            &context.guards,
            originating,
            pseudo,
            &layout_element.style(context),
            captured.as_ref(),
        ) else {
            return String::new();
        };
        let key = style::animation::AnimationSetKey::new_for_pseudo(node.opaque(), pseudo.clone());
        if let Some(set) = context.animations.sets.read().get(&key) {
            set.apply_active_animations(context, &mut style);
        }
        return match property {
            PropertyId::NonCustom(id) => match id.longhand_or_shorthand() {
                Ok(LonghandId::Transform) => serialize_transform_value(&style, None)
                    .unwrap_or_else(|_| {
                        style.computed_value_to_string(PropertyDeclarationId::Longhand(
                            LonghandId::Transform,
                        ))
                    }),
                Ok(id) => style.computed_value_to_string(PropertyDeclarationId::Longhand(
                    id.to_physical(style.writing_mode),
                )),
                Err(id) => shorthand_to_css_string(id, &style),
            },
            PropertyId::Custom(name) => {
                style.computed_value_to_string(PropertyDeclarationId::Custom(name))
            },
        };
    }
    let layout_element = match pseudo {
        Some(pseudo_element_type) => {
            match layout_element.with_pseudo(pseudo_element_type.clone()) {
                Some(layout_element) => layout_element,
                None => {
                    // A before/after pseudo without generated content can
                    // still have matching rules. Force its style for CSSOM
                    // without inserting a box in the layout tree.
                    if pseudo_element_type.is_before_or_after() {
                        return process_resolved_style_request_for_unstyled_node(
                            context, node, pseudo, property,
                        );
                    }
                    return String::new();
                },
            }
        },
        None => layout_element,
    };
    let node = layout_element.as_node();

    let style = &*layout_element.style(context);
    let longhand_id = match *property {
        PropertyId::NonCustom(id) => match id.longhand_or_shorthand() {
            Ok(longhand_id) => longhand_id,
            Err(shorthand_id) => {
                let resolve = |longhand: LonghandId| {
                    process_resolved_style_request(
                        context,
                        initial_containing_block,
                        node,
                        pseudo,
                        &PropertyId::NonCustom(longhand.into()),
                    )
                };
                return shorthand_with_used_values(shorthand_id, resolve)
                    .unwrap_or_else(|| shorthand_to_css_string(shorthand_id, style));
            },
        },
        PropertyId::Custom(ref name) => {
            return style.computed_value_to_string(PropertyDeclarationId::Custom(name));
        },
    }
    .to_physical(style.writing_mode);

    let computed_style = |fragment: Option<&Fragment>| match longhand_id {
        LonghandId::MinWidth
            if style.get_min_width() == &Size::Auto &&
                !should_honor_min_size_auto(fragment, style) =>
        {
            String::from("0px")
        },
        LonghandId::MinHeight
            if style.get_min_height() == &Size::Auto &&
                !should_honor_min_size_auto(fragment, style) =>
        {
            String::from("0px")
        },
        LonghandId::Transform => match serialize_transform_value(style, None) {
            Ok(value) => value,
            Err(..) => style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand_id)),
        },
        _ => style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand_id)),
    };

    // https://drafts.csswg.org/cssom/#dom-window-getcomputedstyle
    // Here we are trying to conform to the specification that says that getComputedStyle
    // should return the used values in certain circumstances. For size and positional
    // properties we might need to walk the Fragment tree to figure those out. We always
    // fall back to returning the computed value.

    // For line height, the resolved value is the computed value if it
    // is "normal" and the used value otherwise.
    if longhand_id == LonghandId::LineHeight {
        let font = style.get_font();
        let font_size = font.font_size.computed_size();
        return match font.line_height {
            // There could be a fragment, but it's only interesting for `min-width` and `min-height`,
            // so just pass None.
            LineHeight::Normal => computed_style(None),
            LineHeight::Number(value) => (font_size * style.effective_zoom.unzoom(value.0)).to_css_string(),
            LineHeight::Length(value) => (value.0 * style.effective_zoom.unzoom(1.)).to_css_string(),
        };
    }

    // https://drafts.csswg.org/cssom/#dom-window-getcomputedstyle
    // The properties that we calculate below all resolve to the computed value
    // when the element is display:none or display:contents.
    let display = style.get_box().display;
    if display.is_none() || display.is_contents() {
        return computed_style(None);
    }

    let resolve_for_fragment = |fragment: &Fragment| {
        if let Some(box_fragment) = fragment.retrieve_box_fragment() &&
            let Some(initial_containing_block) = initial_containing_block &&
            matches!(
                longhand_id,
                LonghandId::Top | LonghandId::Right | LonghandId::Bottom | LonghandId::Left,
            ) &&
            let Some(insets) = box_fragment.resolved_insets_for_non_static(
                node,
                style,
                initial_containing_block,
            )
        {
            let inset = match longhand_id {
                LonghandId::Top => insets.top,
                LonghandId::Right => insets.right,
                LonghandId::Bottom => insets.bottom,
                LonghandId::Left => insets.left,
                _ => unreachable!("Should be impossible by matches! above"),
            };
            return match inset {
                AuOrAuto::LengthPercentage(inset) => {
                    Au::from_f32_px(style.effective_zoom.unzoom(inset.to_f32_px())).to_css_string()
                },
                AuOrAuto::Auto => inset.to_css_string(),
            };
        }

        // CSSOM resolves both origins against the physical reference box.
        // Keep fractional CSS pixels and omit the default zero depth.
        if matches!(longhand_id, LonghandId::TransformOrigin | LonghandId::PerspectiveOrigin) &&
            let Some(box_fragment) = fragment.retrieve_box_fragment()
        {
            let size = box_fragment.border_rect().size;
            let (horizontal, vertical, depth) = if longhand_id == LonghandId::TransformOrigin {
                let origin = &style.get_box().transform_origin;
                (&origin.horizontal, &origin.vertical, origin.depth.px())
            } else {
                let origin = &style.get_box().perspective_origin;
                (&origin.horizontal, &origin.vertical, 0.)
            };
            let css_length = |px| {
                style::values::computed::Length::new(style.effective_zoom.unzoom(px)).to_css_string()
            };
            let x = css_length(horizontal.percentage_relative_to(size.width.into()).px());
            let y = css_length(vertical.percentage_relative_to(size.height.into()).px());
            return if depth == 0. {
                format!("{x} {y}")
            } else {
                format!("{x} {y} {}", css_length(depth))
            };
        }

        // If we can compute the string do it, but otherwise fallback to a cruder
        // serialization of the value.
        if let Some(box_fragment) = fragment.retrieve_box_fragment() &&
            longhand_id == LonghandId::Transform &&
            let Ok(string) = serialize_transform_value(style, Some(&box_fragment))
        {
            return string;
        }

        if !matches!(
            fragment,
            Fragment::LayoutRoot(..) | Fragment::Box(..) | Fragment::Positioning(..)
        ) {
            return computed_style(Some(fragment));
        }

        // https://drafts.csswg.org/css-grid/#resolved-track-list
        // > The grid-template-rows and grid-template-columns properties are
        // > resolved value special case properties.
        //
        // > When an element generates a grid container box...
        // Other properties do not need track or collapsed table data.
        // Borrow the finalized grid for the duration of serialization only.
        if matches!(longhand_id, LonghandId::GridTemplateRows | LonghandId::GridTemplateColumns) &&
            display.inside() == DisplayInside::Grid &&
            let Some(box_fragment) = fragment.retrieve_box_fragment() &&
            let Some(SpecificLayoutInfo::Grid(info)) = box_fragment.specific_layout_info().as_deref() &&
            let Some(value) = resolve_grid_template(info, style, longhand_id)
        {
            return value;
        }

        // https://drafts.csswg.org/cssom/#resolved-value-special-case-property-like-height
        // > If the property applies to the element or pseudo-element and the resolved value of the
        // > display property is not none or contents, then the resolved value is the used value.
        // > Otherwise the resolved value is the computed value.
        //
        // However, all browsers ignore that for margin and padding properties, and resolve to a length
        // even if the property doesn't apply: https://github.com/w3c/csswg-drafts/issues/10391
        // CSSOM resolves width/height against the box selected by box-sizing.
        // Read the used border rectangle so padding floors and auto sizes are
        // handled by layout, just as for the content rectangle.
        let sizing_rect = LazyCell::new(|| {
            if *style.get_box_sizing() == style::computed_values::box_sizing::T::BorderBox &&
                let Some(box_fragment) = fragment.retrieve_box_fragment()
            {
                return box_fragment.border_rect();
            }
            fragment.base().map(|base| base.rect()).unwrap_or_default()
        });
        let margins = LazyCell::new(|| {
            fragment
                .retrieve_box_fragment()
                .map(|fragment| fragment.margin())
                .unwrap_or_default()
        });
        let padding = LazyCell::new(|| {
            fragment
                .retrieve_box_fragment()
                .map(|fragment| fragment.padding())
                .unwrap_or_default()
        });
        let used = match longhand_id {
            LonghandId::Width if resolved_size_should_be_used_value(fragment) => {
                sizing_rect.size.width
            },
            LonghandId::Height if resolved_size_should_be_used_value(fragment) => {
                sizing_rect.size.height
            },
            LonghandId::MarginBottom => margins.bottom,
            LonghandId::MarginTop => margins.top,
            LonghandId::MarginLeft => margins.left,
            LonghandId::MarginRight => margins.right,
            LonghandId::PaddingBottom => padding.bottom,
            LonghandId::PaddingTop => padding.top,
            LonghandId::PaddingLeft => padding.left,
            LonghandId::PaddingRight => padding.right,
            _ => return computed_style(Some(fragment)),
        };
        Au::from_f32_px(style.effective_zoom.unzoom(used.to_f32_px())).to_css_string()
    };

    node.fragments_for_pseudo(pseudo.clone())
        .first()
        .map(resolve_for_fragment)
        .unwrap_or_else(|| computed_style(None))
}

fn resolved_size_should_be_used_value(fragment: &Fragment) -> bool {
    // https://drafts.csswg.org/css-sizing-3/#preferred-size-properties
    // > Applies to: all elements except non-replaced inlines
    match fragment {
        Fragment::LayoutRoot(layout_root) => {
            resolved_size_should_be_used_value(&layout_root.inner())
        },
        Fragment::Box(box_fragment) => !box_fragment.with_style().is_inline_box(),
        Fragment::Float(_) |
        Fragment::Positioning(_) |
        Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
        Fragment::Image(_) |
        Fragment::IFrame(_) => true,
        Fragment::Text(_) => false,
    }
}

fn should_honor_min_size_auto(fragment: Option<&Fragment>, style: &ComputedValues) -> bool {
    // <https://drafts.csswg.org/css-sizing-3/#automatic-minimum-size>
    // For backwards-compatibility, the resolved value of an automatic minimum size is zero
    // for boxes of all CSS2 display types: block and inline boxes, inline blocks, and all
    // the table layout boxes. It also resolves to zero when no box is generated.
    //
    // <https://github.com/w3c/csswg-drafts/issues/11716>
    // However, when a box is generated and `aspect-ratio` isn't `auto`, we need to preserve
    // the automatic minimum size as `auto`.
    let Some(box_fragment) = fragment.and_then(|fragment| fragment.retrieve_box_fragment()) else {
        return false;
    };
    let flags = box_fragment.base.flags;
    flags.contains(FragmentFlags::IS_FLEX_OR_GRID_ITEM) ||
        style.get_aspect_ratio() != &AspectRatio::auto()
}

fn resolve_grid_template(
    grid_info: &SpecificTaffyGridInfo,
    style: &ComputedValues,
    longhand_id: LonghandId,
) -> Option<String> {
    let (track_info, computed_value) = match longhand_id {
        LonghandId::GridTemplateRows => (
            &grid_info.info.rows,
            &style.get_position().grid_template_rows,
        ),
        LonghandId::GridTemplateColumns => (
            &grid_info.info.columns,
            &style.get_position().grid_template_columns,
        ),
        _ => return None,
    };

    match computed_value {
        // <https://drafts.csswg.org/css-grid/#resolved-track-list-standalone>
        // > When an element generates a grid container box, the resolved value of its grid-template-rows or
        // > grid-template-columns property in a standalone axis is the used value, serialized with:
        GenericGridTemplateComponent::None | GenericGridTemplateComponent::TrackList(_) => {
            (!track_info.positions.is_empty())
                .then(|| track_info.to_track_list_string(style.effective_zoom.value()))
        },

        // <https://drafts.csswg.org/css-grid/#resolved-track-list-subgrid>
        // > When an element generates a grid container box that is a subgrid, the resolved value of the
        // > grid-template-rows and grid-template-columns properties represents the used number of columns,
        // > serialized as the subgrid keyword followed by a list representing each of its lines as a
        // > line name set of all the line’s names explicitly defined on the subgrid (not including those
        // > adopted from the parent grid), without using the repeat() notation.
        GenericGridTemplateComponent::Subgrid(names) => {
            let count = match longhand_id {
                LonghandId::GridTemplateColumns => grid_info.inherited_columns,
                _ => grid_info.inherited_rows,
            };
            Some(count.map_or_else(
                || "none".to_owned(),
                |tracks| crate::taffy::subgrid::serialize(names, tracks),
            ))
        },
    }
}

#[expect(unsafe_code)]
pub fn process_resolved_style_request_for_unstyled_node(
    context: &SharedStyleContext,
    node: ServoLayoutNode<'_>,
    pseudo: &Option<PseudoElement>,
    property: &PropertyId,
) -> String {
    if pseudo
        .as_ref()
        .is_some_and(|pseudo| !pseudo.is_before_or_after())
    {
        return String::new();
    }

    let mut tlc = ThreadLocalStyleContext::new();
    let mut context = StyleContext {
        shared: context,
        thread_local: &mut tlc,
    };

    let element = node.as_element().unwrap();
    let styles = resolve_style(
        &mut context,
        unsafe { element.dangerous_style_element() },
        RuleInclusion::All,
        pseudo.as_ref(),
        None,
    );
    let style = match pseudo {
        Some(pseudo) => {
            let Some(style) = styles.pseudos.get(pseudo) else {
                return String::new();
            };
            style
        },
        None => styles.primary(),
    };
    let longhand_id = match *property {
        PropertyId::NonCustom(id) => match id.longhand_or_shorthand() {
            Ok(longhand_id) => longhand_id,
            Err(shorthand_id) => return shorthand_to_css_string(shorthand_id, style),
        },
        PropertyId::Custom(ref name) => {
            return style.computed_value_to_string(PropertyDeclarationId::Custom(name));
        },
    };

    match longhand_id {
        // <https://drafts.csswg.org/css-sizing-3/#automatic-minimum-size>
        // The resolved value of an automatic minimum size is zero when no box is generated.
        LonghandId::MinWidth if style.get_min_width() == &Size::Auto => String::from("0px"),
        LonghandId::MinHeight if style.get_min_height() == &Size::Auto => String::from("0px"),

        // No need to care about used values here, since we're on a display: none
        // subtree, use the computed value.
        _ => style.computed_value_to_string(PropertyDeclarationId::Longhand(longhand_id)),
    }
}

/// The resolved value of a shorthand for properties whose resolved values are used values.
fn shorthand_with_used_values(
    id: ShorthandId,
    resolve: impl FnMut(LonghandId) -> String,
) -> Option<String> {
    if !matches!(
        id,
        ShorthandId::Margin |
            ShorthandId::MarginBlock |
            ShorthandId::MarginInline |
            ShorthandId::Padding |
            ShorthandId::PaddingBlock |
            ShorthandId::PaddingInline |
            ShorthandId::Inset |
            ShorthandId::InsetBlock |
            ShorthandId::InsetInline |
            ShorthandId::WebkitTransform
    ) {
        return None;
    }
    // The order is either top, right, bottom and left, or start and end.
    let mut values: Vec<_> = id.longhands().map(resolve).collect();
    if values.len() == 4 && values[3] == values[1] {
        values.pop();
    }
    if values.len() == 3 && values[2] == values[0] {
        values.pop();
    }
    if values.len() == 2 && values[1] == values[0] {
        values.pop();
    }
    Some(values.join(" "))
}

fn shorthand_to_css_string(
    id: style::properties::ShorthandId,
    style: &style::properties::ComputedValues,
) -> String {
    use style::values::resolved::Context;
    let mut block = PropertyDeclarationBlock::new();
    let mut dest = String::new();
    for longhand in id.longhands() {
        block.push(
            style.computed_or_resolved_declaration(
                longhand,
                Some(&mut Context {
                    style,
                    for_property: PropertyId::NonCustom(longhand.into()),
                    current_longhand: None,
                }),
            ),
            Importance::Normal,
        );
    }
    match block.shorthand_to_css(id, &mut dest) {
        Ok(_) => dest,
        Err(_) => String::new(),
    }
}

struct OffsetParentFragments {
    parent: Arc<BoxFragment>,
    grandparent: Option<Fragment>,
}

impl OffsetParentFragments {
    fn grandparent_box_fragment(&self) -> Option<RefOrAtomicRef<'_, Arc<BoxFragment>>> {
        self.grandparent
            .as_ref()
            .and_then(|grandparent| grandparent.retrieve_box_fragment())
    }
}
/// <https://www.w3.org/TR/2016/WD-cssom-view-1-20160317/#dom-htmlelement-offsetparent>
#[expect(unsafe_code)]
fn offset_parent_fragments(node: ServoLayoutNode<'_>) -> Option<OffsetParentFragments> {
    // 1. If any of the following holds true return null and terminate this algorithm:
    //  * The element does not have an associated CSS layout box.
    //  * The element is the root element.
    //  * The element is the HTML body element.
    let fragment = node.with_fragments(|fragments| fragments.first().cloned())?;
    let flags = fragment.base()?.flags;
    if flags.intersects(
        FragmentFlags::IS_ROOT_ELEMENT | FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT,
    ) {
        return None;
    }

    let mut fixed = fragment.retrieve_box_fragment().is_some_and(|fragment| {
        fragment.style().get_box().position == Position::Fixed
    });

    // > * The ancestor has a different `zoom` from that of the element.
    let zoom = process_current_css_zoom_query(node);

    // Walk the flat tree to account for containing blocks around slots, but
    // only expose elements in the original node's shadow-including ancestry.
    let mut candidate = node.offset_parent_candidate();
    // SAFETY: The layout query runs with script suspended.
    let mut maybe_parent_node = unsafe { node.dangerous_flat_tree_parent() };
    while let Some(parent_node) = maybe_parent_node {
        // SAFETY: As above, traversal cannot race a DOM mutation.
        maybe_parent_node = unsafe { parent_node.dangerous_flat_tree_parent() };
        let visible = Some(parent_node) == candidate;
        if visible {
            candidate = parent_node.offset_parent_candidate();
        }

        let Some(parent_fragment) = parent_node.with_fragments(|fragments| {
            Some(fragments.first()?.retrieve_box_fragment()?.clone())
        }) else {
            continue;
        };
        let style = parent_fragment.style();
        let flags = parent_fragment.base.flags;
        let establishes_fixed = style.establishes_containing_block_for_all_descendants(flags);
        if !visible {
            fixed = style.get_box().position == Position::Fixed || (fixed && !establishes_fixed);
            continue;
        }
        if fixed && !establishes_fixed {
            continue;
        }
        if establishes_fixed ||
            style.get_box().position != Position::Static ||
            style.effective_zoom.value() != zoom ||
            flags.intersects(
                FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT |
                    FragmentFlags::IS_TABLE_TH_OR_TD_ELEMENT,
            )
        {
            let grandparent = maybe_parent_node
                .and_then(|node| node.with_fragments(|fragments| fragments.first().cloned()));
            return Some(OffsetParentFragments {
                parent: parent_fragment.clone(),
                grandparent,
            });
        }
    }

    None
}

/// Static children of a static body use the root border edge as the origin.
/// Keep exact app units for offsetLeft/Top, which ignore transforms and round
/// only after subtracting the parent origin. A relative parent uses its padding edge.
/// Other offset parents, sticky
/// ancestors and fragmented paths still need the general spatial query.
pub(crate) fn in_flow_offset_parent(
    tree: &FragmentTree,
    node: ServoLayoutNode<'_>,
) -> Option<OffsetParentResponse> {
    let fragments = offset_parent_fragments(node)?;
    if fragments.parent.style().get_box().position == Position::Relative {
        return Some(OffsetParentResponse {
            node_address: fragments.parent.base.tag.map(|tag| tag.node.into()),
            rect: in_flow_border_rect(tree, node, Some(&fragments.parent))?,
        });
    }
    if !fragments.parent.is_body_element_of_html_element_root()
        || fragments.parent.style().get_box().position != Position::Static
    {
        return None;
    }
    let root = fragments.grandparent_box_fragment()?;
    if !Arc::ptr_eq(&root, &tree.root_box_fragment()?) {
        return None;
    }
    let border = in_flow_border_rect(tree, node, None)?;
    let origin = root.border_rect().origin + tree.initial_containing_block.origin.to_vector();
    Some(OffsetParentResponse {
        node_address: fragments.parent.base.tag.map(|tag| tag.node.into()),
        rect: border.translate(-origin.to_vector()),
    })
}

#[inline]
/// An inline box starts where its first part starts, but like in other browsers, its size covers
/// all lines. Other boxes only use their first fragment.
pub(crate) fn process_offset_size_query(
    layout_thread: &LayoutThread,
    node: ServoLayoutNode<'_>,
) -> Size2D<Au, CSSPixel> {
    node.with_fragments(|fragments| {
        let Some(first) = fragments.first() else {
            return Default::default();
        };
        if fragments.len() == 1 ||
            !first
                .retrieve_box_fragment()
                .is_some_and(|fragment| fragment.with_style().is_inline_box())
        {
            return first.offset_size();
        }
        fragments
            .iter()
            .filter_map(|fragment| {
                fragment.cumulative_box_area_rect(BoxAreaType::Border, layout_thread.into())
            })
            .reduce(|union, rect| union.union(&rect))
            .map_or_else(|| first.offset_size(), |union| union.size)
    })
}

pub fn process_offset_parent_query(
    layout_thread: &LayoutThread,
    scroll_tree: &ScrollTree,
    node: ServoLayoutNode<'_>,
) -> Option<OffsetParentResponse> {
    // Only consider the first fragment of the node found as per a
    // possible interpretation of the specification: "[...] return the
    // y-coordinate of the top border edge of the first CSS layout box
    // associated with the element [...]"
    //
    // FIXME: Browsers implement this all differently (e.g., [1]) -
    // Firefox does returns the union of all layout elements of some
    // sort. Chrome returns the first fragment for a block element (the
    // same as ours) or the union of all associated fragments in the
    // first containing block fragment for an inline element. We could
    // implement Chrome's behavior, but our fragment tree currently
    // provides insufficient information.
    //
    // [1]: https://github.com/w3c/csswg-drafts/issues/4541
    // > 1. If the element is the HTML body element or does not have any associated CSS
    //      layout box return zero and terminate this algorithm.
    let fragment = node.with_fragments(|fragments| fragments.first().cloned())?;
    let mut border_box =
        fragment.cumulative_box_area_rect(BoxAreaType::Border, layout_thread.into())?;
    let cumulative_sticky_offsets = fragment.spatial_tree_node().map(|node_id| {
        scroll_tree
            .cumulative_sticky_offsets(node_id)
            .map(Au::from_f32_px)
            .cast_unit()
    });
    border_box = border_box.translate(cumulative_sticky_offsets.unwrap_or_default());

    border_box.size = process_offset_size_query(layout_thread, node);

    // 2.  If the offsetParent of the element is null return the x-coordinate of the left
    //     border edge of the first CSS layout box associated with the element, relative to
    //     the initial containing block origin, ignoring any transforms that apply to the
    //     element and its ancestors, and terminate this algorithm.
    let Some(offset_parent_fragment) = offset_parent_fragments(node) else {
        return Some(OffsetParentResponse {
            node_address: None,
            rect: border_box,
        });
    };

    let parent_fragment = &offset_parent_fragment.parent;
    let parent_is_static_body_element = parent_fragment
        .base
        .flags
        .contains(FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT) &&
        parent_fragment.style().get_box().position == Position::Static;

    // For `offsetLeft`:
    // 3. Return the result of subtracting the y-coordinate of the top padding edge of the
    //    first CSS layout box associated with the offsetParent of the element from the
    //    y-coordinate of the top border edge of the first CSS layout box associated with the
    //    element, relative to the initial containing block origin, ignoring any transforms
    //    that apply to the element and its ancestors.
    //
    // We generalize this for `offsetRight` as described in the specification.
    //
    // The spec (https://www.w3.org/TR/cssom-view-1/#extensions-to-the-htmlelement-interface)
    // says that offsetTop/offsetLeft are always relative to the padding box of the offsetParent.
    // However, in practice this is not true in major browsers in the case that the offsetParent is the body
    // element and the body element is position:static. In that case offsetLeft/offsetTop are computed
    // relative to the root node's border box.
    //
    // See <https://github.com/w3c/csswg-drafts/issues/10549>.
    let parent_offset_rect = if parent_is_static_body_element {
        if let Some(grandparent_fragment) = offset_parent_fragment.grandparent_box_fragment() {
            grandparent_fragment.offset_by_cumulative_content_offset(
                &grandparent_fragment.border_rect(),
                layout_thread.into(),
            )
        } else {
            parent_fragment.offset_by_cumulative_content_offset(
                &parent_fragment.padding_rect(),
                layout_thread.into(),
            )
        }
    } else {
        parent_fragment.offset_by_cumulative_content_offset(
            &parent_fragment.padding_rect(),
            layout_thread.into(),
        )
    }
    .translate(
        cumulative_sticky_offsets
            .and_then(|_| parent_fragment.spatial_tree_node())
            .map(|node_id| {
                scroll_tree
                    .cumulative_sticky_offsets(node_id)
                    .map(Au::from_f32_px)
                    .cast_unit()
            })
            .unwrap_or_default(),
    );

    border_box = border_box.translate(-parent_offset_rect.origin.to_vector());

    Some(OffsetParentResponse {
        node_address: parent_fragment.base.tag.map(|tag| tag.node.into()),
        rect: border_box,
    })
}

fn is_containing_block_for_position(
    position: Position,
    ancestor_style: &ServoArc<ComputedValues>,
    ancestor_flags: FragmentFlags,
) -> bool {
    match position {
        Position::Static | Position::Relative | Position::Sticky => {
            !ancestor_style.is_inline_box(ancestor_flags)
        },
        Position::Absolute => {
            ancestor_style.establishes_containing_block_for_absolute_descendants(ancestor_flags)
        },
        Position::Fixed => {
            ancestor_style.establishes_containing_block_for_all_descendants(ancestor_flags)
        },
    }
}

fn containing_block_for_node<'a>(node: ServoLayoutNode<'a>) -> Option<ServoLayoutNode<'a>> {
    let node_style = node.with_layout_box_base(|base| base.style.clone())?;
    let position = node_style.get_box().position;
    let mut current_ancestor = node;

    #[expect(unsafe_code)]
    while let Some(ancestor) =
        unsafe { current_ancestor.dangerous_flat_tree_parent_considering_pseudos() }
    {
        current_ancestor = ancestor;

        let Some((ancestor_style, ancestor_flags)) = ancestor
            .with_layout_box_base(|base| (base.style.clone(), base.base_fragment_info.flags))
        else {
            continue;
        };

        if is_containing_block_for_position(position, &ancestor_style, ancestor_flags) {
            return Some(ancestor);
        }
    }
    None
}

fn containing_block_fragment(
    node: ServoLayoutNode,
    fragment: &BoxFragment,
) -> Option<Arc<BoxFragment>> {
    let containing_block_node = containing_block_for_node(node)?;
    containing_block_node.with_layout_box_base(|layout_box_base| {
        let fragments = layout_box_base.fragments();

        // When there is more than a single fragment the containing block has been fragmented,
        // so we need to search for the fragment that contains the one we are looking for.
        if fragments.len() > 1 {
            for potential_fragment in fragments.iter() {
                if let Some(potential_box_fragment) = potential_fragment.retrieve_box_fragment() &&
                    potential_box_fragment
                        .children
                        .iter()
                        .any(|child_fragment| child_fragment.is_box_fragment(fragment))
                {
                    return Some(potential_box_fragment.clone());
                }
            }
        }

        // Fall back to the first fragment which is necessary for the case of inline
        // formatting contexts which establish containing blocks for their nested contents.
        Some(fragments.first()?.retrieve_box_fragment()?.clone())
    }).flatten()
}

/// An implementation of `scrollParent` that can also be used to for `scrollIntoView`:
/// <https://drafts.csswg.org/cssom-view/#dom-htmlelement-scrollparent>.
///
#[inline]
pub(crate) fn process_scroll_container_query(
    node: Option<ServoLayoutNode<'_>>,
    query_flags: ScrollContainerQueryFlags,
    viewport_overflow: AxesOverflow,
    viewport_writing_mode: WritingMode,
) -> Option<ScrollContainerResponse> {
    let Some(node) = node else {
        return Some(ScrollContainerResponse::Viewport(
            viewport_overflow,
            viewport_writing_mode,
        ));
    };

    // 1. If any of the following holds true, return null and terminate this algorithm:
    //  - The element does not have an associated box.
    let (style, flags) =
        node.with_layout_box_base(|base| (base.style.clone(), base.base_fragment_info.flags))?;

    // - The element is the root element.
    // - The element is the body element.
    //
    // Note: We only do this for `scrollParent`, which needs to be null. But `scrollIntoView` on the
    // `<body>` or root element should still bring it into view by scrolling the viewport.
    if query_flags.contains(ScrollContainerQueryFlags::ForScrollParent) &&
        flags.intersects(
            FragmentFlags::IS_ROOT_ELEMENT | FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT,
        )
    {
        return None;
    }

    if query_flags.contains(ScrollContainerQueryFlags::Inclusive) &&
        style.establishes_scroll_container(flags)
    {
        return Some(ScrollContainerResponse::Element(
            node.opaque().into(),
            style.effective_overflow(flags),
            style.writing_mode,
        ));
    }

    // - The element’s computed value of the position property is fixed and no ancestor
    //   establishes a fixed position containing block.
    //
    // This is handled below in step 2.

    // 2. Let ancestor be the containing block of the element in the flat tree and repeat these substeps:
    // - If ancestor is the initial containing block, return the scrollingElement for the
    //   element’s document if it is not closed-shadow-hidden from the element, otherwise
    //   return null.
    // - If ancestor is not closed-shadow-hidden from the element, and is a scroll
    //   container, terminate this algorithm and return ancestor.
    // - If the computed value of the position property of ancestor is fixed, and no
    //   ancestor establishes a fixed position containing block, terminate this algorithm
    //   and return null.
    // - Let ancestor be the containing block of ancestor in the flat tree.
    //
    // Notes: We don't follow the specification exactly below, but we follow the spirit.
    //
    // TODO: Handle the situation where the ancestor is "closed-shadow-hidden" from the element.
    let mut current_position_value = style.get_box().position;
    let mut current_ancestor = node;

    #[expect(unsafe_code)]
    while let Some(ancestor) = unsafe { current_ancestor.dangerous_flat_tree_parent() } {
        current_ancestor = ancestor;

        let Some((ancestor_style, ancestor_flags)) = ancestor
            .with_layout_box_base(|base| (base.style.clone(), base.base_fragment_info.flags))
        else {
            continue;
        };

        if !is_containing_block_for_position(
            current_position_value,
            &ancestor_style,
            ancestor_flags,
        ) {
            continue;
        }

        if ancestor_style.establishes_scroll_container(ancestor_flags) {
            return Some(ScrollContainerResponse::Element(
                ancestor.opaque().into(),
                ancestor_style.effective_overflow(ancestor_flags),
                ancestor_style.writing_mode,
            ));
        }

        current_position_value = ancestor_style.get_box().position;
    }

    match current_position_value {
        Position::Fixed => None,
        _ => Some(ScrollContainerResponse::Viewport(
            viewport_overflow,
            viewport_writing_mode,
        )),
    }
}

/// <https://html.spec.whatwg.org/multipage/#get-the-text-steps>
pub fn get_the_text_steps(node: ServoLayoutNode<'_>) -> String {
    // Step 1: If element is not being rendered or if the user agent is a non-CSS user agent, then
    // return element's descendant text content.
    // This is taken care of in HTMLElement code

    // Step 2: Let results be a new empty list.
    let mut results = Vec::new();
    let mut max_req_line_break_count = 0;

    // Step 3: For each child node node of element:
    let mut state = Default::default();
    collect_rendered_children(node, &mut state, TextContext::Html, &mut results);

    let mut output = String::new();
    for item in results {
        match item {
            InnerOrOuterTextItem::Text(s) => {
                // Step 3.
                if !s.is_empty() {
                    if max_req_line_break_count > 0 {
                        // Step 5.
                        output.extend(std::iter::repeat_n('\u{000A}', max_req_line_break_count));
                        max_req_line_break_count = 0;
                    }
                    output.push_str(&s);
                }
            },
            InnerOrOuterTextItem::RequiredLineBreakCount(count) => {
                // Step 4.
                if output.is_empty() {
                    // Remove required line break count at the start.
                    continue;
                }
                // Store the count if it's the max of this run, but it may be ignored if no text
                // item is found afterwards, which means that these are consecutive line breaks at
                // the end.
                if count > max_req_line_break_count {
                    max_req_line_break_count = count;
                }
            },
        }
    }
    output
}

enum InnerOrOuterTextItem {
    Text(Cow<'static, str>),
    RequiredLineBreakCount(usize),
}

#[derive(Clone)]
struct RenderedTextCollectionState {
    // Consumed by the first eligible text run, including nested inline text.
    first_letter: Option<ServoArc<ComputedValues>>,
    /// Used to make sure we don't add a `\n` before the first row
    first_table_row: bool,
    /// Used to make sure we don't add a `\t` before the first column
    first_table_cell: bool,
    /// Keeps track of whether we're inside a table, since there are special rules like ommiting everything that's not
    /// inside a TableCell/TableCaption
    within_table: bool,
    /// Determines whether we truncate leading whitespaces for normal nodes or not
    may_start_with_whitespace: bool,
    /// Is set whenever we truncated a white space char, used to prepend a single space before the next element,
    /// that way we truncate trailing white space without having to look ahead
    did_truncate_trailing_white_space: bool,
    /// Is set to true when we're rendering the children of TableCell/TableCaption elements, that way we render
    /// everything inside those as normal, while omitting everything that's in a Table but NOT in a Cell/Caption
    within_table_content: bool,
}

impl Default for RenderedTextCollectionState {
    fn default() -> Self {
        RenderedTextCollectionState {
            first_letter: None,
            first_table_row: true,
            first_table_cell: true,
            may_start_with_whitespace: true,
            did_truncate_trailing_white_space: false,
            within_table: false,
            within_table_content: false,
        }
    }
}

// Inline SVG is painted as a single replaced box. Walk its text-bearing
// elements explicitly, without collecting indentation, titles or definitions.
#[derive(Clone, Copy, PartialEq)]
enum TextContext {
    Html,
    SvgContainer,
    SvgText,
}

// Options may be nested in arbitrary light DOM wrappers. Visit them in
// document order without recursing through unstyled descendants.
fn walk_select_descendants<'dom>(
    root: ServoLayoutNode<'dom>,
    mut descend: impl FnMut(ServoLayoutNode<'dom>) -> bool,
) {
    let mut pending = Vec::new();
    let mut parent = root;
    loop {
        let start = pending.len();
        pending.extend(parent.dom_children());
        pending[start..].reverse();
        loop {
            let Some(child) = pending.pop() else {
                return;
            };
            if descend(child) {
                parent = child;
                break;
            }
        }
    }
}

// Native selects paint their own UI. Their light DOM options have no layout
// boxes, but contribute the option text irrespective of selection or label.
fn collect_select_text(node: ServoLayoutNode<'_>, items: &mut Vec<InnerOrOuterTextItem>) {
    walk_select_descendants(node, |child| {
        let Some(element) = child.as_element() else {
            return false;
        };
        match element.type_id() {
            Some(LayoutNodeType::Element(LayoutElementType::HTMLOptionElement)) => {
                items.push(InnerOrOuterTextItem::RequiredLineBreakCount(1));
                items.push(InnerOrOuterTextItem::Text(Cow::Owned(option_text(child))));
                items.push(InnerOrOuterTextItem::RequiredLineBreakCount(1));
                false
            },
            Some(LayoutNodeType::Element(LayoutElementType::HTMLOptGroupElement)) => {
                // Even an empty group separates adjacent text.
                items.push(InnerOrOuterTextItem::RequiredLineBreakCount(1));
                true
            },
            Some(LayoutNodeType::Element(LayoutElementType::HTMLSelectElement)) => false,
            _ => true,
        }
    });
}

/// <https://html.spec.whatwg.org/multipage/#collect-option-text>
fn option_text(node: ServoLayoutNode<'_>) -> String {
    let mut text = String::new();
    let mut space = false;
    walk_select_descendants(node, |child| {
        if child.is_text_node() {
            for ch in child.text_content().chars() {
                if ch.is_ascii_whitespace() {
                    space = !text.is_empty();
                } else {
                    if space {
                        text.push(' ');
                        space = false;
                    }
                    text.push(ch);
                }
            }
        }
        child.as_element().is_some_and(|element| element.local_name() != &local_name!("script"))
    });
    text
}

fn collect_rendered_children(
    node: ServoLayoutNode<'_>,
    state: &mut RenderedTextCollectionState,
    context: TextContext,
    items: &mut Vec<InnerOrOuterTextItem>,
) {
    let Some(element) = node.as_element() else {
        return;
    };
    if matches!(element.type_id(), Some(LayoutNodeType::Element(LayoutElementType::HTMLSelectElement))) {
        state.first_letter = None;
        collect_select_text(node, items);
        return;
    }
    // Mirror the inline formatting context: only a block container can
    // supply a first-letter style. An atomic inline starts a new context.
    let first_letter_container = element.style_data().is_some_and(|data| {
        let data = data.element_data.borrow();
        let Some(style) = data.styles.get_primary() else {
            return false;
        };
        let display = style.get_box().display;
        if display.is_inline_flow() || display == Display::Contents {
            return false;
        }
        // A nested block can supply its ancestor's first formatted line.
        // Atomic inlines and generated leading content interrupt that line.
        let inherited = state.first_letter.take();
        if matches!(display.inside(), DisplayInside::Flow | DisplayInside::FlowRoot) &&
            data.styles.pseudos.get(&PseudoElement::Before).is_none()
        {
            state.first_letter = data.styles.pseudos.get(&PseudoElement::FirstLetter).cloned();
            if state.first_letter.is_none() && display == Display::Block {
                state.first_letter = inherited;
            }
        }
        true
    });
    // In closed details only the first direct summary is assigned to the
    // visible slot. Text children have no style of their own to signal this.
    let closed_details = element.local_name() == &local_name!("details") &&
        node.as_html_element().is_some() &&
        element.attribute(&ns!(), &local_name!("open")).is_none();
    for child in node.dom_children() {
        if closed_details && !child.as_html_element().is_some_and(|summary| {
            summary.local_name() == &local_name!("summary")
        }) {
            continue;
        }
        items.append(&mut rendered_text_collection_steps(child, state, context));
        if closed_details {
            break;
        }
    }
    if first_letter_container {
        state.first_letter = None;
    }
}

/// <https://html.spec.whatwg.org/multipage/#rendered-text-collection-steps>
#[expect(unsafe_code)]
fn rendered_text_collection_steps(
    node: ServoLayoutNode<'_>,
    state: &mut RenderedTextCollectionState,
    context: TextContext,
) -> Vec<InnerOrOuterTextItem> {
    // Step 1. Let items be the result of running the rendered text collection
    // steps with each child node of node in tree order,
    // and then concatenating the results to a single list.
    let mut items = vec![];
    if !node.is_connected() || !(node.is_element() || node.is_text_node()) {
        return items;
    }

    match node.type_id() {
        Some(LayoutNodeType::Text) => {
            if context == TextContext::SvgContainer {
                return items;
            }
            if let Some(parent_node) = unsafe { node.dangerous_dom_parent() } {
                match parent_node.type_id() {
                    // Any text contained in these elements must be ignored.
                    Some(
                        LayoutNodeType::Element(LayoutElementType::HTMLCanvasElement) |
                        LayoutNodeType::Element(LayoutElementType::HTMLImageElement) |
                        LayoutNodeType::Element(LayoutElementType::HTMLIFrameElement) |
                        LayoutNodeType::Element(LayoutElementType::HTMLObjectElement) |
                        LayoutNodeType::Element(LayoutElementType::HTMLInputElement) |
                        LayoutNodeType::Element(LayoutElementType::HTMLTextAreaElement) |
                        LayoutNodeType::Element(LayoutElementType::HTMLMediaElement),
                    ) => {
                        return items;
                    },
                    Some(LayoutNodeType::Element(LayoutElementType::HTMLSelectElement)) => {
                        return items;
                    },
                    _ => {},
                }

                // Tables are also a bit special, mainly by only allowing
                // content within TableCell or TableCaption elements once
                // we're inside a Table.
                if state.within_table && !state.within_table_content {
                    return items;
                }

                let Some(parent_element) = parent_node.as_element() else {
                    return items;
                };
                let Some(style_data) = parent_element.style_data() else {
                    return items;
                };

                let element_data = style_data.element_data.borrow();
                let Some(style) = element_data.styles.get_primary() else {
                    return items;
                };

                // Step 2: If node's computed value of 'visibility' is not 'visible', then return items.
                //
                // We need to do this check here on the Text fragment, if we did it on the element and
                // just skipped rendering all child nodes then there'd be no way to override the
                // visibility in a child node.
                if style.get_inherited_box().visibility != Visibility::Visible {
                    return items;
                }

                // Native select descendants are collected independently above.
                let display = style.get_box().display;
                if display == Display::None {
                    return items;
                }

                let text_content = node.text_content();

                let white_space_collapse = style.get_white_space_collapse();
                let preserve_whitespace = matches!(
                    white_space_collapse,
                    WhiteSpaceCollapseValue::Preserve | WhiteSpaceCollapseValue::BreakSpaces
                );
                let is_inline = matches!(
                    display,
                    Display::InlineBlock | Display::InlineFlex | Display::InlineGrid
                );

                // Now we need to decide on whether to remove beginning white space or not, this
                // is mainly decided by the elements we rendered before, but may be overwritten by the white-space
                // property.
                let trim_leading_white_space =
                    !preserve_whitespace && (state.may_start_with_whitespace || is_inline);
                // FIXME: This assumes the element always start at a word boundary. But can fail:
                // a<span style="text-transform: capitalize">b</span>c
                let on_word_boundary = true;

                // Step 4: If node is a Text node, then for each CSS text box produced by node, in
                // content order, compute the text of the box after application of the CSS
                // 'white-space' processing rules and 'text-transform' rules, set items to the list
                // of the resulting strings, and return items. The CSS 'white-space' processing
                // rules are slightly modified: collapsible spaces at the end of lines are always
                // collapsed, but they are only removed if the line is the last line of the block,
                // or it ends with a br element. Soft hyphens should be preserved.
                let mut transformed_text = String::with_capacity(text_content.len());
                let mut append = |text: &str, run_style: &ComputedValues| {
                    let trim = trim_leading_white_space && transformed_text.is_empty();
                    let boundary = on_word_boundary && transformed_text.is_empty();
                    for iteration in TextTransformationIterator::new(text, run_style, trim, boundary) {
                        transformed_text.extend(iteration.characters());
                    }
                };
                let first_letter_run = state.first_letter.as_ref().and_then(|style| {
                    let range = first_letter_range(&text_content);
                    (!range.is_empty()).then_some((style, range))
                });
                if let Some((first_letter, range)) = first_letter_run {
                    append(&text_content[..range.start], style);
                    append(&text_content[range.clone()], first_letter);
                    append(&text_content[range.end..], style);
                    state.first_letter = None;
                } else {
                    append(&text_content, style);
                }

                // pre-line collapses spaces, but preserves segment breaks
                // even at the end of a text node (including before a br).
                let preserve_trailing = preserve_whitespace ||
                    (white_space_collapse == &WhiteSpaceCollapseValue::PreserveBreaks &&
                        transformed_text.ends_with('\n'));

                let is_final_character_whitespace = transformed_text
                    .chars()
                    .next_back()
                    .filter(char::is_ascii_whitespace)
                    .is_some();

                let is_first_character_whitespace = transformed_text
                    .chars()
                    .next()
                    .filter(char::is_ascii_whitespace)
                    .is_some();

                // By truncating trailing white space and then adding it back in once we
                // encounter another text node we can ensure no trailing white space for
                // normal text without having to look ahead
                if state.did_truncate_trailing_white_space && !is_first_character_whitespace {
                    items.push(InnerOrOuterTextItem::Text(Cow::Borrowed(" ")));
                };

                if !transformed_text.is_empty() {
                    // Here we decide whether to keep or truncate the final white
                    // space character, if there is one.
                    if is_final_character_whitespace && !preserve_trailing {
                        state.may_start_with_whitespace = false;
                        state.did_truncate_trailing_white_space = true;
                        transformed_text.pop();
                    } else {
                        state.may_start_with_whitespace = is_final_character_whitespace;
                        state.did_truncate_trailing_white_space = false;
                    }
                    items.push(InnerOrOuterTextItem::Text(Cow::Owned(transformed_text)));
                }
            } else {
                // If we don't have a parent element then there's no style data available,
                // in this (pretty unlikely) case we just return the Text fragment as is.
                items.push(InnerOrOuterTextItem::Text(Cow::Owned(
                    node.text_content().deref().into(),
                )));
            }
        },
        Some(LayoutNodeType::Element(LayoutElementType::HTMLBRElement)) => {
            let Some(data) = node.as_element().and_then(|element| element.style_data()) else {
                return items;
            };
            let element_data = data.element_data.borrow();
            if element_data.styles.get_primary().is_none_or(|style| {
                style.get_box().display == Display::None ||
                    style.get_inherited_box().visibility != Visibility::Visible
            }) {
                return items;
            }
            state.first_letter = None;
            // Step 5: If node is a br element, then append a string containing a single U+000A
            // LF code point to items.
            state.did_truncate_trailing_white_space = false;
            state.may_start_with_whitespace = true;
            items.push(InnerOrOuterTextItem::Text(Cow::Borrowed("\u{000A}")));
        },
        _ => {
            // First we need to gather some infos to setup the various flags
            // before rendering the child nodes
            let Some(element) = node.as_element() else {
                return items;
            };
            let Some(style_data) = element.style_data() else {
                return items;
            };

            let element_data = style_data.element_data.borrow();
            let Some(style) = element_data.styles.get_primary() else {
                return items;
            };
            let svg_root = matches!(
                node.type_id(),
                Some(LayoutNodeType::Element(LayoutElementType::SVGSVGElement))
            );
            if style.get_box().display == Display::None {
                return items;
            }
            let context = if svg_root {
                TextContext::SvgContainer
            } else if context != TextContext::Html {
                match (&**element.local_name(), context) {
                    ("text", TextContext::SvgContainer) => TextContext::SvgText,
                    ("tspan" | "textPath", TextContext::SvgText) => TextContext::SvgText,
                    ("foreignObject", TextContext::SvgContainer) => TextContext::Html,
                    ("g" | "switch", TextContext::SvgContainer) | ("a", _) => context,
                    _ => return items,
                }
            } else {
                TextContext::Html
            };
            let inherited_box = style.get_inherited_box();

            if inherited_box.visibility != Visibility::Visible {
                // If the element is not visible, then we'll immediately render all children,
                // skipping all other processing.
                // We can't just stop here since a child can override a parents visibility.
                if !matches!(element.type_id(), Some(LayoutNodeType::Element(LayoutElementType::HTMLSelectElement))) {
                    collect_rendered_children(node, state, context, &mut items);
                }
                return items;
            }

            let style_box = style.get_box();
            let display = style_box.display;
            let mut surrounding_line_breaks = 0;

            // Treat absolutely positioned or floated elements like Block elements
            if style_box.position == Position::Absolute || style_box.float != Float::None {
                surrounding_line_breaks = 1;
            }

            // Depending on the display property we have to do various things
            // before we can render the child nodes.
            match display {
                Display::Table => {
                    surrounding_line_breaks = 1;
                    state.within_table = true;
                },
                // Step 6: If node's computed value of 'display' is 'table-cell',
                // and node's CSS box is not the last 'table-cell' box of its
                // enclosing 'table-row' box, then append a string containing
                // a single U+0009 TAB code point to items.
                Display::TableCell => {
                    if !state.first_table_cell {
                        items.push(InnerOrOuterTextItem::Text(Cow::Borrowed(
                            "\u{0009}", /* tab */
                        )));
                        // Make sure we don't add a white-space we removed from the previous node
                        state.did_truncate_trailing_white_space = false;
                    }
                    state.first_table_cell = false;
                    state.within_table_content = true;
                },
                // Step 7: If node's computed value of 'display' is 'table-row',
                // and node's CSS box is not the last 'table-row' box of the nearest
                // ancestor 'table' box, then append a string containing a single U+000A
                // LF code point to items.
                Display::TableRow => {
                    if !state.first_table_row {
                        items.push(InnerOrOuterTextItem::Text(Cow::Borrowed(
                            "\u{000A}", /* Line Feed */
                        )));
                        // Make sure we don't add a white-space we removed from the previous node
                        state.did_truncate_trailing_white_space = false;
                    }
                    state.first_table_row = false;
                    state.first_table_cell = true;
                },
                // Step 9: If node's used value of 'display' is block-level or 'table-caption',
                // then append 1 (a required line break count) at the beginning and end of items.
                _ if display.outside() == DisplayOutside::Block => {
                    surrounding_line_breaks = 1;
                },
                Display::TableCaption => {
                    surrounding_line_breaks = 1;
                    state.within_table_content = true;
                },
                // InlineBlock's are a bit strange, in that they don't produce a Linebreak, yet
                // disable white space truncation before and after it, making it one of the few
                // cases where one can have multiple white space characters following one another.
                Display::InlineFlex | Display::InlineGrid | Display::InlineBlock
                    if state.did_truncate_trailing_white_space =>
                {
                    items.push(InnerOrOuterTextItem::Text(Cow::Borrowed(" ")));
                    state.did_truncate_trailing_white_space = false;
                    state.may_start_with_whitespace = true;
                },
                _ => {},
            }

            match node.type_id() {
                // Step 8: If node is a p element, then append 2 (a required line break count) at
                // the beginning and end of items.
                Some(LayoutNodeType::Element(LayoutElementType::HTMLParagraphElement)) => {
                    surrounding_line_breaks = 2;
                },
                // Option/OptGroup elements should go on separate lines, by treating them like
                // Block elements we can achieve that.
                Some(
                    LayoutNodeType::Element(LayoutElementType::HTMLOptionElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLOptGroupElement),
                ) => {
                    surrounding_line_breaks = 1;
                },
                _ => {},
            }

            if surrounding_line_breaks > 0 {
                items.push(InnerOrOuterTextItem::RequiredLineBreakCount(
                    surrounding_line_breaks,
                ));
                state.did_truncate_trailing_white_space = false;
                state.may_start_with_whitespace = true;
            }

            match node.type_id() {
                // Any text/content contained in these elements is ignored.
                // However we still need to check whether we have to prepend a
                // space, since for example <span>asd <input> qwe</span> must
                // product "asd  qwe" (note the 2 spaces)
                Some(
                    LayoutNodeType::Element(LayoutElementType::HTMLCanvasElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLImageElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLIFrameElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLObjectElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLInputElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLTextAreaElement) |
                    LayoutNodeType::Element(LayoutElementType::HTMLMediaElement),
                ) => {
                    state.first_letter = None;
                    if display != Display::Block && state.did_truncate_trailing_white_space {
                        items.push(InnerOrOuterTextItem::Text(Cow::Borrowed(" ")));
                        state.did_truncate_trailing_white_space = false;
                    };
                    state.may_start_with_whitespace = false;
                },
                _ => {
                    // Now we can finally iterate over all children, appending whatever
                    // they produce to items.
                    collect_rendered_children(node, state, context, &mut items);
                },
            }

            // Depending on the display property we still need to do some
            // cleanup after rendering all child nodes
            match display {
                Display::InlineFlex | Display::InlineGrid | Display::InlineBlock => {
                    state.did_truncate_trailing_white_space = false;
                    state.may_start_with_whitespace = false;
                },
                Display::Table => {
                    state.within_table = false;
                },
                Display::TableCell | Display::TableCaption => {
                    state.within_table_content = false;
                },
                _ => {},
            }

            if surrounding_line_breaks > 0 {
                items.push(InnerOrOuterTextItem::RequiredLineBreakCount(
                    surrounding_line_breaks,
                ));
                state.did_truncate_trailing_white_space = false;
                state.may_start_with_whitespace = true;
            }
        },
    };
    items
}

pub fn find_character_offset_in_fragment_descendants(
    node: &ServoLayoutNode,
    stacking_context_tree: &StackingContextTree,
    point_in_viewport: Point2D<Au, CSSPixel>,
) -> Option<(OpaqueNode, Utf32CodeUnits)> {
    let mut search = ClosestFragmentSearch::default();
    for fragment in &node.fragments_for_pseudo(None) {
        if let Some(point_in_fragment) =
            stacking_context_tree.offset_in_fragment(fragment, point_in_viewport)
        {
            search.collect_relevant_children(fragment, point_in_fragment);
        }
    }
    search.into_dom_position()
}

pub fn process_containing_block_query(node: ServoLayoutNode) -> Option<UntrustedNodeAddress> {
    let containing_block = containing_block_for_node(node);
    containing_block.map(|node| node.opaque().into())
}

pub fn process_containing_block_descendant_query(
    possible_ancestor: ServoLayoutNode,
    mut possible_descendant: ServoLayoutNode,
) -> bool {
    while let Some(establishing_node) = containing_block_for_node(possible_descendant) {
        if establishing_node == possible_ancestor {
            return true;
        }
        possible_descendant = establishing_node;
    }
    false
}

pub fn process_resolved_font_style_query<'dom, E>(
    context: &SharedStyleContext,
    node: E,
    value: &str,
    url_data: ServoUrl,
    shared_lock: &SharedRwLock,
) -> Option<ServoArc<Font>>
where
    E: LayoutNode<'dom>,
{
    fn create_font_declaration(
        value: &str,
        url_data: &ServoUrl,
        quirks_mode: QuirksMode,
    ) -> Option<PropertyDeclarationBlock> {
        let mut declarations = SourcePropertyDeclaration::default();
        let result = parse_one_declaration_into(
            &mut declarations,
            PropertyId::NonCustom(ShorthandId::Font.into()),
            value,
            Origin::Author,
            &UrlExtraData(url_data.get_arc()),
            None,
            ParsingMode::DEFAULT,
            quirks_mode,
            CssRuleType::Style,
        );
        let declarations = match result {
            Ok(()) => {
                let mut block = PropertyDeclarationBlock::new();
                block.extend(declarations.drain(), Importance::Normal);
                block
            },
            Err(_) => return None,
        };
        // TODO: Force to set line-height property to 'normal' font property.
        Some(declarations)
    }
    fn resolve_for_declarations<'dom, E>(
        context: &SharedStyleContext,
        parent_style: Option<&ComputedValues>,
        declarations: PropertyDeclarationBlock,
        shared_lock: &SharedRwLock,
    ) -> ServoArc<ComputedValues>
    where
        E: LayoutNode<'dom>,
    {
        let parent_style = match parent_style {
            Some(parent) => parent,
            None => context.stylist.device().default_computed_values(),
        };
        context
            .stylist
            .compute_for_declarations::<DangerousStyleElementOf<'dom, E::ConcreteTypeBundle>>(
                &context.guards,
                parent_style,
                ServoArc::new(shared_lock.wrap(declarations)),
            )
    }

    // https://html.spec.whatwg.org/multipage/#dom-context-2d-font
    // 1. Parse the given font property value
    let quirks_mode = context.quirks_mode();
    let declarations = create_font_declaration(value, &url_data, quirks_mode)?;

    // TODO: Reject 'inherit' and 'initial' values for the font property.

    // 2. Get resolved styles for the parent element
    let element = node.as_element().unwrap();
    let parent_style = if node.is_connected() {
        if element.style_data().is_some() {
            element.style(context)
        } else {
            let mut tlc = ThreadLocalStyleContext::new();
            let mut context = StyleContext {
                shared: context,
                thread_local: &mut tlc,
            };
            #[expect(unsafe_code)]
            let styles = resolve_style(
                &mut context,
                unsafe { element.dangerous_style_element() },
                RuleInclusion::All,
                None,
                None,
            );
            styles.primary().clone()
        }
    } else {
        let default_declarations =
            create_font_declaration("10px sans-serif", &url_data, quirks_mode).unwrap();
        resolve_for_declarations::<E>(context, None, default_declarations, shared_lock)
    };

    // 3. Resolve the parsed value with resolved styles of the parent element
    let computed_values =
        resolve_for_declarations::<E>(context, Some(&*parent_style), declarations, shared_lock);

    Some(computed_values.clone_font())
}

pub(crate) fn transform_au_rectangle(
    rect_to_transform: Rect<Au, CSSPixel>,
    transform: FastLayoutTransform,
) -> Option<Rect<Au, CSSPixel>> {
    transform_f32_rectangle(
        au_rect_to_f32_rect(rect_to_transform).cast_unit(),
        transform,
    )
    .map(|transformed_rect| f32_rect_to_au_rect(transformed_rect).cast_unit())
}

pub(crate) fn transform_f32_rectangle(
    rect_to_transform: Rect<f32, LayoutPixel>,
    transform: FastLayoutTransform,
) -> Option<Rect<f32, LayoutPixel>> {
    match transform {
        FastLayoutTransform::Offset(offset) => Some(rect_to_transform.translate(offset)),
        FastLayoutTransform::Transform { transform, .. } => {
            transform.outer_transformed_rect(&rect_to_transform)
        },
    }
}

pub(crate) fn process_effective_overflow_query(node: ServoLayoutNode<'_>) -> Option<AxesOverflow> {
    node.with_fragments(|fragments| {
        let box_fragment = fragments.first()?.retrieve_box_fragment()?;

        Some(
            box_fragment
                .style()
                .effective_overflow(box_fragment.base.flags),
        )
    })
}

impl BoxFragment {
    fn resolved_insets_for_non_static(
        &self,
        node: ServoLayoutNode,
        style: &ComputedValues,
        initial_containing_block: &PhysicalRect<Au>,
    ) -> Option<PhysicalSides<AuOrAuto>> {
        match style.get_box().position {
            Position::Static => None,
            Position::Relative => {
                self.resolved_insets_for_relative(node, style, initial_containing_block)
            },
            Position::Absolute | Position::Fixed => {
                self.resolved_insets_for_absolute(node, style, initial_containing_block)
            },
            Position::Sticky => Some(**self.resolved_sticky_insets()?),
        }
    }

    fn resolved_insets_for_relative(
        &self,
        node: ServoLayoutNode,
        style: &ComputedValues,
        initial_containing_block: &PhysicalRect<Au>,
    ) -> Option<PhysicalSides<AuOrAuto>> {
        let get_resolved_axis =
            |start: &LengthPercentageOrAuto, end: &LengthPercentageOrAuto, container_length: Au| {
                let start = start.map(|value| value.to_used_value(container_length));
                let end = end.map(|value| value.to_used_value(container_length));
                match (start.non_auto(), end.non_auto()) {
                    (None, None) => (Au::zero(), Au::zero()),
                    (None, Some(end)) => (-end, end),
                    (Some(start), None) => (start, -start),
                    // This is the overconstrained case, for which the resolved insets will
                    // simply be the computed insets.
                    (Some(start), Some(end)) => (start, end),
                }
            };

        // From <https://drafts.csswg.org/cssom/#resolved-values>:
        // "A resolved value special case property like top defined in another
        // specification If the property applies to a positioned element and the
        // resolved value of the display property is not none or contents, and
        // the property is not over-constrained, then the resolved value is the
        // used value. Otherwise the resolved value is the computed value."
        let insets = style.physical_box_offsets();
        let containing_block = containing_block_fragment(node, self);
        // > If the block size of the containing block depends on its contents, percentages behave
        // > as `auto`.
        let height_is_indefinite = containing_block.as_ref().is_some_and(|fragment| {
            let style = fragment.style();
            let offsets = style.physical_box_offsets();
            let stretches_between_insets = style.get_box().position.is_absolutely_positioned() &&
                !offsets.top.is_auto() &&
                !offsets.bottom.is_auto();
            style.get_position().height.is_auto() &&
                !stretches_between_insets &&
                !fragment
                    .base
                    .flags
                    .contains(FragmentFlags::IS_FLEX_OR_GRID_ITEM)
        });
        let containing_block_rect_size = containing_block
            .map(|fragment| fragment.content_rect())
            .unwrap_or(*initial_containing_block)
            .size;
        let vertical_inset = |inset| match inset {
            &LengthPercentageOrAuto::LengthPercentage(value)
                if height_is_indefinite && value.has_percentage() =>
            {
                &LengthPercentageOrAuto::Auto
            },
            inset => inset,
        };
        let (left, right) = get_resolved_axis(
            &insets.left,
            &insets.right,
            containing_block_rect_size.width,
        );
        let (top, bottom) = get_resolved_axis(
            vertical_inset(&insets.top),
            vertical_inset(&insets.bottom),
            containing_block_rect_size.height,
        );
        Some(au_or_auto_sides(PhysicalSides::new(
            top, right, bottom, left,
        )))
    }

    fn resolved_insets_for_absolute(
        &self,
        node: ServoLayoutNode,
        style: &ComputedValues,
        initial_containing_block: &PhysicalRect<Au>,
    ) -> Option<PhysicalSides<AuOrAuto>> {
        let insets = style.physical_box_offsets();
        let containing_block_rect = containing_block_fragment(node, self)
            .map(|fragment| fragment.containing_block_rect_for_absolute(style))
            .unwrap_or(*initial_containing_block);

        let margin_rect = self.margin_rect();
        let (top, bottom) = match (&insets.top, &insets.bottom) {
            (
                LengthPercentageOrAuto::LengthPercentage(top),
                LengthPercentageOrAuto::LengthPercentage(bottom),
            ) => (
                top.to_used_value(containing_block_rect.size.height),
                bottom.to_used_value(containing_block_rect.size.height),
            ),
            _ => (
                margin_rect.min_y() - containing_block_rect.min_y(),
                containing_block_rect.max_y() - margin_rect.max_y(),
            ),
        };
        let (left, right) = match (&insets.left, &insets.right) {
            (
                LengthPercentageOrAuto::LengthPercentage(left),
                LengthPercentageOrAuto::LengthPercentage(right),
            ) => (
                left.to_used_value(containing_block_rect.size.width),
                right.to_used_value(containing_block_rect.size.width),
            ),
            _ => (
                margin_rect.min_x() - containing_block_rect.min_x(),
                containing_block_rect.max_x() - margin_rect.max_x(),
            ),
        };

        Some(au_or_auto_sides(PhysicalSides::new(
            top, right, bottom, left,
        )))
    }
}

fn au_or_auto_sides(sides: PhysicalSides<Au>) -> PhysicalSides<AuOrAuto> {
    PhysicalSides::new(
        AuOrAuto::LengthPercentage(sides.top),
        AuOrAuto::LengthPercentage(sides.right),
        AuOrAuto::LengthPercentage(sides.bottom),
        AuOrAuto::LengthPercentage(sides.left),
    )
}
