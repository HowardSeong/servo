/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::ops::Range;

use icu_locale_core::LanguageIdentifier;
use icu_properties::props::{
    EastAsianWidth, EnumeratedProperty, GeneralCategory, LineBreak as BreakClass,
};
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

/// Whether a line can break between two graphic ASCII characters. Like other browsers, this uses
/// fixed rules instead of UAX #14, mostly so that URLs and paths stay together.
fn ascii_break(before: Option<char>, left: u8, right: u8) -> bool {
    match left {
        b'-' => match right {
            // The hyphen might be a minus sign, but not in `ABCD-1234`.
            b'0'..=b'9' => before.is_some_and(|character| character.is_ascii_alphanumeric()),
            b'!' | b'$' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}' => false,
            _ => true,
        },
        b'?' => !matches!(
            right,
            b'!' | b'"' | b'\'' | b')' | b',' | b'.' | b'/' | b':' | b';' | b'?' | b']' | b'}'
        ),
        b'!' | b'"' | b'#' | b'%' | b'&' | b')' | b'*' | b'+' | b',' | b'.' | b':' | b';' |
        b'=' | b'>' | b'\\' | b']' | b'|' | b'}' | b'~' => {
            matches!(right, b'(' | b'<' | b'[' | b'{')
        },
        _ => false,
    }
}

/// Characters without special rules, for which the class doesn't have to be looked up.
fn is_plain_cjk(character: char) -> bool {
    matches!(character, '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}')
}

fn is_east_asian(character: char) -> bool {
    is_plain_cjk(character) ||
        matches!(
            EastAsianWidth::for_char(character),
            EastAsianWidth::Fullwidth | EastAsianWidth::Wide | EastAsianWidth::Halfwidth
        )
}

/// Adjust a break opportunity from ICU to the rules that are used by other browsers, which are the
/// ones of newer versions of UAX #14. `offset` is the one of `current` in `text`.
fn adjust_break(text: &str, offset: usize, previous: char, current: char, original: bool) -> bool {
    if is_plain_cjk(previous) && is_plain_cjk(current) {
        return original;
    }
    // There is always an opportunity after spaces, even before closing punctuation.
    if previous == ' ' {
        return original || !(current == ' ' || current.is_control() || current == '\u{200b}');
    }

    let before_previous = || text[..offset - previous.len_utf8()].chars().next_back();
    if previous.is_ascii_graphic() && current.is_ascii_graphic() {
        return ascii_break(before_previous(), previous as u8, current as u8);
    }

    let left = BreakClass::for_char(previous);
    let right = BreakClass::for_char(current);
    let following = || text[offset + current.len_utf8()..].chars();
    let category = GeneralCategory::for_char;
    match (left, right) {
        // LB19a: Quotation marks can be separated from the outside if they are between
        // East Asian characters.
        (_, BreakClass::Quotation) if category(current) == GeneralCategory::InitialPunctuation => {
            is_east_asian(previous) &&
                !matches!(left, BreakClass::OpenPunctuation | BreakClass::Quotation) &&
                following().next().is_some_and(is_east_asian)
        },
        (BreakClass::Quotation, _) if category(previous) == GeneralCategory::FinalPunctuation => {
            is_east_asian(current) &&
                !matches!(
                    right,
                    BreakClass::ClosePunctuation |
                        BreakClass::CloseParenthesis |
                        BreakClass::Exclamation |
                        BreakClass::InfixNumeric |
                        BreakClass::BreakSymbols |
                        BreakClass::Quotation |
                        BreakClass::Glue |
                        BreakClass::WordJoiner |
                        BreakClass::CombiningMark |
                        BreakClass::Nonstarter |
                        BreakClass::Inseparable |
                        BreakClass::BreakAfter
                ) &&
                before_previous().is_some_and(is_east_asian)
        },
        // LB25: Prefixes and postfixes stay with parentheses only in numbers.
        (
            BreakClass::PrefixNumeric | BreakClass::PostfixNumeric,
            BreakClass::OpenPunctuation,
        ) => {
            let mut following = following().map(BreakClass::for_char);
            match following.next() {
                Some(BreakClass::Numeric) => false,
                Some(BreakClass::InfixNumeric) => following.next() != Some(BreakClass::Numeric),
                _ => true,
            }
        },
        (
            BreakClass::ClosePunctuation | BreakClass::CloseParenthesis,
            BreakClass::PrefixNumeric | BreakClass::PostfixNumeric,
        ) => {
            text[..offset - previous.len_utf8()]
                .chars()
                .rev()
                .map(BreakClass::for_char)
                .find(|&class| {
                    !matches!(class, BreakClass::InfixNumeric | BreakClass::BreakSymbols)
                }) !=
                Some(BreakClass::Numeric)
        },
        // LB20a: A hyphen that begins a word stays with the word.
        (
            _,
            BreakClass::Alphabetic |
            BreakClass::HebrewLetter |
            BreakClass::Ambiguous |
            BreakClass::ComplexContext,
        ) if matches!(previous, '-' | '\u{2010}' | '\u{2013}') &&
            before_previous().is_none_or(|character| {
                character.is_whitespace() || matches!(character, '\u{200b}' | '\u{fffc}')
            }) =>
        {
            false
        },
        _ => original,
    }
}

/// Additional opportunities for `word-break: break-all` if at least one of the characters is not
/// an ASCII character.
fn break_all(previous: char, current: char) -> bool {
    let is_letter = |character: char, class: BreakClass| {
        character == '+' ||
            matches!(
                class,
                BreakClass::Alphabetic |
                    BreakClass::HebrewLetter |
                    BreakClass::Ambiguous |
                    BreakClass::Numeric |
                    BreakClass::ComplexContext
            )
    };
    let left = BreakClass::for_char(previous);
    let right = BreakClass::for_char(current);
    let hyphen_or_bar = matches!(current, '-' | '|');
    if is_letter(previous, left) {
        return hyphen_or_bar ||
            is_letter(current, right) ||
            matches!(right, BreakClass::PrefixNumeric | BreakClass::OpenPunctuation);
    }
    let simple_letter = is_letter(current, right) &&
        current != '+' &&
        right != BreakClass::ComplexContext;
    match left {
        BreakClass::PostfixNumeric => hyphen_or_bar || simple_letter,
        BreakClass::InfixNumeric => simple_letter,
        BreakClass::ClosePunctuation | BreakClass::CloseParenthesis => {
            hyphen_or_bar || (is_letter(current, right) && current != '+')
        },
        BreakClass::Exclamation => hyphen_or_bar,
        _ => false,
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

    /// Like [`Self::new`], but with the adjustments to the rules of other browsers.
    fn new_adjusted(text: &str, options: LineBreakOptions<'_>) -> Self {
        // None of the rules of ICU are needed for plain ASCII text.
        if text.bytes().all(|byte| matches!(byte, b' '..=b'~')) {
            return Self::new_for_ascii(text);
        }

        let mut breaker = Self::new(text, options);
        let mut original = breaker.linebreaks.iter().copied().peekable();
        let mut adjusted = SmallVec::new();
        let mut characters = text.char_indices();
        let mut previous = characters.next().map(|(_, character)| character);
        for (offset, current) in characters {
            let index = Utf8CodeUnits(offset as u32);
            let is_original = original.next_if_eq(&index).is_some();
            if adjust_break(text, offset, previous.unwrap(), current, is_original) {
                adjusted.push(index);
            }
            previous = Some(current);
        }
        adjusted.push(Utf8CodeUnits(text.len() as u32));
        breaker.linebreaks = adjusted;
        breaker
    }

    fn new_for_ascii(text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut linebreaks: SmallVec<_> = bytes
            .windows(2)
            .enumerate()
            .filter(|(index, pair)| {
                if pair[0] == b' ' || pair[1] == b' ' {
                    return pair[1] != b' ';
                }
                let before = index.checked_sub(1).map(|index| bytes[index] as char);
                ascii_break(before, pair[0], pair[1])
            })
            .map(|(index, _)| Utf8CodeUnits(index as u32 + 1))
            .collect();
        linebreaks.push(Utf8CodeUnits(text.len() as u32));
        Self {
            linebreaks,
            current_linebreak_offset: 0,
        }
    }

    /// CSS break-all adds opportunities between letters, digits and symbols, but not inside of
    /// grapheme clusters.
    fn tailor_break_all(&mut self, text: &str) {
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
            let allowed = if offset == start + 1 &&
                previous.is_ascii_graphic() &&
                current.is_ascii_graphic()
            {
                ascii_break_all(previous as u8, current as u8)
            } else {
                original || break_all(previous, current)
            };
            if allowed {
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
        options.content_locale = locale.as_ref();
        let breaker = if rules.strictness == LineBreakStrictness::Anywhere {
            options.word_option = Some(rules.word);
            LineBreaker::new(text, options)
        } else {
            options.word_option = Some(LineBreakWordOption::Normal);
            let mut breaker = LineBreaker::new_adjusted(text, options);
            if rules.word == LineBreakWordOption::BreakAll {
                breaker.tailor_break_all(text);
            }
            breaker
        };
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
