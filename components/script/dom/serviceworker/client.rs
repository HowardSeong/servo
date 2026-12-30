/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::JSObject;
use js::rust::{CustomAutoRooterGuard, HandleValue};
use script_bindings::error::ErrorResult;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::root::DomRoot;
use servo_base::generic_channel::GenericSender;
use servo_base::id::ServiceWorkerId;
use servo_constellation_traits::{ServiceWorkerClient, ServiceWorkerClientFrame, ServiceWorkerMsg};
use servo_url::ServoUrl;

use crate::dom::bindings::codegen::Bindings::ClientBinding::{ClientMethods, FrameType};
use crate::dom::bindings::codegen::Bindings::MessagePortBinding::StructuredSerializeOptions;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::structuredclone;
use crate::dom::globalscope::GlobalScope;

#[dom_struct]
pub(crate) struct Client {
    reflector_: Reflector,

    /// <https://w3c.github.io/ServiceWorker/#dfn-service-worker-client-service-worker-client>
    /// Note: client concept implemented via messaging with the service worker manager.
    #[no_trace]
    swmanager_sender: GenericSender<ServiceWorkerMsg>,

    #[no_trace]
    scope_url: ServoUrl,

    #[no_trace]
    client: ServiceWorkerClient,

    #[no_trace]
    worker_id: ServiceWorkerId,
}

impl Client {
    fn new_inherited(
        swmanager_sender: GenericSender<ServiceWorkerMsg>,
        scope_url: ServoUrl,
        client: ServiceWorkerClient,
        worker_id: ServiceWorkerId,
    ) -> Client {
        Client {
            reflector_: Reflector::new(),
            swmanager_sender,
            scope_url,
            client,
            worker_id,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        swmanager_sender: GenericSender<ServiceWorkerMsg>,
        scope_url: ServoUrl,
        client: ServiceWorkerClient,
        worker_id: ServiceWorkerId,
    ) -> DomRoot<Client> {
        let is_window = !matches!(client.frame, ServiceWorkerClientFrame::Worker);
        let client = Client::new_inherited(swmanager_sender, scope_url, client, worker_id);
        if is_window {
            return DomRoot::upcast(crate::dom::windowclient::WindowClient::new(cx, global, client));
        }
        reflect_dom_object(cx, Box::new(client), global)
    }

    pub(crate) fn snapshot(&self) -> &ServiceWorkerClient {
        &self.client
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>
    fn post_message_impl(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        // Step 1: Let contextObject be this.
        // Note: we're passing the worker id in the message to track contextObject.

        // Step 2: Let sourceSettings be the contextObject’s relevant settings object.
        let global = self.reflector_.global();

        // Step 4.5.1: Let origin be sourceSettings’s origin.
        // Note: done here and passing origin along in the message.
        let origin = global.origin();

        let data = structuredclone::write(cx, message, Some(transfer))?;
        self.swmanager_sender
            .send(ServiceWorkerMsg::ForwardWorkerMessage {
                data,
                source: self.worker_id,
                url: self.scope_url.clone(),
                destination: self.client.destination.clone(),
                origin: origin.immutable().clone(),
            })
            .map_err(|_| {
                Error::Type(c"Failed to send message to service worker manager".to_owned())
            })
    }
}

impl ClientMethods<crate::DomTypeHolder> for Client {
    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage>
    fn PostMessage(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        transfer: CustomAutoRooterGuard<Vec<*mut JSObject>>,
    ) -> ErrorResult {
        self.post_message_impl(cx, message, transfer)
    }

    /// <https://w3c.github.io/ServiceWorker/#dom-client-postmessage-message-options>
    fn PostMessage_(
        &self,
        cx: &mut JSContext,
        message: HandleValue,
        options: &StructuredSerializeOptions,
    ) -> ErrorResult {
        auto_root!(&in(cx) let guard =
            options
                .transfer
                .iter()
                .map(|js| js.get())
                .collect::<Vec<_>>());
        self.post_message_impl(cx, message, guard)
    }

    /// <https://w3c.github.io/ServiceWorker/#client-url-attribute>
    fn Url(&self) -> USVString {
        USVString(self.client.url.as_str().to_owned())
    }

    /// <https://w3c.github.io/ServiceWorker/#client-frametype>
    fn FrameType(&self) -> FrameType {
        match self.client.frame {
            ServiceWorkerClientFrame::Nested => FrameType::Nested,
            ServiceWorkerClientFrame::TopLevel => FrameType::Top_level,
            ServiceWorkerClientFrame::Auxiliary => FrameType::Auxiliary,
            ServiceWorkerClientFrame::Worker => FrameType::None,
        }
    }

    fn Type(&self) -> crate::dom::bindings::codegen::Bindings::ClientsBinding::ClientType {
        use crate::dom::bindings::codegen::Bindings::ClientsBinding::ClientType;
        match self.client.frame {
            ServiceWorkerClientFrame::Worker => ClientType::Worker,
            _ => ClientType::Window,
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#client-id>
    fn Id(&self) -> DOMString {
        self.client.id.clone().into()
    }
}
