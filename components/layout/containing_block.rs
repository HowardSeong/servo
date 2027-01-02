/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use app_units::Au;
use malloc_size_of_derive::MallocSizeOf;
use num_traits::Zero;
use servo_arc::Arc as ServoArc;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::values::computed::TextBoxTrim;

use crate::geom::LogicalVec2;
use crate::sizing::SizeConstraint;
use crate::style_ext::{AspectRatio, PaddingBorderMargin};

/// Whether the block size of a containing block was affected by the percentage quirk.
/// If true, it means the actual block size is indefinite, but it has been overriden
/// with a definite amount, in order to resolve percentages in quirks mode.
/// <https://quirks.spec.whatwg.org/#the-percentage-height-calculation-quirk>
#[derive(Clone, Copy, Debug, Default, MallocSizeOf, PartialEq)]
pub(crate) struct HasQuirkyBlockSize(pub bool);

/// Represents the set of constraints that we use when computing the min-content
/// and max-content inline sizes of an element.
pub(crate) struct ConstraintSpace<'a> {
    pub maybe_quirky_block_size: SizeConstraint,
    pub has_quirky_block_size: HasQuirkyBlockSize,
    pub style: &'a ComputedValues,
    pub preferred_aspect_ratio: Option<AspectRatio>,
    /// The [`WritingMode`] used when calculating [`Self::preferred_aspect_ratio`] and
    /// [`Self::maybe_quirky_block_size`]. This is the writing mode of the containing block of the
    /// element we are calculating min-content and max-content inlines sizes for.
    pub containing_block_writing_mode: WritingMode,
}

impl<'a> ConstraintSpace<'a> {
    #[inline]
    pub fn new(
        block_size: SizeConstraint,
        style: &'a ComputedValues,
        preferred_aspect_ratio: Option<AspectRatio>,
        containing_block_writing_mode: WritingMode,
    ) -> Self {
        Self {
            maybe_quirky_block_size: block_size,
            has_quirky_block_size: HasQuirkyBlockSize(false),
            style,
            preferred_aspect_ratio,
            containing_block_writing_mode,
        }
    }

    #[inline]
    pub fn new_quirky(
        quirky_block_size: SizeConstraint,
        style: &'a ComputedValues,
        preferred_aspect_ratio: Option<AspectRatio>,
        containing_block_writing_mode: WritingMode,
    ) -> Self {
        Self {
            maybe_quirky_block_size: quirky_block_size,
            has_quirky_block_size: HasQuirkyBlockSize(true),
            style,
            preferred_aspect_ratio,
            containing_block_writing_mode,
        }
    }
}

#[inline]
fn inline_stretch_size(inline_size: Option<Au>, inline_pbm_sum: Au) -> Option<Au> {
    inline_size.map(|size| Au::zero().max(size - inline_pbm_sum))
}

#[inline]
fn block_stretch_size(
    maybe_quirky_block_size: Option<Au>,
    has_quirky_block_size: HasQuirkyBlockSize,
    block_pbm_sum: Au,
) -> Option<Au> {
    if has_quirky_block_size.0 {
        // The actual block size of the containing block is indefinite,
        // but the value was overridden in order to resolve percentages.
        // However, now we are resolving `stretch` instead of a percentage.
        return None;
    }
    maybe_quirky_block_size.map(|size| Au::zero().max(size - block_pbm_sum))
}

#[derive(Default)]
pub(crate) struct IndefiniteContainingBlockSize {
    pub inline_size: Option<Au>,
    pub maybe_quirky_block_size: Option<Au>,
    pub has_quirky_block_size: HasQuirkyBlockSize,
}

impl IndefiniteContainingBlockSize {
    #[inline]
    pub fn new(inline_size: Option<Au>, block_size: Option<Au>) -> Self {
        Self {
            inline_size,
            maybe_quirky_block_size: block_size,
            has_quirky_block_size: HasQuirkyBlockSize(false),
        }
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        if self.has_quirky_block_size.0 {
            None
        } else {
            self.maybe_quirky_block_size
        }
    }

    #[inline]
    pub fn as_logical_vec2(&self) -> LogicalVec2<Option<Au>> {
        LogicalVec2 {
            inline: self.inline_size,
            block: self.block_size(),
        }
    }
}

/// A variant of [`ContainingBlock`] that allows an indefinite inline size.
/// Useful for code that is shared for both layout (where we know the inline size
/// of the containing block) and intrinsic sizing (where we don't know it).
pub(crate) struct IndefiniteContainingBlock<'a> {
    pub size: IndefiniteContainingBlockSize,
    pub style: &'a ComputedValues,
}

impl IndefiniteContainingBlock<'_> {
    #[inline]
    pub fn block_stretch_size(&self, block_pbm_sum: Au) -> Option<Au> {
        block_stretch_size(
            self.size.maybe_quirky_block_size,
            self.size.has_quirky_block_size,
            block_pbm_sum,
        )
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        self.size.block_size()
    }

    #[inline]
    pub fn inline_stretch_size(&self, inline_pbm_sum: Au) -> Option<Au> {
        inline_stretch_size(self.size.inline_size, inline_pbm_sum)
    }

    #[inline]
    pub fn inline_size(&self) -> Option<Au> {
        self.size.inline_size
    }

    #[inline]
    pub fn maybe_quirky_block_size(&self) -> Option<Au> {
        self.size.maybe_quirky_block_size
    }

    #[inline]
    pub fn has_quirky_block_size(&self) -> bool {
        self.size.has_quirky_block_size.0
    }
}

impl From<&ContainingBlockSize> for IndefiniteContainingBlockSize {
    fn from(size: &ContainingBlockSize) -> Self {
        Self {
            inline_size: Some(size.inline_size),
            maybe_quirky_block_size: size.maybe_quirky_block_size.to_definite(),
            has_quirky_block_size: size.has_quirky_block_size,
        }
    }
}

impl<'a> From<&ConstraintSpace<'a>> for IndefiniteContainingBlock<'a> {
    fn from(constraint_space: &ConstraintSpace<'a>) -> Self {
        Self {
            size: IndefiniteContainingBlockSize {
                inline_size: None,
                maybe_quirky_block_size: constraint_space.maybe_quirky_block_size.to_definite(),
                has_quirky_block_size: constraint_space.has_quirky_block_size,
            },
            style: constraint_space.style,
        }
    }
}

impl<'a> From<&'_ ContainingBlock<'a>> for IndefiniteContainingBlock<'a> {
    fn from(containing_block: &ContainingBlock<'a>) -> Self {
        Self {
            size: (&containing_block.size).into(),
            style: containing_block.style,
        }
    }
}

impl<'a> From<&'_ DefiniteContainingBlock<'a>> for IndefiniteContainingBlock<'a> {
    fn from(containing_block: &DefiniteContainingBlock<'a>) -> Self {
        Self {
            size: IndefiniteContainingBlockSize {
                inline_size: Some(containing_block.size.inline),
                maybe_quirky_block_size: Some(containing_block.size.block),
                has_quirky_block_size: HasQuirkyBlockSize(false),
            },
            style: containing_block.style,
        }
    }
}

#[derive(Clone, Debug, MallocSizeOf, PartialEq)]
pub(crate) struct ContainingBlockSize {
    pub inline_size: Au,
    pub maybe_quirky_block_size: SizeConstraint,
    pub has_quirky_block_size: HasQuirkyBlockSize,
    /// The sides where an ancestor trims the contents. This is not a size, but like these it is an
    /// input of the layout of the contents, which has to be the same for using a cached layout.
    pub text_box_trim: TextBoxTrimSides,
}

/// On which sides to trim the contents, see
/// <https://drafts.csswg.org/css-inline-3/#propdef-text-box-trim>.
#[derive(Clone, Copy, Debug, Default, MallocSizeOf, PartialEq)]
pub(crate) struct TextBoxTrimSides {
    pub start: bool,
    pub end: bool,
    /// Whether the style of the containing block itself is already taken into account.
    pub includes_own_style: bool,
}

impl TextBoxTrimSides {
    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.start && !self.end
    }
}

impl ContainingBlockSize {
    /// Get the size of a containing block that only has another inline size.
    #[inline]
    pub fn with_inline_size(&self, inline_size: Au) -> Self {
        Self {
            inline_size,
            ..self.clone()
        }
    }

    #[inline]
    pub fn new(inline_size: Au, block_size: SizeConstraint) -> Self {
        Self {
            inline_size,
            maybe_quirky_block_size: block_size,
            has_quirky_block_size: HasQuirkyBlockSize(false),
            text_box_trim: TextBoxTrimSides::default(),
        }
    }

    #[inline]
    pub fn new_quirky(inline_size: Au, quirky_block_size: SizeConstraint) -> Self {
        Self {
            inline_size,
            maybe_quirky_block_size: quirky_block_size,
            has_quirky_block_size: HasQuirkyBlockSize(true),
            text_box_trim: TextBoxTrimSides::default(),
        }
    }

    /// Trim the contents of a box on the sides where the box itself is trimmed, unless there is
    /// padding or a border in between.
    pub fn with_text_box_trim_of(mut self, outer: &Self, pbm: &PaddingBorderMargin) -> Self {
        let has_edge = |padding: Au, border: Au| !padding.is_zero() || !border.is_zero();
        let trim = outer.text_box_trim;
        self.text_box_trim = TextBoxTrimSides {
            start: trim.start && !has_edge(pbm.padding.block_start, pbm.border.block_start),
            end: trim.end && !has_edge(pbm.padding.block_end, pbm.border.block_end),
            includes_own_style: false,
        };
        self
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        if self.has_quirky_block_size.0 {
            None
        } else {
            self.maybe_quirky_block_size.to_definite()
        }
    }
}

pub(crate) struct ContainingBlock<'a> {
    pub size: ContainingBlockSize,
    pub style: &'a ComputedValues,
}

impl<'a> ContainingBlock<'a> {
    /// The sides where the contents are trimmed, either by this box or by an ancestor.
    #[inline]
    pub fn text_box_trim(&self) -> TextBoxTrimSides {
        let own = self.style.get_text().text_box_trim;
        let outer = self.size.text_box_trim;
        if outer.includes_own_style {
            return outer;
        }
        TextBoxTrimSides {
            start: outer.start || own.contains(TextBoxTrim::TRIM_START),
            end: outer.end || own.contains(TextBoxTrim::TRIM_END),
            includes_own_style: true,
        }
    }

    /// The same containing block with other trimmed sides, for laying out a part of the contents.
    pub fn with_text_box_trim(&self, text_box_trim: TextBoxTrimSides) -> Self {
        Self {
            size: ContainingBlockSize {
                text_box_trim,
                ..self.size.clone()
            },
            style: self.style,
        }
    }

    #[inline]
    pub fn inline_size(&self) -> Au {
        self.size.inline_size
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        self.size.block_size()
    }

    #[inline]
    pub fn maybe_quirky_block_size(&self) -> SizeConstraint {
        self.size.maybe_quirky_block_size
    }

    #[inline]
    pub fn inline_stretch_size(&self, inline_pbm_sum: Au) -> Option<Au> {
        inline_stretch_size(Some(self.size.inline_size), inline_pbm_sum)
    }

    #[inline]
    pub fn block_stretch_size(&self, block_pbm_sum: Au) -> Option<Au> {
        block_stretch_size(
            self.size.maybe_quirky_block_size.to_definite(),
            self.size.has_quirky_block_size,
            block_pbm_sum,
        )
    }

    #[inline]
    pub fn has_quirky_block_size(&self) -> bool {
        self.size.has_quirky_block_size.0
    }
}

pub(crate) struct DefiniteContainingBlock<'a> {
    pub size: LogicalVec2<Au>,
    pub style: &'a ServoArc<ComputedValues>,
}

impl<'a> From<&'_ DefiniteContainingBlock<'a>> for ContainingBlock<'a> {
    fn from(definite: &DefiniteContainingBlock<'a>) -> Self {
        ContainingBlock {
            size: ContainingBlockSize {
                inline_size: definite.size.inline,
                maybe_quirky_block_size: SizeConstraint::Definite(definite.size.block),
                has_quirky_block_size: HasQuirkyBlockSize(false),
                text_box_trim: TextBoxTrimSides::default(),
            },
            style: definite.style,
        }
    }
}
