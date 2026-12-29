/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as TimeValue;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::cssunitvalue::CSSUnitValue;
use crate::dom::scrolltimeline::ScrollTimeline;
use js::context::JSContext;
use script_bindings::inheritance::Castable;

use dom_struct::dom_struct;
use script_bindings::num::Finite;
use script_bindings::reflector::Reflector;
use time::Duration;

use crate::dom::bindings::codegen::Bindings::AnimationTimelineBinding::AnimationTimelineMethods;

/// <https://drafts.csswg.org/web-animations-1/#animationtimeline>
#[dom_struct]
pub(crate) struct AnimationTimeline {
    reflector_: Reflector,
    /// <https://drafts.csswg.org/web-animations-1/#dom-animationtimeline-currenttime>
    ///
    /// The current time of this [`AnimationTimeline`] expressed as a [`time::Duration`] since the
    /// Document's "time origin." Note that this Duration may be negative.
    #[no_trace]
    current_time: Cell<Duration>,
    /// Author-created timelines share the document frame timestamp.
    source: Option<crate::dom::bindings::root::Dom<AnimationTimeline>>,
}

impl AnimationTimeline {
    pub(crate) fn new_inherited(current_time: Duration) -> Self {
        Self {
            reflector_: Reflector::new(),
            current_time: Cell::new(current_time),
            source: None,
        }
    }

    pub(crate) fn from_document_clock(source: &AnimationTimeline, offset: Duration) -> Self {
        let mut timeline = Self::new_inherited(-offset);
        timeline.source = Some(crate::dom::bindings::root::Dom::from_ref(source));
        timeline
    }

    pub(crate) fn current_time_in_seconds(&self) -> f64 {
        self.current_time.get().as_seconds_f64()
            + self
                .source
                .as_ref()
                .map_or(0., |source| source.current_time.get().as_seconds_f64())
    }

    pub(crate) fn set_current_time(&self, duration: Duration) {
        self.current_time.set(duration);
    }

    pub(crate) fn advance_specific(&self, by: Duration) {
        self.current_time.set(self.current_time.get() + by);
    }
}

impl AnimationTimelineMethods<crate::DomTypeHolder> for AnimationTimeline {
    /// <https://drafts.csswg.org/web-animations-1/#dom-animationtimeline-currenttime>
    fn GetCurrentTime(&self, cx: &mut JSContext) -> Option<TimeValue> {
        if let Some(scroll) = self.downcast::<ScrollTimeline>() {
            let percent = Finite::new(scroll.position(cx, None)? * 100.)?;
            let value = CSSUnitValue::new(cx, self.global().as_window(), None, percent, "percent");
            return Some(TimeValue::CSSNumericValue(
                script_bindings::root::DomRoot::upcast(value),
            ));
        }
        Finite::new(self.current_time_in_seconds() * 1000.0).map(TimeValue::Double)
    }

    /// <https://drafts.csswg.org/web-animations-2/#dom-animationtimeline-duration>
    fn GetDuration(&self, cx: &mut JSContext) -> Option<TimeValue> {
        self.downcast::<ScrollTimeline>()?;
        let value = CSSUnitValue::new(
            cx,
            self.global().as_window(),
            None,
            Finite::wrap(100.),
            "percent",
        );
        Some(TimeValue::CSSNumericValue(
            script_bindings::root::DomRoot::upcast(value),
        ))
    }
}
