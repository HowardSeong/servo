/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::NavigationCurrentEntryChangeEventBinding::{
    NavigationCurrentEntryChangeEventInit, NavigationCurrentEntryChangeEventMethods, NavigationType,
};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::event::Event;
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::window::Window;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use stylo_atoms::Atom;

#[dom_struct]
pub(crate) struct NavigationCurrentEntryChangeEvent {
    event: Event,
    from: Dom<NavigationHistoryEntry>,
    navigation_type: Option<NavigationType>,
}
impl NavigationCurrentEntryChangeEvent {
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        from: &NavigationHistoryEntry,
        navigation_type: Option<NavigationType>,
    ) -> DomRoot<Self> {
        reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                event: Event::new_inherited(),
                from: Dom::from_ref(from),
                navigation_type,
            }),
            window,
            proto,
        )
    }
}

impl NavigationCurrentEntryChangeEventMethods<crate::DomTypeHolder>
    for NavigationCurrentEntryChangeEvent
{
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        name: DOMString,
        init: &NavigationCurrentEntryChangeEventInit,
    ) -> Fallible<DomRoot<Self>> {
        let result = Self::new(cx, window, proto, &init.from, init.navigationType);
        result.event.init_event(
            Atom::from(name),
            init.parent.bubbles,
            init.parent.cancelable,
        );
        result.event.set_composed(init.parent.composed);
        Ok(result)
    }
    fn GetNavigationType(&self) -> Option<NavigationType> {
        self.navigation_type
    }
    fn From(&self) -> DomRoot<NavigationHistoryEntry> {
        DomRoot::from_ref(&self.from)
    }
    fn IsTrusted(&self) -> bool {
        self.event.IsTrusted()
    }
}
