/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::dom::bindings::root::DomRoot;
use crate::dom::window::Window;
use crate::dom::worklet::{Worklet, WorkletPool};
use crate::dom::workletglobalscope::WorkletGlobalScopeType;
use dom_struct::dom_struct;
use js::context::JSContext;
use script_bindings::reflector::reflect_dom_object;
use std::rc::Rc;

use crate::dom::worklet::WorkletExecutor;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
#[derive(Clone)]
pub(crate) struct Parameter {
    pub(crate) name: String,
    pub(crate) initial: f32,
    pub(crate) min: f32,
    pub(crate) max: f32,
    pub(crate) rate: crate::dom::bindings::codegen::Bindings::AudioParamBinding::AutomationRate,
}
pub(crate) type ProcessorRegistry = Arc<Mutex<HashMap<String, (WorkletExecutor, Vec<Parameter>)>>>;

use crate::dom::bindings::codegen::Bindings::AudioWorkletBinding::AudioWorkletMethods;
use crate::dom::bindings::codegen::Bindings::MessageChannelBinding::MessageChannelMethods;
use crate::dom::bindings::root::Dom;
use crate::dom::bindings::transferable::Transferable;
use crate::dom::globalscope::GlobalScope;
use crate::dom::messagechannel::MessageChannel;
use crate::dom::messageport::MessagePort;
pub(crate) type TransferredPort = (
    servo_base::id::MessagePortId,
    servo_constellation_traits::MessagePortImpl,
);

pub(crate) fn create_channel(
    cx: &mut JSContext,
    global: &GlobalScope,
) -> (DomRoot<MessagePort>, TransferredPort) {
    let channel = MessageChannel::Constructor(cx, global, None);
    let remote = channel
        .Port2()
        .transfer(cx)
        .expect("new port cannot be detached");
    (channel.Port1(), remote)
}

impl AudioWorkletMethods<crate::DomTypeHolder> for AudioWorklet {
    fn Port(&self) -> DomRoot<MessagePort> {
        DomRoot::from_ref(&self.port)
    }
}

#[dom_struct]
pub(crate) struct AudioWorklet {
    worklet: Worklet,
    port: Dom<MessagePort>,
    #[no_trace]
    #[ignore_malloc_size_of = "Shared with the worklet thread"]
    processors: ProcessorRegistry,
    next_id: std::cell::Cell<u64>,
}

impl AudioWorklet {
    pub(crate) fn allocate_processor(
        &self,
        name: &str,
    ) -> Option<(u64, WorkletExecutor, Vec<Parameter>)> {
        let (executor, parameters) = self.processors.lock().unwrap().get(name).cloned()?;
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        Some((id, executor, parameters))
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        rate: f32,
        clock: Arc<std::sync::atomic::AtomicU64>,
    ) -> DomRoot<Self> {
        let mut init = crate::dom::workletglobalscope::WorkletGlobalScopeInit::from(window);
        init.audio_clock = Some(clock);
        let (port, remote) = create_channel(cx, window.as_global_scope());
        *init.audio_port.lock().unwrap() = Some(remote);
        reflect_dom_object(
            cx,
            Box::new(Self {
                processors: init.processors.clone(),
                port: Dom::from_ref(&port),
                next_id: Default::default(),
                worklet: Worklet::new_inherited(
                    window,
                    WorkletGlobalScopeType::Audio(rate),
                    Box::new(move || Rc::new(WorkletPool::dedicated(init))),
                ),
            }),
            window,
        )
    }
}
