/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::ops::Range;

use icu_locale_core::LanguageIdentifier;
use icu_properties::props::{EnumeratedProperty, LineBreak as BreakClass};
use icu_segmenter::options::{LineBreakOptions, LineBreakStrictness, LineBreakWordOption};
use icu_segmenter::{LineSegmenter, LineSegmenterBorrowed};
use servo_base::text::Utf8CodeUnits;
use smallvec::SmallVec;
use style::computed_values::line_break::T as LineBreak;
use style::computed_values::word_break::T as WordBreak;
use style::properties::ComputedValues;

// ICU resolves several complex-script data tables in new_auto. Adjacent
// formatting contexts typically use the same language and CSS rules. Retain
// one configuration per layout thread, never the text or its iterator.
struct CachedSegmenter {
    options: LineBreakOptions<'static>,
    locale: Option<LanguageIdentifier>,
    segmenter: LineSegmenterBorrowed<'static>,
}

fn segmenter_for(options: LineBreakOptions<'_>) -> LineSegmenterBorrowed<'static> {
    thread_local! {
        static LAST: RefCell<Option<CachedSegmenter>> = const { RefCell::new(None) };
    }
    LAST.with_borrow_mut(|slot| {
        if let Some(cached) = slot {
            let mut previous = cached.options;
            previous.content_locale = cached.locale.as_ref();
            if previous == options {
                return cached.segmenter;
            }
        }
        let segmenter = LineSegmenter::new_auto(options);
        let mut rules = LineBreakOptions::default();
        rules.strictness = options.strictness;
        rules.word_option = options.word_option;
        *slot = Some(CachedSegmenter {
            options: rules,
            locale: options.content_locale.cloned(),
            segmenter,
        });
        segmenter
    })
}

pub(crate) struct LineBreaker {
    linebreaks: SmallVec<[Utf8CodeUnits; 4]>,
    current_linebreak_offset: usize,
}

/// CSS break-all lets letters and digits wrap individually. ASCII punctuation
/// still has directional constraints: opening punctuation stays with the next
/// unit, closing punctuation with the previous one, and currency prefixes
/// remain together. Apply this only at complete single-byte unit boundaries.
fn ascii_break_all(left: u8, right: u8) -> bool {
    let opening = matches!(right, b'(' | b'[' | b'{' | b'<');
    match left {
        b'(' | b'[' | b'{' | b'\'' => return false,
        b'"' => return opening,
        b'$' => return right == b'%',
        b'\\' => return opening || right == b'%',
        _ => {},
    }
    match right {
        b'!' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}' => false,
        b'"' | b'\'' => left == b'-',
        b'%' => matches!(left, b'!' | b'?' | b'%' | b'-'),
        b'$' if left == b'-' => false,
        b'$' | b'\\' => !matches!(left, b',' | b'.' | b':' | b';'),
        _ => true,
    }
}

impl LineBreaker {
    pub(crate) fn new(string: &str, options: LineBreakOptions<'_>) -> Self {
        let line_segmenter = segmenter_for(options);
        Self {
            // From https://docs.rs/icu_segmenter/1.5.0/icu_segmenter/struct.LineSegmenter.html
            // > For consistency with the grapheme, word, and sentence segmenters, there is always a
            // > breakpoint returned at index 0, but this breakpoint is not a meaningful line break
            // > opportunity.
            //
            // Skip this first line break opportunity, as it isn't interesting to us.
            linebreaks: line_segmenter
                .segment_str(string)
                .skip(1)
                .map(|offset| Utf8CodeUnits(offset as u32))
                .collect(),
            current_linebreak_offset: 0,
        }
    }

    /// ICU break-all changes the class on the left of a candidate boundary.
    /// Also allow a word or number to start after punctuation, e.g. the
    /// digits after a decimal separator. Preserve ICU's grapheme boundaries.
    fn tailor_break_all(&mut self, text: &str) {
        if text.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return;
        }
        let mut existing = self.linebreaks.iter().copied().peekable();
        let mut merged = SmallVec::new();
        let mut start = 0;
        for offset in icu_segmenter::GraphemeClusterSegmenter::new().segment_str(text).skip(1) {
            let index = Utf8CodeUnits(offset as u32);
            while existing.peek().is_some_and(|position| *position < index) {
                existing.next();
            }
            let Some(current) = text[offset..].chars().next() else {
                merged.push(index);
                break;
            };
            let original = existing.next_if_eq(&index).is_some();
            let previous = text[start..offset].chars().next().unwrap();
            if offset == start + 1 && previous.is_ascii_graphic() && current.is_ascii_graphic() {
                if ascii_break_all(previous as u8, current as u8) {
                    merged.push(index);
                }
                start = offset;
                continue;
            }
            let left = BreakClass::for_char(previous);
            let right = BreakClass::for_char(current);
            let break_before = matches!(current, '-' | '|') &&
                matches!(left, BreakClass::Alphabetic | BreakClass::Numeric | BreakClass::ComplexContext);
            let break_after = matches!(right, BreakClass::Alphabetic | BreakClass::Numeric) &&
                (matches!(left, BreakClass::InfixNumeric | BreakClass::PostfixNumeric |
                    BreakClass::CloseParenthesis | BreakClass::BreakSymbols |
                    BreakClass::Ambiguous) || previous == '+');
            // A hyphen that begins a word stays with its following letter
            // (UAX #14 LB20a). Blink permits a separate break for ASCII
            // alphanumerics, but not across combining marks on the hyphen.
            let can_start_line = start == 0 || merged.last() == Some(&Utf8CodeUnits(start as u32));
            let hyphen = previous == '-';
            let separate_hyphen = hyphen && ((current.is_ascii_alphanumeric() &&
                offset == start + 1) || right == BreakClass::Ideographic);
            let keep_hyphen = hyphen && can_start_line && !separate_hyphen &&
                matches!(right, BreakClass::Alphabetic | BreakClass::HebrewLetter);
            if !keep_hyphen && (original || break_before || break_after || separate_hyphen) {
                merged.push(index);
            }
            start = offset;
        }
        self.linebreaks = merged;
    }

    pub(super) fn next_break(&self) -> Option<Utf8CodeUnits> {
        self.linebreaks.get(self.current_linebreak_offset).copied()
    }

    pub(crate) fn advance_to_linebreaks_in_range(
        &mut self,
        text_range: Range<Utf8CodeUnits>,
    ) -> &[Utf8CodeUnits] {
        let linebreaks_in_range = self.linebreaks_in_range_after_current_offset(text_range);
        self.current_linebreak_offset = linebreaks_in_range.end;
        &self.linebreaks[linebreaks_in_range]
    }

    fn linebreaks_in_range_after_current_offset(
        &self,
        text_range: Range<Utf8CodeUnits>,
    ) -> Range<usize> {
        assert!(text_range.start <= text_range.end);

        let mut linebreaks_range = self.current_linebreak_offset..self.linebreaks.len();

        while self.linebreaks[linebreaks_range.start] < text_range.start
            && linebreaks_range.len() > 1
        {
            linebreaks_range.start += 1;
        }

        let mut ending_linebreak_index = linebreaks_range.start;
        while self.linebreaks[ending_linebreak_index] < text_range.end
            && ending_linebreak_index < self.linebreaks.len() - 1
        {
            ending_linebreak_index += 1;
        }
        linebreaks_range.end = ending_linebreak_index;
        linebreaks_range
    }
}

/// Segment the entire paragraph so that context at style boundaries survives.
/// Share a cursor across all runs with equivalent ICU options. The common
/// single-style case needs no heap allocation for the list of cursors.
#[derive(Default)]
pub(super) struct InlineBreaks {
    cursors: SmallVec<[(BreakRules, LineBreaker); 1]>,
    pub(super) preceding_break: Option<(Utf8CodeUnits, bool)>,
}

#[derive(PartialEq)]
struct BreakRules {
    strictness: LineBreakStrictness,
    word: LineBreakWordOption,
    // ICU tailors its CSS line breaking rules for Japanese and Chinese.
    // Keep the number of segmentations bounded independently of lang tags.
    ja_zh: bool,
}

impl InlineBreaks {
    pub(super) fn for_style(&mut self, text: &str, style: &ComputedValues) -> &mut LineBreaker {
        let inherited = style.get_inherited_text();
        let lang = &style.get_font()._x_lang.0;
        let locale = LanguageIdentifier::try_from_locale_bytes(lang.as_bytes()).ok();
        let rules = BreakRules {
            strictness: match inherited.line_break {
                LineBreak::Loose => LineBreakStrictness::Loose,
                LineBreak::Normal | LineBreak::Auto => LineBreakStrictness::Normal,
                LineBreak::Strict => LineBreakStrictness::Strict,
                LineBreak::Anywhere => LineBreakStrictness::Anywhere,
            },
            word: match inherited.word_break {
                WordBreak::BreakAll => LineBreakWordOption::BreakAll,
                // keep-all suppression is applied when slicing the shaped text.
                WordBreak::Normal | WordBreak::KeepAll | WordBreak::BreakWord => {
                    LineBreakWordOption::Normal
                },
            },
            ja_zh: locale.as_ref().is_some_and(|id| matches!(id.language.as_str(), "ja" | "zh")),
        };
        if let Some(index) = self.cursors.iter().position(|(existing, _)| existing == &rules) {
            return &mut self.cursors[index].1;
        }
        let mut options = LineBreakOptions::default();
        options.strictness = Some(rules.strictness);
        options.word_option = Some(rules.word);
        options.content_locale = locale.as_ref();
        let mut breaker = LineBreaker::new(text, options);
        if rules.word == LineBreakWordOption::BreakAll &&
            rules.strictness != LineBreakStrictness::Anywhere
        {
            breaker.tailor_break_all(text);
        }
        self.cursors.push((rules, breaker));
        &mut self.cursors.last_mut().unwrap().1
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn linebreaks_in_range_after_current_offset(
        linebreaker: &LineBreaker,
        range: Range<u32>,
    ) -> Range<usize> {
        linebreaker.linebreaks_in_range_after_current_offset(
            Utf8CodeUnits(range.start)..Utf8CodeUnits(range.end),
        )
    }

    #[test]
    fn cached_breaks_match_fresh_segmenters() {
        use icu_segmenter::options::{LineBreakStrictness, LineBreakWordOption};

        let text = "Rook words 한국어 かな・カナ 中文！ ภาษาไทย ខ្មែរ မြန်မာ ພາສາລາວ";
        for lang in ["en", "ko", "ja", "zh", "th", "km", "my", "lo", "en"] {
            let locale = lang.parse().unwrap();
            for strictness in [
                LineBreakStrictness::Strict,
                LineBreakStrictness::Normal,
                LineBreakStrictness::Loose,
                LineBreakStrictness::Anywhere,
            ] {
                for word in [LineBreakWordOption::Normal, LineBreakWordOption::BreakAll] {
                    let mut options = LineBreakOptions::default();
                    options.content_locale = Some(&locale);
                    options.strictness = Some(strictness);
                    options.word_option = Some(word);
                    for input in [text, "Short", "a b c d e f", text] {
                        let expected: Vec<_> = LineSegmenter::new_auto(options)
                            .segment_str(input)
                            .skip(1)
                            .map(|offset| Utf8CodeUnits(offset as u32))
                            .collect();
                        let actual = LineBreaker::new(input, options);
                        assert_eq!(actual.linebreaks.as_slice(), expected, "{options:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn test_linebreaker_ranges() {
        let linebreaker = LineBreaker::new("abc def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks.as_slice(),
            [Utf8CodeUnits(4), Utf8CodeUnits(7)]
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..5),
            0..1
        );
        // The last linebreak should not be included for the text range we are interested in.
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..7),
            0..1
        );

        let linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks.as_slice(),
            [Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..5),
            0..1
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..7),
            0..2
        );
        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 0..9),
            0..2
        );

        assert_eq!(
            linebreaks_in_range_after_current_offset(&linebreaker, 4..9),
            0..2
        );

        std::panic::catch_unwind(|| {
            let linebreaker = LineBreaker::new("abc def", LineBreakOptions::default());
            linebreaks_in_range_after_current_offset(&linebreaker, 5..2);
        })
        .expect_err("Reversed range should cause an assertion failure.");
    }

    fn advance_to_linebreaks_in_range(
        linebreaker: &mut LineBreaker,
        range: Range<u32>,
    ) -> &[Utf8CodeUnits] {
        linebreaker
            .advance_to_linebreaks_in_range(Utf8CodeUnits(range.start)..Utf8CodeUnits(range.end))
    }

    #[test]
    fn test_linebreaker_stateful_advance() {
        let mut linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
        assert_eq!(
            linebreaker.linebreaks.as_slice(),
            [Utf8CodeUnits(4), Utf8CodeUnits(6), Utf8CodeUnits(9)]
        );
        assert!(
            advance_to_linebreaks_in_range(&mut linebreaker, 0..7)
                == &[Utf8CodeUnits(4), Utf8CodeUnits(6)]
        );
        assert!(advance_to_linebreaks_in_range(&mut linebreaker, 8..9).is_empty());

        // We've already advanced, so a range from the beginning shouldn't affect things.
        assert!(advance_to_linebreaks_in_range(&mut linebreaker, 0..9).is_empty());

        linebreaker.current_linebreak_offset = 0;

        // Sending a value out of range shouldn't break things.
        assert!(
            advance_to_linebreaks_in_range(&mut linebreaker, 0..999)
                == &[Utf8CodeUnits(4), Utf8CodeUnits(6)]
        );

        linebreaker.current_linebreak_offset = 0;

        std::panic::catch_unwind(|| {
            let mut linebreaker = LineBreaker::new("abc d def", LineBreakOptions::default());
            advance_to_linebreaks_in_range(&mut linebreaker, 2..0);
        })
        .expect_err("Reversed range should cause an assertion failure.");
    }
}
