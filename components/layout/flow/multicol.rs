/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Multi-column layout: <https://drafts.csswg.org/css-multicol/>
//!
//! The contents are first laid out as one tall column. Then this looks for the places where the
//! column can be broken, and distributes its fragments among the actual columns. Blocks that
//! continue in the next column get one fragment for each column. Their contents are shared with
//! the original fragment, which may still be in a layout cache, so these are never modified.
//!
//! Lines, replaced elements, scroll containers and tables with collapsed borders are not broken.
//! An element with `column-span: all` has to be a child of the multi-column container.

use std::ops::Range;
use std::sync::Arc;

use app_units::Au;
use rustc_hash::FxHashMap;
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::computed_values::position::T as Position;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::values::computed::{BreakBetween, BreakWithin, ColumnCount, ColumnFill, ColumnSpan, Contain};
use style::values::generics::length::{
    GenericLengthPercentageOrAuto, GenericLengthPercentageOrNormal,
};
use style::values::specified::box_::{DisplayInside, DisplayOutside};

use super::float::{Clear, SequentialLayoutState};
use super::{
    BlockContainer, BlockFormattingContext, BlockLevelBox, CollapsibleWithParentStartMargin,
    layout_block_level_children,
};
use crate::cell::ArcRefCell;
use crate::container_queries::size_containment;
use crate::containing_block::{ContainingBlock, TextBoxTrimSides};
use crate::context::LayoutContext;
use crate::formatting_contexts::{Baselines, InFlowChild, IndependentFormattingContext};
use crate::fragment_tree::{
    BoxFragment, CollapsedBlockMargins, CollapsedMargin, Fragment, FragmentAndLogicalRect,
    FragmentChildren, FragmentFlags, HoistedSharedFragment, PositioningFragment,
    SpecificLayoutInfo, WithLogicalRect,
};
use crate::geom::{
    LengthPercentageOrAuto, LogicalRect, LogicalSides, LogicalSides1D, LogicalVec2,
};
use crate::layout_box_base::{IndependentFormattingContextLayoutResult, LayoutBoxBase};
use crate::positioned::PositioningContext;
use crate::sizing::{ContentSizes, SizeConstraint};
use crate::style_ext::ComputedValuesExt;

/// The initial value of `orphans`, which is not supported otherwise.
const ORPHANS: usize = 2;

/// The initial value of `widows`, which is not supported otherwise. Like in other browsers, it has
/// no effect if it would leave fewer lines than [`ORPHANS`] before the break.
const WIDOWS: usize = 2;

/// A limit for the number of columns that overflow a container with a small block size.
const MAX_COLUMNS: usize = 10_000;

/// <https://drafts.csswg.org/css-multicol/#pseudo-algorithm>
struct ColumnSizes {
    count: usize,
    inline_size: Au,
    gap: Au,
}

impl ColumnSizes {
    fn new(style: &ComputedValues, available: Au) -> Self {
        let gap = column_gap(style, available);
        let fitting = |width: Au| {
            let step = (width + gap).max(Au(1));
            ((available + gap).0 / step.0).max(1) as usize
        };
        let count = match (specified_count(style), specified_width(style)) {
            (Some(count), Some(width)) => count.min(fitting(width)),
            (Some(count), None) => count,
            (None, Some(width)) => fitting(width),
            (None, None) => 1,
        };
        let count = count.min(MAX_COLUMNS);
        let inline_size = ((available + gap) / count as i32 - gap).max(Au::zero());
        Self {
            count,
            inline_size,
            gap,
        }
    }

    fn inline_start(&self, column: usize) -> Au {
        (self.inline_size + self.gap) * column as i32
    }
}

fn specified_count(style: &ComputedValues) -> Option<usize> {
    match style.get_column().column_count {
        ColumnCount::Integer(count) => Some(count.0.max(1) as usize),
        ColumnCount::Auto => None,
    }
}

fn specified_width(style: &ComputedValues) -> Option<Au> {
    match style.get_column().column_width {
        GenericLengthPercentageOrAuto::LengthPercentage(ref width) => Some(Au::from(width.0)),
        GenericLengthPercentageOrAuto::Auto => None,
    }
}

fn column_gap(style: &ComputedValues, available: Au) -> Au {
    match style.get_position().column_gap {
        GenericLengthPercentageOrNormal::LengthPercentage(ref gap) => {
            gap.0.to_used_value(available).max(Au::zero())
        },
        // > For multicol containers the used value of `normal` is 1em.
        GenericLengthPercentageOrNormal::Normal => {
            Au::from(style.get_font().font_size.computed_size())
        },
    }
}

/// Get the intrinsic sizes of a multi-column container from those of its contents.
pub(super) fn inline_content_sizes(style: &ComputedValues, contents: ContentSizes) -> ContentSizes {
    let mut sizes = contents;
    if let Some(width) = specified_width(style) {
        sizes.min_content = sizes.min_content.min(width);
        sizes.max_content = sizes.max_content.max(width);
    }
    if let Some(count) = specified_count(style) {
        let count = count.min(MAX_COLUMNS) as i32;
        let gaps = column_gap(style, Au::zero()) * (count - 1);
        // With a column width, a narrow container gets fewer columns.
        if specified_width(style).is_none() {
            sizes.min_content = sizes.min_content * count + gaps;
        }
        sizes.max_content = sizes.max_content * count + gaps;
    }
    sizes
}

/// The part of the flow that a column shows.
#[derive(Clone, Debug)]
struct Column {
    range: Range<Au>,
    /// Where the next column starts. The margins between two columns are not in any of them.
    next_start: Au,
}

/// The fragments of boxes that were split, by the address of their original fragment.
#[derive(Default)]
struct SplitFragments(FxHashMap<*const BoxFragment, Vec<Fragment>>);

/// Where the flow can be broken. All positions are relative to its start.
#[derive(Default)]
struct BreakOpportunities {
    /// Ranges without any break opportunity inside.
    unbreakable: Vec<Range<Au>>,
    /// Like [`Self::unbreakable`], but this also has the ranges where breaks should be avoided.
    avoided: Vec<Range<Au>>,
    /// The margins between siblings, which are truncated by a break.
    margins: Vec<Range<Au>>,
    /// The positions of forced breaks. Each range ends where the next column starts.
    forced: Vec<Range<Au>>,
    /// Boxes without contents, which can be broken everywhere.
    sliceable: Vec<Range<Au>>,
    /// The last lines of blocks that should stay together, and the last position where a column
    /// may start so that some lines of the block are still left in it.
    last_lines: Vec<(Au, Range<Au>)>,
    /// The end of the flow.
    end: Au,
    /// The number of lines, unbreakable boxes and boxes without contents that were found so far.
    leaf_count: usize,
    last_leaf_start: Au,
    /// The smallest start of the leaves since this was reset.
    first_leaf_start: Option<Au>,
    /// The start of a range without breaks that ends after the next leaf.
    avoided_since: Option<Au>,
}

impl BreakOpportunities {
    /// The end of the flow includes `end_margin`, which is not needed if there is no space for it.
    fn new(
        children: &[FragmentAndLogicalRect],
        writing_mode: WritingMode,
        end: Au,
        end_margin: Au,
    ) -> Self {
        let mut this = Self {
            end,
            ..Default::default()
        };
        this.add_children(
            children
                .iter()
                .map(|child| (&child.fragment, child.logical_rect)),
            Au::zero(),
            writing_mode,
            true, /* is_block_flow */
        );
        if end_margin > Au::zero() {
            this.margins.push(end - end_margin..end);
        }
        if let Some(end) = this.unbreakable.iter().map(|range| range.end).max() {
            this.end.max_assign(end);
        }
        this.avoided.extend_from_slice(&this.unbreakable);
        merge_overlapping(&mut this.unbreakable);
        merge_overlapping(&mut this.avoided);
        this.margins.sort_by_key(|range| range.start);
        this.forced.sort_by_key(|range| range.start);
        this.sliceable.sort_by_key(|range| range.start);
        this.last_lines.sort_by_key(|(_, range)| range.start);
        this
    }

    fn add_children<'a>(
        &mut self,
        children: impl Iterator<Item = (&'a Fragment, LogicalRect<Au>)>,
        block_start: Au,
        writing_mode: WritingMode,
        is_block_flow: bool,
    ) {
        let mut lines: Vec<Range<Au>> = Vec::new();
        let mut previous: Option<(Au, ServoArc<ComputedValues>)> = None;
        for (fragment, rect) in children {
            let start = block_start + rect.start_corner.block;
            match fragment {
                Fragment::Positioning(line) if line.is_line_box() => {
                    let mut range = start..start + rect.size.block;
                    for child in &line.children {
                        if let Fragment::Float(float) = child {
                            let float_rect = LogicalRect::from_physical(
                                float.margin_rect(),
                                writing_mode,
                                rect.size,
                            );
                            range.end.max_assign(start + float_rect.max_block_position());
                        }
                    }
                    if !range.is_empty() {
                        lines.push(range.clone());
                        self.add_unbreakable(range);
                    }
                },
                Fragment::Positioning(wrapper) => self.add_children(
                    logical_children(&wrapper.children, writing_mode, rect.size),
                    start,
                    writing_mode,
                    is_block_flow,
                ),
                Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                    let style = box_fragment.style().clone();
                    if style.get_box().position.is_absolutely_positioned() {
                        continue;
                    }
                    let start = start - relative_block_offset(&style, writing_mode);
                    let range = border_range(box_fragment, start, &rect, writing_mode);
                    let is_sibling = is_block_flow && matches!(fragment, Fragment::Box(_));
                    if is_sibling && let Some((previous_end, previous_style)) = &previous {
                        self.add_sibling(
                            *previous_end,
                            previous_style,
                            &range,
                            box_fragment,
                            &style,
                        );
                    }
                    if is_breakable(box_fragment, &style) {
                        let mode = style.writing_mode;
                        let leaves = self.leaf_count;
                        let previous_leaf_start = self.first_leaf_start.take();
                        self.add_children(
                            logical_children(&box_fragment.children, mode, rect.size),
                            start,
                            mode,
                            matches!(
                                style.get_box().display.inside(),
                                DisplayInside::Flow |
                                    DisplayInside::FlowRoot |
                                    DisplayInside::TableCell
                            ),
                        );
                        if let Some(first_leaf_start) = self.first_leaf_start {
                            // There is no break opportunity before the first child.
                            if first_leaf_start > range.start {
                                self.avoided.push(range.start..first_leaf_start + Au(1));
                            }
                        }
                        // Other browsers avoid to leave only the padding of a cell for the next
                        // column.
                        if style.get_box().display.inside() == DisplayInside::TableCell &&
                            self.leaf_count > leaves &&
                            let Some(last) = self.unbreakable.last() &&
                            last.end < range.end
                        {
                            let start = last.end - Au(1);
                            self.avoided.push(start..range.end);
                        }
                        self.first_leaf_start = previous_leaf_start
                            .into_iter()
                            .chain(self.first_leaf_start)
                            .min();
                        if matches!(
                            style.get_box().display.inside(),
                            DisplayInside::Flex |
                                DisplayInside::Table |
                                DisplayInside::TableRowGroup |
                                DisplayInside::TableHeaderGroup |
                                DisplayInside::TableFooterGroup
                        ) {
                            self.add_gaps(box_fragment, start, rect.size);
                        }
                        if self.leaf_count == leaves && !range.is_empty() {
                            self.add_sliceable(range.clone());
                        }
                        if matches!(
                            style.get_box().break_inside,
                            BreakWithin::Avoid | BreakWithin::AvoidColumn
                        ) {
                            self.avoided.push(range.clone());
                        }
                    } else if !range.is_empty() {
                        self.add_unbreakable(range.clone());
                    }
                    if is_sibling {
                        previous = Some((range.end, style));
                    }
                },
                Fragment::Image(_) | Fragment::IFrame(_) | Fragment::Text(_) => {
                    self.add_unbreakable(start..start + rect.size.block);
                },
                Fragment::LayoutRoot(_) | Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => {},
            }
        }

        if let Some(first) = lines.first() {
            let end = lines[ORPHANS.min(lines.len()) - 1].end;
            self.avoided.push(first.start..end);
        }
        if lines.len() >= ORPHANS + WIDOWS {
            let index = lines.len() - WIDOWS;
            self.last_lines.push((
                lines[index - ORPHANS].start,
                lines[index].start..lines[lines.len() - 1].end,
            ));
        }
    }

    /// Breaks truncate the space between the rows of tables and between flex lines as well.
    fn add_gaps(&mut self, parent: &BoxFragment, block_start: Au, size: LogicalVec2<Au>) {
        let writing_mode = parent.style().writing_mode;
        let mut ranges: Vec<Range<Au>> = logical_children(&parent.children, writing_mode, size)
            .filter_map(|(child, rect)| match child {
                Fragment::Box(child)
                    if !child
                        .style()
                        .get_box()
                        .position
                        .is_absolutely_positioned() =>
                {
                    let start = block_start + rect.start_corner.block;
                    Some(border_range(child, start, &rect, writing_mode))
                },
                _ => None,
            })
            .collect();
        merge_overlapping(&mut ranges);
        for pair in ranges.windows(2) {
            if pair[0].end < pair[1].start {
                self.margins.push(pair[0].end..pair[1].start);
            }
        }
    }

    fn add_unbreakable(&mut self, range: Range<Au>) {
        self.unbreakable.push(range.clone());
        self.add_leaf(range);
    }

    /// Add a box without any contents. It can be broken everywhere, except that it doesn't
    /// start with a part that is too small to be visible.
    fn add_sliceable(&mut self, range: Range<Au>) {
        self.unbreakable
            .push(range.start..range.end.min(range.start + Au::from_px(1)));
        self.sliceable.push(range.clone());
        self.add_leaf(range);
    }

    fn add_leaf(&mut self, range: Range<Au>) {
        if let Some(start) = self.avoided_since.take() {
            self.avoided.push(start..range.end.max(start));
        }
        self.leaf_count += 1;
        self.last_leaf_start = range.start;
        self.first_leaf_start = Some(
            self.first_leaf_start
                .map_or(range.start, |start| start.min(range.start)),
        );
    }

    /// Handle the class A break opportunity between two siblings.
    fn add_sibling(
        &mut self,
        previous_end: Au,
        previous_style: &ComputedValues,
        range: &Range<Au>,
        fragment: &BoxFragment,
        style: &ComputedValues,
    ) {
        let before = break_before(fragment, style);
        let after = previous_style.get_box().break_after;
        let is_forced = |value| matches!(value, BreakBetween::Always | BreakBetween::Column);
        let is_avoided = |value| matches!(value, BreakBetween::Avoid | BreakBetween::AvoidColumn);
        if is_forced(before) || is_forced(after) {
            // > When a forced break occurs there, adjoining margins before the break are
            // > truncated, but margins after the break are preserved.
            let margin = LogicalSides::from_physical(&fragment.margin(), style.writing_mode)
                .block_start
                .clamp(Au::zero(), (range.start - previous_end).max(Au::zero()));
            self.forced.push(previous_end..range.start - margin);
            return;
        }
        if range.start > previous_end {
            self.margins.push(previous_end..range.start);
        }
        if is_avoided(before) || is_avoided(after) {
            self.avoided_since.get_or_insert(self.last_leaf_start);
        }
    }

    /// Find the last position up to `limit` where the flow can be broken.
    fn last_break_before(ranges: &[Range<Au>], limit: Au) -> Au {
        containing_range(ranges, limit).map_or(limit, |range| range.start)
    }

    /// Get the column that starts at the given position, and how much larger it would have to be
    /// for more contents to fit, if it doesn't reach the end.
    fn column(&self, start: Au, block_size: Au, count: usize) -> (Column, Option<Au>) {
        let limit = start + block_size;
        let forced = self
            .forced
            .iter()
            .find(|range| range.end > start && range.start >= start);
        if let Some(forced) = forced.filter(|range| range.start <= limit) {
            let column = Column {
                range: start..forced.start,
                next_start: forced.end,
            };
            return (column, None);
        }
        if limit >= self.end {
            let column = Column {
                range: start..self.end,
                next_start: self.end,
            };
            return (column, None);
        }

        let mut position = Self::last_break_before(&self.avoided, limit);
        let index = self
            .last_lines
            .partition_point(|(_, range)| range.end <= position);
        let last_lines = self
            .last_lines
            .get(index)
            .filter(|(last_start, range)| start <= *last_start && range.start < position)
            .map(|(_, range)| range);
        if let Some(range) = last_lines {
            position = range.start;
        }
        let mut is_violating = false;
        if position <= start {
            position = Self::last_break_before(&self.unbreakable, limit);
            is_violating = true;
        }
        if position <= start {
            // The next contents are taller than the column and overflow it.
            position = containing_range(&self.unbreakable, limit)
                .map_or(limit, |range| range.end)
                .min(self.end);
        }

        let next_end = if is_violating {
            containing_range(&self.avoided, limit).map(|range| range.end)
        } else {
            let index = self.avoided.partition_point(|range| range.end <= position);
            self.avoided.get(index).map(|range| range.end)
        };
        let mut shortage = next_end.unwrap_or(self.end).min(self.end) - limit;
        if containing_range(&self.sliceable, limit).is_some() {
            shortage.min_assign((self.end - limit) / count as i32);
        }

        let index = self.margins.partition_point(|range| range.end < position);
        let margin = self
            .margins
            .get(index)
            .filter(|range| range.start > start && range.start <= position);
        let column = match margin {
            Some(margin) => Column {
                range: start..margin.start,
                next_start: margin.end,
            },
            None => Column {
                range: start..position,
                next_start: position,
            },
        };
        (column, Some(shortage.max(Au(1))))
    }

    /// Get all columns of the given size, and by how much they have to grow at least for any
    /// of them to contain more.
    fn columns(&self, block_size: Au, max_columns: usize) -> (Vec<Column>, Au) {
        let mut columns = Vec::new();
        let mut min_shortage = Au(i32::MAX);
        let mut start = Au::zero();
        loop {
            let (mut column, shortage) = self.column(start, block_size, max_columns);
            if let Some(shortage) = shortage {
                min_shortage.min_assign(shortage);
            }
            start = column.next_start;
            let is_last = start >= self.end;
            if !is_last && columns.len() + 1 >= max_columns {
                column.range.end = self.end;
                column.next_start = self.end;
            }
            columns.push(column);
            if is_last || columns.len() >= max_columns {
                return (columns, min_shortage);
            }
        }
    }

    /// Find the smallest block size with which the contents fit into the given number of columns.
    /// <https://drafts.csswg.org/css-multicol/#cf>
    fn balanced_block_size(&self, count: usize, maximum: Option<Au>) -> Au {
        let forced_columns = self.forced.iter().filter(|range| range.end > Au::zero());
        let count = count.max(forced_columns.count() + 1);
        let tallest = self
            .avoided
            .iter()
            .map(|range| range.end - range.start)
            .max()
            .unwrap_or_default();
        let average = Au((self.end.0.max(0) + count as i32 - 1) / count as i32);
        let mut block_size = average.max(tallest);
        loop {
            if let Some(maximum) = maximum &&
                block_size >= maximum
            {
                return maximum;
            }
            if block_size >= self.end {
                return self.end;
            }
            let (columns, shortage) = self.columns(block_size, count + 1);
            if columns.len() <= count {
                return block_size;
            }
            block_size += shortage;
        }
    }
}

trait AuExt {
    fn max_assign(&mut self, other: Au);
    fn min_assign(&mut self, other: Au);
}

impl AuExt for Au {
    fn max_assign(&mut self, other: Au) {
        *self = (*self).max(other);
    }

    fn min_assign(&mut self, other: Au) {
        *self = (*self).min(other);
    }
}

/// Sort the ranges and join those that overlap, but not those that only touch each other.
fn merge_overlapping(ranges: &mut Vec<Range<Au>>) {
    ranges.retain(|range| range.start < range.end);
    ranges.sort_by_key(|range| range.start);
    ranges.dedup_by(|next, previous| {
        let overlaps = next.start < previous.end;
        if overlaps {
            previous.end.max_assign(next.end);
        }
        overlaps
    });
}

/// Get the range that has the position strictly inside.
fn containing_range(ranges: &[Range<Au>], position: Au) -> Option<&Range<Au>> {
    let index = ranges.partition_point(|range| range.end <= position);
    ranges.get(index).filter(|range| range.start < position)
}

fn logical_children<'a>(
    children: &'a [Fragment],
    writing_mode: WritingMode,
    container_size: LogicalVec2<Au>,
) -> impl Iterator<Item = (&'a Fragment, LogicalRect<Au>)> {
    children.iter().map(move |child| {
        let rect = child.base().map_or_else(LogicalRect::zero, |base| {
            LogicalRect::from_physical(base.rect(), writing_mode, container_size)
        });
        (child, rect)
    })
}

/// The block-axis range of the border box of a fragment whose content box starts at `start`.
fn border_range(
    fragment: &BoxFragment,
    start: Au,
    content_rect: &LogicalRect<Au>,
    writing_mode: WritingMode,
) -> Range<Au> {
    let sides =
        LogicalSides::from_physical(&(fragment.padding() + fragment.border()), writing_mode);
    start - sides.block_start..start + content_rect.size.block + sides.block_end
}

/// Breaks before the first child of a box are propagated to the box.
fn break_before(fragment: &BoxFragment, style: &ComputedValues) -> BreakBetween {
    let value = style.get_box().break_before;
    if value != BreakBetween::Auto || !is_breakable(fragment, style) {
        return value;
    }
    let first_child = fragment.children.iter().find_map(|child| match child {
        Fragment::Box(child)
            if !child
                .style()
                .get_box()
                .position
                .is_absolutely_positioned() =>
        {
            Some(child)
        },
        _ => None,
    });
    first_child.map_or(value, |child| break_before(child, &child.style()))
}

/// Whether a box in the flow can continue in the next column.
fn is_breakable(fragment: &BoxFragment, style: &ComputedValues) -> bool {
    // Anonymous block boxes have the initial value of `display`.
    if matches!(style.pseudo(), Some(PseudoElement::ServoAnonymousBox)) {
        return true;
    }
    let display = style.get_box().display;
    matches!(
        display.inside(),
        DisplayInside::Flow |
            DisplayInside::FlowRoot |
            DisplayInside::Flex |
            DisplayInside::Grid |
            DisplayInside::Table |
            DisplayInside::TableRowGroup |
            DisplayInside::TableHeaderGroup |
            DisplayInside::TableFooterGroup |
            DisplayInside::TableRow |
            DisplayInside::TableCell
    ) && matches!(
        display.outside(),
        DisplayOutside::Block | DisplayOutside::InternalTable | DisplayOutside::TableCaption
    ) && !style.establishes_scroll_container(fragment.base.flags) &&
        !style.get_column().is_multicol() &&
        !fragment.is_table_grid_with_collapsed_borders() &&
        !size_containment(style).contains(Contain::SIZE) &&
        !fragment.base.flags.intersects(
            FragmentFlags::IS_REPLACED |
                FragmentFlags::IS_WIDGET |
                FragmentFlags::IS_BUTTON |
                FragmentFlags::IS_SELECT_ELEMENT |
                FragmentFlags::IS_FIELDSET |
                FragmentFlags::IS_OUTSIDE_LIST_ITEM_MARKER,
        )
}

/// How far relative positioning moved a box, which has no influence on breaks. Percentages have
/// no effect here, because the block size of the containing block is not known anymore.
fn relative_block_offset(style: &ComputedValues, writing_mode: WritingMode) -> Au {
    if style.get_box().position != Position::Relative {
        return Au::zero();
    }
    let insets = style.box_offsets(writing_mode);
    let side = |inset: LengthPercentageOrAuto| {
        inset
            .non_auto()
            .filter(|inset| !inset.has_percentage())
            .map(|inset| inset.to_used_value(Au::zero()))
    };
    let (start, end) = (side(insets.block_start), side(insets.block_end));
    start.or(end.map(|end| -end)).unwrap_or_default()
}

/// The fragment of an absolutely positioned child of its containing block.
fn absolute_fragment(child: &Fragment) -> Option<Arc<BoxFragment>> {
    match child {
        Fragment::Box(fragment) => fragment
            .style()
            .get_box()
            .position
            .is_absolutely_positioned()
            .then(|| fragment.clone()),
        Fragment::LayoutRoot(root) => match &root.fragment.borrow().fragment {
            Some(Fragment::Box(fragment)) => Some(fragment.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Distributes the fragments of a flow among columns.
struct Distributor<'a> {
    columns: &'a [Column],
    block_size: Au,
    /// The inline positions of the columns.
    inline_starts: Vec<Au>,
    split_fragments: SplitFragments,
    /// How many of the current ancestors are split containing blocks of absolutely positioned
    /// boxes.
    containing_block_count: usize,
    /// The columns of the placeholders in these, by the address of the fragment.
    placeholders: FxHashMap<*const BoxFragment, (usize, ArcRefCell<HoistedSharedFragment>)>,
}

impl Distributor<'_> {
    /// The column that shows the given position of the flow.
    fn column_at(&self, position: Au) -> usize {
        self.columns
            .partition_point(|column| column.range.end <= position)
            .min(self.columns.len() - 1)
    }

    /// The column that shows what ends at the given position of the flow.
    fn column_ending_at(&self, position: Au) -> usize {
        self.columns
            .partition_point(|column| column.range.end < position)
            .min(self.columns.len() - 1)
    }

    /// Remember in which column the absolutely positioned boxes in the fragment are painted.
    fn find_placeholders(&mut self, fragment: &Fragment, column: usize) {
        if self.containing_block_count == 0 {
            return;
        }
        match fragment {
            Fragment::AbsoluteOrFixedPositionedPlaceholder(shared) => {
                if let Some(Fragment::Box(box_fragment)) = &shared.borrow().fragment {
                    self.placeholders
                        .insert(Arc::as_ptr(box_fragment), (column, shared.clone()));
                }
            },
            Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                for child in &box_fragment.children {
                    self.find_placeholders(child, column);
                }
            },
            Fragment::Positioning(fragment) => {
                for child in &fragment.children {
                    self.find_placeholders(child, column);
                }
            },
            _ => {},
        }
    }

    /// Get the children for each column. Their rectangles do not change.
    fn distribute<'a>(
        &mut self,
        children: impl Iterator<Item = (&'a Fragment, LogicalRect<Au>)>,
        block_start: Au,
        writing_mode: WritingMode,
    ) -> Vec<Vec<FragmentAndLogicalRect>> {
        let mut result: Vec<Vec<FragmentAndLogicalRect>> = Vec::new();
        result.resize_with(self.columns.len(), Vec::new);
        let mut last_column = self.column_at(block_start);
        for (fragment, rect) in children {
            if self.containing_block_count > 0 && absolute_fragment(fragment).is_some() {
                // The containing block adds these to its parts.
                continue;
            }
            let start = block_start + rect.start_corner.block;
            let box_fragment = match fragment {
                Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => box_fragment,
                Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => {
                    // This has no position. It only determines the painting order.
                    self.find_placeholders(fragment, last_column);
                    result[last_column].push(WithLogicalRect::new(fragment.clone(), rect));
                    continue;
                },
                Fragment::Positioning(wrapper)
                    if !wrapper.is_line_box() && !wrapper.children.is_empty() =>
                {
                    let style = wrapper.style.borrow().clone();
                    let children = self.distribute(
                        logical_children(&wrapper.children, writing_mode, rect.size),
                        start,
                        writing_mode,
                    );
                    for (column, children) in children.into_iter().enumerate() {
                        if !children.is_empty() {
                            let part = PositioningFragment::new_anonymous_with_writing_mode_override(
                                style.clone(),
                                rect.size,
                                FragmentChildren(children),
                                false, /* is_line_box */
                                writing_mode,
                            );
                            result[column].push(WithLogicalRect::new(
                                Fragment::Positioning(part),
                                rect,
                            ));
                        }
                    }
                    continue;
                },
                _ => {
                    last_column = self.column_at(start);
                    self.find_placeholders(fragment, last_column);
                    result[last_column].push(WithLogicalRect::new(fragment.clone(), rect));
                    continue;
                },
            };

            let style = box_fragment.style().clone();
            let relative_offset = relative_block_offset(&style, writing_mode);
            let start = start - relative_offset;
            let border_range = border_range(box_fragment, start, &rect, writing_mode);
            let first = self.column_at(border_range.start);
            let last = self.column_ending_at(border_range.end).max(first);
            last_column = first;
            if first == last ||
                style.get_box().position.is_absolutely_positioned() ||
                !is_breakable(box_fragment, &style)
            {
                if !style.get_box().position.is_absolutely_positioned() {
                    self.find_placeholders(fragment, first);
                }
                result[first].push(WithLogicalRect::new(fragment.clone(), rect));
                continue;
            }

            let mode = style.writing_mode;
            let is_containing_block = style
                .establishes_containing_block_for_absolute_descendants(box_fragment.base.flags);
            self.containing_block_count += is_containing_block as usize;
            let mut children = self.distribute(
                logical_children(&box_fragment.children, mode, rect.size),
                start,
                mode,
            );
            self.containing_block_count -= is_containing_block as usize;
            // Absolutely positioned boxes are painted relative to the part of their containing
            // block that has their placeholder.
            let mut absolutes: Vec<_> = logical_children(&box_fragment.children, mode, rect.size)
                .filter(|_| is_containing_block)
                .filter_map(|(child, rect)| {
                    let address = Arc::as_ptr(&absolute_fragment(child)?);
                    let (column, shared) = self.placeholders.remove(&address)?;
                    shared.borrow_mut().moved_to_column = true;
                    Some((child, rect, column))
                })
                .collect();
            let padding = LogicalSides::from_physical(&box_fragment.padding(), mode);
            let border = LogicalSides::from_physical(&box_fragment.border(), mode);
            let margin = LogicalSides::from_physical(&box_fragment.margin(), mode);
            let content_end = start + rect.size.block;
            let mut parts = Vec::with_capacity(last - first + 1);
            for column in first..=last {
                let visible = self.columns[column].range.clone();
                let length_in_column = |range: Range<Au>| {
                    (range.end.min(visible.end) - range.start.max(visible.start)).max(Au::zero())
                };
                let padding_start =
                    length_in_column(start - padding.block_start..start);
                let border_start =
                    length_in_column(border_range.start..start - padding.block_start);
                let padding_end =
                    length_in_column(content_end..content_end + padding.block_end);
                let border_end =
                    length_in_column(content_end + padding.block_end..border_range.end);
                let part_start = border_range.start.max(visible.start);
                let part_end = if column == last {
                    border_range.end
                } else {
                    // A box that continues in the next column fills this one.
                    visible.end.max(visible.start + self.block_size)
                };
                let content_block_start = part_start + border_start + padding_start;
                let content_size = LogicalVec2 {
                    inline: rect.size.inline,
                    block: (part_end - content_block_start - padding_end - border_end)
                        .max(Au::zero()),
                };

                let contents = PositioningFragment::new_anonymous(
                    style.clone(),
                    rect.size,
                    FragmentChildren(std::mem::take(&mut children[column])),
                    false, /* is_line_box */
                );
                let contents_rect = LogicalRect {
                    start_corner: LogicalVec2 {
                        inline: Au::zero(),
                        block: start - content_block_start,
                    },
                    size: rect.size,
                };
                let mut children_of_part = vec![WithLogicalRect::new(
                    Fragment::Positioning(contents),
                    contents_rect,
                )];
                for (child, mut rect, _) in
                    absolutes.extract_if(.., |(_, _, placeholder)| *placeholder == column)
                {
                    // Move it to the column of its position.
                    let position = start + rect.start_corner.block;
                    let target = self.column_at(position).clamp(first, last);
                    rect.start_corner = LogicalVec2 {
                        inline: rect.start_corner.inline + self.inline_starts[target] -
                            self.inline_starts[column],
                        block: position - self.columns[target].range.start -
                            content_block_start +
                            visible.start,
                    };
                    children_of_part.push(WithLogicalRect::new(child.clone(), rect));
                }
                let sides_of_part = |sides: &LogicalSides<Au>, block_start, block_end| {
                    LogicalSides {
                        block_start,
                        block_end,
                        ..sides.clone()
                    }
                    .to_physical(mode)
                };
                let at_edge = |is_edge, size| if is_edge { size } else { Au::zero() };
                let part = Arc::new(box_fragment.part(
                    FragmentChildren(children_of_part),
                    content_size,
                    sides_of_part(&padding, padding_start, padding_end),
                    sides_of_part(&border, border_start, border_end),
                    sides_of_part(
                        &margin,
                        at_edge(column == first, margin.block_start),
                        at_edge(column == last, margin.block_end),
                    ),
                    LogicalSides {
                        block_start: part_start - border_range.start,
                        block_end: (border_range.end - part_end).max(Au::zero()),
                        ..LogicalSides::zero()
                    }
                    .to_physical(mode),
                ));
                let part = if matches!(fragment, Fragment::Float(_)) {
                    Fragment::Float(part)
                } else {
                    Fragment::Box(part)
                };
                parts.push(part.clone());
                result[column].push(WithLogicalRect::new(
                    part,
                    LogicalRect {
                        start_corner: LogicalVec2 {
                            inline: rect.start_corner.inline,
                            block: content_block_start + relative_offset - block_start,
                        },
                        size: content_size,
                    },
                ));
            }
            self.split_fragments
                .0
                .insert(Arc::as_ptr(box_fragment), parts);
        }
        result
    }
}

/// Let the boxes that were split know their new fragments.
impl SplitFragments {
    /// Returns whether the box with the given base was split. Otherwise, its contents were not.
    fn update_base(&self, base: &LayoutBoxBase) -> bool {
        let parts = match base.fragments().first() {
            Some(Fragment::Box(fragment) | Fragment::Float(fragment)) => {
                self.0.get(&Arc::as_ptr(fragment)).cloned()
            },
            _ => None,
        };
        let Some(parts) = parts else {
            return false;
        };
        base.set_fragments_of_split_box(parts);
        true
    }

    fn update_block_container(&self, container: &BlockContainer) {
        if let BlockContainer::BlockLevelBoxes(boxes) = container {
            for block_level_box in boxes {
                self.update_block_level_box(&block_level_box.borrow());
            }
        }
    }

    fn update_block_level_box(&self, block_level_box: &BlockLevelBox) {
        match block_level_box {
            BlockLevelBox::SameFormattingContextBlock(block) => {
                if self.update_base(&block.base) {
                    self.update_block_container(&block.contents);
                }
            },
            BlockLevelBox::Independent(context) => self.update_independent(context),
            BlockLevelBox::OutOfFlowFloatBox(float) => self.update_independent(&float.contents),
            BlockLevelBox::OutOfFlowAbsolutelyPositionedBox(_) |
            BlockLevelBox::OutsideMarker(_) => {},
        }
    }

    fn update_independent(&self, context: &IndependentFormattingContext) {
        if self.update_base(&context.base) {
            context.for_each_in_flow_child(&mut |child| match child {
                InFlowChild::BlockContainer(container) => self.update_block_container(container),
                InFlowChild::Independent(context) => self.update_independent(context),
                InFlowChild::TableTrack(base) => {
                    self.update_base(base);
                },
            });
        }
    }
}

fn spans_all_columns(block_level_box: &ArcRefCell<BlockLevelBox>) -> bool {
    match &*block_level_box.borrow() {
        BlockLevelBox::Independent(independent) => {
            independent.style().get_column().column_span == ColumnSpan::All
        },
        _ => false,
    }
}

impl BlockFormattingContext {
    /// <https://drafts.csswg.org/css-multicol/#the-multi-column-model>
    pub(super) fn layout_multicol(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        base: &LayoutBoxBase,
    ) -> IndependentFormattingContextLayoutResult {
        let mut layout = MulticolLayout {
            layout_context,
            positioning_context,
            containing_block,
            contains_floats: self.contains_floats,
            base,
            sizes: ColumnSizes::new(&base.style, containing_block.inline_size()),
            fragments: Vec::new(),
            block_offset: Au::zero(),
            baselines: Baselines::default(),
            rules: Vec::new(),
            text_box_trim: containing_block.text_box_trim(),
        };
        match &self.contents {
            BlockContainer::BlockLevelBoxes(boxes) => {
                let mut parts = boxes
                    .chunk_by(|a, b| spans_all_columns(a) == spans_all_columns(b))
                    .peekable();
                let trim = containing_block.text_box_trim();
                let mut is_first = true;
                while let Some(boxes) = parts.next() {
                    layout.text_box_trim = TextBoxTrimSides {
                        start: trim.start && is_first,
                        end: trim.end && parts.peek().is_none(),
                        ..trim
                    };
                    is_first = false;
                    if spans_all_columns(&boxes[0]) {
                        layout.layout_spanners(boxes);
                    } else {
                        layout.layout_columns(ColumnContents::Boxes(boxes));
                    }
                }
            },
            contents => layout.layout_columns(ColumnContents::Container(contents)),
        }
        base.set_contents_laid_out();

        IndependentFormattingContextLayoutResult {
            fragments: FragmentChildren(layout.fragments),
            content_block_size: layout.block_offset,
            content_inline_size_for_table: None,
            baselines: layout.baselines,
            // The block size of the container limits that of the columns.
            depends_on_block_constraints: true,
            specific_layout_info: (!layout.rules.is_empty())
                .then(|| SpecificLayoutInfo::ColumnRules(layout.rules.into())),
            collapsible_margins_in_children: CollapsedBlockMargins::zero(),
        }
    }
}

enum ColumnContents<'a> {
    Boxes(&'a [ArcRefCell<BlockLevelBox>]),
    Container(&'a BlockContainer),
}

struct MulticolLayout<'a, 'b> {
    layout_context: &'a LayoutContext<'b>,
    positioning_context: &'a mut PositioningContext,
    containing_block: &'a ContainingBlock<'a>,
    contains_floats: bool,
    base: &'a LayoutBoxBase,
    sizes: ColumnSizes,
    fragments: Vec<FragmentAndLogicalRect>,
    block_offset: Au,
    baselines: Baselines,
    /// The centers of the gaps between columns, as rectangles without inline size.
    rules: Vec<LogicalRect<Au>>,
    /// On which sides to trim the part that is laid out next.
    text_box_trim: TextBoxTrimSides,
}

impl MulticolLayout<'_, '_> {
    fn layout_flow(
        &mut self,
        contents: &ColumnContents,
        containing_block: &ContainingBlock,
    ) -> (IndependentFormattingContextLayoutResult, Au, Au) {
        let containing_block = &containing_block.with_text_box_trim(self.text_box_trim);
        let mut sequential_layout_state = self
            .contains_floats
            .then(|| SequentialLayoutState::new(containing_block.inline_size()));
        let result = match contents {
            ColumnContents::Boxes(boxes) => layout_block_level_children(
                self.layout_context,
                self.positioning_context,
                boxes,
                containing_block,
                sequential_layout_state.as_mut(),
                CollapsibleWithParentStartMargin(false),
                LogicalSides1D::new(false, false),
            ),
            ColumnContents::Container(container) => container.layout(
                self.layout_context,
                self.positioning_context,
                containing_block,
                sequential_layout_state.as_mut(),
                CollapsibleWithParentStartMargin(false),
                LogicalSides1D::new(false, false),
                !self.base.contents_changed(),
            ),
        };
        let clearance = sequential_layout_state
            .and_then(|state| state.calculate_clearance(Clear::Both, &CollapsedMargin::zero()));
        let end_margin = result.collapsible_margins_in_children.end.solve();
        let clearance = clearance.unwrap_or_default();
        let block_size = result.content_block_size + end_margin + clearance;
        let end_margin = if clearance.is_zero() {
            end_margin
        } else {
            Au::zero()
        };
        (result, block_size, end_margin)
    }

    fn add_baselines(&mut self, first: Option<Au>, last: Option<Au>) {
        self.baselines.first = self.baselines.first.or(first);
        self.baselines.last = last.or(self.baselines.last);
    }

    fn layout_spanners(&mut self, boxes: &[ArcRefCell<BlockLevelBox>]) {
        let previous_length = self.positioning_context.len();
        let containing_block = self.containing_block;
        let (result, block_size, _) =
            self.layout_flow(&ColumnContents::Boxes(boxes), containing_block);
        let rect = LogicalRect {
            start_corner: LogicalVec2 {
                inline: Au::zero(),
                block: self.block_offset,
            },
            size: LogicalVec2 {
                inline: containing_block.inline_size(),
                block: block_size,
            },
        };
        self.positioning_context
            .adjust_static_position_of_hoisted_fragments(
                &rect,
                containing_block.style.writing_mode,
                previous_length,
            );
        let baselines = result.baselines.offset(self.block_offset);
        self.add_baselines(baselines.first, baselines.last);
        self.add_part(result.fragments.0, rect, None);
        self.block_offset += block_size;
    }

    /// Add children whose rectangles are relative to `rect`. When only a part of these is visible,
    /// `visible` is the rectangle of the column.
    fn add_part(
        &mut self,
        children: Vec<FragmentAndLogicalRect>,
        mut rect: LogicalRect<Au>,
        visible: Option<LogicalRect<Au>>,
    ) {
        if children.is_empty() {
            return;
        }
        let anonymous = |children, size| {
            PositioningFragment::new_anonymous(
                self.base.style.clone(),
                size,
                FragmentChildren(children),
                false, /* is_line_box */
            )
        };
        let mut fragment = anonymous(children, rect.size);
        if let Some(visible) = visible {
            rect.start_corner = rect.start_corner - visible.start_corner;
            let child = WithLogicalRect::new(Fragment::Positioning(fragment), rect);
            fragment = anonymous(vec![child], visible.size);
            rect = visible;
        }
        self.fragments
            .push(WithLogicalRect::new(Fragment::Positioning(fragment), rect));
    }

    fn layout_columns(&mut self, contents: ColumnContents) {
        let writing_mode = self.containing_block.style.writing_mode;
        let previous_length = self.positioning_context.len();
        let constraint = if self.containing_block.size.has_quirky_block_size.0 {
            SizeConstraint::default()
        } else {
            self.containing_block.maybe_quirky_block_size()
        };
        // > Percentages on the block size of the contents are resolved against the container.
        let containing_block = ContainingBlock {
            size: self
                .containing_block
                .size
                .with_inline_size(self.sizes.inline_size),
            style: self.containing_block.style,
        };
        let (result, flow_block_size, end_margin) = self.layout_flow(&contents, &containing_block);

        let opportunities =
            BreakOpportunities::new(
                &result.fragments.0,
                writing_mode,
                flow_block_size,
                end_margin,
            );
        let maximum = match constraint {
            SizeConstraint::Definite(size) | SizeConstraint::MinMax(_, Some(size)) => {
                // There is always some progress, even in a container without any block size.
                Some((size - self.block_offset).max(Au::from_px(1)))
            },
            SizeConstraint::MinMax(_, None) => None,
        };
        let block_size = match maximum {
            Some(maximum)
                if constraint.is_definite() &&
                    self.base.style.get_column().column_fill == ColumnFill::Auto =>
            {
                maximum
            },
            _ => opportunities.balanced_block_size(self.sizes.count, maximum),
        };
        let (columns, _) = opportunities.columns(block_size, MAX_COLUMNS);

        let flow_size = LogicalVec2 {
            inline: self.sizes.inline_size,
            block: flow_block_size,
        };
        let rect_of_column = |this: &Self, index: usize| LogicalRect {
            start_corner: LogicalVec2 {
                inline: this.sizes.inline_start(index),
                block: this.block_offset - columns[index].range.start,
            },
            size: flow_size,
        };

        let mut distributor = Distributor {
            columns: &columns,
            block_size,
            inline_starts: (0..columns.len())
                .map(|index| self.sizes.inline_start(index))
                .collect(),
            split_fragments: Default::default(),
            containing_block_count: 0,
            placeholders: Default::default(),
        };
        for index in previous_length.indices_until(self.positioning_context.len()) {
            let position = self
                .positioning_context
                .static_block_position(index, writing_mode);
            let rect = rect_of_column(self, distributor.column_at(position));
            self.positioning_context
                .adjust_static_position_of_hoisted_fragment(index, &rect, writing_mode);
        }
        let in_column = |this: &Self, baseline: Au, index: usize| {
            baseline + rect_of_column(this, index).start_corner.block
        };
        let first_baseline = result
            .baselines
            .first
            .map(|baseline| in_column(self, baseline, distributor.column_at(baseline)));
        let last_baseline = result
            .baselines
            .last
            .map(|baseline| in_column(self, baseline, distributor.column_at(baseline)));
        self.add_baselines(first_baseline, last_baseline);

        let visible_rect = |this: &Self, index: usize| {
            Some(LogicalRect {
                start_corner: LogicalVec2 {
                    inline: this.sizes.inline_start(index),
                    block: this.block_offset,
                },
                size: LogicalVec2 {
                    inline: this.sizes.inline_size,
                    block: block_size,
                },
            })
        };
        if columns.len() == 1 {
            let (rect, visible) = (rect_of_column(self, 0), visible_rect(self, 0));
            self.add_part(result.fragments.0, rect, visible);
        } else {
            let children = distributor.distribute(
                result
                    .fragments
                    .0
                    .iter()
                    .map(|child| (&child.fragment, child.logical_rect)),
                Au::zero(),
                writing_mode,
            );
            for (index, children) in children.into_iter().enumerate() {
                let (rect, visible) = (rect_of_column(self, index), visible_rect(self, index));
                self.add_part(children, rect, visible);
            }
            if !distributor.split_fragments.0.is_empty() {
                match contents {
                    ColumnContents::Boxes(boxes) => {
                        for block_level_box in boxes {
                            distributor
                                .split_fragments
                                .update_block_level_box(&block_level_box.borrow());
                        }
                    },
                    ColumnContents::Container(container) => distributor
                        .split_fragments
                        .update_block_container(container),
                }
            }
            for index in 1..columns.len() {
                self.rules.push(LogicalRect {
                    start_corner: LogicalVec2 {
                        inline: self.sizes.inline_start(index) - self.sizes.gap / 2,
                        block: self.block_offset,
                    },
                    size: LogicalVec2 {
                        inline: Au::zero(),
                        block: block_size,
                    },
                });
            }
        }
        self.block_offset += if opportunities.end.is_zero() {
            Au::zero()
        } else {
            block_size
        };
    }
}
