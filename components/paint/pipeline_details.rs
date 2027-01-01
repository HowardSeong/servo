/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::collections::VecDeque;

use euclid::Scale;
use paint_api::display_list::{PaintTimingInfo, ScrollTree};
use paint_api::{CompositionPipeline, EffectPlayback, EffectUpdate, PipelineExitSource};
use rustc_hash::FxHashMap;
use servo_base::Epoch;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{ContainerTimingID, LCPCandidateID, PipelineId, ScrollTreeNodeId};
use style_traits::CSSPixel;
use webrender_api::units::{DevicePixel, LayoutRect, LayoutTransform};
use webrender_api::{Epoch as WebRenderEpoch, PipelineId as WebRenderPipelineId};

use crate::painter::PaintMetricState;
use crate::web_content_animation::PipelineAnimations;

pub(crate) struct PipelineDetails {
    /// The pipeline associated with this PipelineDetails object.
    pub pipeline: Option<CompositionPipeline>,

    /// The id of the parent pipeline, if any.
    pub parent_pipeline_id: Option<PipelineId>,

    /// The ids of the child pipelines for this pipeline.
    pub children: Vec<PipelineId>,

    /// A map of `<iframe>` [`PipelineId`]s to their rectangle and containing [`ScrollTreeNodeId`].
    /// This can be used to translate from coordinates within an `<iframe>` to root WebView
    /// coordinates.
    pub iframes: FxHashMap<WebRenderPipelineId, (ScrollTreeNodeId, LayoutRect)>,

    /// Whether animations are running
    pub animations_running: bool,

    /// Whether there are animation callbacks
    pub animation_callbacks_running: bool,

    /// Whether to use less resources by stopping animations.
    pub throttled: bool,

    /// The `Paint`-side [ScrollTree]. This is used to allow finding and scrolling
    /// nodes in `Paint` before forwarding new offsets to WebRender.
    pub scroll_tree: ScrollTree,

    /// The paint metric status of the first paint.
    pub first_paint_metric: PaintMetricState,

    /// The paint metric status of the first contentful paint.
    pub first_contentful_paint_metric: PaintMetricState,

    /// LCP candidates waiting to be presented, in order by [WebRenderEpoch]
    pub lcp_candidates: VecDeque<(WebRenderEpoch, (LCPCandidateID, usize), PaintTimingInfo)>,

    /// Container Timing updates waiting to be presented, in order by [WebRenderEpoch].
    pub container_timing_candidates: VecDeque<(WebRenderEpoch, Vec<ContainerTimingID>)>,

    /// The CSS pixel to device pixel scale of the viewport of this pipeline, including
    /// page zoom, but not including any pinch zoom amount. This is used to detect
    /// situations where the current display list is for an old scale.
    pub viewport_scale: Option<Scale<f32, CSSPixel, DevicePixel>>,

    /// Which parts of Servo have reported that this `Pipeline` has exited. Only when all
    /// have done so will it be discarded.
    pub exited: PipelineExitSource,

    /// The [`Epoch`] of the latest display list received for this `Pipeline` or `None` if no
    /// display list has been received.
    pub display_list_epoch: Option<Epoch>,

    /// Paint-driven animations associated with this [`PipelineDetails`]. Currently only text caret
    /// is handled this way.
    ///
    /// Note: This does not manage animations and transitions from CSS or for user input
    /// interaction.
    pub animations: PipelineAnimations,
    pub last_translation: Option<(f32, f32)>,
    pub translation_scene: Option<Box<crate::translation_scene::TranslationScene>>,

    /// Values of property bindings that changed after the current display list was built.
    /// Every transaction with dynamic properties has to contain all of them.
    pub changed_transforms: FxHashMap<u64, LayoutTransform>,
    pub changed_opacities: FxHashMap<u64, f32>,

    /// The future values of these bindings, if script does not have to calculate them.
    pub effect_playback: Option<EffectPlayback>,

    /// Whether script was already asked for the values that follow the current playback.
    pub effect_playback_renewal_requested: bool,
}

impl PipelineDetails {
    pub(crate) fn animation_callbacks_running(&self) -> bool {
        self.animation_callbacks_running
    }

    pub(crate) fn animating(&self) -> bool {
        !self.throttled && (self.animation_callbacks_running || self.animations_running)
    }
}

impl PipelineDetails {
    /// Whether script has to be asked for every frame of the animations.
    pub(crate) fn needs_animation_ticks(&self, now: CrossProcessInstant) -> bool {
        self.animating() &&
            (self.animation_callbacks_running ||
                self.effect_playback.as_ref().is_none_or(|playback| {
                    let elapsed = crate::effect_playback::elapsed(playback, now);
                    !crate::effect_playback::is_self_sufficient(playback, elapsed)
                }))
    }

    pub(crate) fn apply_effect_updates(&mut self, updates: Vec<EffectUpdate>) {
        for update in updates {
            if let Some((node, transform)) = update.transform &&
                self.scroll_tree
                    .set_reference_frame_transform(node, transform)
            {
                self.changed_transforms.insert(update.key, transform);
            }
            if let Some(opacity) = update.opacity {
                self.changed_opacities.insert(update.key, opacity);
            }
        }
    }

    /// Forget values that belong to the previous display list. Returns true if there were any.
    pub(crate) fn clear_changed_effects(&mut self) -> bool {
        self.effect_playback = None;
        let had_any = !self.changed_transforms.is_empty() || !self.changed_opacities.is_empty();
        self.changed_transforms = Default::default();
        self.changed_opacities = Default::default();
        had_any
    }

    pub(crate) fn new() -> PipelineDetails {
        PipelineDetails {
            pipeline: None,
            parent_pipeline_id: None,
            children: Default::default(),
            iframes: Default::default(),
            viewport_scale: None,
            animations_running: false,
            animation_callbacks_running: false,
            throttled: false,
            scroll_tree: ScrollTree::default(),
            first_paint_metric: PaintMetricState::Waiting,
            first_contentful_paint_metric: PaintMetricState::Waiting,
            lcp_candidates: VecDeque::new(),
            container_timing_candidates: VecDeque::new(),
            exited: PipelineExitSource::empty(),
            display_list_epoch: None,
            animations: Default::default(),
            last_translation: None,
            translation_scene: None,
            changed_transforms: Default::default(),
            changed_opacities: Default::default(),
            effect_playback: None,
            effect_playback_renewal_requested: false,
        }
    }

    pub(crate) fn install_new_scroll_tree_and_iframes(
        &mut self,
        new_scroll_tree: ScrollTree,
        iframes: FxHashMap<WebRenderPipelineId, (ScrollTreeNodeId, LayoutRect)>,
    ) {
        let old_scroll_offsets = self.scroll_tree.scroll_offsets();
        self.scroll_tree = new_scroll_tree;
        self.scroll_tree.set_all_scroll_offsets(&old_scroll_offsets);
        self.iframes = iframes;
    }
}
