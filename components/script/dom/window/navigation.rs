/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use servo_base::id::HistoryStateId;
use std::cell::Cell;
use stylo_atoms::Atom;

use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationMethods, NavigationUpdateCurrentEntryOptions,
};
use crate::dom::bindings::codegen::Bindings::NavigationCurrentEntryChangeEventBinding::NavigationType;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot};
use crate::dom::bindings::structuredclone;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::navigationcurrententrychangeevent::NavigationCurrentEntryChangeEvent;
use crate::dom::navigationhistoryentry::NavigationHistoryEntry;
use crate::dom::window::Window;

/// Same-document session history. Keep the live entries rooted across synchronous event dispatch.
#[dom_struct]
pub(crate) struct Navigation {
    target: EventTarget,
    entries: DomRefCell<Vec<Dom<NavigationHistoryEntry>>>,
    current: Cell<usize>,
}

impl Navigation {
    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<Self> {
        let first = NavigationHistoryEntry::new(cx, window, 0, None, None);
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                entries: DomRefCell::new(vec![Dom::from_ref(&*first)]),
                current: Cell::new(0),
            }),
            window,
        )
    }

    fn enabled(&self) -> bool {
        let doc = self.global().as_window().Document();
        doc.is_fully_active() && !doc.is_initial_about_blank() && doc.origin().is_tuple()
    }

    fn notify(
        &self,
        cx: &mut JSContext,
        from: &NavigationHistoryEntry,
        kind: Option<NavigationType>,
    ) {
        let event =
            NavigationCurrentEntryChangeEvent::new(cx, self.global().as_window(), None, from, kind);
        let event = event.upcast::<Event>();
        event.init_event(Atom::from("currententrychange"), false, false);
        event.fire(cx, &self.target);
    }

    pub(crate) fn commit(
        &self,
        cx: &mut JSContext,
        state_id: HistoryStateId,
        replace: bool,
        inherit_state: bool,
    ) {
        let Some(from) = self.GetCurrentEntry() else {
            return;
        };
        let next = self.current.get() + usize::from(!replace);
        let entry = NavigationHistoryEntry::new(
            cx,
            self.global().as_window(),
            next,
            replace.then(|| from.key()),
            Some(state_id),
        );
        if inherit_state {
            entry.copy_state_from(&from);
        }
        let removed: Vec<_> = {
            let mut entries = self.entries.borrow_mut();
            let end = if replace { next + 1 } else { entries.len() };
            let removed = entries
                .drain(next..end)
                .map(|old| {
                    old.detach();
                    DomRoot::from_ref(&*old)
                })
                .collect();
            entries.insert(next, Dom::from_ref(&*entry));
            removed
        };
        self.current.set(next);
        self.notify(
            cx,
            &from,
            Some(if replace {
                NavigationType::Replace
            } else {
                NavigationType::Push
            }),
        );
        for old in removed {
            old.upcast::<EventTarget>()
                .fire_event(cx, Atom::from("dispose"));
        }
    }

    pub(crate) fn traverse(&self, cx: &mut JSContext, state_id: Option<HistoryStateId>) {
        let Some(from) = self.GetCurrentEntry() else {
            return;
        };
        let index = self
            .entries
            .borrow()
            .iter()
            .position(|entry| entry.state_id() == state_id);
        if let Some(index) = index
            && self.current.replace(index) != index
        {
            self.notify(cx, &from, Some(NavigationType::Traverse));
        }
    }
}

impl NavigationMethods<crate::DomTypeHolder> for Navigation {
    fn Entries(&self) -> Vec<DomRoot<NavigationHistoryEntry>> {
        if !self.enabled() {
            return vec![];
        }
        self.entries
            .borrow()
            .iter()
            .map(|entry| DomRoot::from_ref(&**entry))
            .collect()
    }
    fn GetCurrentEntry(&self) -> Option<DomRoot<NavigationHistoryEntry>> {
        self.enabled()
            .then(|| DomRoot::from_ref(&*self.entries.borrow()[self.current.get()]))
    }
    fn CanGoBack(&self) -> bool {
        self.enabled() && self.current.get() > 0
    }
    fn CanGoForward(&self) -> bool {
        self.enabled() && self.current.get() + 1 < self.entries.borrow().len()
    }
    fn UpdateCurrentEntry(
        &self,
        cx: &mut JSContext,
        options: &NavigationUpdateCurrentEntryOptions,
    ) -> ErrorResult {
        let Some(entry) = self.GetCurrentEntry() else {
            return Err(Error::InvalidState(None));
        };
        let data = structuredclone::write(cx, options.state.as_handle_value(), None)?;
        entry.set_state(data);
        self.notify(cx, &entry, None);
        Ok(())
    }
    event_handler!(
        currententrychange,
        GetOncurrententrychange,
        SetOncurrententrychange
    );
}
