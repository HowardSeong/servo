/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The ellipsis of lines that do not fit (`text-overflow`) or that are the last one shown of a
//! longer text (`line-clamp`). All contents keep their fragments, so that geometry and scrollable
//! overflow do not change. Only the painting of the replaced part is left out.

use std::sync::Arc;

use app_units::Au;
use fonts::{ShapedTextSlice, ShapedTextSlicer, ShapingFlags, ShapingOptions, TrailingWhiteSpace};
use icu_locale_core::subtags::Language;
use malloc_size_of_derive::MallocSizeOf;
use servo_base::text::Utf32CodeUnits;
use style::Zero;
use style::computed_values::overflow_x::T as Overflow;
use style::properties::ComputedValues;
use style::values::computed::{
    FontFeatureSettings, FontVariantEastAsian, FontVariantLigatures, FontVariantNumeric,
    FontVariantPosition,
};
use style::values::specified::text::TextOverflowSide;
use unicode_bidi::Level;
use unicode_script::Script;

use super::line::{LineItem, LineItemLayout, TextRunLineItem};
use super::text_run::SharedTextRunData;
use super::{InlineFormattingContextLayout, TypesetOrientation};
use crate::fragment_tree::{BaseFragmentInfo, FragmentFlags};

/// The part of a text that is painted before the ellipsis.
#[derive(Clone, Copy, Debug, MallocSizeOf)]
pub(crate) struct PaintedPart {
    pub glyph_count: usize,
    pub advance: Au,
    /// Whether the glyphs are counted from the line-right side.
    pub from_line_right: bool,
}

impl PaintedPart {
    pub(crate) fn contains(&self, index: usize, glyph_count: usize) -> bool {
        if self.from_line_right {
            index + self.glyph_count >= glyph_count
        } else {
            index < self.glyph_count
        }
    }
}

/// The ellipsis of a line and where it starts.
pub(super) struct Ellipsis {
    position: Au,
    text: TextRunLineItem,
}

/// Return the largest part of the text, in whole clusters, that is not wider than `available`.
/// If `at_least_one` is set then this is one cluster or more.
fn part_that_fits(
    slice: &ShapedTextSlice,
    justification_adjustment: Au,
    available: Au,
    from_line_right: bool,
    at_least_one: bool,
) -> PaintedPart {
    let mut glyphs: Vec<_> = slice
        .glyphs()
        .map(|glyph| {
            let mut advance = glyph.advance();
            if glyph.char_is_word_separator() {
                advance += justification_adjustment;
            }
            (advance, glyph.character_count().0 > 0)
        })
        .collect();
    if from_line_right {
        glyphs.reverse();
    }
    let mut part = PaintedPart {
        glyph_count: 0,
        advance: Au::zero(),
        from_line_right,
    };
    let mut advance = Au::zero();
    for (index, (glyph_advance, _)) in glyphs.iter().enumerate() {
        advance += *glyph_advance;
        // Glyphs without characters of their own belong to the previous cluster.
        if glyphs.get(index + 1).is_some_and(|(_, starts_cluster)| !starts_cluster) {
            continue;
        }
        if advance > available && !(at_least_one && part.glyph_count == 0) {
            break;
        }
        part.glyph_count = index + 1;
        part.advance = advance;
    }
    part
}

fn end_side(style: &ComputedValues) -> TextOverflowSide {
    let text_overflow = &style.get_text().text_overflow;
    if text_overflow.sides_are_logical || style.writing_mode.is_bidi_ltr() {
        text_overflow.second.clone()
    } else {
        text_overflow.first.clone()
    }
}

impl InlineFormattingContextLayout<'_> {
    /// The text that replaces the end of a line that does not fit.
    fn text_for_overflow(&self) -> Option<String> {
        let style = &self.root_nesting_level.style;
        let text = match end_side(style) {
            TextOverflowSide::Clip => return None,
            TextOverflowSide::Ellipsis => "\u{2026}".to_owned(),
            TextOverflowSide::String(text) => text.to_string(),
        };
        let style_box = style.get_box();
        let overflow = if style.writing_mode.is_horizontal() {
            style_box.overflow_x
        } else {
            style_box.overflow_y
        };
        (overflow != Overflow::Visible && !text.is_empty()).then_some(text)
    }

    fn shape_ellipsis(&self, text: &str) -> Option<TextRunLineItem> {
        let style = &self.root_nesting_level.style;
        let font_style = style.clone_font();
        let language = font_style._x_lang.0.clone();
        let font_context = &self.layout_context.font_context;
        let font = font_context
            .font_group(font_style)
            .find_by_codepoint(font_context, text.chars().next()?, None, Language::UNKNOWN)
            .or_else(|| self.root_nesting_level.default_font.clone())?;
        let is_rtl = !style.writing_mode.is_bidi_ltr();
        let shaped_text = font.shape_text(
            text,
            &ShapingOptions {
                letter_spacing: Au::zero(),
                word_spacing: Au::zero(),
                script: Script::Common,
                language,
                language_override: None,
                flags: if is_rtl {
                    ShapingFlags::RTL_FLAG
                } else {
                    ShapingFlags::empty()
                },
                ligatures: FontVariantLigatures::NORMAL,
                numeric: FontVariantNumeric::NORMAL,
                east_asian: FontVariantEastAsian::NORMAL,
                feature_settings: FontFeatureSettings::normal(),
                position: FontVariantPosition::Normal,
                alternates: Default::default(),
            },
        );
        let end = Utf32CodeUnits(text.chars().count() as u32);
        let slice = ShapedTextSlicer::new(shaped_text).slice_until_character_offset(
            end,
            TrailingWhiteSpace::default(),
            false,
        )?;
        let start = Utf32CodeUnits(0);
        Some(TextRunLineItem {
            text_fragment_run_data: Arc::new(SharedTextRunData {
                text_content: Default::default(),
                inline_styles: self.ifc.shared_inline_styles.clone(),
                character_range_in_ifc_text: start..start,
                original_offset: start,
                selection: Default::default(),
                highlights: Vec::new(),
                paints_caret: Default::default(),
                needs_caret_placeholder: false,
                offset_map: Default::default(),
            }),
            font,
            container_font_metrics: self.root_nesting_level.font_metrics.clone(),
            bidi_level: if is_rtl { Level::rtl() } else { Level::ltr() },
            orientation: TypesetOrientation::Horizontal,
            base_fragment_info: BaseFragmentInfo::anonymous(),
            shaped_text_slice: Some(slice),
            character_range_in_dom_node: start..start,
            is_empty_for_text_cursor: false,
            painted_part: None,
        })
    }
}

impl LineItemLayout<'_, '_> {
    fn advance_of(&self, item: &LineItem) -> Au {
        match item {
            LineItem::InlineStartBoxPaddingBorderMargin(state) => state.pbm_inline_start(),
            LineItem::InlineEndBoxPaddingBorderMargin(state) => state.pbm_inline_end(),
            LineItem::TextRun(_, text) => {
                text.shaped_text_slice.as_ref().map_or(Au::zero(), |slice| {
                    slice.total_advance() +
                        self.justification_adjustment
                            .scale_by(slice.total_word_separators() as f32)
                })
            },
            LineItem::Atomic(_, atomic) => atomic.size.inline,
            LineItem::Tab { advance, .. } => *advance,
            LineItem::AbsolutelyPositioned(..) |
            LineItem::Float(..) |
            LineItem::BlockLevel(..) => Au::zero(),
        }
    }

    /// Leave out the painting of the items that an ellipsis replaces. The items must be in the
    /// order in which they are placed, from the start of the line.
    pub(super) fn replace_end_with_ellipsis(&mut self, items: &mut [LineItem]) -> Option<Ellipsis> {
        let is_clamped = self.layout.line_is_clamped;
        let text = match self.layout.text_for_overflow() {
            _ if self.for_block_level || self.is_phantom_line => return None,
            Some(text) => text,
            None if is_clamped => "\u{2026}".to_owned(),
            None => return None,
        };
        let start = self.current_state.inline_advance;
        let end = items
            .iter()
            .fold(start, |position, item| position + self.advance_of(item));
        let line_end = self.containing_block().inline_size();
        // Sums of sizes that were rounded on their own can be a little larger.
        if !is_clamped && end <= line_end + Au(2) {
            if let Some(inline_sizes) = &mut self.layout.lines_with_same_breaks {
                inline_sizes.start = inline_sizes.start.max(end);
            }
            return None;
        }
        self.layout.lines_with_same_breaks = None;
        let text = self.layout.shape_ellipsis(&text)?;
        let limit = line_end - text.shaped_text_slice.as_ref()?.total_advance();
        if end <= limit {
            return Some(Ellipsis {
                position: end,
                text,
            });
        }

        let from_line_right = !self.containing_block().style.writing_mode.is_bidi_ltr();
        let mut position = start;
        let mut cut = None;
        let mut has_content = false;
        for item in items {
            let advance = self.advance_of(item);
            let fits = cut.is_none() && position + advance <= limit;
            match item {
                LineItem::TextRun(_, text) => {
                    if let Some(slice) = &text.shaped_text_slice &&
                        !fits
                    {
                        let part = if cut.is_some() {
                            PaintedPart {
                                glyph_count: 0,
                                advance: Au::zero(),
                                from_line_right,
                            }
                        } else {
                            part_that_fits(
                                slice,
                                self.justification_adjustment,
                                limit - position,
                                from_line_right,
                                !has_content,
                            )
                        };
                        cut.get_or_insert(position + part.advance);
                        text.painted_part = Some(part);
                    }
                    has_content = true;
                },
                LineItem::Atomic(_, atomic) => {
                    if !fits {
                        if cut.is_none() && !has_content {
                            // The first item is never replaced.
                            cut = Some(position + advance);
                        } else {
                            cut.get_or_insert(position);
                            if let Some(fragment) = Arc::get_mut(&mut atomic.fragment) {
                                fragment
                                    .base
                                    .flags
                                    .insert(FragmentFlags::REPLACED_BY_ELLIPSIS);
                            }
                        }
                    }
                    has_content = true;
                },
                _ if !fits && advance > Au::zero() => {
                    cut.get_or_insert(position);
                },
                _ => {},
            }
            position += advance;
        }
        Some(Ellipsis {
            position: cut.unwrap_or(end),
            text,
        })
    }

    pub(super) fn layout_ellipsis(&mut self, ellipsis: Ellipsis) {
        self.current_state.inline_advance = ellipsis.position;
        self.layout_text_run(ellipsis.text);
    }
}
