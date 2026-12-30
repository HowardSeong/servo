/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::AnimationBinding::AnimationMethods;
use crate::dom::bindings::codegen::Bindings::AnimationEffectBinding::{
    FillMode, PlaybackDirection,
};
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
use crate::dom::types::{Animation, AnimationEffect, Element, KeyframeEffect, Node};
use crate::dom::viewtransitiontypeset::ViewTransitionTypeSet;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimerHandle};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use script_bindings::callback::{ExceptionHandling, HasCallbackHolder, TracedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::{Dom, DomRoot};
use script_bindings::str::DOMString;
use std::cell::Cell;
use std::time::Duration;
use style_traits::ToCss;

#[derive(JSTraceable, MallocSizeOf)]
struct Group {
    animation: Dom<Animation>,
    from: [f64; 4],
    to: [f64; 4],
}

#[derive(JSTraceable, MallocSizeOf)]
struct CapturedBounds([f64; 4]);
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
    start: Cell<Option<f64>>,
    duration_ms: Cell<f64>,
    update_timer: Cell<Option<OneshotTimerHandle>>,
    old_bounds: DomRefCell<Option<Bounds>>,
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
                transition.paint(Some(1.));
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
                start: Cell::new(None),
                duration_ms: Cell::new(250.),
                update_timer: Cell::new(None),
                old_bounds: Default::default(),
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
            let name = name.to_css_string();
            if name == "match-element" {
                continue;
            }
            let rect = element.GetBoundingClientRect(cx);
            if rect.Width() <= 0. || rect.Height() <= 0. {
                continue;
            }
            if bounds
                .insert(
                    name,
                    CapturedBounds([rect.X(), rect.Y(), rect.Width(), rect.Height()]),
                )
                .is_some()
            {
                return None;
            }
        }
        Some(bounds)
    }

    fn start_groups(&self, cx: &mut JSContext) -> bool {
        let duration = group_duration(&self.document).unwrap_or(250.);
        self.duration_ms.set(duration);
        let Some(old) = self.old_bounds.borrow_mut().take() else {
            return false;
        };
        let Some(new) = self.capture_bounds(cx) else {
            return false;
        };
        let Some(root) = self.document.GetDocumentElement() else {
            return true;
        };
        for (name, CapturedBounds(from)) in old {
            let Some(&CapturedBounds(to)) = new.get(&name) else {
                continue;
            };
            let window = self.document.window();
            let effect = KeyframeEffect::new(cx, window);
            effect.set_view_transition_frames(&self.document, &root, &name, from, to);
            let timing = effect.upcast::<AnimationEffect>();
            timing.set_css_timing(
                0.,
                Some(duration / 1000.),
                1.,
                FillMode::Both,
                PlaybackDirection::Normal,
            );
            let animation = Animation::Constructor(cx, window, None, Some(timing), None);
            if animation.Play(cx).is_ok() {
                self.groups.borrow_mut().push(Group {
                    animation: Dom::from_ref(&animation),
                    from,
                    to,
                });
            }
        }
        true
    }

    fn clear_groups(&self, cx: &mut JSContext) {
        let groups = std::mem::take(&mut *self.groups.borrow_mut());
        for group in groups {
            group.animation.Cancel(cx);
        }
    }

    fn paint(&self, progress: Option<f32>) {
        let window = self.document.window();
        let groups = self
            .groups
            .borrow()
            .iter()
            .filter_map(|group| {
                let fraction = group.animation.GetEffect()?.sample_progress()?;
                Some(paint_api::ViewTransitionGroup {
                    from: group.from.map(|v| v as f32),
                    current: std::array::from_fn(|i| {
                        (group.from[i] + (group.to[i] - group.from[i]) * fraction) as f32
                    }),
                })
            })
            .collect();
        window.paint_api().view_transition(
            window.webview_id(),
            window.pipeline_id(),
            progress,
            groups,
        );
    }

    // Even a skipped transition must run its update callback exactly once.
    pub(crate) fn update(&self, cx: &mut JSContext) {
        if !self.skipped.get() {
            if let Some(bounds) = self.capture_bounds(cx) {
                *self.old_bounds.borrow_mut() = Some(bounds);
                self.paint(None);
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

    pub(crate) fn tick(&self, _cx: &mut JSContext, now: f64) {
        if self.done.get() || self.skipped.get() {
            return;
        }
        let start = self.start.get().unwrap_or(now);
        self.start.set(Some(start));
        if now - start < self.duration_ms.get() {
            self.paint(Some(((now - start) / self.duration_ms.get()) as f32));
            self.request_frame();
        } else {
            self.animation_complete.set(true);
            // A waitUntil promise can outlive the visual animation.
            self.paint(Some(1.));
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
        self.paint(Some(1.));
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
// Parse the universal group duration from inline author sheets with the
// CSS tokenizer, leaving unrelated rules and nested at-rules untouched.
fn group_duration(document: &Document) -> Option<f64> {
    use cssparser::{
        AtRuleParser, ParseError, Parser, ParserState, QualifiedRuleParser, StyleSheetParser, Token,
    };
    use style::properties::{LonghandId, PropertyId, parse_style_attribute};
    use style::stylesheets::CssRuleType;
    struct Rules;
    impl<'i> AtRuleParser<'i> for Rules {
        type Prelude = ();
        type AtRule = &'i str;
        type Error = ();
    }
    impl<'i> QualifiedRuleParser<'i> for Rules {
        type Prelude = ();
        type QualifiedRule = &'i str;
        type Error = ();
        fn parse_prelude(&mut self, input: &mut Parser<'i>) -> Result<(), ParseError<()>> {
            input.expect_colon()?;
            input.expect_colon()?;
            input.expect_function_matching("view-transition-group")?;
            input.parse_nested_block(|args| Ok(args.expect_delim('*')?))?;
            input.expect_exhausted()?;
            Ok(())
        }
        fn parse_block(
            &mut self,
            _: (),
            _: &ParserState,
            input: &mut Parser<'i>,
        ) -> Result<&'i str, ParseError<()>> {
            let start = input.position();
            while input.next().is_ok() {}
            Ok(input.slice_from(start))
        }
    }
    let mut duration = None;
    let url = document.url().into_url().into();
    for node in document
        .upcast::<Node>()
        .traverse_preorder(ShadowIncluding::No)
    {
        if !node.is::<crate::dom::htmlstyleelement::HTMLStyleElement>() {
            continue;
        }
        let text = node.child_text_content();
        let view = text.str();
        let mut parser = Parser::new(&view);
        for rule in StyleSheetParser::new(&mut parser, &mut Rules).flatten() {
            let block =
                parse_style_attribute(rule, &url, None, document.quirks_mode(), CssRuleType::Style);
            let mut value = String::new();
            let property = PropertyId::NonCustom(LonghandId::AnimationDuration.into());
            if block.property_value_to_css(&property, &mut value).is_err() {
                continue;
            }
            if let Ok(Token::Dimension { value, unit, .. }) = Parser::new(&value).next() {
                duration = Some(
                    f64::from(*value)
                        * if unit.eq_ignore_ascii_case("s") {
                            1000.
                        } else {
                            1.
                        },
                );
            }
        }
    }
    duration
}
