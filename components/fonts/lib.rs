/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![deny(unsafe_code)]

mod font;
mod font_context;
pub mod font_feature_values;
mod font_store;
mod glyph;
#[expect(unsafe_code)]
pub mod platform; // Public because integration tests need this
mod shapers;
mod system_font_service;
mod system_font_service_proxy;

// These items are not meant to be part of the public API but are used for integration tests
pub use font::{
    BaselineSet, Font, FontFamilyDescriptor, FontGroup, FontMetrics, FontRef, FontSearchScope,
    LAST_RESORT_GLYPH_ADVANCE, PlatformFontMethods, ShapingFlags, ShapingOptions, TypographicMode,
};
pub use font_context::{
    CspViolationHandler, FinishedWebFontLoad, FontContext, FontContextWebFontMethods,
    NetworkTimingHandler, ScriptFont, WebFontDocumentContext,
};
pub use font_store::FontTemplates;
pub use fonts_traits::*;
pub use glyph::{GlyphInfo, ShapedText, ShapedTextSlice, ShapedTextSlicer, TrailingWhiteSpace};
use icu_locale_core::subtags::Language;
use malloc_size_of_derive::MallocSizeOf;
pub use platform::font_list::fallback_font_families;
pub(crate) use shapers::*;
pub use system_font_service::SystemFontService;
pub use system_font_service_proxy::SystemFontServiceProxy;
use unicode_properties::{EmojiStatus, UnicodeEmoji, emoji};

/// Whether or not font fallback selection prefers the emoji or text representation
/// of a character. If `None` then either presentation is acceptable.
#[derive(Clone, Copy, Debug, Eq, Hash, MallocSizeOf, PartialEq)]
pub(crate) enum EmojiPresentationPreference {
    None,
    Text,
    Emoji,
}

#[derive(Clone, Debug)]
pub struct FallbackFontSelectionOptions {
    pub(crate) character: char,
    pub(crate) presentation_preference: EmojiPresentationPreference,
    pub(crate) language: Language,
}

/// A language that decides about the shape of Chinese characters.
#[derive(Clone, Copy, Debug, Eq, MallocSizeOf, PartialEq)]
pub(crate) enum CjkLanguage {
    Japanese,
    Korean,
    SimplifiedChinese,
    TraditionalChinese,
}

impl CjkLanguage {
    /// Find the language for the value of a `lang` attribute.
    pub(crate) fn from_tag(tag: &str) -> Option<Self> {
        let mut subtags = tag.split(['-', '_']);
        let language = subtags.next()?;
        if language.eq_ignore_ascii_case("ja") {
            return Some(Self::Japanese);
        }
        if language.eq_ignore_ascii_case("ko") {
            return Some(Self::Korean);
        }
        if !language.eq_ignore_ascii_case("zh") {
            return None;
        }
        for subtag in subtags {
            if subtag.eq_ignore_ascii_case("Hans") {
                break;
            }
            if ["Hant", "TW", "HK", "MO"]
                .iter()
                .any(|traditional| subtag.eq_ignore_ascii_case(traditional))
            {
                return Some(Self::TraditionalChinese);
            }
        }
        Some(Self::SimplifiedChinese)
    }
}

impl Default for FallbackFontSelectionOptions {
    fn default() -> Self {
        Self {
            character: ' ',
            presentation_preference: EmojiPresentationPreference::None,
            language: Language::UNKNOWN,
        }
    }
}

impl FallbackFontSelectionOptions {
    pub fn new(character: char, next_character: Option<char>, language: Language) -> Self {
        let presentation_preference = match next_character {
            Some(next_character) if emoji::is_emoji_presentation_selector(next_character) => {
                EmojiPresentationPreference::Emoji
            },
            Some(next_character) if emoji::is_text_presentation_selector(next_character) => {
                EmojiPresentationPreference::Text
            },
            // Variation selectors above take priority even for ASCII. Digits,
            // # and * have the Emoji property but default to text presentation.
            _ if character.is_ascii() => match character {
                '0'..='9' | '#' | '*' => EmojiPresentationPreference::Text,
                _ => EmojiPresentationPreference::None,
            },
            _ => match character.emoji_status() {
                EmojiStatus::EmojiPresentation |
                EmojiStatus::EmojiPresentationAndModifierBase |
                EmojiStatus::EmojiPresentationAndEmojiComponent |
                EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent => {
                    EmojiPresentationPreference::Emoji
                },
                EmojiStatus::NonEmoji | EmojiStatus::NonEmojiButEmojiComponent => {
                    EmojiPresentationPreference::None
                },
                _ => EmojiPresentationPreference::Text,
            },
        };
        Self {
            character,
            presentation_preference,
            language,
        }
    }
}

pub(crate) fn float_to_fixed(before: usize, f: f64) -> i32 {
    ((1i32 << before) as f64 * f) as i32
}

pub(crate) fn fixed_to_float(before: usize, f: i32) -> f64 {
    f as f64 * 1.0f64 / ((1i32 << before) as f64)
}
