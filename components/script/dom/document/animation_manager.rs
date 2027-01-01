/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The set of animations for a document.

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cssparser::ToCss;
use embedder_traits::{AnimationState as AnimationsPresentState, UntrustedNodeAddress};
use js::context::NoGC;
use layout_api::AnimatingImages;
use libc::c_void;
use paint_api::{ImageUpdate, SerializableImageData};
use parking_lot::RwLock;
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::domstring::TracedDOMString;
use script_bindings::refcounted::Trusted;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSharedMemory;
use servo_base::id::PipelineId;
use servo_constellation_traits::ScriptToConstellationMessage;
use style::animation::{
    Animation, AnimationSetKey, AnimationState, DocumentAnimationSet, ElementAnimationSet,
    KeyframesIterationState, Transition,
};
use style::dom::OpaqueNode;
use style::selector_parser::PseudoElement;
use stylo_atoms::Atom;
use timers::TimerId;

use crate::dom::NodeFlags;
use crate::dom::animationevent::AnimationEvent;
use crate::dom::bindings::codegen::Bindings::AnimationEventBinding::AnimationEventInit;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventInit;
use crate::dom::bindings::codegen::Bindings::TransitionEventBinding::TransitionEventInit;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::NoTrace;
use crate::dom::document::Document;
use crate::dom::event::Event;
use crate::dom::html::htmlbodyelement::HTMLBodyElement;
use crate::dom::html::htmlhtmlelement::HTMLHtmlElement;
use crate::dom::node::{Node, NodeDamage, NodeTraits, from_untrusted_node_address};
use crate::dom::transitionevent::TransitionEvent;
use crate::dom::window::Window;
use crate::event_loop::script_thread::with_script_thread;

/// How often to check whether images outside of the viewport came close to it.
const DISTANT_IMAGE_CHECK_INTERVAL: Duration = Duration::from_millis(250);

/// The range of seconds for which `Paint` is given values of animations in advance.
const MINIMUM_EFFECT_PLAYBACK: f64 = 0.2;
const MAXIMUM_EFFECT_PLAYBACK: f64 = 1.;
const EFFECT_PLAYBACK_RETRY_DELAY: Duration = Duration::from_millis(500);

/// The set of animations for a document.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct AnimationManager {
    /// The map of nodes to their animation states.
    #[no_trace]
    sets: DocumentAnimationSet,

    /// The set of [`AnimatingImages`] which is used to communicate the addition
    /// and removal of animating images from layout.
    #[no_trace]
    #[conditional_malloc_size_of]
    animating_images: Arc<RwLock<AnimatingImages>>,

    /// Whether or not we have animations that are running.
    has_running_animations: Cell<bool>,

    /// Whether there was a reflow since the scroll timelines were last sampled. Scrolling always
    /// leads to a rendering update, so nothing else can make animations on them progress.
    scroll_timelines_may_have_changed: Cell<bool>,

    /// Whether there was no reflow between the last two samples of the scroll timelines.
    scroll_timelines_are_settled: Cell<bool>,

    /// Whether any animations finished that were not marked as dirty since then.
    has_newly_finished_animations: Cell<bool>,

    /// Until when `Paint` shows all animations without any help from script, if it does.
    effect_playback_end: Cell<Option<Instant>>,

    /// When to ask layout again, if it could not prepare such a playback.
    next_effect_playback_attempt: Cell<Option<Instant>>,

    /// A map of nodes with in-progress CSS transitions or pending events.
    rooted_animation_nodes: DomRefCell<FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>>,

    /// A map of nodes with in-progress image animations. This is kept outside
    /// of [`Self::animating_images`] as that data structure is shared with layout.
    rooted_image_nodes: DomRefCell<FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>>,

    /// A list of pending animation-related events.
    pending_events: DomRefCell<Vec<TransitionOrAnimationEvent>>,

    /// The timeline value at the last time all animations were marked dirty.
    /// This is used to prevent marking animations dirty when the timeline
    /// has not changed.
    timeline_value_at_last_dirty: Cell<f64>,

    /// The [`TimerId`] of the currently scheduled animated image update callback.
    #[no_trace]
    image_callback_timer_id: Cell<Option<TimerId>>,

    /// The time at which the next frame of an animated image near the viewport is due.
    next_image_frame_time: Cell<Option<Instant>>,

    /// The nodes with animated images that are too far from the viewport to be updated.
    #[no_trace]
    distant_image_nodes: DomRefCell<Vec<OpaqueNode>>,
}

impl AnimationManager {
    pub(crate) fn new() -> Self {
        AnimationManager {
            sets: Default::default(),
            animating_images: Default::default(),
            has_running_animations: Cell::new(false),
            scroll_timelines_may_have_changed: Cell::new(false),
            scroll_timelines_are_settled: Cell::new(false),
            has_newly_finished_animations: Cell::new(false),
            effect_playback_end: Cell::new(None),
            next_effect_playback_attempt: Cell::new(None),
            rooted_animation_nodes: Default::default(),
            rooted_image_nodes: Default::default(),
            pending_events: Default::default(),
            timeline_value_at_last_dirty: Cell::new(0.0),
            image_callback_timer_id: Default::default(),
            next_image_frame_time: Default::default(),
            distant_image_nodes: Default::default(),
        }
    }

    pub(crate) fn animating_images(&self) -> Arc<RwLock<AnimatingImages>> {
        self.animating_images.clone()
    }

    pub(crate) fn sets(&self) -> DocumentAnimationSet {
        self.sets.clone()
    }

    pub(crate) fn clear(&self) {
        self.sets.sets.write().clear();
        self.animating_images.write().node_to_state_map.clear();
        self.rooted_animation_nodes.borrow_mut().clear();
        self.rooted_image_nodes.borrow_mut().clear();
        self.pending_events.borrow_mut().clear();
    }

    // Mark all animations dirty, if they haven't been marked dirty since the
    // specified `current_timeline_value`. Returns true if animations were marked
    // dirty or false otherwise.
    pub(crate) fn mark_animating_nodes_as_dirty(
        &self,
        no_gc: &NoGC,
        current_timeline_value: f64,
    ) -> bool {
        if current_timeline_value <= self.timeline_value_at_last_dirty.get() {
            return false;
        }
        self.timeline_value_at_last_dirty
            .set(current_timeline_value);

        let has_newly_finished = self.has_newly_finished_animations.replace(false);
        let sets = self.sets.sets.read();
        let rooted_nodes = self.rooted_animation_nodes.borrow();
        for node in sets
            .iter()
            .filter(|(_, set)| {
                // Animations on scroll timelines are marked when they are sampled, and those that
                // script controls when it does. Others only change while they are running.
                !set.transitions.is_empty()
                    || set.animations.iter().any(|animation| {
                        animation.timeline.is_auto()
                            && !animation.script_controlled
                            && (matches!(
                                animation.state,
                                AnimationState::Pending | AnimationState::Running
                            ) || has_newly_finished
                                && animation.state == AnimationState::Finished)
                    })
            })
            .filter_map(|(key, _)| rooted_nodes.get(&NoTrace(key.node)))
        {
            node.dirty(no_gc, NodeDamage::Style);
        }

        true
    }

    /// Geometry queries may flush layout. Never hold the animation lock across them.
    pub(crate) fn sample_scroll_timelines(&self, cx: &mut js::context::JSContext) {
        self.scroll_timelines_are_settled
            .set(!self.scroll_timelines_may_have_changed.replace(false));
        self.sample_scroll_progress(cx, false);
    }

    /// After layout, activate newly resolved timelines without re-sampling
    /// active effects whose own styles may have changed their scroll range.
    pub(crate) fn activate_scroll_timelines(&self, cx: &mut js::context::JSContext) -> bool {
        self.sample_scroll_progress(cx, true)
    }

    fn sample_scroll_progress(&self, cx: &mut js::context::JSContext, only_inactive: bool) -> bool {
        use crate::dom::scrolltimeline::{progress, resolve};
        use script_bindings::inheritance::Castable;
        use style::values::computed::AnimationTimeline;
        let mut pending = Vec::new();
        {
            let sets = self.sets.sets.read();
            let roots = self.rooted_animation_nodes.borrow();
            for (key, set) in sets.iter() {
                for animation in &set.animations {
                    if animation.timeline.is_auto()
                        || animation.script_controlled
                        || animation.state == AnimationState::Canceled
                    {
                        continue;
                    }
                    // A paused effect keeps its last sample even when the named
                    // source changes. Allow a first sample on a newly attached timeline.
                    if (only_inactive || matches!(animation.state, AnimationState::Paused(_)))
                        && animation.scroll_progress.is_some()
                    {
                        continue;
                    }
                    if let Some(node) = roots.get(&NoTrace(key.node)) {
                        pending.push((
                            key.clone(),
                            node.as_rooted(),
                            animation.script_id,
                            animation.timeline.clone(),
                            animation.attachment_range.clone(),
                        ));
                    }
                }
            }
        }
        let mut changed = false;
        for (key, node, id, timeline, range) in pending {
            let Some(owner) = node.downcast::<crate::dom::element::Element>() else {
                continue;
            };
            let mut intervals = None;
            let position = match &timeline {
                AnimationTimeline::Timeline(name) if name.value.is_none() => Some(0.),
                _ => {
                    resolve(cx, owner, &timeline, key.pseudo_element.clone()).and_then(|(source, axis, insets, options)| match insets {
                        Some(values) => {
                            let view = crate::dom::types::ViewTimeline::measure_for(
                                cx, &source, axis, &values,
                            )?;
                            if view.end <= view.start {
                                return None;
                            }
                            let (start, end) = view.bounds(&range);
                            intervals = view.keyframe_intervals(start, end);
                            Some(crate::dom::scrolltimeline::range_progress(
                                view.offset - view.start,
                                start,
                                end,
                            ))
                        },
                        None => progress(cx, &source, axis, &options, Some(&range)),
                    })
                },
            };
            {
                let mut sets = self.sets.sets.write();
                let Some(set) = sets.get_mut(&key) else {
                    continue;
                };
                let Some(animation) = set
                    .animations
                    .iter_mut()
                    .find(|a| {
                        a.script_id == id && a.timeline == timeline &&
                        a.attachment_range == range && !a.script_controlled
                    })
                else {
                    continue;
                };
                let offsets_changed = animation.set_keyframe_intervals(intervals);
                if !offsets_changed && animation.scroll_progress == position {
                    continue;
                }
                animation.scroll_progress = position;
                set.dirty = true;
            }
            changed = true;
            node.dirty(cx.no_gc(), NodeDamage::Style);
        }
        changed
    }

    pub(crate) fn update_for_new_timeline_value(&self, window: &Window, now: f64) {
        let pipeline_id = window.pipeline_id();
        let mut sets = self.sets.sets.write();

        for (key, set) in sets.iter_mut() {
            self.start_pending_animations(key, set, now, pipeline_id);

            // When necessary, iterate our running animations to the next iteration.
            if now > self.timeline_value_at_last_dirty.get() {
                for animation in set.animations.iter_mut() {
                    if animation.timeline.is_auto() && animation.iterate_if_necessary(now) {
                        self.add_animation_event(
                            key,
                            animation,
                            TransitionOrAnimationEventType::AnimationIteration,
                            now,
                            pipeline_id,
                        );
                    }
                }
            }

            self.finish_running_animations(key, set, now, pipeline_id);
        }

        self.unroot_unused_nodes(&sets);
    }

    /// Cancel animations for the given node, if any exist.
    pub(crate) fn cancel_animations_for_node(&self, node: &Node) {
        if !node.get_flag(NodeFlags::HAS_EVER_ANIMATED) {
            return;
        }

        let opaque_node = node.to_opaque();
        let animation_keys = [
            AnimationSetKey::new_for_non_pseudo(opaque_node),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::Marker),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::Before),
            AnimationSetKey::new_for_pseudo(opaque_node, PseudoElement::After),
        ];

        let mut animations = self.sets.sets.write();
        for key in animation_keys {
            if let Some(set) = animations.get_mut(&key) {
                set.cancel_all_animations();
            }
        }

        self.animating_images().write().remove(opaque_node);
        self.rooted_image_nodes
            .borrow_mut()
            .remove(&NoTrace(opaque_node));
    }

    // Inline SVG graphics are painted by their outer viewport and therefore
    // have no independent CSS fragment. Check the viewport without querying
    // geometry or reentering layout under the animation write lock.
    fn rendered_by_svg_viewport(node: &Node) -> bool {
        use crate::dom::types::{Element, SVGGraphicsElement};
        if !node.is::<SVGGraphicsElement>() || !node.is_connected() {
            return false;
        }
        let Some(viewport) = node.outer_svg_viewport() else {
            return false;
        };
        // A hidden inner group suppresses painting but does not remove the
        // child's animation. Only the target and its CSS viewport own boxes.
        viewport.upcast::<Node>().is_being_rendered(None)
            && node
                .downcast::<Element>()
                .is_some_and(|target| !target.is_styled() || !target.is_display_none())
    }

    /// This does five things:
    ///  - Cancel animations for any nodes that are no longer being rendered or delegating rendering.
    ///  - Process any new animations that were discovered after reflow.
    ///  - Collect pending events for any animations that changed state.
    ///  - Root any nodes with newly animating images
    ///  - Schedule an image update for newly animating images
    pub(crate) fn do_post_reflow_update(
        &self,
        cx: &mut js::context::JSContext,
        window: &Window,
        now: f64,
    ) {
        self.scroll_timelines_may_have_changed.set(true);
        let mut canceled = Vec::new();
        let mut sets = self.sets.sets.write();
        {
            let rooted_nodes = self.rooted_animation_nodes.borrow();
            for (key, set) in sets.iter_mut() {
                if rooted_nodes.get(&NoTrace(key.node)).is_some_and(|node| {
                    // Overlay pseudos are rendered by Paint without a layout fragment.
                    if key.pseudo_element.as_ref().is_some_and(|pseudo| {
                        matches!(pseudo, PseudoElement::ViewTransition)
                            || pseudo.transition_name().is_some()
                    }) {
                        return !node.is_connected();
                    }
                    !node.is_being_rendered_or_delegates_rendering(key.pseudo_element.clone())
                        && !(key.pseudo_element.is_none() && Self::rendered_by_svg_viewport(node))
                }) {
                    set.cancel_all_animations();
                }
            }
        }

        let pipeline_id = window.pipeline_id();
        self.root_newly_animating_dom_nodes(&sets);

        for (key, set) in sets.iter_mut() {
            if let Some(owner) = self.rooted_animation_nodes.borrow().get(&NoTrace(key.node)) {
                for id in set
                    .animations
                    .iter()
                    .filter(|entry| entry.state == AnimationState::Canceled)
                    .map(|entry| entry.script_id)
                    .chain(
                        set.transitions
                            .iter()
                            .filter(|entry| entry.state == AnimationState::Canceled)
                            .map(|entry| entry.script_id),
                    )
                {
                    canceled.push((owner.as_rooted(), id));
                }
            }
            self.handle_canceled_animations(key, set, now, pipeline_id);
            self.handle_new_animations(key, set, now, pipeline_id);
        }

        // Remove empty states from our collection of states in order to free
        // up space as soon as we are no longer tracking any animations for
        // a node.
        sets.retain(|_, state| !state.is_empty());
        let have_running_animations = sets.values().any(|set| self.needs_frames_for_set(set));
        drop(sets);

        // Cancel reflected effects after dropping the Stylo lock. This also
        // settles promises when script never queries getAnimations() again.
        for (owner, id) in canceled {
            if let Some(element) = owner.downcast::<crate::dom::element::Element>() {
                crate::dom::animation::Animation::remove_css_owner(cx, element, id);
            }
        }

        self.update_running_animations_presence(window, have_running_animations);

        // Cancel animations for any images that are no longer rendering.
        self.rooted_image_nodes
            .borrow_mut()
            .retain(|opaque_node, node| {
                if node.is_being_rendered(None) {
                    return true;
                }
                self.animating_images.write().remove(opaque_node.0);
                false
            });

        if self.animating_images().write().clear_dirty() {
            self.root_nodes_with_newly_animating_images();
            self.maybe_schedule_image_animation_update(window, now);
        }
    }

    pub(crate) fn update_active_image_animation_frames(&self, window: &Window, now: f64) {
        if self.animating_images.read().is_empty() {
            return;
        }

        let near_nodes = self.image_nodes_near_viewport(window);
        let mut animating_images = self.animating_images.write();

        // Going back in a streamed animation is expensive, so when several nodes show the same one,
        // only one of them decides about its frame.
        let mut streamed_image_nodes: FxHashMap<_, OpaqueNode> = FxHashMap::default();
        for (node, state) in &animating_images.node_to_state_map {
            if state.image.streamed_animation.is_some() && near_nodes.contains(node) {
                streamed_image_nodes
                    .entry(state.image_key())
                    .and_modify(|chosen| {
                        if node.0 < chosen.0 {
                            *chosen = *node;
                        }
                    })
                    .or_insert(*node);
            }
        }

        let updates = animating_images
            .node_to_state_map
            .iter_mut()
            .filter_map(|(node, state)| {
                // An animation that is not updated for a while catches up later.
                if !near_nodes.contains(node) ||
                    !state.update_frame_for_animation_timeline_value(now)
                {
                    return None;
                }

                let image = &state.image;
                if let Some(streamed_animation) = &image.streamed_animation {
                    let image_key = image.id?;
                    if streamed_image_nodes.get(&image.id) == Some(node) {
                        let descriptor = image.webrender_image_descriptor_and_offset_for_frame()?;
                        let paint_api = window.paint_api().clone();
                        streamed_animation.request_frame(state.active_frame, move |data| {
                            paint_api.update_images(
                                image_key.into(),
                                [ImageUpdate::UpdateStreamedAnimation(
                                    image_key,
                                    descriptor,
                                    SerializableImageData::Raw(GenericSharedMemory::from_vec(data)),
                                )]
                                .into(),
                            );
                        });
                    }
                    return None;
                }

                let frame = image
                    .frame_data(state.active_frame)
                    .expect("No frame found")
                    .clone();
                if let Some(mut descriptor) =
                    image.webrender_image_descriptor_and_offset_for_frame()
                {
                    descriptor.offset = frame.byte_range.start as i32;
                    Some(ImageUpdate::UpdateImageForAnimation(
                        image.id.unwrap(),
                        descriptor,
                    ))
                } else {
                    error!("Doing normal image update which will be slow!");
                    None
                }
            })
            .collect();
        drop(animating_images);
        window
            .paint_api()
            .update_images(window.webview_id().into(), updates);

        self.maybe_schedule_image_animation_update(window, now);
    }

    fn root_nodes_with_newly_animating_images(&self) {
        let mut rooted_nodes = self.rooted_image_nodes.borrow_mut();
        for opaque_node in self.animating_images.read().node_to_state_map.keys() {
            root_node_and_mark_as_having_animated(&mut rooted_nodes, *opaque_node);
        }
    }

    /// Whether the image of this node might be visible now or after scrolling a bit. This only looks
    /// at the most recent layout.
    fn is_image_node_near_viewport(&self, window: &Window, opaque_node: OpaqueNode) -> bool {
        let rooted_nodes = self.rooted_image_nodes.borrow();
        let Some(node) = rooted_nodes.get(&NoTrace(opaque_node)) else {
            return true;
        };
        // The backgrounds of these elements can cover the entire canvas.
        if node.is::<HTMLHtmlElement>() || node.is::<HTMLBodyElement>() {
            return true;
        }
        let Some(rect) = node.border_box_without_reflow() else {
            return true;
        };
        let viewport = window.viewport_details().size;
        let (width, height) = (viewport.width, viewport.height);
        rect.max_x().to_f32_px() >= -width &&
            rect.min_x().to_f32_px() <= 2. * width &&
            rect.max_y().to_f32_px() >= -height &&
            rect.min_y().to_f32_px() <= 2. * height
    }

    /// The nodes with animated images that have to be kept up to date.
    fn image_nodes_near_viewport(&self, window: &Window) -> FxHashSet<OpaqueNode> {
        let nodes: Vec<_> = self
            .animating_images
            .read()
            .node_to_state_map
            .keys()
            .copied()
            .collect();
        nodes
            .into_iter()
            .filter(|node| self.is_image_node_near_viewport(window, *node))
            .collect()
    }

    fn maybe_schedule_image_animation_update(&self, window: &Window, now: f64) {
        let near_nodes = self.image_nodes_near_viewport(window);
        let mut next_frame: Option<Duration> = None;
        let mut distant_nodes = self.distant_image_nodes.borrow_mut();
        distant_nodes.clear();
        for (node, state) in &self.animating_images.read().node_to_state_map {
            let Some(duration) = state.duration_to_next_frame(now) else {
                continue;
            };
            if near_nodes.contains(node) {
                next_frame = Some(next_frame.map_or(duration, |other| other.min(duration)));
            } else {
                distant_nodes.push(*node);
            }
        }
        drop(distant_nodes);

        self.next_image_frame_time
            .set(next_frame.map(|duration| Instant::now() + duration));
        self.schedule_image_timer(window);
    }

    fn schedule_image_timer(&self, window: &Window) {
        with_script_thread(|script_thread| {
            if let Some(current_timer_id) = self.image_callback_timer_id.take() {
                script_thread.cancel_timer(current_timer_id);
            }

            let until_next_frame = self
                .next_image_frame_time
                .get()
                .map(|time| time.saturating_duration_since(Instant::now()));
            let until_next_check = (!self.distant_image_nodes.borrow().is_empty())
                .then_some(DISTANT_IMAGE_CHECK_INTERVAL);
            let Some(duration) = until_next_frame.into_iter().chain(until_next_check).min() else {
                return;
            };

            let trusted_window = Trusted::new(window);
            let timer_id = script_thread.schedule_timer(timers::TimerEventRequest {
                callback: Box::new(move || {
                    let window = trusted_window.root();
                    let document = window.Document();
                    document
                        .animation_manager()
                        .handle_image_timer(&window, &document);
                }),
                duration,
            });
            self.image_callback_timer_id.set(Some(timer_id));
        })
    }

    fn handle_image_timer(&self, window: &Window, document: &Document) {
        self.image_callback_timer_id.set(None);
        let frame_is_due = self
            .next_image_frame_time
            .get()
            .is_some_and(|time| time <= Instant::now());
        if frame_is_due || !document.is_fully_active() {
            // The next timer is scheduled after the update.
            document.set_has_pending_animated_image_update();
            return;
        }

        // Timers cannot be scheduled while they are dispatched.
        let trusted_window = Trusted::new(window);
        window
            .as_global_scope()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(check_distant_images: move |_cx| {
                let window = trusted_window.root();
                window.Document().animation_manager().check_distant_images(&window);
            }));
    }

    fn check_distant_images(&self, window: &Window) {
        if self
            .distant_image_nodes
            .borrow()
            .iter()
            .any(|node| self.is_image_node_near_viewport(window, *node))
        {
            window.Document().set_has_pending_animated_image_update();
        } else if self.image_callback_timer_id.get().is_none() {
            self.schedule_image_timer(window);
        }
    }

    fn needs_frames_for_set(&self, set: &ElementAnimationSet) -> bool {
        let is_active =
            |state: &AnimationState| matches!(state, AnimationState::Pending | AnimationState::Running);
        set.transitions
            .iter()
            .any(|transition| is_active(&transition.state))
            || set.animations.iter().any(|animation| {
                // Script requests its own frames for the animations that it controls.
                is_active(&animation.state)
                    && !animation.script_controlled
                    && (animation.timeline.is_auto()
                        || self.scroll_timelines_may_have_changed.get())
            })
    }

    /// For how many seconds `Paint` may show all animations on its own, if it can. Nothing that
    /// script can notice may happen during this time, such as the end of an iteration.
    pub(crate) fn possible_effect_playback(&self, document: &Document, now: f64) -> Option<f64> {
        if !self.has_running_animations.get() ||
            document.has_active_request_animation_frame_callbacks() ||
            self.next_effect_playback_attempt
                .get()
                .is_some_and(|time| Instant::now() < time)
        {
            return None;
        }

        let mut end = now + MAXIMUM_EFFECT_PLAYBACK;
        let sets = self.sets.sets.read();
        let mut nodes = FxHashSet::default();
        for (key, set) in sets.iter().filter(|(_, set)| set.needs_animation_ticks()) {
            if !set.transitions.is_empty() {
                return None;
            }
            for animation in &set.animations {
                if animation.state != AnimationState::Running ||
                    !animation.timeline.is_auto() ||
                    animation.script_controlled ||
                    animation.duration < MINIMUM_EFFECT_PLAYBACK
                {
                    return None;
                }
                end = end.min(animation.started_at + animation.current_iteration_duration());
            }
            nodes.insert(key.node);
        }
        drop(sets);

        let duration = end - now;
        (duration >= MINIMUM_EFFECT_PLAYBACK && !document.observes_intersections_within(&nodes))
            .then_some(duration)
    }

    pub(crate) fn set_effect_playback(&self, duration: Option<f64>) {
        let now = Instant::now();
        self.effect_playback_end
            .set(duration.map(|duration| now + Duration::from_secs_f64(duration)));
        self.next_effect_playback_attempt
            .set(duration.is_none().then(|| now + EFFECT_PLAYBACK_RETRY_DELAY));
    }

    /// `Paint` is ahead of the animation timeline while it shows the animations on its own.
    /// Returns whether it did, so that the timeline has to be updated before script runs.
    pub(crate) fn take_effect_playback(&self) -> bool {
        self.effect_playback_end.take().is_some()
    }

    /// Whether script has to produce the next frame of any animation.
    pub(crate) fn needs_frames_from_script(&self) -> bool {
        self.needs_frames() &&
            self.effect_playback_end
                .get()
                .is_none_or(|end| Instant::now() >= end)
    }

    /// Whether any animation can change in the next frame if nothing else happens.
    fn needs_frames(&self) -> bool {
        self.sets
            .sets
            .read()
            .values()
            .any(|set| self.needs_frames_for_set(set))
    }

    /// Stop requesting frames if no animation needs them any more. Pages that change something
    /// in every frame need frames again after each of them, so wait for one without a reflow.
    pub(crate) fn update_presence_after_sampling(&self, window: &Window) {
        if self.has_running_animations.get() &&
            self.scroll_timelines_are_settled.get() &&
            !self.needs_frames()
        {
            self.update_running_animations_presence(window, false);
        }
    }

    fn update_running_animations_presence(&self, window: &Window, new_value: bool) {
        let had_running_animations = self.has_running_animations.get();
        if new_value == had_running_animations {
            return;
        }

        self.has_running_animations.set(new_value);
        self.handle_animation_presence_or_pending_events_change(window);
    }

    fn handle_animation_presence_or_pending_events_change(&self, window: &Window) {
        let has_running_animations = self.has_running_animations.get();
        let has_pending_events = !self.pending_events.borrow().is_empty();

        // Do not send the AnimationCallbacksAbsent state until all pending
        // animation events are delivered.
        let state = match has_running_animations || has_pending_events {
            true => AnimationsPresentState::AnimationsPresent,
            false => AnimationsPresentState::NoAnimationsPresent,
        };
        window.send_to_constellation(ScriptToConstellationMessage::ChangeRunningAnimationsState(
            state,
        ));
    }

    pub(crate) fn running_animation_count(&self) -> usize {
        self.sets
            .sets
            .read()
            .values()
            .map(|state| state.running_animation_and_transition_count())
            .sum()
    }

    /// Walk through the list of pending animations and start all of the ones that
    /// have left the delay phase.
    fn start_pending_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            if animation.timeline.is_auto()
                && animation.state == AnimationState::Pending
                && animation.started_at <= now
            {
                animation.state = AnimationState::Running;
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationStart,
                    now,
                    pipeline_id,
                );
            }
        }

        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Pending && transition.start_time <= now {
                transition.state = AnimationState::Running;
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionStart,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Walk through the list of running animations and remove all of the ones that
    /// have ended.
    fn finish_running_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            if !animation.script_controlled
                && animation.state == AnimationState::Running
                && animation.timeline.is_auto()
                && animation.has_ended(now)
            {
                animation.state = AnimationState::Finished;
                self.has_newly_finished_animations.set(true);
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationEnd,
                    now,
                    pipeline_id,
                );
            }
        }

        for transition in set.transitions.iter_mut() {
            if transition.state == AnimationState::Running && transition.has_ended(now) {
                transition.state = AnimationState::Finished;
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionEnd,
                    now,
                    pipeline_id,
                );
            }
        }
    }

    /// Send events for canceled animations. Currently this only handles canceled
    /// transitions, but eventually this should handle canceled CSS animations as
    /// well.
    fn handle_canceled_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for transition in &set.transitions {
            if transition.state == AnimationState::Canceled {
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionCancel,
                    now,
                    pipeline_id,
                );
            }
        }

        for animation in &set.animations {
            if animation.state == AnimationState::Canceled {
                self.add_animation_event(
                    key,
                    animation,
                    TransitionOrAnimationEventType::AnimationCancel,
                    now,
                    pipeline_id,
                );
            }
        }

        set.clear_canceled_animations();
    }

    fn handle_new_animations(
        &self,
        key: &AnimationSetKey,
        set: &mut ElementAnimationSet,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        for animation in set.animations.iter_mut() {
            animation.is_new = false;
        }

        for transition in set.transitions.iter_mut() {
            if transition.is_new {
                self.add_transition_event(
                    key,
                    transition,
                    TransitionOrAnimationEventType::TransitionRun,
                    now,
                    pipeline_id,
                );
                transition.is_new = false;
            }
        }
    }

    /// Ensure that all nodes with new animations are rooted. This should be called
    /// immediately after a restyle, to ensure that these addresses are still valid.
    fn root_newly_animating_dom_nodes(
        &self,
        sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>,
    ) {
        let mut rooted_nodes = self.rooted_animation_nodes.borrow_mut();
        for (key, set) in sets.iter() {
            let opaque_node = key.node;
            if rooted_nodes.contains_key(&NoTrace(opaque_node)) {
                continue;
            }

            if set.animations.iter().any(|animation| animation.is_new)
                || set.transitions.iter().any(|transition| transition.is_new)
            {
                root_node_and_mark_as_having_animated(&mut rooted_nodes, opaque_node);
            }
        }
    }

    // Unroot any nodes that we have rooted but are no longer tracking animations for.
    fn unroot_unused_nodes(&self, sets: &style::FxHashMap<AnimationSetKey, ElementAnimationSet>) {
        let pending_events = self.pending_events.borrow();
        let nodes: style::FxHashSet<OpaqueNode> = sets.keys().map(|key| key.node).collect();
        let pending_nodes: style::FxHashSet<OpaqueNode> =
            pending_events.iter().map(|event| event.node).collect();
        self.rooted_animation_nodes
            .borrow_mut()
            .retain(|node, _| nodes.contains(&node.0) || pending_nodes.contains(&node.0));
    }

    fn add_transition_event(
        &self,
        key: &AnimationSetKey,
        transition: &Transition,
        event_type: TransitionOrAnimationEventType,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        // Calculate the `elapsed-time` property of the event and take the absolute
        // value to prevent -0 values.
        let elapsed_time = match event_type {
            TransitionOrAnimationEventType::TransitionRun |
            TransitionOrAnimationEventType::TransitionStart => transition
                .property_animation
                .duration
                .min((-transition.delay).max(0.)),
            TransitionOrAnimationEventType::TransitionEnd => transition.property_animation.duration,
            TransitionOrAnimationEventType::TransitionCancel => {
                (now - transition.start_time).max(0.)
            },
            _ => unreachable!(),
        }
        .abs();

        self.pending_events
            .borrow_mut()
            .push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type,
                node: key.node,
                pseudo_element: key.pseudo_element.clone(),
                property_or_animation_name: transition
                    .property_animation
                    .property_id()
                    .name()
                    .into(),
                elapsed_time,
            });
    }

    /// A script seek or effect replacement can cross the end boundary independently
    /// of the original CSS duration. Queue events on the owning element as usual.
    pub(crate) fn update_script_animation_boundary(
        &self,
        window: &Window,
        node: OpaqueNode,
        id: u64,
        finished: bool,
        elapsed: f64,
    ) {
        let mut sets = self.sets.sets.write();
        for (key, set) in sets.iter_mut().filter(|(key, _)| key.node == node) {
            let Some(animation) = set.animations.iter_mut().find(|entry| entry.script_id == id) else {
                continue;
            };
            if animation.state == AnimationState::Canceled ||
                (animation.state == AnimationState::Finished) == finished
            {
                return;
            }
            let pipeline_id = window.pipeline_id();
            if finished && animation.state == AnimationState::Pending {
                self.add_animation_event(
                    key, animation, TransitionOrAnimationEventType::AnimationStart,
                    window.Document().current_animation_timeline_value(), pipeline_id,
                );
            }
            animation.state = if finished {
                AnimationState::Finished
            } else {
                AnimationState::Running
            };
            self.pending_events.borrow_mut().push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type: if finished {
                    TransitionOrAnimationEventType::AnimationEnd
                } else {
                    TransitionOrAnimationEventType::AnimationStart
                },
                node,
                pseudo_element: key.pseudo_element.clone(),
                property_or_animation_name: animation.name.clone(),
                elapsed_time: elapsed,
            });
            return;
        }
    }

    fn add_animation_event(
        &self,
        key: &AnimationSetKey,
        animation: &Animation,
        event_type: TransitionOrAnimationEventType,
        now: f64,
        pipeline_id: PipelineId,
    ) {
        let iteration_index = match animation.iteration_state {
            KeyframesIterationState::Finite(current, _) |
            KeyframesIterationState::Infinite(current) => current,
        };

        let active_duration = match animation.iteration_state {
            KeyframesIterationState::Finite(_, max) => max * animation.duration,
            KeyframesIterationState::Infinite(_) => f64::MAX,
        };

        // Calculate the `elapsed-time` property of the event and take the absolute
        // value to prevent -0 values.
        let elapsed_time = match event_type {
            TransitionOrAnimationEventType::AnimationStart => {
                (-animation.delay).max(0.).min(active_duration)
            },
            TransitionOrAnimationEventType::AnimationIteration => {
                iteration_index * animation.duration
            },
            TransitionOrAnimationEventType::AnimationEnd => {
                (iteration_index * animation.duration) + animation.current_iteration_duration()
            },
            TransitionOrAnimationEventType::AnimationCancel => {
                (iteration_index * animation.duration) + (now - animation.started_at).max(0.)
            },
            _ => unreachable!(),
        }
        .abs();

        self.pending_events
            .borrow_mut()
            .push(TransitionOrAnimationEvent {
                pipeline_id,
                event_type,
                node: key.node,
                pseudo_element: key.pseudo_element.clone(),
                property_or_animation_name: animation.name.clone(),
                elapsed_time,
            });
    }

    /// An implementation of the final steps of
    /// <https://drafts.csswg.org/web-animations-1/#update-animations-and-send-events>.
    pub(crate) fn send_pending_events(&self, window: &Window, cx: &mut js::context::JSContext) {
        // > 4. Let events to dispatch be a copy of doc’s pending animation event queue.
        // > 5. Clear doc’s pending animation event queue.
        //
        // Take all of the events here, in case sending one of these events
        // triggers adding new events by forcing a layout.
        let events = std::mem::take(&mut *self.pending_events.safe_borrow_mut(cx.no_gc()));
        if events.is_empty() {
            return;
        }

        // > 6. Perform a stable sort of the animation events in events to dispatch as follows:
        // >    1. Sort the events by their scheduled event time such that events that were
        // >       scheduled to occur earlier sort before events scheduled to occur later, and
        // >       events whose scheduled event time is unresolved sort before events with a
        // >       resolved scheduled event time.
        // >    2. Within events with equal scheduled event times, sort by their composite
        // >       order.
        //
        // TODO: Sorting of animation events isn't done yet.

        // 7. Dispatch each of the events in events to dispatch at their corresponding
        // target using the order established in the previous step.
        for event in events.into_iter() {
            // We root the node here to ensure that sending this event doesn't
            // unroot it as a side-effect.
            let node = match self
                .rooted_animation_nodes
                .borrow()
                .get(&NoTrace(event.node))
            {
                Some(node) => DomRoot::from_ref(&**node),
                None => {
                    warn!("Tried to send an event for an unrooted node");
                    continue;
                },
            };

            let event_atom = match event.event_type {
                TransitionOrAnimationEventType::AnimationEnd => atom!("animationend"),
                TransitionOrAnimationEventType::AnimationStart => atom!("animationstart"),
                TransitionOrAnimationEventType::AnimationCancel => atom!("animationcancel"),
                TransitionOrAnimationEventType::AnimationIteration => atom!("animationiteration"),
                TransitionOrAnimationEventType::TransitionCancel => atom!("transitioncancel"),
                TransitionOrAnimationEventType::TransitionEnd => atom!("transitionend"),
                TransitionOrAnimationEventType::TransitionRun => atom!("transitionrun"),
                TransitionOrAnimationEventType::TransitionStart => atom!("transitionstart"),
            };
            let parent = EventInit {
                bubbles: true,
                cancelable: false,
                composed: false,
            };

            let property_or_animation_name =
                TracedDOMString::from(event.property_or_animation_name).root();
            let pseudo_element = event
                .pseudo_element
                .map_or_else(DOMString::new, |pseudo_element| {
                    DOMString::from(pseudo_element.to_css_string())
                });
            // A finite CSS duration may exceed the range of AnimationEvent's float.
            let elapsed_time = Finite::wrap(event.elapsed_time.min(f32::MAX as f64) as f32);
            let window = node.owner_window();

            if event.event_type.is_transition_event() {
                let event_init = TransitionEventInit {
                    parent,
                    propertyName: property_or_animation_name,
                    elapsedTime: elapsed_time,
                    pseudoElement: pseudo_element,
                };
                TransitionEvent::new(cx, &window, event_atom, &event_init)
                    .upcast::<Event>()
                    .fire(cx, node.upcast());
            } else {
                let event_init = AnimationEventInit {
                    parent,
                    animationName: property_or_animation_name,
                    elapsedTime: elapsed_time,
                    pseudoElement: pseudo_element,
                };
                AnimationEvent::new(cx, &window, event_atom, &event_init)
                    .upcast::<Event>()
                    .fire(cx, node.upcast());
            }
        }

        if self.pending_events.borrow().is_empty() {
            self.handle_animation_presence_or_pending_events_change(window);
        }
    }
}

/// The type of transition event to trigger. These are defined by
/// CSS Transitions § 6.1 and CSS Animations § 4.2
#[derive(Clone, Debug, Deserialize, JSTraceable, MallocSizeOf, Serialize)]
pub(crate) enum TransitionOrAnimationEventType {
    /// "The transitionrun event occurs when a transition is created (i.e., when it
    /// is added to the set of running transitions)."
    TransitionRun,
    /// "The transitionstart event occurs when a transition’s delay phase ends."
    TransitionStart,
    /// "The transitionend event occurs at the completion of the transition. In the
    /// case where a transition is removed before completion, such as if the
    /// transition-property is removed, then the event will not fire."
    TransitionEnd,
    /// "The transitioncancel event occurs when a transition is canceled."
    TransitionCancel,
    /// "The animationstart event occurs at the start of the animation. If there is
    /// an animation-delay then this event will fire once the delay period has expired."
    AnimationStart,
    /// "The animationiteration event occurs at the end of each iteration of an
    /// animation, except when an animationend event would fire at the same time."
    AnimationIteration,
    /// "The animationend event occurs when the animation finishes"
    AnimationEnd,
    /// "The animationcancel event occurs when the animation stops running in a way
    /// that does not fire an animationend event..."
    AnimationCancel,
}

impl TransitionOrAnimationEventType {
    /// Whether or not this event is a transition-related event.
    pub(crate) fn is_transition_event(&self) -> bool {
        match *self {
            Self::TransitionRun |
            Self::TransitionEnd |
            Self::TransitionCancel |
            Self::TransitionStart => true,
            Self::AnimationEnd |
            Self::AnimationIteration |
            Self::AnimationStart |
            Self::AnimationCancel => false,
        }
    }
}

#[derive(Deserialize, JSTraceable, MallocSizeOf, Serialize)]
/// A transition or animation event.
pub(crate) struct TransitionOrAnimationEvent {
    /// The pipeline id of the layout task that sent this message.
    #[no_trace]
    pub(crate) pipeline_id: PipelineId,
    /// The type of transition event this should trigger.
    pub(crate) event_type: TransitionOrAnimationEventType,
    /// The address of the node which owns this transition.
    #[no_trace]
    pub(crate) node: OpaqueNode,
    /// The pseudo element for this transition or animation, if applicable.
    #[no_trace]
    pub(crate) pseudo_element: Option<PseudoElement>,
    /// The name of the property that is transitioning (in the case of a transition)
    /// or the name of the animation (in the case of an animation).
    #[no_trace]
    pub(crate) property_or_animation_name: Atom,
    /// The elapsed time property to send with this transition event.
    pub(crate) elapsed_time: f64,
}

/// Inserts [opaque_node] into [rooted_nodes], if it isn't already present. This should be
/// called immediately after a restyle, to ensure that these addresses are still valid.
fn root_node_and_mark_as_having_animated(
    rooted_nodes: &mut FxHashMap<NoTrace<OpaqueNode>, Dom<Node>>,
    opaque_node: OpaqueNode,
) {
    #[expect(unsafe_code)]
    rooted_nodes.entry(NoTrace(opaque_node)).or_insert_with(|| {
        // SAFETY: This should be safe as this method is run directly after layout,
        // which should not remove any nodes.
        let address = UntrustedNodeAddress(opaque_node.0 as *const c_void);
        let node = unsafe { DomRoot::from_ref(&*from_untrusted_node_address(address)) };
        node.set_flag(NodeFlags::HAS_EVER_ANIMATED, true);
        node.as_traced()
    });
}
