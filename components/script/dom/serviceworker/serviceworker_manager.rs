/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The service worker manager persists the descriptor of any registered service workers.
//! It also stores an active workers map, which holds descriptors of running service workers.
//! If an active service worker timeouts, then it removes the descriptor entry from its
//! active_workers map

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{SendError, Sender, select, unbounded};
use fonts::{FontContext, SystemFontServiceProxy};
use net_traits::image_cache::{ImageCache, ImageCacheFactory};
use net_traits::{CoreResourceMsg, CustomResponseMediator};
use paint_api::CrossProcessPaintApi;
use servo_base::generic_channel::{self, GenericCallback, GenericSender, RoutedReceiver};
use servo_base::id::{PipelineNamespace, ServiceWorkerId, ServiceWorkerRegistrationId};
use servo_config::pref;
use servo_constellation_traits::{
    DOMMessage, Job, JobError, JobResult, JobResultValue, JobType, SWManagerSenders, ScopeThings,
    ServiceWorkerAlgorithm, ServiceWorkerAlgorithmResult, ServiceWorkerManagerFactory,
    ServiceWorkerManagerMsg, ServiceWorkerMsg, ServiceWorkerRegistrationInfo, ServiceWorkerState,
};
use servo_url::{ImmutableOrigin, ServoUrl};
use storage_traits::worker_registry::{InstalledScript, Operation};

use crate::dom::serviceworkerglobalscope::{
    ScriptSnapshot, ServiceWorkerControlMsg, ServiceWorkerGlobalScope, ServiceWorkerScriptMsg,
};
use crate::dom::serviceworkerregistration::longest_prefix_match;
use crate::event_loop::svg_font::SvgFontResolver;
use crate::runtime::script_runtime::ThreadSafeJSContext;

struct PendingRegistration {
    job: Job,
    worker: ServiceWorker,
    queued: Vec<Job>,
}

enum Message {
    FromResource(CustomResponseMediator),
    FromConstellation(Box<ServiceWorkerMsg>),
}

/// <https://w3c.github.io/ServiceWorker/#dfn-service-worker>
#[derive(Clone)]
pub(crate) struct ServiceWorker {
    /// A unique identifer.
    pub(crate) id: ServiceWorkerId,
    /// <https://w3c.github.io/ServiceWorker/#dfn-script-url>
    pub(crate) script_url: ServoUrl,
    is_module: bool,
    /// A sender to the running service worker scope.
    is_private: bool,
    pub(crate) sender: Option<Sender<ServiceWorkerScriptMsg>>,
    /// <https://w3c.github.io/ServiceWorker/#dfn-state>
    pub(crate) state: ServiceWorkerState,
}

impl ServiceWorker {
    fn client_claim(
        &self,
        scope_url: ServoUrl,
        previous_controller: Option<ServiceWorkerId>,
        nested_scopes: Vec<ServoUrl>,
    ) -> servo_constellation_traits::ServiceWorkerClaim {
        servo_constellation_traits::ServiceWorkerClaim {
            is_private: self.is_private,
            controller: net_traits::ServiceWorkerController {
                reserved_client: None,
                id: self.id,
                scope_url,
                script_url: self.script_url.clone(),
            },
            state: self.state.clone(),
            previous_controller,
            nested_scopes,
        }
    }

    fn is_active(&self) -> bool {
        matches!(self.state, ServiceWorkerState::Activating | ServiceWorkerState::Activated)
    }

    fn new(
        script_url: ServoUrl,
        is_module: bool,
        sender: Sender<ServiceWorkerScriptMsg>,
        id: ServiceWorkerId,
    ) -> ServiceWorker {
        ServiceWorker {
            id,
            script_url,
            is_module,
            sender: Some(sender),
            is_private: false,
            state: ServiceWorkerState::Parsed,
        }
    }

    /// Forward a DOM message to the running service worker scope.
    fn forward_dom_message(&self, msg: DOMMessage) -> bool {
        self.send_message(ServiceWorkerScriptMsg::ClientMessage(Box::new(msg)))
            .is_ok()
    }

    /// Send a message to the running service worker scope.
    fn send_message(
        &self,
        msg: ServiceWorkerScriptMsg,
    ) -> Result<(), SendError<ServiceWorkerScriptMsg>> {
        match &self.sender {
            Some(sender) => sender.send(msg),
            None => Err(SendError(msg)),
        }
    }
}

/// <https://w3c.github.io/ServiceWorker/#update-registration-state-algorithm>
/// target, a string (one of "installing", "waiting", and "active").
#[derive(Debug)]
enum RegistrationUpdateTarget {
    Installing,
    Waiting,
    Active,
}

struct WorkerThread {
    control_sender: Sender<ServiceWorkerControlMsg>,
    join_handle: Option<JoinHandle<()>>,
    context: ThreadSafeJSContext,
    closing: Arc<AtomicBool>,
    skip_waiting: bool,
    pending_events: std::cell::Cell<usize>,
    source: Option<Arc<Vec<u8>>>,
    imports: Arc<Vec<storage_traits::worker_registry::ImportedScript>>,
}

impl Drop for WorkerThread {
    fn drop(&mut self) {
        let _ = self.control_sender.send(ServiceWorkerControlMsg::Exit);
        self.closing.store(true, Ordering::SeqCst);
        self.context.request_interrupt_callback();
        if self
            .join_handle
            .take()
            .is_some_and(|handle| handle.join().is_err())
        {
            warn!("Failed to join on service worker thread.");
        }
    }
}

/// <https://w3c.github.io/ServiceWorker/#service-worker-registration-concept>
struct ServiceWorkerRegistration {
    /// A restored active worker starts only when an event needs it.
    dormant: Option<(ScopeThings, InstalledScript)>,
    // Each candidate has its own lifetime while the old controller keeps serving.
    threads: HashMap<ServiceWorkerId, WorkerThread>,
    after_install: Vec<Job>,
    /// A unique identifer.
    id: ServiceWorkerRegistrationId,
    /// <https://w3c.github.io/ServiceWorker/#dfn-active-worker>
    active_worker: Option<ServiceWorker>,
    /// <https://w3c.github.io/ServiceWorker/#dfn-waiting-worker>
    waiting_worker: Option<ServiceWorker>,
    /// <https://w3c.github.io/ServiceWorker/#dfn-installing-worker>
    installing_worker: Option<ServiceWorker>,
}

impl ServiceWorkerRegistration {
    fn is_idle(&self, id: ServiceWorkerId) -> bool {
        self.threads
            .get(&id)
            .is_none_or(|thread| thread.pending_events.get() == 0)
    }

    fn worker_by_id(&self, id: ServiceWorkerId) -> Option<&ServiceWorker> {
        [
            self.active_worker.as_ref(),
            self.waiting_worker.as_ref(),
            self.installing_worker.as_ref(),
        ]
        .into_iter()
        .flatten()
        .find(|worker| worker.id == id)
    }

    pub(crate) fn new() -> ServiceWorkerRegistration {
        ServiceWorkerRegistration {
            dormant: None,
            threads: HashMap::new(),
            after_install: Vec::new(),
            id: ServiceWorkerRegistrationId::new(),
            active_worker: None,
            waiting_worker: None,
            installing_worker: None,
        }
    }

    fn note_worker_thread(
        &mut self,
        id: ServiceWorkerId,
        join_handle: JoinHandle<()>,
        control_sender: Sender<ServiceWorkerControlMsg>,
        context: ThreadSafeJSContext,
        closing: Arc<AtomicBool>,
    ) {
        self.threads.insert(
            id,
            WorkerThread {
                join_handle: Some(join_handle),
                control_sender,
                context,
                closing,
                skip_waiting: false,
                pending_events: Default::default(),
                source: None,
                imports: Arc::default(),
            },
        );
    }

    /// <https://w3c.github.io/ServiceWorker/#get-newest-worker-algorithm>
    fn get_newest_worker(&self) -> Option<ServiceWorker> {
        self.installing_worker
            .as_ref()
            .or(self.waiting_worker.as_ref())
            .or(self.active_worker.as_ref())
            .cloned()
    }

    /// <https://w3c.github.io/ServiceWorker/#update-registration-state>
    fn update_registration_state(
        &mut self,
        target: RegistrationUpdateTarget,
        worker: Option<ServiceWorker>,
    ) {
        match target {
            RegistrationUpdateTarget::Active => {
                self.active_worker = worker;
            },
            RegistrationUpdateTarget::Waiting => {
                self.waiting_worker = worker;
            },
            RegistrationUpdateTarget::Installing => {
                self.installing_worker = worker;
            },
        }

        // TODO: queue registration update tasks.
    }

    /// <https://w3c.github.io/ServiceWorker/#activate>
    fn activate(
        &mut self,
        scope: ServoUrl,
        constellation_sender: GenericSender<ServiceWorkerManagerMsg>,
    ) {
        // Step 1: If registration’s waiting worker is null, abort these steps.
        if self.waiting_worker.is_none() {
            return;
        }

        let previous_controller = self.active_worker.as_ref().map(|worker| worker.id);
        // Step 2: If registration’s active worker is not null, then:
        if let Some(active_worker) = self.active_worker.as_mut() {
            // Step 2.1: Terminate registration’s active worker.
            self.threads.remove(&active_worker.id);
            self.dormant = None;

            // Step 2.2: Run the Update Worker State algorithm passing registration’s active worker and "redundant" as the arguments.
            update_worker_state(
                active_worker,
                ServiceWorkerState::Redundant,
                constellation_sender.clone(),
            );
        }

        // Step 3: Run the Update Registration State algorithm passing registration,
        // "active"
        // and registration’s waiting worker as the arguments.
        let waiting_worker = self.waiting_worker.take();
        self.update_registration_state(RegistrationUpdateTarget::Active, waiting_worker);

        // Step 4: Run the Update Registration State algorithm passing registration,
        // "waiting"
        // and null as the arguments.
        self.update_registration_state(RegistrationUpdateTarget::Waiting, None);

        // Step 5: Run the Update Worker State algorithm
        // passing registration’s active worker
        // and "activating" as the arguments.
        if let Some(active_worker) = self.active_worker.as_mut() {
            update_worker_state(
                active_worker,
                ServiceWorkerState::Activating,
                constellation_sender.clone(),
            );
        }

        // Step 6: Let matchedClients be a list of service worker clients
        // whose creation URL matches registration’s storage key
        // and registration’s scope url.
        // TODO.

        // Step 7: For each client of matchedClients,
        // queue a task on client’s responsible event loop,
        // using the DOM manipulation task source,
        // to run the following substeps:
        // TODO.

        // Step 8: Replace the controller of existing clients before the activate
        // event. Unlike clients.claim(), this never claims uncontrolled windows.
        if let Some(previous) = previous_controller
            && let Some(worker) = self.active_worker.as_ref()
        {
            let claim = worker.client_claim(scope, Some(previous), Vec::new());
            let _ = constellation_sender.send(ServiceWorkerManagerMsg::ClaimClients(claim, None));
        }

        // Step 9: Let activeWorker be registration’s active worker.
        // TODO.

        // Step 10: If the result of running the Should Skip Event algorithm with activeWorker
        // and "activate" is false, then:
        // TODO.
        // Step 10.1. If the result of running the Run Service Worker algorithm
        // with activeWorker is not failure, then:
        // TODO.: Currently done in `handle_update_job` but should be done here as well.
        // It is roughly implemented in `update_serviceworker` but not fully spec-conforming
        // Step 10.1.1. Queue a task task on activeWorker’s event loop using
        // the DOM manipulation task source to run the following steps:
        if let Some(ref active_worker) = self.active_worker &&
            active_worker
                .send_message(ServiceWorkerScriptMsg::ActivateEvent)
                .is_err()
        {
            warn!("Failed to send activate event to service worker");
        }
        // Complete activation once the event and all its extensions have settled.
    }
}

/// A structure managing all registrations and workers for a given origin.
pub struct ServiceWorkerManager {
    is_private: bool,
    registry: Option<GenericCallback<Operation>>,
    /// <https://w3c.github.io/ServiceWorker/#dfn-scope-to-registration-map>
    registrations: HashMap<ServoUrl, ServiceWorkerRegistration>,
    // Unregistered scopes no longer match navigations. Their existing clients
    // still dispatch to the original controller, even if the scope is reused.
    retiring: HashMap<ServiceWorkerId, (ServoUrl, ServiceWorkerRegistration)>,
    // Never expose an unvalidated worker through scope matching.
    pending: HashMap<ServoUrl, PendingRegistration>,
    // own sender to send messages here
    own_sender: GenericSender<ServiceWorkerMsg>,
    /// Sender of messages to the constellation.
    constellation_sender: GenericSender<ServiceWorkerManagerMsg>,
    // receiver to receive messages from constellation
    own_port: RoutedReceiver<ServiceWorkerMsg>,
    // to receive resource messages
    resource_receiver: RoutedReceiver<CustomResponseMediator>,
    /// A shared [`FontContext`] to use for all service workers spawned by this [`ServiceWorkerManager`].
    font_context: Arc<FontContext>,
    /// Image factory used to provide each service worker with their own image cache.
    image_cache_factory: Arc<dyn ImageCacheFactory>,
    /// A shared [`CrossProcessPaintApi`] to use for all service workers spawned by this [`ServiceWorkerManager`].
    paint_api: CrossProcessPaintApi,
}

impl ServiceWorkerManager {
    fn new(
        is_private: bool,
        registry: Option<GenericCallback<Operation>>,
        own_sender: GenericSender<ServiceWorkerMsg>,
        constellation_sender: GenericSender<ServiceWorkerManagerMsg>,
        from_constellation_receiver: RoutedReceiver<ServiceWorkerMsg>,
        resource_port: RoutedReceiver<CustomResponseMediator>,
        font_context: Arc<FontContext>,
        paint_api: CrossProcessPaintApi,
        image_cache_factory: Arc<dyn ImageCacheFactory>,
    ) -> ServiceWorkerManager {
        // Install a pipeline-namespace in the current thread.
        PipelineNamespace::auto_install();

        ServiceWorkerManager {
            is_private,
            registry,
            registrations: HashMap::new(),
            retiring: HashMap::new(),
            pending: HashMap::new(),
            own_sender,
            constellation_sender,
            own_port: from_constellation_receiver,
            resource_receiver: resource_port,
            font_context,
            paint_api,
            image_cache_factory,
        }
    }

    fn restore(&mut self, template: ScopeThings) {
        if !serviceworker_enabled() || self.is_private {
            return;
        }
        let Some(registry) = &self.registry else {
            return;
        };
        let Some((tx, rx)) = generic_channel::channel() else {
            return;
        };
        if registry.send(Operation::Read(tx)).is_err() {
            return;
        }
        let Ok(records) = rx.recv() else { return };
        for record in records {
            if record.scope.origin() != template.init.origin
                || record.url.origin() != template.init.origin
                || !template.init.origin.is_potentially_trustworthy()
            {
                continue;
            }
            let mut things = template.clone();
            things.script_url = record.url.clone();
            things.is_module = record.is_module;
            things.init.worker_id = servo_base::id::WorkerId::new();
            #[cfg(feature = "devtools")]
            {
                things.worker_id = things.init.worker_id;
            }
            let mut registration = ServiceWorkerRegistration::new();
            registration.active_worker = Some(ServiceWorker {
                id: ServiceWorkerId::new(),
                script_url: record.url.clone(),
                is_module: record.is_module,
                sender: None,
                is_private: false,
                state: ServiceWorkerState::Activated,
            });
            let scope = record.scope.clone();
            registration.dormant = Some((things, record));
            self.registrations.insert(scope, registration);
        }
    }

    fn registration_for_worker(
        &self,
        scope: &ServoUrl,
        id: ServiceWorkerId,
    ) -> Option<&ServiceWorkerRegistration> {
        self.registrations
            .get(scope)
            .filter(|r| r.worker_by_id(id).is_some())
            .or_else(|| {
                self.retiring
                    .get(&id)
                    .filter(|(url, _)| url == scope)
                    .map(|(_, r)| r)
            })
    }

    fn wake(&mut self, id: ServiceWorkerId) {
        let Some((scope, registration)) = self
            .registrations
            .iter_mut()
            .chain(self.retiring.values_mut().map(|(url, r)| (&*url, r)))
            .find(|(_, registration)| {
                registration.dormant.is_some()
                    && registration
                        .active_worker
                        .as_ref()
                        .is_some_and(|worker| worker.id == id)
            })
        else {
            return;
        };
        let Some((things, source)) = registration.dormant.take() else {
            return;
        };
        let image_cache = self.image_cache_factory.create(
            things.webview_id,
            things.init.pipeline_id,
            &self.paint_api,
            Arc::new(SvgFontResolver::new(self.font_context.clone())),
        );
        let main_script = Arc::new(source.source.clone());
        let imports = Arc::new(source.imports.clone());
        let (mut worker, join_handle, control_sender, context, closing) = update_serviceworker(
            registration.id,
            self.own_sender.clone(),
            scope.clone(),
            things,
            self.font_context.clone(),
            image_cache,
            id,
            Some(source),
            None,
        );
        registration.note_worker_thread(id, join_handle, control_sender, context, closing);
        let thread = registration.threads.get_mut(&id).unwrap();
        thread.source = Some(main_script);
        thread.imports = imports;
        worker.state = ServiceWorkerState::Activated;
        registration.active_worker = Some(worker);
    }

    pub(crate) fn get_matching_scope(&self, load_url: &ServoUrl) -> Option<ServoUrl> {
        self.registrations
            .keys()
            .filter(|scope| longest_prefix_match(scope, load_url))
            .max_by_key(|scope| scope.as_str().len())
            .cloned()
    }

    fn handle_message(&mut self) {
        while let Ok(message) = self.receive_message() {
            let should_continue = match message {
                Message::FromConstellation(msg) => self.handle_message_from_constellation(*msg),
                Message::FromResource(msg) => self.handle_message_from_resource(msg),
            };
            if !should_continue {
                for registration in self.registrations.drain() {
                    // Signal shut-down, and join on the thread.
                    drop(registration);
                }
                break;
            }
        }
    }

    fn handle_message_from_resource(&mut self, mediator: CustomResponseMediator) -> bool {
        let mediator = match mediator {
            CustomResponseMediator::MatchController { load_url, reply } => {
                let controller = self.get_matching_scope(&load_url).and_then(|scope_url| {
                    let worker = self.registrations.get(&scope_url)?.active_worker.as_ref()?;
                    if !serviceworker_enabled() || worker.state != ServiceWorkerState::Activated {
                        return None;
                    }
                    Some(net_traits::ServiceWorkerController {
                        reserved_client: Some(uuid::Uuid::new_v4()),
                        id: worker.id,
                        scope_url,
                        script_url: worker.script_url.clone(),
                    })
                });
                let _ = reply.send(controller);
                return true;
            },
            CustomResponseMediator::Fetch(mediator) => mediator,
        };
        self.wake(mediator.controller);
        if serviceworker_enabled()
            && let Some((worker, thread)) = self.registrations.values().chain(self.retiring.values().map(|(_, r)| r)).find_map(|registration| {
                let worker = registration.active_worker.as_ref()?;
                if worker.id != mediator.controller { return None; }
                Some((worker, registration.threads.get(&worker.id)?))
            })
            && mediator.request.origin == net_traits::request::Origin::Origin(worker.script_url.origin())
            && (matches!(mediator.client, net_traits::ServiceWorkerFetchClient::Existing(_))
                || worker.script_url.origin() == mediator.request.url.url().origin())
            // clients.claim() can dispatch controllerchange while an
            // activation extension still depends on a client request.
            && worker.is_active()
        {
            if let Err(SendError(ServiceWorkerScriptMsg::Response(request))) =
                worker.send_message(ServiceWorkerScriptMsg::Response(mediator))
            {
                let _ = request.response_chan.send(Err(()));
            } else {
                // Track waitUntil and response consumption independently.
                thread.pending_events.set(thread.pending_events.get() + 2);
            }
            return true;
        }
        let _ = mediator.response_chan.send(Ok(None));
        true
    }

    fn receive_message(&mut self) -> generic_channel::ReceiveResult<Message> {
        select! {
            recv(self.own_port) -> result_msg => generic_channel::to_receive_result::<ServiceWorkerMsg>(result_msg).map(|msg| Message::FromConstellation(Box::new(msg))),
            recv(self.resource_receiver) -> result_msg => generic_channel::to_receive_result::<CustomResponseMediator>(result_msg).map(Message::FromResource),
        }
    }

    fn handle_message_from_constellation(&mut self, msg: ServiceWorkerMsg) -> bool {
        match msg {
            ServiceWorkerMsg::Timeout(_scope) => {
                // TODO: https://w3c.github.io/ServiceWorker/#terminate-service-worker
            },
            ServiceWorkerMsg::ServiceWorkerUpdateFound(registration_id) => {
                for registration in self.registrations.values() {
                    for thread in registration.threads.values() {
                        let _ = thread.control_sender.send(
                            ServiceWorkerControlMsg::ServiceWorkerUpdateFound(registration_id),
                        );
                    }
                }
            },
            ServiceWorkerMsg::ClientExited => {
                for (&id, (scope, registration)) in &self.retiring {
                    if registration.is_idle(id) {
                        self.check_controlled_clients(scope.clone(), id, None);
                    }
                }
                let scopes: Vec<_> = self
                    .registrations
                    .iter()
                    .filter(|(_, registration)| registration.waiting_worker.is_some())
                    .map(|(scope, _)| scope.clone())
                    .collect();
                for scope in scopes {
                    self.try_activate_registration(scope);
                }
            },
            ServiceWorkerMsg::EventSettled(scope, id) => {
                if let Some(thread) = self
                    .registration_for_worker(&scope, id)
                    .and_then(|registration| registration.threads.get(&id))
                {
                    let remaining = thread.pending_events.get() - 1;
                    thread.pending_events.set(remaining);
                    if remaining == 0 {
                        if self.retiring.contains_key(&id) {
                            self.check_controlled_clients(scope, id, None);
                        } else {
                            self.try_activate_registration(scope);
                        }
                    }
                }
            },
            ServiceWorkerMsg::NoControlledClients(scope, active, None) => {
                if self
                    .retiring
                    .get(&active)
                    .is_some_and(|(url, r)| url == &scope && r.is_idle(active))
                    && let Some((_, mut registration)) = self.retiring.remove(&active)
                {
                    for worker in [
                        &mut registration.active_worker,
                        &mut registration.waiting_worker,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        update_worker_state(
                            worker,
                            ServiceWorkerState::Redundant,
                            self.constellation_sender.clone(),
                        );
                    }
                }
            },
            ServiceWorkerMsg::NoControlledClients(scope, active, Some(waiting)) => {
                // A new event, update or unregister may have raced the client query.
                if let Some(registration) = self.registrations.get_mut(&scope)
                    && registration.active_worker.as_ref().is_some_and(|worker| {
                        worker.id == active && worker.state == ServiceWorkerState::Activated
                    })
                    && registration
                        .waiting_worker
                        .as_ref()
                        .is_some_and(|worker| worker.id == waiting)
                    && registration.is_idle(active)
                {
                    registration.activate(scope, self.constellation_sender.clone());
                }
            },
            ServiceWorkerMsg::SkipWaiting(scope, id) => {
                if let Some(thread) = self
                    .registrations
                    .get_mut(&scope)
                    .and_then(|registration| registration.threads.get_mut(&id))
                {
                    thread.skip_waiting = true;
                    self.try_activate_registration(scope);
                }
            },
            ServiceWorkerMsg::ForwardDOMMessage(msg, scope_url) => {
                if msg.origin == scope_url.origin() {
                    self.wake(msg.target);
                }
                if msg.origin == scope_url.origin()
                    && let Some(registration) = self.registration_for_worker(&scope_url, msg.target)
                    && let Some(worker) = registration.worker_by_id(msg.target)
                    && let Some(thread) = registration.threads.get(&msg.target)
                    && worker.forward_dom_message(msg)
                {
                    thread.pending_events.set(thread.pending_events.get() + 1);
                }
            },
            ServiceWorkerMsg::QueryClients(scope, id, include_uncontrolled, reply) => {
                if self
                    .registration_for_worker(&scope, id)
                    .and_then(|registration| registration.worker_by_id(id))
                    .is_none()
                    || self
                        .constellation_sender
                        .send(ServiceWorkerManagerMsg::QueryClients(
                            scope.origin(),
                            self.is_private,
                            (!include_uncontrolled).then_some(id),
                            reply.clone(),
                        ))
                        .is_err()
                {
                    let _ = reply.send(Vec::new());
                }
            },
            ServiceWorkerMsg::ClaimClients(scope, id, reply) => {
                let Some(worker) = self
                    .registrations
                    .get(&scope)
                    .and_then(|registration| registration.active_worker.as_ref())
                    .filter(|worker| worker.id == id && worker.is_active())
                else {
                    let _ = reply.send(false);
                    return true;
                };
                let nested_scopes = self
                    .registrations
                    .keys()
                    .filter(|key| **key != scope && key.as_str().starts_with(scope.as_str()))
                    .cloned()
                    .collect();
                let claim = worker.client_claim(scope, None, nested_scopes);
                if self
                    .constellation_sender
                    .send(ServiceWorkerManagerMsg::ClaimClients(
                        claim,
                        Some(reply.clone()),
                    ))
                    .is_err()
                {
                    let _ = reply.send(false);
                }
            },
            ServiceWorkerMsg::ScriptEvaluated(scope, id, result) => {
                self.finish_startup(scope, id, result);
            },
            ServiceWorkerMsg::InstallSettled(scope, id, failed, imports) => {
                self.install_settled(scope, id, failed, imports);
            },
            ServiceWorkerMsg::ActivationSettled(scope, id) => {
                if let Some(registration) = self.registrations.get_mut(&scope)
                    && let Some(worker) = registration.active_worker.as_mut()
                    && worker.id == id
                    && worker.state == ServiceWorkerState::Activating
                {
                    if let Some(thread) = registration.threads.get_mut(&id)
                        && let Some(source) = &thread.source
                        && let Some(registry) = &self.registry
                    {
                        let record = InstalledScript {
                            is_module: worker.is_module,
                            scope: scope.clone(),
                            imports: thread.imports.as_ref().clone(),
                            url: worker.script_url.clone(),
                            source: source.as_ref().clone(),
                        };
                        if !generic_channel::channel().is_some_and(|(tx, rx)| {
                            registry.send(Operation::Save(record, tx)).is_ok()
                                && matches!(rx.recv(), Ok(true))
                        }) {
                            warn!("Failed to persist activated service worker");
                        }
                    }
                    update_worker_state(
                        worker,
                        ServiceWorkerState::Activated,
                        self.constellation_sender.clone(),
                    );
                    self.try_activate_registration(scope);
                }
            },
            ServiceWorkerMsg::FinishInstall(worker_id) => {
                // Find the relevant worker in the registration map.
                let mut url = None;
                for (scope_url, registration) in self.registrations.iter() {
                    if let Some(worker) = &registration.waiting_worker &&
                        worker.id == worker_id
                    {
                        url = Some(scope_url.clone());
                        break;
                    }
                }
                if let Some(url) = url {
                    // <https://w3c.github.io/ServiceWorker/#install>
                    // Now that the waiting condition of step 21 has been met,
                    // we can continue.
                    // Step 22: Invoke Try Activate with registration.
                    self.try_activate_registration(url);
                }
            },
            ServiceWorkerMsg::ForwardWorkerMessage {
                destination,
                data,
                url,
                source,
                origin,
            } => {
                let Some(registration) = self.registration_for_worker(&url, source) else {
                    warn!("No registration found for scope URL when forwarding message to worker.");
                    return true;
                };
                let Some(worker) = registration.worker_by_id(source) else {
                    return true;
                };
                let script_url = worker.script_url.clone();
                if destination
                    .send(ServiceWorkerAlgorithmResult::MessageFromWorker {
                        message: data,
                        source,
                        scope_url: url,
                        script_url,
                        origin,
                    })
                    .is_err()
                {
                    warn!("Failed to forward message from worker to script.");
                }
            },
            ServiceWorkerMsg::HandleAlgorithm(algorithm) => match algorithm {
                ServiceWorkerAlgorithm::StartRegister(job) => {
                    self.handle_register_job(job);
                },
                ServiceWorkerAlgorithm::Unregister(job) => {
                    self.handle_unregister_job(job);
                },
                ServiceWorkerAlgorithm::MatchServiceWorkerRegistration {
                    storage_key,
                    client_url,
                    result_handler,
                } => {
                    self.handle_match_registration(storage_key, client_url, result_handler);
                },
            },
            ServiceWorkerMsg::Exit => return false,
            ServiceWorkerMsg::SetNetworkOnlineState(online) => {
                for registration in self.registrations.values() {
                    for worker in [
                        &registration.active_worker,
                        &registration.waiting_worker,
                        &registration.installing_worker,
                    ] {
                        let Some(worker) = worker else { continue };
                        if worker
                            .send_message(ServiceWorkerScriptMsg::SetNetworkOnlineState(online))
                            .is_err()
                        {
                            warn!("Failed to send network online state to service worker.");
                        }
                    }
                }
            },
        }
        true
    }

    /// <https://w3c.github.io/ServiceWorker/#try-activate>
    fn try_activate_registration(&mut self, url: ServoUrl) {
        if let Some(registration) = self.registrations.get_mut(&url) {
            // Step 1: If registration’s waiting worker is null, return.
            if registration.waiting_worker.is_none() {
                return;
            }

            // Step 2: If registration’s active worker is not null and registration’s active worker’s state is "activating", return.
            if let Some(active_worker) = registration.active_worker.as_ref() &&
                active_worker.state == ServiceWorkerState::Activating
            {
                return;
            }

            // Step 3: Invoke Activate with registration if either of the following is true:
            // - registration’s active worker is null.
            // - The result of running Service Worker Has No Pending Events with registration’s active worker is true,
            // and no service worker client is using registration
            // or registration’s waiting worker’s skip waiting flag is set.
            let skip = registration
                .waiting_worker
                .as_ref()
                .and_then(|worker| registration.threads.get(&worker.id))
                .is_some_and(|thread| thread.skip_waiting);
            if registration.active_worker.is_none() || skip {
                registration.activate(url, self.constellation_sender.clone());
                return;
            }
            let active = registration.active_worker.as_ref().unwrap().id;
            if !registration.is_idle(active) {
                return;
            }
            let waiting = registration.waiting_worker.as_ref().unwrap().id;
            self.check_controlled_clients(url, active, Some(waiting));
        }
    }

    fn check_controlled_clients(
        &self,
        url: ServoUrl,
        active: ServiceWorkerId,
        waiting: Option<ServiceWorkerId>,
    ) {
        let sender = self.own_sender.clone();
        let origin = url.origin();
        if let Ok(reply) =
            GenericCallback::<Vec<servo_constellation_traits::ServiceWorkerClient>>::new(
                move |result| {
                    if matches!(result, Ok(clients) if clients.is_empty()) {
                        let _ = sender.send(ServiceWorkerMsg::NoControlledClients(
                            url.clone(),
                            active,
                            waiting,
                        ));
                    }
                },
            )
        {
            let _ = self
                .constellation_sender
                .send(ServiceWorkerManagerMsg::QueryClients(
                    origin,
                    self.is_private,
                    Some(active),
                    reply,
                ));
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#unregister>
    fn handle_unregister_job(&mut self, job: Job) {
        if let Some(pending) = self.pending.get_mut(&job.scope_url) {
            pending.queued.push(job);
            return;
        }
        if let Some(registration) = self.registrations.get_mut(&job.scope_url)
            && registration.installing_worker.is_some()
        {
            registration.after_install.push(job);
            return;
        }

        // Step 1: Let registration be the result of running Get Registration given job’s storage key and job’s scope url.
        if self.registrations.contains_key(&job.scope_url)
            && let Some(registry) = &self.registry
            && !generic_channel::channel().is_some_and(|(tx, rx)| {
                registry
                    .send(Operation::Remove(job.scope_url.clone(), tx))
                    .is_ok()
                    && matches!(rx.recv(), Ok(true))
            })
        {
            let _ = job
                .client
                .send(ServiceWorkerAlgorithmResult::Job(JobResult::RejectPromise(
                    JobError::TypeError,
                )));
            return;
        }
        let Some(registration) = self.registrations.remove(&job.scope_url) else {
            // Step 2: If registration is null, then:
            // Step 2.1: Invoke Resolve Job Promise with job and false.
            if job
                .client
                .send(ServiceWorkerAlgorithmResult::Job(
                    JobResult::ResolvePromise(JobResultValue::Unregister(false)),
                ))
                .is_err()
            {
                warn!("Failed to send unregister result to script.");
            }
            // Step 2.2: Invoke Finish Job with job and abort these steps.
            // TODO: Finish Job.
            return;
        };

        // Step 3: Remove registration map[(registration’s storage key, job’s scope url)].
        // Note: done by removing the registration from the map above.

        // Step 4: Invoke Resolve Job Promise with job and true.
        if job
            .client
            .send(ServiceWorkerAlgorithmResult::Job(
                JobResult::ResolvePromise(JobResultValue::Unregister(true)),
            ))
            .is_err()
        {
            warn!("Failed to send unregister result to script.");
        }

        // Step 5: Invoke Try Clear Registration with registration.
        if let Some(active) = registration.active_worker.as_ref() {
            let id = active.id;
            let idle = registration.is_idle(id);
            self.retiring
                .insert(id, (job.scope_url.clone(), registration));
            if idle {
                self.check_controlled_clients(job.scope_url, id, None);
            }
        }

        // Step 6: Invoke Finish Job with job.
        // TODO: Finish Job.
    }

    /// <https://w3c.github.io/ServiceWorker/#match-service-worker-registration>
    fn handle_match_registration(
        &self,
        storage_key: ImmutableOrigin,
        client_url: ServoUrl,
        result_handler: GenericCallback<ServiceWorkerAlgorithmResult>,
    ) {
        // Step 1: Run the following steps atomically.
        // Note: done using the channel from which this message was received.

        // Steps 2–8. Match the longest serialized scope, including its query.
        let matching_scope = self
            .get_matching_scope(&client_url)
            .filter(|scope| scope.origin() == storage_key);
        let Some(matching_scope) = matching_scope else {
            if result_handler
                .send(ServiceWorkerAlgorithmResult::MatchServiceWorkerRegistration(None))
                .is_err()
            {
                warn!("Failed to send match registration result to script.");
            }
            return;
        };

        // Step 9: Return the result of running Get Registration given storage key and matchingScope.
        let registration = self.registrations.get(&matching_scope);
        let info = registration.and_then(|registration| {
            // The registration is observable while the initial script loads.
            // Expose its identity without populating the installing slot yet.
            let script_url = registration
                .get_newest_worker()
                .map(|worker| worker.script_url)
                .or_else(|| {
                    self.pending
                        .get(&matching_scope)
                        .map(|pending| pending.job.script_url.clone())
                })?;
            Some(ServiceWorkerRegistrationInfo {
                scope_url: matching_scope,
                script_url,
                storage_key,
                id: registration.id,
                installing_worker: registration
                    .installing_worker
                    .as_ref()
                    .map(|worker| worker.id),
                waiting_worker: registration
                    .waiting_worker
                    .as_ref()
                    .map(|worker| (worker.id, worker.script_url.clone())),
                active_worker: registration
                    .active_worker
                    .as_ref()
                    .map(|worker| (worker.id, worker.script_url.clone(), worker.state.clone())),
            })
        });
        if result_handler
            .send(ServiceWorkerAlgorithmResult::MatchServiceWorkerRegistration(info))
            .is_err()
        {
            warn!("Failed to send match registration result to script.");
        }
    }

    /// <https://w3c.github.io/ServiceWorker/#register-algorithm>
    fn handle_register_job(&mut self, job: Job) {
        if let Some(pending) = self.pending.get_mut(&job.scope_url) {
            pending.queued.push(job);
            return;
        }
        if let Some(registration) = self.registrations.get_mut(&job.scope_url)
            && registration.installing_worker.is_some()
        {
            registration.after_install.push(job);
            return;
        }

        // Step 1: If the result of running potentially trustworthy origin with the origin of job’s script url as the argument is Not Trusted, then:
        if !job.script_url.origin().is_potentially_trustworthy() {
            // Step 1.1: Invoke Reject Job Promise with job and "SecurityError" DOMException.
            if job
                .client
                .send(ServiceWorkerAlgorithmResult::Job(JobResult::RejectPromise(
                    JobError::SecurityError,
                )))
                .is_err()
            {
                warn!("Failed to send reject job promise result to script.");
            }

            // TODO Step 1.2: Invoke Finish Job with job and abort these steps.
            // TODO: Finish Job.
            return;
        }

        // Step 2: If job’s script url’s origin and job’s referrer’s origin are not same origin, then:
        // Step 3: If job’s scope url’s origin and job’s referrer’s origin are not same origin, then:
        // Note: both steps done in one conditional.
        if job.script_url.origin() != job.referrer.origin() ||
            job.scope_url.origin() != job.referrer.origin()
        {
            // Step 2.1: Invoke Reject Job Promise with job and "SecurityError" DOMException
            if job
                .client
                .send(ServiceWorkerAlgorithmResult::Job(JobResult::RejectPromise(
                    JobError::SecurityError,
                )))
                .is_err()
            {
                warn!("Failed to send reject job promise result to script.");
            }

            // TODO Step 2.2: Invoke Finish Job with job and abort these steps.
            return;
        }

        // Step 4: Let registration be the result of running Get Registration given job’s storage key and job’s scope url.
        if let Some(registration) = self.registrations.get(&job.scope_url) {
            // Step 5: If registration is not null, then:

            // Step 5.1: Let newestWorker be the result of running the Get Newest Worker algorithm passing registration as the argument.
            let newest_worker = registration.get_newest_worker();

            // step 5.2: If newestWorker is not null,
            // job’s script url equals newestWorker’s script url,
            // job’s worker type equals newestWorker’s type,
            // and job’s update via cache mode’s value equals registration’s update via cache mode, then:
            if job.job_type != JobType::Update
                && newest_worker.is_some()
                && newest_worker.as_ref().unwrap().script_url == job.script_url
                && job.scope_things.as_ref().is_some_and(|things| {
                    things.is_module == newest_worker.as_ref().unwrap().is_module
                })
            {
                // TODO: Check cache mode.

                // Step 5.2.1: Invoke Resolve Job Promise with job and registration.
                let client = job.client.clone();
                let _ = client.send(ServiceWorkerAlgorithmResult::Job(
                    JobResult::ResolvePromise(JobResultValue::Register(
                        ServiceWorkerRegistrationInfo {
                            scope_url: job.scope_url.clone(),
                            script_url: job.script_url.clone(),
                            storage_key: job.storage_key.clone(),
                            id: registration.id,
                            installing_worker: registration
                                .installing_worker
                                .as_ref()
                                .map(|worker| worker.id),
                            waiting_worker: registration
                                .waiting_worker
                                .as_ref()
                                .map(|worker| (worker.id, worker.script_url.clone())),
                            active_worker: registration
                                .active_worker
                                .as_ref()
                                .map(|worker| (worker.id, worker.script_url.clone(), worker.state.clone())),
                        },
                    )),
                ));

                // Step 5.2.2: Invoke Finish Job with job and abort these steps.
                // TODO: Finish Job.
                return;
            }
        } else {
            if job.job_type == JobType::Update {
                let _ =
                    job.client
                        .send(ServiceWorkerAlgorithmResult::Job(JobResult::RejectPromise(
                            JobError::TypeError,
                        )));
                return;
            }
            // Step 6: Else
            // Step 6.1: Invoke Set Registration algorithm with job’s storage key, job’s scope url, and job’s update via cache mode.
            let new_registration = ServiceWorkerRegistration::new();
            self.registrations
                .insert(job.scope_url.clone(), new_registration);
        }
        // Step 7: Invoke Update algorithm passing job as the argument.
        self.handle_update_job(job);
    }

    /// <https://www.w3.org/TR/service-workers/#install>
    fn install(&mut self, job: Job, mut new_worker: ServiceWorker) {
        // Step 3. Set registration’s update via cache mode to job’s update via cache mode.
        // TODO

        // Step 5: Run the Update Worker State algorithm
        // passing registration’s installing worker and "installing" as the arguments.
        // Note: running now so that the worker passed to the registration below is in the right state.
        // TODO: review how workers are passed around and mutated in this module.
        update_worker_state(
            &mut new_worker,
            ServiceWorkerState::Installing,
            self.constellation_sender.clone(),
        );

        let (registration_id, installing_worker_id, waiting_worker_id, active_worker_id) = {
            let Some(registration) = self.registrations.get_mut(&job.scope_url) else {
                error!("Registration should exist when installing a worker.");
                return;
            };

            // Step 4: Run the Update Registration State algorithm passing registration, "installing" and worker as the arguments.
            registration.update_registration_state(
                RegistrationUpdateTarget::Installing,
                Some(new_worker.clone()),
            );
            (
                registration.id,
                registration
                    .installing_worker
                    .as_ref()
                    .map(|worker| worker.id),
                registration
                    .waiting_worker
                    .as_ref()
                    .map(|worker| (worker.id, worker.script_url.clone())),
                registration
                    .active_worker
                    .as_ref()
                    .map(|worker| (worker.id, worker.script_url.clone(), worker.state.clone())),
            )
        };

        // Step 6. Invoke Resolve Job Promise with job and registration
        let client = job.client.clone();
        if client
            .send(ServiceWorkerAlgorithmResult::Job(
                JobResult::ResolvePromise(JobResultValue::Register(
                    ServiceWorkerRegistrationInfo {
                        scope_url: job.scope_url.clone(),
                        storage_key: job.storage_key.clone(),
                        script_url: job.script_url.clone(),
                        id: registration_id,
                        installing_worker: installing_worker_id,
                        waiting_worker: waiting_worker_id,
                        active_worker: active_worker_id,
                    },
                )),
            ))
            .is_err()
        {
            warn!("Failed to send resolve job promise result to script.");
        }

        // Step 7. Let settingsObjects be all environment settings
        // objects whose origin is registration’s scope url’s origin.
        // Step 8. For each settingsObject of settingsObjects,
        // queue a task on settingsObject’s responsible event loop in the
        // DOM manipulation task source to run the following steps:
        if self
            .constellation_sender
            .send(ServiceWorkerManagerMsg::UpdateFound {
                is_private: self.is_private,
                registration_id,
                origin: new_worker.script_url.origin(),
            })
            .is_err()
        {
            error!("Failed to send UpdateFound message to constellation.");
        }

        // Step 9. Let installingWorker be registration’s installing worker.
        //
        // That's set to new_worker instead.

        // Step 10. If the result of running the Should Skip Event algorithm
        // with installingWorker and "install" is false, then:
        // TODO
        // Step 10.1. Let forceBypassCache be true if job’s
        // force bypass cache flag is set, and false otherwise.
        // TODO
        // Step 10.2. If the result of running the Run Service Worker algorithm
        // with installingWorker and forceBypassCache is failure, then:
        // TODO
        // Step 10.3. Else:
        // Step 10.3.1. Queue a task task on installingWorker’s event loop
        // using the DOM manipulation task source to run the following steps:
        // If task is discarded, set installFailed to true.
        if new_worker
            .send_message(ServiceWorkerScriptMsg::InstallEvent)
            .is_err()
        {
            self.install_settled(job.scope_url, new_worker.id, true, Vec::new());
        }
    }

    fn install_settled(
        &mut self,
        scope: ServoUrl,
        id: ServiceWorkerId,
        failed: bool,
        imports: Vec<storage_traits::worker_registry::ImportedScript>,
    ) {
        let Some(registration) = self.registrations.get_mut(&scope) else {
            return;
        };
        let Some(mut new_worker) = registration
            .installing_worker
            .as_ref()
            .filter(|worker| worker.id == id)
            .cloned()
        else {
            return;
        };
        let queued = std::mem::take(&mut registration.after_install);
        if failed {
            update_worker_state(
                &mut new_worker,
                ServiceWorkerState::Redundant,
                self.constellation_sender.clone(),
            );
            registration.update_registration_state(RegistrationUpdateTarget::Installing, None);
            registration.threads.remove(&id);
            if registration.get_newest_worker().is_none() {
                self.registrations.remove(&scope);
            }
            self.resume_jobs(queued);
            return;
        }

        if let Some(mut waiting) = registration.waiting_worker.take() {
            registration.threads.remove(&waiting.id);
            update_worker_state(
                &mut waiting,
                ServiceWorkerState::Redundant,
                self.constellation_sender.clone(),
            );
        }
        registration.threads.get_mut(&id).unwrap().imports = Arc::new(imports);
        // Step 19: Run the Update Worker State algorithm
        // passing registration’s waiting worker and "installed" as the arguments.
        // Note: running here so the worker passed to the registration below is in the right state.
        update_worker_state(
            &mut new_worker,
            ServiceWorkerState::Installed,
            self.constellation_sender.clone(),
        );

        // Step 17: Run the Update Registration State algorithm passing registration,
        // "waiting" and registration’s installing worker as the arguments.
        registration.update_registration_state(RegistrationUpdateTarget::Waiting, Some(new_worker));

        // Step 18: Run the Update Registration State algorithm passing registration, "installing" and null as the arguments.
        registration.update_registration_state(RegistrationUpdateTarget::Installing, None);

        // Step 20: Wait for all the tasks queued by Update Worker State invoked in this algorithm to have executed.
        // Note: the algorithm will continue in the handler for the ServiceWorkerMsg::FinishInstall message.

        // Step 21. Invoke Try Activate with registration.
        self.try_activate_registration(scope);
        self.resume_jobs(queued);
    }

    /// <https://w3c.github.io/ServiceWorker/#update>
    fn handle_update_job(&mut self, job: Job) {
        // Step 1: Get registation
        let (job, new_worker) =
            if let Some(registration) = self.registrations.get_mut(&job.scope_url) {
                // Step 3.
                let newest_worker = registration.get_newest_worker();

                // Step 4.
                // An explicit update must still target the latest script. A register
                // job may deliberately change the script URL at the same scope.
                if job.job_type == JobType::Update
                    && let Some(worker) = &newest_worker
                    && worker.script_url != job.script_url
                {
                    let _ = job.client.send(ServiceWorkerAlgorithmResult::Job(
                        JobResult::RejectPromise(JobError::TypeError),
                    ));
                    return;
                }

                let mut scope_things = job
                    .scope_things
                    .clone()
                    .expect("Update job should have scope things.");

                if job.job_type == JobType::Update
                    && let Some(worker) = &newest_worker
                {
                    scope_things.is_module = worker.is_module;
                }
                let image_cache = self.image_cache_factory.create(
                    scope_things.webview_id,
                    scope_things.init.pipeline_id,
                    &self.paint_api,
                    Arc::new(SvgFontResolver::new(self.font_context.clone())),
                );

                let previous = newest_worker.as_ref().and_then(|worker| {
                    if worker.script_url != job.script_url
                        || worker.is_module != scope_things.is_module
                    {
                        return None;
                    }
                    registration
                        .threads
                        .get(&worker.id)
                        .and_then(|thread| {
                            Some(ScriptSnapshot {
                                source: thread.source.clone()?,
                                imports: thread.imports.clone(),
                            })
                        })
                        .or_else(|| {
                            registration
                                .dormant
                                .as_ref()
                                .map(|(_, record)| ScriptSnapshot {
                                    source: Arc::new(record.source.clone()),
                                    imports: Arc::new(record.imports.clone()),
                                })
                        })
                });
                // Very roughly steps 5 to 18.
                // TODO: implement all steps precisely.
                let (mut new_worker, join_handle, control_sender, context, closing) =
                    update_serviceworker(
                        registration.id,
                        self.own_sender.clone(),
                        job.scope_url.clone(),
                        scope_things,
                        self.font_context.clone(),
                        image_cache,
                        ServiceWorkerId::new(),
                        None,
                        previous,
                    );

                new_worker.is_private = self.is_private;
                // Since we've just started the worker thread, ensure we can shut it down later.
                registration.note_worker_thread(
                    new_worker.id,
                    join_handle,
                    control_sender,
                    context,
                    closing,
                );

                (job, new_worker)
            } else {
                // Step 2
                let _ =
                    job.client
                        .send(ServiceWorkerAlgorithmResult::Job(JobResult::RejectPromise(
                            JobError::TypeError,
                        )));
                return;
            };
        // Keep processing other scopes while the worker loads its main script.
        self.pending.insert(
            job.scope_url.clone(),
            PendingRegistration {
                job,
                worker: new_worker,
                queued: Vec::new(),
            },
        );
    }

    fn finish_startup(
        &mut self,
        scope: ServoUrl,
        id: ServiceWorkerId,
        result: Result<Option<Vec<u8>>, JobError>,
    ) {
        if !self
            .pending
            .get(&scope)
            .is_some_and(|pending| pending.worker.id == id)
        {
            return;
        }
        let PendingRegistration {
            job,
            worker,
            queued,
        } = self.pending.remove(&scope).unwrap();
        let Some(registration) = self.registrations.get_mut(&scope) else {
            return;
        };
        match result {
            Ok(Some(source)) => {
                registration.threads.get_mut(&id).unwrap().source = Some(Arc::new(source));
                self.install(job, worker);
            },
            Ok(None) => {
                registration.threads.remove(&id);
                // Reuse the same-script registration result without installing a candidate.
                let mut unchanged = job;
                unchanged.job_type = JobType::Register;
                self.handle_register_job(unchanged);
            },
            Err(error) => {
                registration.threads.remove(&id);
                if registration.get_newest_worker().is_none() {
                    self.registrations.remove(&scope);
                }
                let _ =
                    job.client
                        .send(ServiceWorkerAlgorithmResult::Job(JobResult::RejectPromise(
                            error,
                        )));
            },
        }
        self.resume_jobs(queued);
    }

    fn resume_jobs(&mut self, queued: Vec<Job>) {
        for next in queued {
            if next.job_type == JobType::Unregister {
                self.handle_unregister_job(next);
            } else {
                self.handle_register_job(next);
            }
        }
    }
}

/// <https://w3c.github.io/ServiceWorker/#update-worker-state>
fn update_worker_state(
    worker: &mut ServiceWorker,
    state: ServiceWorkerState,
    constellation_sender: GenericSender<ServiceWorkerManagerMsg>,
) {
    // Step 1: Assert: state is not "parsed".
    debug_assert!(!matches!(state, ServiceWorkerState::Parsed));

    // Step 2: Set worker’s state to state.
    worker.state = state.clone();

    // Step 3: Let settingsObjects be all environment settings objects whose origin is worker’s script url’s origin.
    // Step 4: For each settingsObject of settingsObjects, queue a task on settingsObject’s responsible event loop.
    // Note: task will be queued to all pipelines for the script origin by the constellation.
    let origin = worker.script_url.origin();
    if constellation_sender
        .send(ServiceWorkerManagerMsg::UpdateWorkerState {
            is_private: worker.is_private,
            worker_id: worker.id,
            state,
            origin,
        })
        .is_err()
    {
        error!("Failed to send UpdateWorkerState message to constellation.");
    }
}

/// <https://w3c.github.io/ServiceWorker/#update-algorithm>
fn update_serviceworker(
    registration_id: ServiceWorkerRegistrationId,
    own_sender: GenericSender<ServiceWorkerMsg>,
    scope_url: ServoUrl,
    mut scope_things: ScopeThings,
    font_context: Arc<FontContext>,
    image_cache: Arc<dyn ImageCache>,
    worker_id: ServiceWorkerId,
    installed_source: Option<InstalledScript>,
    previous_source: Option<ScriptSnapshot>,
) -> (
    ServiceWorker,
    JoinHandle<()>,
    Sender<ServiceWorkerControlMsg>,
    ThreadSafeJSContext,
    Arc<AtomicBool>,
) {
    let (sender, receiver) = unbounded();
    #[cfg(feature = "devtools")]
    let devtools_receiver = {
        use devtools_traits::{DevtoolsPageInfo, ScriptToDevtoolsControlMsg};

        let (devtools_sender, devtools_receiver) = generic_channel::channel().unwrap();

        scope_things.init.from_devtools_sender = Some(devtools_sender);

        if let Some(ref chan) = scope_things.devtools_chan &&
            let Some(ref sender) = scope_things.init.from_devtools_sender
        {
            let page_info = DevtoolsPageInfo {
                title: format!("Service Worker for {}", scope_things.script_url),
                url: scope_things.script_url.clone(),
                is_top_level_global: false,
                is_service_worker: true,
            };
            let _ = chan.send(ScriptToDevtoolsControlMsg::NewGlobal(
                (
                    scope_things.browsing_context_id,
                    scope_things.init.pipeline_id,
                    Some(scope_things.worker_id),
                    scope_things.webview_id,
                ),
                sender.clone(),
                page_info,
            ));
        }

        Some(devtools_receiver)
    };

    #[cfg(not(feature = "devtools"))]
    let devtools_receiver = None;

    let (control_sender, control_receiver) = unbounded();
    let (context_sender, context_receiver) = unbounded();
    let closing = Arc::new(AtomicBool::new(false));

    let join_handle = ServiceWorkerGlobalScope::run_serviceworker_scope(
        registration_id,
        scope_things.clone(),
        sender.clone(),
        receiver,
        devtools_receiver,
        own_sender,
        scope_url,
        control_receiver,
        context_sender,
        closing.clone(),
        font_context,
        image_cache,
        worker_id,
        installed_source,
        previous_source,
    );

    let context = context_receiver
        .recv()
        .expect("Couldn't receive a context for worker.");

    (
        ServiceWorker::new(
            scope_things.script_url,
            scope_things.is_module,
            sender,
            worker_id,
        ),
        join_handle,
        control_sender,
        context,
        closing,
    )
}

impl ServiceWorkerManagerFactory for ServiceWorkerManager {
    fn create(
        sw_senders: SWManagerSenders,
        origin: ImmutableOrigin,
        image_cache_factory: Arc<dyn ImageCacheFactory>,
    ) {
        let (resource_chan, resource_port) = generic_channel::channel().unwrap();

        let SWManagerSenders {
            is_private,
            registry,
            restore,
            constellation_sender,
            resource_threads,
            own_sender,
            receiver,
            system_font_service_sender,
            paint_api,
        } = sw_senders;

        let from_constellation = receiver.route_preserving_errors();
        let resource_port = resource_port.route_preserving_errors();
        let _ = resource_threads
            .core_thread
            .send(CoreResourceMsg::NetworkMediator(resource_chan, origin));

        let font_context = Arc::new(FontContext::new(
            SystemFontServiceProxy::new(&system_font_service_sender),
            paint_api.clone(),
            resource_threads,
        ));

        let swmanager_thread = move || {
            let mut manager = ServiceWorkerManager::new(
                is_private,
                registry,
                own_sender,
                constellation_sender,
                from_constellation,
                resource_port,
                font_context,
                paint_api,
                image_cache_factory,
            );
            if let Some(template) = restore {
                manager.restore(*template);
            }
            manager.handle_message()
        };
        if thread::Builder::new()
            .name("SvcWorkerManager".to_owned())
            .spawn(swmanager_thread)
            .is_err()
        {
            warn!("ServiceWorkerManager thread spawning failed");
        }
    }
}

pub(crate) fn serviceworker_enabled() -> bool {
    pref!(dom_serviceworker_enabled)
}
