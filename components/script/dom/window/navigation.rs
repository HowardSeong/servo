/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::HistoryBinding::HistoryMethods;
use crate::dom::bindings::codegen::Bindings::NavigateEventBinding::NavigateEventMethods;
use crate::dom::bindings::codegen::Bindings::NavigationBinding::{
    NavigationHistoryBehavior, NavigationNavigateOptions, NavigationOptions,
    NavigationReloadOptions, NavigationResult,
};
use crate::dom::bindings::codegen::Bindings::NavigationHistoryEntryBinding::NavigationHistoryEntryMethods;
use crate::dom::bindings::codegen::Bindings::NavigationTransitionBinding::NavigationTransitionMethods;
use crate::dom::bindings::error::ErrorToJsval;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::navigationhistoryentry::EntrySnapshot;
use crate::dom::promise::{Promise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::types::{ErrorEvent, History, NavigationTransition};
use crate::dom::types::{NavigateEvent, NavigationDestination};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::dom::MutNullableDom;
use script_bindings::reflector::reflect_dom_object;
use script_bindings::trace::RootedTraceableBox;
use servo_base::id::HistoryStateId;
use servo_constellation_traits::{
    NavigationHistoryBehavior as HistoryBehavior, StructuredSerializedData,
};
use servo_url::{ImmutableOrigin, ServoUrl};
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
    transition: MutNullableDom<NavigationTransition>,
    ongoing: MutNullableDom<NavigateEvent>,
    ongoing_finished: DomRefCell<Option<TracedPromise>>,
    pending: DomRefCell<
        Vec<(
            Dom<NavigationHistoryEntry>,
            TracedPromise,
            TracedPromise,
            Dom<NavigateEvent>,
        )>,
    >,
    #[no_trace]
    fragment_state: DomRefCell<Option<StructuredSerializedData>>,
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
                transition: MutNullableDom::new(None),
                ongoing: MutNullableDom::new(None),
                ongoing_finished: DomRefCell::new(None),
                pending: DomRefCell::new(Vec::new()),
                fragment_state: DomRefCell::new(None),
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
            if let Some(state) = self.fragment_state.borrow_mut().take() {
                entry.set_state(state);
            } else {
                entry.copy_state_from(&from);
            }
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
            .position(|entry| entry.SameDocument() && entry.state_id() == state_id);
        if let Some(index) = index
            && self.current.replace(index) != index
        {
            let committed = self
                .pending
                .borrow()
                .iter()
                .find(|(target, _, _, _)| target.SameDocument() && target.state_id() == state_id)
                .map(|(_, committed, _, _)| committed.root(cx));
            if let Some(committed) = committed
                && let Some(entry) = self.GetCurrentEntry()
            {
                committed.resolve_native(cx, &entry);
            }
            self.notify(cx, &from, Some(NavigationType::Traverse));
        }
    }
}

impl NavigationMethods<crate::DomTypeHolder> for Navigation {
    fn GetTransition(&self) -> Option<DomRoot<NavigationTransition>> {
        self.transition.get()
    }
    event_handler!(navigateerror, GetOnnavigateerror, SetOnnavigateerror);
    fn Back(&self, cx: &mut JSContext, options: &NavigationOptions) -> ResultPair {
        self.request_traversal(cx, self.current.get().checked_sub(1), options)
    }
    fn Forward(&self, cx: &mut JSContext, options: &NavigationOptions) -> ResultPair {
        self.request_traversal(cx, self.current.get().checked_add(1), options)
    }
    fn TraverseTo(
        &self,
        cx: &mut JSContext,
        key: DOMString,
        options: &NavigationOptions,
    ) -> ResultPair {
        let index = self
            .entries
            .borrow()
            .iter()
            .position(|entry| entry.Key() == key);
        self.request_traversal(cx, index, options)
    }
    fn Reload(&self, cx: &mut JSContext, options: &NavigationReloadOptions) -> ResultPair {
        let global = self.global();
        let window = global.as_window();
        let doc = window.Document();
        let state = if options.state.get().is_undefined() {
            self.GetCurrentEntry()
                .and_then(|entry| entry.cloned_state())
        } else {
            match structuredclone::write(cx, options.state.as_handle_value(), None) {
                Ok(state) => Some(state),
                Err(error) => return self.failure(cx, error),
            }
        };
        if !doc.is_fully_active() {
            return self.failure(cx, Error::InvalidState(None));
        }
        let pair = self.result_pair(cx);
        let url = doc.url();
        if let Some(from) = self.GetCurrentEntry() {
            let destination = NavigationDestination::new(
                cx,
                window,
                url.to_string(),
                false,
                None,
                state
                    .as_ref()
                    .map(StructuredSerializedData::clone_for_broadcast),
            );
            let event = NavigateEvent::new(
                cx,
                window,
                &destination,
                NavigationType::Reload,
                false,
                true,
                options.parent.info.as_handle_value(),
            );
            while self.ongoing.get().is_some() {
                self.interrupt(cx);
            }
            self.ongoing.set(Some(&event));
            if !event.upcast::<Event>().fire(cx, &self.target)
                || self.ongoing.get().as_deref() != Some(&*event)
            {
                if self.ongoing.get().as_deref() == Some(&*event) {
                    self.interrupt(cx);
                }
                self.reject(cx, &pair, Error::Abort(None));
                return pair;
            }
            *self.ongoing_finished.borrow_mut() = Some(pair.finished.clone());
            if event.intercepted() {
                let transition = NavigationTransition::new(
                    cx,
                    window,
                    &from,
                    &destination,
                    NavigationType::Reload,
                );
                self.transition.set(Some(&transition));
                if let Some(state) = state {
                    from.set_state(state);
                }
                pair.committed.resolve_native(cx, &from);
                transition.Committed(cx).resolve_native(cx, &());
                self.run_intercept_handlers(cx, &event, &from, &transition, &pair.finished);
                return pair;
            }
        }
        let load = window.load_data_for_document(url, global.pipeline_id());
        let result = crate::navigation::navigate(
            cx,
            window,
            Some(&doc),
            HistoryBehavior::Replace,
            true,
            load,
        );
        if let Err(error) = result {
            self.reject(cx, &pair, error);
        }
        pair
    }

    fn Navigate(
        &self,
        cx: &mut JSContext,
        url: USVString,
        options: &NavigationNavigateOptions,
    ) -> ResultPair {
        let global = self.global();
        let window = global.as_window();
        let document = window.Document();
        let Ok(url) = ServoUrl::parse_with_base(Some(&document.base_url()), &url.0) else {
            return self.failure(cx, Error::Syntax(None));
        };
        let push = options.history == NavigationHistoryBehavior::Push;
        if push && (document.is_initial_about_blank() || url.scheme() == "javascript") {
            return self.failure(cx, Error::NotSupported(None));
        }
        let state = match structuredclone::write(cx, options.state.as_handle_value(), None) {
            Ok(state) => state,
            Err(error) => return self.failure(cx, error),
        };
        if !document.is_fully_active() {
            return self.failure(cx, Error::InvalidState(None));
        }
        let same = url.fragment().is_some() && url.is_equal_excluding_fragments(&document.url());
        let replace = options.history == NavigationHistoryBehavior::Replace
            || (!push
                && (document.is_initial_about_blank()
                    || url == document.url()
                    || !document.completely_loaded()));
        let kind = if replace {
            NavigationType::Replace
        } else {
            NavigationType::Push
        };
        let pair = self.result_pair(cx);
        let mut current_event = None;
        if self.enabled() {
            let destination = NavigationDestination::new(
                cx,
                window,
                url.to_string(),
                same,
                None,
                Some(state.clone_for_broadcast()),
            );
            let event = NavigateEvent::new(
                cx,
                window,
                &destination,
                kind,
                same && url != document.url(),
                History::can_have_url_rewritten(&document.url(), &url),
                options.parent.info.as_handle_value(),
            );
            // Aborting may itself trigger a navigation from an abort listener.
            while self.ongoing.get().is_some() {
                self.interrupt(cx);
            }
            self.ongoing.set(Some(&event));
            current_event = Some(event.clone());
            if !event.upcast::<Event>().fire(cx, &self.target)
                || self.ongoing.get().as_deref() != Some(&*event)
            {
                if self.ongoing.get().as_deref() == Some(&*event) {
                    self.interrupt(cx);
                }
                self.reject(cx, &pair, Error::Abort(None));
                return pair;
            }
            *self.ongoing_finished.borrow_mut() = Some(pair.finished.clone());
            if event.intercepted() {
                let Some(from) = self.GetCurrentEntry() else {
                    self.reject(cx, &pair, Error::InvalidState(None));
                    return pair;
                };
                let transition = NavigationTransition::new(cx, window, &from, &destination, kind);
                self.transition.set(Some(&transition));
                *self.fragment_state.borrow_mut() = Some(state);
                window
                    .History(cx)
                    .commit_same_document(cx, &url, replace, false);
                if let Some(entry) = self.GetCurrentEntry() {
                    pair.committed.resolve_native(cx, &entry);
                    transition.Committed(cx).resolve_native(cx, &());
                    self.run_intercept_handlers(cx, &event, &entry, &transition, &pair.finished);
                } else {
                    self.transition.set(None);
                    self.reject(cx, &pair, Error::Abort(None));
                }
                return pair;
            }
        }
        let handling = if replace {
            HistoryBehavior::Replace
        } else {
            HistoryBehavior::Push
        };
        let load = window.load_data_for_document(url, global.pipeline_id());
        if same {
            *self.fragment_state.borrow_mut() = Some(state);
        }
        let result =
            crate::navigation::navigate(cx, window, Some(&document), handling, false, load);
        self.fragment_state.borrow_mut().take();
        if let Err(error) = result {
            self.reject(cx, &pair, error);
        } else if same && let Some(entry) = self.GetCurrentEntry() {
            pair.committed.resolve_native(cx, &entry);
            if let Some(event) = current_event {
                let callback = Box::new(FinishNavigation {
                    navigation: Dom::from_ref(self),
                    event: Dom::from_ref(&*event),
                    entry: Dom::from_ref(&*entry),
                    finished: pair.finished.clone(),
                });
                let handler = PromiseNativeHandler::new(cx, &global, Some(callback), None);
                let promise = Promise::new_resolved(cx, &global, ());
                let mut realm = crate::realms::enter_auto_realm(cx, &*global);
                promise.append_native_handler(&mut realm.current_realm(), &handler);
            }
        }
        pair
    }
    event_handler!(navigate, GetOnnavigate, SetOnnavigate);
    event_handler!(navigatesuccess, GetOnnavigatesuccess, SetOnnavigatesuccess);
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
type ResultPair = RootedTraceableBox<NavigationResult>;

impl Navigation {
    fn result_pair(&self, cx: &mut JSContext) -> ResultPair {
        let committed = Promise::new(cx, &self.global());
        let finished = Promise::new(cx, &self.global());
        finished.set_promise_is_handled(cx);
        RootedTraceableBox::new(NavigationResult {
            committed: committed.to_traced(),
            finished: finished.to_traced(),
        })
    }

    fn reject(&self, cx: &mut JSContext, pair: &NavigationResult, error: Error) {
        rooted!(&in(cx) let mut reason=UndefinedValue());
        error.to_jsval(cx, &self.global(), reason.handle_mut());
        pair.committed.reject(cx, reason.handle());
        pair.finished.reject(cx, reason.handle());
    }

    fn failure(&self, cx: &mut JSContext, error: Error) -> ResultPair {
        let result = self.result_pair(cx);
        self.reject(cx, &result, error);
        result
    }

    fn request_traversal(
        &self,
        cx: &mut JSContext,
        index: Option<usize>,
        options: &NavigationOptions,
    ) -> ResultPair {
        let Some(index) = index.filter(|i| self.enabled() && *i < self.entries.borrow().len())
        else {
            return self.failure(cx, Error::InvalidState(None));
        };
        let entry = DomRoot::from_ref(&*self.entries.borrow()[index]);
        if let Some((_, committed, finished, _)) = self
            .pending
            .borrow()
            .iter()
            .find(|(target, _, _, _)| **target == *entry)
        {
            return RootedTraceableBox::new(NavigationResult {
                committed: committed.clone(),
                finished: finished.clone(),
            });
        }
        let pair = self.result_pair(cx);
        if index == self.current.get() {
            pair.committed.resolve_native(cx, &entry);
            pair.finished.resolve_native(cx, &entry);
            return pair;
        }
        let global = self.global();
        let window = global.as_window();
        let Some(USVString(url)) = entry.GetUrl() else {
            return self.failure(cx, Error::InvalidState(None));
        };
        let destination = NavigationDestination::new(
            cx,
            window,
            url.clone(),
            entry.SameDocument(),
            Some(&entry),
            entry.cloned_state(),
        );
        let hash_change = entry.SameDocument()
            && ServoUrl::parse(&url).is_ok_and(|target| {
                target != window.Document().url()
                    && target.is_equal_excluding_fragments(&window.Document().url())
            });
        let event = NavigateEvent::new(
            cx,
            window,
            &destination,
            NavigationType::Traverse,
            hash_change,
            true,
            options.info.as_handle_value(),
        );
        let delta = index as i32 - self.current.get() as i32;
        if let Err(error) = window.History(cx).Go(cx, delta) {
            self.reject(cx, &pair, error);
        } else {
            self.pending.borrow_mut().push((
                Dom::from_ref(&*entry),
                pair.committed.clone(),
                pair.finished.clone(),
                Dom::from_ref(&*event),
            ));
        }
        pair
    }

    pub(crate) fn before_traversal(&self, cx: &mut JSContext, id: Option<HistoryStateId>) {
        let event = self
            .pending
            .borrow()
            .iter()
            .find(|(entry, _, _, _)| entry.SameDocument() && entry.state_id() == id)
            .map(|(_, _, _, event)| DomRoot::from_ref(&**event));
        if let Some(event) = event {
            event.upcast::<Event>().fire(cx, &self.target);
            if event.intercepted()
                && let Some(from) = self.GetCurrentEntry()
            {
                let transition = NavigationTransition::new(
                    cx,
                    self.global().as_window(),
                    &from,
                    &event.Destination(),
                    NavigationType::Traverse,
                );
                self.transition.set(Some(&transition));
            }
        }
    }

    pub(crate) fn finish_traversal(&self, cx: &mut JSContext, id: Option<HistoryStateId>) {
        let index = self
            .pending
            .borrow()
            .iter()
            .position(|(entry, _, _, _)| entry.SameDocument() && entry.state_id() == id);
        if let Some(index) = index {
            let (entry, _, finished, event) = self.pending.borrow_mut().remove(index);
            let entry = DomRoot::from_ref(&*entry);
            let event = DomRoot::from_ref(&*event);
            let finished = finished.root(cx);
            if event.intercepted()
                && let Some(transition) = self.GetTransition()
            {
                transition.Committed(cx).resolve_native(cx, &());
                self.run_intercept_handlers(cx, &event, &entry, &transition, &finished.to_traced());
            } else {
                self.target.fire_event(cx, Atom::from("navigatesuccess"));
                finished.resolve_native(cx, &entry);
            }
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct NavigationSettlement {
    navigation: Dom<Navigation>,
    transition: Dom<NavigationTransition>,
    entry: Dom<NavigationHistoryEntry>,
    finished: TracedPromise,
    rejected: bool,
}

impl Callback for NavigationSettlement {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let navigation = &self.navigation;
        if navigation.GetTransition().as_deref() != Some(&*self.transition) {
            self.finished.reject_error(cx, Error::Abort(None));
            self.transition
                .Finished(cx)
                .reject_error(cx, Error::Abort(None));
            return;
        }
        navigation.ongoing.set(None);
        navigation.ongoing_finished.borrow_mut().take();
        if self.rejected {
            let event = ErrorEvent::new(
                cx,
                &navigation.global(),
                Atom::from("navigateerror"),
                false.into(),
                false.into(),
                DOMString::new(),
                DOMString::new(),
                0,
                0,
                value,
            );
            event.upcast::<Event>().fire(cx, &navigation.target);
            self.finished.reject(cx, value);
            self.transition.Finished(cx).reject(cx, value);
        } else {
            navigation
                .target
                .fire_event(cx, Atom::from("navigatesuccess"));
            self.finished.resolve_native(cx, &*self.entry);
            self.transition.Finished(cx).resolve_native(cx, &());
        }
        if navigation.GetTransition().as_deref() == Some(&*self.transition) {
            navigation.transition.set(None);
        }
    }
}

impl Navigation {
    fn run_intercept_handlers(
        &self,
        cx: &mut JSContext,
        event: &NavigateEvent,
        entry: &NavigationHistoryEntry,
        transition: &NavigationTransition,
        finished: &TracedPromise,
    ) {
        let global = self.global();
        let mut realm = crate::realms::enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        let promises = match event.run_handlers(cx) {
            Ok(promises) => promises,
            Err(error) => {
                let rejected = Promise::new(cx, &global);
                rejected.reject_error(cx, error);
                vec![rejected]
            },
        };
        let all = crate::dom::wait_for_all_promise(cx, &global, promises);
        let settle = |rejected| {
            Box::new(NavigationSettlement {
                navigation: Dom::from_ref(self),
                transition: Dom::from_ref(transition),
                entry: Dom::from_ref(entry),
                finished: finished.clone(),
                rejected,
            })
        };
        let handler =
            PromiseNativeHandler::new(cx, &global, Some(settle(false)), Some(settle(true)));
        all.append_native_handler(cx, &handler);
    }
}

impl Navigation {
    /// History.pushState/replaceState and Location fragment navigations also
    /// dispatch navigate. An explicit Navigation.navigate already dispatched it.
    pub(crate) fn begin_history_change(
        &self,
        cx: &mut JSContext,
        url: &ServoUrl,
        replace: bool,
        location: bool,
    ) -> Result<Option<DomRoot<NavigateEvent>>, ()> {
        if self.fragment_state.borrow().is_some() {
            return Ok(None);
        }
        let Some(from) = self.GetCurrentEntry() else {
            return Ok(None);
        };
        let global = self.global();
        let window = global.as_window();
        let kind = if replace {
            NavigationType::Replace
        } else {
            NavigationType::Push
        };
        let state = if location { from.cloned_state() } else { None };
        let destination =
            NavigationDestination::new(cx, window, url.to_string(), true, None, state);
        rooted!(&in(cx) let info=UndefinedValue());
        let event = NavigateEvent::new(
            cx,
            window,
            &destination,
            kind,
            location && url != &window.Document().url(),
            true,
            info.handle(),
        );
        if !event.upcast::<Event>().fire(cx, &self.target) || !self.enabled() {
            return Err(());
        }
        if event.intercepted() {
            let transition = NavigationTransition::new(cx, window, &from, &destination, kind);
            self.transition.set(Some(&transition));
        }
        Ok(Some(event))
    }

    pub(crate) fn finish_history_change(&self, cx: &mut JSContext, event: Option<&NavigateEvent>) {
        let Some(event) = event else { return };
        if event.intercepted() {
            if let (Some(transition), Some(entry)) = (self.GetTransition(), self.GetCurrentEntry())
            {
                transition.Committed(cx).resolve_native(cx, &());
                let finished = Promise::new(cx, &self.global());
                finished.set_promise_is_handled(cx);
                self.run_intercept_handlers(cx, event, &entry, &transition, &finished.to_traced());
            }
        } else {
            self.target.fire_event(cx, Atom::from("navigatesuccess"));
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct FinishNavigation {
    navigation: Dom<Navigation>,
    event: Dom<NavigateEvent>,
    entry: Dom<NavigationHistoryEntry>,
    finished: TracedPromise,
}

impl Callback for FinishNavigation {
    fn callback(&self, cx: &mut CurrentRealm, _: HandleValue) {
        if self.navigation.ongoing.get().as_deref() != Some(&*self.event) {
            return;
        }
        self.navigation.ongoing.set(None);
        self.navigation.ongoing_finished.borrow_mut().take();
        self.navigation
            .target
            .fire_event(cx, Atom::from("navigatesuccess"));
        self.finished.resolve_native(cx, &*self.entry);
    }
}

impl Navigation {
    /// A new request can interrupt dispatch or the interval between commit and finish.
    fn interrupt(&self, cx: &mut JSContext) {
        let Some(event) = self.ongoing.get() else {
            return;
        };
        self.ongoing.set(None);
        let finished = self
            .ongoing_finished
            .borrow_mut()
            .take()
            .map(|p| p.root(cx));
        let transition = self.GetTransition();
        self.transition.set(None);
        if event.upcast::<Event>().dispatching() {
            event.upcast::<Event>().PreventDefault();
        }
        let global = self.global();
        let mut realm = crate::realms::enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        rooted!(&in(cx) let mut reason=UndefinedValue());
        Error::Abort(None).to_jsval(cx, &global, reason.handle_mut());
        if let Some(finished) = finished {
            finished.reject(cx, reason.handle());
        }
        if let Some(transition) = transition {
            transition.Finished(cx).reject(cx, reason.handle());
        }
        event.Signal().signal_abort(cx, reason.handle());
        let error_event = ErrorEvent::new(
            cx,
            &global,
            Atom::from("navigateerror"),
            false.into(),
            false.into(),
            DOMString::from("Navigation aborted"),
            DOMString::new(),
            0,
            0,
            reason.handle(),
        );
        error_event.upcast::<Event>().fire(cx, &self.target);
    }
}

#[derive(MallocSizeOf)]
pub(crate) struct NavigationSnapshot {
    pub(crate) request: HistoryStateId,
    origin: ImmutableOrigin,
    entries: Vec<EntrySnapshot>,
    current: usize,
}

impl Navigation {
    // Live child documents keep their own entry objects. Reconcile the other
    // documents' entries before the embedder observes the reactivated frame.
    pub(crate) fn sync_traversed_entries(cx: &mut JSContext, previous: &Window, window: &Window) {
        let source = previous.Document();
        let target = window.Document();
        if !target.origin().is_tuple() || source.origin().immutable() != target.origin().immutable()
        {
            return;
        }
        let from = source.history(cx).navigation();
        let to = target.history(cx).navigation();
        let current = to.current.get();
        let entries = from.entries.borrow();
        if entries
            .get(current)
            .is_none_or(|entry| entry.key() != to.entries.borrow()[current].key())
        {
            return;
        }
        let hide_url = source.get_referrer_policy() == net_traits::ReferrerPolicy::NoReferrer;
        for (index, entry) in entries.iter().enumerate() {
            if to
                .entries
                .borrow()
                .get(index)
                .is_some_and(|old| old.belongs_to_document())
            {
                continue;
            }
            let data = entry.snapshot(false, hide_url && entry.belongs_to_document());
            let restored = NavigationHistoryEntry::restore(cx, window, index, data);
            let mut destination = to.entries.borrow_mut();
            if index == destination.len() {
                destination.push(Dom::from_ref(&*restored));
            } else {
                destination[index].detach();
                destination[index] = Dom::from_ref(&*restored);
            }
        }
        for removed in to.entries.borrow_mut().drain(entries.len()..) {
            removed.detach();
        }
    }

    pub(crate) fn save_snapshot(
        &self,
        url: &ServoUrl,
        reload: bool,
        replace: bool,
    ) -> Option<HistoryStateId> {
        let global = self.global();
        let window = global.as_window();
        let doc = window.Document();
        let origin = doc.origin().immutable().clone();
        if !self.enabled() || !origin.is_tuple() || url.origin() != origin {
            return None;
        }
        let request = HistoryStateId::new();
        let current = self.current.get();
        let hide_url =
            !reload && doc.get_referrer_policy() == net_traits::ReferrerPolicy::NoReferrer;
        let mut entries: Vec<_> = self
            .entries
            .borrow()
            .iter()
            .map(|e| e.snapshot(reload, hide_url))
            .collect();
        let current = if reload {
            current
        } else {
            let next = current + usize::from(!replace);
            let key = replace.then(|| self.entries.borrow()[current].key());
            let entry = EntrySnapshot::destination(key);
            if replace {
                entries[next] = entry;
            } else {
                entries.truncate(next);
                entries.push(entry);
            }
            next
        };
        window
            .window_proxy()
            .save_navigation_snapshot(NavigationSnapshot {
                request,
                origin,
                entries,
                current,
            });
        Some(request)
    }

    pub(crate) fn restore_snapshot(cx: &mut JSContext, window: &Window, request: HistoryStateId) {
        let Some(mut snapshot) = window.window_proxy().take_navigation_snapshot(request) else {
            return;
        };
        let document = window.Document();
        if &snapshot.origin != document.origin().immutable() || !snapshot.origin.is_tuple() {
            return;
        }
        snapshot.entries[snapshot.current].set_final_url(document.url().into_string());
        let history = document.history(cx);
        let navigation = history.navigation();
        for (index, data) in snapshot.entries.into_iter().enumerate() {
            let entry = NavigationHistoryEntry::restore(cx, window, index, data);
            let mut entries = navigation.entries.borrow_mut();
            if index == 0 {
                entries.clear();
            }
            entries.push(Dom::from_ref(&*entry));
        }
        navigation.current.set(snapshot.current);
    }
}
