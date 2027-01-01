/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Changes of only `transform` and `opacity` that do not need a new display list.
//!
//! The first time that one of these properties changes, everything is rebuilt as usual, but
//! the display list refers to the values of the box via WebRender property bindings. After
//! that, new values are written to the existing scroll tree and sent to `Paint` on their own.
//! Any change that could affect something else falls back to the normal rebuild.

use std::hash::Hasher;
use std::sync::Arc;

use malloc_size_of_derive::MallocSizeOf;
use paint_api::display_list::SpatialTreeNodeInfo;
use paint_api::{EffectPlayback, EffectTrack, EffectUpdate};
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHasher};
use servo_arc::Arc as ServoArc;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::ScrollTreeNodeId;
use style::animation::{AnimationSetKey, DocumentAnimationSet};
use style::properties::ComputedValues;
use style::properties::animated_properties::AnimationValue;
use style::values::animated::ToAnimatedValue;
use webrender_api::PipelineId;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutTransform};

use crate::display_list::conversions::ToWebRender;
use crate::display_list::stacking_context::StackingContextTree;
use crate::fragment_tree::{
    BoxFragment, CumulativeContentRectCalculation, Fragment, FragmentTree,
};
use crate::layout_box_base::LayoutBoxBase;
use crate::style_ext::ComputedValuesExt;

/// The time between two values that `Paint` interpolates.
const PLAYBACK_INTERVAL: f64 = 1. / 60.;

type SelectedStyle = Option<ServoArc<ComputedValues>>;

/// Identifies a [`BoxFragment`]. This is only compared with fragments of the current tree. If
/// an address is reused, the worst outcome is a binding that is never updated.
#[derive(Clone, Copy, Eq, Hash, MallocSizeOf, PartialEq)]
pub(crate) struct FragmentAddress(usize);

impl FragmentAddress {
    pub(crate) fn new(fragment: &BoxFragment) -> Self {
        Self(fragment as *const BoxFragment as usize)
    }
}

/// Boxes whose effects changed since the last stacking context tree was built, along with
/// the `::selection` style that they had.
pub(crate) type EffectCandidates = FxHashMap<FragmentAddress, SelectedStyle>;

/// How the current scroll tree and display list refer to the effects of a box.
#[derive(MallocSizeOf)]
pub(crate) struct EffectBinding {
    pub key: u64,
    /// The node of the reference frame, if this box has a transform.
    pub node: Option<ScrollTreeNodeId>,
    /// Whether the display list has an opacity filter which uses the key.
    pub has_opacity: bool,
    /// Whether the box and its contents are missing from the display list, because its
    /// transform is not invertible (e.g. `scale(0)`).
    pub is_collapsed: bool,
    #[ignore_malloc_size_of = "Shared with the element data"]
    selected_style: SelectedStyle,
}

impl EffectBinding {
    pub(crate) fn new(
        pipeline_id: PipelineId,
        address: FragmentAddress,
        selected_style: SelectedStyle,
    ) -> Self {
        // One renderer is shared by pipelines of several processes, so an address alone is not
        // unique. The highest bit separates these keys from the counters `Paint` uses.
        let mut hasher = FxHasher::default();
        hasher.write_u32(pipeline_id.0);
        hasher.write_u32(pipeline_id.1);
        hasher.write_usize(address.0);
        Self {
            key: hasher.finish() | (1 << 63),
            node: None,
            has_opacity: false,
            is_collapsed: false,
            selected_style,
        }
    }
}

struct EffectChange {
    fragment: Arc<BoxFragment>,
    old_style: ServoArc<ComputedValues>,
    selected_style: SelectedStyle,
}

/// The style changes of one damage traversal.
#[derive(Default)]
pub(crate) struct EffectChanges {
    changes: Vec<EffectChange>,
    has_other_changes: bool,
    mask_was_toggled: bool,
}

impl EffectChanges {
    pub(crate) fn note_other_change(changes: &Mutex<Self>) {
        changes.lock().set_has_other_changes();
    }

    pub(crate) fn set_has_other_changes(&mut self) {
        self.has_other_changes = true;
    }

    /// Whether some box started or stopped being a stacking context because of its mask,
    /// for which the style system only reports that it has to be repainted.
    pub(crate) fn mask_was_toggled(&self) -> bool {
        self.mask_was_toggled
    }

    pub(crate) fn len(&self) -> usize {
        self.changes.len()
    }

    /// Note the change of a box that has already been given its new style.
    pub(crate) fn note_change(
        &mut self,
        base: &LayoutBoxBase,
        old_style: &ServoArc<ComputedValues>,
        selected_style: &SelectedStyle,
    ) {
        self.mask_was_toggled |= old_style.has_mask_image() != base.style.has_mask_image();
        if self.has_other_changes || ServoArc::ptr_eq(old_style, &base.style) {
            return;
        }
        let fragments = base.fragments();
        let fragment = match fragments.as_slice() {
            [Fragment::Box(fragment)] => fragment.clone(),
            [Fragment::LayoutRoot(fragment)] => fragment.inner_box_fragment().clone(),
            _ => {
                self.has_other_changes = true;
                return;
            },
        };
        if !only_effects_differ(old_style, &base.style) {
            self.has_other_changes = true;
            return;
        }
        self.changes.push(EffectChange {
            fragment,
            old_style: old_style.clone(),
            selected_style: selected_style.clone(),
        });
    }

    /// Update the scroll tree in place and return the values to send to `Paint`, or return
    /// `None` if the stacking context tree and the display list have to be rebuilt.
    pub(crate) fn apply(
        &self,
        stacking_context_tree: &mut StackingContextTree,
        fragment_tree: &FragmentTree,
    ) -> Option<Vec<(EffectUpdate, Arc<BoxFragment>)>> {
        if self.has_other_changes || self.changes.is_empty() {
            return None;
        }

        let mut updates = Vec::with_capacity(self.changes.len());
        let mut visibility = Vec::new();
        let mut may_affect_overflow = false;
        for change in &self.changes {
            let fragment = &change.fragment;
            let binding = stacking_context_tree
                .effect_bindings
                .get(&FragmentAddress::new(fragment))?;
            if !same_selected_style(&binding.selected_style, &change.selected_style) {
                return None;
            }

            let new_style = fragment.style().clone();
            let transform_changed = !same_transform(&change.old_style, &new_style);
            may_affect_overflow |= transform_changed;
            if binding.is_collapsed {
                if transform_changed &&
                    fragment
                        .calculate_transform_matrix(&fragment.border_rect())
                        .is_none_or(|transform| transform.is_invertible())
                {
                    return None;
                }
                continue;
            }

            let old_opacity = change.old_style.get_effects().opacity;
            let new_opacity = new_style.get_effects().opacity;
            let opacity = (old_opacity != new_opacity).then_some(new_opacity);
            if opacity.is_some() {
                // A filter only exists below 1, and paint timing ignores content at 0.
                let filtered = |opacity: f32| opacity > 0.0 && opacity < 1.0;
                if !binding.has_opacity || !filtered(old_opacity) || !filtered(new_opacity) {
                    return None;
                }
            }

            let transform = if !transform_changed {
                None
            } else {
                let node = binding.node?;
                let transform = fragment
                    .calculate_transform_matrix(&fragment.border_rect())
                    .filter(|transform| transform.is_invertible())?;
                Some((node, transform))
            };

            if let Some((node, _)) = transform {
                let rect = fragment.border_rect().union(&fragment.with_style().scrollable_overflow());
                let rect = fragment
                    .offset_by_cumulative_content_offset(
                        &rect,
                        CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
                    )
                    .to_webrender();
                visibility.push((node, rect, is_visible(stacking_context_tree, node, &rect)));
            }
            if opacity.is_some() || transform.is_some() {
                updates.push((
                    EffectUpdate {
                        key: binding.key,
                        transform,
                        opacity,
                    },
                    fragment.clone(),
                ));
            }
        }

        let scroll_tree = &mut stacking_context_tree.paint_info.scroll_tree;
        for (update, _) in &updates {
            if let Some((node, transform)) = update.transform &&
                !scroll_tree.set_reference_frame_transform(node, transform)
            {
                return None;
            }
        }

        // Transforms contribute to the scrollable overflow of ancestors, which determines how
        // far they scroll and the size of the canvas background.
        if may_affect_overflow {
            fragment_tree.clear_scrollable_overflow();
            if stacking_context_tree.scrollable_overflow != fragment_tree.scrollable_overflow() ||
                stacking_context_tree
                    .scroll_containers
                    .iter()
                    .any(|(fragment, overflow)| {
                        fragment.with_style().scrollable_overflow() != *overflow
                    })
            {
                return None;
            }
        }

        // Largest Contentful Paint only considers content in the viewport, and is
        // determined while building the display list.
        if visibility
            .iter()
            .any(|(node, rect, before)| is_visible(stacking_context_tree, *node, rect) != *before)
        {
            return None;
        }
        Some(updates)
    }

    /// Use bindings for these boxes from now on, since it's likely that they are animating.
    pub(crate) fn remember_candidates(
        &self,
        candidates: &mut EffectCandidates,
        stacking_context_tree: Option<&mut StackingContextTree>,
    ) {
        if self.has_other_changes {
            return;
        }
        for change in &self.changes {
            candidates.insert(
                FragmentAddress::new(&change.fragment),
                change.selected_style.clone(),
            );
        }
        // Opacity does not need a new stacking context tree.
        if let Some(tree) = stacking_context_tree {
            for change in &self.changes {
                tree.add_effect_binding(
                    FragmentAddress::new(&change.fragment),
                    change.selected_style.clone(),
                );
            }
        }
    }
}

/// Calculate the values of all running animations from `now` on, if `Paint` can show them without
/// any help. That's the case if every animating box has just been updated, and if none of the
/// future values would have made [`EffectChanges::apply`] return `None`.
pub(crate) fn prepare_playback<'a>(
    tree: &mut StackingContextTree,
    boxes: impl ExactSizeIterator<Item = &'a Arc<BoxFragment>>,
    animations: &DocumentAnimationSet,
    now: f64,
    start: CrossProcessInstant,
    duration: f64,
) -> Option<EffectPlayback> {
    struct Target {
        track: EffectTrack,
        current: Option<LayoutTransform>,
        rect: LayoutRect,
        was_visible: bool,
    }

    let sets = animations.sets.read();
    if sets
        .values()
        .filter(|set| set.needs_animation_ticks())
        .count() !=
        boxes.len()
    {
        return None;
    }

    let count = (duration / PLAYBACK_INTERVAL) as usize + 1;
    let mut targets = Vec::with_capacity(boxes.len());
    for fragment in boxes {
        let binding = tree.effect_bindings.get(&FragmentAddress::new(fragment))?;
        let tag = fragment.base.tag?;
        if binding.is_collapsed || tag.pseudo_element_chain.secondary().is_some() {
            return None;
        }
        let set = sets.get(&AnimationSetKey::new(
            tag.node,
            tag.pseudo_element_chain.primary(),
        ))?;
        if !set.needs_animation_ticks() {
            return None;
        }

        let border_rect = fragment.border_rect();
        let fragment_style = fragment.style().clone();
        let style_at = |time: f64| -> Option<ComputedValues> {
            let mut style = (*fragment_style).clone();
            for value in set.get_value_map_for_active_animations(time)?.into_values() {
                match value {
                    AnimationValue::Opacity(value) => style
                        .mutate_effects()
                        .set_opacity(ToAnimatedValue::from_animated_value(value)),
                    AnimationValue::Transform(value) => style
                        .mutate_box()
                        .set_transform(ToAnimatedValue::from_animated_value(value)),
                    AnimationValue::Rotate(value) => style
                        .mutate_box()
                        .set_rotate(ToAnimatedValue::from_animated_value(value)),
                    AnimationValue::Scale(value) => style
                        .mutate_box()
                        .set_scale(ToAnimatedValue::from_animated_value(value)),
                    AnimationValue::Translate(value) => style
                        .mutate_box()
                        .set_translate(ToAnimatedValue::from_animated_value(value)),
                    _ => return None,
                }
            }
            Some(style)
        };

        // The values could be overridden by other rules.
        let current_style = style_at(now)?;
        if !same_transform(&current_style, &fragment_style) ||
            current_style.get_effects().opacity != fragment_style.get_effects().opacity
        {
            return None;
        }

        let mut track = EffectTrack {
            key: binding.key,
            node: binding.node,
            transforms: Vec::new(),
            opacities: Vec::new(),
        };
        let current =
            BoxFragment::transform_matrix_for_style(&current_style, &border_rect);
        for index in 0..count {
            let style = style_at(now + index as f64 * PLAYBACK_INTERVAL)?;
            let opacity = style.get_effects().opacity;
            if binding.has_opacity {
                if opacity <= 0. || opacity >= 1. {
                    return None;
                }
                track.opacities.push(opacity);
            } else if opacity != current_style.get_effects().opacity {
                return None;
            }
            if binding.node.is_some() {
                track.transforms.push(
                    BoxFragment::transform_matrix_for_style(&style, &border_rect)
                        .filter(|transform| transform.is_invertible())?,
                );
            } else if !same_transform(&current_style, &style) {
                return None;
            }
        }

        let mut target = Target {
            track,
            current,
            rect: LayoutRect::zero(),
            was_visible: false,
        };
        if let Some(node) = binding.node {
            // Boxes in other scroll containers can change how far those scroll.
            let scroll_tree = &tree.paint_info.scroll_tree;
            let mut ancestor = Some(node);
            let mut scroll_nodes = 0;
            while let Some(id) = ancestor {
                let node = scroll_tree.get_node(id);
                match node.info {
                    SpatialTreeNodeInfo::Scroll(..) => scroll_nodes += 1,
                    SpatialTreeNodeInfo::Sticky(..) => return None,
                    SpatialTreeNodeInfo::ReferenceFrame(..) => {},
                }
                ancestor = node.parent;
            }
            if scroll_nodes > 1 {
                return None;
            }

            let rect = border_rect.union(&fragment.with_style().scrollable_overflow());
            target.rect = fragment
                .offset_by_cumulative_content_offset(
                    &rect,
                    CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree,
                )
                .to_webrender();
            target.was_visible = is_visible(tree, node, &target.rect);
        }
        targets.push(target);
    }

    // The box does not determine the size of the scrollable area while it's inside of it.
    let root = tree.paint_info.root_scroll_node_id;
    let scroll_area = tree.scrollable_overflow.to_webrender();
    let is_inside = |tree: &StackingContextTree, target: &Target| {
        let Some(node) = target.track.node else {
            return true;
        };
        let scroll_tree = &tree.paint_info.scroll_tree;
        let to_viewport = scroll_tree.cumulative_node_to_root_transform(node);
        let scroll_offset = scroll_tree
            .cumulative_node_to_root_transform(root)
            .to_transform()
            .transform_point2d(LayoutPoint::zero());
        to_viewport
            .to_transform()
            .outer_transformed_box2d(&target.rect)
            .zip(scroll_offset)
            .is_some_and(|(rect, offset)| {
                let rect = rect.translate(-offset.to_vector());
                rect.min.x > scroll_area.min.x &&
                    rect.min.y > scroll_area.min.y &&
                    rect.max.x < scroll_area.max.x &&
                    rect.max.y < scroll_area.max.y
            })
    };
    let set_transforms = |tree: &mut StackingContextTree, index: Option<usize>| {
        for target in &targets {
            let transform = index.map_or(target.current, |index| {
                target.track.transforms.get(index).copied()
            });
            if let (Some(node), Some(transform)) = (target.track.node, transform) {
                tree.paint_info
                    .scroll_tree
                    .set_reference_frame_transform(node, transform);
            }
        }
    };
    let mut possible = targets.iter().all(|target| is_inside(tree, target));
    for index in 0..count {
        if !possible {
            break;
        }
        set_transforms(tree, Some(index));
        possible = targets.iter().all(|target| {
            is_inside(tree, target) &&
                target.track.node.is_none_or(|node| {
                    is_visible(tree, node, &target.rect) == target.was_visible
                })
        });
    }
    set_transforms(tree, None);

    possible.then(|| EffectPlayback {
        start,
        interval: PLAYBACK_INTERVAL,
        count,
        tracks: targets.into_iter().map(|target| target.track).collect(),
    })
}

fn is_visible(tree: &StackingContextTree, node: ScrollTreeNodeId, rect: &LayoutRect) -> bool {
    let viewport = LayoutRect::from_origin_and_size(
        LayoutPoint::zero(),
        tree.paint_info.viewport_details.layout_size(),
    );
    tree.paint_info
        .scroll_tree
        .cumulative_node_to_root_transform(node)
        .to_transform()
        .outer_transformed_box2d(rect)
        .is_some_and(|rect| rect.intersects(&viewport))
}

fn same<T: PartialEq>(first: &T, second: &T) -> bool {
    std::ptr::eq(first, second) || first == second
}

fn same_transform(first: &ComputedValues, second: &ComputedValues) -> bool {
    let (first, second) = (first.get_box(), second.get_box());
    std::ptr::eq(first, second) ||
        (first.transform == second.transform &&
            first.scale == second.scale &&
            first.rotate == second.rotate &&
            first.translate == second.translate)
}

fn same_selected_style(first: &SelectedStyle, second: &SelectedStyle) -> bool {
    match (first, second) {
        (None, None) => true,
        (Some(first), Some(second)) => {
            ServoArc::ptr_eq(first, second) ||
                (only_effects_differ(first, second) &&
                    same(first.get_box(), second.get_box()) &&
                    same(first.get_effects(), second.get_effects()))
        },
        _ => false,
    }
}

/// Whether no property other than `opacity`, `transform`, `scale`, `rotate` and `translate`
/// has a different value.
fn only_effects_differ(old: &ComputedValues, new: &ComputedValues) -> bool {
    macro_rules! all_same {
        ($($getter:ident),*) => { $(same(old.$getter(), new.$getter()))&&* };
    }
    if !all_same!(
        get_background, get_border, get_column, get_counters, get_font, get_inherited_box,
        get_inherited_svg, get_inherited_table, get_inherited_text, get_inherited_ui, get_list,
        get_margin, get_outline, get_padding, get_position, get_svg, get_table, get_text, get_ui,
        custom_properties
    ) || old.writing_mode != new.writing_mode ||
        old.effective_zoom != new.effective_zoom ||
        old.flags != new.flags
    {
        return false;
    }

    let (old_box, new_box) = (old.get_box(), new.get_box());
    if !std::ptr::eq(old_box, new_box) {
        let mut expected = old_box.clone();
        expected.transform = new_box.transform.clone();
        expected.scale = new_box.scale.clone();
        expected.rotate = new_box.rotate.clone();
        expected.translate = new_box.translate.clone();
        if expected != *new_box {
            return false;
        }
    }
    let (old_effects, new_effects) = (old.get_effects(), new.get_effects());
    if !std::ptr::eq(old_effects, new_effects) {
        let mut expected = old_effects.clone();
        expected.opacity = new_effects.opacity;
        if expected != *new_effects {
            return false;
        }
    }
    true
}
