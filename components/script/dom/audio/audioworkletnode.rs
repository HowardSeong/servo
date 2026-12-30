/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::audionode::{AudioNode, AudioNodeOptionsHelper};
use crate::dom::audioworkletglobalscope::AudioWorkletGlobalScope;
use crate::dom::baseaudiocontext::BaseAudioContext;
use crate::dom::bindings::codegen::Bindings::AudioNodeBinding::{
    ChannelCountMode, ChannelInterpretation,
};
use crate::dom::bindings::codegen::Bindings::AudioWorkletNodeBinding::{
    AudioWorkletNodeMethods, AudioWorkletNodeOptions,
};
use crate::dom::bindings::codegen::Bindings::BaseAudioContextBinding::BaseAudioContextMethods;
use crate::dom::bindings::error::ErrorInfo;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::errorevent::ErrorEvent;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::messageport::MessagePort;
use crate::dom::window::Window;
use crate::dom::worklet::WorkletExecutor;
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::rust::HandleObject;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_media::audio::audio_node::{AudioNodeInit, BlockInfo};
use servo_media::audio::audio_worklet_node::{
    AudioWorkletOptions, AudioWorkletProcessor, ProcessorError,
};
use servo_media::audio::block::{Block, Chunk};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

#[dom_struct]
pub(crate) struct AudioWorkletNode {
    node: AudioNode,
    port: Dom<MessagePort>,
    parameters: Dom<crate::dom::audioparammap::AudioParamMap>,
}

// Publish a realtime node after the creating script has wired its inputs.
// Otherwise the render thread can run process() midway through graph setup.
#[derive(JSTraceable, MallocSizeOf)]
struct ActivateProcessor(
    #[no_trace]
    #[ignore_malloc_size_of = "Shared flag"]
    Arc<AtomicBool>,
);

impl crate::runtime::job_queue::MicrotaskRunnable for ActivateProcessor {
    fn handler(&self, _: &mut JSContext) {
        self.0.store(true, Ordering::Release);
    }
}

struct RemoteProcessor {
    ready: Arc<AtomicBool>,
    executor: WorkletExecutor,
    id: u64,
    names: Vec<String>,
}

impl Drop for RemoteProcessor {
    fn drop(&mut self) {
        let id = self.id;
        self.executor
            .schedule_a_worklet_task(Box::new(move |_, scope| {
                if let Some(scope) = scope.downcast::<AudioWorkletGlobalScope>() {
                    scope.release(id);
                }
            }));
    }
}

impl AudioWorkletProcessor for RemoteProcessor {
    fn process(
        &mut self,
        info: BlockInfo,
        inputs: Chunk,
        outputs: &mut [Block],
        values: Vec<Vec<f32>>,
    ) -> Result<bool, ProcessorError> {
        let id = self.id;
        if !self.ready.load(Ordering::Acquire) {
            return Ok(true);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let parameters = self.names.iter().cloned().zip(values).collect();
        let mut ports: Vec<_> = outputs.iter_mut().map(Block::take).collect();
        self.executor
            .schedule_a_worklet_task(Box::new(move |cx, scope| {
                let Some(scope) = scope.downcast::<AudioWorkletGlobalScope>() else {
                    return;
                };
                if let Ok(active) = scope.render(cx, id, info, inputs, &mut ports, parameters) {
                    let _ = sender.send((active, ports));
                }
            }));
        let (active, ports) = receiver
            .recv_timeout(Duration::from_secs(1))
            .map_err(|_| ProcessorError)?;
        for (output, port) in outputs.iter_mut().zip(ports) {
            *output = port;
        }
        Ok(active)
    }
}

impl AudioWorkletNodeMethods<crate::DomTypeHolder> for AudioWorkletNode {
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        context: &BaseAudioContext,
        name: DOMString,
        options: &AudioWorkletNodeOptions,
    ) -> Fallible<DomRoot<Self>> {
        let inputs = options.numberOfInputs;
        let outputs = options.numberOfOutputs;
        let channels =
            options
                .parent
                .unwrap_or(2, ChannelCountMode::Max, ChannelInterpretation::Speakers);
        if inputs > 1024
            || outputs > 1024
            || (inputs == 0 && outputs == 0)
            || AudioNode::channel_count_check(channels.count)
        {
            return Err(Error::NotSupported(None));
        }
        let output_channels = if let Some(sizes) = &options.outputChannelCount {
            if sizes.len() != outputs as usize {
                return Err(Error::IndexSize(None));
            }
            if sizes
                .iter()
                .any(|&count| AudioNode::channel_count_check(count))
            {
                return Err(Error::NotSupported(None));
            }
            sizes.iter().map(|count| Some(*count as u8)).collect()
        } else {
            vec![
                if inputs == 1 && outputs == 1 {
                    None
                } else {
                    Some(1)
                };
                outputs as usize
            ]
        };
        let worklet = context.AudioWorklet(cx);
        let name = String::from(name);
        let (id, executor, descriptors) = worklet
            .allocate_processor(&name)
            .ok_or(Error::InvalidState(None))?;
        if id == 0 {
            // The dedicated agent receives this after every processor for the block.
            let agent = executor.clone();
            context
                .audio_context_impl()
                .lock()
                .unwrap()
                .set_quantum_end(Box::new(move || {
                    agent.schedule_a_worklet_task(Box::new(|_, scope| {
                        if let Some(scope) = scope.downcast::<AudioWorkletGlobalScope>() {
                            scope.end_quantum();
                        }
                    }));
                }));
        }
        rooted!(&in(cx) let mut value = js::jsval::UndefinedValue());
        options.to_jsval(cx, value.handle_mut());
        let serialized = crate::dom::bindings::structuredclone::write(cx, value.handle(), None)?;
        let global = context.global();
        let (port, (port_id, data)) = crate::dom::audioworklet::create_channel(cx, &global);
        // A realtime processor may be constructed before the script thread
        // has reflected its node. Queue delivery to the creating event loop.
        let target = Arc::new(Mutex::new(None::<Trusted<AudioWorkletNode>>));
        let error_target = target.clone();
        let task_source = global
            .task_manager()
            .dom_manipulation_task_source()
            .to_sendable();
        let on_error = Box::new(move |info: ErrorInfo| {
            task_source.queue(task!(processor_error: move |cx| {
                let Some(target) = error_target.lock().unwrap().take() else {
                    return;
                };
                let node = target.root();
                let event = ErrorEvent::new(
                    cx,
                    &node.global(),
                    stylo_atoms::Atom::from("processorerror"),
                    EventBubbles::DoesNotBubble,
                    EventCancelable::NotCancelable,
                    info.message.into(),
                    info.filename.into(),
                    info.lineno,
                    info.column,
                    js::rust::HandleValue::null(),
                );
                event.upcast::<Event>().fire(cx, node.upcast());
            }));
        });
        executor.schedule_a_worklet_task(Box::new(move |cx, scope| {
            if let Some(scope) = scope.downcast::<AudioWorkletGlobalScope>() {
                scope.construct_processor(cx, id, name, port_id, data, serialized, on_error);
            }
        }));
        use crate::dom::bindings::codegen::Bindings::AudioParamBinding::AutomationRate;
        use servo_media::audio::param::{ParamRate, ParamType};
        let names = descriptors.iter().map(|desc| desc.name.clone()).collect();
        let parameters = descriptors
            .iter()
            .map(|desc| {
                let key = DOMString::from(desc.name.clone());
                let initial = options
                    .parameterData
                    .as_ref()
                    .and_then(|data| data.get(&key))
                    .map_or(desc.initial, |v| **v as f32);
                (
                    initial.clamp(desc.min, desc.max),
                    desc.min,
                    desc.max,
                    if desc.rate == AutomationRate::K_rate {
                        ParamRate::KRate
                    } else {
                        ParamRate::ARate
                    },
                )
            })
            .collect();
        let ready = Arc::new(AtomicBool::new(context.is_offline()));
        if !context.is_offline() {
            crate::event_loop::script_thread::ScriptThread::await_stable_state(
                cx,
                Box::new(ActivateProcessor(ready.clone())),
            );
        }
        let init = AudioNodeInit::AudioWorkletNode(AudioWorkletOptions {
            parameters,
            inputs,
            output_channels,
            processor: Box::new(RemoteProcessor {
                ready,
                executor,
                id,
                names,
            }),
        });
        let node_id = AudioNode::generate_audio_node_id(cx, &channels, init, context);
        let parameters = crate::dom::audioparammap::AudioParamMap::new(cx, window);
        for (index, desc) in descriptors.into_iter().enumerate() {
            let param = crate::dom::audioparam::AudioParam::new(
                cx,
                window,
                context,
                node_id,
                servo_media::audio::audio_node::AudioNodeType::AudioWorkletNode,
                ParamType::Worklet(index),
                desc.rate,
                desc.initial,
                desc.min,
                desc.max,
            );
            parameters.insert(DOMString::from(desc.name), &param);
        }
        let node = reflect_dom_object_with_proto(
            cx,
            Box::new(Self {
                parameters: Dom::from_ref(&parameters),
                node: AudioNode::new_inherited(node_id, context, channels, inputs, outputs),
                port: Dom::from_ref(&port),
            }),
            window,
            proto,
        );
        *target.lock().unwrap() = Some(Trusted::new(&*node));
        Ok(node)
    }

    fn Parameters(&self) -> DomRoot<crate::dom::audioparammap::AudioParamMap> {
        DomRoot::from_ref(&self.parameters)
    }
    fn Port(&self) -> DomRoot<MessagePort> {
        DomRoot::from_ref(&self.port)
    }
    event_handler!(processorerror, GetOnprocessorerror, SetOnprocessorerror);
}
