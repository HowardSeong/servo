/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use super::readablestreamdefaultreader::{ReadRequest, ReadableStreamDefaultReader};
use crate::dom::bindings::codegen::Bindings::ReadableStreamBinding::ReadableStreamAsyncIteratorMethods;
use crate::dom::bindings::codegen::Bindings::ReadableStreamDefaultReaderBinding::{
    ReadableStreamDefaultReaderMethods, ReadableStreamReadResult,
};
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::promisenativehandler::{Callback, PromiseNativeHandler};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, UndefinedValue};
use js::realm::CurrentRealm;
use js::rust::HandleValue;
use script_bindings::cell::DomRefCell;
use script_bindings::reflector::{Reflector, reflect_dom_object};

/// <https://streams.spec.whatwg.org/#rs-asynciterator>
#[dom_struct]
pub(crate) struct ReadableStreamAsyncIterator {
    reflector: Reflector,
    reader: MutNullableDom<ReadableStreamDefaultReader>,
    prevent_cancel: bool,
    ongoing: DomRefCell<Option<TracedPromise>>,
}

#[derive(JSTraceable, MallocSizeOf)]
struct ContinueIteration {
    iterator: Dom<ReadableStreamAsyncIterator>,
    result: TracedPromise,
    #[ignore_malloc_size_of = "mozjs"]
    argument: Option<Box<Heap<JSVal>>>,
}

impl Callback for ContinueIteration {
    fn callback(&self, cx: &mut CurrentRealm, _: HandleValue) {
        rooted!(&in(cx) let value = self.argument.as_ref().map_or(UndefinedValue(), |v| v.get()));
        let result = self.result.root(cx);
        self.iterator
            .perform(cx, &result, self.argument.as_ref().map(|_| value.handle()));
    }
}

#[derive(JSTraceable, MallocSizeOf)]
struct FinishIteration {
    iterator: Dom<ReadableStreamAsyncIterator>,
    result: TracedPromise,
    #[ignore_malloc_size_of = "mozjs"]
    return_value: Option<Box<Heap<JSVal>>>,
    rejected: bool,
}

impl Callback for FinishIteration {
    fn callback(&self, cx: &mut CurrentRealm, value: HandleValue) {
        self.iterator.clear_if_current(&self.result);
        if self.rejected {
            self.result.reject(cx, value);
        } else if let Some(argument) = self.return_value.as_ref() {
            self.result.resolve_native(
                cx,
                &ReadableStreamReadResult {
                    done: Some(true),
                    value: Heap::boxed(argument.get()),
                },
            );
        } else {
            self.result.resolve(cx, value);
        }
    }
}

impl ReadableStreamAsyncIterator {
    pub(crate) fn new(
        cx: &mut JSContext,
        reader: &ReadableStreamDefaultReader,
        prevent_cancel: bool,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self {
                reflector: Reflector::new(),
                reader: MutNullableDom::new(Some(reader)),
                prevent_cancel,
                ongoing: Default::default(),
            }),
            &*reader.global(),
        )
    }

    pub(crate) fn finish(&self, cx: &mut JSContext) {
        if let Some(reader) = self.reader.get() {
            self.reader.set(None);
            reader.release(cx);
        }
    }

    // A pending read or cancellation must settle before the next operation,
    // even if it rejects. An omitted argument distinguishes next from return(undefined).
    fn enqueue(&self, cx: &mut JSContext, argument: Option<HandleValue>) -> RootedPromise {
        let global = self.global();
        let result = Promise::new(cx, &global);
        let previous = self
            .ongoing
            .borrow()
            .as_ref()
            .map(|promise| promise.root(cx));
        *self.ongoing.borrow_mut() = Some(result.to_traced());
        if let Some(previous) = previous.filter(|promise| promise.is_pending()) {
            let continuation = || {
                Box::new(ContinueIteration {
                    iterator: Dom::from_ref(self),
                    result: result.to_traced(),
                    argument: argument.map(|v| Heap::boxed(v.get())),
                })
            };
            let handler =
                PromiseNativeHandler::new(cx, &global, Some(continuation()), Some(continuation()));
            let mut realm = crate::realms::enter_auto_realm(cx, &*global);
            previous.append_native_handler(&mut realm.current_realm(), &handler);
        } else {
            self.perform(cx, &result, argument);
        }
        result
    }

    fn clear_if_current(&self, result: &TracedPromise) {
        let mut ongoing = self.ongoing.borrow_mut();
        if ongoing.as_ref() == Some(result) {
            *ongoing = None;
        }
    }

    // Web IDL exposes the result of a reaction to the underlying read. This
    // gives the controller a chance to refill its queue before the consumer
    // requests another chunk or cancels the stream.
    fn forward(
        &self,
        cx: &mut JSContext,
        operation: &RootedPromise,
        result: &RootedPromise,
        argument: Option<HandleValue>,
    ) {
        let global = self.global();
        let handler = |rejected| {
            Box::new(FinishIteration {
                iterator: Dom::from_ref(self),
                result: result.to_traced(),
                return_value: argument.map(|value| Heap::boxed(value.get())),
                rejected,
            })
        };
        let callbacks =
            PromiseNativeHandler::new(cx, &global, Some(handler(false)), Some(handler(true)));
        let mut realm = crate::realms::enter_auto_realm(cx, &*global);
        operation.append_native_handler(&mut realm.current_realm(), &callbacks);
    }

    fn perform(&self, cx: &mut JSContext, result: &RootedPromise, argument: Option<HandleValue>) {
        if let Some(reader) = self.reader.get() {
            let Some(value) = argument else {
                let read = Promise::new(cx, &self.global());
                rooted!(&in(cx) let request = ReadRequest::Iterator {
                    iterator: Dom::from_ref(self),
                    promise: read.to_traced(),
                });
                reader.read(cx, &request);
                self.forward(cx, &read, result, None);
                return;
            };
            let cancel = (!self.prevent_cancel).then(|| reader.Cancel(cx, value));
            self.finish(cx);
            if let Some(cancel) = cancel {
                self.forward(cx, &cancel, result, Some(value));
                return;
            }
        }
        self.clear_if_current(&result.to_traced());
        result.resolve_native(
            cx,
            &ReadableStreamReadResult {
                done: Some(true),
                value: Heap::boxed(argument.map_or(UndefinedValue(), |v| v.get())),
            },
        );
    }
}

impl ReadableStreamAsyncIteratorMethods<crate::DomTypeHolder> for ReadableStreamAsyncIterator {
    fn Next(&self, cx: &mut JSContext) -> Fallible<RootedPromise> {
        Ok(self.enqueue(cx, None))
    }
    fn Return(&self, cx: &mut JSContext, value: HandleValue) -> Fallible<RootedPromise> {
        Ok(self.enqueue(cx, Some(value)))
    }
}
