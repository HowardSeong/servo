/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::fmt::{Debug, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};

use app_units::Au;
use atomic_refcell::{AtomicRef, AtomicRefCell};
use layout_api::LayoutDamage;
use malloc_size_of_derive::MallocSizeOf;
use servo_arc::Arc as ServoArc;
use style::computed_values::position::T as Position;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style::values::specified::TextAlignKeyword;
use style::values::specified::align::AlignFlags;

use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, HasQuirkyBlockSize,
};
use crate::context::LayoutContext;
use crate::dom::{LayoutBox, WeakLayoutBox};
use crate::flexbox::CachedFlexItem;
use crate::flow::CollapsibleWithParentStartMargin;
use crate::flow::float::{SequentialLayoutRecord, SequentialLayoutState};
use crate::formatting_contexts::Baselines;
use crate::fragment_tree::{
    BaseFragmentInfo, BoxFragment, CollapsedBlockMargins, Fragment, FragmentChildren,
    FragmentStatus, SpecificLayoutInfo, WithLogicalRect,
};
use crate::geom::{LogicalRect, LogicalSides1D};
use crate::positioned::{PositioningContext, relative_adjustement};
use crate::sizing::{ComputeInlineContentSizes, InlineContentSizesResult, SizeConstraint};
use crate::traversal::ElementDamageSet;

/// A box tree node that handles containing information about style and the original DOM
/// node or pseudo-element that it is based on. This also handles caching of layout values
/// such as the inline content sizes to avoid recalculating these values during layout
/// passes.
///
/// In the future, this will hold layout results to support incremental layout.
#[derive(MallocSizeOf)]
pub(crate) struct LayoutBoxBase {
    pub base_fragment_info: BaseFragmentInfo,
    pub style: ServoArc<ComputedValues>,
    pub cached_inline_content_size:
        AtomicRefCell<Option<Box<(SizeConstraint, HasQuirkyBlockSize, InlineContentSizesResult)>>>,
    pub outer_inline_content_sizes_depend_on_content: AtomicBool,

    /// The cached layout results for this [`LayoutBoxBase`]. These are either cached
    /// independent formatting context results or a cached block layout for use within
    /// a block flow.
    cached_layout_result: AtomicRefCell<Option<LayoutResultAndInputs>>,

    /// Whether or not the cached layout result for this [`LayoutBoxBase`] is dirty.
    /// This flag is used to preserve the cache when it can be used to do a faster
    /// layout, but cannot be reused directly.
    cached_layout_result_dirty: AtomicBool,

    /// Whether the contents of this box may have changed since they were last laid out. Unlike
    /// [`Self::cached_layout_result_dirty`], this is not set if only an ancestor has changed.
    contents_changed: AtomicBool,

    /// A count of the number of boxes are in this box's subtree (including itself).
    /// This is used as a heuristic to know when to perform parallel layout.
    subtree_size: AtomicU32,

    /// The inline size of the containing block when this box was last laid out as one of
    /// several siblings. Like [`Self::subtree_size`], this only decides whether to split
    /// the layout of those siblings between threads.
    last_containing_inline_size: AtomicI32,

    pub fragments: AtomicRefCell<Vec<Fragment>>,
    pub parent_box: Option<WeakLayoutBox>,
}

impl LayoutBoxBase {
    pub(crate) fn new(
        base_fragment_info: BaseFragmentInfo,
        style: ServoArc<ComputedValues>,
    ) -> Self {
        Self {
            base_fragment_info,
            style,
            cached_inline_content_size: AtomicRefCell::default(),
            outer_inline_content_sizes_depend_on_content: AtomicBool::new(true),
            cached_layout_result: AtomicRefCell::default(),
            cached_layout_result_dirty: AtomicBool::default(),
            contents_changed: AtomicBool::default(),
            subtree_size: AtomicU32::default(),
            last_containing_inline_size: AtomicI32::new(i32::MIN),
            fragments: AtomicRefCell::default(),
            parent_box: None,
        }
    }

    /// Set the subtree size on this [`LayoutBoxBase`]. This should be done once
    /// box construction knows how many boxes are in this box's subtree.
    pub(crate) fn set_subtree_size(&self, size: usize) {
        self.subtree_size
            .store(size.try_into().unwrap_or(u32::MAX), Ordering::Relaxed);
    }

    pub(crate) fn subtree_size(&self) -> usize {
        self.subtree_size.load(Ordering::Relaxed) as usize
    }

    /// The expected amount of work to lay out this box, or zero when its cached layout will
    /// most likely be used. Without this, a change to one of many siblings looks like enough
    /// work for several threads.
    pub(crate) fn layout_job_size(&self, containing_inline_size: Au) -> usize {
        let is_same_size = self.last_containing_inline_size.load(Ordering::Relaxed) ==
            containing_inline_size.0;
        if is_same_size && !self.has_dirty_layout_result() {
            return 0;
        }
        self.subtree_size()
    }

    pub(crate) fn set_last_containing_inline_size(&self, size: Au) {
        self.last_containing_inline_size
            .store(size.0, Ordering::Relaxed);
    }

    /// The expected amount of work to find the inline content sizes of this box, or zero when
    /// they are cached.
    pub(crate) fn inline_content_size_job_size(&self) -> usize {
        if self.cached_inline_content_size.borrow().is_some() {
            return 0;
        }
        self.subtree_size()
    }

    /// Get the inline content sizes of a box tree node that extends this [`LayoutBoxBase`], fetch
    /// the result from a cache when possible.
    pub(crate) fn inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        constraint_space: &ConstraintSpace,
        layout_box: &impl ComputeInlineContentSizes,
    ) -> InlineContentSizesResult {
        let mut cache = self.cached_inline_content_size.borrow_mut();
        if let Some(cached_inline_content_size) = cache.as_ref() {
            let (previous_cb_maybe_quirky_block_size, had_quirky_block_size, result) =
                **cached_inline_content_size;
            if !result.depends_on_block_constraints ||
                (previous_cb_maybe_quirky_block_size == constraint_space.maybe_quirky_block_size &&
                    had_quirky_block_size == constraint_space.has_quirky_block_size)
            {
                return result;
            }
            // TODO: Should we keep multiple caches for various block sizes?
        }

        let result =
            layout_box.compute_inline_content_sizes_with_fixup(layout_context, constraint_space);
        *cache = Some(Box::new((
            constraint_space.maybe_quirky_block_size,
            constraint_space.has_quirky_block_size,
            result,
        )));
        result
    }

    pub(crate) fn fragments(&self) -> AtomicRef<'_, Vec<Fragment>> {
        self.fragments.borrow()
    }

    pub(crate) fn add_fragment(&self, fragment: Fragment) {
        self.fragments.borrow_mut().push(fragment);
    }

    pub(crate) fn set_fragment(&self, fragment: Fragment) {
        let mut fragments = self.fragments.borrow_mut();
        // A block typically keeps one fragment across many reflows. Reuse
        // its slot, but release larger allocations left by fragmented boxes.
        if fragments.capacity() == 1 {
            fragments.clear();
            fragments.push(fragment);
        } else {
            *fragments = vec![fragment];
        }
    }

    /// Set the fragments of a box that continues in several columns. The layout cache still has
    /// its original fragment, so the contents have to be visited again to restore theirs.
    pub(crate) fn set_fragments_of_split_box(&self, fragments: Vec<Fragment>) {
        *self.fragments.borrow_mut() = fragments;
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
    }

    pub(crate) fn clear_fragments(&self) {
        self.fragments.borrow_mut().clear();
    }

    /// Clear all resulting fragments and dirty and fragment caches. Resulting fragments are
    /// used for layout queries and fragment caches are used for incremental layout.
    pub(crate) fn clear_fragments_and_dirty_fragment_cache(&self) {
        self.clear_fragments();
        self.mark_layout_result_dirty();
    }

    pub(crate) fn contents_changed(&self) -> bool {
        self.contents_changed.load(Ordering::Relaxed)
    }

    /// Note that the current contents of this box have been laid out.
    pub(crate) fn set_contents_laid_out(&self) {
        self.contents_changed.store(false, Ordering::Relaxed);
    }

    pub(crate) fn repair_style(&mut self, new_style: &ServoArc<ComputedValues>) {
        if let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) =
            &mut *self.cached_layout_result.borrow_mut()
        {
            cache.grid_measurements = None;
            if !ServoArc::ptr_eq(&self.style, new_style) {
                cache.flex_item = None;
            }
        }
        self.style = new_style.clone();
        for fragment in self.fragments.borrow().iter() {
            fragment.repair_style(new_style);
        }
    }

    pub(crate) fn parent_box(&self) -> Option<LayoutBox> {
        self.parent_box.as_ref().and_then(WeakLayoutBox::upgrade)
    }

    /// Clear fragment layout caches on this base, depending on upward flowing damage, but
    /// *do not* clear its resulting fragment. The layout cache itself is always cleared,
    /// but the inline content size cache is cleared conditionally.
    ///
    /// Returns true is this [`LayoutBoxBase`] propagates `RecomputeInlineContentSizes`
    /// and false otherwise.
    pub(crate) fn invalidate_caches(&self, damage_set: &ElementDamageSet) -> bool {
        if damage_set.subtree_changed {
            self.contents_changed.store(true, Ordering::Relaxed);
        }
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
        if !damage_set.on_element.is_empty() ||
            damage_set
                .from_children
                .contains(LayoutDamage::RecomputeInlineContentSizes)
        {
            *self.cached_inline_content_size.borrow_mut() = None;
        }

        // When a block container has a mix of inline-level and block-level contents, the
        // inline-level ones are wrapped inside an anonymous block associated with the
        // block container. The anonymous block has an `auto` size, so its intrinsic
        // contribution depends on content, but it can't affect the intrinsic size of
        // ancestors if the block container is sized extrinsically.
        //
        // If the intrinsic contributions of this node depend on content, we will need to
        // clear the cached intrinsic sizes of the parent. But if the contributions are
        // purely extrinsic, then the intrinsic sizes of the ancestors won't be affected,
        // and we can keep the cache.
        !self.base_fragment_info.is_anonymous() &&
            self.outer_inline_content_sizes_depend_on_content
                .load(Ordering::Relaxed)
    }

    /// Clear fragment layout caches on this base, depending on upward flowing damage, and
    /// also clear its resulting fragment. The layout cache itself is always cleared, but
    /// the inline content size cache is cleared conditionally.
    ///
    /// Returns true is this [`LayoutBoxBase`] propagates `RecomputeInlineContentSizes`
    /// and false otherwise.
    pub(crate) fn invalidate_caches_for_fragment_tree_layout(
        &self,
        damage_set: &ElementDamageSet,
    ) -> bool {
        self.clear_fragments();
        self.invalidate_caches(damage_set)
    }

    // Store size-only answers on the existing fragment cache entry. A dirty
    // entry is never read, and replacing the layout drops its measurements.
    pub(crate) fn grid_measurement(
        &self,
        inputs: taffy::LayoutInput,
        parent: &ContainingBlock<'_>,
        store: Option<taffy::Size<f32>>,
    ) -> Option<taffy::Size<f32>> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return None;
        }
        let mut cached = self.cached_layout_result.borrow_mut();
        let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) = &mut *cached else {
            return None;
        };
        let measurements = &mut cache.grid_measurements;
        let matches_parent = measurements.as_ref().is_some_and(|saved| {
            saved.parent_size == parent.size && saved.writing_mode == parent.style.writing_mode
        });
        if !matches_parent {
            if store.is_none() {
                return None;
            }
            *measurements = Some(Box::new(GridMeasurements {
                parent_size: parent.size.clone(),
                writing_mode: parent.style.writing_mode,
                inline: None,
                constrained_inline: None,
                block: None,
            }));
        }
        let saved = measurements.as_mut()?;
        let slot = match inputs.axis {
            taffy::RequestedAxis::Horizontal if inputs.known_dimensions.height.is_some() =>
                &mut saved.constrained_inline,
            taffy::RequestedAxis::Horizontal => &mut saved.inline,
            taffy::RequestedAxis::Vertical => &mut saved.block,
            taffy::RequestedAxis::Both => return None,
        };
        if let Some(size) = store {
            *slot = Some(GridMeasurement {
                inputs,
                width: size.width,
                height: size.height,
            });
            return None;
        }
        let entry = slot.as_ref()?;
        (entry.inputs == inputs).then_some(taffy::Size {
            width: entry.width,
            height: entry.height,
        })
    }

    pub(crate) fn cached_content_block_size_under_default_constraint_if_applicable(
        &self,
        inline_size: Au,
    ) -> Option<Au> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return None;
        }

        let cache = self.cached_layout_result.borrow();
        let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) = &*cache else {
            return None;
        };

        let cache = &**cache;
        if !cache.applicable_for_inline_size(inline_size) ||
            !cache
                .containing_block_for_children_size
                .text_box_trim
                .is_empty()
        {
            return None;
        }

        cache.content_block_size_under_default_constraint
    }

    /// Attempts to retrieve the cached layout results. In case of error (the cache is empty,
    /// dirty, or the value isn't suitable) it provides the cached content block size that
    /// we would get under a default constraint, if applicable.
    pub(crate) fn cached_independent_formatting_context_layout_if_applicable(
        &self,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock<'_>,
    ) -> Result<IndependentFormattingContextLayoutResult, Option<Au>> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return Err(None);
        }

        let cache = self.cached_layout_result.borrow();
        let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) = &*cache else {
            return Err(None);
        };

        let cache = &**cache;
        if !cache.applicable_for_inline_size(containing_block_for_children.inline_size()) ||
            cache.containing_block_for_children_size.text_box_trim !=
                containing_block_for_children.size.text_box_trim
        {
            return Err(None);
        }
        if !cache.applicable_for_block_size(
            containing_block_for_children.maybe_quirky_block_size(),
            containing_block_for_children.size.has_quirky_block_size,
        ) {
            return Err(cache.content_block_size_under_default_constraint);
        }

        positioning_context.append(cache.positioning_context.clone());
        Ok(cache.result.clone())
    }

    pub(crate) fn has_dirty_layout_result(&self) -> bool {
        self.cached_layout_result_dirty.load(Ordering::Relaxed)
    }

    pub(crate) fn mark_layout_result_dirty(&self) {
        self.contents_changed.store(true, Ordering::Relaxed);
        self.cached_layout_result_dirty
            .store(true, Ordering::Relaxed);
    }

    /// Take the outdated result of a layout that had the same containing block and hoisted
    /// no positioned descendants. The caller must know which parts of it are still valid.
    pub(crate) fn take_dirty_layout_result(
        &self,
        containing_block_for_children: &ContainingBlock<'_>,
    ) -> Option<IndependentFormattingContextLayoutResult> {
        if !self.has_dirty_layout_result() {
            return None;
        }
        let mut cache = self.cached_layout_result.borrow_mut();
        if !matches!(&*cache, Some(LayoutResultAndInputs::IndependentFormattingContext(cache))
            if cache.containing_block_for_children_size == containing_block_for_children.size &&
                cache.positioning_context.is_empty())
        {
            return None;
        }
        match cache.take() {
            Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) => Some(cache.result),
            _ => None,
        }
    }

    pub(crate) fn cache_independent_formatting_context_layout(
        &self,
        containing_block_for_children: &ContainingBlock<'_>,
        child_positioning_context: &PositioningContext,
        content_block_size_under_default_constraint: Option<Au>,
        result: &IndependentFormattingContextLayoutResult,
    ) {
        self.cached_layout_result_dirty
            .store(false, Ordering::Relaxed);
        let mut result_and_inputs = IndependentFormattingContextLayoutResultAndInputs {
            grid_measurements: None,
            block_level: None,
            flex_item: None,
            result: result.clone(),
            positioning_context: child_positioning_context.clone(),
            containing_block_for_children_size: containing_block_for_children.size.clone(),
            content_block_size_under_default_constraint,
        };
        if content_block_size_under_default_constraint.is_none() &&
            result_and_inputs.applicable_for_block_size(
                SizeConstraint::default(),
                HasQuirkyBlockSize::default(),
            )
        {
            result_and_inputs.content_block_size_under_default_constraint =
                Some(result.content_block_size);
        }
        *self.cached_layout_result.borrow_mut() = Some(
            LayoutResultAndInputs::IndependentFormattingContext(Box::new(result_and_inputs)),
        );
    }

    /// Get the [`CachedFlexItem`] of this box, if its last layout is still valid.
    pub(crate) fn cached_flex_item(&self) -> Option<AtomicRef<'_, CachedFlexItem>> {
        if self.has_dirty_layout_result() {
            return None;
        }
        self.cached_flex_item_ignoring_changes()
    }

    /// Get the [`CachedFlexItem`] of this box, even if its contents have changed since.
    pub(crate) fn cached_flex_item_ignoring_changes(
        &self,
    ) -> Option<AtomicRef<'_, CachedFlexItem>> {
        AtomicRef::filter_map(self.cached_layout_result.borrow(), |cache| match cache {
            Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) => {
                cache.flex_item.as_deref()
            },
            _ => None,
        })
    }

    /// Like [`Self::cached_independent_formatting_context_layout_if_applicable`] for a box with
    /// a [`CachedFlexItem`], but without copying the list of fragments.
    pub(crate) fn cached_flex_item_layout_without_contents(
        &self,
        size: &ContainingBlockSize,
    ) -> Option<IndependentFormattingContextLayoutResult> {
        if self.has_dirty_layout_result() {
            return None;
        }
        let cache = self.cached_layout_result.borrow();
        let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) = &*cache else {
            return None;
        };
        if cache.flex_item.is_none() || !cache.applicable_for_size(size) {
            return None;
        }
        Some(IndependentFormattingContextLayoutResult {
            fragments: FragmentChildren::default(),
            specific_layout_info: None,
            content_block_size: cache.result.content_block_size,
            collapsible_margins_in_children: cache.result.collapsible_margins_in_children.clone(),
            content_inline_size_for_table: cache.result.content_inline_size_for_table,
            baselines: cache.result.baselines,
            depends_on_block_constraints: cache.result.depends_on_block_constraints,
        })
    }

    /// Keep the sizes and the fragment that this box got as a flex item, whose contents were laid
    /// out with the given containing block size.
    pub(crate) fn cache_flex_item(
        &self,
        size: &ContainingBlockSize,
        flex_item: impl FnOnce() -> CachedFlexItem,
    ) {
        let is_dirty = self.has_dirty_layout_result();
        if let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) =
            &mut *self.cached_layout_result.borrow_mut()
        {
            let may_reuse = !is_dirty &&
                cache.positioning_context.is_empty() &&
                cache.applicable_for_size(size);
            cache.flex_item = may_reuse.then(|| Box::new(flex_item()));
        }
    }

    /// Get the fragment of this in-flow block-level box from its last layout, if that had the
    /// same inputs.
    pub(crate) fn cached_block_level_fragment_if_applicable(
        &self,
        containing_block: &ContainingBlock,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
        sequential_layout_state: Option<&mut SequentialLayoutState>,
    ) -> Option<WithLogicalRect<Arc<BoxFragment>>> {
        if self.cached_layout_result_dirty.load(Ordering::Relaxed) {
            return None;
        }

        let cached_layout_result = self.cached_layout_result.borrow();
        let result = match &*cached_layout_result {
            Some(LayoutResultAndInputs::SameFormattingContextBlock(result)) => result,
            Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) => {
                cache.block_level.as_ref()?
            },
            None => return None,
        };

        if result.containing_block_size != containing_block.size ||
            result.containing_block_writing_mode != containing_block.style.writing_mode ||
            result.containing_block_justify_items !=
                containing_block.style.get_justify_items().computed.0.0 ||
            result.containing_block_text_align != *containing_block.style.get_text_align() ||
            result.collapsible_with_parent_start_margin != collapsible_with_parent_start_margin ||
            result.ignore_block_margins_for_stretch != ignore_block_margins_for_stretch ||
            result.has_inline_parent != has_inline_parent
        {
            return None;
        }

        match (sequential_layout_state, &result.sequential_layout_record) {
            (Some(state), Some(record)) if state.matches_record(record) => {
                state.apply_record(record)
            },
            (None, None) => {},
            _ => return None,
        }

        let fragment = result.result.box_fragment.clone();
        let mut logical_rect = result.result.original_logical_rect;
        if self.style.get_box().position == Position::Relative {
            let relative_adjustement = relative_adjustement(&self.style, containing_block);
            logical_rect.start_corner += relative_adjustement;
        }

        Some(WithLogicalRect::new(fragment, logical_rect))
    }

    /// Keep or clear the fragment that this independent formatting context got as an in-flow
    /// block-level box. It has to be cleared after a layout that can't be reused, because only
    /// the fragments in [`Self::fragments`] are updated when the style changes.
    pub(crate) fn cache_independent_block_level_fragment(
        &self,
        containing_block: &ContainingBlock,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
        fragment: Option<WithLogicalRect<Arc<BoxFragment>>>,
    ) {
        if let Some(LayoutResultAndInputs::IndependentFormattingContext(cache)) =
            &mut *self.cached_layout_result.borrow_mut()
        {
            cache.block_level = fragment.map(|fragment| {
                self.block_level_result_and_inputs(
                    containing_block,
                    None,
                    ignore_block_margins_for_stretch,
                    has_inline_parent,
                    fragment,
                    None,
                )
            });
        }
    }

    pub(crate) fn cache_same_formatting_context_block_layout(
        &self,
        containing_block: &ContainingBlock,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
        fragment: WithLogicalRect<Arc<BoxFragment>>,
        sequential_layout_record: Option<SequentialLayoutRecord>,
    ) {
        self.cached_layout_result_dirty
            .store(false, Ordering::Relaxed);
        *self.cached_layout_result.borrow_mut() =
            Some(LayoutResultAndInputs::SameFormattingContextBlock(
                self.block_level_result_and_inputs(
                    containing_block,
                    collapsible_with_parent_start_margin,
                    ignore_block_margins_for_stretch,
                    has_inline_parent,
                    fragment,
                    sequential_layout_record,
                ),
            ));
    }

    fn block_level_result_and_inputs(
        &self,
        containing_block: &ContainingBlock,
        collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
        ignore_block_margins_for_stretch: LogicalSides1D<bool>,
        has_inline_parent: bool,
        fragment: WithLogicalRect<Arc<BoxFragment>>,
        sequential_layout_record: Option<SequentialLayoutRecord>,
    ) -> Box<SameFormattingContextBlockLayoutResultAndInputs> {
        let mut original_logical_rect = fragment.logical_rect;
        if self.style.get_box().position == Position::Relative {
            let relative_adjustement = relative_adjustement(&self.style, containing_block);
            original_logical_rect.start_corner -= relative_adjustement;
        }

        Box::new(SameFormattingContextBlockLayoutResultAndInputs {
            result: SameFormattingContextBlockLayoutResult {
                box_fragment: fragment.fragment,
                original_logical_rect,
            },
            containing_block_size: containing_block.size.clone(),
            containing_block_writing_mode: containing_block.style.writing_mode,
            containing_block_justify_items: containing_block
                .style
                .get_justify_items()
                .computed
                .0
                .0,
            containing_block_text_align: *containing_block.style.get_text_align(),
            collapsible_with_parent_start_margin,
            ignore_block_margins_for_stretch,
            has_inline_parent,
            sequential_layout_record: sequential_layout_record.map(Box::new),
        })
    }

    pub(crate) fn clear_scrollable_overflow_all_on_fragments(&self) {
        for fragment in self.fragments.borrow().iter() {
            fragment.clear_scrollable_overflow();
        }
    }

    pub(crate) fn mark_fragments_as_descendants_changed(&self) {
        for fragment in self.fragments.borrow().iter() {
            if let Some(base) = fragment.base() {
                base.set_status(FragmentStatus::OnlyDescendantsChanged);
            }
        }
    }
}

impl Debug for LayoutBoxBase {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result<(), std::fmt::Error> {
        f.debug_struct("LayoutBoxBase").finish()
    }
}

#[derive(MallocSizeOf)]
pub(crate) enum LayoutResultAndInputs {
    IndependentFormattingContext(Box<IndependentFormattingContextLayoutResultAndInputs>),
    SameFormattingContextBlock(Box<SameFormattingContextBlockLayoutResultAndInputs>),
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct IndependentFormattingContextLayoutResult {
    pub fragments: FragmentChildren,

    /// <https://drafts.csswg.org/css2/visudet.html#root-height>
    pub content_block_size: Au,

    /// If this layout is for a block container, this tracks the collapsable size
    /// of start and end margins and whether or not the block container collapsed through.
    pub collapsible_margins_in_children: CollapsedBlockMargins,

    /// The contents of a table may force it to become wider than what we would expect
    /// from 'width' and 'min-width'. This is the resulting inline content size,
    /// or None for non-table layouts.
    pub content_inline_size_for_table: Option<Au>,

    /// The offset of the last inflow baseline of this layout in the content area, if
    /// there was one. This is used to propagate baselines to the ancestors of `display:
    /// inline-block`.
    pub baselines: Baselines,

    /// Whether or not this layout depends on the containing block size.
    pub depends_on_block_constraints: bool,

    /// Additional information of this layout that could be used by Javascripts and devtools.
    pub specific_layout_info: Option<SpecificLayoutInfo>,
}

#[derive(MallocSizeOf)]
struct GridMeasurement {
    #[ignore_malloc_size_of = "LayoutInput contains only inline constraints"]
    inputs: taffy::LayoutInput,
    width: f32,
    height: f32,
}

/// The three sizing passes share a single containing block. Keep this
/// allocation separate from the layout cache for non-grid children.
#[derive(MallocSizeOf)]
struct GridMeasurements {
    parent_size: ContainingBlockSize,
    writing_mode: WritingMode,
    inline: Option<GridMeasurement>,
    constrained_inline: Option<GridMeasurement>,
    block: Option<GridMeasurement>,
}

/// A collection of layout inputs and a cached layout result for an IndependentFormattingContext for
/// use in [`LayoutBoxBase`].
#[derive(MallocSizeOf)]
pub(crate) struct IndependentFormattingContextLayoutResultAndInputs {
    grid_measurements: Option<Box<GridMeasurements>>,

    /// The fragment of this box, if it is an in-flow block-level box with no positioned
    /// descendants that escape it.
    block_level: Option<Box<SameFormattingContextBlockLayoutResultAndInputs>>,

    /// The sizes and the fragment of this box, if it is a flex item with no positioned
    /// descendants that escape it.
    flex_item: Option<Box<CachedFlexItem>>,

    /// The [`IndependentFormattingContextLayoutResult`] for this layout.
    pub result: IndependentFormattingContextLayoutResult,

    /// The [`ContainingBlockSize`] to use for this box's contents, but not
    /// for the box itself.
    pub containing_block_for_children_size: ContainingBlockSize,

    /// A [`PositioningContext`] holding absolutely-positioned descendants
    /// collected during the layout of this box.
    pub positioning_context: PositioningContext,

    /// The [`IndependentFormattingContextLayoutResult::content_block_size`]
    /// that we would get if [`Self::containing_block_for_children_size`] had
    /// a block size of [`SizeConstraint::default()`], if we know that.
    /// This is not an input, but we don't always need it, so it's not a
    /// direct output either. Also note it's not necessarily computed from
    /// the current inputs, can be reused from previous compatible ones.
    content_block_size_under_default_constraint: Option<Au>,
}

impl IndependentFormattingContextLayoutResultAndInputs {
    fn applicable_for_size(&self, size: &ContainingBlockSize) -> bool {
        self.applicable_for_inline_size(size.inline_size) &&
            self.containing_block_for_children_size.text_box_trim == size.text_box_trim &&
            self.applicable_for_block_size(
                size.maybe_quirky_block_size,
                size.has_quirky_block_size,
            )
    }

    #[inline]
    fn applicable_for_inline_size(&self, inline_size: Au) -> bool {
        self.containing_block_for_children_size.inline_size == inline_size
    }

    #[inline]
    fn applicable_for_block_size(
        &self,
        maybe_quirky_block_size: SizeConstraint,
        has_quirky_block_size: HasQuirkyBlockSize,
    ) -> bool {
        !self.result.depends_on_block_constraints ||
            (self
                .containing_block_for_children_size
                .maybe_quirky_block_size ==
                maybe_quirky_block_size &&
                self.containing_block_for_children_size
                    .has_quirky_block_size ==
                    has_quirky_block_size)
    }
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct SameFormattingContextBlockLayoutResult {
    #[conditional_malloc_size_of]
    box_fragment: Arc<BoxFragment>,
    original_logical_rect: LogicalRect<Au>,
}

/// A collection of layout inputs and a cached layout result for a SameFormattingContextBlock for
/// use in [`LayoutBoxBase`].
#[derive(MallocSizeOf)]
pub(crate) struct SameFormattingContextBlockLayoutResultAndInputs {
    pub result: SameFormattingContextBlockLayoutResult,
    /// The [`ContainingBlockSize`] used when this block was laid out.
    pub containing_block_size: ContainingBlockSize,
    /// The containing block's [`WritingMode`]  used when this block was laid out.
    pub containing_block_writing_mode: WritingMode,
    /// The containing block's `justify-items` [`AlignFlags`] used when this block was laid out.
    pub containing_block_justify_items: AlignFlags,
    /// The containing block's `text-align` used when this block was laid out. The special
    /// values of the `align` attribute move blocks as well as text.
    #[ignore_malloc_size_of = "a keyword"]
    containing_block_text_align: TextAlignKeyword,
    /// Whether or not the margin in this block was collapsible with the parent's start margin
    /// when this block was laid out.
    collapsible_with_parent_start_margin: Option<CollapsibleWithParentStartMargin>,
    /// Whether or not block margins were ignored for stretch when this block was laid out.
    ignore_block_margins_for_stretch: LogicalSides1D<bool>,
    /// Whether or not this block had an inline parent.
    has_inline_parent: bool,
    /// How the layout depended on floats, if the block formatting context had any.
    sequential_layout_record: Option<Box<SequentialLayoutRecord>>,
}
