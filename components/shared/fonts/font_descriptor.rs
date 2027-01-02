/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::{Deref, RangeInclusive};

use malloc_size_of_derive::MallocSizeOf;
use serde::{Deserialize, Serialize};
use style::computed_values::font_optical_sizing::T as FontOpticalSizing;
use style::computed_values::font_variant_caps::T as FontVariantCaps;
use style::font_face::{
    ComputedFontStyleRange, ComputedFontWeightRange, ComputedFontWidthRange, Descriptors,
    FontStyleRange, FontWeightRange, FontWidthRange,
};
use style::properties::style_structs::Font as FontStyleStruct;
use style::stylesheets::FontFaceRule;
use style::values::computed::{
    Au, FontStyle, FontSynthesis, FontSynthesisStyle, FontWeight, FontWidth,
};
use style::values::specified::font::MetricsOverride;
use webrender_api::FontVariation;

/// `FontDescriptor` describes the parameters of a `Font`. It represents rendering a given font
/// template at a particular size, with a particular font-variant-caps applied, etc. This contrasts
/// with `FontTemplateDescriptor` in that the latter represents only the parameters inherent in the
/// font data (weight, stretch, etc.).
#[derive(Clone, Debug, Deserialize, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct FontDescriptor {
    pub weight: FontWeight,
    pub width: FontWidth,
    pub style: FontStyle,
    pub variant: FontVariantCaps,
    pub pt_size: Au,
    /// The value of the `@font-variation-settings` property.
    ///
    /// This does not include synthesized variations from `font-style`, `font-stretch` etc.
    pub variation_settings: Vec<FontVariation>,
    pub synthesis_weight: FontSynthesis,
    pub synthesis_style: FontSynthesisStyle,
    pub synthesis_small_caps: FontSynthesis,
    pub optical_sizing: FontOpticalSizing,
    /// The number of device pixels in a CSS pixel. The metrics of the lines are whole device pixels.
    pub device_pixel_ratio: Au,
    /// The changes of a `@font-face` rule to the size and the metrics of its font. `pt_size`
    /// already includes the change of the size.
    pub overrides: FontOverrides,
}

impl Eq for FontDescriptor {}

impl FontDescriptor {
    /// Apply the changes of the `@font-face` rule of a font, unless this is already done.
    pub fn apply_overrides(&mut self, overrides: &FontOverrides) {
        if self.overrides == *overrides {
            return;
        }
        if let Some(size) = &overrides.size {
            self.pt_size = size.of(self.pt_size);
        }
        self.overrides = overrides.clone();
    }

    /// Round a length to whole device pixels.
    pub fn round_to_device_pixels(&self, length: Au) -> Au {
        self.map_device_pixels(length, f64::round)
    }

    /// Round a length down to whole device pixels.
    pub fn floor_to_device_pixels(&self, length: Au) -> Au {
        self.map_device_pixels(length, f64::floor)
    }

    fn map_device_pixels(&self, length: Au, round: impl Fn(f64) -> f64) -> Au {
        let ratio = self.device_pixel_ratio.to_f64_px();
        Au::from_f64_px(round(length.to_f64_px() * ratio) / ratio)
    }
}

impl<'a> From<&'a FontStyleStruct> for FontDescriptor {
    fn from(style: &'a FontStyleStruct) -> Self {
        let variation_settings = &style.font_variation_settings.0;
        let variation_settings = variation_settings
            .into_iter()
            .map(|setting| FontVariation {
                tag: setting.tag.0,
                value: setting.value,
            })
            .collect();
        FontDescriptor {
            weight: style.font_weight,
            width: style.font_width,
            style: style.font_style,
            variant: style.font_variant_caps,
            pt_size: Au::from_f32_px(style.font_size.computed_size().px()),
            variation_settings,
            synthesis_weight: style.font_synthesis_weight,
            synthesis_style: style.font_synthesis_style,
            synthesis_small_caps: style.font_synthesis_small_caps,
            optical_sizing: style.font_optical_sizing,
            device_pixel_ratio: Au::from_px(1),
            overrides: FontOverrides::default(),
        }
    }
}

/// A factor that can be a part of the key of a cache.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct FontFactor(u32);

impl FontFactor {
    fn new(factor: f32) -> Self {
        Self(factor.to_bits())
    }

    /// The length that is this part of the given one.
    pub fn of(self, length: Au) -> Au {
        au_rounded_down(length.to_f64_px() * f64::from(f32::from_bits(self.0)))
    }
}

/// Convert a number of pixels without reaching the next half pixel, as that would change the
/// result of rounding to whole pixels. Tiny errors of the calculation are ignored.
pub fn au_rounded_down(pixels: f64) -> Au {
    Au((pixels * f64::from(Au::from_px(1).0) + 0.01).floor() as i32)
}

/// The descriptors of a `@font-face` rule that change the size and the metrics of the font.
#[derive(Clone, Debug, Default, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct FontOverrides {
    /// <https://drafts.csswg.org/css-fonts-5/#size-adjust-desc>
    pub size: Option<FontFactor>,
    /// <https://drafts.csswg.org/css-fonts/#font-metrics-override-desc>
    pub ascent: Option<FontFactor>,
    pub descent: Option<FontFactor>,
    pub line_gap: Option<FontFactor>,
}

impl From<&Descriptors> for FontOverrides {
    fn from(descriptors: &Descriptors) -> Self {
        let metric = |value: &Option<MetricsOverride>| {
            // A negative value stands for `normal`.
            let factor = value.as_ref()?.compute()?.0;
            (factor >= 0.).then(|| FontFactor::new(factor))
        };
        Self {
            size: descriptors
                .size_adjust
                .as_ref()
                .and_then(|size| size.compute())
                .map(|size| size.0)
                .filter(|size| *size != 1.)
                .map(FontFactor::new),
            ascent: metric(&descriptors.ascent_override),
            descent: metric(&descriptors.descent_override),
            line_gap: metric(&descriptors.line_gap_override),
        }
    }
}

/// This data structure represents the various optional descriptors that can be
/// applied to a `@font-face` rule in CSS. These are used to create a [`FontTemplate`]
/// from the given font data used as the source of the `@font-face` rule. If values
/// like weight, stretch, and style are not specified they are initialized based
/// on the contents of the font itself.
#[derive(Clone, Debug, Default, Deserialize, MallocSizeOf, Serialize)]
pub struct CSSFontFaceDescriptors {
    pub family_name: LowercaseFontFamilyName,
    pub weight: Option<ComputedFontWeightRange>,
    pub width: Option<ComputedFontWidthRange>,
    pub style: Option<ComputedFontStyleRange>,
    pub unicode_range: Option<Vec<RangeInclusive<u32>>>,
    pub overrides: FontOverrides,
}

impl CSSFontFaceDescriptors {
    pub fn new(family_name: &str) -> Self {
        CSSFontFaceDescriptors {
            family_name: family_name.into(),
            ..Default::default()
        }
    }
}

impl From<&Descriptors> for CSSFontFaceDescriptors {
    fn from(descriptors: &Descriptors) -> Self {
        let family_name = descriptors
            .font_family
            .as_ref()
            .expect("Expected rule to contain a font family.")
            .name
            .clone();
        let weight = descriptors
            .font_weight
            .as_ref()
            .and_then(FontWeightRange::compute);
        let width = descriptors
            .font_width
            .as_ref()
            .and_then(FontWidthRange::compute);
        let style = descriptors
            .font_style
            .as_ref()
            .and_then(FontStyleRange::compute);
        let unicode_range = descriptors
            .unicode_range
            .as_ref()
            .map(|ranges| ranges.iter().map(|range| range.start..=range.end).collect());

        CSSFontFaceDescriptors {
            family_name: family_name.into(),
            weight,
            width,
            style,
            unicode_range,
            overrides: descriptors.into(),
        }
    }
}

impl From<&FontFaceRule> for CSSFontFaceDescriptors {
    fn from(rule: &FontFaceRule) -> Self {
        (&rule.descriptors).into()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, Hash, MallocSizeOf, PartialEq, Serialize)]
pub struct LowercaseFontFamilyName {
    inner: String,
}

impl<T: AsRef<str>> From<T> for LowercaseFontFamilyName {
    fn from(value: T) -> Self {
        LowercaseFontFamilyName {
            inner: value.as_ref().to_lowercase(),
        }
    }
}

impl Deref for LowercaseFontFamilyName {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        &self.inner
    }
}

impl std::fmt::Display for LowercaseFontFamilyName {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}
