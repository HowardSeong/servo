/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::DOMRectBinding::DOMRectMethods;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::ViewTransitionBinding::{
    ViewTransitionMethods, ViewTransitionUpdateCallback,
};
use crate::dom::bindings::error::Error;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::document::{AnimationFrameCallback, Document};
use crate::dom::globalscope::GlobalScope;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use crate::dom::types::{Animation, Element, Node};
use crate::dom::viewtransitiontypeset::ViewTransitionTypeSet;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimerHandle};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use paint_api::ViewTransitionFrame;
use script_bindings::callback::{ExceptionHandling, HasCallbackHolder, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use std::cell::Cell;
use std::time::Duration;
use style::selector_parser::PseudoElement;
use style_traits::ToCss;

#[derive(JSTraceable, MallocSizeOf)]
struct Group {
    name: String,
    from: [f64; 4],
    to: [f64; 4],
}

#[derive(JSTraceable, MallocSizeOf)]
struct CapturedBounds {
    rect: [f64; 4],
    #[no_trace]
    properties: style::properties::PropertyDeclarationBlock,
}
type Bounds = std::collections::BTreeMap<String, CapturedBounds>;

#[dom_struct]
pub(crate) struct ViewTransition {
    reflector: Reflector,
    document: Dom<Document>,
    update_callback: DomRefCell<Option<TracedCallback<ViewTransitionUpdateCallback>>>,
    types: Dom<ViewTransitionTypeSet>,
    ready: TracedPromise,
    updated: TracedPromise,
    finished: TracedPromise,
    update_complete: Cell<bool>,
    skipped: Cell<bool>,
    update_timer: Cell<Option<OneshotTimerHandle>>,
    old_bounds: DomRefCell<Option<Bounds>>,
    generated_names: DomRefCell<Vec<Dom<Element>>>,
    groups: DomRefCell<Vec<Group>>,
    animation_complete: Cell<bool>,
    pending: Cell<usize>,
    done: Cell<bool>,
}

#[derive(JSTraceable, MallocSizeOf)]
struct Settlement {
    transition: Dom<ViewTransition>,
    update: bool,
    rejected: bool,
}

impl Callback for Settlement {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        let transition = &self.transition;
        if !self.update {
            transition.pending.set(transition.pending.get() - 1);
            transition.maybe_finish(cx);
            return;
        }
        transition.cancel_timer();
        if self.rejected {
            if !transition.skipped.get() {
                transition.paint(ViewTransitionFrame::Release);
            }
            transition.document.clear_view_transition(cx, transition);
            transition.done.set(true);
            if !transition.skipped.get() {
                transition.ready.reject(cx, value);
            }
            transition.updated.reject(cx, value);
            transition.finished.reject(cx, value);
            return;
        }
        transition.update_complete.set(true);
        transition.updated.resolve_native(cx, &());
        if transition.skipped.get() {
            transition.maybe_finish(cx);
        } else {
            if !transition.start_groups(cx) {
                transition.ready.reject_error(cx, Error::InvalidState(None));
                transition.skip(cx);
                return;
            }
            transition.ready.resolve_native(cx, &());
            transition.request_frame();
        }
    }
}

impl ViewTransition {
    pub(crate) fn new(
        cx: &mut JSContext,
        document: &Document,
        callback: Option<TracedCallback<ViewTransitionUpdateCallback>>,
        types: Vec<DOMString>,
    ) -> DomRoot<Self> {
        let window = document.window();
        let types = ViewTransitionTypeSet::new(cx, document, types);
        let global = window.as_global_scope();
        let ready = Promise::new(cx, global);
        let updated = Promise::new(cx, global);
        let finished = Promise::new(cx, global);
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                document: Dom::from_ref(document),
                types: Dom::from_ref(&types),
                update_callback: DomRefCell::new(callback),
                ready: ready.to_traced(),
                updated: updated.to_traced(),
                finished: finished.to_traced(),
                update_complete: Cell::new(false),
                skipped: Cell::new(false),
                update_timer: Cell::new(None),
                old_bounds: Default::default(),
                generated_names: Default::default(),
                groups: Default::default(),
                animation_complete: Cell::new(false),
                pending: Cell::new(0),
                done: Cell::new(false),
            }),
            window,
        )
    }

    pub(crate) fn type_set(&self) -> &ViewTransitionTypeSet {
        &self.types
    }

    fn observe(&self, cx: &mut CurrentRealm, promise: &Promise, update: bool) {
        let handler = |rejected| {
            Box::new(Settlement {
                transition: Dom::from_ref(self),
                update,
                rejected,
            })
        };
        let reaction = PromiseNativeHandler::new(
            cx,
            &self.global(),
            Some(handler(false)),
            Some(handler(true)),
        );
        promise.append_native_handler(cx, &reaction);
    }

    fn capture_bounds(&self, cx: &mut JSContext) -> Option<Bounds> {
        let mut bounds = Bounds::new();
        let Some(root) = self.document.GetDocumentElement() else {
            return Some(bounds);
        };
        root.style(cx);
        for node in root.upcast::<Node>().traverse_preorder(ShadowIncluding::No) {
            let Some(element) = node.downcast::<Element>() else {
                continue;
            };
            let Some(style) = element.style_without_reflow() else {
                continue;
            };
            let name = &style.get_ui().view_transition_name;
            if *name == style::values::computed::ViewTransitionName::none() {
                continue;
            }
            let mut name = name.to_css_string();
            if name == "match-element" || name == "auto" {
                if name == "auto"
                    && let Some(id) = element.get_id()
                {
                    name.clear();
                    cssparser::serialize_identifier(&format!("-ua-id-{id}"), &mut name).ok()?;
                } else {
                    // Use a transition-local identity instead of exposing a DOM address.
                    let mut nodes = self.generated_names.borrow_mut();
                    let index = nodes
                        .iter()
                        .position(|node| &**node == element)
                        .unwrap_or_else(|| {
                            nodes.push(Dom::from_ref(element));
                            nodes.len() - 1
                        });
                    name = format!("-ua-element-{index:010}");
                }
            }
            let rect = element.GetBoundingClientRect(cx);
            let bounds_rect = if element.is_document_element() {
                use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
                let window = self.document.window();
                [
                    0.,
                    0.,
                    f64::from(window.InnerWidth()),
                    f64::from(window.InnerHeight()),
                ]
            } else {
                [rect.X(), rect.Y(), rect.Width(), rect.Height()]
            };
            if bounds_rect[2] <= 0. || bounds_rect[3] <= 0. {
                continue;
            }
            use style::properties::{Importance, LonghandId, PropertyDeclarationBlock};
            let mut properties = PropertyDeclarationBlock::new();
            for property in [
                LonghandId::WritingMode,
                LonghandId::Direction,
                LonghandId::TextOrientation,
                LonghandId::MixBlendMode,
                LonghandId::ColorScheme,
                LonghandId::BackdropFilter,
            ] {
                properties.push(
                    style.computed_or_resolved_declaration(property, None),
                    Importance::Normal,
                );
            }
            if bounds
                .insert(
                    name,
                    CapturedBounds {
                        rect: bounds_rect,
                        properties,
                    },
                )
                .is_some()
            {
                return None;
            }
        }
        Some(bounds)
    }

    fn start_groups(&self, cx: &mut JSContext) -> bool {
        let Some(old) = self.old_bounds.borrow_mut().take() else {
            return false;
        };
        let Some(new) = self.capture_bounds(cx) else {
            return false;
        };
        let Some(root) = self.document.GetDocumentElement() else {
            return true;
        };
        // Build the pseudo tree in paint order before starting any animations.
        let mut pseudos = vec![PseudoElement::ViewTransition];
        let mut groups = std::collections::BTreeMap::new();
        let url = self.document.url().into_url().into();
        for name in old.keys().chain(new.keys()) {
            if groups.contains_key(name) {
                continue;
            }
            let Ok(ident) = cssparser::Parser::new(name).expect_ident().cloned() else {
                continue;
            };
            let argument = Some(style::Atom::from(ident.as_ref()));
            pseudos.push(PseudoElement::ViewTransitionGroup(argument.clone()));
            pseudos.push(PseudoElement::ViewTransitionImagePair(argument.clone()));
            if old.contains_key(name) {
                pseudos.push(PseudoElement::ViewTransitionOld(argument.clone()));
            }
            if new.contains_key(name) {
                pseudos.push(PseudoElement::ViewTransitionNew(argument));
            }
            let capture = new.get(name).unwrap_or_else(|| &old[name]);
            let mut properties = capture.properties.clone();
            let [x, y, width, height] = old.get(name).unwrap_or(capture).rect;
            let [tx, ty, tw, th] = capture.rect;
            let geometry = format!(
                "--ua-vt-width:{width}px;--ua-vt-height:{height}px;--ua-vt-transform:translate({x}px,{y}px);width:{tw}px;height:{th}px;transform:translate({tx}px,{ty}px)"
            );
            let block = style::properties::parse_style_attribute(
                &geometry,
                &url,
                None,
                self.document.quirks_mode(),
                style::stylesheets::CssRuleType::Style,
            );
            for (decl, importance) in block.declaration_importance_iter() {
                properties.push(decl.clone(), importance);
            }
            groups.insert(name.clone(), properties);
        }
        {
            let mut data = root.ensure_rare_data(cx.no_gc());
            data.transition_styles.groups = groups;
            data.transition_styles.pseudos = pseudos;
        }
        self.refresh_animations(cx, &root);
        Animation::sync_css(cx, &root);
        for (name, capture) in old {
            let Some(new_capture) = new.get(&name) else {
                continue;
            };
            if name == "root" {
                continue;
            }
            self.groups.borrow_mut().push(Group {
                name,
                from: capture.rect,
                to: new_capture.rect,
            });
        }
        true
    }

    pub(crate) fn refresh_animations(&self, cx: &mut JSContext, root: &Element) {
        let pseudos = root
            .rare_data()
            .as_ref()
            .map(|data| data.transition_styles.pseudos.clone())
            .unwrap_or_default();
        if pseudos.is_empty() {
            return;
        }
        self.document
            .window()
            .layout()
            .update_view_transition_animations(
                root.upcast::<Node>().to_trusted_node_address(),
                &pseudos,
                self.document.animation_manager().sets(),
                self.document.current_animation_timeline_value(),
                false,
            );
        self.document.update_animations_post_reflow(cx);
    }

    fn clear_groups(&self, cx: &mut JSContext) {
        self.generated_names.borrow_mut().clear();
        self.groups.borrow_mut().clear();
        let Some(root) = self.document.GetDocumentElement() else {
            return;
        };
        let pseudos =
            std::mem::take(&mut root.ensure_rare_data(cx.no_gc()).transition_styles.pseudos);
        if pseudos.is_empty() {
            return;
        }
        let sets = self.document.animation_manager().sets();
        for pseudo in pseudos {
            let key = style::animation::AnimationSetKey::new_for_pseudo(
                root.upcast::<Node>().to_opaque(),
                pseudo,
            );
            sets.cancel_all_animations_for_key(&key);
        }
        self.document.update_animations_post_reflow(cx);
        Animation::sync_css(cx, &root);
    }

    fn paint(&self, frame: ViewTransitionFrame) {
        self.paint_groups(frame, Vec::new());
    }

    fn paint_groups(
        &self,
        frame: ViewTransitionFrame,
        groups: Vec<paint_api::ViewTransitionGroup>,
    ) {
        let window = self.document.window();
        window.paint_api().view_transition(
            window.webview_id(),
            window.pipeline_id(),
            frame,
            groups,
        );
    }

    // Even a skipped transition must run its update callback exactly once.
    pub(crate) fn update(&self, cx: &mut JSContext) {
        if !self.skipped.get() {
            if let Some(bounds) = self.capture_bounds(cx) {
                *self.old_bounds.borrow_mut() = Some(bounds);
                self.paint(ViewTransitionFrame::Capture);
                self.update_timer.set(Some(self.global().schedule_callback(
                    OneshotTimerCallback::ViewTransitionTimeout(Dom::from_ref(self)),
                    Duration::from_secs(4),
                )));
            } else {
                // Duplicate names in the old state invalidate capture before
                // the update callback runs. The callback is still required.
                self.skip_with_error(cx, Error::InvalidState(None));
            }
        }
        let global = self.global();
        let mut realm = crate::realms::enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        let callback = self
            .update_callback
            .borrow_mut()
            .take()
            .map(|cb| cb.root(cx));
        let promise = if let Some(callback) = callback {
            // The updater may belong to an iframe that was detached while
            // the callback was queued. Check its realm, not the caller's.
            // SAFETY: the rooted callback keeps the JS object alive here.
            #[expect(unsafe_code)]
            let callback_global = unsafe { GlobalScope::from_object(callback.callback()) };
            let result = if callback_global.can_run_script() {
                callback.Call__(cx, ExceptionHandling::Rethrow)
            } else {
                Err(Error::Abort(None))
            };
            match result {
                Ok(promise) => promise,
                Err(error) => {
                    let result = Promise::new(cx, &global);
                    result.reject_error(cx, error);
                    result
                },
            }
        } else {
            let result = Promise::new(cx, &global);
            result.resolve_native(cx, &());
            result
        };
        self.observe(cx, &promise, true);
    }

    fn request_frame(&self) {
        self.document
            .request_animation_frame(AnimationFrameCallback::ViewTransition {
                transition: Dom::from_ref(self),
            });
    }

    pub(crate) fn tick(&self, _cx: &mut JSContext, _now: f64) {
        if self.done.get() || self.skipped.get() {
            return;
        }
        // Only the actual overlay effects hold the snapshot. Pausing or
        // seeking one must not race a separate wall-clock timeout.
        let root = self.document.GetDocumentElement();
        let running = root.as_ref().is_some_and(|root| {
            root.rare_data().as_ref().is_some_and(|data| {
                data.relevant_animations
                    .iter()
                    .any(|animation| animation.holds_view_transition())
            })
        });
        if running && let Some(root) = root {
            use style::values::computed::Size;
            let pseudos = root
                .rare_data()
                .as_ref()
                .unwrap()
                .transition_styles
                .pseudos
                .clone();
            let samples = self
                .document
                .window()
                .layout()
                .update_view_transition_animations(
                    root.upcast::<Node>().to_trusted_node_address(),
                    &pseudos,
                    self.document.animation_manager().sets(),
                    self.document.current_animation_timeline_value(),
                    true,
                );
            let mut opacity = 0.;
            let mut layers = Vec::new();
            for group in self.groups.borrow().iter() {
                layers.push(paint_api::ViewTransitionGroup {
                    from: group.from.map(|v| v as f32),
                    current: group.to.map(|v| v as f32),
                    opacity: 0.,
                });
            }
            for (pseudo, style) in samples {
                let Some(Some(atom)) = pseudo.transition_name() else {
                    continue;
                };
                let mut name = String::new();
                let _ = cssparser::serialize_identifier(&atom.to_string(), &mut name);
                if name == "root" && matches!(pseudo, PseudoElement::ViewTransitionOld(_)) {
                    opacity = style.slow_clone_opacity();
                    continue;
                }
                let Some(index) = self
                    .groups
                    .borrow()
                    .iter()
                    .position(|group| group.name == name)
                else {
                    continue;
                };
                let layer = &mut layers[index];
                match pseudo {
                    PseudoElement::ViewTransitionOld(_) => {
                        layer.opacity = style.slow_clone_opacity()
                    },
                    PseudoElement::ViewTransitionGroup(_) => {
                        if let Ok((matrix, _)) =
                            style.get_box().transform.to_transform_3d_matrix(None)
                        {
                            layer.current[0] = matrix.m41;
                            layer.current[1] = matrix.m42;
                        }
                        let position = style.get_position();
                        for (value, size) in layer.current[2..]
                            .iter_mut()
                            .zip([position.get_width(), position.get_height()])
                        {
                            if let Size::LengthPercentage(length) = size
                                && let Some(px) = length.0.to_length()
                            {
                                *value = px.px();
                            }
                        }
                    },
                    _ => {},
                }
            }
            self.paint_groups(ViewTransitionFrame::Blend(opacity), layers);
            self.request_frame();
        } else {
            self.animation_complete.set(true);
            // A waitUntil promise can outlive the visual animation.
            self.paint(ViewTransitionFrame::Release);
            let target = crate::dom::bindings::refcounted::Trusted::new(self);
            self.global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(finish_view_transition: move |cx| {
                    target.root().maybe_finish(cx);
                }));
        }
    }

    fn cancel_timer(&self) {
        if let Some(timer) = self.update_timer.take() {
            self.global().unschedule_callback(timer);
        }
    }

    pub(crate) fn timeout(&self, cx: &mut JSContext) {
        self.update_timer.set(None);
        if !self.update_complete.get() && !self.skipped.get() {
            self.skip_with_error(cx, Error::Timeout(None));
        }
    }

    pub(crate) fn skip(&self, cx: &mut JSContext) {
        self.skip_with_error(cx, Error::Abort(None));
    }

    fn skip_with_error(&self, cx: &mut JSContext, reason: Error) {
        if self.done.get() || self.skipped.replace(true) {
            return;
        }
        self.cancel_timer();
        self.old_bounds.borrow_mut().take();
        self.clear_groups(cx);
        self.paint(ViewTransitionFrame::Release);
        self.document.clear_view_transition(cx, self);
        if !self.update_complete.get() {
            self.ready.reject_error(cx, reason);
        }
        self.maybe_finish(cx);
    }

    fn maybe_finish(&self, cx: &mut JSContext) {
        if self.done.get()
            || !self.update_complete.get()
            || (!self.skipped.get() && (!self.animation_complete.get() || self.pending.get() != 0))
        {
            return;
        }
        self.done.set(true);
        self.clear_groups(cx);
        self.document.clear_view_transition(cx, self);
        self.finished.resolve_native(cx, &());
    }
}

impl ViewTransitionMethods<crate::DomTypeHolder> for ViewTransition {
    fn Types(&self) -> DomRoot<ViewTransitionTypeSet> {
        DomRoot::from_ref(&self.types)
    }
    fn Ready(&self, cx: &mut JSContext) -> RootedPromise {
        self.ready.root(cx)
    }
    fn UpdateCallbackDone(&self, cx: &mut JSContext) -> RootedPromise {
        self.updated.root(cx)
    }
    fn Finished(&self, cx: &mut JSContext) -> RootedPromise {
        self.finished.root(cx)
    }
    fn SkipTransition(&self, cx: &mut JSContext) {
        self.skip(cx);
    }
    fn WaitUntil(&self, cx: &mut CurrentRealm, promise: &Promise) {
        if !self.done.get() {
            self.pending.set(self.pending.get() + 1);
            self.observe(cx, promise, false);
        }
    }
}

// Stylo does not yet construct boxes for the transition pseudo-tree.
