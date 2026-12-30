/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::codegen::Bindings::AudioWorkletGlobalScopeBinding::{
    self, AudioWorkletGlobalScopeMethods,
};
use crate::dom::bindings::codegen::Bindings::VoidFunctionBinding::VoidFunction;
use crate::dom::bindings::conversions::get_property_jsval;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::HashMapTracedValues;
use crate::dom::worklet::WorkletExecutor;
use crate::dom::workletglobalscope::{WorkletGlobalScope, WorkletGlobalScopeInit};
use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::{Heap, IsCallable, IsConstructor};
use js::jsval::{JSVal, ObjectValue, UndefinedValue};
use script_bindings::callback::{HasCallbackHolder, RootedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::interfaces::HasOrigin;
use servo_base::id::PipelineId;
use servo_url::{MutableOrigin, ServoUrl};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[dom_struct]
pub(crate) struct AudioWorkletGlobalScope {
    worklet_global: WorkletGlobalScope,
    rate: f32,
    frame: Cell<u64>,
    #[ignore_malloc_size_of = "mozjs"]
    constructors: DomRefCell<HashMapTracedValues<String, Box<Heap<JSVal>>>>,
}

impl AudioWorkletGlobalScope {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        pipeline_id: PipelineId,
        base_url: ServoUrl,
        inherited_secure_context: Option<bool>,
        executor: WorkletExecutor,
        init: &WorkletGlobalScopeInit,
        cx: &mut JSContext,
        closing: Arc<AtomicBool>,
        rate: f32,
    ) -> DomRoot<Self> {
        let global = Box::new(Self {
            worklet_global: WorkletGlobalScope::new_inherited(
                pipeline_id,
                base_url,
                inherited_secure_context,
                executor,
                init,
                closing,
            ),
            rate,
            frame: Cell::new(0),
            constructors: Default::default(),
        });
        AudioWorkletGlobalScopeBinding::Wrap::<crate::DomTypeHolder>(cx, &global.origin(), global)
    }
}

impl HasOrigin for AudioWorkletGlobalScope {
    fn origin(&self) -> MutableOrigin {
        self.upcast::<WorkletGlobalScope>().origin()
    }
}

impl AudioWorkletGlobalScopeMethods<crate::DomTypeHolder> for AudioWorkletGlobalScope {
    fn CurrentFrame(&self) -> u64 {
        self.frame.get()
    }
    fn CurrentTime(&self) -> Finite<f64> {
        Finite::wrap(self.frame.get() as f64 / self.rate as f64)
    }
    fn SampleRate(&self) -> Finite<f32> {
        Finite::wrap(self.rate)
    }

    /// <https://webaudio.github.io/web-audio-api/#dom-audioworkletglobalscope-registerprocessor>
    #[expect(unsafe_code)]
    fn RegisterProcessor(
        &self,
        cx: &mut JSContext,
        name: DOMString,
        ctor: RootedCallback<VoidFunction>,
    ) -> Fallible<()> {
        let name = String::from(name);
        if name.is_empty() || self.constructors.borrow().contains_key(&name) {
            return Err(Error::NotSupported(None));
        }
        rooted!(&in(cx) let constructor = ctor.callback_holder().get());
        if unsafe { !IsConstructor(constructor.get()) } {
            return Err(Error::Type(c"Processor is not a constructor".to_owned()));
        }
        rooted!(&in(cx) let mut prototype = UndefinedValue());
        get_property_jsval(
            cx,
            constructor.handle(),
            c"prototype",
            prototype.handle_mut(),
        )?;
        if !prototype.is_object() {
            return Err(Error::Type(c"Expected processor prototype".to_owned()));
        }
        rooted!(&in(cx) let object = prototype.to_object());
        rooted!(&in(cx) let mut process = UndefinedValue());
        get_property_jsval(cx, object.handle(), c"process", process.handle_mut())?;
        if !process.is_object() || unsafe { !IsCallable(process.to_object()) } {
            return Err(Error::Type(
                c"Processor process method is not callable".to_owned(),
            ));
        }
        let value = Box::<Heap<JSVal>>::default();
        value.set(ObjectValue(constructor.get()));
        self.constructors.borrow_mut().insert(name, value);
        Ok(())
    }
}
