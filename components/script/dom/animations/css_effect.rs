/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::*;
use crate::dom::cssanimation::CSSAnimation;
use crate::dom::csstransition::CSSTransition;
use crate::dom::element::Element;
use crate::dom::node::Node;
use script_bindings::codegen::GenericBindings::AnimationEffectBinding::{
    FillMode, PlaybackDirection,
};
use style::animation::{AnimationSetKey, AnimationState, KeyframesIterationState, ScriptKeyframe};
use style::properties::longhands::animation_direction::computed_value::single_value::T as Direction;
use style::properties::longhands::animation_fill_mode::computed_value::single_value::T as Fill;
use style::selector_parser::PseudoElement;
use style_traits::ToCss;

/// Copy computed values under the Stylo read lock. Reflection and sampling can
/// trigger GC or layout, so neither may run until this snapshot is released.
struct CssEffect {
    id: u64,
    name: DOMString,
    timeline: style::values::computed::AnimationTimeline,
    attachment_range: Option<style::animation::AttachmentRange>,
    transition: bool,
    composition: style::values::computed::AnimationComposition,
    pseudo: Option<PseudoElement>,
    start: f64,
    paused: Option<f64>,
    delay: f64,
    duration: Option<f64>,
    iterations: f64,
    fill: FillMode,
    direction: PlaybackDirection,
    frames: Vec<ScriptKeyframe>,
}

fn snapshot(owner: &Element) -> Vec<CssEffect> {
    let node = owner.upcast::<Node>();
    let sets = node.owner_doc().animation_manager().sets();
    let sets = sets.sets.read();
    let mut effects = Vec::new();
    let mut pseudos = vec![
        None,
        Some(PseudoElement::Marker),
        Some(PseudoElement::Before),
        Some(PseudoElement::After),
    ];
    if let Some(data) = owner.rare_data().as_ref() {
        pseudos.extend(data.transition_styles.pseudos.iter().cloned().map(Some));
    }
    for pseudo in pseudos {
        let key = AnimationSetKey::new(node.to_opaque(), pseudo.clone());
        let Some(set) = sets.get(&key) else { continue };
        let first_transition = effects.len();
        for transition in &set.transitions {
            if transition.state == AnimationState::Canceled {
                continue;
            }
            let property = &transition.property_animation;
            effects.push(CssEffect {
                id: transition.script_id,
                name: property.property_id().to_css_string().into(),
                timeline: style::values::computed::AnimationTimeline::Auto,
                attachment_range: None,
                transition: true,
                composition: style::values::computed::AnimationComposition::Replace,
                pseudo: pseudo.clone(),
                start: transition.start_time - transition.delay,
                paused: None,
                delay: transition.delay,
                duration: Some(property.duration),
                iterations: 1.,
                fill: FillMode::Backwards,
                direction: PlaybackDirection::Normal,
                frames: property.script_keyframes(),
            });
        }
        effects[first_transition..].sort_by(|a, b| a.name.str().cmp(&b.name.str()));
        for animation in &set.animations {
            if animation.state == AnimationState::Canceled {
                continue;
            }
            let (iteration, iterations) = match animation.iteration_state {
                KeyframesIterationState::Finite(current, max) => (current, max),
                KeyframesIterationState::Infinite(current) => (current, f64::INFINITY),
            };
            effects.push(CssEffect {
                id: animation.script_id,
                name: animation.name.to_string().into(),
                timeline: animation.timeline.clone(),
                attachment_range: Some(animation.attachment_range.clone()),
                transition: false,
                composition: animation.composition,
                pseudo: pseudo.clone(),
                start: animation.started_at - animation.delay - iteration * animation.duration,
                paused: match animation.state {
                    AnimationState::Paused(_) if !animation.timeline.is_auto() => {
                        let count = if iterations.is_finite() {
                            iterations
                        } else {
                            1.
                        };
                        Some(animation.scroll_progress.unwrap_or(0.) * animation.duration * count)
                    },
                    AnimationState::Paused(progress) => {
                        Some((iteration + progress) * animation.duration + animation.delay)
                    },
                    _ => None,
                },
                delay: animation.delay,
                duration: (!animation.auto_duration).then_some(animation.duration),
                iterations,
                fill: match animation.fill_mode {
                    Fill::Forwards => FillMode::Forwards,
                    Fill::Backwards => FillMode::Backwards,
                    Fill::Both => FillMode::Both,
                    Fill::None => FillMode::None,
                },
                direction: match animation.direction {
                    Direction::Normal => PlaybackDirection::Normal,
                    Direction::Reverse => PlaybackDirection::Reverse,
                    Direction::Alternate => PlaybackDirection::Alternate,
                    Direction::AlternateReverse => PlaybackDirection::Alternate_reverse,
                },
                frames: animation.script_keyframes(),
            });
        }
    }
    effects
}

impl Animation {
    fn set_css_range(&self, mut range: style::animation::AttachmentRange) {
        let mut current = self.attachment_range.borrow_mut();
        if let Some(previous) = current.as_ref() {
            if self.ignore_css_range_start.get() {
                range.start = previous.start.clone();
            }
            if self.ignore_css_range_end.get() {
                range.end = previous.end.clone();
            }
        }
        *current = Some(range);
    }

    /// Script playback control takes sampling out of the CSS cascade, but the
    /// range still tracks style unless both boundaries were set by script.
    /// Avoid rebuilding keyframes or reflecting other animations every tick.
    pub(super) fn refresh_controlled_range(&self, cx: &mut JSContext) {
        if !self.css_controlled.get()
            || (self.ignore_css_range_start.get() && self.ignore_css_range_end.get())
        {
            return;
        }
        let (Some(id), Some(owner)) = (self.css_id.get(), self.css_owner.get()) else {
            return;
        };
        owner.style(cx);
        let node = owner.upcast::<Node>();
        let sets = node.owner_doc().animation_manager().sets();
        let sets = sets.sets.read();
        for pseudo in [
            None,
            Some(PseudoElement::Marker),
            Some(PseudoElement::Before),
            Some(PseudoElement::After),
        ] {
            let key = AnimationSetKey::new(node.to_opaque(), pseudo);
            if let Some(animation) = sets.get(&key).and_then(|set| {
                set.animations
                    .iter()
                    .find(|a| a.script_id == id && a.state != AnimationState::Canceled)
            }) {
                self.set_css_range(animation.attachment_range.clone());
                break;
            }
        }
    }

    pub(crate) fn sync_css(cx: &mut JSContext, owner: &Element) {
        let effects = snapshot(owner);
        let mut old: Vec<_> = owner
            .rare_data()
            .as_ref()
            .map(|data| {
                data.css_animations
                    .iter()
                    .map(|entry| entry.as_rooted())
                    .collect()
            })
            .unwrap_or_default();
        if effects.is_empty() && old.is_empty() {
            return;
        }
        let document = owner.upcast::<Node>().owner_doc();
        if effects.iter().any(|css| !css.timeline.is_auto()) {
            document.animation_manager().sample_scroll_timelines(cx);
        }
        let window = document.window();
        let mut active = Vec::new();
        for (index, css) in effects.into_iter().enumerate() {
            let is_new = !old.iter().any(|a| a.css_id.get() == Some(css.id));
            let animation =
                if let Some(index) = old.iter().position(|a| a.css_id.get() == Some(css.id)) {
                    old.remove(index)
                } else {
                    let animation = if css.transition {
                        CSSTransition::new(cx, window, css.name)
                    } else {
                        CSSAnimation::new(cx, window, css.name)
                    };
                    animation.css_id.set(Some(css.id));
                    animation.css_owner.set(Some(owner));
                    animation.set_the_timeline(Some(document.Timeline().upcast()));
                    let effect = KeyframeEffect::new(cx, window);
                    animation.set_the_associated_effect(cx, Some(effect.upcast()));
                    animation
                };
            animation.css_index.set(index);
            if let Some(range) = css.attachment_range {
                animation.set_css_range(range);
            }
            let paused = css.paused.is_some();
            if !animation.ignore_css_timeline.get() {
                if !css.timeline.is_auto() {
                    if let Some((source, axis, insets, options)) =
                        crate::dom::scrolltimeline::resolve(
                            cx,
                            owner,
                            &css.timeline,
                            css.pseudo.clone(),
                        )
                    {
                        if !animation
                            .timeline
                            .get()
                            .is_some_and(|current| match &insets {
                                Some(values) => current
                                    .downcast::<crate::dom::types::ViewTimeline>()
                                    .is_some_and(|t| t.matches(&source, axis, values)),
                                None => current
                                    .downcast::<ScrollTimeline>()
                                    .is_some_and(|t| t.matches(&source, axis, &options)),
                            })
                        {
                            let timeline = match insets {
                                Some(values) => {
                                    DomRoot::upcast(crate::dom::types::ViewTimeline::new(
                                        cx,
                                        window,
                                        None,
                                        Some(script_bindings::root::Dom::from_ref(&source)),
                                        axis,
                                        values,
                                    ))
                                },
                                None => ScrollTimeline::new(
                                    cx,
                                    window,
                                    None,
                                    Some(&source),
                                    axis,
                                    options,
                                ),
                            };
                            animation.set_the_timeline(Some(timeline.upcast()));
                            animation.start_time.set(Some(0.));
                            animation.hold_time.set(None);
                        }
                        animation.sample_clock(cx);
                    } else {
                        animation.set_the_timeline(None);
                        animation.start_time.set(None);
                        animation.hold_time.set(Some(0.));
                    }
                } else if animation.uses_scroll_clock() || animation.timeline.get().is_none() {
                    let time = animation.local_time().unwrap_or(0.);
                    animation.set_the_timeline(Some(document.Timeline().upcast()));
                    animation
                        .start_time
                        .set(animation.timeline_time().map(|now| now - time));
                    animation.hold_time.set(None);
                }
            }
            let changed = animation.last_css_paused.replace(paused) != paused;
            let start_moved = (animation.last_css_start.replace(css.start) - css.start).abs() > 0.001;
            if animation.css_controlled.get() && changed && !animation.ignore_css_play_state.get() {
                // Resuming a CSS animation on a script-assigned scroll
                // timeline must align with the scroller on the ready frame.
                let hold = if !paused && animation.uses_scroll_clock() {
                    None
                } else {
                    animation.local_time()
                };
                animation.hold_time.set(hold);
                animation.start_time.set(None);
                animation.queue_action(!paused);
                animation.resample(cx);
            }
            if !animation.css_controlled.get()
                && let Some(effect) = animation.GetEffect()
            {
                if let Some(frames) = effect.downcast::<KeyframeEffect>() {
                    if css.transition
                        && let Some(first) = css.frames.first()
                    {
                        effect.set_transition_easing(&first.easing);
                    }
                    frames.set_css_frames(
                        owner,
                        css.pseudo,
                        css.frames,
                        css.transition,
                        css.composition,
                    );
                }
                effect.set_css_timing(
                    css.delay,
                    css.duration,
                    css.iterations,
                    css.fill,
                    css.direction,
                );
                if !css.timeline.is_auto() && !paused {
                    if changed && animation.uses_scroll_clock() {
                        animation.start_time.set(Some(0.));
                        animation.hold_time.set(None);
                        animation.queue_action(true);
                    }
                } else if let Some(time) = css.paused {
                    if animation.start_time.get().is_some()
                        || (animation.has_pending_action() && animation.pending_play.get())
                    {
                        animation.queue_action(false);
                    }
                    animation.start_time.set(None);
                    animation.hold_time.set(Some(time * 1000.));
                } else if is_new
                    && (document.current_animation_timeline_value() - css.start).abs() < 0.000001
                {
                    animation.hold_time.set(Some(0.));
                    if css.transition {
                        animation
                            .pending_transition_start
                            .set(Some(css.start * 1000.));
                    }
                    animation.queue_action(true);
                } else if is_new {
                    animation.start_time.set(Some(css.start * 1000.));
                    animation.hold_time.set(None);
                } else if let (None, Some(hold)) =
                    (animation.start_time.get(), animation.hold_time.get())
                {
                    // Script may only look at the animation some time after it was resumed.
                    let now = document.current_animation_timeline_value() * 1000.;
                    if animation.uses_scroll_clock()
                        || animation.has_pending_action()
                        || now - (css.start * 1000. + hold) < 1.
                    {
                        animation.queue_action(true);
                    } else {
                        animation.start_time.set(Some(css.start * 1000.));
                        animation.hold_time.set(None);
                    }
                } else if start_moved
                    && !animation.uses_scroll_clock()
                    && !animation.has_pending_action()
                {
                    // It was paused and resumed in the meantime.
                    animation.start_time.set(Some(css.start * 1000.));
                }
                if animation.uses_scroll_clock() {
                    animation.update_scroll_hold();
                }
                animation.resample(cx);
            }
            active.push(animation);
        }
        owner.ensure_rare_data(cx.no_gc()).css_animations =
            active.iter().map(|a| Dom::from_ref(&**a)).collect();
        for animation in old {
            animation.css_owner.set(None);
            animation.css_id.set(None);
            animation.needs_free_order.set(true);
            // Stylo drops a completed transition from its cascade. Removing
            // that sample must not reset an already settled script object.
            if animation.is::<CSSTransition>()
                && animation.play_state() == AnimationPlayState::Finished
            {
                continue;
            }
            animation.cancel_playback(cx);
        }
    }

    pub(crate) fn remove_css_owner(cx: &mut JSContext, owner: &Element, id: u64) {
        let animation = {
            if owner.rare_data().is_none() {
                return;
            }
            let mut data = owner.ensure_rare_data(cx.no_gc());
            let Some(index) = data
                .css_animations
                .iter()
                .position(|a| a.css_id.get() == Some(id))
            else {
                return;
            };
            data.css_animations.remove(index).as_rooted()
        };
        animation.css_id.set(None);
        animation.needs_free_order.set(true);
        animation.css_owner.set(None);
        animation.cancel_playback(cx);
    }

    pub(super) fn refresh_css_owner(&self, cx: &mut JSContext) {
        if let Some(owner) = self.css_owner.get() {
            owner.style(cx);
            Self::sync_css(cx, &owner);
        }
    }

    pub(crate) fn is_css_transition(&self) -> bool {
        self.css_id.get().is_some() && self.is::<CSSTransition>()
    }

    pub(super) fn update_css_boundary(&self, finished: bool) {
        if !self.css_controlled.get() || self.is_css_transition() || self.local_time().is_none() {
            return;
        }
        let Some(id) = self.css_id.get() else { return };
        let Some(owner) = self.css_owner.get() else {
            return;
        };
        let node = owner.upcast::<Node>();
        let end = self.GetEffect().map_or_else(
            || self.last_interval_end.get(),
            |effect| effect.interval_end(),
        );
        node.owner_doc()
            .animation_manager()
            .update_script_animation_boundary(
                self.global().as_window(),
                node.to_opaque(),
                id,
                finished,
                end / 1000.,
            );
    }

    pub(crate) fn take_css_control(&self, cx: &mut JSContext) {
        let Some(id) = self.css_id.get() else { return };
        if self.css_controlled.replace(true) {
            return;
        }
        let Some(owner) = self.css_owner.get() else {
            return;
        };
        let node = owner.upcast::<Node>();
        let sets = node.owner_doc().animation_manager().sets();
        let mut sets = sets.sets.write();
        for (key, set) in sets.iter_mut() {
            if key.node != node.to_opaque() {
                continue;
            }
            for animation in &mut set.animations {
                if animation.script_id == id {
                    animation.script_controlled = true;
                    set.dirty = true;
                }
            }
            for transition in &mut set.transitions {
                if transition.script_id == id {
                    transition.script_controlled = true;
                    set.dirty = true;
                }
            }
        }
        drop(sets);
        // The first script sample may be outside the fill range. There is
        // no script block to remove yet, but the CSS sample must disappear.
        node.dirty(cx.no_gc(), crate::dom::node::NodeDamage::Style);
    }

    /// Keep transition reversal and native transition events on the same clock as script seeks.
    pub(super) fn seek_css(&self, time: f64) {
        let Some(id) = self.css_id.get() else { return };
        let Some(owner) = self.css_owner.get() else {
            return;
        };
        let node = owner.upcast::<Node>();
        let document = node.owner_doc();
        let now = document.current_animation_timeline_value();
        let sets = document.animation_manager().sets();
        let mut sets = sets.sets.write();
        for (key, set) in sets.iter_mut() {
            if key.node != node.to_opaque() {
                continue;
            }
            if let Some(animation) = set.animations.iter_mut().find(|a| a.script_id == id) {
                animation.started_at = now + animation.delay - time / 1000.;
                if animation.started_at > now
                    && !matches!(animation.state, AnimationState::Paused(_))
                {
                    animation.state = AnimationState::Pending;
                }
                return;
            }
            if let Some(transition) = set.transitions.iter_mut().find(|t| t.script_id == id) {
                transition.start_time = now + transition.delay - time / 1000.;
                if transition.start_time > now {
                    transition.state = AnimationState::Pending;
                }
                return;
            }
        }
    }

    pub(crate) fn composite_order(
        &self,
        tree_index: usize,
        owners: &rustc_hash::FxHashMap<style::dom::OpaqueNode, usize>,
    ) -> (u8, usize, u64) {
        let tree_index = self
            .css_owner
            .get()
            .and_then(|owner| owners.get(&owner.upcast::<Node>().to_opaque()).copied())
            .unwrap_or(tree_index);
        if self.css_id.get().is_none() {
            return (2, 0, self.order());
        }
        if self.is::<CSSTransition>() {
            return (0, tree_index, self.order());
        }
        (1, tree_index, self.css_index.get() as u64)
    }
}
