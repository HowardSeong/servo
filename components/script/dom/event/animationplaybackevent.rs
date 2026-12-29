/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::AnimationPlaybackEventBinding::{
    AnimationPlaybackEventInit, AnimationPlaybackEventMethods,
};
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::UnionTypes::DoubleOrCSSNumericValue as TimeValue;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::cssnumericvalue::CSSNumericValue;
use crate::dom::event::Event;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

// The binding union contains a stack root. Persist the numeric object as
// a traced DOM reference so subsequent event reads keep its identity.
#[derive(JSTraceable, MallocSizeOf)]
enum PlaybackTime {
    Number(Finite<f64>),
    Numeric(Dom<CSSNumericValue>),
}

impl PlaybackTime {
    fn capture(value: &TimeValue) -> Self {
        match value {
            TimeValue::Double(number) => Self::Number(*number),
            TimeValue::CSSNumericValue(value) => Self::Numeric(Dom::from_ref(value)),
        }
    }

    fn expose(&self) -> TimeValue {
        match self {
            Self::Number(number) => TimeValue::Double(*number),
            Self::Numeric(value) => TimeValue::CSSNumericValue(value.as_rooted()),
        }
    }
}

#[dom_struct]
pub(crate) struct AnimationPlaybackEvent {
    event: Event,
    current_time: Option<PlaybackTime>,
    timeline_time: Option<PlaybackTime>,
}

impl AnimationPlaybackEventMethods<crate::DomTypeHolder> for AnimationPlaybackEvent {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        type_: DOMString,
        init: &AnimationPlaybackEventInit,
    ) -> DomRoot<Self> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                current_time: init.currentTime.as_ref().map(PlaybackTime::capture),
                timeline_time: init.timelineTime.as_ref().map(PlaybackTime::capture),
            }),
            window,
            proto,
        );
        event.upcast::<Event>().init_event(
            Atom::from(type_),
            init.parent.bubbles,
            init.parent.cancelable,
        );
        event.upcast::<Event>().set_composed(init.parent.composed);
        event
    }

    fn GetCurrentTime(&self) -> Option<TimeValue> {
        self.current_time.as_ref().map(PlaybackTime::expose)
    }
    fn GetTimelineTime(&self) -> Option<TimeValue> {
        self.timeline_time.as_ref().map(PlaybackTime::expose)
    }
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
