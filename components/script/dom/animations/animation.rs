/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#[path = "attachment.rs"]
mod attachment;
#[path = "css_effect.rs"]
mod css_effect;

use crate::dom::animationplaybackevent::AnimationPlaybackEvent;
use crate::dom::bindings::codegen::Bindings::AnimationPlaybackEventBinding::{
    AnimationPlaybackEventInit, AnimationPlaybackEventMethods,
};
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as TimeValue;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::Dom;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::document::AnimationFrameCallback;
use crate::dom::keyframeeffect::KeyframeEffect;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::scrolltimeline::ScrollTimeline;
use crate::realms::enter_auto_realm;
use crate::runtime::job_queue::MicrotaskRunnable;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::AnimationBinding::{
    AnimationPlayState, AnimationReplaceState,
};
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::inheritance::Castable;
use script_bindings::num::Finite;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomRoot;
use script_bindings::str::DOMString;
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::dom::animationeffect::AnimationEffect;
use crate::dom::bindings::codegen::Bindings::AnimationBinding::AnimationMethods;
use crate::dom::bindings::root::MutNullableDom;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::types::AnimationTimeline;
use crate::dom::window::Window;

/// <https://drafts.csswg.org/web-animations-1/#animation>
#[dom_struct]
pub(crate) struct Animation {
    event_target: EventTarget,

    /// <https://drafts.csswg.org/web-animations-1/#timeline>
    timeline: MutNullableDom<AnimationTimeline>,

    /// <https://drafts.csswg.org/web-animations-1/#animation-associated-effect>
    associated_effect: MutNullableDom<AnimationEffect>,
    start_time: Cell<Option<f64>>,
    hold_time: Cell<Option<f64>>,
    pending_frame: Cell<Option<u32>>,
    replace_state: Cell<AnimationReplaceState>,
    replacement_queued: Cell<bool>,
    finish_queued: Cell<bool>,
    finish_notified: Cell<bool>,
    pending_play: Cell<bool>,
    pending_transition_start: Cell<Option<f64>>,
    ready: DomRefCell<Option<TracedPromise>>,
    finished: DomRefCell<Option<TracedPromise>>,
    tick_frame: Cell<Option<u32>>,
    playback_rate: Cell<f64>,
    order: Cell<u64>,
    css_owner: MutNullableDom<crate::dom::element::Element>,
    css_id: Cell<Option<u64>>,
    ignore_css_range_start: Cell<bool>,
    ignore_css_range_end: Cell<bool>,
    ignore_css_timeline: Cell<bool>,
    scroll_position: Cell<Option<f64>>,
    scroll_origin: Cell<f64>,
    scroll_span: Cell<f64>,
    at_scroll_limit: Cell<bool>,
    #[no_trace]
    #[ignore_malloc_size_of = "Stylo"]
    attachment_range: DomRefCell<Option<style::animation::AttachmentRange>>,
    css_controlled: Cell<bool>,
    last_interval_end: Cell<f64>,
    // Script sampling and overriding animation-play-state are independent.
    ignore_css_play_state: Cell<bool>,
    last_css_paused: Cell<bool>,
    /// The start time that the style system had at the last synchronization, in seconds.
    last_css_start: Cell<f64>,
    css_index: Cell<usize>,
    needs_free_order: Cell<bool>,
    id: DomRefCell<DOMString>,
    pending_rate: Cell<Option<f64>>,
}

impl Animation {
    fn next_order() -> u64 {
        static NEXT_ORDER: AtomicU64 = AtomicU64::new(1);
        NEXT_ORDER.fetch_add(1, Ordering::Relaxed)
    }

    pub(crate) fn new_inherited() -> Self {
        Self {
            css_owner: Default::default(),
            css_id: Cell::new(None),
            ignore_css_range_start: Cell::new(false),
            ignore_css_range_end: Cell::new(false),
            ignore_css_timeline: Cell::new(false),
            scroll_position: Cell::new(None),
            scroll_origin: Cell::new(0.),
            scroll_span: Cell::new(100.),
            at_scroll_limit: Cell::new(false),
            attachment_range: Default::default(),
            css_controlled: Cell::new(false),
            last_interval_end: Cell::new(0.),
            ignore_css_play_state: Cell::new(false),
            last_css_paused: Cell::new(false),
            last_css_start: Cell::new(0.),
            css_index: Cell::new(0),
            needs_free_order: Cell::new(false),
            id: Default::default(),
            pending_rate: Cell::new(None),
            order: Cell::new(Self::next_order()),
            playback_rate: Cell::new(1.),
            finished: Default::default(),
            tick_frame: Cell::new(None),
            event_target: EventTarget::new_inherited(),
            timeline: Default::default(),
            associated_effect: Default::default(),
            start_time: Cell::new(None),
            hold_time: Cell::new(None),
            pending_frame: Cell::new(None),
            replace_state: Cell::new(AnimationReplaceState::Active),
            replacement_queued: Cell::new(false),
            finish_queued: Cell::new(false),
            finish_notified: Cell::new(false),
            pending_play: Cell::new(false),
            pending_transition_start: Cell::new(None),
            ready: Default::default(),
        }
    }

    fn new_with_proto(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(cx, Box::new(Self::new_inherited()), global, proto)
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        Self::new_with_proto(cx, global, None)
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-timeline-of-an-animation>
    fn set_the_timeline(&self, timeline: Option<&AnimationTimeline>) {
        // FIXME: Implement this fully
        self.timeline.set(timeline);
        if timeline.is_some()
            && let Some(id) = self.pending_frame.take()
        {
            self.global()
                .as_window()
                .Document()
                .cancel_animation_frame(id);
            let next = self
                .global()
                .as_window()
                .Document()
                .request_animation_frame(AnimationFrameCallback::AnimationReady {
                    animation: Dom::from_ref(self),
                });
            self.pending_frame.set(Some(next));
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#animation-set-the-associated-effect-of-an-animation>
    pub(crate) fn set_the_associated_effect(
        &self,
        cx: &mut JSContext,
        effect: Option<&AnimationEffect>,
    ) {
        if let Some(old) = self.associated_effect.get() {
            self.last_interval_end.set(old.interval_end());
            if let Some(keyframes) = old.downcast::<KeyframeEffect>() {
                keyframes.untrack(cx, self.order());
                keyframes.apply_sample(cx, self.order(), None);
            }
            old.associate(cx, None);
        }
        self.associated_effect.set(effect);
        if let Some(effect) = effect {
            effect.associate(cx, Some(self));
        }
    }

    pub(crate) fn uses_scroll_clock(&self) -> bool {
        self.timeline
            .get()
            .is_some_and(|t| t.is::<ScrollTimeline>())
    }

    pub(crate) fn keyframe_range(
        &self,
        cx: &mut JSContext,
    ) -> Option<(crate::dom::viewtimeline::ViewGeometry, f64, f64)> {
        let timeline = self.timeline.get()?;
        let view = timeline
            .downcast::<crate::dom::types::ViewTimeline>()?
            .measure(cx)?;
        let (start, end) = self
            .attachment_range
            .borrow()
            .as_ref()
            .map_or((0., view.end - view.start), |range| view.bounds(range));
        (end > start).then_some((view, start, end))
    }

    fn sample_clock(&self, cx: &mut JSContext) {
        if let Some(timeline) = self.timeline.get()
            && let Some(scroll) = timeline.downcast::<ScrollTimeline>()
        {
            let Some((offset, extent, view)) = scroll.geometry(cx) else {
                self.scroll_position.set(None);
                return;
            };
            // The cover interval can end before the last scroll offset.
            // Only a physical limit makes the active-after boundary inclusive.
            self.at_scroll_limit
                .set(view.as_ref().map_or(offset == extent, |geometry| {
                    geometry.offset == geometry.scroll_extent
                }));
            let range = self.attachment_range.borrow();
            if let Some(range) = range.as_ref() {
                let (start, end) = view
                    .as_ref()
                    .map_or_else(|| range.bounds(extent), |geometry| geometry.bounds(range));
                self.scroll_origin.set(start / extent * 100.);
                self.scroll_span.set((end - start) / extent * 100.);
                self.scroll_position
                    .set(Some(crate::dom::scrolltimeline::range_progress(
                        offset, start, end,
                    )));
            } else {
                self.scroll_origin.set(0.);
                self.scroll_span.set(100.);
                self.scroll_position.set(Some(offset / extent));
            }
        }
    }

    /// A finite scroll range cannot advance past its endpoint. When the
    /// effect spans the range, that last sample still belongs to the effect.
    pub(crate) fn at_scroll_endpoint(&self) -> bool {
        self.uses_scroll_clock()
            && self.at_scroll_limit.get()
            && self.scroll_position.get() == Some(1.)
            && self.effective_rate().abs() == 1.
    }

    pub(crate) fn has_reversed_range(&self) -> bool {
        self.scroll_span.get() < 0.
    }

    fn scroll_time_base(&self) -> f64 {
        self.associated_effect
            .get()
            .map_or(0., |effect| effect.scroll_time_base())
    }

    pub(crate) fn percent_time(&self, time: f64) -> Option<f64> {
        self.uses_scroll_clock().then(|| {
            let end = self.scroll_time_base();
            if time == 0. || end == 0. {
                0.
            } else if time == end {
                self.scroll_span.get()
            } else {
                time / end * self.scroll_span.get()
            }
        })
    }

    // A scroll-linked animation exposes times as percentages. Preserve
    // those percentages when the effect changes its internal time scale.
    pub(crate) fn rescale_scroll_times(&self, previous_end: f64) {
        let end = self.scroll_time_base();
        if previous_end == end || !end.is_finite() {
            return;
        }
        if previous_end > 0. && previous_end.is_finite() {
            for time in [&self.start_time, &self.hold_time] {
                time.set(time.get().map(|value| value / previous_end * end));
            }
        } else if self.finish_notified.get() && self.rate() > 0. && self.hold_time.get().is_some() {
            self.hold_time.set(Some(end));
        }
    }

    fn expose_time(&self, cx: &mut JSContext, time: f64, start: bool) -> Option<TimeValue> {
        if !self.uses_scroll_clock() {
            return Finite::new(time).map(TimeValue::Double);
        }
        let origin = if start { self.scroll_origin.get() } else { 0. };
        let percent = Finite::new(self.percent_time(time)? + origin)?;
        let value = CSSUnitValue::new(cx, self.global().as_window(), None, percent, "percent");
        Some(TimeValue::CSSNumericValue(
            script_bindings::root::DomRoot::upcast(value),
        ))
    }

    fn resolve_time(&self, value: TimeValue, start: bool) -> Fallible<Finite<f64>> {
        let invalid = || Error::Type(c"Time unit is incompatible with this timeline".to_owned());
        let scroll = self.uses_scroll_clock();
        match value {
            TimeValue::Double(time) if !scroll => Ok(time),
            TimeValue::Double(_) => Err(invalid()),
            TimeValue::CSSNumericValue(value) => {
                let unit = value.downcast::<CSSUnitValue>().ok_or_else(invalid)?;
                let scale = match (scroll, unit.unit()) {
                    (true, "percent") => self.scroll_time_base() / self.scroll_span.get(),
                    (false, "ms") => 1.,
                    (false, "s") => 1000.,
                    _ => return Err(invalid()),
                };
                let origin = if start && scroll {
                    self.scroll_origin.get()
                } else {
                    0.
                };
                Finite::new((unit.number() - origin) * scale).ok_or_else(invalid)
            },
        }
    }

    fn timeline_time(&self) -> Option<f64> {
        let timeline = self.timeline.get()?;
        if timeline.is::<ScrollTimeline>() {
            return Some(self.scroll_position.get()? * self.scroll_time_base());
        }
        Some(timeline.current_time_in_seconds() * 1000.)
    }

    pub(crate) fn local_time(&self) -> Option<f64> {
        self.hold_time
            .get()
            .or_else(|| Some((self.timeline_time()? - self.start_time.get()?) * self.rate()))
            // Reverse playback at the exact start must expose positive zero.
            .map(|time| if time == 0. { 0. } else { time })
    }

    fn end_time(&self) -> f64 {
        self.associated_effect
            .get()
            .map_or(0., |effect| effect.end_time())
    }

    fn has_pending_action(&self) -> bool {
        self.pending_frame.get().is_some()
    }

    fn queue_action(&self, play: bool) {
        self.pending_play.set(play);
        if self.pending_frame.get().is_some() {
            return;
        }
        self.ready.borrow_mut().take();
        let id = self
            .global()
            .as_window()
            .Document()
            .request_animation_frame(AnimationFrameCallback::AnimationReady {
                animation: Dom::from_ref(self),
            });
        self.pending_frame.set(Some(id));
    }

    fn clear_pending(&self, cx: &mut JSContext, cancel: bool) {
        if let Some(id) = self.pending_frame.take() {
            self.global()
                .as_window()
                .Document()
                .cancel_animation_frame(id);
            self.settle_ready(cx, cancel);
        }
    }

    fn settle_ready(&self, cx: &mut JSContext, cancel: bool) {
        let promise = self.ready.borrow().as_ref().map(|p| p.root(cx));
        if let Some(promise) = promise {
            if cancel {
                self.ready.borrow_mut().take();
                promise.reject_error(cx, Error::Abort(None));
                promise.set_promise_is_handled(cx);
            } else {
                promise.resolve_native(cx, self);
            }
        }
    }

    pub(crate) fn complete_pending_action(&self, cx: &mut JSContext) {
        if !self.has_pending_action() || self.timeline.get().is_none() {
            // Keep the pending task unresolved until an active timeline is assigned.
            return;
        }
        self.sample_clock(cx);
        if self.uses_scroll_clock() && self.timeline_time().is_none() {
            // Keep the ready promise pending until the source has a scroll range.
            let id = self
                .global()
                .as_window()
                .Document()
                .request_animation_frame(AnimationFrameCallback::AnimationReady {
                    animation: Dom::from_ref(self),
                });
            self.pending_frame.set(Some(id));
            return;
        }
        if self.pending_frame.take().is_none() {
            return;
        }
        if !self.pending_play.get() && self.uses_scroll_clock() {
            let position = self.local_time().or_else(|| {
                self.timeline_time().map(|now| {
                    let origin = if self.rate() < 0. {
                        self.end_time()
                    } else {
                        0.
                    };
                    (now - origin) * self.rate()
                })
            });
            self.hold_time.set(position);
            self.start_time.set(None);
        }
        self.commit_rate();
        let transition_start = self.pending_transition_start.take();
        if self.pending_play.get() {
            if self.uses_scroll_clock() && self.hold_time.get().is_none() {
                // A new scroll-driven animation starts at the origin of its range.
                self.start_time.set(Some(if self.rate() < 0. {
                    self.end_time()
                } else {
                    0.
                }));
            } else if self.rate() != 0.
                && let (Some(now), Some(time)) = (self.timeline_time(), self.hold_time.get())
            {
                // Stylo already sampled the transition from its style-change time.
                // Resolve the promise on this frame without restarting its clock.
                let start = transition_start
                    .filter(|_| !self.css_controlled.get() && self.is_css_transition())
                    .unwrap_or(now - time / self.rate());
                self.start_time.set(Some(start));
                // Preserve a seek to or past the playback boundary while play was pending.
                if (self.rate() > 0. && time < self.end_time()) || (self.rate() < 0. && time > 0.) {
                    self.hold_time.set(None);
                }
            }
        }
        self.settle_ready(cx, false);
        self.resample(cx);
    }

    pub(crate) fn holds_view_transition(&self) -> bool {
        self.GetEffect().is_some_and(|effect| {
            effect
                .downcast::<KeyframeEffect>()
                .is_some_and(|effect| effect.is_transition_overlay())
        }) && (self.has_pending_action()
            || matches!(
                self.play_state(),
                AnimationPlayState::Running | AnimationPlayState::Paused
            ))
    }

    fn play_state(&self) -> AnimationPlayState {
        let Some(time) = self.local_time() else {
            if self.uses_scroll_clock() && self.has_pending_action() && !self.pending_play.get() {
                return AnimationPlayState::Paused;
            }
            if self.start_time.get().is_some()
                || (self.uses_scroll_clock()
                    && self.has_pending_action()
                    && self.pending_play.get())
            {
                return AnimationPlayState::Running;
            }
            return AnimationPlayState::Idle;
        };
        if self.has_pending_action() && !self.pending_play.get()
            || !self.has_pending_action() && self.start_time.get().is_none()
        {
            return AnimationPlayState::Paused;
        }
        let rate = self.effective_rate();
        if (rate > 0. && time >= self.end_time()) || (rate < 0. && time <= 0.) {
            AnimationPlayState::Finished
        } else {
            AnimationPlayState::Running
        }
    }
    pub(crate) fn order(&self) -> u64 {
        self.order.get()
    }
    pub(crate) fn effective_rate(&self) -> f64 {
        self.pending_rate.get().unwrap_or_else(|| self.rate())
    }
    fn commit_rate(&self) {
        if let Some(rate) = self.pending_rate.take() {
            self.playback_rate.set(rate);
        }
    }
    pub(crate) fn rate(&self) -> f64 {
        self.playback_rate.get()
    }
    fn update_scroll_hold(&self) {
        // Scroll can return inside the active interval after finishing.
        // Compare against the unconstrained time, not the held value.
        if !self.has_pending_action()
            && let (Some(now), Some(start)) = (self.timeline_time(), self.start_time.get())
        {
            let rate = self.rate();
            let time = (now - start) * rate;
            let end = self.end_time();
            if rate > 0. && time >= end {
                self.hold_time
                    .set(Some(self.hold_time.get().unwrap_or(end).max(end)));
            } else if rate < 0. && time <= 0. {
                self.hold_time
                    .set(Some(self.hold_time.get().unwrap_or(0.).min(0.)));
            } else if rate != 0. {
                self.hold_time.set(None);
            }
        }
    }

    pub(crate) fn tick(&self, cx: &mut JSContext) {
        self.tick_frame.set(None);
        if self.uses_scroll_clock() {
            self.refresh_controlled_range(cx);
        }
        self.sample_clock(cx);
        if self.uses_scroll_clock() {
            self.update_scroll_hold();
        } else if self.play_state() == AnimationPlayState::Finished && !self.has_pending_action() {
            self.hold_time.set(Some(if self.rate() < 0. {
                0.
            } else {
                self.end_time()
            }));
        }
        self.resample(cx);
        self.notify_finish(cx);
    }
    pub(crate) fn resample(&self, cx: &mut JSContext) {
        let done = self.play_state() == AnimationPlayState::Finished;
        if !self.has_pending_action() && (done || self.finish_notified.get()) {
            self.update_css_boundary(done);
        }
        if done && !self.has_pending_action() {
            if !self.finish_notified.get() && !self.finish_queued.replace(true) {
                self.global().enqueue_microtask(
                    cx,
                    Box::new(NotifyFinish {
                        animation: Dom::from_ref(self),
                    }),
                );
            }
        } else {
            self.finish_notified.set(false);
            if self
                .finished
                .borrow()
                .as_ref()
                .is_some_and(|promise| promise.is_fulfilled())
            {
                self.finished.borrow_mut().take();
            }
        }
        if let Some(effect) = self.associated_effect.get() {
            if let Some(keyframes) = effect.downcast::<KeyframeEffect>() {
                let removed = self.ReplaceState() == AnimationReplaceState::Removed;
                let progress = effect.sample_progress();
                use script_bindings::codegen::GenericBindings::KeyframeEffectBinding::KeyframeEffectMethods;
                if let Some(target) = keyframes.GetTarget() {
                    let current = self.local_time().is_some_and(|time| {
                        (self.effective_rate() > 0. && time < self.end_time())
                            || (self.effective_rate() < 0. && time > 0.)
                    });
                    // A CSS timeline name can become resolvable after a style
                    // change. Keep its animation available even when auto
                    // duration resolves to zero without a timeline.
                    let awaiting_timeline = self.css_id.get().is_some()
                        && !self.css_controlled.get()
                        && self.timeline.get().is_none();
                    target.update_relevant_animation(
                        cx.no_gc(),
                        self.order(),
                        (!removed
                            && (current
                                || awaiting_timeline
                                || progress.is_some()
                                || (self.uses_scroll_clock()
                                    && (self.start_time.get().is_some()
                                        || (self.has_pending_action()
                                            && self.pending_play.get())))))
                        .then_some(self),
                    );
                }
                if self.css_id.get().is_none() || self.css_controlled.get() {
                    keyframes.apply_sample(cx, self.order(), progress.filter(|_| !removed));
                }
                if done && self.finish_notified.get() && !removed {
                    self.queue_replacement();
                }
            }
        }
        let running = (!done || self.uses_scroll_clock())
            && self.start_time.get().is_some()
            && self.timeline.get().is_some()
            && self.rate() != 0.;
        if running && self.tick_frame.get().is_none() {
            let id = self
                .global()
                .as_window()
                .Document()
                .request_animation_frame(AnimationFrameCallback::AnimationTick {
                    animation: Dom::from_ref(self),
                });
            self.tick_frame.set(Some(id));
        } else if !running && let Some(id) = self.tick_frame.take() {
            self.global()
                .as_window()
                .Document()
                .cancel_animation_frame(id);
        }
    }
    fn queue_playback_event(&self, cx: &mut JSContext, name: &str) {
        let global = self.global();
        let window = global.as_window();
        use crate::dom::bindings::codegen::Bindings::AnimationTimelineBinding::AnimationTimelineMethods;
        let current_time = self.GetCurrentTime(cx);
        let timeline_time = self
            .timeline
            .get()
            .and_then(|timeline| timeline.GetCurrentTime(cx));
        let event = AnimationPlaybackEvent::Constructor(
            cx,
            window,
            None,
            name.into(),
            &AnimationPlaybackEventInit {
                currentTime: current_time,
                timelineTime: timeline_time,
                ..Default::default()
            },
        );
        window
            .Document()
            .request_animation_frame(AnimationFrameCallback::PlaybackEvent {
                animation: Dom::from_ref(self),
                event: Dom::from_ref(&event),
            });
    }

    fn notify_finish(&self, cx: &mut JSContext) {
        self.finish_queued.set(false);
        if self.has_pending_action()
            || self.play_state() != AnimationPlayState::Finished
            || self.finish_notified.replace(true)
        {
            return;
        }
        self.resolve_finished_promise(cx);
        self.queue_playback_event(cx, "finish");
        self.queue_replacement();
    }

    fn resolve_finished_promise(&self, cx: &mut JSContext) {
        let promise = self
            .finished
            .borrow()
            .as_ref()
            .map(|promise| promise.root(cx));
        if let Some(promise) = promise
            && promise.is_pending()
        {
            promise.resolve_native(cx, self);
        }
    }

    pub(crate) fn queue_replacement(&self) {
        if !self.replacement_queued.replace(true) {
            self.global()
                .as_window()
                .Document()
                .request_animation_frame(AnimationFrameCallback::AnimationReplacement {
                    animation: Dom::from_ref(self),
                });
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#removing-replaced-animations>
    pub(crate) fn remove_replaced_animations(&self, cx: &mut JSContext) {
        if !self.replacement_queued.replace(false) {
            return;
        }
        use script_bindings::codegen::GenericBindings::KeyframeEffectBinding::KeyframeEffectMethods;
        let Some(source) = self
            .GetEffect()
            .and_then(|effect| effect.downcast::<KeyframeEffect>().map(DomRoot::from_ref))
        else {
            return;
        };
        let Some(target) = source.GetTarget() else {
            return;
        };
        let candidates: Vec<_> = {
            let data = target.rare_data();
            let Some(data) = data.as_ref() else { return };
            if data.relevant_animations.len() < 2 {
                return;
            }
            data.relevant_animations
                .iter()
                .filter_map(|animation| {
                    if animation.css_id.get().is_some()
                        || animation.has_pending_action()
                        || animation.play_state() != AnimationPlayState::Finished
                        || animation.timeline.get().is_none()
                        || !animation.finish_notified.get()
                    {
                        return None;
                    }
                    let effect = animation.GetEffect()?;
                    let frames = effect.downcast::<KeyframeEffect>()?;
                    source
                        .same_pseudo(frames)
                        .then(|| (animation.as_rooted(), DomRoot::from_ref(frames)))
                })
                .collect()
        };
        if candidates.len() < 2 {
            return;
        }
        let writing_mode = target
            .style(cx)
            .map_or_else(style::logical_geometry::WritingMode::empty, |style| {
                style.writing_mode
            });
        let mut covered = rustc_hash::FxHashSet::default();
        let mut removed = Vec::new();
        for (animation, frames) in candidates.into_iter().rev() {
            animation.replacement_queued.set(false);
            let properties = frames.animated_properties(writing_mode);
            if animation.ReplaceState() == AnimationReplaceState::Active
                && properties.is_subset(&covered)
            {
                removed.push(animation);
            }
            covered.extend(properties);
        }
        for animation in removed.into_iter().rev() {
            animation.replace_state.set(AnimationReplaceState::Removed);
            animation.resample(cx);
            animation.queue_playback_event(cx, "remove");
        }
    }

    fn cancel_playback(&self, cx: &mut JSContext) {
        self.take_css_control(cx);
        if let Some(owner) = self.css_owner.get() {
            use crate::dom::node::{Node, NodeDamage};
            owner.upcast::<Node>().dirty(cx.no_gc(), NodeDamage::Style);
        }
        let was_idle = self.play_state() == AnimationPlayState::Idle;
        self.commit_rate();
        self.clear_pending(cx, true);
        self.hold_time.set(None);
        self.start_time.set(None);
        // Repeated cancellation of an idle animation preserves its finished promise.
        if !was_idle {
            let promise = self
                .finished
                .borrow_mut()
                .take()
                .map(|promise| promise.root(cx));
            if let Some(promise) = promise
                && promise.is_pending()
            {
                promise.reject_error(cx, Error::Abort(None));
                promise.set_promise_is_handled(cx);
            }
        }
        self.resample(cx);
        if !was_idle {
            self.queue_playback_event(cx, "cancel");
        }
    }
    // Explicit currentTime and startTime assignments can seek past either
    // boundary. Preserve that value until scrolling returns to the active range.
    fn hold_finished_scroll_seek(&self) {
        if self.uses_scroll_clock() && self.play_state() == AnimationPlayState::Finished {
            self.hold_time.set(self.local_time());
        }
    }

    fn seek(&self, time: f64) {
        if self.start_time.get().is_some()
            && self.rate() != 0.
            && let Some(now) = self.timeline_time()
        {
            self.start_time.set(Some(now - time / self.rate()));
            self.hold_time.set(None);
        } else {
            if self.rate() != 0. {
                self.start_time.set(None);
            }
            self.hold_time.set(Some(time));
        }
    }
}

impl AnimationMethods<crate::DomTypeHolder> for Animation {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        _object: Option<HandleObject>,
        effect: Option<&AnimationEffect>,
        timeline: Option<Option<&AnimationTimeline>>,
    ) -> DomRoot<Self> {
        // Step 1. Let animation be a new Animation object.
        let animation = Animation::new(cx, window.upcast());

        // Step 2. Run the procedure to set the timeline of an animation on animation passing timeline
        // as the new timeline; or, if the timeline argument is missing, passing the default document
        // timeline of the Document associated with the Window that is the current global object.
        if let Some(timeline) = timeline {
            animation.set_the_timeline(timeline);
        } else {
            let document = window.document_unrooted(cx.no_gc());
            let timeline = document.Timeline();
            animation.set_the_timeline(Some(timeline.upcast()));
        }

        // Step 3. Run the procedure to set the associated effect of an animation on animation passing
        // source as the new effect.
        animation.set_the_associated_effect(cx, effect);

        animation
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn GetEffect(&self) -> Option<DomRoot<AnimationEffect>> {
        self.associated_effect.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-effect>
    fn SetEffect(&self, cx: &mut JSContext, effect: Option<&AnimationEffect>) {
        self.take_css_control(cx);
        // > Setting this attribute updates the object’s associated effect using
        // > the procedure to set the associated effect of an animation.
        self.set_the_associated_effect(cx, effect);
        self.resample(cx);
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn GetTimeline(&self, cx: &mut JSContext) -> Option<DomRoot<AnimationTimeline>> {
        if !self.ignore_css_timeline.get() {
            self.refresh_css_owner(cx);
        }
        self.timeline.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-animation-effect-timeline-timeline>
    fn SetTimeline(&self, cx: &mut JSContext, timeline: Option<&AnimationTimeline>) {
        self.ignore_css_timeline.set(true);
        self.take_css_control(cx);
        if self.timeline.get().as_deref() == timeline {
            return;
        }
        let from_scroll = self.uses_scroll_clock();
        let previous = self.local_time();
        let state = self.play_state();
        self.set_the_timeline(timeline);
        if self.uses_scroll_clock() {
            self.sample_clock(cx);
            if matches!(
                state,
                AnimationPlayState::Running | AnimationPlayState::Finished
            ) {
                // Re-anchor playback at the new range on the ready frame.
                // A pending play task must not retain its document hold time.
                self.start_time.set(None);
                self.hold_time.set(None);
                self.queue_action(true);
            }
        } else if from_scroll {
            if let (Some(now), Some(time)) = (self.timeline_time(), previous)
                && state != AnimationPlayState::Paused
                && self.rate() != 0.
            {
                self.start_time.set(Some(now - time / self.rate()));
                self.hold_time.set(None);
            } else {
                self.start_time.set(None);
                self.hold_time.set(previous);
            }
        }
        self.resample(cx);
    }

    fn RangeStart(&self, cx: &mut JSContext, out: js::rust::MutableHandleValue) {
        self.expose_attachment(cx, true, out);
    }

    fn RangeEnd(&self, cx: &mut JSContext, out: js::rust::MutableHandleValue) {
        self.expose_attachment(cx, false, out);
    }

    fn SetRangeStart(&self, cx: &mut JSContext, value: js::gc::HandleValue) -> Fallible<()> {
        self.update_attachment(cx, value, true)
    }

    fn SetRangeEnd(&self, cx: &mut JSContext, value: js::gc::HandleValue) -> Fallible<()> {
        self.update_attachment(cx, value, false)
    }

    fn GetCurrentTime(&self, cx: &mut JSContext) -> Option<TimeValue> {
        self.expose_time(cx, self.local_time()?, false)
    }
    fn SetCurrentTime(&self, cx: &mut JSContext, time: Option<TimeValue>) -> Fallible<()> {
        if let Some(time) = time {
            let time = self.resolve_time(time, false)?;
            self.take_css_control(cx);
            self.seek_css(*time);
            self.seek(*time);
            self.hold_finished_scroll_seek();
            if self.has_pending_action() && !self.pending_play.get() {
                self.commit_rate();
                self.clear_pending(cx, false);
            }
            self.resample(cx);
        } else if self.local_time().is_some() {
            return Err(Error::Type(
                c"Cannot unset a resolved current time".to_owned(),
            ));
        }
        Ok(())
    }
    fn ReplaceState(&self) -> AnimationReplaceState {
        self.replace_state.get()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animation-commitstyles>
    fn CommitStyles(&self, cx: &mut JSContext) -> Fallible<()> {
        if let Some(effect) = self.GetEffect()
            && let Some(frames) = effect.downcast::<KeyframeEffect>()
        {
            self.sample_clock(cx);
            frames.commit_styles(cx, self.order())?;
        }
        Ok(())
    }

    fn Persist(&self, cx: &mut JSContext) {
        self.replace_state.set(AnimationReplaceState::Persisted);
        self.resample(cx);
    }

    event_handler!(remove, GetOnremove, SetOnremove);
    event_handler!(finish, GetOnfinish, SetOnfinish);
    event_handler!(cancel, GetOncancel, SetOncancel);

    fn Id(&self) -> DOMString {
        self.id.borrow().clone()
    }
    fn SetId(&self, value: DOMString) {
        *self.id.borrow_mut() = value;
    }
    fn PlayState(&self, cx: &mut JSContext) -> AnimationPlayState {
        self.refresh_css_owner(cx);
        self.play_state()
    }
    fn UpdatePlaybackRate(&self, cx: &mut JSContext, value: Finite<f64>) {
        self.take_css_control(cx);
        if self.has_pending_action() {
            self.pending_rate.set(Some(*value));
            self.resample(cx);
            return;
        }
        if self.play_state() != AnimationPlayState::Running {
            self.SetPlaybackRate(cx, value);
            return;
        }
        self.pending_rate.set(Some(*value));
        self.hold_time.set(self.local_time());
        self.queue_action(true);
    }
    fn Reverse(&self, cx: &mut JSContext) -> Fallible<()> {
        // A newly constructed scroll animation may not have received a
        // frame yet. Validate the active timeline against current layout.
        self.sample_clock(cx);
        if self.timeline_time().is_none() {
            return Err(Error::InvalidState(None));
        }
        let current_rate = self.effective_rate();
        let rate = if current_rate == 0. {
            0.
        } else {
            -current_rate
        };
        if rate < 0.
            && !self.end_time().is_finite()
            && self.local_time().is_none_or(|time| time <= 0.)
        {
            return Err(Error::InvalidState(None));
        }
        let was_paused = self.play_state() == AnimationPlayState::Paused;
        let previous = self.ignore_css_play_state.get();
        self.pending_rate.set(Some(rate));
        self.Play(cx)?;
        self.ignore_css_play_state.set(previous || was_paused);
        Ok(())
    }
    fn PlaybackRate(&self) -> Finite<f64> {
        Finite::wrap(self.rate())
    }
    fn SetPlaybackRate(&self, cx: &mut JSContext, value: Finite<f64>) {
        self.take_css_control(cx);
        let time = self.local_time();
        self.pending_rate.set(None);
        let previous = self.playback_rate.replace(*value);
        if self.uses_scroll_clock() {
            // Direct assignment scales progress from the same start, unlike
            // updatePlaybackRate(), which preserves the sampled current time.
            if (previous < 0.) != (*value < 0.)
                && let Some(start) = self.start_time.get()
            {
                self.start_time.set(Some(self.end_time() - start));
            }
        } else if let Some(time) = time {
            self.seek(time);
        }
        self.resample(cx);
    }
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        if let Some(promise) = self.finished.borrow().as_ref() {
            return promise.root(cx);
        }
        let promise = Promise::new(cx, &self.global());
        *self.finished.borrow_mut() = Some(promise.to_traced());
        if self.finish_notified.get()
            || (self.uses_scroll_clock()
                && self.has_pending_action()
                && self.timeline_time().is_none()
                && self.play_state() == AnimationPlayState::Finished)
        {
            promise.resolve_native(cx, self);
        } else {
            self.resample(cx);
        }
        promise
    }
    fn Pending(&self, cx: &mut JSContext) -> bool {
        self.refresh_css_owner(cx);
        self.has_pending_action()
    }
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        self.refresh_css_owner(cx);
        if let Some(promise) = self.ready.borrow().as_ref() {
            return promise.root(cx);
        }
        let promise = Promise::new(cx, &self.global());
        *self.ready.borrow_mut() = Some(promise.to_traced());
        if !self.has_pending_action() {
            promise.resolve_native(cx, self);
        }
        promise
    }
    fn GetStartTime(&self, cx: &mut JSContext) -> Option<TimeValue> {
        self.expose_time(cx, self.start_time.get()?, true)
    }
    fn SetStartTime(&self, cx: &mut JSContext, time: Option<TimeValue>) -> Fallible<()> {
        self.sample_clock(cx);
        let time = time
            .map(|value| self.resolve_time(value, true))
            .transpose()?;
        self.take_css_control(cx);
        let previous = self.local_time();
        self.commit_rate();
        if (self.play_state() == AnimationPlayState::Paused) == time.is_some() {
            self.ignore_css_play_state.set(true);
        }
        self.start_time.set(time.map(|value| *value));
        self.hold_time
            .set(if time.is_none() { previous } else { None });
        self.clear_pending(cx, false);
        self.hold_finished_scroll_seek();
        if let Some(time) = self.local_time() {
            self.seek_css(time);
        }
        self.resample(cx);
        Ok(())
    }
    fn Play(&self, cx: &mut JSContext) -> Fallible<()> {
        // Expose the attachment range immediately, before the first ready frame.
        if self.attachment_range.borrow().is_some() && self.uses_scroll_clock() {
            self.sample_clock(cx);
        }
        let rate = self.effective_rate();
        let end = self.end_time();
        let time = self.local_time().filter(|time| {
            // Explicit play realigns a scroll animation to its range. A seek
            // made after play() will still override this at the ready frame.
            if self.uses_scroll_clock() {
                return false;
            }
            if rate < 0. {
                *time > 0. && *time <= end
            } else if rate > 0. {
                *time >= 0. && *time < end
            } else {
                true
            }
        });
        if rate < 0. && time.is_none() && !end.is_finite() {
            return Err(Error::InvalidState(None));
        }
        self.ignore_css_play_state.set(true);
        if time.is_some()
            && self.start_time.get().is_some()
            && !self.has_pending_action()
            && self.pending_rate.get().is_none()
        {
            return Ok(());
        }
        if self.needs_free_order.replace(false) {
            self.order.set(Self::next_order());
        }
        if self.uses_scroll_clock() {
            self.hold_time.set(None);
        } else {
            self.hold_time
                .set(Some(time.unwrap_or(if rate < 0. && end.is_finite() {
                    end
                } else {
                    0.
                })));
        }
        self.start_time.set(None);
        self.take_css_control(cx);
        self.queue_action(true);
        self.resample(cx);
        Ok(())
    }
    fn Pause(&self, cx: &mut JSContext) -> Fallible<()> {
        if self.hold_time.get().is_some() && !self.has_pending_action() {
            self.take_css_control(cx);
            self.ignore_css_play_state.set(true);
            return Ok(());
        }
        let initial = if self.effective_rate() < 0. {
            self.end_time()
        } else {
            0.
        };
        if self.local_time().is_none() && !initial.is_finite() {
            return Err(Error::InvalidState(None));
        }
        self.take_css_control(cx);
        self.ignore_css_play_state.set(true);
        self.queue_action(false);
        if !self.uses_scroll_clock() {
            self.hold_time
                .set(Some(self.local_time().unwrap_or(initial)));
            self.start_time.set(None);
        }
        self.resample(cx);
        Ok(())
    }
    fn Cancel(&self, cx: &mut JSContext) {
        use script_bindings::codegen::GenericBindings::KeyframeEffectBinding::KeyframeEffectMethods;
        let target = self
            .GetEffect()
            .and_then(|effect| effect.downcast::<KeyframeEffect>()?.GetTarget());
        self.cancel_playback(cx);
        // Commit removal of the animated value before a later style mutation
        // can start a transition from it. Native cancellation already runs inside reflow.
        if let Some(target) = target {
            target.style(cx);
        }
    }
    fn Finish(&self, cx: &mut JSContext) -> Fallible<()> {
        self.sample_clock(cx);
        let end = self.end_time();
        let rate = self.effective_rate();
        if rate == 0. || (rate > 0. && !end.is_finite()) {
            return Err(Error::InvalidState(None));
        }
        self.take_css_control(cx);
        self.commit_rate();
        let waiting_for_scroll = self.uses_scroll_clock()
            && self.timeline_time().is_none()
            && self.has_pending_action()
            && self.pending_play.get();
        if !waiting_for_scroll {
            self.clear_pending(cx, false);
        }
        self.hold_time
            .set(Some(if self.rate() > 0. { end } else { 0. }));
        self.start_time.set(
            self.timeline_time()
                .map(|now| now - self.hold_time.get().unwrap_or(0.) / self.rate()),
        );
        self.resample(cx);
        self.notify_finish(cx);
        if waiting_for_scroll {
            self.resolve_finished_promise(cx);
        }
        Ok(())
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct NotifyFinish {
    animation: Dom<Animation>,
}
impl MicrotaskRunnable for NotifyFinish {
    fn handler(&self, cx: &mut JSContext) {
        let mut realm = enter_auto_realm(cx, &*self.animation);
        self.animation.notify_finish(&mut realm);
    }
}
