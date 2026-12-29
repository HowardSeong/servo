/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Resolve anchor() insets against boxes already laid out in this containing block.

use app_units::Au;
use style::logical_geometry::{PhysicalSide, WritingMode};
use style::properties::ComputedValues;
use style::values::DashedIdent;
use style::values::computed::length_percentage::{CalcNode, ComputedLeaf};
use style::values::computed::position::AnchorSide;
use style::values::computed::{Inset, Length, Size};
use style::values::generics::length::AnchorSizeKeyword;
use style::values::generics::position::AnchorSideKeyword;
use style::values::generics::position::TreeScoped;
use style::values::specified::position::{PositionAnchorKeyword, PositionAreaTrack};

use crate::fragment_tree::Fragment;
use crate::geom::{
    LogicalSides, LogicalVec2, PhysicalRect, PhysicalSides, PhysicalSize, PhysicalVec,
};

#[derive(Clone, Copy)]
pub(super) struct AnchorValues {
    pub offsets: LogicalSides<Option<Au>>,
    pub sizes: LogicalVec2<Option<Au>>,
}

// Traverse in reverse tree order, including out-of-flow boxes at their
// original placeholders. The hoisted copies are not additional candidates.
fn find_anchor(
    fragments: &[Fragment],
    matches: &impl Fn(&ComputedValues, style::dom::OpaqueNode) -> bool,
    origin: PhysicalVec<Au>,
) -> Option<PhysicalRect<Au>> {
    for fragment in fragments.iter().rev() {
        if let Fragment::Positioning(positioning) = fragment {
            let offset = origin + positioning.base.rect().origin.to_vector();
            if let Some(rect) = find_anchor(&positioning.children, matches, offset) {
                return Some(rect);
            }
            continue;
        }
        if let Fragment::AbsoluteOrFixedPositionedPlaceholder(shared) = fragment {
            let shared = shared.borrow();
            if let Some(candidate) = shared
                .fragment
                .as_ref()
                .and_then(Fragment::retrieve_box_fragment)
            {
                if let Some(rect) = find_anchor(
                    &candidate.children,
                    matches,
                    candidate.content_rect().origin.to_vector(),
                ) {
                    return Some(rect);
                }
                if matches(&candidate.style(), candidate.base.anchor_scope) {
                    return Some(candidate.border_rect());
                }
            }
            continue;
        }
        let Some(candidate) = fragment.retrieve_box_fragment() else {
            continue;
        };
        if candidate
            .style()
            .get_box()
            .position
            .is_absolutely_positioned()
        {
            continue;
        }
        let offset = origin + candidate.content_rect().origin.to_vector();
        if let Some(rect) = find_anchor(&candidate.children, matches, offset) {
            return Some(rect);
        }
        if matches(&candidate.style(), candidate.base.anchor_scope) {
            return Some(candidate.border_rect().translate(origin));
        }
    }
    None
}

pub(super) fn uses_anchor(style: &ComputedValues) -> bool {
    let position = style.get_position();
    [
        &position.left,
        &position.right,
        &position.top,
        &position.bottom,
    ]
    .iter()
    .any(|inset| {
        matches!(
            inset,
            Inset::AnchorFunction(_) | Inset::AnchorContainingCalcFunction(_)
        )
    }) || matches!(position.get_width(), Size::AnchorSizeFunction(_))
        || matches!(position.get_height(), Size::AnchorSizeFunction(_))
        || !position.position_area.is_none()
}

fn start_is_far(mode: WritingMode, horizontal: bool) -> bool {
    let side = if horizontal == mode.is_vertical() {
        mode.block_start_physical_side()
    } else {
        mode.inline_start_physical_side()
    };
    matches!(side, PhysicalSide::Right | PhysicalSide::Bottom)
}

fn lookup(
    style: &ComputedValues,
    fragments: &[Fragment],
    target_scope: style::dom::OpaqueNode,
    explicit: &TreeScoped<DashedIdent>,
) -> Option<PhysicalRect<Au>> {
    let position = style.get_position();
    let name = if explicit.value.is_empty() {
        let anchor = &position.position_anchor;
        let PositionAnchorKeyword::Ident(name) = &anchor.value else {
            return None;
        };
        name
    } else {
        &explicit.value
    };
    find_anchor(
        fragments,
        &|style, scope| {
            let names = &style.get_box().anchor_name;
            target_scope == scope && names.value.0.contains(name)
        },
        PhysicalVec::zero(),
    )
}

/// Narrow the containing block to the physical tracks selected by position-area.
pub(super) fn position_area(
    style: &ComputedValues,
    fragments: &[Fragment],
    scope: style::dom::OpaqueNode,
    mut rect: PhysicalRect<Au>,
    mode: WritingMode,
) -> PhysicalRect<Au> {
    let area = style.get_position().position_area;
    if area.is_none() {
        return rect;
    }
    let Some(anchor) = lookup(
        style,
        fragments,
        scope,
        &TreeScoped::with_default_level(DashedIdent::empty()),
    ) else {
        return rect;
    };
    let area = area.to_physical(mode, style.writing_mode);
    let track = |start: Au, end: Au, near: Au, far: Au, track| {
        use PositionAreaTrack::*;
        match track {
            Some(Start) => (start.min(near), near),
            Some(End) => (far, end.max(far)),
            Some(Center) => (near, far),
            Some(SpanStart) => (start.min(far), far),
            Some(SpanEnd) => (near, end.max(near)),
            _ => (start, end),
        }
    };
    let (left, right) = track(
        rect.min_x(),
        rect.max_x(),
        anchor.min_x(),
        anchor.max_x(),
        area.first.track(),
    );
    let (top, bottom) = track(
        rect.min_y(),
        rect.max_y(),
        anchor.min_y(),
        anchor.max_y(),
        area.second.track(),
    );
    rect.origin.x = left;
    rect.origin.y = top;
    rect.size.width = right - left;
    rect.size.height = bottom - top;
    rect
}

pub(super) fn resolve(
    style: &ComputedValues,
    fragments: &[Fragment],
    target_scope: style::dom::OpaqueNode,
    containing_block: PhysicalRect<Au>,
    mode: WritingMode,
) -> AnchorValues {
    use AnchorSideKeyword as Side;
    let position = style.get_position();
    let lookup = |name: &TreeScoped<DashedIdent>| lookup(style, fragments, target_scope, name);
    let dimension = |value: &Size, horizontal: bool| {
        let Size::AnchorSizeFunction(function) = value else {
            return None;
        };
        let rect = lookup(&function.target_element)?;
        let width = match function.size {
            AnchorSizeKeyword::None => horizontal,
            AnchorSizeKeyword::Width => true,
            AnchorSizeKeyword::Height => false,
            AnchorSizeKeyword::Inline => !mode.is_vertical(),
            AnchorSizeKeyword::Block => mode.is_vertical(),
            AnchorSizeKeyword::SelfInline => !style.writing_mode.is_vertical(),
            AnchorSizeKeyword::SelfBlock => style.writing_mode.is_vertical(),
        };
        Some(if width {
            rect.size.width
        } else {
            rect.size.height
        })
    };
    let coordinate =
        |name: &TreeScoped<DashedIdent>, side: &AnchorSide, horizontal: bool, far: bool| {
            let rect = lookup(name)?;
            let (origin, size, extent) = if horizontal {
                (
                    rect.origin.x - containing_block.origin.x,
                    rect.size.width,
                    containing_block.size.width,
                )
            } else {
                (
                    rect.origin.y - containing_block.origin.y,
                    rect.size.height,
                    containing_block.size.height,
                )
            };
            let (keyword, percentage) = side.keyword_and_percentage();
            let end = match keyword {
                Side::Left if horizontal => false,
                Side::Right if horizontal => true,
                Side::Top if !horizontal => false,
                Side::Bottom if !horizontal => true,
                Side::Inside => far,
                Side::Outside => !far,
                Side::Start => start_is_far(mode, horizontal),
                Side::End => !start_is_far(mode, horizontal),
                Side::SelfStart => start_is_far(style.writing_mode, horizontal),
                Side::SelfEnd => !start_is_far(style.writing_mode, horizontal),
                _ => return None,
            };
            let distance = size.scale_by(percentage.0);
            let coordinate = origin + if end { size - distance } else { distance };
            Some(if far { extent - coordinate } else { coordinate })
        };
    let offset = |inset: &Inset, horizontal: bool, far: bool| match inset {
        Inset::AnchorFunction(function) => {
            coordinate(&function.target_element, &function.side, horizontal, far)
        },
        Inset::AnchorContainingCalcFunction(calc) => {
            let value = calc
                .try_map_calc_nodes(|node| match node {
                    CalcNode::Anchor(function) => {
                        let side = AnchorSide::from(&function.side);
                        let length = coordinate(&function.target_element, &side, horizontal, far)
                            .ok_or(())?;
                        Ok(Some(CalcNode::Leaf(ComputedLeaf::Length(Length::new(
                            length.to_f32_px(),
                        )))))
                    },
                    CalcNode::AnchorSize(_) => Err(()),
                    _ => Ok(None),
                })
                .ok()?;
            let extent = if horizontal {
                containing_block.size.width
            } else {
                containing_block.size.height
            };
            Some(value.to_used_value(extent))
        },
        _ => None,
    };
    let offsets = LogicalSides::from_physical(
        &PhysicalSides::new(
            offset(&position.top, false, false),
            offset(&position.right, true, true),
            offset(&position.bottom, false, true),
            offset(&position.left, true, false),
        ),
        mode,
    );
    let sizes = LogicalVec2::from_physical_size(
        &PhysicalSize::new(
            dimension(position.get_width(), true),
            dimension(position.get_height(), false),
        ),
        mode,
    );
    AnchorValues { offsets, sizes }
}
