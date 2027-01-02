/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::VecDeque;

use dom_struct::dom_struct;
use euclid::Vector2D;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, NullValue, UndefinedValue};
use js::rust::{HandleValue, MutableHandleValue};
use net_traits::CoreResourceMsg;
use profile_traits::generic_channel;
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel::GenericSend;
use servo_base::id::HistoryStateId;
use servo_constellation_traits::{
    HistoryTraversalSource, SavedScrollPosition, ScriptToConstellationMessage, SessionHistoryTraversalRequest,
    StructuredSerializedData, TraversalDirection,
};
use servo_url::ServoUrl;
use webrender_api::units::LayoutPixel;

use crate::dom::bindings::codegen::Bindings::HistoryBinding::{HistoryMethods, ScrollRestoration};
use crate::dom::bindings::codegen::Bindings::LocationBinding::Location_Binding::LocationMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::{ScrollBehavior, WindowMethods};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{AsHandleValue, Dom, DomRoot};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::hashchangeevent::HashChangeEvent;
use crate::dom::navigation::Navigation;
use crate::dom::popstateevent::PopStateEvent;
use crate::dom::window::Window;

enum PushOrReplace {
    Push,
    Replace,
}

/// What a session history entry of this document needs to restore its scroll position.
#[derive(Clone, Copy)]
struct ScrollData {
    restoration: ScrollRestoration,
    offset: Vector2D<f32, LayoutPixel>,
}

/// <https://html.spec.whatwg.org/multipage/#the-history-interface>
#[dom_struct]
pub(crate) struct History {
    reflector_: Reflector,
    window: Dom<Window>,
    navigation: Dom<Navigation>,
    #[ignore_malloc_size_of = "mozjs"]
    state: Heap<JSVal>,
    #[no_trace]
    state_id: Cell<Option<HistoryStateId>>,
    /// The scroll restoration mode of the active entry.
    scroll_restoration: Cell<ScrollRestoration>,
    /// The entries of this document that are not active, but have been before.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    scroll_data: DomRefCell<FxHashMap<Option<HistoryStateId>, ScrollData>>,
    /// The position to restore while this document loads, and the last one that was reached.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    position_to_restore: Cell<Option<(Vector2D<f32, LayoutPixel>, Vector2D<f32, LayoutPixel>)>>,
    /// Traversals within this document that have not been applied yet.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    pending_activations: DomRefCell<VecDeque<(Option<HistoryStateId>, ServoUrl)>>,
}

impl History {
    pub(crate) fn new_inherited(window: &Window, navigation: &Navigation) -> History {
        History {
            reflector_: Reflector::new(),
            window: Dom::from_ref(window),
            navigation: Dom::from_ref(navigation),
            state: Heap::default(),
            state_id: Cell::new(None),
            scroll_restoration: Cell::new(ScrollRestoration::Auto),
            scroll_data: Default::default(),
            position_to_restore: Default::default(),
            pending_activations: Default::default(),
        }
    }

    pub(crate) fn new(cx: &mut JSContext, window: &Window) -> DomRoot<History> {
        let navigation = Navigation::new(cx, window);
        let dom_root = reflect_dom_object(
            cx,
            Box::new(History::new_inherited(window, &navigation)),
            window,
        );
        dom_root.state.set(NullValue());
        dom_root
    }
}

impl History {
    pub(crate) fn navigation(&self) -> DomRoot<Navigation> {
        DomRoot::from_ref(&self.navigation)
    }

    /// Whether the browser may scroll to the position of an entry or to its fragment.
    pub(crate) fn restores_scrolling(&self) -> bool {
        self.scroll_restoration.get() == ScrollRestoration::Auto
    }

    pub(crate) fn scroll_position(&self) -> SavedScrollPosition {
        let offset = self.window.scroll_offset_no_reflow();
        // A document that is unloaded early has not reached its own position yet.
        let offset = self
            .position_to_restore
            .get()
            .filter(|(_, reached)| *reached == offset)
            .map_or(offset, |(target, _)| target);
        SavedScrollPosition {
            x: offset.x,
            y: offset.y,
            manual: !self.restores_scrolling(),
        }
    }

    pub(crate) fn set_position_to_restore(&self, position: SavedScrollPosition) {
        if position.manual {
            self.scroll_restoration.set(ScrollRestoration::Manual);
        } else {
            let target = Vector2D::new(position.x, position.y);
            self.position_to_restore
                .set(Some((target, Vector2D::zero())));
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#restore-scroll-position-data>
    ///
    /// The document may still be too short, so this is called more than once. Returns whether
    /// the position was restored. It is not if something else has scrolled the document.
    pub(crate) fn restore_position_while_loading(&self, cx: &mut JSContext) -> bool {
        let Some((target, reached)) = self.position_to_restore.get() else {
            return false;
        };
        if !self.restores_scrolling() || self.window.scroll_offset_no_reflow() != reached {
            self.position_to_restore.set(None);
            return false;
        }
        if target != reached {
            self.window
                .scroll(cx, target.x, target.y, ScrollBehavior::Instant);
            self.position_to_restore
                .set(Some((target, self.window.scroll_offset_no_reflow())));
        }
        true
    }

    pub(crate) fn stop_restoring_position(&self) {
        self.position_to_restore.set(None);
    }

    /// <https://html.spec.whatwg.org/multipage/#save-persisted-state>
    fn save_scroll_data(&self) {
        self.scroll_data.borrow_mut().insert(
            self.state_id.get(),
            ScrollData {
                restoration: self.scroll_restoration.get(),
                offset: self.window.scroll_offset_no_reflow(),
            },
        );
    }

    /// Give each fragment entry its own traversal identity, even when two URLs
    /// are identical. Location changes inherit only the Navigation API state.
    pub(crate) fn commit_same_document(
        &self,
        cx: &mut JSContext,
        url: &ServoUrl,
        replace: bool,
        fire_popstate: bool,
    ) {
        let id = HistoryStateId::new();
        let message = if replace {
            ScriptToConstellationMessage::ReplaceHistoryState(id, url.clone())
        } else {
            ScriptToConstellationMessage::PushHistoryState(id, url.clone())
        };
        self.window.send_to_constellation(message);
        if !replace {
            self.save_scroll_data();
        }
        self.state_id.set(Some(id));
        self.state.set(NullValue());
        self.window.Document().set_url(url.clone());
        self.navigation.commit(cx, id, replace, true);
        if !fire_popstate {
            return;
        }
        PopStateEvent::dispatch_jsval(
            cx,
            self.window.upcast::<EventTarget>(),
            &self.window,
            self.state.as_handle_value(),
        );
    }

    fn traverse_history(&self, direction: TraversalDirection) -> ErrorResult {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        let _ = self
            .window
            .as_global_scope()
            .script_to_constellation_chan()
            .send(ScriptToConstellationMessage::TraverseHistory(
                SessionHistoryTraversalRequest::new(
                    self.window.webview_id(),
                    direction,
                    HistoryTraversalSource::Script,
                ),
            ));
        Ok(())
    }

    pub(crate) fn add_pending_activation(&self, state_id: Option<HistoryStateId>, url: ServoUrl) {
        self.pending_activations
            .borrow_mut()
            .push_back((state_id, url));
    }

    /// Returns whether there was one.
    pub(crate) fn apply_pending_activation(&self, cx: &mut JSContext) -> bool {
        let activation = self.pending_activations.borrow_mut().pop_front();
        let Some((state_id, url)) = activation else {
            return false;
        };
        self.activate_state(cx, state_id, url);
        true
    }

    /// <https://html.spec.whatwg.org/multipage/#history-traversal>
    /// Steps 5-16
    pub(crate) fn activate_state(
        &self,
        cx: &mut JSContext,
        state_id: Option<HistoryStateId>,
        url: ServoUrl,
    ) {
        self.navigation.before_traversal(cx, state_id);
        // Steps 5
        let document = self.window.Document();
        let old_url = document.url();
        document.set_url(url.clone());

        // Step 6
        let hash_changed = old_url.fragment() != url.fragment();

        // Step 8
        if hash_changed {
            document.update_target_element(cx, url.fragment());
        }

        // Step 11
        let state_changed = state_id != self.state_id.get();
        let mut scroll_data = None;
        if state_changed {
            self.save_scroll_data();
            scroll_data = self.scroll_data.borrow_mut().remove(&state_id);
            self.scroll_restoration
                .set(scroll_data.map_or(ScrollRestoration::Auto, |data| data.restoration));
        }
        self.state_id.set(state_id);
        let serialized_data = match state_id {
            Some(state_id) => {
                let (tx, rx) =
                    generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();
                let _ = self
                    .window
                    .as_global_scope()
                    .resource_threads()
                    .send(CoreResourceMsg::GetHistoryState(state_id, tx));
                rx.recv().unwrap()
            },
            None => None,
        };

        match serialized_data {
            Some(data) => {
                let data = StructuredSerializedData {
                    serialized: data,
                    ..Default::default()
                };
                rooted!(&in(cx) let mut state = UndefinedValue());
                if structuredclone::read(
                    cx,
                    self.window.as_global_scope(),
                    data,
                    state.handle_mut(),
                )
                .is_err()
                {
                    warn!("Error reading structuredclone data");
                }
                self.state.set(state.get());
            },
            None => {
                self.state.set(NullValue());
            },
        }

        self.navigation.traverse(cx, state_id);

        // TODO: Queue events on DOM Manipulation task source if non-blocking flag is set.
        // Step 16.1
        if state_changed {
            PopStateEvent::dispatch_jsval(
                cx,
                self.window.upcast::<EventTarget>(),
                &self.window,
                self.state.as_handle_value(),
            );
        }

        // <https://html.spec.whatwg.org/multipage/#restore-scroll-position-data>
        // The handlers of popstate may have changed the contents, or the mode.
        if state_changed && self.restores_scrolling() && self.state_id.get() == state_id {
            if let Some(ScrollData { offset, .. }) = scroll_data {
                if offset != self.window.scroll_offset_no_reflow() {
                    self.window
                        .scroll(cx, offset.x, offset.y, ScrollBehavior::Instant);
                }
            } else if let Some(fragment) = url.fragment() {
                document.scroll_to_the_fragment(cx, fragment);
            }
        }

        self.navigation.finish_traversal(cx, state_id);

        // Step 16.3
        if hash_changed {
            let event = HashChangeEvent::new(
                cx,
                &self.window,
                atom!("hashchange"),
                false,
                false,
                old_url.into_string(),
                url.into_string(),
            );
            event
                .upcast::<Event>()
                .fire(cx, self.window.upcast::<EventTarget>());
        }
    }

    pub(crate) fn remove_states(&self, states: Vec<HistoryStateId>) {
        self.scroll_data
            .borrow_mut()
            .retain(|id, _| id.is_none_or(|id| !states.contains(&id)));
        let _ = self
            .window
            .as_global_scope()
            .resource_threads()
            .send(CoreResourceMsg::RemoveHistoryStates(states));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-pushstate>
    /// <https://html.spec.whatwg.org/multipage/#dom-history-replacestate>
    fn push_or_replace_state(
        &self,
        cx: &mut JSContext,
        data: HandleValue,
        _title: DOMString,
        url: Option<USVString>,
        push_or_replace: PushOrReplace,
    ) -> ErrorResult {
        // Step 1
        let document = self.window.Document();

        // Step 2
        if !document.is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }

        // TODO: Step 3 Optionally abort these steps
        // https://github.com/servo/servo/issues/19159

        // Step 4. Let serializedData be StructuredSerializeForStorage(data). Rethrow any exceptions.
        let serialized_data = structuredclone::write(cx, data, None)?;

        // Step 5. Let newURL be document's URL.
        let new_url: ServoUrl = match url {
            // Step 6. If url is not null or the empty string, then:
            Some(urlstring) => {
                let document_url = document.url();

                // Step 6.1 Set newURL to the result of encoding-parsing a URL given url,
                // relative to the relevant settings object of history.
                let Ok(url) = ServoUrl::parse_with_base(Some(&document_url), &urlstring.0) else {
                    // Step 6.2 If newURL is failure, then throw a "SecurityError" DOMException.
                    return Err(Error::Security(Some("Invalid target URL".into())));
                };

                // Step 6.3 If document cannot have its URL rewritten to newURL,
                // then throw a "SecurityError" DOMException.
                if !Self::can_have_url_rewritten(&document_url, &url) {
                    return Err(Error::Security(Some(
                        "Document cannot have URL rewritten".into(),
                    )));
                }

                url
            },
            None => document.url(),
        };

        // <https://html.spec.whatwg.org/multipage/#url-and-history-update-steps>
        // Step 4. If document's is initial about:blank is true, then set historyHandling to
        // "replace".
        let push_or_replace = if document.is_initial_about_blank() {
            PushOrReplace::Replace
        } else {
            push_or_replace
        };
        let replace = matches!(push_or_replace, PushOrReplace::Replace);
        let Ok(event) = self.navigation.begin_history_change(cx, &new_url, replace, false) else {
            return Ok(());
        };

        // Step 8
        let state_id = match push_or_replace {
            PushOrReplace::Push => {
                let state_id = HistoryStateId::new();
                self.save_scroll_data();
                self.state_id.set(Some(state_id));
                let msg = ScriptToConstellationMessage::PushHistoryState(state_id, new_url.clone());
                let _ = self
                    .window
                    .as_global_scope()
                    .script_to_constellation_chan()
                    .send(msg);
                state_id
            },
            PushOrReplace::Replace => {
                let state_id = match self.state_id.get() {
                    Some(state_id) => state_id,
                    None => {
                        let state_id = HistoryStateId::new();
                        self.state_id.set(Some(state_id));
                        state_id
                    },
                };
                let msg =
                    ScriptToConstellationMessage::ReplaceHistoryState(state_id, new_url.clone());
                let _ = self
                    .window
                    .as_global_scope()
                    .script_to_constellation_chan()
                    .send(msg);
                state_id
            },
        };

        let _ = self.window.as_global_scope().resource_threads().send(
            CoreResourceMsg::SetHistoryState(state_id, serialized_data.serialized.clone()),
        );

        // TODO: Step 9 Update current entry to represent a GET request
        // https://github.com/servo/servo/issues/19156

        // Step 10
        document.set_url(new_url);

        // Step 11
        rooted!(&in(cx) let mut state = UndefinedValue());
        if structuredclone::read(
            cx,
            self.window.as_global_scope(),
            serialized_data,
            state.handle_mut(),
        )
        .is_err()
        {
            warn!("Error reading structuredclone data");
        }

        // Step 12
        self.state.set(state.get());

        self.navigation.commit(cx, state_id, replace, false);
        self.navigation.finish_history_change(cx, event.as_deref());

        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#can-have-its-url-rewritten>
    /// Step 2-6
    pub(crate) fn can_have_url_rewritten(document_url: &ServoUrl, target_url: &ServoUrl) -> bool {
        // Step 2. If targetURL and documentURL differ in their scheme, username,
        // password, host, or port components, then return false.
        if target_url.scheme() != document_url.scheme() ||
            target_url.username() != document_url.username() ||
            target_url.password() != document_url.password() ||
            target_url.host() != document_url.host() ||
            target_url.port() != document_url.port()
        {
            return false;
        }

        // Step 3. If targetURL's scheme is an HTTP(S) scheme, then return true.
        if target_url.scheme() == "http" || target_url.scheme() == "https" {
            return true;
        }

        // Step 4. If targetURL's scheme is "file", then:
        if target_url.scheme() == "file" {
            // Step 4.1 If targetURL and documentURL differ in their path component, then return false.
            // Step 4.2 Return true.
            return target_url.path() == document_url.path();
        }

        // Step 5. If targetURL and documentURL differ in their path component
        // or query components, then return false.
        if target_url.path() != document_url.path() || target_url.query() != document_url.query() {
            return false;
        }

        // Step 6. Return true.
        true
    }
}

impl HistoryMethods<crate::DomTypeHolder> for History {
    /// <https://html.spec.whatwg.org/multipage/#dom-history-state>
    fn GetState(&self, _cx: &mut JSContext, mut retval: MutableHandleValue) -> Fallible<()> {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        retval.set(self.state.get());
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-scroll-restoration>
    fn GetScrollRestoration(&self) -> Fallible<ScrollRestoration> {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        Ok(self.scroll_restoration.get())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-scroll-restoration>
    fn SetScrollRestoration(&self, value: ScrollRestoration) -> ErrorResult {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }
        self.scroll_restoration.set(value);
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-length>
    fn GetLength(&self) -> Fallible<u32> {
        if !self.window.Document().is_fully_active() {
            return Err(Error::Security(Some("Document is not fully active".into())));
        }

        let Some((sender, recv)) =
            generic_channel::channel(self.global().time_profiler_chan().clone())
        else {
            return Err(Error::InvalidState(Some(
                "Failed to create channel to get session history length".into(),
            )));
        };

        let msg = ScriptToConstellationMessage::JointSessionHistoryLength(sender);

        self.window
            .as_global_scope()
            .script_to_constellation_chan()
            .send(msg)
            .map_err(|_| {
                Error::InvalidState(Some("Failed to send session history length request".into()))
            })?;

        recv.recv().map_err(|_| {
            Error::InvalidState(Some("Failed to receive session history length".into()))
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-go>
    fn Go(&self, cx: &mut JSContext, delta: i32) -> ErrorResult {
        let direction = match delta.cmp(&0) {
            Ordering::Greater => TraversalDirection::Forward(delta as usize),
            Ordering::Less => TraversalDirection::Back(-delta as usize),
            Ordering::Equal => return self.window.Location(cx).Reload(cx),
        };

        self.traverse_history(direction)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-back>
    fn Back(&self) -> ErrorResult {
        self.traverse_history(TraversalDirection::Back(1))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-forward>
    fn Forward(&self) -> ErrorResult {
        self.traverse_history(TraversalDirection::Forward(1))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-pushstate>
    fn PushState(
        &self,
        cx: &mut JSContext,
        data: HandleValue,
        title: DOMString,
        url: Option<USVString>,
    ) -> ErrorResult {
        self.push_or_replace_state(cx, data, title, url, PushOrReplace::Push)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-history-replacestate>
    fn ReplaceState(
        &self,
        cx: &mut JSContext,
        data: HandleValue,
        title: DOMString,
        url: Option<USVString>,
    ) -> ErrorResult {
        self.push_or_replace_state(cx, data, title, url, PushOrReplace::Replace)
    }
}
