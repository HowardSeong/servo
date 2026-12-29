/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Expose subgrid descendants to the parent track sizing algorithm. They
//! participate in measurement only. Their actual layout stays in the subgrid.
use style::Atom;
use style::properties::ComputedValues;
use style::values::generics::grid::GenericGridTemplateComponent;
use style::values::generics::length::GenericLengthPercentageOrNormal;
use style::values::specified::align::AlignFlags;
use taffy::{CoreStyle, GridContainerStyle, Rect};

use super::{TaffyContainer, TaffyItemBox, TaffyItemBoxInner, TaffyStyloStyle};
use crate::cell::ArcRefCell;

pub(crate) struct Contribution {
    pub owner: usize,
    pub baseline_alignment: AlignFlags,
    pub node: ArcRefCell<TaffyItemBox>,
    pub column: std::ops::Range<i16>,
    pub row: std::ops::Range<i16>,
    pub columns_shared: bool,
    pub rows_shared: bool,
    pub constrained_standalone: bool,
    pub intrinsic_column: bool,
    pub edge: bool,
    /// Half of the effective gutter difference from the root measuring grid.
    pub half_gap: taffy::Size<f32>,
    pub margin: Rect<taffy::LengthPercentageAuto>,
}

// The parent grid measures a projected descendant, but auto alignment
// still resolves against its immediate grid, in that grid's writing mode.
pub(super) fn baseline_alignment(container: &ComputedValues, child: &ComputedValues) -> AlignFlags {
    let parent = container.get_position();
    let item = child.get_position();
    let (alignment, default) =
        if container.writing_mode.is_vertical() != child.writing_mode.is_vertical() {
            (
                item.justify_self.0.value(),
                parent.justify_items.computed.0.0.value(),
            )
        } else {
            (item.align_self.0.value(), parent.align_items.0.value())
        };
    if alignment == AlignFlags::AUTO {
        default
    } else {
        alignment
    }
}

fn absolute(value: taffy::LengthPercentage) -> Option<f32> {
    match value.expand() {
        taffy::ExpandedLengthPercentage::Length(px) => Some(px),
        _ => None,
    }
}

// Cyclic percentage gutters contribute zero during intrinsic sizing.
fn intrinsic_gap(value: taffy::LengthPercentage) -> Option<f32> {
    match value.expand() {
        taffy::ExpandedLengthPercentage::Percent(_) => Some(0.),
        _ => absolute(value),
    }
}

fn margin(value: taffy::LengthPercentageAuto) -> Option<f32> {
    match value.expand() {
        taffy::ExpandedLengthPercentageAuto::Length(px) => Some(px),
        taffy::ExpandedLengthPercentageAuto::Auto => Some(0.),
        _ => None,
    }
}

impl TaffyContainer {
    pub(super) fn project_items(
        &self,
        owner: usize,
        wrapper: &ArcRefCell<TaffyItemBox>,
        parent_gap: taffy::Size<taffy::LengthPercentage>,
        area: &taffy::DetailedGridItemsInfo,
        local: &taffy::DetailedGridInfo<Atom>,
        ancestor: &style::properties::ComputedValues,
        inherited: Option<&Contribution>,
        output: &mut Vec<Contribution>,
    ) -> Option<()> {
        let position = self.style.get_position();
        use GenericGridTemplateComponent::Subgrid;
        let mode = self.style.writing_mode;
        // Project into the inline and block coordinates of the root grid.
        let parent_mode = ancestor.writing_mode;
        let vertical = mode.is_vertical() != parent_mode.is_vertical();
        let (horizontal, vertical_axis, h_gap, v_gap) = if vertical {
            (
                &position.grid_template_rows,
                &position.grid_template_columns,
                &position.row_gap,
                &position.column_gap,
            )
        } else {
            (
                &position.grid_template_columns,
                &position.grid_template_rows,
                &position.column_gap,
                &position.row_gap,
            )
        };
        let columns_shared =
            matches!(horizontal, Subgrid(_)) && inherited.is_none_or(|i| i.columns_shared);
        let rows_shared =
            matches!(vertical_axis, Subgrid(_)) && inherited.is_none_or(|i| i.rows_shared);
        if !(columns_shared || rows_shared) {
            return None;
        }
        let mut style = TaffyStyloStyle::new(&*self.style, self.fragment_flags);
        style.vertical_mode = parent_mode.is_vertical().then_some(parent_mode);
        // A subgrid with an automatic standalone size still needs its children's
        // intrinsic dimensions, including those of orthogonal baseline items.
        let size = style.size();
        let constrained_standalone = inherited.is_some_and(|item| item.constrained_standalone)
            || (!columns_shared && !size.width.is_auto())
            || (!rows_shared && !size.height.is_auto());
        let cols = area.column_start as i16..area.column_end as i16;
        let rows = area.row_start as i16..area.row_end as i16;
        let width = cols.len();
        let height = rows.len();
        let mut placements = local.items.iter();
        let padding = style.padding();
        let border = style.border();
        let outer = inherited.map_or_else(|| style.margin(), |item| item.margin);
        let left = absolute(padding.left)? + absolute(border.left)? + margin(outer.left)?;
        let right = absolute(padding.right)? + absolute(border.right)? + margin(outer.right)?;
        let top = absolute(padding.top)? + absolute(border.top)? + margin(outer.top)?;
        let bottom = absolute(padding.bottom)? + absolute(border.bottom)? + margin(outer.bottom)?;
        let gaps = if vertical {
            style.gap().transpose()
        } else {
            style.gap()
        };
        let dx = if !columns_shared {
            0.
        } else if matches!(h_gap, GenericLengthPercentageOrNormal::Normal) {
            inherited.map_or(0., |item| item.half_gap.width)
        } else {
            (intrinsic_gap(gaps.width)? - absolute(parent_gap.width)?) / 2.
        };
        let dy = if !rows_shared {
            0.
        } else if matches!(v_gap, GenericLengthPercentageOrNormal::Normal) {
            inherited.map_or(0., |item| item.half_gap.height)
        } else {
            (intrinsic_gap(gaps.height)? - absolute(parent_gap.height)?) / 2.
        };
        let half_gap = taffy::Size { width: dx, height: dy };
        let length = taffy::LengthPercentageAuto::length;
        let mut touched = [false; 4];
        let extra = |shared: bool, outer: bool, edge: f32, half_gap: f32| {
            if !shared {
                0.
            } else if outer {
                edge
            } else {
                half_gap
            }
        };
        for node in &self.children {
            let item = node.borrow();
            if !matches!(item.taffy_level_box, TaffyItemBoxInner::InFlowBox(_)) {
                continue;
            }
            let mut descendant = TaffyStyloStyle::new(&*item.style, self.fragment_flags);
            descendant.vertical_mode = style.vertical_mode;
            let placement = placements.next()?;
            let inline = (
                placement.column_start,
                placement.column_end,
                mode.is_bidi_ltr(),
            );
            let block = (
                placement.row_start,
                placement.row_end,
                !mode.is_vertical() || mode.is_vertical_lr(),
            );
            let (physical_x, mut physical_y) = if vertical {
                (block, inline)
            } else {
                (inline, block)
            };
            if parent_mode.is_vertical_rl() {
                physical_y.2 = !physical_y.2;
            }
            let project = |(first, last, forward): (u16, u16, bool), count: usize, shared: bool| {
                if !shared {
                    return Some((0, count));
                }
                let start = usize::from(first.checked_sub(1)?);
                let end = usize::from(last.checked_sub(1)?);
                if end > count || end <= start {
                    return None;
                }
                Some(if forward {
                    (start, end)
                } else {
                    (count - end, count - start)
                })
            };
            let (x, end_x) = project(physical_x, width, columns_shared)?;
            let (y, end_y) = project(physical_y, height, rows_shared)?;
            // Row sizing depends on line wrapping inside the subgrid's
            // content box. Preserve the standalone column insets through
            // nested projections into the root grid.
            let include_columns = columns_shared || !constrained_standalone;
            let m = descendant.margin();
            touched[0] |= x == 0;
            touched[1] |= end_x == width;
            touched[2] |= y == 0;
            touched[3] |= end_y == height;
            output.push(Contribution {
                owner,
                node: node.clone(),
                columns_shared,
                rows_shared,
                constrained_standalone,
                intrinsic_column: !vertical
                    && !columns_shared
                    && matches!(horizontal, GenericGridTemplateComponent::None)
                    && position
                        .grid_auto_columns
                        .0
                        .iter()
                        .all(|track| track.is_initial())
                    && physical_x.1 == physical_x.0 + 1,
                edge: false,
                half_gap,
                baseline_alignment: baseline_alignment(&self.style, &item.style),
                column: if columns_shared {
                    (cols.start + x as i16)..(cols.start + end_x as i16)
                } else {
                    cols.clone()
                },
                row: if rows_shared {
                    (rows.start + y as i16)..(rows.start + end_y as i16)
                } else {
                    rows.clone()
                },
                margin: Rect {
                    left: length(margin(m.left)? + extra(include_columns, x == 0, left, dx)),
                    right: length(
                        margin(m.right)? + extra(include_columns, end_x == width, right, dx),
                    ),
                    top: length(margin(m.top)? + extra(rows_shared, y == 0, top, dy)),
                    bottom: length(
                        margin(m.bottom)? + extra(rows_shared, end_y == height, bottom, dy),
                    ),
                },
            });
        }
        // An unoccupied outer track still has to accommodate the subgrid's
        // border and padding at that edge.
        // When both edges occupy one empty track, they contribute together.
        // Separate placeholders would only take the larger of the two.
        let edges = [
            if width == 1 { left + right } else { left },
            if width == 1 { 0. } else { right },
            if height == 1 { top + bottom } else { top },
            if height == 1 { 0. } else { bottom },
        ];
        for (index, edge) in edges.into_iter().enumerate() {
            let horizontal = index < 2;
            let shared = if horizontal {
                columns_shared
            } else {
                rows_shared
            };
            // A smaller inner gutter gives projected items a negative
            // margin. It must not consume the outer border and padding
            // when the intrinsic item size is smaller than that margin.
            let half_delta = if horizontal { dx } else { dy };
            if (touched[index] && half_delta >= 0.) || edge <= 0. || !shared {
                continue;
            }
            let mut column = cols.clone();
            let mut row = rows.clone();
            let axis = if horizontal { &mut column } else { &mut row };
            if index % 2 == 0 {
                axis.end = axis.start + 1;
            } else {
                axis.start = axis.end - 1;
            }
            output.push(Contribution {
                owner,
                node: wrapper.clone(),
                columns_shared,
                rows_shared,
                constrained_standalone,
                intrinsic_column: false,
                edge: true,
                half_gap,
                baseline_alignment: AlignFlags::NORMAL,
                column,
                row,
                margin: Rect {
                    left: length(if index == 0 { edge } else { 0. }),
                    right: length(if index == 1 { edge } else { 0. }),
                    top: length(if index == 2 { edge } else { 0. }),
                    bottom: length(if index == 3 { edge } else { 0. }),
                },
            });
        }
        Some(())
    }
}
