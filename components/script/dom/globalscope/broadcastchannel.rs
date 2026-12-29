/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::JSContext;
use js::rust::{HandleObject, HandleValue};
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::reflect_dom_object_with_proto;
use servo_constellation_traits::BroadcastChannelMsg;
use uuid::Uuid;

use crate::dom::bindings::codegen::Bindings::BroadcastChannelBinding::BroadcastChannelMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::structuredclone;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;

thread_local! {
    static AGENT_ID: Uuid = Uuid::new_v4();
    static NEXT_ORDER: Cell<u64> = const { Cell::new(0) };
}

#[dom_struct]
pub(crate) struct BroadcastChannel {
    eventtarget: EventTarget,
    name: TracedDOMString,
    closed: Cell<bool>,
    #[no_trace]
    id: Uuid,
    creation_order: u64,
}

impl BroadcastChannel {
    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        name: DOMString,
    ) -> DomRoot<BroadcastChannel> {
        let channel = reflect_dom_object_with_proto(
            cx,
            Box::new(BroadcastChannel::new_inherited(name)),
            global,
            proto,
        );
        global.track_broadcast_channel(&channel);
        channel
    }

    pub(crate) fn new_inherited(name: DOMString) -> BroadcastChannel {
        BroadcastChannel {
            eventtarget: EventTarget::new_inherited(),
            name: name.traced(),
            closed: Default::default(),
            id: Uuid::new_v4(),
            creation_order: NEXT_ORDER.with(|next| next.replace(next.get() + 1)),
        }
    }

    /// The unique Id of this channel.
    /// Used for filtering out the sender from the local broadcast.
    pub(crate) fn id(&self) -> &Uuid {
        &self.id
    }

    pub(crate) fn creation_order(&self) -> u64 {
        self.creation_order
    }

    pub(crate) fn agent_id() -> Uuid {
        AGENT_ID.with(|id| *id)
    }

    /// Is this channel closed?
    pub(crate) fn closed(&self) -> bool {
        self.closed.get()
    }
}

impl BroadcastChannelMethods<crate::DomTypeHolder> for BroadcastChannel {
    /// <https://html.spec.whatwg.org/multipage/#broadcastchannel>
    fn Constructor(
        cx: &mut JSContext,
        global: &GlobalScope,
        proto: Option<HandleObject>,
        name: DOMString,
    ) -> DomRoot<BroadcastChannel> {
        BroadcastChannel::new(cx, global, proto, name)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-broadcastchannel-postmessage>
    fn PostMessage(&self, cx: &mut JSContext, message: HandleValue) -> ErrorResult {
        // An inactive sender must return before checking the channel state or
        // serializing the message, which can invoke user-defined getters.
        let global = self.global();
        if !global.is_eligible_for_messaging() {
            return Ok(());
        }

        // Step 3, if closed.
        if self.closed.get() {
            return Err(Error::InvalidState(Some(
                "Cannot post message on a closed BroadcastChannel".to_string(),
            )));
        }

        // Step 6, StructuredSerialize(message).
        let data = structuredclone::write(cx, message, None)?;

        let msg = BroadcastChannelMsg {
            source_agent: Self::agent_id(),
            origin: global.origin().immutable().clone(),
            channel_name: String::from(self.Name()),
            data,
        };

        global.schedule_broadcast(msg, &self.id);
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-broadcastchannel-name>
    fn Name(&self) -> DOMString {
        self.name.clone().root()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-broadcastchannel-close>
    fn Close(&self) {
        self.closed.set(true);
    }

    // <https://html.spec.whatwg.org/multipage/#handler-broadcastchannel-onmessageerror>
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);

    // <https://html.spec.whatwg.org/multipage/#handler-broadcastchannel-onmessage>
    event_handler!(message, GetOnmessage, SetOnmessage);
}
