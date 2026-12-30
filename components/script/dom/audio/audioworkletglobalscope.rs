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
use js::jsapi::{Heap, IsConstructor};
use js::jsval::{JSVal, ObjectValue, UndefinedValue};
use script_bindings::callback::{HasCallbackHolder, RootedCallback};
use script_bindings::cell::DomRefCell;
use script_bindings::interfaces::HasOrigin;
use servo_base::id::PipelineId;
use servo_url::{MutableOrigin, ServoUrl};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::dom::bindings::buffer_source::create_buffer_source;
use crate::dom::bindings::transferable::Transferable;
use crate::dom::messageport::MessagePort;
use crate::realms::enter_auto_realm;
use js::jsapi::{HandleValueArray, JSObject};
use js::rust::wrappers2::{
    Call, Construct1, JS_ClearPendingException, JS_NewPlainObject, NewArrayObject,
};
use js::typedarray::Float32;
use servo_media::audio::audio_node::BlockInfo;
use servo_media::audio::block::{Block, Chunk};

type ErrorCallback = Box<dyn FnOnce(crate::dom::bindings::error::ErrorInfo) + Send>;

#[dom_struct]
pub(crate) struct AudioWorkletGlobalScope {
    worklet_global: WorkletGlobalScope,
    #[no_trace]
    #[ignore_malloc_size_of = "Callback to the owning event loop"]
    errors: DomRefCell<std::collections::HashMap<u64, ErrorCallback>>,
    in_quantum: std::cell::Cell<bool>,
    rate: f32,
    #[no_trace]
    #[ignore_malloc_size_of = "Shared with the render thread"]
    clock: Arc<std::sync::atomic::AtomicU64>,
    #[no_trace]
    #[ignore_malloc_size_of = "Shared with AudioWorklet"]
    registry: crate::dom::audioworklet::ProcessorRegistry,
    #[ignore_malloc_size_of = "mozjs"]
    instances: DomRefCell<HashMapTracedValues<u64, Box<Heap<JSVal>>>>,
    pending_port: crate::dom::bindings::root::MutNullableDom<MessagePort>,
    port: crate::dom::bindings::root::MutNullableDom<MessagePort>,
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
            in_quantum: Default::default(),
            clock: init.audio_clock.clone().expect("audio context clock"),
            registry: init.processors.clone(),
            instances: Default::default(),
            pending_port: Default::default(),
            port: Default::default(),
            constructors: Default::default(),
            errors: Default::default(),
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
    fn Port(&self) -> DomRoot<MessagePort> {
        self.port
            .get()
            .expect("audio port initialized before module evaluation")
    }
    fn CurrentFrame(&self) -> u64 {
        self.clock.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn CurrentTime(&self) -> Finite<f64> {
        Finite::wrap(self.CurrentFrame() as f64 / self.rate as f64)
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
        // The process method is looked up at invocation time. Reading it
        // during registration would run getters on the prototype.
        use crate::dom::bindings::codegen::Bindings::AudioWorkletGlobalScopeBinding::AudioParamDescriptor;
        let descriptors: Vec<AudioParamDescriptor> =
            crate::dom::bindings::conversions::get_property(
                cx,
                constructor.handle(),
                c"parameterDescriptors",
                (),
            )?
            .unwrap_or_default();
        let mut parameters = Vec::with_capacity(descriptors.len());
        let mut names = std::collections::HashSet::new();
        for desc in descriptors {
            let name = String::from(desc.name);
            if !names.insert(name.clone()) {
                return Err(Error::NotSupported(None));
            }
            if *desc.defaultValue < *desc.minValue || *desc.defaultValue > *desc.maxValue {
                return Err(Error::InvalidState(None));
            }
            parameters.push(crate::dom::audioworklet::Parameter {
                name,
                initial: *desc.defaultValue,
                min: *desc.minValue,
                max: *desc.maxValue,
                rate: desc.automationRate,
            });
        }
        if self.constructors.borrow().contains_key(&name) {
            return Err(Error::NotSupported(None));
        }
        let value = Box::<Heap<JSVal>>::default();
        value.set(ObjectValue(constructor.get()));
        self.constructors.borrow_mut().insert(name.clone(), value);
        self.registry
            .lock()
            .unwrap()
            .insert(name, (self.worklet_global.executor(), parameters));
        Ok(())
    }
}

impl AudioWorkletGlobalScope {
    pub(crate) fn attach_port(
        &self,
        cx: &mut JSContext,
        id: servo_base::id::MessagePortId,
        data: servo_constellation_traits::MessagePortImpl,
    ) {
        let port =
            MessagePort::transfer_receive(cx, self.upcast(), id, data).expect("new worklet port");
        self.port.set(Some(&port));
    }
    pub(crate) fn take_pending_port(&self) -> Option<DomRoot<MessagePort>> {
        let value = self.pending_port.get();
        self.pending_port.set(None);
        value
    }

    pub(crate) fn release(&self, id: u64) {
        self.instances.borrow_mut().remove(&id);
        self.errors.borrow_mut().remove(&id);
    }

    fn report_failure(&self, cx: &mut JSContext, id: u64) {
        rooted!(&in(cx) let mut value=UndefinedValue());
        let info =
            crate::dom::bindings::error::error_info_from_pending_exception(cx, value.handle_mut())
                .unwrap_or_default();
        #[expect(unsafe_code)]
        unsafe {
            JS_ClearPendingException(cx);
        }
        if let Some(callback) = self.errors.borrow_mut().remove(&id) {
            callback(info);
        }
        self.release(id);
    }

    #[expect(unsafe_code)]
    pub(crate) fn construct_processor(
        &self,
        cx: &mut JSContext,
        id: u64,
        name: String,
        port_id: servo_base::id::MessagePortId,
        data: servo_constellation_traits::MessagePortImpl,
        serialized: servo_constellation_traits::StructuredSerializedData,
        on_error: ErrorCallback,
    ) {
        self.errors.borrow_mut().insert(id, on_error);
        let mut realm = enter_auto_realm(cx, self);
        let cx = &mut realm.current_realm();
        let Some(constructor) = self
            .constructors
            .borrow()
            .get(&name)
            .map(|entry| entry.get())
        else {
            return;
        };
        rooted!(&in(cx) let ctor=constructor);
        let Ok(port) = MessagePort::transfer_receive(cx, self.upcast(), port_id, data) else {
            return;
        };
        rooted!(&in(cx) let mut options=UndefinedValue());
        // Blob and File are exposed to Window and Worker, not AudioWorklet.
        if serialized
            .blobs
            .as_ref()
            .is_some_and(|blobs| !blobs.is_empty())
            || crate::dom::bindings::structuredclone::read(
                cx,
                self.upcast(),
                serialized,
                options.handle_mut(),
            )
            .is_err()
        {
            self.report_failure(cx, id);
            return;
        }
        rooted_vec!(let mut args);
        args.push(options.get());
        self.pending_port.set(Some(&port));
        rooted!(&in(cx) let mut instance = std::ptr::null_mut::<JSObject>());
        let ok = unsafe {
            Construct1(
                cx,
                ctor.handle(),
                &HandleValueArray::from(&args),
                instance.handle_mut(),
            )
        };
        self.pending_port.set(None);
        if !ok {
            self.report_failure(cx, id);
            return;
        }
        self.instances
            .borrow_mut()
            .insert(id, Heap::boxed(ObjectValue(instance.get())));
    }

    pub(crate) fn in_quantum(&self) -> bool {
        self.in_quantum.get()
    }
    pub(crate) fn end_quantum(&self) {
        self.in_quantum.set(false);
    }

    pub(crate) fn render(
        &self,
        cx: &mut JSContext,
        id: u64,
        info: BlockInfo,
        inputs: Chunk,
        outputs: &mut [Block],
        parameters: Vec<(String, Vec<f32>)>,
    ) -> Result<bool, ()> {
        let mut realm = enter_auto_realm(cx, self);
        let cx = &mut realm.current_realm();
        // A delayed invocation must not write audio for a later quantum.
        if self.CurrentFrame() != info.frame.0 {
            return Err(());
        }
        self.in_quantum.set(true);
        let result = self.invoke(cx, id, inputs, outputs, parameters);
        if result.is_err() {
            self.report_failure(cx, id);
        }
        result
    }

    #[expect(unsafe_code)]
    fn invoke(
        &self,
        cx: &mut JSContext,
        id: u64,
        inputs: Chunk,
        outputs: &mut [Block],
        parameters: Vec<(String, Vec<f32>)>,
    ) -> Result<bool, ()> {
        let instance = self
            .instances
            .borrow()
            .get(&id)
            .map(|entry| entry.get())
            .ok_or(())?;
        rooted!(&in(cx) let receiver=instance);
        rooted!(&in(cx) let object=instance.to_object());
        rooted!(&in(cx) let mut process=UndefinedValue());
        get_property_jsval(cx, object.handle(), c"process", process.handle_mut())
            .map_err(|_| ())?;
        rooted_vec!(let mut args);
        let mut buffers = Vec::new();
        for (index, ports) in [inputs.blocks.as_slice(), &*outputs]
            .into_iter()
            .enumerate()
        {
            rooted_vec!(let mut js_ports);
            for port in ports {
                rooted_vec!(let mut channels);
                for channel in 0..port.chan_count() {
                    rooted!(&in(cx) let mut array=std::ptr::null_mut::<JSObject>());
                    let buffer = create_buffer_source::<Float32>(
                        cx,
                        port.data_chan(channel),
                        array.handle_mut(),
                    )?;
                    channels.push(ObjectValue(array.get()));
                    if index == 1 {
                        buffers.push(buffer);
                    }
                }
                rooted!(&in(cx) let array=unsafe{NewArrayObject(cx,&HandleValueArray::from(&channels))});
                if array.get().is_null()
                    || !unsafe { js::rust::wrappers2::JS_FreezeObject(cx, array.handle()) }
                {
                    return Err(());
                }
                js_ports.push(ObjectValue(array.get()));
            }
            rooted!(&in(cx) let array=unsafe{NewArrayObject(cx,&HandleValueArray::from(&js_ports))});
            if array.get().is_null()
                || !unsafe { js::rust::wrappers2::JS_FreezeObject(cx, array.handle()) }
            {
                return Err(());
            }
            args.push(ObjectValue(array.get()));
        }
        rooted!(&in(cx) let params=unsafe{JS_NewPlainObject(cx)});
        if params.get().is_null() {
            return Err(());
        }
        for (name, values) in parameters {
            let key: Vec<_> = name.encode_utf16().collect();
            rooted!(&in(cx) let mut array=std::ptr::null_mut::<JSObject>());
            let _buffer = create_buffer_source::<Float32>(cx, &values, array.handle_mut())?;
            rooted!(&in(cx) let value=ObjectValue(array.get()));
            if !unsafe {
                js::rust::wrappers2::JS_DefineUCProperty2(
                    cx,
                    params.handle(),
                    key.as_ptr(),
                    key.len(),
                    value.handle(),
                    js::jsapi::JSPROP_ENUMERATE as u32,
                )
            } {
                return Err(());
            }
        }
        args.push(ObjectValue(params.get()));
        rooted!(&in(cx) let mut result=UndefinedValue());
        if !unsafe {
            Call(
                cx,
                receiver.handle(),
                process.handle(),
                &HandleValueArray::from(&args),
                result.handle_mut(),
            )
        } {
            return Err(());
        }
        let mut buffers = buffers.iter();
        for port in outputs {
            for channel in 0..port.chan_count() {
                let buffer = buffers.next().ok_or(())?;
                let values = buffer.as_slice_safe(cx.no_gc()).ok_or(())?;
                let samples = port.data_chan_mut(channel);
                if values.len() != samples.len() {
                    return Err(());
                }
                samples.copy_from_slice(values);
            }
        }
        Ok(result.is_boolean() && result.to_boolean())
    }
}
