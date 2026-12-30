/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::BlobEventBinding::{BlobEventInit, BlobEventMethods};
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::PerformanceBinding::DOMHighResTimeStamp;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::blob::Blob;
use crate::dom::event::Event;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct BlobEvent {
    event: Event,
    data: Dom<Blob>,
    timecode: DOMHighResTimeStamp,
}
impl BlobEventMethods<crate::DomTypeHolder> for BlobEvent {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &BlobEventInit,
    ) -> Fallible<DomRoot<Self>> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                data: Dom::from_ref(&init.data),
                timecode: init.timecode,
            }),
            window.as_global_scope(),
            proto,
        );
        event.upcast::<Event>().init_event(
            Atom::from(name),
            init.parent.bubbles,
            init.parent.cancelable,
        );
        Ok(event)
    }
    fn Data(&self) -> DomRoot<Blob> {
        DomRoot::from_ref(&*self.data)
    }
    fn Timecode(&self) -> DOMHighResTimeStamp {
        self.timecode
    }
    fn IsTrusted(&self) -> bool {
        self.upcast::<Event>().IsTrusted()
    }
}
impl BlobEvent {
    pub(crate) fn data_available(
        cx: &mut JSContext,
        global: &crate::dom::globalscope::GlobalScope,
        data: &Blob,
        timecode: f64,
    ) -> DomRoot<Self> {
        let ev = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                data: Dom::from_ref(data),
                timecode: DOMHighResTimeStamp::new(timecode).unwrap(),
            }),
            global,
            None,
        );
        ev.upcast::<Event>()
            .init_event(Atom::from("dataavailable"), false, false);
        ev
    }
}
