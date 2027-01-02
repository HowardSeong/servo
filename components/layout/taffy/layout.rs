/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, OnceCell};
use std::sync::Arc;

use app_units::Au;
use atomic_refcell::{AtomicRef, AtomicRefCell};
use style::logical_geometry::LogicalAxis;
use style::properties::ComputedValues;
use style::properties::longhands::box_sizing::computed_value::T as BoxSizing;
use style::values::computed::CSSPixelLength;
use style::values::computed::length_percentage::CalcLengthPercentage;
use style::values::generics::length::GenericSize;
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::DisplayInside;
use style::{Atom, Zero};
use taffy::style_helpers::{TaffyMaxContent, TaffyMinContent};
use taffy::{AvailableSpace, MaybeMath, RequestedAxis, RunMode};

use super::contributions::Contribution;
use super::subgrid::{BaselineShift, BaselineShifts, Subgrid};
use super::{
    SpecificTaffyGridInfo, TaffyContainer, TaffyItemBox, TaffyItemBoxInner, TaffyStyloStyle,
};
use crate::cell::ArcRefCell;
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, IndefiniteContainingBlock,
    IndefiniteContainingBlockSize,
};
use crate::context::LayoutContext;
use crate::dom::WeakLayoutBox;
use crate::formatting_contexts::{Baselines, IndependentFormattingContext};
use crate::fragment_tree::{
    BoxFragment, CollapsedBlockMargins, Fragment, FragmentAndLogicalRect, FragmentChildren,
    FragmentFlags, PhysicalBoxSides, SpecificLayoutInfo,
};
use crate::geom::{
    LogicalRect, LogicalVec2, PhysicalPoint, PhysicalRect, PhysicalSides, PhysicalSize, PhysicalVec,
};
use crate::layout_box_base::IndependentFormattingContextLayoutResult;
use crate::positioned::{
    AbsolutelyPositionedBox, PositioningContext, PositioningContextLength, StaticPositionRect,
};
use crate::sizing::{
    ComputeInlineContentSizes, ContentSizes, InlineContentSizesResult, LazySize, Size,
    SizeConstraint, compute_ratio_dependent_block_size,
};
use crate::style_ext::{Clamp, ComputedValuesExt, ContentBoxSizesAndPBM, LayoutStyle};

const DUMMY_NODE_ID: taffy::NodeId = taffy::NodeId::new(u64::MAX);

fn resolve_content_size(constraint: AvailableSpace, content_sizes: ContentSizes) -> f32 {
    match constraint {
        AvailableSpace::Definite(limit) => {
            let min = content_sizes.min_content.to_f32_px();
            let max = content_sizes.max_content.to_f32_px();
            limit.min(max).max(min)
        },
        AvailableSpace::MinContent => content_sizes.min_content.to_f32_px(),
        AvailableSpace::MaxContent => content_sizes.max_content.to_f32_px(),
    }
}

#[inline(always)]
fn with_independent_formatting_context<T>(
    item: &mut TaffyItemBoxInner,
    cb: impl FnOnce(&IndependentFormattingContext) -> T,
) -> T {
    match item {
        TaffyItemBoxInner::InFlowBox(context) => cb(context),
        TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(abspos_box) => {
            cb(&AtomicRefCell::borrow(abspos_box).context)
        },
    }
}

/// A child may be measured several times before its parent resolves the
/// shared tracks. Never reuse these measurements for final layout or after
/// this pass, where even equal widths can have different inherited lines.
#[derive(Default)]
struct ProvisionalGrid {
    tracks: Subgrid,
    inline_sizes: std::cell::OnceCell<InlineContentSizesResult>,
    block_size: std::cell::Cell<Option<(taffy::LayoutInput, Au)>>,
}

#[derive(Default)]
struct CalcResults {
    entries: [Cell<Option<(taffy::CalcHandle, u32, f32)>>; 4],
    next_slot: Cell<usize>,
}

struct ItemSizing {
    style: servo_arc::Arc<ComputedValues>,
    parent_size: taffy::Size<Option<f32>>,
    sizes: ContentBoxSizesAndPBM,
}

/// Layout parameters and intermediate results about a taffy container,
/// grouped to avoid passing around many parameters
struct TaffyContainerContext<'a> {
    /// Whether this is the layout whose item measurements may be reused later.
    recording: bool,
    measuring_inline: bool,
    subgrid: Option<&'a Subgrid>,
    placement_only: bool,
    measuring_baselines: bool,
    baseline_shifts: Option<BaselineShifts>,
    // Inherited line count and names are already known during intrinsic
    // sizing, before their final lengths can be resolved.
    provisional_tracks: std::collections::HashMap<usize, ProvisionalGrid>,
    placed: Vec<Option<taffy::DetailedGridItemsInfo>>,
    contributions: Vec<Contribution>,
    source_child_nodes: &'a [ArcRefCell<TaffyItemBox>],
    layout_context: &'a LayoutContext<'a>,
    positioning_context: &'a mut PositioningContext,
    content_box_size_override: &'a ContainingBlock<'a>,
    style: &'a ComputedValues,
    fragment_flags: FragmentFlags,
    specific_layout_info: Option<SpecificLayoutInfo>,

    /// Temporary location for children specific info, which will be moved into child fragments
    child_specific_layout_infos: Vec<Option<SpecificLayoutInfo>>,

    // Siblings sharing computed styles often resolve the same opposing
    // margins with the same percentage basis. Keep only the four most recent
    // misses, local to this layout context and its immutable source styles.
    calc_results: OnceCell<Box<CalcResults>>,
    // Only CSS sizing inputs are shared. Each item still computes its own
    // intrinsic contributions, baseline, and fragments.
    last_item_sizing: Option<Box<ItemSizing>>,
}

impl TaffyContainerContext<'_> {
    // Ask Taffy for actual source-order placements before appending any
    // measurement items. No descendant layout or fragment mutation is needed.
    fn placement_pass(
        &self,
        grid: &TaffyContainer,
        inherited: Option<&Subgrid>,
        input: taffy::LayoutInput,
    ) -> Option<taffy::DetailedGridInfo<Atom>> {
        let mut pass = TaffyContainerContext {
            recording: false,
            measuring_inline: self.measuring_inline,
            subgrid: inherited,
            layout_context: self.layout_context,
            positioning_context: &mut PositioningContext::default(),
            content_box_size_override: self.content_box_size_override,
            style: &grid.style,
            fragment_flags: grid.fragment_flags,
            placement_only: true,
            measuring_baselines: false,
            baseline_shifts: None,
            provisional_tracks: Default::default(),
            placed: Vec::new(),
            contributions: Vec::new(),
            source_child_nodes: &grid.children,
            specific_layout_info: None,
            calc_results: Default::default(),
            last_item_sizing: None,
            child_specific_layout_infos: Vec::new(),
        };
        taffy::compute_grid_layout(
            &mut pass,
            DUMMY_NODE_ID,
            taffy::LayoutInput {
                run_mode: RunMode::PerformLayout,
                ..input
            },
        );
        let Some(SpecificLayoutInfo::Grid(info)) = pass.specific_layout_info else {
            return None;
        };
        let mut info = Arc::unwrap_or_clone(info);
        // A subgridded axis has no implicit tracks. Resolve named lines,
        // spans and auto placement first, then clip the occupied area to
        // inherited lines, retaining at least the nearest track.
        if let Some(inherited) = inherited {
            let grid = &mut info.info;
            for area in &mut grid.items {
                if let Some(columns) = &inherited.columns {
                    columns.clamp_span(
                        &mut area.column_start,
                        &mut area.column_end,
                        grid.columns.negative_implicit_tracks,
                    );
                }
                if let Some(rows) = &inherited.rows {
                    rows.clamp_span(
                        &mut area.row_start,
                        &mut area.row_end,
                        grid.rows.negative_implicit_tracks,
                    );
                }
            }
        }
        if (inherited.is_none_or(|g| g.columns.is_none())
            && info.info.columns.negative_implicit_tracks != 0)
            || (inherited.is_none_or(|g| g.rows.is_none())
                && info.info.rows.negative_implicit_tracks != 0)
            || info
                .info
                .items
                .iter()
                .any(|area| area.column_end > i16::MAX as u16 || area.row_end > i16::MAX as u16)
        {
            return None;
        }
        Some(info.info)
    }

    fn collect_contributions(&mut self, grid: &TaffyContainer, input: taffy::LayoutInput) {
        let inherits_tracks = self.subgrid.is_some();
        let project_children = self.style.writing_mode.is_bidi_ltr();
        // Taffy groups first baselines. Last baselines also need row
        // membership when all of the items are independent boxes.
        let check_last = input.run_mode == RunMode::PerformLayout;
        let mut last_baselines = false;
        let mut column_baselines = project_children &&
            self.style.get_position().justify_items.computed.0.0.value() == AlignFlags::BASELINE;
        let mut needs_placement = inherits_tracks || column_baselines;
        // Inspect each child once. A last-baseline row takes precedence over
        // independent column groups, even when encountered later in the grid.
        for node in &grid.children {
            if needs_placement && !check_last {
                break;
            }
            let child = node.borrow();
            if check_last &&
                super::contributions::baseline_alignment(self.style, &child.style)
                    == AlignFlags::LAST_BASELINE
            {
                last_baselines = true;
                needs_placement = true;
                break;
            }
            if project_children && !needs_placement {
                column_baselines =
                    child.style.get_position().justify_self.0.value() == AlignFlags::BASELINE;
                needs_placement = column_baselines || Subgrid::applies(&child.style);
            }
        }
        if !needs_placement {
            return;
        }
        let Some(parent) = self.placement_pass(grid, self.subgrid, input) else {
            return;
        };
        let mut areas = parent.items.iter();
        let gap = taffy::GridContainerStyle::gap(
            &taffy::LayoutGridContainer::get_grid_container_style(self, DUMMY_NODE_ID),
        );
        for (owner, node) in grid.children.iter().enumerate() {
            let child = node.borrow();
            let TaffyItemBoxInner::InFlowBox(context) = &child.taffy_level_box else {
                self.placed.push(None);
                continue;
            };
            let Some(area) = areas.next() else {
                self.contributions.clear();
                self.placed.clear();
                return;
            };
            self.placed.push(Some(area.clone()));
            let Some(sub) = context.grid_container() else {
                continue;
            };
            let Some(tracks) = Subgrid::resolve(
                &parent,
                area,
                &taffy::Layout::default(),
                &child.style,
                self.style,
            ) else {
                continue;
            };
            let Some(local) = self.placement_pass(
                sub,
                Some(&tracks),
                taffy::LayoutInput {
                    known_dimensions: taffy::Size::NONE,
                    parent_size: taffy::Size::NONE,
                    available_space: taffy::Size::MAX_CONTENT,
                    ..input
                },
            ) else {
                continue;
            };
            if tracks.columns.is_some() != tracks.rows.is_some() {
                self.provisional_tracks.insert(
                    owner,
                    ProvisionalGrid {
                        tracks: tracks.for_measurement(),
                        ..Default::default()
                    },
                );
            }
            // RTL grids still need their local named lines when measuring
            // a nested subgrid on its independent axis.
            if !project_children {
                continue;
            }
            let mut projected = Vec::new();
            if sub
                .project_items(
                    owner,
                    node,
                    gap,
                    area,
                    &local,
                    self.style,
                    None,
                    &mut projected,
                )
                .is_none()
            {
                continue;
            }
            // Descendants that continue the same shared axes must contribute
            // to their individual tracks, not one aggregate spanning item.
            // Walk iteratively to avoid adding stack depth for each subgrid.
            self.expand_contributions(&parent, projected, gap, input);
        }
        let clipped = self.subgrid.is_some_and(|subgrid| {
            subgrid.has_clamped_tracks()
                || subgrid.columns.is_some()
                    && (parent.columns.negative_implicit_tracks != 0
                        || parent.columns.positive_implicit_tracks != 0)
                || subgrid.rows.is_some()
                    && (parent.rows.negative_implicit_tracks != 0
                        || parent.rows.positive_implicit_tracks != 0)
        });
        if self.contributions.is_empty() && !clipped {
            if last_baselines {
                self.share_baselines(input, false);
            } else if column_baselines && !inherits_tracks {
                self.share_baselines(input, true);
            }
            self.placed.clear();
        }
    }

    fn expand_contributions(
        &mut self,
        parent: &taffy::DetailedGridInfo<Atom>,
        items: Vec<Contribution>,
        gap: taffy::Size<taffy::LengthPercentage>,
        input: taffy::LayoutInput,
    ) {
        let mut pending: Vec<_> = items.into_iter().rev().collect();
        while let Some(item) = pending.pop() {
            if !item.edge
                && let Some(children) = self.nested_contributions(parent, &item, gap, input)
            {
                if children[0].columns_shared != item.columns_shared
                    || children[0].rows_shared != item.rows_shared
                {
                    self.contributions.push(item);
                }
                pending.extend(children.into_iter().rev());
            } else {
                self.contributions.push(item);
            }
        }
    }

    fn nested_contributions(
        &self,
        parent: &taffy::DetailedGridInfo<Atom>,
        item: &Contribution,
        gap: taffy::Size<taffy::LengthPercentage>,
        input: taffy::LayoutInput,
    ) -> Option<Vec<Contribution>> {
        let node = item.node.borrow();
        let TaffyItemBoxInner::InFlowBox(context) = &node.taffy_level_box else {
            return None;
        };
        let grid = context.grid_container()?;
        let orthogonal =
            grid.style.writing_mode.is_vertical() != self.style.writing_mode.is_vertical();
        let area = taffy::DetailedGridItemsInfo {
            column_start: item.column.start as u16,
            column_end: item.column.end as u16,
            row_start: item.row.start as u16,
            row_end: item.row.end as u16,
        };
        let tracks = Subgrid::resolve(
            parent,
            &area,
            &taffy::Layout::default(),
            &node.style,
            self.style,
        )?;
        let (columns, rows) = if orthogonal {
            (&tracks.rows, &tracks.columns)
        } else {
            (&tracks.columns, &tracks.rows)
        };
        if !(item.columns_shared && columns.is_some() || item.rows_shared && rows.is_some()) {
            return None;
        }
        let local = self.placement_pass(
            grid,
            Some(&tracks),
            taffy::LayoutInput {
                known_dimensions: taffy::Size::NONE,
                parent_size: taffy::Size::NONE,
                available_space: taffy::Size::MAX_CONTENT,
                ..input
            },
        )?;
        let mut children = Vec::new();
        grid.project_items(
            item.owner,
            &item.node,
            gap,
            &area,
            &local,
            self.style,
            Some(item),
            &mut children,
        )?;
        (!children.is_empty()).then_some(children)
    }

    /// Align items in one shared row even when they belong to different
    /// formatting contexts. Edge contributions are already included in the
    /// projected margins. First groups measure from start, last from end.
    fn share_baselines(&mut self, input: taffy::LayoutInput, columns_only: bool) {
        use taffy::{CoreStyle, LayoutGridContainer, LayoutPartialTree};
        if let Some(shifts) = self.subgrid.and_then(|tracks| tracks.shifts.as_ref()) {
            self.baseline_shifts = Some(shifts.clone());
            return;
        }
        if self.placed.is_empty() {
            return;
        }
        let mut groups = std::collections::HashMap::new();
        let mut entries = Vec::new();
        let count = self.source_child_nodes.len();
        self.measuring_baselines = true;
        for id in 0..count + self.contributions.len() {
            let (node, columns, rows) = if id < count {
                let Some(area) = self.placed[id].as_ref() else {
                    continue;
                };
                (
                    &self.source_child_nodes[id],
                    Some((area.column_start, area.column_end)),
                    Some((area.row_start, area.row_end)),
                )
            } else {
                let item = &self.contributions[id - count];
                if item.edge {
                    continue;
                }
                (
                    &item.node,
                    item.columns_shared
                        .then_some((item.column.start as u16, item.column.end as u16)),
                    item.rows_shared
                        .then_some((item.row.start as u16, item.row.end as u16)),
                )
            };
            let key = std::ptr::from_ref(&**node);
            let style = self.get_grid_child_style(id.into());
            let mode = style.style.writing_mode;
            let orthogonal = self.vertical_tracks() != mode.is_vertical();
            let inline = columns_only || orthogonal;
            let align = if columns_only {
                match style.style.get_position().justify_self.0.value() {
                    AlignFlags::AUTO => self.style.get_position().justify_items.computed.0.0.value(),
                    value => value,
                }
            } else if id < count {
                super::contributions::baseline_alignment(self.style, &style.style)
            } else {
                self.contributions[id - count].baseline_alignment
            };
            if !matches!(align, AlignFlags::BASELINE | AlignFlags::LAST_BASELINE)
                || Subgrid::applies(&style.style)
            {
                continue;
            }
            let Some((start, end)) = (if inline { columns } else { rows }) else {
                continue;
            };
            let last = align == AlignFlags::LAST_BASELINE;
            let reverse = if inline {
                orthogonal && mode.is_vertical_rl()
            } else {
                mode.is_vertical_rl() != self.style.writing_mode.is_vertical_rl()
            };
            let from_end = last != reverse;
            let margin = style.margin();
            let edge = match (inline, from_end) {
                (true, true) => margin.right,
                (true, false) => margin.left,
                (false, true) => margin.bottom,
                (false, false) => margin.top,
            };
            let taffy::ExpandedLengthPercentageAuto::Length(inset) = edge.expand() else {
                continue;
            };
            drop(style);
            let output = self.compute_child_layout(
                id.into(),
                taffy::LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    known_dimensions: taffy::Size::NONE,
                    available_space: taffy::Size::MIN_CONTENT,
                    ..input
                },
            );
            let size = output.size.height;
            let fallback = if self.vertical_tracks() {
                size / 2.
            } else {
                size
            };
            // The measurement is in the child's own logical axes. A parallel
            // child has no line baseline on this axis, so synthesize it from
            // the border edge. Orthogonal children expose a real baseline.
            let distance = inset
                + if columns_only && !orthogonal {
                    if self.vertical_tracks() != last { output.size.width } else { 0. }
                } else if last {
                    size - output.baselines.last.unwrap_or(fallback)
                } else {
                    output.baselines.first.unwrap_or(fallback)
                };
            let group = (if from_end { end } else { start }, from_end, inline);
            let max = groups.entry(group).or_insert(distance);
            *max = distance.max(*max);
            entries.push((key, group, distance));
        }
        self.measuring_baselines = false;
        if !entries.is_empty() {
            self.baseline_shifts = Some(std::rc::Rc::new(
                entries
                    .into_iter()
                    .map(|(key, group, distance)| {
                        (
                            key,
                            BaselineShift {
                                horizontal: group.2 != self.vertical_tracks(),
                                from_end: group.1,
                                amount: groups[&group] - distance,
                            },
                        )
                    })
                    .collect(),
            ));
        }
    }

    // Taffy's min_size accepts lengths, percentages and auto. Auto can
    // become zero across flexible tracks, unlike an explicit intrinsic
    // minimum. Only pass a definite length if the other axis cannot change it.
    #[cold]
    fn measure_inline_minimum(&self, child: &TaffyItemBox, max_content: bool) -> Option<f32> {
        let TaffyItemBoxInner::InFlowBox(context) = &child.taffy_level_box else {
            return None;
        };
        if context.is_replaced() ||
            context.layout_style().is_table() ||
            (context.is_grid() && Subgrid::applies(context.style())) ||
            context
                .preferred_aspect_ratio(&LogicalVec2::zero(), self.style.writing_mode)
                .is_some()
        {
            return None;
        }
        let constraints = ConstraintSpace::new(
            SizeConstraint::default(),
            context.style(),
            None,
            self.style.writing_mode,
        );
        let measured = context.inline_content_sizes(self.layout_context, &constraints);
        if measured.depends_on_block_constraints {
            return None;
        }
        Some(if max_content {
            measured.sizes.max_content.to_f32_px()
        } else {
            measured.sizes.min_content.to_f32_px()
        })
    }

    fn vertical_tracks(&self) -> bool {
        self.style.get_display().inside() == DisplayInside::Grid
            && self.style.writing_mode.is_vertical()
    }

    /// Resolve inherited tracks once parent placement and track sizing are complete.
    /// Parent lines can move without changing the child's total available size,
    /// so an ordinary size-only formatting context cache is insufficient.
    fn finish_grid_item(
        &mut self,
        child: &mut TaffyItemBox,
        child_id: usize,
        item_index: usize,
        block_extent: f32,
    ) {
        let TaffyItemBoxInner::InFlowBox(context) = &child.taffy_level_box else {
            return;
        };
        let Some(SpecificLayoutInfo::Grid(parent)) = &self.specific_layout_info else {
            return;
        };
        let Some(placement) = parent.info.items.get(item_index) else {
            return;
        };
        if let Some(inherited) = self.subgrid {
            if let Some(columns) = &inherited.columns {
                let dx = columns.adjustment(
                    placement.column_start,
                    parent.info.columns.negative_implicit_tracks,
                );
                child.taffy_layout.location.x += if self.style.writing_mode.is_bidi_ltr() {
                    dx
                } else {
                    -dx
                };
            }
            if let Some(rows) = &inherited.rows {
                child.taffy_layout.location.y += rows.adjustment(
                    placement.row_start,
                    parent.info.rows.negative_implicit_tracks,
                );
            }
        }
        // The track algorithm returns an inline coordinate (including RTL)
        // and a distance from block-start. Restore physical fragment geometry.
        if self.vertical_tracks() {
            let layout = &mut child.taffy_layout;
            let reverse = !self.style.writing_mode.is_vertical_lr();
            if reverse {
                layout.location.y = block_extent - layout.location.y - layout.size.height;
            }
            layout.location = layout.location.transpose();
            layout.size = layout.size.transpose();
            for sides in [&mut layout.margin, &mut layout.padding, &mut layout.border] {
                if reverse {
                    std::mem::swap(&mut sides.top, &mut sides.bottom);
                }
                *sides = sides.transpose();
            }
        }
        let Some(grid) = context.grid_container() else {
            return;
        };
        let layout = &child.taffy_layout;
        let Some(mut tracks) =
            Subgrid::resolve(&parent.info, placement, layout, &child.style, self.style)
        else {
            return;
        };
        tracks.shifts = self.baseline_shifts.clone();
        let (inline, block) = if child.style.writing_mode.is_vertical() {
            (layout.content_box_height(), layout.content_box_width())
        } else {
            (layout.content_box_width(), layout.content_box_height())
        };
        let child_box = ContainingBlock {
            size: ContainingBlockSize::new(
                Au::from_f32_px(inline),
                SizeConstraint::Definite(Au::from_f32_px(block)),
            ),
            style: &child.style,
        };
        child.positioning_context = PositioningContext::default();
        let result = grid.layout(
            self.layout_context,
            &mut child.positioning_context,
            &child_box,
            &self.content_box_size_override.into(),
            Some(&tracks),
        );
        if !self.vertical_tracks() && !child.style.writing_mode.is_vertical() {
            let inset = layout.padding.top + layout.border.top;
            child.taffy_baselines = taffy::Baselines {
                first: result.baselines.first.map(|value| value.to_f32_px() + inset),
                last: result.baselines.last.map(|value| value.to_f32_px() + inset),
            };
        }
        child.child_fragments = result.fragments;
        self.child_specific_layout_infos[child_id] = result.specific_layout_info;
    }
}

struct ChildIter(std::ops::Range<usize>);
impl Iterator for ChildIter {
    type Item = taffy::NodeId;
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(taffy::NodeId::from)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.0.len(), Some(self.0.len()))
    }
}

impl taffy::TraversePartialTree for TaffyContainerContext<'_> {
    type ChildIter<'a>
        = ChildIter
    where
        Self: 'a;

    fn child_ids(&self, _node_id: taffy::NodeId) -> Self::ChildIter<'_> {
        ChildIter(0..self.source_child_nodes.len() + self.contributions.len())
    }

    fn child_count(&self, _node_id: taffy::NodeId) -> usize {
        self.source_child_nodes.len() + self.contributions.len()
    }

    fn get_child_id(&self, _node_id: taffy::NodeId, index: usize) -> taffy::NodeId {
        taffy::NodeId::from(index)
    }
}

impl taffy::LayoutPartialTree for TaffyContainerContext<'_> {
    type CustomIdent = Atom;

    type CoreContainerStyle<'a>
        = TaffyStyloStyle<'a, &'a ComputedValues>
    where
        Self: 'a;

    fn get_core_container_style(&self, _node_id: taffy::NodeId) -> Self::CoreContainerStyle<'_> {
        taffy::LayoutGridContainer::get_grid_container_style(self, _node_id)
    }

    fn set_unrounded_layout(&mut self, node_id: taffy::NodeId, layout: &taffy::Layout) {
        if self.placement_only {
            return;
        }
        let id = usize::from(node_id);
        if let Some(node) = self.source_child_nodes.get(id) {
            let mut result = *layout;
            // The sizing inset is not part of the fragment's CSS margins.
            if let (Some(grid), Some(Some(area))) = (self.subgrid, self.placed.get(id)) {
                let item = taffy::LayoutGridContainer::get_grid_child_style(self, node_id);
                let correction = item.applied_correction(grid.span_correction(area));
                result.margin.right -= correction.width;
                result.margin.bottom -= correction.height;
            }
            if let Some(shift) = self
                .baseline_shifts
                .as_ref()
                .and_then(|shifts| shifts.get(&std::ptr::from_ref(&**node)))
            {
                let margin = match (shift.horizontal != self.vertical_tracks(), shift.from_end) {
                    (true, true) => &mut result.margin.right,
                    (true, false) => &mut result.margin.left,
                    (false, true) => &mut result.margin.bottom,
                    (false, false) => &mut result.margin.top,
                };
                *margin -= shift.amount;
            }
            node.borrow_mut().taffy_layout = result;
        }
    }

    #[expect(unsafe_code)]
    fn resolve_calc_value(&self, val: taffy::CalcHandle, basis: f32) -> f32 {
        let cache = self.calc_results.get_or_init(Default::default);
        for entry in &cache.entries {
            if let Some((handle, bits, result)) = entry.get() &&
                handle == val && bits == basis.to_bits()
            {
                return result;
            }
        }
        // SAFETY:
        // - The calc `val` here is the same pointer we return to Taffy in `convert::length_percentage`
        //   so it is safe to cast the type back to `*const CalcLengthPercentage`
        // - Taffy guarantees that it never retains style values beyond the scope of it's style
        //   computation methods, so we can be sure that the pointer we have passed it is still valid.
        // - The reference we create here has a lifetime that does not escape this function, so it does
        //   not matter if the pointer is later destroyed.
        let calc = unsafe { &*(val.ptr() as *const CalcLengthPercentage) };
        let result = calc.resolve(CSSPixelLength::new(basis)).px();
        let slot = cache.next_slot.get();
        cache.entries[slot].set(Some((val, basis.to_bits(), result)));
        cache.next_slot.set((slot + 1) % cache.entries.len());
        result
    }

    fn compute_child_layout(
        &mut self,
        node_id: taffy::NodeId,
        inputs: taffy::LayoutInput,
    ) -> taffy::LayoutOutput {
        if self.placement_only {
            return taffy::LayoutOutput::DEFAULT;
        }
        let id = usize::from(node_id);
        let node = if let Some(node) = self.source_child_nodes.get(id) {
            node
        } else {
            let item = &self.contributions[id - self.source_child_nodes.len()];
            if (inputs.run_mode == RunMode::PerformLayout && !self.measuring_baselines)
                || item.edge
                || (inputs.axis == RequestedAxis::Horizontal && !item.columns_shared)
                || (inputs.axis == RequestedAxis::Vertical && !item.rows_shared)
            {
                return taffy::LayoutOutput::from_outer_size(
                    inputs.known_dimensions.unwrap_or(taffy::Size::ZERO),
                );
            }
            &self.contributions[id - self.source_child_nodes.len()].node
        };
        // The descendants already contributed to the shared axes. Measuring
        // the wrapper as a standalone grid here would create implicit tracks
        // and count their intrinsic sizes and gaps a second time.
        if inputs.run_mode == RunMode::ComputeSize
            && let Ok(index) = self
                .contributions
                .binary_search_by_key(&id, |item| item.owner)
            && match inputs.axis {
                RequestedAxis::Horizontal => self.contributions[index].columns_shared,
                RequestedAxis::Vertical => self.contributions[index].rows_shared,
                _ => false,
            }
        {
            return taffy::LayoutOutput::from_outer_size(
                inputs.known_dimensions.unwrap_or(taffy::Size::ZERO),
            );
        }
        let mut child = node.borrow_mut();
        let child = &mut *child;

        // Intrinsic sizes returned by an independent formatting context are
        // logical, even when the item is measured on behalf of a subgrid.
        let orthogonal = self.vertical_tracks() != child.style.writing_mode.is_vertical();
        let inputs = if orthogonal {
            inputs.transpose()
        } else {
            inputs
        };
        // Only cache direct, standalone grid items. Projected descendants,
        // inherited tracks and baseline passes have extra inputs. Final layout
        // must still populate fragments, baselines and positioned descendants.
        let reusable = inputs.run_mode == RunMode::ComputeSize &&
            !orthogonal &&
            !self.measuring_inline &&
            !self.measuring_baselines &&
            self.subgrid.is_none() &&
            self.contributions.is_empty() &&
            self.provisional_tracks.is_empty() &&
            matches!(&child.taffy_level_box, TaffyItemBoxInner::InFlowBox(context)
                if context.is_grid() && !Subgrid::applies(context.style()));
        if reusable &&
            let Some(size) = child.with_base(|base| {
                base.grid_measurement(inputs, self.content_box_size_override, None)
            })
        {
            child.taffy_baselines = taffy::Baselines::NONE;
            return taffy::LayoutOutput::from_outer_size(size);
        }
        let recording = self.recording;
        let measured = &mut child.measured;
        if !recording && child.taffy_level_box.is_dirty() {
            measured.changed_since_layout = true;
        }
        let output = with_independent_formatting_context(
            &mut child.taffy_level_box,
            |independent_context| -> taffy::LayoutOutput {
                // TODO: re-evaluate sizing constraint conversions in light of recent layout changes
                let containing_block = self.content_box_size_override;
                let style = independent_context.style();

                let provisional = self.provisional_tracks.get(&id).and_then(|tracks| {
                    independent_context
                        .grid_container()
                        .map(|grid| (grid, tracks))
                });
                let child_containing_block = IndefiniteContainingBlock {
                    size: IndefiniteContainingBlockSize::new(
                        inputs.parent_size.width.map(Au::from_f32_px), /* inline_size */
                        inputs.parent_size.height.map(Au::from_f32_px), /* block_size */
                    ),
                    style: if orthogonal {
                        style
                    } else {
                        containing_block.style
                    },
                };

                // The grid adapter already transposed the constraints into the
                // child's axes. Keep them in that space for both measurement
                // and layout so the nested grid does not transpose them again.
                let layout_parent = if orthogonal && independent_context.is_grid() {
                    &child_containing_block
                } else {
                    &containing_block.into()
                };

                // A definite subgrid will be laid out with the actual parent lines
                // below. Avoid a second, standalone descendant layout at every level.
                if inputs.run_mode == RunMode::PerformLayout
                    && independent_context.is_grid()
                    && Subgrid::applies(style)
                {
                    if let (Some(width), Some(height)) = (
                        inputs.known_dimensions.width,
                        inputs.known_dimensions.height,
                    ) {
                        return taffy::LayoutOutput::from_outer_size(taffy::Size { width, height });
                    }
                }

                // With both dimensions assigned by the track algorithm, only
                // the box edges are needed to recover the content dimensions.
                // Avoid resolving preferred/min/max values on every final pass.
                let layout_style = independent_context.layout_style();
                let (sizes, pbm) = if inputs.known_dimensions.width.is_some() &&
                    inputs.known_dimensions.height.is_some()
                {
                    let edges = layout_style
                        .padding_border_margin_with_writing_mode_and_containing_block_inline_size(
                            child_containing_block.style.writing_mode,
                            child_containing_block.inline_size().unwrap_or_default(),
                        );
                    (None, edges)
                } else {
                    // For parallel items the containing writing mode is fixed
                    // by this context, and the child basis above has no quirk.
                    // Tables can override edges independently of their style.
                    let shared = !orthogonal &&
                        self.source_child_nodes.len() >= 16 &&
                        matches!(&layout_style, LayoutStyle::Default(values)
                            if std::ptr::eq(*values, &**style));
                    let resolved = if !shared {
                        layout_style.content_box_sizes_and_padding_border_margin(&child_containing_block)
                    } else if let Some(previous) = &self.last_item_sizing &&
                        previous.parent_size == inputs.parent_size &&
                        std::ptr::eq(&*previous.style, &**style)
                    {
                        previous.sizes.clone()
                    } else {
                        let sizes = layout_style
                            .content_box_sizes_and_padding_border_margin(&child_containing_block);
                        let entry = ItemSizing {
                            style: style.clone(),
                            parent_size: inputs.parent_size,
                            sizes: sizes.clone(),
                        };
                        if let Some(previous) = &mut self.last_item_sizing {
                            **previous = entry;
                        } else {
                            self.last_item_sizing = Some(Box::new(entry));
                        }
                        sizes
                    };
                    let ContentBoxSizesAndPBM { content_box_sizes, pbm, .. } = resolved;
                    (Some(content_box_sizes), pbm)
                };
                let pb_sum = pbm.padding_border_sums.map(|v| v.to_f32_px());
                let content_box_known_dimensions = taffy::Size {
                    width: inputs
                        .known_dimensions
                        .width
                        .map(|width| width - pb_sum.inline),
                    height: inputs
                        .known_dimensions
                        .height
                        .map(|height| height - pb_sum.block),
                };
                let containing_block_writing_mode = child_containing_block.style.writing_mode;
                let preferred_aspect_ratio = independent_context.preferred_aspect_ratio(
                    &pbm.padding_border_sums,
                    containing_block_writing_mode,
                );

                // TODO: pass min- and max- size
                let tentative_block_size = content_box_known_dimensions
                    .height
                    .filter(|_| inputs.known_dimensions_are_definite.height)
                    .map(Au::from_f32_px)
                    .map_or_else(SizeConstraint::default, SizeConstraint::Definite);

                // Compute inline size
                let inline_size = content_box_known_dimensions.width.unwrap_or_else(|| {
                    // An indefinite block size still has bounds. Replaced items
                    // transfer these through their preferred ratio when computing
                    // intrinsic inline sizes. Preserve definite track constraints.
                    let block_constraint = if preferred_aspect_ratio.is_some() &&
                        independent_context.is_replaced() &&
                        content_box_known_dimensions.height.is_none()
                    {
                        sizes.as_ref().expect("indefinite inline size").block
                            .resolve_extrinsic(Size::FitContent, Au::zero(), None)
                    } else {
                        tentative_block_size
                    };
                    let constraint_space = ConstraintSpace::new(
                        block_constraint,
                        style,
                        preferred_aspect_ratio,
                        containing_block_writing_mode,
                    );

                    // TODO: pass min- and max- size
                    let result = if let Some((grid, measurement)) = provisional {
                        *measurement.inline_sizes.get_or_init(|| {
                            grid.grid_intrinsic_sizes(
                                self.layout_context,
                                Some(&measurement.tracks),
                                LogicalAxis::Inline,
                            )
                        })
                    } else {
                        independent_context
                            .inline_content_sizes(self.layout_context, &constraint_space)
                    };
                    if recording {
                        measured.record_inline(&result, inputs.available_space.width);
                    }
                    let adjusted_available_space = inputs
                        .available_space
                        .width
                        .map_definite_value(|width| (width - pb_sum.inline).max(0.0));

                    let stretch_size = adjusted_available_space.into_option().map(Au::from_f32_px);
                    let content_box_sizes = sizes.as_ref().expect("indefinite inline size");
                    let (_, min_size, max_size) = content_box_sizes.inline.resolve_each(
                        Size::FitContent,
                        Au::zero,
                        stretch_size,
                        || result.sizes,
                        independent_context.layout_style().is_table(),
                    );
                    Au::from_f32_px(resolve_content_size(adjusted_available_space, result.sizes))
                        .clamp_between_extremums(min_size, max_size)
                        .to_f32_px()
                });

                // Return early if only inline content sizes are requested
                if inputs.run_mode == RunMode::ComputeSize
                    && inputs.axis == RequestedAxis::Horizontal
                {
                    return taffy::LayoutOutput::from_outer_size(taffy::Size {
                        width: inline_size + pb_sum.inline,
                        // If RequestedAxis is Horizontal then height will be ignored.
                        height: 0.0,
                    });
                }

                let lazy_block_size = match content_box_known_dimensions.height {
                    None => LazySize::new(
                        &sizes.as_ref().expect("indefinite block size").block,
                        LogicalAxis::Block,
                        Size::FitContent,
                        Au::zero,
                        None,
                        independent_context.layout_style().is_table(),
                        compute_ratio_dependent_block_size(
                            preferred_aspect_ratio,
                            Au::from_f32_px(inline_size),
                        ),
                    ),
                    Some(height) => Au::from_f32_px(height).into(),
                };

                if inputs.run_mode == RunMode::ComputeSize {
                    if let Some(height) = inputs.known_dimensions.height {
                        return taffy::LayoutOutput::from_outer_size(taffy::Size {
                            width: inline_size + pb_sum.inline,
                            height,
                        });
                    }

                    // When the height is unknown we can use a cached block size under default
                    // constraints.
                    //
                    // Note: This throws away baselines, but that's okay because Taffy internally
                    // performs a full layout of the item when sizing items for baseline alignment.
                    // This is slow, but correct.
                    let content_block_size = if let Some((grid, measurement)) = provisional {
                        // Only measure the standalone block axis. Performing a
                        // fragment layout here would recursively lay out each
                        // nested subgrid again when the final lines arrive.
                        let sizing = taffy::LayoutInput {
                            run_mode: RunMode::ComputeSize,
                            axis: RequestedAxis::Vertical,
                            known_dimensions: taffy::Size {
                                width: Some(inline_size + pb_sum.inline),
                                height: None,
                            },
                            available_space: taffy::Size {
                                width: AvailableSpace::Definite(inline_size + pb_sum.inline),
                                height: AvailableSpace::MaxContent,
                            },
                            ..inputs
                        };
                        if let Some((cached, size)) = measurement.block_size.get()
                            && cached == sizing
                        {
                            size
                        } else {
                            let child_box = ContainingBlock {
                                size: ContainingBlockSize::new(
                                    Au::from_f32_px(inline_size),
                                    SizeConstraint::default(),
                                ),
                                style,
                            };
                            let mut positioning = PositioningContext::default();
                            let mut context = grid.measurement_context(
                                self.layout_context,
                                &mut positioning,
                                &child_box,
                                Some(&measurement.tracks),
                                false,
                            );
                            context.collect_contributions(grid, sizing);
                            let output =
                                taffy::compute_grid_layout(&mut context, DUMMY_NODE_ID, sizing);
                            let size = Au::from_f32_px((output.size.height - pb_sum.block).max(0.));
                            measurement.block_size.set(Some((sizing, size)));
                            size
                        }
                    } else {
                        independent_context.content_block_size_under_default_constraint(
                            self.layout_context,
                            &mut PositioningContext::default(),
                            Au::from_f32_px(inline_size),
                            layout_parent,
                            preferred_aspect_ratio,
                            &lazy_block_size,
                        )
                    };
                    if recording {
                        measured.record_block(Au::from_f32_px(inline_size), content_block_size);
                    }
                    let block_size = lazy_block_size.resolve(|| content_block_size).to_f32_px();
                    return taffy::LayoutOutput::from_outer_size(taffy::Size {
                        width: inline_size + pb_sum.inline,
                        height: block_size + pb_sum.block,
                    });
                }

                let content_box_size_override = ContainingBlock {
                    size: ContainingBlockSize::new(
                        Au::from_f32_px(inline_size),
                        tentative_block_size,
                    ),
                    style,
                };

                let mut positioning_context = PositioningContext::default();
                let layout = independent_context.layout(
                    self.layout_context,
                    &mut positioning_context,
                    &content_box_size_override,
                    layout_parent,
                    preferred_aspect_ratio,
                    &lazy_block_size,
                );

                if recording {
                    if content_box_known_dimensions.height.is_none() {
                        measured
                            .record_block(Au::from_f32_px(inline_size), layout.content_block_size);
                    }
                    measured.record_layout(&content_box_size_override.size);
                }

                if !self.measuring_baselines {
                    child.positioning_context = positioning_context;
                    child.child_fragments = layout.fragments;
                    self.child_specific_layout_infos[usize::from(node_id)] =
                        layout.specific_layout_info;
                }

                let block_size = lazy_block_size
                    .resolve(|| layout.content_block_size)
                    .to_f32_px();

                let computed_size = taffy::Size {
                    width: inline_size + pb_sum.inline,
                    height: block_size + pb_sum.block,
                };
                let size = inputs.known_dimensions.unwrap_or(computed_size);
                let mut baselines = layout.baselines;
                if style
                    .establishes_scroll_container(independent_context.base_fragment_info().flags)
                {
                    baselines = baselines.clamp_to_border_box(
                        pbm.padding.block_start + pbm.border.block_start,
                        Au::from_f32_px(block_size),
                        pbm.padding.block_end + pbm.border.block_end,
                    );
                }

                taffy::LayoutOutput {
                    size,
                    baselines: taffy::Baselines {
                        first: baselines.first.map(|baseline| {
                            (baseline + pbm.padding.block_start + pbm.border.block_start)
                                .to_f32_px()
                        }),
                        last: baselines.last.map(|baseline| {
                            (baseline + pbm.padding.block_start + pbm.border.block_start)
                                .to_f32_px()
                        }),
                    },
                    ..taffy::LayoutOutput::DEFAULT
                }
            },
        );
        if reusable {
            child.with_base(|base| {
                base.grid_measurement(inputs, self.content_box_size_override, Some(output.size))
            });
        }
        let output = if orthogonal && !self.measuring_baselines {
            output.transpose()
        } else {
            output
        };
        if !self.measuring_baselines && id < self.source_child_nodes.len() {
            child.taffy_baselines = output.baselines;
        }
        output
    }
}

impl taffy::LayoutGridContainer for TaffyContainerContext<'_> {
    type GridContainerStyle<'a>
        = TaffyStyloStyle<'a, &'a ComputedValues>
    where
        Self: 'a;

    type GridItemStyle<'a>
        = TaffyStyloStyle<'a, AtomicRef<'a, ComputedValues>>
    where
        Self: 'a;

    fn get_grid_container_style(
        &self,
        _node_id: taffy::prelude::NodeId,
    ) -> Self::GridContainerStyle<'_> {
        let mut wrapper = TaffyStyloStyle::new(self.style, self.fragment_flags);
        wrapper.vertical_mode = self.vertical_tracks().then_some(self.style.writing_mode);
        wrapper.subgrid = self.subgrid;
        wrapper.measuring_inline = self.measuring_inline;
        // The content sizes do not depend on the minimum and maximum either, except for the number of
        // repeated tracks.
        let has_repeated_columns = || {
            matches!(
                &self.style.get_position().grid_template_columns,
                style::values::specified::GenericGridTemplateComponent::TrackList(list)
                    if list.has_auto_repeat()
            )
        };
        wrapper.has_final_inline_size = (!self.measuring_inline || !has_repeated_columns()) &&
            !self.vertical_tracks() &&
            !self.style.writing_mode.is_vertical();
        wrapper
    }

    fn get_grid_child_style(
        &self,
        child_node_id: taffy::prelude::NodeId,
    ) -> Self::GridItemStyle<'_> {
        let id = usize::from(child_node_id);
        let contribution = id
            .checked_sub(self.source_child_nodes.len())
            .map(|index| &self.contributions[index]);
        let child = contribution.map_or_else(
            || self.source_child_nodes[id].borrow(),
            |item| item.node.borrow(),
        );
        let fragment_flags = child.with_base(|base| base.base_fragment_info.flags);
        let vertical = self.vertical_tracks();
        let position = child.style.get_position();
        let minimum = if vertical {
            &position.min_height
        } else {
            &position.min_width
        };
        let intrinsic_inline_minimum = match minimum {
            GenericSize::MinContent | GenericSize::MaxContent
                if contribution.is_none() &&
                    position.box_sizing == BoxSizing::ContentBox &&
                    child.style.writing_mode.is_vertical() == vertical =>
            {
                self.measure_inline_minimum(&child, matches!(minimum, GenericSize::MaxContent))
            },
            _ => None,
        };
        let stylo_style = AtomicRef::map(child, |c| &*c.style);
        let mut wrapper = TaffyStyloStyle::new(stylo_style, fragment_flags);
        wrapper.intrinsic_inline_minimum = intrinsic_inline_minimum;
        wrapper.vertical_mode = vertical.then_some(self.style.writing_mode);
        // With projected measurements, freeze both axes so those extra
        // items cannot reserve cells ahead of the real grid children.
        if self.contributions.is_empty() {
            wrapper.subgrid = self.subgrid;
        }
        wrapper.placed = self.placed.get(id).and_then(Option::as_ref);
        // An out-of-range line can temporarily widen the placement grid.
        // Once definite placements are clipped, let fully automatic items
        // wrap within the real tracks on the flow axis.
        if let Some(grid) = wrapper.subgrid &&
            wrapper.placed.is_some() &&
            !grid.has_clamped_tracks()
        {
            let position = wrapper.style.get_position();
            let automatic = match taffy::GridContainerStyle::grid_auto_flow(
                &self.get_grid_container_style(DUMMY_NODE_ID),
            ) {
                taffy::GridAutoFlow::Row | taffy::GridAutoFlow::RowDense => {
                    grid.columns.is_some() && grid.rows.is_none() &&
                        position.grid_column_start.is_auto() && position.grid_column_end.is_auto()
                },
                taffy::GridAutoFlow::Column | taffy::GridAutoFlow::ColumnDense => {
                    grid.rows.is_some() && grid.columns.is_none() &&
                        position.grid_row_start.is_auto() && position.grid_row_end.is_auto()
                },
            };
            if automatic {
                wrapper.placed = None;
            }
        }
        if let (Some(grid), Some(area)) = (self.subgrid, wrapper.placed) {
            wrapper.span_correction = grid.span_correction(area);
        }
        wrapper.contribution = contribution;
        if let Some(shifts) = &self.baseline_shifts {
            let node = contribution.map_or_else(|| &self.source_child_nodes[id], |item| &item.node);
            wrapper.baseline_shift = shifts.get(&std::ptr::from_ref(&**node)).copied();
            wrapper.rtl = !self.style.writing_mode.is_bidi_ltr();
        }
        wrapper
    }

    fn set_detailed_grid_info(
        &mut self,
        _node_id: taffy::NodeId,
        mut specific_layout_info: taffy::DetailedGridInfo<Atom>,
    ) {
        specific_layout_info.items.truncate(
            specific_layout_info
                .items
                .len()
                .saturating_sub(self.contributions.len()),
        );
        let mut info = SpecificTaffyGridInfo::from_detailed_grid_layout(specific_layout_info);
        if let Some(grid) = self.subgrid {
            info.inherited_columns = grid.columns.as_ref().map(|axis| axis.list.values.len());
            info.inherited_rows = grid.rows.as_ref().map(|axis| axis.list.values.len());
        }
        self.specific_layout_info = Some(SpecificLayoutInfo::Grid(Arc::new(info)));
    }
}

impl ComputeInlineContentSizes for TaffyContainer {
    fn compute_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        // A new row count changes column placement and therefore intrinsic
        // inline size. Even an indefinite first pass must track the dependency.
        let rows = &self.style.get_position().grid_template_rows;
        let auto_rows = matches!(
            rows,
            style::values::specified::GenericGridTemplateComponent::TrackList(list)
                if list.has_auto_repeat()
        );
        self.measure_intrinsic_grid(
            layout_context,
            None,
            LogicalAxis::Inline,
            auto_rows.then_some(constraint_space.maybe_quirky_block_size),
        )
    }
}

impl TaffyContainer {
    fn measurement_context<'a>(
        &'a self,
        layout_context: &'a LayoutContext<'a>,
        positioning_context: &'a mut PositioningContext,
        containing_block: &'a ContainingBlock<'a>,
        subgrid: Option<&'a Subgrid>,
        measuring_inline: bool,
    ) -> TaffyContainerContext<'a> {
        TaffyContainerContext {
            recording: false,
            measuring_inline,
            subgrid,
            layout_context,
            positioning_context,
            content_box_size_override: containing_block,
            style: &self.style,
            fragment_flags: self.fragment_flags,
            placement_only: false,
            measuring_baselines: false,
            baseline_shifts: None,
            provisional_tracks: Default::default(),
            placed: Vec::new(),
            contributions: Vec::new(),
            source_child_nodes: &self.children,
            specific_layout_info: None,
            calc_results: Default::default(),
            last_item_sizing: None,
            child_specific_layout_infos: vec![None; self.children.len()],
        }
    }

    pub(crate) fn grid_intrinsic_sizes(
        &self,
        layout_context: &LayoutContext,
        subgrid: Option<&Subgrid>,
        axis: LogicalAxis,
    ) -> InlineContentSizesResult {
        self.measure_intrinsic_grid(layout_context, subgrid, axis, None)
    }

    fn measure_intrinsic_grid(
        &self,
        layout_context: &LayoutContext,
        subgrid: Option<&Subgrid>,
        axis: LogicalAxis,
        row_constraint: Option<SizeConstraint>,
    ) -> InlineContentSizesResult {
        let style = &self.style;
        let containing_block = &ContainingBlock {
            size: ContainingBlockSize::new(Au::zero(), SizeConstraint::default()),
            style,
        };
        let pb_sums = self
            .layout_style()
            .padding_border_margin(containing_block)
            .padding_border_sums;
        // The definite preferred size, or the definite upper bound when
        // sizing an auto-repeat, determines how many repetitions fit.
        // Taffy takes border-box lengths, Servo stores content-box sizes.
        let row_basis = match row_constraint {
            Some(SizeConstraint::Definite(size) | SizeConstraint::MinMax(_, Some(size))) => {
                Some((size + pb_sums.block).to_f32_px())
            },
            _ => None,
        };

        let max_content_inputs = taffy::LayoutInput {
            run_mode: taffy::RunMode::ComputeSize,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: match axis {
                LogicalAxis::Inline => taffy::RequestedAxis::Horizontal,
                LogicalAxis::Block => taffy::RequestedAxis::Vertical,
            },
            vertical_margins_are_collapsible: taffy::Line::FALSE,

            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            known_dimensions: taffy::Size { width: None, height: row_basis },
            parent_size: taffy::Size::NONE,
            available_space: taffy::Size::MAX_CONTENT,
        };

        let min_content_inputs = taffy::LayoutInput {
            available_space: taffy::Size::MIN_CONTENT,
            ..max_content_inputs
        };

        let mut positioning = PositioningContext::default();
        let mut grid_context = self.measurement_context(
            layout_context,
            &mut positioning,
            containing_block,
            subgrid,
            true,
        );
        grid_context.collect_contributions(self, max_content_inputs);
        let (max_content_output, min_content_output) = match style.get_display().inside() {
            DisplayInside::Grid => {
                let max_content_output = taffy::compute_grid_layout(
                    &mut grid_context,
                    DUMMY_NODE_ID,
                    max_content_inputs,
                );
                let min_content_output = taffy::compute_grid_layout(
                    &mut grid_context,
                    DUMMY_NODE_ID,
                    min_content_inputs,
                );
                (max_content_output, min_content_output)
            },
            _ => panic!("Servo is only configured to use Taffy for CSS Grid layout"),
        };

        let content_size = |size: taffy::Size<f32>| match axis {
            LogicalAxis::Inline => Au::from_f32_px(size.width) - pb_sums.inline,
            LogicalAxis::Block => Au::from_f32_px(size.height) - pb_sums.block,
        };
        InlineContentSizesResult {
            sizes: ContentSizes {
                max_content: content_size(max_content_output.size),
                min_content: content_size(min_content_output.size),
            },

            // Other standalone grids can still reuse the min/max pair
            // across different containing block heights.
            depends_on_block_constraints: subgrid.is_some() || row_constraint.is_some(),
        }
    }
}

impl TaffyContainer {
    /// <https://drafts.csswg.org/css-grid/#layout-algorithm>
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        content_box_size_override: &ContainingBlock,
        containing_block: &IndefiniteContainingBlock,
        subgrid: Option<&Subgrid>,
    ) -> IndependentFormattingContextLayoutResult {
        for child in &self.children {
            child.borrow_mut().measured = Default::default();
        }
        *self.reuse.borrow_mut() = None;

        let mut container_ctx = TaffyContainerContext {
            recording: true,
            measuring_inline: false,
            subgrid,
            layout_context,
            positioning_context,
            content_box_size_override,
            style: content_box_size_override.style,
            fragment_flags: self.fragment_flags,
            placement_only: false,
            measuring_baselines: false,
            baseline_shifts: None,
            provisional_tracks: Default::default(),
            placed: Vec::new(),
            contributions: Vec::new(),
            source_child_nodes: &self.children,
            specific_layout_info: None,
            calc_results: Default::default(),
            last_item_sizing: None,
            child_specific_layout_infos: vec![None; self.children.len()],
        };

        let container_style = &content_box_size_override.style;
        let align_items = container_style.get_align_items();
        let justify_items = container_style.get_justify_items();
        let orthogonal_flow = container_style.get_display().inside() == DisplayInside::Grid
            && subgrid.is_none()
            && container_style.writing_mode.is_vertical()
            && !containing_block.style.writing_mode.is_vertical();
        let writing_mode = if subgrid.is_some() || orthogonal_flow {
            container_style.writing_mode
        } else {
            containing_block.style.writing_mode
        };
        let pbm = self
            .layout_style()
            .padding_border_margin_with_writing_mode_and_containing_block_inline_size(
                writing_mode,
                containing_block.inline_size().unwrap_or_default(),
            );

        let known_dimensions = taffy::Size {
            width: Some(
                (content_box_size_override.inline_size() + pbm.padding_border_sums.inline)
                    .to_f32_px(),
            ),
            height: content_box_size_override
                .block_size()
                .map(Au::to_f32_px)
                .maybe_add(pbm.padding_border_sums.block.to_f32_px()),
        };

        let known_dimensions = if orthogonal_flow {
            known_dimensions.transpose()
        } else {
            known_dimensions
        };
        let taffy_containing_block = taffy::Size {
            width: containing_block.inline_size().map(Au::to_f32_px),
            height: containing_block.block_size().map(Au::to_f32_px),
        };

        let taffy_containing_block = if orthogonal_flow {
            taffy_containing_block.transpose()
        } else {
            taffy_containing_block
        };
        let layout_input = taffy::LayoutInput {
            run_mode: taffy::RunMode::PerformLayout,
            sizing_mode: taffy::SizingMode::InherentSize,
            axis: taffy::RequestedAxis::Vertical,
            vertical_margins_are_collapsible: taffy::Line::FALSE,

            known_dimensions_are_definite: taffy::Size {
                width: true,
                height: true,
            },
            known_dimensions,
            parent_size: taffy_containing_block,
            available_space: taffy::Size {
                width: AvailableSpace::from(taffy_containing_block.width),
                height: AvailableSpace::MaxContent,
            },
        };

        container_ctx.collect_contributions(self, layout_input);
        container_ctx.share_baselines(layout_input, false);
        let output = match container_ctx.style.get_display().inside() {
            DisplayInside::Grid => {
                taffy::compute_grid_layout(&mut container_ctx, DUMMY_NODE_ID, layout_input)
            },
            _ => panic!("Servo is only configured to use Taffy for CSS Grid layout"),
        };

        let physical_padding = pbm.padding.to_physical(writing_mode);
        let physical_border = pbm.border.to_physical(writing_mode);
        let content_box_offset = PhysicalVec::new(
            physical_padding.left + physical_border.left,
            physical_padding.top + physical_border.top,
        );
        let mut out_of_flow_candidates = output.oof_candidates.iter();
        let container_content_size = LogicalVec2 {
            inline: if orthogonal_flow {
                Au::from_f32_px(output.size.width) - pbm.padding_border_sums.inline
            } else {
                content_box_size_override.inline_size()
            },
            block: Au::from_f32_px(output.size.height) - pbm.padding_border_sums.block,
        };

        // Convert `taffy::Layout` into Servo `Fragment`s
        // with container_ctx.child_specific_layout_infos will also moved to the corresponding `Fragment`s
        // Taffy reports placed items in source order, excluding out-of-flow boxes.
        // Definite subgrids defer layout until their parent tracks are known.
        // Replace the synthesized bottom edge only if Taffy used the first
        // item in the first occupied row as the grid baseline.
        let mut first_baseline = output.baselines.first;
        let first_item = match &container_ctx.specific_layout_info {
            Some(SpecificLayoutInfo::Grid(grid)) if first_baseline.is_some() => grid
                .info
                .items
                .iter()
                .enumerate()
                .min_by_key(|(_, area)| area.row_start)
                .map(|(index, _)| index),
            _ => None,
        };
        let mut in_flow_index = 0;
        let fragments_and_rects = self
            .children
            .iter()
            .map(|child| (**child).borrow_mut())
            .enumerate()
            .map(|(child_id, mut child)| {
                fn rect_to_physical_sides<T>(rect: taffy::Rect<T>) -> PhysicalSides<T> {
                    PhysicalSides::new(rect.top, rect.right, rect.bottom, rect.left)
                }

                fn size_and_pos_to_physical_rect<T: Default>(
                    position: taffy::Point<T>,
                    size: taffy::Size<T>,
                ) -> PhysicalRect<T> {
                    PhysicalRect::new(
                        PhysicalPoint::new(position.x, position.y),
                        PhysicalSize::new(size.width, size.height),
                    )
                }

                if matches!(child.taffy_level_box, TaffyItemBoxInner::InFlowBox(_)) {
                    let synthesized = child.taffy_layout.location.y + child.taffy_layout.size.height;
                    let deferred = first_item == Some(in_flow_index)
                        && child.taffy_baselines.first.is_none()
                        && first_baseline == Some(synthesized);
                    container_ctx.finish_grid_item(
                        &mut child,
                        child_id,
                        in_flow_index,
                        output.size.height,
                    );
                    if deferred {
                        if let Some(baseline) = child.taffy_baselines.first {
                            first_baseline = Some(child.taffy_layout.location.y + baseline);
                        }
                    }
                    in_flow_index += 1;
                }
                let layout = &child.taffy_layout;

                let padding = rect_to_physical_sides(layout.padding.map(Au::from_f32_px));
                let border = rect_to_physical_sides(layout.border.map(Au::from_f32_px));
                let margin = rect_to_physical_sides(layout.margin.map(Au::from_f32_px));

                // Compute content box size and position.
                //
                // For the x/y position we have to correct for the difference between the
                // content box and the border box for both the parent and the child.
                let content_rect = size_and_pos_to_physical_rect(
                    taffy::Point {
                        x: Au::from_f32_px(
                            layout.location.x + layout.padding.left + layout.border.left,
                        ) - content_box_offset.x,
                        y: Au::from_f32_px(
                            layout.location.y + layout.padding.top + layout.border.top,
                        ) - content_box_offset.y,
                    },
                    taffy::Size {
                        width: layout.size.width
                            - layout.padding.left
                            - layout.padding.right
                            - layout.border.left
                            - layout.border.right,
                        height: layout.size.height
                            - layout.padding.top
                            - layout.padding.bottom
                            - layout.border.top
                            - layout.border.bottom,
                    }
                    .map(Au::from_f32_px),
                );

                let child_specific_layout_info: Option<SpecificLayoutInfo> =
                    std::mem::take(&mut container_ctx.child_specific_layout_infos[child_id]);

                let child = &mut *child;
                let fragment_and_rect = match &mut child.taffy_level_box {
                    TaffyItemBoxInner::InFlowBox(independent_box) => {
                        let mut fragment_info = independent_box.base_fragment_info();
                        fragment_info
                            .flags
                            .insert(FragmentFlags::IS_FLEX_OR_GRID_ITEM);
                        let is_block_container = independent_box.is_block_container();
                        let sides = PhysicalBoxSides { padding, border, margin };
                        let baselines = Baselines {
                            first: child.taffy_baselines.first.map(|baseline| {
                                Au::from_f32_px(baseline) - padding.top - border.top
                            }),
                            last: child.taffy_baselines.last.map(|baseline| {
                                Au::from_f32_px(baseline) - padding.top - border.top
                            }),
                        };
                        let logical_content_rect = LogicalRect::from_physical(
                            content_rect,
                            container_style.writing_mode,
                            container_content_size,
                        );

                        // A cached line keeps its identity across sibling edits. Only
                        // reuse the outer box when rebuilding it would place the same
                        // line at the same local rect with the same box geometry.
                        // The parent still sets the item's new origin and overflow.
                        if is_block_container &&
                            container_style.writing_mode.is_horizontal() &&
                            independent_box.style().writing_mode.is_horizontal() &&
                            child_specific_layout_info.is_none() &&
                            child.positioning_context.is_empty() &&
                            let [line] = &child.child_fragments.0[..] &&
                            let Fragment::Positioning(current) = &line.fragment &&
                            let [Fragment::Box(previous)] = &independent_box.base.fragments()[..] &&
                            let [Fragment::Positioning(old)] = &previous.children[..] &&
                            Arc::ptr_eq(old, current) &&
                            std::ptr::eq(&**previous.style(), &**independent_box.style()) &&
                            previous.base.flags.bits() == fragment_info.flags.bits() &&
                            previous.content_rect().size == content_rect.size &&
                            previous.padding() == padding &&
                            previous.border() == border &&
                            previous.margin() == margin &&
                            previous.baselines().first == baselines.first &&
                            previous.baselines().last == baselines.last &&
                            !independent_box.style().establishes_scroll_container(fragment_info.flags) &&
                            current.base.rect() == line.logical_rect.to_physical(
                                independent_box.style().writing_mode,
                                LogicalVec2::from_physical_size(
                                    &content_rect.size,
                                    independent_box.style().writing_mode,
                                ),
                            )
                        {
                            let fragment = Fragment::Box(previous.clone());
                            child.child_fragments.0.clear();
                            return FragmentAndLogicalRect::new(fragment, logical_content_rect);
                        }

                        let mut box_fragment = BoxFragment::new(
                            fragment_info,
                            independent_box.style().clone(),
                            std::mem::take(&mut child.child_fragments),
                            content_rect.size,
                            sides,
                            child_specific_layout_info,
                        )
                        .with_baselines(baselines, container_style.writing_mode, is_block_container);

                        child.positioning_context.layout_collected_children(
                            container_ctx.layout_context,
                            &mut box_fragment,
                        );

                        child
                            .positioning_context
                            .adjust_static_position_of_hoisted_fragments(
                                &logical_content_rect,
                                container_style.writing_mode,
                                PositioningContextLength::zero(),
                            );
                        container_ctx
                            .positioning_context
                            .append(std::mem::take(&mut child.positioning_context));

                        FragmentAndLogicalRect::new(
                            Fragment::Box(box_fragment.into()),
                            logical_content_rect,
                        )
                    },
                    TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(abs_pos_box) => {
                        fn resolve_alignment(value: AlignFlags, auto: AlignFlags) -> AlignFlags {
                            match value {
                                AlignFlags::AUTO => auto,
                                AlignFlags::NORMAL => AlignFlags::STRETCH,
                                value => value,
                            }
                        }

                        let candidate = out_of_flow_candidates.next();
                        debug_assert_eq!(
                            candidate.map(|candidate| usize::from(candidate.node)),
                            Some(child_id)
                        );
                        let static_position_rect = candidate
                            .map(|candidate| {
                                let taffy::Point { x, y } = candidate.static_position;
                                PhysicalRect::new(
                                    PhysicalPoint::new(
                                        Au::from_f32_px(x.area.start),
                                        Au::from_f32_px(y.area.start),
                                    ) - content_box_offset,
                                    PhysicalSize::new(
                                        Au::from_f32_px(x.area.end - x.area.start),
                                        Au::from_f32_px(y.area.end - y.area.start),
                                    ),
                                )
                            })
                            .unwrap_or_default();

                        let static_position_rect = LogicalRect::from_physical(
                            static_position_rect,
                            container_style.writing_mode,
                            container_content_size,
                        );

                        let hoisted_box = AbsolutelyPositionedBox::to_hoisted(
                            abs_pos_box.clone(),
                            StaticPositionRect::new(
                                static_position_rect,
                                container_style.writing_mode,
                            ),
                            LogicalVec2 {
                                inline: resolve_alignment(
                                    child.style.get_justify_self().0,
                                    justify_items.computed.0.0,
                                ),
                                block: resolve_alignment(
                                    child.style.get_align_self().0,
                                    align_items.0,
                                ),
                            },
                            container_ctx.style.writing_mode,
                        );
                        let hoisted_fragment = hoisted_box.fragment.clone();
                        container_ctx.positioning_context.push(hoisted_box);
                        FragmentAndLogicalRect::new(
                            Fragment::AbsoluteOrFixedPositionedPlaceholder(hoisted_fragment),
                            // The fragment is a `Fragment::AbsoluteOrFixedPositionedPlaceholder`
                            // with no `BaseFragment`, so the rect is unused.
                            LogicalRect::default(),
                        )
                    },
                };

                if let TaffyItemBoxInner::InFlowBox(independent_formatting_context) =
                    &child.taffy_level_box
                {
                    independent_formatting_context
                        .base
                        .set_fragment(fragment_and_rect.fragment.clone());
                }
                fragment_and_rect
            })
            .collect();
        debug_assert!(out_of_flow_candidates.next().is_none());

        if let Some(grid) = subgrid &&
            grid.has_clamped_tracks() &&
            let Some(SpecificLayoutInfo::Grid(details)) = &mut container_ctx.specific_layout_info
        {
            let details = Arc::make_mut(details);
            if let Some(columns) = &grid.columns {
                columns.restore_edges(&mut details.info.columns, !writing_mode.is_bidi_ltr());
            }
            if let Some(rows) = &grid.rows {
                rows.restore_edges(&mut details.info.rows, false);
            }
        }

        if subgrid.is_none() &&
            !orthogonal_flow &&
            container_ctx.contributions.is_empty() &&
            container_ctx.provisional_tracks.is_empty() &&
            container_ctx.baseline_shifts.is_none()
        {
            self.record_layout_for_reuse(
                content_box_size_override,
                containing_block,
                &container_ctx.specific_layout_info,
            );
        }

        IndependentFormattingContextLayoutResult {
            fragments: FragmentChildren(fragments_and_rects),
            content_block_size: if orthogonal_flow {
                container_content_size.inline
            } else {
                container_content_size.block
            },
            content_inline_size_for_table: None,
            baselines: Baselines {
                first: first_baseline.map(|baseline| {
                    Au::from_f32_px(baseline) - pbm.padding.block_start - pbm.border.block_start
                }),
                last: output.baselines.last.map(|baseline| {
                    Au::from_f32_px(baseline) - pbm.padding.block_start - pbm.border.block_start
                }),
            },

            // TODO: determine this accurately
            //
            // "true" is a safe default as it will prevent Servo from performing optimizations based
            // on the assumption that the node's size does not depend on block constraints.
            depends_on_block_constraints: true,
            specific_layout_info: container_ctx.specific_layout_info,
            collapsible_margins_in_children: CollapsedBlockMargins::zero(),
        }
    }

    #[inline]
    pub(crate) fn layout_style(&self) -> LayoutStyle<'_> {
        LayoutStyle::Default(&self.style)
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        for child in &self.children {
            child.borrow_mut().with_base_mut(|base| {
                base.parent_box.replace(layout_box.clone());
            });
        }
    }

    pub(crate) fn subtree_size(&self) -> usize {
        self.children
            .iter()
            .map(|child| child.borrow().with_base(|base| base.subtree_size()))
            .sum()
    }
}
