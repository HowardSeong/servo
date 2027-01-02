/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The area that a box and everything inside of it paints, so that the display list of a long
//! document can be built without visiting what is far from the viewport.

use std::sync::atomic::{AtomicU32, Ordering};

use app_units::Au;
use bitflags::bitflags;
use malloc_size_of_derive::MallocSizeOf;
use style::properties::ComputedValues;
use style::values::computed::Image;

use super::painted_area::MAXIMUM_OVERFLOW;
use super::{box_overflow, text_overflow};
use crate::fragment_tree::{BackgroundMode, BoxFragment, Fragment, FragmentFlags};
use crate::geom::{PhysicalPoint, PhysicalRect, PhysicalSize, PhysicalVec, SyncPhysicalRectAu};

/// Changes when the style of a box that is kept starts to need a visit. Layout clears the bounds
/// of every box around a change, but styles that only affect painting are replaced in place.
static GENERATION: AtomicU32 = AtomicU32::new(1);

bitflags! {
    /// Why a box has to be visited even if it is far from the viewport.
    #[derive(Clone, Copy, PartialEq)]
    pub(crate) struct NeedsVisit: u8 {
        /// Its background images have to load.
        const IMAGES = 1 << 0;
        /// It may paint far outside of its border box.
        const BOX_OVERFLOW = 1 << 1;
        /// Its text may paint far outside of the lines.
        const TEXT_OVERFLOW = 1 << 2;
    }
}

impl NeedsVisit {
    pub(crate) fn for_style(style: &ComputedValues) -> Self {
        let mut reasons = Self::empty();
        reasons.set(
            Self::IMAGES,
            !style
                .get_background()
                .background_image
                .0
                .iter()
                .all(|image| matches!(image, Image::None | Image::Gradient(..))),
        );
        reasons.set(
            Self::BOX_OVERFLOW,
            box_overflow(style) > MAXIMUM_OVERFLOW ||
                !style.get_outline().outline_style.none_or_hidden(),
        );
        reasons.set(
            Self::TEXT_OVERFLOW,
            text_overflow(style, PhysicalSize::zero()) > MAXIMUM_OVERFLOW,
        );
        reasons
    }

    /// Note that the style of an existing box changes from `self` to `new`.
    pub(crate) fn note_change(self, new: Self) {
        if !self.contains(new) {
            GENERATION.fetch_add(1, Ordering::Release);
        }
    }
}

/// The cached bounds of a [`BoxFragment`].
#[derive(Default, MallocSizeOf)]
pub(crate) struct PaintedBounds {
    rect: SyncPhysicalRectAu,
    /// The [`GENERATION`] of the rectangle, or zero if there is none.
    generation: AtomicU32,
}

impl PaintedBounds {
    /// The width of the rectangle if something inside of the box has to be visited.
    const NEEDS_VISIT: Au = Au(-1);

    pub(crate) fn clear(&self) {
        self.generation.store(0, Ordering::Release);
    }
}

fn union(first: PhysicalRect<Au>, second: PhysicalRect<Au>) -> PhysicalRect<Au> {
    // Unlike `Rect::union()`, this does not ignore empty rectangles.
    let min = PhysicalPoint::new(
        first.min_x().min(second.min_x()),
        first.min_y().min(second.min_y()),
    );
    let max = PhysicalPoint::new(
        first.max_x().max(second.max_x()),
        first.max_y().max(second.max_y()),
    );
    PhysicalRect::new(min, (max - min).to_size())
}

/// The bounds of a box and its contents, relative to its containing block, or `None` if it has to
/// be visited wherever it is.
pub(crate) fn painted_bounds(fragment: &BoxFragment) -> Option<PhysicalRect<Au>> {
    let generation = GENERATION.load(Ordering::Acquire);
    let cache = &fragment.painted_bounds;
    if cache.generation.load(Ordering::Acquire) == generation {
        let rect = cache.rect.get();
        return (rect.size.width != PaintedBounds::NEEDS_VISIT).then_some(rect);
    }

    let bounds = calculate_painted_bounds(fragment);
    cache.rect.set(bounds.unwrap_or_else(|| {
        PhysicalRect::new(
            PhysicalPoint::zero(),
            PhysicalSize::new(PaintedBounds::NEEDS_VISIT, Au(0)),
        )
    }));
    cache.generation.store(generation, Ordering::Release);
    bounds
}

fn calculate_painted_bounds(fragment: &BoxFragment) -> Option<PhysicalRect<Au>> {
    let needs_visit = |style: &ComputedValues| !NeedsVisit::for_style(style).is_empty();
    if fragment
        .base
        .flags
        .contains(FragmentFlags::IS_SVG_FOREIGN_OBJECT) ||
        needs_visit(&fragment.style.borrow())
    {
        return None;
    }
    if let BackgroundMode::Extra(backgrounds) = &fragment.background_mode &&
        backgrounds
            .iter()
            .any(|background| needs_visit(&background.style.borrow()))
    {
        return None;
    }
    add_children(
        fragment.border_rect(),
        &fragment.children,
        fragment.base.rect().origin.to_vector(),
    )
}

fn add_children(
    bounds: PhysicalRect<Au>,
    children: &[Fragment],
    origin: PhysicalVec<Au>,
) -> Option<PhysicalRect<Au>> {
    children.iter().try_fold(bounds, |bounds, child| {
        let child_bounds = match child {
            Fragment::LayoutRoot(fragment) => painted_bounds(&fragment.inner_box_fragment())?,
            Fragment::Box(fragment) | Fragment::Float(fragment) => painted_bounds(fragment)?,
            Fragment::Positioning(fragment) => {
                let rect = fragment.base.rect();
                add_children(rect, &fragment.children, rect.origin.to_vector())?
            },
            Fragment::Text(fragment) => {
                let rect = fragment.base.rect();
                if text_overflow(&fragment.style(), rect.size) > MAXIMUM_OVERFLOW {
                    return None;
                }
                fragment.rect_with_font_extents()
            },
            Fragment::Image(fragment) => fragment.base.rect(),
            // These are painted as a part of their containing block.
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) => return Some(bounds),
            // The position of frames is needed even if they are not visible.
            Fragment::IFrame(..) => return None,
        };
        Some(union(bounds, child_bounds.translate(origin)))
    })
}
