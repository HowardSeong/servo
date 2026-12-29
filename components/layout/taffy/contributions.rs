/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Expose subgrid descendants to the parent track sizing algorithm. They
//! participate in measurement only. Their actual layout stays in the subgrid.
use style::Atom;
use style::values::generics::grid::GenericGridTemplateComponent;
use style::values::generics::length::GenericLengthPercentageOrNormal;
use taffy::{CoreStyle, GridContainerStyle, GridItemStyle, GridPlacement, Line, Rect};

use super::{TaffyContainer, TaffyItemBox, TaffyItemBoxInner, TaffyStyloStyle};
use crate::cell::ArcRefCell;

pub(crate) struct Contribution {
    pub owner: usize,
    pub node: ArcRefCell<TaffyItemBox>,
    pub column: std::ops::Range<i16>,
    pub row: std::ops::Range<i16>,
    pub columns_shared: bool,
    pub rows_shared: bool,
    pub edge: bool,
    pub margin: Rect<taffy::LengthPercentageAuto>,
}

fn definite(lines: Line<GridPlacement<Atom>>) -> Option<std::ops::Range<i16>> {
    let GridPlacement::Line(first) = lines.start else {
        return None;
    };
    let start = first.as_i16();
    let end = match lines.end {
        GridPlacement::Line(last) => last.as_i16(),
        GridPlacement::Auto => start.checked_add(1)?,
        GridPlacement::Span(count) => start.checked_add(i16::try_from(count).ok()?)?,
        _ => return None,
    };
    (start > 0 && end > start).then_some(start..end)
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
    pub(super) fn contributions(&self) -> Vec<Contribution> {
        let mut result = Vec::new();
        if self.style.writing_mode.is_vertical() || !self.style.writing_mode.is_bidi_ltr() {
            return result;
        }
        let parent = TaffyStyloStyle::new(&*self.style, self.fragment_flags);
        for (owner, child) in self.children.iter().enumerate() {
            let child = child.borrow();
            let TaffyItemBoxInner::InFlowBox(context) = &child.taffy_level_box else {
                continue;
            };
            let Some(grid) = context.grid_container() else {
                continue;
            };
            let before = result.len();
            if grid
                .project_items(owner, &self.children[owner], parent.gap(), &mut result)
                .is_none()
            {
                result.truncate(before);
            }
        }
        result
    }

    // A definite rectangle is already occupied by its subgrid. Inserting
    // contributions there cannot displace auto-placed parent siblings.
    fn project_items(
        &self,
        owner: usize,
        wrapper: &ArcRefCell<TaffyItemBox>,
        parent_gap: taffy::Size<taffy::LengthPercentage>,
        output: &mut Vec<Contribution>,
    ) -> Option<()> {
        let position = self.style.get_position();
        use GenericGridTemplateComponent::{Subgrid, TrackList};
        let columns_shared = matches!(position.grid_template_columns, Subgrid(_));
        let rows_shared = matches!(position.grid_template_rows, Subgrid(_));
        if !(columns_shared || rows_shared)
            || self.style.writing_mode.is_vertical()
            || !self.style.writing_mode.is_bidi_ltr()
        {
            return None;
        }
        let style = TaffyStyloStyle::new(&*self.style, self.fragment_flags);
        let cols = definite(style.grid_column())?;
        let rows = definite(style.grid_row())?;
        let width = match &position.grid_template_columns {
            Subgrid(_) => cols.len(),
            TrackList(list) if list.is_explicit() => list.values.len().max(1),
            GenericGridTemplateComponent::None => 1,
            _ => return None,
        };
        let height = match &position.grid_template_rows {
            Subgrid(_) => rows.len(),
            TrackList(list) if list.is_explicit() => list.values.len().max(1),
            GenericGridTemplateComponent::None => 1,
            _ => return None,
        };
        let padding = style.padding();
        let border = style.border();
        let outer = style.margin();
        let left = absolute(padding.left)? + absolute(border.left)? + margin(outer.left)?;
        let right = absolute(padding.right)? + absolute(border.right)? + margin(outer.right)?;
        let top = absolute(padding.top)? + absolute(border.top)? + margin(outer.top)?;
        let bottom = absolute(padding.bottom)? + absolute(border.bottom)? + margin(outer.bottom)?;
        let gaps = style.gap();
        let dx = if !columns_shared
            || matches!(position.column_gap, GenericLengthPercentageOrNormal::Normal)
        {
            0.
        } else {
            (intrinsic_gap(gaps.width)? - absolute(parent_gap.width)?) / 2.
        };
        let dy = if !rows_shared
            || matches!(position.row_gap, GenericLengthPercentageOrNormal::Normal)
        {
            0.
        } else {
            (intrinsic_gap(gaps.height)? - absolute(parent_gap.height)?) / 2.
        };
        let column_flow = matches!(
            style.grid_auto_flow(),
            taffy::GridAutoFlow::Column | taffy::GridAutoFlow::ColumnDense
        );
        let mut cursor = 0;
        let mut auto = None;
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
            let descendant = TaffyStyloStyle::new(&*item.style, self.fragment_flags);
            let column = descendant.grid_column();
            let row = descendant.grid_row();
            let automatic = matches!(
                (&column.start, &column.end, &row.start, &row.end),
                (
                    GridPlacement::Auto,
                    GridPlacement::Auto,
                    GridPlacement::Auto,
                    GridPlacement::Auto
                )
            );
            // Mixed placement requires the occupancy map of the local grid.
            if *auto.get_or_insert(automatic) != automatic {
                return None;
            }
            let (x, y) = if automatic {
                let index = cursor;
                cursor += 1;
                if column_flow {
                    (index / height, index % height)
                } else {
                    (index % width, index / width)
                }
            } else {
                let col = definite(column)?;
                let row = definite(row)?;
                if col.len() != 1 || row.len() != 1 {
                    return None;
                }
                ((col.start - 1) as usize, (row.start - 1) as usize)
            };
            if (columns_shared && x >= width) || (rows_shared && y >= height) {
                return None;
            }
            let m = descendant.margin();
            touched[0] |= x == 0;
            touched[1] |= x + 1 == width;
            touched[2] |= y == 0;
            touched[3] |= y + 1 == height;
            let at = |start: i16, offset: usize| {
                let line = start + offset as i16;
                line..line + 1
            };
            output.push(Contribution {
                owner,
                node: node.clone(),
                columns_shared,
                rows_shared,
                edge: false,
                column: if columns_shared {
                    at(cols.start, x)
                } else {
                    cols.clone()
                },
                row: if rows_shared {
                    at(rows.start, y)
                } else {
                    rows.clone()
                },
                margin: Rect {
                    left: length(margin(m.left)? + extra(columns_shared, x == 0, left, dx)),
                    right: length(
                        margin(m.right)? + extra(columns_shared, x + 1 == width, right, dx),
                    ),
                    top: length(margin(m.top)? + extra(rows_shared, y == 0, top, dy)),
                    bottom: length(
                        margin(m.bottom)? + extra(rows_shared, y + 1 == height, bottom, dy),
                    ),
                },
            });
        }
        // An unoccupied outer track still has to accommodate the subgrid's
        // border and padding at that edge.
        for (index, edge) in [left, right, top, bottom].into_iter().enumerate() {
            let horizontal = index < 2;
            let shared = if horizontal {
                columns_shared
            } else {
                rows_shared
            };
            if touched[index] || edge <= 0. || !shared {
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
                edge: true,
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
