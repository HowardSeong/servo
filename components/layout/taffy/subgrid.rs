/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Project a placed grid item's span onto the final parent tracks.
use style::properties::ComputedValues;
use style::values::CustomIdent;
use style::values::computed::{CSSPixelLength, LengthPercentage};
use style::values::generics::grid::{
    GenericGridTemplateComponent, LineNameList, LineNameListValue, RepeatCount, TrackBreadth,
    TrackList, TrackListValue, TrackSize,
};
use style::values::generics::length::GenericLengthPercentageOrNormal;
use style::values::specified::Contain;
use style::{Atom, OwnedSlice};
use style_traits::ToCss;

#[derive(Clone, Copy)]
pub(crate) struct BaselineShift {
    // The owning subgrid can be orthogonal to the measuring grid.
    pub horizontal: bool,
    pub from_end: bool,
    pub amount: f32,
}

// Box identity is stable for the duration of one grid layout. Nothing
// survives into the formatting context cache or the fragment tree.
pub(crate) type BaselineShifts = std::rc::Rc<
    std::collections::HashMap<
        *const atomic_refcell::AtomicRefCell<super::TaffyItemBox>,
        BaselineShift,
    >,
>;

#[derive(Default)]
pub(crate) struct Subgrid {
    pub shifts: Option<BaselineShifts>,
    pub columns: Option<Axis>,
    pub rows: Option<Axis>,
}

pub(crate) struct Axis {
    pub list: TrackList<LengthPercentage, i32>,
    pub gap: f32,
    // Taffy requires nonnegative track sizes. Keep the signed displacement
    // of each following line when the local gutter consumes a whole track.
    line_adjustments: Vec<f32>,
}

fn local_names(list: &LineNameList<i32>, count: usize) -> Vec<Vec<CustomIdent>> {
    let mut lines = Vec::with_capacity(count);
    for value in list.line_names.iter() {
        if lines.len() >= count {
            break;
        }
        match value {
            LineNameListValue::LineNames(names) => lines.push(names.to_vec()),
            LineNameListValue::Repeat(repeat) => {
                let width = repeat.line_names.len();
                if width == 0 {
                    continue;
                }
                let times = match repeat.count {
                    RepeatCount::Number(n) => n.max(0) as usize,
                    RepeatCount::AutoFill => {
                        count.saturating_sub(list.expanded_line_names_length) / width
                    },
                    RepeatCount::AutoFit => 0,
                };
                lines.extend(
                    repeat
                        .line_names
                        .iter()
                        .cycle()
                        .take(times.saturating_mul(width).min(count - lines.len()))
                        .map(|names| names.to_vec()),
                );
            },
        }
    }
    lines.resize_with(count, Vec::new);
    lines
}

pub(crate) fn serialize(list: &LineNameList<i32>, tracks: usize) -> String {
    let mut value = String::from("subgrid");
    for names in local_names(list, tracks + 1) {
        value.push_str(" [");
        value.push_str(
            &names
                .iter()
                .map(ToCss::to_css_string)
                .collect::<Vec<_>>()
                .join(" "),
        );
        value.push(']');
    }
    value
}

impl Axis {
    pub fn clamp_span(&self, start: &mut u16, end: &mut u16, implicit: u16) {
        let count = self.list.values.len() as u16;
        *start = start.saturating_sub(implicit).clamp(1, count);
        *end = end.saturating_sub(implicit).clamp(*start + 1, count + 1);
    }

    pub fn adjustment(&self, line: u16, implicit: u16) -> f32 {
        let index = line.saturating_sub(1).saturating_sub(implicit);
        self.line_adjustments
            .get(usize::from(index))
            .copied()
            .unwrap_or_default()
    }

    /// Restore signed advances after sizing. Absolute positioning
    /// resolves named and numeric lines from these stored track edges.
    pub fn restore_edges(&self, tracks: &mut taffy::DetailedGridTracksInfo<Atom>, rtl: bool) {
        let offset = usize::from(tracks.negative_implicit_tracks);
        for (track, delta) in tracks.positions.iter_mut().skip(offset)
            .zip(self.line_adjustments.windows(2))
        {
            if rtl {
                track.start -= delta[1];
                track.end -= delta[0];
            } else {
                track.start += delta[0];
                track.end += delta[1];
            }
        }
    }

    fn project(
        template: &GenericGridTemplateComponent<LengthPercentage, i32>,
        parent: &taffy::DetailedGridTracksInfo<Atom>,
        lines: (u16, u16),
        edges: (f32, f32),
        explicit_gap: Option<f32>,
        reverse: bool,
        parent_style: &ComputedValues,
        parent_columns: bool,
    ) -> Option<Self> {
        let GenericGridTemplateComponent::Subgrid(names) = template else {
            return None;
        };
        let start = usize::from(lines.0.checked_sub(1)?);
        let end = usize::from(lines.1.checked_sub(1)?);
        let tracks = parent.positions.get(start..end)?;
        if tracks.is_empty() {
            return None;
        }
        let count = tracks.len();
        // The parent positions already include distributed alignment. A local
        // gutter replaces the space on either side of the same line center.
        let gutters: Vec<_> = tracks
            .windows(2)
            .map(|pair| pair[1].start.max(pair[0].start) - pair[1].end.min(pair[0].end))
            .collect();
        let gap = explicit_gap
            .unwrap_or_else(|| gutters.first().copied().unwrap_or_default())
            .max(0.);
        let mut line_names = local_names(names, count + 1);
        // DetailedGridTracksInfo exposes explicit names only. An area
        // also generates <name>-start and <name>-end on each parent axis.
        if let style::values::computed::GridTemplateAreas::Areas(areas) =
            &parent_style.get_position().grid_template_areas
        {
            for area in areas.0.areas.iter() {
                let range = if parent_columns {
                    &area.columns
                } else {
                    &area.rows
                };
                let first = range.start as usize - 1 + usize::from(parent.negative_implicit_tracks);
                let last = range.end as usize - 1 + usize::from(parent.negative_implicit_tracks);
                if last <= start || first >= end {
                    continue;
                }
                for (edge, suffix) in [(first.max(start), "start"), (last.min(end), "end")] {
                    let index = if reverse { end - edge } else { edge - start };
                    let name =
                        CustomIdent(Atom::from(format!("{}-{}", area.name, suffix).as_str()));
                    if !line_names[index].contains(&name) {
                        line_names[index].push(name);
                    }
                }
            }
        }
        let mut values = Vec::with_capacity(count);
        let mut line_adjustments = Vec::with_capacity(count);
        let mut adjustment = 0.;
        for (index, names) in line_names.iter_mut().enumerate() {
            let parent_line = if reverse { end - index } else { start + index };
            names.extend(
                parent
                    .names_for_line(parent_line)
                    .iter()
                    .cloned()
                    .map(CustomIdent),
            );
            if index == count {
                break;
            }
            let offset = if reverse { count - 1 - index } else { index };
            let track = &tracks[offset];
            let mut size = track.end - track.start;
            if offset > 0 {
                size += (gutters[offset - 1] - gap) / 2.;
            }
            if offset + 1 < count {
                size += (gutters[offset] - gap) / 2.;
            }
            if index == 0 {
                size -= edges.0;
            }
            if index + 1 == count {
                size -= edges.1;
            }
            line_adjustments.push(adjustment);
            adjustment += size.min(0.);
            let breadth = LengthPercentage::new_length(CSSPixelLength::new(size.max(0.)));
            values.push(TrackListValue::TrackSize(TrackSize::Breadth(
                TrackBreadth::Breadth(breadth),
            )));
        }
        line_adjustments.push(adjustment);
        Some(Self {
            gap,
            line_adjustments,
            list: TrackList {
                auto_repeat_index: usize::MAX,
                values: values.into(),
                line_names: line_names
                    .into_iter()
                    .map(OwnedSlice::from)
                    .collect::<Vec<_>>()
                    .into(),
            },
        })
    }
}

impl Subgrid {
    pub fn for_measurement(mut self) -> Self {
        for axis in [&mut self.columns, &mut self.rows].into_iter().flatten() {
            axis.list.values =
                vec![
                    TrackListValue::TrackSize(TrackSize::Breadth(TrackBreadth::Auto));
                    axis.list.values.len()
                ]
                .into();
            axis.line_adjustments.fill(0.);
        }
        self
    }

    pub fn has_clamped_tracks(&self) -> bool {
        [&self.columns, &self.rows]
            .into_iter()
            .flatten()
            .any(|axis| {
                axis.line_adjustments
                    .last()
                    .is_some_and(|value| *value < 0.)
            })
    }

    // Taffy stores a negative breadth as zero. For spanning items, the
    // signed advances within the span must still reduce available space.
    pub fn span_correction(&self, area: &taffy::DetailedGridItemsInfo) -> taffy::Size<f32> {
        let correction = |axis: &Option<Axis>, start: u16, end: u16| {
            let Some(axis) = axis else { return 0. };
            if end <= start + 1 || usize::from(end) > axis.line_adjustments.len() {
                return 0.;
            }
            axis.adjustment(start, 0) - axis.adjustment(end, 0)
        };
        taffy::Size {
            width: correction(&self.columns, area.column_start, area.column_end),
            height: correction(&self.rows, area.row_start, area.row_end),
        }
    }

    // An out-of-flow box cannot be a grid item. A grid which would
    // independently establish a formatting context cannot share tracks.
    pub fn eligible(style: &ComputedValues) -> bool {
        let box_style = style.get_box();
        !box_style.position.is_absolutely_positioned()
            && !box_style.get_container_type().is_size_container_type()
            && !box_style
                .get_contain()
                .intersects(Contain::LAYOUT | Contain::PAINT)
    }

    pub fn applies(style: &ComputedValues) -> bool {
        if !Self::eligible(style) {
            return false;
        }
        let position = style.get_position();
        matches!(
            position.grid_template_columns,
            GenericGridTemplateComponent::Subgrid(_)
        ) || matches!(
            position.grid_template_rows,
            GenericGridTemplateComponent::Subgrid(_)
        )
    }

    pub fn resolve(
        parent: &taffy::DetailedGridInfo<Atom>,
        placement: &taffy::DetailedGridItemsInfo,
        layout: &taffy::Layout,
        style: &ComputedValues,
        parent_style: &ComputedValues,
    ) -> Option<Self> {
        if !Self::eligible(style) {
            return None;
        }
        let parent_mode = parent_style.writing_mode;
        let position = style.get_position();
        let ltr = style.writing_mode.is_bidi_ltr();
        let left = layout.margin.left + layout.padding.left + layout.border.left;
        let right = layout.margin.right + layout.padding.right + layout.border.right;
        let top = layout.margin.top + layout.padding.top + layout.border.top;
        let bottom = layout.margin.bottom + layout.padding.bottom + layout.border.bottom;
        // Taffy numbers tracks in the grid's own inline/block space. A
        // perpendicular subgrid takes its columns from the parent's rows.
        let mode = style.writing_mode;
        let vertical = mode.is_vertical();
        let column_source = (
            &parent.columns,
            (placement.column_start, placement.column_end),
            parent_mode.is_bidi_ltr(),
        );
        let row_source = (
            &parent.rows,
            (placement.row_start, placement.row_end),
            !parent_mode.is_vertical() || parent_mode.is_vertical_lr(),
        );
        let (inline, block) = if vertical != parent_mode.is_vertical() {
            (row_source, column_source)
        } else {
            (column_source, row_source)
        };
        let (inline_edges, block_edges, inline_size, block_size) = if vertical {
            (
                (top, bottom),
                (left, right),
                layout.content_box_height(),
                layout.content_box_width(),
            )
        } else {
            (
                (left, right),
                (top, bottom),
                layout.content_box_width(),
                layout.content_box_height(),
            )
        };
        let block_forward = !vertical || mode.is_vertical_lr();
        let ordered = |(first, last), forward| {
            if forward {
                (first, last)
            } else {
                (last, first)
            }
        };
        let columns = Axis::project(
            &position.grid_template_columns,
            inline.0,
            inline.1,
            ordered(inline_edges, ltr),
            match &position.column_gap {
                GenericLengthPercentageOrNormal::Normal => None,
                GenericLengthPercentageOrNormal::LengthPercentage(value) => {
                    Some(value.0.resolve(CSSPixelLength::new(inline_size)).px())
                },
            },
            ltr != inline.2,
            parent_style,
            vertical == parent_mode.is_vertical(),
        );
        let rows = Axis::project(
            &position.grid_template_rows,
            block.0,
            block.1,
            ordered(block_edges, block_forward),
            match &position.row_gap {
                GenericLengthPercentageOrNormal::Normal => None,
                GenericLengthPercentageOrNormal::LengthPercentage(value) => {
                    Some(value.0.resolve(CSSPixelLength::new(block_size)).px())
                },
            },
            block_forward != block.2,
            parent_style,
            vertical != parent_mode.is_vertical(),
        );
        if columns.is_none() && rows.is_none() {
            return None;
        }
        Some(Self {
            columns,
            rows,
            shifts: None,
        })
    }
}
