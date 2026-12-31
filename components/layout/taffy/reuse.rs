/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Keep the tracks and placement of a grid when only the contents of a few items changed.
//!
//! Grid sizing sees an item only through its style, its intrinsic inline sizes, its content
//! block size and its baselines. Each full layout records which of those it asked for. If a
//! changed item would give the same answers, running the algorithm again produces the same
//! tracks, so only the fragments of the changed items need to be replaced.

use app_units::Au;
use malloc_size_of_derive::MallocSizeOf;
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::values::generics::grid::{
    GridTemplateComponent, TrackBreadth, TrackListValue, TrackSize,
};
use style::values::specified::align::AlignFlags;
use taffy::AvailableSpace;

use super::{TaffyContainer, TaffyItemBox, TaffyItemBoxInner};
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, IndefiniteContainingBlock,
};
use crate::context::LayoutContext;
use crate::fragment_tree::{
    BoxFragment, Fragment, FragmentFlags, PhysicalBoxSides, SpecificLayoutInfo,
};
use crate::geom::LogicalVec2;
use crate::layout_box_base::IndependentFormattingContextLayoutResult;
use crate::positioned::PositioningContext;
use crate::sizing::{ContentSizes, InlineContentSizesResult, SizeConstraint};

/// Past this share of the items, a full layout costs about as much as checking them.
const MAX_CHANGED_FRACTION: usize = 4;

/// The inputs and placement facts of the last full layout of a grid container.
#[derive(Debug, MallocSizeOf)]
pub(super) struct GridReuse {
    style: ServoArc<ComputedValues>,
    parent_inline_size: Option<Au>,
    parent_block_size: Option<Au>,
    parent_writing_mode: WritingMode,
    /// Lines around the occupied rows. Items next to them can export a baseline.
    first_row: u16,
    last_row: u16,
    /// Every column is either a fixed length or flexible.
    fixed_or_flexible_columns: bool,
}

#[derive(Debug, Default, MallocSizeOf)]
pub(super) struct ItemMeasurements {
    inline: Option<ContentSizes>,
    /// The inline sizes were also used for something other than a min-content contribution.
    inline_beyond_min_content: bool,
    /// The inline size used for block measurements, and the resulting content block size.
    block: Option<(Au, Au)>,
    layout_size: Option<ContainingBlockSize>,
    /// The answers depended on more than the item's style and contents.
    varied: bool,
    /// Another pass laid out new contents, so a clean cache does not imply a clean item.
    pub(super) changed_since_layout: bool,
}

impl ItemMeasurements {
    pub(super) fn record_inline(
        &mut self,
        result: &InlineContentSizesResult,
        available_space: AvailableSpace,
    ) {
        self.inline = Some(result.sizes);
        self.varied |= result.depends_on_block_constraints;
        self.inline_beyond_min_content |= available_space != AvailableSpace::MinContent;
    }

    pub(super) fn record_block(&mut self, inline_size: Au, content_block_size: Au) {
        let new = (inline_size, content_block_size);
        self.varied |= self.block.is_some_and(|previous| previous != new);
        self.block = Some(new);
    }

    pub(super) fn record_layout(&mut self, size: &ContainingBlockSize) {
        self.varied |= self
            .layout_size
            .as_ref()
            .is_some_and(|previous| previous != size);
        self.layout_size = Some(size.clone());
    }
}

impl TaffyItemBoxInner {
    pub(super) fn is_dirty(&self) -> bool {
        match self {
            Self::InFlowBox(context) => context.base.has_dirty_layout_result(),
            Self::OutOfFlowAbsolutelyPositionedBox(positioned) => {
                positioned.borrow().context.base.has_dirty_layout_result()
            },
        }
    }
}

/// Whether the content-based minimum of an item cannot affect any other column as long as
/// it fits in its own. Free space that is handed out to `auto` or bounded tracks before
/// flexible ones are expanded would depend on it.
fn has_fixed_or_flexible_columns(style: &ComputedValues) -> bool {
    let fixed_or_flexible = |size: &TrackSize<_>| match size {
        TrackSize::Breadth(TrackBreadth::Breadth(_) | TrackBreadth::Flex(_)) => true,
        TrackSize::Minmax(TrackBreadth::Breadth(_), TrackBreadth::Breadth(_)) => true,
        TrackSize::Minmax(_, TrackBreadth::Flex(_)) => true,
        _ => false,
    };
    let GridTemplateComponent::TrackList(list) = &style.get_position().grid_template_columns
    else {
        return false;
    };
    list.values.iter().all(|value| match value {
        TrackListValue::TrackSize(size) => fixed_or_flexible(size),
        TrackListValue::TrackRepeat(repeat) => repeat.track_sizes.iter().all(fixed_or_flexible),
    })
}

fn is_baseline(flags: AlignFlags) -> bool {
    matches!(
        flags.value(),
        AlignFlags::BASELINE | AlignFlags::LAST_BASELINE
    )
}

fn has_percentage_edges(style: &ComputedValues) -> bool {
    let padding = style.get_padding();
    let margin = style.get_margin();
    [&padding.padding_left, &padding.padding_right]
        .iter()
        .any(|padding| padding.0.to_length().is_none()) ||
        [&margin.margin_left, &margin.margin_right]
            .iter()
            .any(|margin| {
                !matches!(margin, style::values::computed::Margin::LengthPercentage(value)
                    if value.to_length().is_some())
            })
}

/// Whether two styles give a grid item the same outer sizing, placement and alignment. Only
/// properties that act on the item from outside its contents matter here.
fn same_item_style(old: &ComputedValues, new: &ComputedValues) -> bool {
    std::ptr::eq(old, new) ||
        (old.writing_mode == new.writing_mode &&
            old.get_box() == new.get_box() &&
            old.get_position() == new.get_position() &&
            old.get_margin() == new.get_margin() &&
            old.get_padding() == new.get_padding() &&
            old.get_border() == new.get_border())
}

impl TaffyContainer {
    pub(crate) fn may_reuse_layout(&self) -> bool {
        self.reuse.borrow().is_some()
    }

    pub(super) fn record_layout_for_reuse(
        &self,
        containing_block_for_children: &ContainingBlock,
        containing_block: &IndefiniteContainingBlock,
        layout_info: &Option<SpecificLayoutInfo>,
    ) {
        let Some(SpecificLayoutInfo::Grid(grid)) = layout_info else {
            return;
        };
        let style = &self.style;
        if !std::ptr::eq(containing_block_for_children.style, &**style) ||
            !style.writing_mode.is_horizontal() ||
            !containing_block.style.writing_mode.is_horizontal() ||
            grid.info.items.len() != self.children.len() ||
            is_baseline(style.get_align_items().0) ||
            is_baseline(style.get_justify_items().computed.0.0)
        {
            return;
        }
        let independent = self.children.iter().all(|child| {
            let child = child.borrow();
            matches!(child.taffy_level_box, TaffyItemBoxInner::InFlowBox(_)) &&
                !is_baseline(child.style.get_align_self().0) &&
                !is_baseline(child.style.get_justify_self().0)
        });
        if !independent {
            return;
        }
        let items = &grid.info.items;
        let columns = &grid.info.columns;
        *self.reuse.borrow_mut() = Some(Box::new(GridReuse {
            style: style.clone(),
            parent_inline_size: containing_block.size.inline_size,
            parent_block_size: containing_block.size.maybe_quirky_block_size,
            parent_writing_mode: containing_block.style.writing_mode,
            first_row: items.iter().map(|item| item.row_start).min().unwrap_or(0),
            last_row: items.iter().map(|item| item.row_end).max().unwrap_or(0),
            fixed_or_flexible_columns: columns.negative_implicit_tracks == 0 &&
                columns.positive_implicit_tracks == 0 &&
                has_fixed_or_flexible_columns(style),
        }));
    }

    /// Lay out only the items whose contents changed since `previous`. Returns `None` when
    /// any of them could affect the grid, in which case a full layout is needed.
    pub(crate) fn layout_changed_items(
        &self,
        layout_context: &LayoutContext,
        mut previous: IndependentFormattingContextLayoutResult,
        containing_block_for_children: &ContainingBlock,
        containing_block: &IndefiniteContainingBlock,
    ) -> Option<IndependentFormattingContextLayoutResult> {
        let reuse = self.reuse.borrow();
        let reuse = reuse.as_ref()?;
        if !std::ptr::eq(&*reuse.style, &*self.style) ||
            !std::ptr::eq(containing_block_for_children.style, &*self.style) ||
            reuse.parent_inline_size != containing_block.size.inline_size ||
            reuse.parent_block_size != containing_block.size.maybe_quirky_block_size ||
            reuse.parent_writing_mode != containing_block.style.writing_mode ||
            previous.fragments.0.len() != self.children.len()
        {
            return None;
        }

        let mut changed = Vec::new();
        for (index, child) in self.children.iter().enumerate() {
            let child = child.borrow();
            let TaffyItemBoxInner::InFlowBox(context) = &child.taffy_level_box else {
                return None;
            };
            let same_fragment = matches!(
                (&context.base.fragments()[..], &previous.fragments.0[index].fragment),
                ([Fragment::Box(current)], Fragment::Box(old)) if std::sync::Arc::ptr_eq(current, old)
            );
            if same_fragment && !context.base.has_dirty_layout_result() {
                if child.measured.changed_since_layout {
                    return None;
                }
                continue;
            }
            changed.push(index);
            if changed.len() * MAX_CHANGED_FRACTION > self.children.len() {
                return None;
            }
        }

        let mut replacements = Vec::with_capacity(changed.len());
        for &index in &changed {
            let mut child = self.children[index].borrow_mut();
            let Fragment::Box(old) = &previous.fragments.0[index].fragment else {
                return None;
            };
            let Some(SpecificLayoutInfo::Grid(grid)) = &previous.specific_layout_info else {
                return None;
            };
            let area = grid.info.items.get(index)?;
            let exports_baseline =
                area.row_start == reuse.first_row || area.row_end == reuse.last_row;
            let single_column = area.column_end == area.column_start + 1;
            let fragment = child.layout_with_same_contribution(
                layout_context,
                old,
                containing_block_for_children,
                exports_baseline,
                single_column && reuse.fixed_or_flexible_columns,
            );
            let Some(fragment) = fragment else {
                // Items laid out here assumed that their block size stays the same.
                // The full layout must not pick up those results.
                drop(child);
                for &index in &changed {
                    self.children[index]
                        .borrow()
                        .with_base(|base| base.mark_layout_result_dirty());
                }
                return None;
            };
            replacements.push((index, Fragment::Box(fragment.into())));
        }

        for (index, fragment) in replacements {
            self.children[index]
                .borrow()
                .with_base(|base| base.set_fragment(fragment.clone()));
            previous.fragments.0[index].fragment = fragment;
        }
        Some(previous)
    }
}

impl TaffyItemBox {
    fn layout_with_same_contribution(
        &mut self,
        layout_context: &LayoutContext,
        old: &BoxFragment,
        containing_block: &ContainingBlock,
        exports_baseline: bool,
        only_needs_to_fit_column: bool,
    ) -> Option<BoxFragment> {
        let TaffyItemBoxInner::InFlowBox(context) = &self.taffy_level_box else {
            return None;
        };
        let style = context.style();
        let writing_mode = containing_block.style.writing_mode;
        let layout_size = self.measured.layout_size.clone()?;
        if self.measured.varied ||
            !context.is_block_container() ||
            !style.writing_mode.is_horizontal() ||
            !same_item_style(&old.style(), style) ||
            context
                .preferred_aspect_ratio(&LogicalVec2::zero(), writing_mode)
                .is_some()
        {
            return None;
        }

        let old_rect = old.content_rect();
        let mut inline = None;
        if let Some(old_sizes) = self.measured.inline {
            let new = context.inline_content_sizes(
                layout_context,
                &ConstraintSpace::new(SizeConstraint::default(), style, None, writing_mode),
            );
            if new.depends_on_block_constraints {
                return None;
            }
            let same = old_sizes.min_content == new.sizes.min_content &&
                old_sizes.max_content == new.sizes.max_content;
            // The base size of a column is the largest contribution in it. An item below
            // that size did not determine it, and still does not if it fits. A flexible
            // column that was expanded further ignores both contributions.
            let fits = || {
                let edges = old.padding_border_margin();
                let edges = edges.left + edges.right;
                let column = old_rect.size.width + edges;
                only_needs_to_fit_column &&
                    !self.measured.inline_beyond_min_content &&
                    !has_percentage_edges(style) &&
                    old_sizes.min_content + edges < column &&
                    new.sizes.min_content + edges <= column
            };
            if !same && !fits() {
                return None;
            }
            inline = Some(new.sizes);
        }

        let mut positioning_context = PositioningContext::default();
        let layout = context.layout(
            layout_context,
            &mut positioning_context,
            &ContainingBlock {
                size: layout_size,
                style,
            },
            &containing_block.into(),
            None,
            &old_rect.size.height.into(),
        );
        if !positioning_context.is_empty() || layout.specific_layout_info.is_some() {
            return None;
        }
        if let Some((_, content_block_size)) = self.measured.block &&
            (layout.depends_on_block_constraints ||
                layout.content_block_size != content_block_size)
        {
            return None;
        }

        let mut fragment_info = context.base_fragment_info();
        fragment_info
            .flags
            .insert(FragmentFlags::IS_FLEX_OR_GRID_ITEM);
        let baselines = layout.baselines;
        let fragment = BoxFragment::new(
            fragment_info,
            style.clone(),
            layout.fragments,
            old_rect.size,
            PhysicalBoxSides {
                padding: old.padding(),
                border: old.border(),
                margin: old.margin(),
            },
            None,
        )
        .with_baselines(baselines, writing_mode, true);
        if exports_baseline &&
            (fragment.baselines().first != old.baselines().first ||
                fragment.baselines().last != old.baselines().last)
        {
            return None;
        }

        if inline.is_some() {
            self.measured.inline = inline;
        }
        self.measured.changed_since_layout = false;
        self.style = style.clone();
        Some(fragment)
    }
}
