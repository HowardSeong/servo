/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::animation::Animation;
use crate::dom::bindings::root::MutNullableDom;
use cssparser::Parser;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::AnimationEffectBinding::{
    AnimationEffectMethods, ComputedEffectTiming, EffectTiming, FillMode, OptionalEffectTiming,
    PlaybackDirection,
};
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::error::{Error, Fallible};
use script_bindings::num::Finite;
use script_bindings::reflector::Reflector;
use script_bindings::root::Dom;
use script_bindings::str::DOMString;
use style::parser::Parse;
use style::stylesheets::CssRuleType;
use style::values::generics::easing::BeforeFlag;
use style::values::generics::easing::TimingKeyword;
use style::values::specified::TimingFunction;
use style_traits::{ParsingMode, ToCss};

use crate::css::css::parser_context_for_document;
use crate::dom::Window;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as Delay;
use crate::dom::bindings::codegen::UnionTypes::{
    UnrestrictedDoubleOrCSSNumericValue as ComputedTime, UnrestrictedDoubleOrString,
};
use crate::dom::cssunitvalue::CSSUnitValue;
use script_bindings::inheritance::Castable;

/// <https://drafts.csswg.org/web-animations-1/#animationeffect>
#[dom_struct]
pub(crate) struct AnimationEffect {
    reflector: Reflector,

    /// The window that this `AnimationEffect` was constructed in.
    window: Dom<Window>,

    animation: MutNullableDom<Animation>,
    specified_timing_properties: DomRefCell<SpecifiedTimingProperties>,
}

#[derive(Clone, JSTraceable, MallocSizeOf)]
struct SpecifiedTimingProperties {
    /// <https://drafts.csswg.org/web-animations-1/#start-delay>
    start_delay: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#end-delay>
    end_delay: Finite<f64>,
    // Percentages are relative to the attachment range. Keep them separate
    // from milliseconds so changing the timeline does not lose the input.
    start_fraction: Option<f64>,
    end_fraction: Option<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#fill-mode>
    fill_mode: FillMode,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-count>
    iteration_count: f64,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-start>
    iteration_start: Finite<f64>,

    /// <https://drafts.csswg.org/web-animations-1/#iteration-duration>
    iteration_duration: IterationDurationOrAuto,

    /// <https://drafts.csswg.org/web-animations-1/#playback-direction>
    playback_direction: PlaybackDirection,

    /// <https://drafts.csswg.org/css-easing-2/#easing-function>
    #[no_trace]
    easing_function: TimingFunction,
}

fn parse_delay(input: &Delay) -> Fallible<(Finite<f64>, Option<f64>)> {
    match input {
        Delay::Double(value) => Ok((*value, None)),
        Delay::CSSNumericValue(value) => {
            let Some(unit) = value
                .downcast::<CSSUnitValue>()
                .filter(|unit| unit.unit() == "percent")
            else {
                return Err(Error::Type(
                    c"Animation delays require milliseconds or percentages".to_owned(),
                ));
            };
            Ok((Finite::default(), Some(unit.number() / 100.)))
        },
    }
}

impl SpecifiedTimingProperties {
    fn active_duration(&self) -> f64 {
        let duration = self.iteration_duration.computed_value();
        if duration == 0. || self.iteration_count == 0. {
            0.
        } else {
            duration * self.iteration_count
        }
    }
    fn end_time(&self) -> f64 {
        (*self.start_delay + self.active_duration() + *self.end_delay).max(0.)
    }
    // https://drafts.csswg.org/web-animations-1/#calculating-the-active-time
    fn sample(&self, time: f64, animation: &Animation, commit: bool) -> Option<(f64, Finite<f64>)> {
        let backwards = animation.effective_rate() < 0.;
        let inclusive = commit || animation.at_scroll_endpoint();
        let duration = self.iteration_duration.computed_value();
        let active = self.active_duration();
        let delay = *self.start_delay;
        let end = self.end_time();
        let start = delay.clamp(0., end);
        let before = time < start || (backwards && time == start && !(inclusive && start == 0.));
        let limit = (delay + active).clamp(0., end);
        let after = time > limit || (!backwards && time == limit && !(inclusive && limit == end));
        if (before && !matches!(self.fill_mode, FillMode::Both | FillMode::Backwards))
            || (after && !matches!(self.fill_mode, FillMode::Both | FillMode::Forwards))
        {
            return None;
        }
        let active_time = (time - delay).clamp(0., active);
        let start = *self.iteration_start;
        let overall = start
            + if duration == 0. {
                if before { 0. } else { self.iteration_count }
            } else {
                active_time / duration
            };
        let mut fraction = if overall.is_infinite() {
            start.fract()
        } else {
            overall.fract()
        };
        if fraction == 0. && !before && active_time == active && self.iteration_count != 0. {
            fraction = 1.;
        }
        let iteration = if after && self.iteration_count.is_infinite() {
            f64::INFINITY
        } else if fraction == 1. {
            overall.floor() - 1.
        } else {
            overall.floor()
        };
        let odd = iteration.is_finite() && iteration % 2. == 1.;
        let reverse = match self.playback_direction {
            PlaybackDirection::Normal => false,
            PlaybackDirection::Reverse => true,
            PlaybackDirection::Alternate => odd,
            PlaybackDirection::Alternate_reverse => !odd,
        };
        let directed = if reverse { 1. - fraction } else { fraction };
        let flag = if (before && !reverse) || (after && reverse) {
            BeforeFlag::Set
        } else {
            BeforeFlag::Unset
        };
        let progress = self
            .easing_function
            .to_computed_value_without_context()
            .calculate_output(directed, flag, 1e-7);
        Some((iteration, Finite::new(progress)?))
    }
}

impl AnimationEffect {
    pub(crate) fn associated_animation(&self) -> Option<script_bindings::root::DomRoot<Animation>> {
        self.animation.get()
    }

    pub(crate) fn set_transition_easing(&self, easing: &style::values::computed::TimingFunction) {
        use style::values::computed::ToComputedValue;
        self.specified_timing_properties
            .borrow_mut()
            .easing_function = TimingFunction::from_computed_value(easing);
    }

    pub(crate) fn set_css_timing(
        &self,
        delay: f64,
        duration: Option<f64>,
        iterations: f64,
        fill: FillMode,
        direction: PlaybackDirection,
    ) {
        let mut timing = self.specified_timing_properties.borrow_mut();
        timing.start_delay = Finite::wrap(delay * 1000.);
        timing.iteration_duration = duration.map_or(IterationDurationOrAuto::Auto, |seconds| {
            IterationDurationOrAuto::Duration(seconds * 1000.)
        });
        timing.iteration_count = iterations;
        timing.fill_mode = fill;
        timing.playback_direction = direction;
    }

    pub(crate) fn is_css_transition(&self) -> bool {
        self.animation
            .get()
            .is_some_and(|owner| owner.is_css_transition())
    }

    pub(crate) fn owner_order(&self) -> Option<u64> {
        self.animation.get().map(|animation| animation.order())
    }
    pub(crate) fn resample(&self, cx: &mut JSContext) {
        if let Some(animation) = self.animation.get() {
            animation.take_css_control(cx);
            animation.resample(cx);
        }
    }
    pub(crate) fn associate(&self, cx: &mut JSContext, animation: Option<&Animation>) {
        if let Some(previous) = self.animation.get() {
            self.animation.set(None);
            if animation.is_some() {
                previous.set_the_associated_effect(cx, None);
            }
        }
        self.animation.set(animation);
    }
    // Keep "auto" in the specified timing, but give a progress-driven
    // animation a finite internal time base for interpolation.
    fn resolved_timing(&self) -> SpecifiedTimingProperties {
        let mut timing = self.specified_timing_properties.borrow().clone();
        if let Some(animation) = self.animation.get().filter(|a| a.uses_scroll_clock()) {
            if timing.start_fraction.is_some() || timing.end_fraction.is_some() {
                let start = timing.start_fraction.unwrap_or_default();
                let end = timing.end_fraction.unwrap_or_default();
                // Auto durations reserve both ends of the range. With an
                // explicit duration, the available fraction scales the effect
                // itself while the timeline still spans the entire range.
                let auto = matches!(timing.iteration_duration, IterationDurationOrAuto::Auto);
                let scale = 1000. / (start + end).max(1.);
                let scaled = |fraction: f64| {
                    Finite::wrap((fraction * scale).clamp(-f64::MAX / 4., f64::MAX / 4.))
                };
                let available = (1000. - *scaled(start) - *scaled(end)).max(0.);
                let active = if auto {
                    timing.start_delay = scaled(start);
                    timing.end_delay = scaled(end);
                    available
                } else {
                    let original_end = timing.end_time();
                    if original_end > 0. && original_end.is_finite() {
                        let normalized = |millis: f64| {
                            Finite::wrap(
                                (millis / original_end * available)
                                    .clamp(-f64::MAX / 4., f64::MAX / 4.),
                            )
                        };
                        timing.start_delay = normalized(*timing.start_delay);
                        timing.end_delay = normalized(*timing.end_delay);
                        (available - *timing.start_delay - *timing.end_delay).max(0.)
                    } else {
                        0.
                    }
                };
                timing.iteration_duration = IterationDurationOrAuto::Duration(
                    if timing.iteration_count > 0. && !animation.has_reversed_range() {
                        active / timing.iteration_count
                    } else {
                        0.
                    },
                );
                return timing;
            }

            // Only the relative duration matters on a finite progress timeline.
            // Keep the specified value intact when switching back to time.
            if timing.iteration_count.is_infinite() || animation.has_reversed_range() {
                timing.iteration_duration = IterationDurationOrAuto::Duration(0.);
            } else if matches!(timing.iteration_duration, IterationDurationOrAuto::Auto)
                || timing.iteration_duration.computed_value().is_infinite()
            {
                timing.iteration_duration = IterationDurationOrAuto::Duration(1000.);
            }
        }
        timing
    }

    pub(crate) fn interval_end(&self) -> f64 {
        let timing = self.resolved_timing();
        (timing.end_time() - *timing.start_delay).clamp(0., timing.active_duration())
    }

    // Sampling a frame must not allocate the typed JavaScript timing dictionary.
    pub(crate) fn commit_progress(&self) -> Option<f64> {
        let animation = self.animation.get()?;
        self.resolved_timing()
            .sample(animation.local_time()?, &animation, true)
            .map(|(_, progress)| *progress)
    }

    pub(crate) fn sample_progress(&self) -> Option<f64> {
        let animation = self.animation.get()?;
        let time = animation.local_time()?;
        self.resolved_timing()
            .sample(time, &animation, false)
            .map(|(_, progress)| *progress)
    }

    fn computed_time(&self, cx: &mut JSContext, time: f64) -> ComputedTime {
        if let Some(percent) = self
            .animation
            .get()
            .and_then(|a| a.percent_time(time))
            .and_then(Finite::new)
        {
            let unit = CSSUnitValue::new(cx, &self.window, None, percent, "percent");
            return ComputedTime::CSSNumericValue(script_bindings::root::DomRoot::upcast(unit));
        }
        ComputedTime::UnrestrictedDouble(time)
    }

    pub(crate) fn scroll_time_base(&self) -> f64 {
        let timing = self.resolved_timing();
        if timing.start_fraction.is_some() || timing.end_fraction.is_some() {
            1000.
        } else {
            timing.end_time()
        }
    }

    pub(crate) fn end_time(&self) -> f64 {
        self.resolved_timing().end_time()
    }

    pub(crate) fn new_inherited(window: &Window) -> Self {
        Self {
            reflector: Reflector::new(),
            window: Dom::from_ref(window),

            animation: Default::default(),
            specified_timing_properties: DomRefCell::new(SpecifiedTimingProperties {
                start_delay: Default::default(),
                end_delay: Default::default(),
                start_fraction: None,
                end_fraction: None,
                fill_mode: FillMode::Auto,
                iteration_count: 1.,
                iteration_start: Default::default(),
                iteration_duration: IterationDurationOrAuto::Auto,
                playback_direction: PlaybackDirection::Normal,
                easing_function: TimingFunction::Keyword(TimingKeyword::Linear),
            }),
        }
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    /// <https://drafts.csswg.org/web-animations-1/#update-the-timing-properties-of-an-animation-effect>
    pub(crate) fn update_the_timing_properties(
        &self,
        input: &OptionalEffectTiming<crate::DomTypeHolder>,
    ) -> Fallible<()> {
        // Step 1. If the iterationStart member of input exists and is less than zero,
        // throw a TypeError and abort this procedure.
        if input
            .iterationStart
            .is_some_and(|iteration_start| *iteration_start < 0.0)
        {
            return Err(Error::Type(
                c"Negative values for iterationStart are not allowed".to_owned(),
            ));
        }

        // Step 2. If the iterations member of input exists, and is less than zero or is the value NaN,
        // throw a TypeError and abort this procedure.
        if input
            .iterations
            .is_some_and(|iterations| iterations < 0.0 || iterations.is_nan())
        {
            return Err(Error::Type(
                c"\"iterations\" must be a positive number".to_owned(),
            ));
        }

        // Step 3. If the duration member of input exists, and is less than zero, is the value NaN,
        // or is a string other than the lowercase auto, throw a TypeError and abort this procedure.
        let Ok(duration) = input
            .duration
            .as_ref()
            .map(|duration| match duration {
                UnrestrictedDoubleOrString::UnrestrictedDouble(double) => {
                    if *double < 0.0 || double.is_nan() {
                        Err(())
                    } else {
                        Ok(IterationDurationOrAuto::Duration(*double))
                    }
                },
                UnrestrictedDoubleOrString::String(string) => {
                    if string == "auto" {
                        Ok(IterationDurationOrAuto::Auto)
                    } else {
                        Err(())
                    }
                },
            })
            .transpose()
        else {
            return Err(Error::Type(
                c"\"duration\" must be a positive number".to_owned(),
            ));
        };

        // Step 4. If the easing member of input exists but cannot be parsed using the <easing-function> production [CSS-EASING-1],
        // throw a TypeError and abort this procedure.
        let Ok(easing) = input
            .easing
            .as_ref()
            .map(|easing| {
                let easing = easing.str();
                let mut parser = Parser::new(&easing);

                // None of these values should matter
                let document = self.window.Document();
                let urlextradata = document.url().into_url().into();
                let parser_context = parser_context_for_document(
                    &document,
                    CssRuleType::Style,
                    ParsingMode::DEFAULT,
                    &urlextradata,
                );
                let function =
                    TimingFunction::parse(&parser_context, &mut parser).map_err(|_| ())?;
                parser.expect_exhausted().map_err(|_| ())?;
                Ok::<_, ()>(function)
            })
            .transpose()
        else {
            return Err(Error::Type(
                c"\"easing\" is not a valid timing function".to_owned(),
            ));
        };

        // Step 5. Assign each member that exists in input to the corresponding timing property of effect as follows:
        // Validate both delays before committing any timing changes.
        let start = input.delay.as_ref().map(parse_delay).transpose()?;
        let end = input.endDelay.as_ref().map(parse_delay).transpose()?;
        let mut specified_timing_properties = self.specified_timing_properties.borrow_mut();
        if let Some((time, fraction)) = start {
            specified_timing_properties.start_delay = time;
            specified_timing_properties.start_fraction = fraction;
        }
        if let Some((time, fraction)) = end {
            specified_timing_properties.end_delay = time;
            specified_timing_properties.end_fraction = fraction;
        }

        // fill → fill mode
        if let Some(fill) = input.fill {
            specified_timing_properties.fill_mode = fill;
        }

        // iterationStart → iteration start
        if let Some(iteration_start) = input.iterationStart {
            specified_timing_properties.iteration_start = iteration_start;
        }

        // iterations → iteration count
        if let Some(iterations) = input.iterations {
            specified_timing_properties.iteration_count = iterations;
        }

        // duration → iteration duration
        if let Some(duration) = duration {
            specified_timing_properties.iteration_duration = duration;
        }

        // direction → playback direction
        if let Some(direction) = input.direction {
            specified_timing_properties.playback_direction = direction;
        }

        // easing → easing function
        if let Some(easing) = easing {
            specified_timing_properties.easing_function = easing;
        }
        Ok(())
    }
}

impl AnimationEffectMethods<crate::DomTypeHolder> for AnimationEffect {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-gettiming>
    fn GetTiming(&self) -> EffectTiming<crate::DomTypeHolder> {
        // > Returns the specified timing properties for this animation effect.
        let specified_timing_properties = self.specified_timing_properties.borrow();
        EffectTiming {
            delay: Some(Delay::Double(specified_timing_properties.start_delay)),
            direction: specified_timing_properties.playback_direction,
            duration: specified_timing_properties.iteration_duration.into(),
            easing: specified_timing_properties
                .easing_function
                .to_css_string()
                .into(),
            endDelay: Some(Delay::Double(specified_timing_properties.end_delay)),
            fill: specified_timing_properties.fill_mode,
            iterationStart: specified_timing_properties.iteration_start,
            iterations: specified_timing_properties.iteration_count,
        }
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-getcomputedtiming>
    fn GetComputedTiming(&self, cx: &mut JSContext) -> ComputedEffectTiming<crate::DomTypeHolder> {
        // > Returns the calculated timing properties for this animation effect.
        let specified_timing_properties = self.resolved_timing();

        // > while getTiming() can return the string auto, getComputedTiming() must return a number
        // > corresponding to the calculated value of the iteration duration as defined in the description
        // > of the duration member of the EffectTiming interface.
        // > In this level of the specification, that simply means that an auto value is replaced by zero.
        let computed_duration = specified_timing_properties
            .iteration_duration
            .computed_value();

        // > likewise, while getTiming() can return the string auto, getComputedTiming() must return the
        // > specific FillMode used for timing calculations as defined in the description of the fill
        // > member of the EffectTiming interface.
        // > In this level of the specification, that simply means that an auto value is replaced by the none FillMode.
        let computed_fill_mode = if specified_timing_properties.fill_mode == FillMode::Auto {
            FillMode::None
        } else {
            specified_timing_properties.fill_mode
        };

        let local_time = self
            .animation
            .get()
            .and_then(|animation| animation.local_time())
            .and_then(Finite::new);
        let sample = local_time.and_then(|time| {
            specified_timing_properties.sample(*time, self.animation.get().as_deref()?, false)
        });
        let end = specified_timing_properties.end_time();
        let active = specified_timing_properties.active_duration();
        let mut result = ComputedEffectTiming {
            delay: self.specified_timing_properties.borrow().start_delay,
            direction: specified_timing_properties.playback_direction,
            duration: None,
            easing: specified_timing_properties
                .easing_function
                .to_css_string()
                .into(),
            endDelay: self.specified_timing_properties.borrow().end_delay,
            fill: computed_fill_mode,
            iterationStart: specified_timing_properties.iteration_start,
            iterations: specified_timing_properties.iteration_count,
            startTime: Some(self.computed_time(cx, 0.)),
            endTime: None,
            activeDuration: None,
            localTime: None,
            progress: Some(sample.map(|(_, progress)| progress)),
            currentIteration: Some(sample.map(|(iteration, _)| iteration)),
        };
        drop(specified_timing_properties);
        result.duration = Some(self.computed_time(cx, computed_duration));
        result.endTime = Some(self.computed_time(cx, end));
        result.activeDuration = Some(self.computed_time(cx, active));
        result.localTime = Some(local_time.map(|time| self.computed_time(cx, *time)));
        result
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-animationeffect-updatetiming>
    fn UpdateTiming(
        &self,
        cx: &mut JSContext,
        timing: &OptionalEffectTiming<crate::DomTypeHolder>,
    ) -> Fallible<()> {
        // > Updates the specified timing properties of this animation effect by performing the procedure
        // > to update the timing properties of an animation effect passing the timing parameter as input.
        let scroll_animation = self
            .animation
            .get()
            .filter(|animation| animation.uses_scroll_clock());
        if timing.iterations.is_some_and(f64::is_infinite) && scroll_animation.is_some() {
            return Err(Error::Type(
                c"Scroll-linked animations require finite iterations".to_owned(),
            ));
        }
        let previous_end = scroll_animation.as_ref().map(|_| self.scroll_time_base());
        self.update_the_timing_properties(timing)?;
        if let (Some(animation), Some(end)) = (scroll_animation, previous_end) {
            animation.rescale_scroll_times(end);
        }
        self.resample(cx);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf)]
enum IterationDurationOrAuto {
    Duration(f64),
    Auto,
}

impl IterationDurationOrAuto {
    fn computed_value(&self) -> f64 {
        match self {
            IterationDurationOrAuto::Auto => 0.0,
            IterationDurationOrAuto::Duration(double) => *double,
        }
    }
}

impl From<IterationDurationOrAuto> for UnrestrictedDoubleOrString {
    fn from(value: IterationDurationOrAuto) -> Self {
        match value {
            IterationDurationOrAuto::Auto => {
                UnrestrictedDoubleOrString::String(DOMString::from_static("auto"))
            },
            IterationDurationOrAuto::Duration(double) => {
                UnrestrictedDoubleOrString::UnrestrictedDouble(double)
            },
        }
    }
}
