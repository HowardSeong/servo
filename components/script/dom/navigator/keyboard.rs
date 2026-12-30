/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use super::keyboardlayoutmap::KeyboardLayoutMap;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::KeyboardBinding::KeyboardMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::NodeTraits;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::window::Window;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimerHandle};
use crate::routed_promise::{RoutedPromiseListener, callback_promise};
use dom_struct::dom_struct;
use embedder_traits::EmbedderMsg;
use js::context::JSContext;
use js::realm::CurrentRealm;
use keyboard_types::{Code, KeyState};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::reflect_dom_object;
use std::cell::Cell;
use std::time::Duration;

#[dom_struct]
pub(crate) struct Keyboard {
    target: EventTarget,
    pending: DomRefCell<Option<TracedPromise>>,
    generation: Cell<u64>,
    // None is unlocked. An empty list reserves every available key.
    reserved: DomRefCell<Option<Vec<String>>>,
    escape_timer: Cell<Option<OneshotTimerHandle>>,
}

impl Keyboard {
    fn next_request(&self) -> u64 {
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);
        next
    }

    pub(crate) fn cancel_escape_timer(&self) {
        if let Some(handle) = self.escape_timer.take() {
            self.global().unschedule_callback(handle);
        }
    }

    pub(crate) fn deactivate(&self) {
        self.next_request();
        self.reserved.borrow_mut().take();
        self.cancel_escape_timer();
    }

    pub(crate) fn escape_timeout(&self, cx: &mut JSContext) {
        if self.escape_timer.take().is_none() {
            return;
        }
        self.next_request();
        self.reserved.borrow_mut().take();
        let doc = self.global().as_window().Document();
        if doc.is_fully_active() && doc.overlay_handler().fullscreen_element().is_some() {
            doc.overlay_handler().fully_exit_fullscreen(cx);
        }
    }

    pub(crate) fn captures(&self, code: Code, state: KeyState) -> bool {
        if code == Code::Escape && state == KeyState::Up {
            self.cancel_escape_timer();
        }
        let reserved = self.reserved.borrow();
        let Some(keys) = reserved.as_ref() else {
            return false;
        };
        if !keys.is_empty() && !keys.contains(&code.to_string()) {
            return false;
        }
        let global = self.global();
        let doc = global.as_window().Document();
        if !doc.is_fully_active()
            || !doc.focus_handler().has_focus()
            || doc.overlay_handler().fullscreen_element().is_none()
        {
            return false;
        }
        // Repeats and lock() calls from a key handler cannot reset the deadline.
        if code == Code::Escape && state == KeyState::Down && self.escape_timer.get().is_none() {
            let handle = global
                .schedule_callback(OneshotTimerCallback::KeyboardEscape, Duration::from_secs(2));
            self.escape_timer.set(Some(handle));
        }
        true
    }

    pub(crate) fn new(cx: &mut JSContext, global: &GlobalScope) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                target: EventTarget::new_inherited(),
                pending: DomRefCell::new(None),
                generation: Cell::new(0),
                reserved: DomRefCell::new(None),
                escape_timer: Cell::new(None),
            }),
            global,
        )
    }
}

// Keep the default same-origin policy across the entire embedding chain.
fn allowed(window: &Window) -> bool {
    let doc = window.Document();
    if !doc.is_fully_active() || !doc.origin().is_tuple() {
        return false;
    }
    if window.is_top_level() {
        return true;
    }
    if !doc.keyboard_map_allowed() {
        return false;
    }
    let proxy = window.window_proxy();
    let Some(frame) = proxy.frame_element() else {
        return false;
    };
    let parent = frame.owner_document();
    if !parent.keyboard_map_allowed() || parent.origin().immutable() != doc.origin().immutable() {
        return false;
    }
    if let Some(policy) = frame.GetAttribute("allow".into()) {
        for directive in policy.str().split(';') {
            let mut tokens = directive.split_ascii_whitespace();
            if tokens.next() == Some("keyboard-map") {
                let list: Vec<_> = tokens.collect();
                if !list.is_empty() && !list.iter().any(|v| matches!(*v, "*" | "'self'" | "'src'"))
                {
                    return false;
                }
            }
        }
    }
    allowed(parent.window())
}

impl KeyboardMethods<crate::DomTypeHolder> for Keyboard {
    /// <https://wicg.github.io/keyboard-lock/#dom-keyboard-lock>
    fn Lock(&self, realm: &mut CurrentRealm, key_codes: Vec<DOMString>) -> RootedPromise {
        let promise = Promise::new_in_realm(realm);
        let global = self.global();
        let window = global.as_window();
        if !window.is_top_level() || !window.Document().is_fully_active() {
            promise.reject_error(realm, Error::InvalidState(None));
            return promise;
        }
        let codes = key_codes
            .iter()
            .map(|key| {
                let label = key.str().to_string();
                let code = label.parse::<Code>().ok()?;
                (code != Code::Unidentified && code.to_string() == label).then_some(label)
            })
            .collect::<Option<Vec<_>>>();
        let generation = self.next_request();
        let receiver = Trusted::new(self);
        let result = TrustedPromise::from(&promise);
        global.task_manager().user_interaction_task_source().queue(
            task!(keyboard_lock: move |cx| {
                let keyboard = receiver.root();
                let promise = result.root(cx);
                if keyboard.generation.get() != generation {
                    promise.reject_error(cx, Error::Abort(None));
                    return;
                }
                if !keyboard.global().as_window().Document().is_fully_active() {
                    promise.reject_error(cx, Error::InvalidState(None));
                    return;
                }
                let valid = codes.is_some();
                *keyboard.reserved.borrow_mut() = codes;
                if valid {
                    promise.resolve_native(cx, &());
                } else {
                    promise.reject_error(cx, Error::InvalidAccess(None));
                }
            }),
        );
        promise
    }

    /// <https://wicg.github.io/keyboard-lock/#dom-keyboard-unlock>
    fn Unlock(&self) {
        // Unlike a competing lock request, unlock is ordered after the pending lock.
        let receiver = Trusted::new(self);
        self.global()
            .task_manager()
            .user_interaction_task_source()
            .queue(task!(keyboard_unlock: move || {
                receiver.root().reserved.borrow_mut().take();
            }));
    }

    /// <https://www.w3.org/TR/keyboard-map/#dom-keyboard-getlayoutmap>
    fn GetLayoutMap(&self, realm: &mut CurrentRealm) -> RootedPromise {
        let global = self.global();
        let window = global.as_window();
        let promise = Promise::new_in_realm(realm);
        if !allowed(window) {
            promise.reject_error(realm, Error::Security(None));
            return promise;
        }
        if let Some(pending) = self.pending.borrow().as_ref() {
            return pending.root(realm);
        }
        *self.pending.borrow_mut() = Some(promise.to_traced());
        let callback = callback_promise(
            &promise,
            self,
            global.task_manager().dom_manipulation_task_source(),
        );
        window.send_to_embedder(EmbedderMsg::GetKeyboardLayout(
            window.webview_id(),
            callback,
        ));
        promise
    }
}

type Labels = Option<Vec<(String, String)>>;
impl RoutedPromiseListener<crate::DomTypeHolder, Labels> for Keyboard {
    fn handle_response(&self, cx: &mut JSContext, response: Labels, promise: &RootedPromise) {
        let global = self.global();
        self.pending.borrow_mut().take();
        if !allowed(global.as_window()) {
            promise.reject_error(cx, Error::Security(None));
            return;
        }
        let Some(labels) = response else {
            promise.reject_error(cx, Error::NotSupported(None));
            return;
        };
        let map = KeyboardLayoutMap::new(cx, &global, labels);
        promise.resolve_native(cx, &map);
    }
}
