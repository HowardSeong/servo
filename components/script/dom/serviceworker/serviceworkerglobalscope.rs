/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, after};
#[cfg(feature = "devtools")]
use devtools_traits::DevtoolScriptControlMsg;
use dom_struct::dom_struct;
use fonts::FontContext;
use js::context::{JSContext, RawJSContext};
use js::jsapi::JS_AddInterruptCallback;
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use mime::Mime;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::image_cache::ImageCache;
use net_traits::request::{
    CredentialsMode, Destination, InsecureRequestsPolicy, ParserMetadata, RedirectMode, Referrer,
    RequestBuilder,
};
use net_traits::{CustomResponseRequest, Metadata, NetworkError};
use rand::random;
use script_bindings::interfaces::HasOrigin;
use servo_base::generic_channel::{GenericReceiver, GenericSend, GenericSender, RoutedReceiver};
use servo_base::id::{
    BrowsingContextId, PipelineId, ScriptEventLoopId, ServiceWorkerId, ServiceWorkerRegistrationId,
    WebViewId,
};
use servo_config::pref;
use servo_constellation_traits::{
    JobError, ScopeThings, ServiceWorkerMsg, WorkerGlobalScopeInit, WorkerScriptLoadOrigin,
};
use servo_url::{MutableOrigin, ServoUrl};
use style::thread_state::{self, ThreadState};

use crate::dom::abstractworkerglobalscope::{WorkerEventLoopMethods, run_worker_event_loop};
use crate::dom::bindings::codegen::Bindings::ServiceWorkerGlobalScopeBinding;
use crate::dom::bindings::codegen::Bindings::ServiceWorkerGlobalScopeBinding::ServiceWorkerGlobalScopeMethods;
use crate::dom::bindings::codegen::Bindings::WorkerBinding::WorkerType;
use crate::dom::bindings::codegen::UnionTypes::ClientOrServiceWorkerOrMessagePort;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::structuredclone;
use crate::dom::bindings::trace::CustomTraceable;
use crate::dom::bindings::utils::define_all_exposed_interfaces;
use crate::dom::client::Client;
use crate::dom::csp::Violation;
#[cfg(feature = "devtools")]
use crate::dom::debugger::debuggerglobalscope::DebuggerGlobalScope;
use crate::dom::dedicatedworkerglobalscope::AutoWorkerReset;
use crate::dom::event::Event;
use crate::dom::extendableevent::{ExtendableEvent, LifecycleEvent};
use crate::dom::extendablemessageevent::ExtendableMessageEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::serviceworker::installevent::InstallEvent;
use crate::dom::serviceworker::serviceworkerregistration::ServiceWorkerRegistration;
#[cfg(feature = "webgpu")]
use crate::dom::webgpu::identityhub::IdentityHub;
use crate::dom::worker::TrustedWorkerAddress;
use crate::dom::workerglobalscope::{
    WorkerDebuggerGlobalScope, WorkerDevtoolsControlMsg, WorkerGlobalScope,
};
use crate::dom::{CookieStore, EventBubbles, EventCancelable};
use crate::dom::htmlscriptelement::SCRIPT_JS_MIMES;
use crate::fetch::fetch::{CspViolationsProcessor, load_whole_resource};
use crate::messaging::{CommonScriptMsg, ScriptEventLoopSender};
use crate::realms::enter_auto_realm;
use crate::runtime::script_runtime::{IntroductionType, Runtime, ThreadSafeJSContext};
use crate::scripting::fetching_options::ScriptFetchOptions;
use crate::scripting::script_execution::{RethrowErrors, ScriptOptions};
use crate::tasks::task_queue::{QueuedTask, QueuedTaskConversion, TaskQueue};

/// Messages used to control service worker event loop
#[derive(MallocSizeOf)]
pub(crate) enum ServiceWorkerScriptMsg {
    /// Message common to all workers
    CommonWorker(CommonScriptMsg),
    ClientMessage(Box<servo_constellation_traits::DOMMessage>),
    /// Message to request a custom response by the service worker
    Response(CustomResponseRequest),
    /// Wake-up call from the task queue.
    WakeUp,
    /// Message to set online state on service worker
    SetNetworkOnlineState(bool),
    /// Fire the installevent on self
    InstallEvent,
    /// Fire the activateevent on self
    ActivateEvent,
}

impl QueuedTaskConversion for ServiceWorkerScriptMsg {
    fn pipeline_id(&self) -> Option<PipelineId> {
        // Workers always return None, since the pipeline_id is only used to check for document activity,
        // and this check does not apply to worker event-loops.
        None
    }

    fn into_queued_task(self) -> Option<QueuedTask> {
        let script_msg = match self {
            ServiceWorkerScriptMsg::CommonWorker(script_msg) => script_msg,
            _ => return None,
        };
        let (event_category, task, pipeline_id, task_source) = match script_msg {
            CommonScriptMsg::Task(category, boxed, pipeline_id, task_source) => {
                (category, boxed, pipeline_id, task_source)
            },
            _ => return None,
        };
        Some(QueuedTask {
            worker: None,
            event_category,
            task,
            pipeline_id,
            task_source,
        })
    }

    fn from_queued_task(queued_task: QueuedTask) -> Self {
        let script_msg = CommonScriptMsg::Task(
            queued_task.event_category,
            queued_task.task,
            queued_task.pipeline_id,
            queued_task.task_source,
        );
        ServiceWorkerScriptMsg::CommonWorker(script_msg)
    }

    fn inactive_msg() -> Self {
        // Inactive is only relevant in the context of a browsing-context event-loop.
        panic!("Workers should never receive messages marked as inactive");
    }

    fn wake_up_msg() -> Self {
        ServiceWorkerScriptMsg::WakeUp
    }

    fn is_wake_up(&self) -> bool {
        matches!(self, ServiceWorkerScriptMsg::WakeUp)
    }
}

/// Messages sent from the owning registration.
pub(crate) enum ServiceWorkerControlMsg {
    ServiceWorkerUpdateFound(ServiceWorkerRegistrationId),
    /// Shutdown.
    Exit,
}

pub(crate) enum MixedMessage {
    ServiceWorker(ServiceWorkerScriptMsg),
    #[cfg(feature = "devtools")]
    Devtools(DevtoolScriptControlMsg),
    Control(ServiceWorkerControlMsg),
    Timer,
}

fn validate_worker_script(metadata: &Metadata, scope: &ServoUrl) -> Result<(), JobError> {
    if !metadata.status.is_success() {
        return Err(JobError::TypeError);
    }
    if !metadata.content_type.as_ref().is_some_and(|content_type| {
        let mime: Mime = content_type.clone().into_inner().into();
        SCRIPT_JS_MIMES.contains(&mime.essence_str())
    }) {
        return Err(JobError::SecurityError);
    }
    let script = &metadata.final_url;
    let allowed = match metadata
        .headers
        .as_ref()
        .and_then(|headers| headers.get("service-worker-allowed"))
    {
        Some(value) => value.to_str().map_err(|_| JobError::SecurityError)?,
        None => "./",
    };
    let maximum = script.join(allowed).map_err(|_| JobError::SecurityError)?;
    if script.origin() != scope.origin()
        || maximum.origin() != script.origin()
        || !scope.path().starts_with(maximum.path())
    {
        return Err(JobError::SecurityError);
    }
    Ok(())
}

struct ServiceWorkerCspProcessor {}

impl CspViolationsProcessor for ServiceWorkerCspProcessor {
    fn process_csp_violations(&self, _cx: &mut JSContext, _violations: Vec<Violation>) {}
}

#[dom_struct]
pub(crate) struct ServiceWorkerGlobalScope {
    workerglobalscope: WorkerGlobalScope,

    #[no_trace]
    task_queue: TaskQueue<ServiceWorkerScriptMsg>,

    own_sender: Sender<ServiceWorkerScriptMsg>,

    /// A port on which a single "time-out" message can be received,
    /// indicating the sw should stop running,
    /// while still draining the task-queue
    // and running all enqueued, and not cancelled, tasks.
    #[no_trace]
    time_out_port: Receiver<Instant>,

    #[no_trace]
    swmanager_sender: GenericSender<ServiceWorkerMsg>,

    #[no_trace]
    scope_url: ServoUrl,

    #[ignore_malloc_size_of = "ImageCache"]
    #[no_trace]
    image_cache: Arc<dyn ImageCache>,

    /// A receiver of control messages,
    /// currently only used to signal shutdown.
    #[no_trace]
    control_receiver: Receiver<ServiceWorkerControlMsg>,

    #[no_trace]
    worker_id: ServiceWorkerId,

    /// Used to mimic the intent of
    /// <https://w3c.github.io/ServiceWorker/#dfn-containing-service-worker-registration>
    #[no_trace]
    registration_id: ServiceWorkerRegistrationId,

    /// <https://cookiestore.spec.whatwg.org/#globals>
    cookie_store: MutNullableDom<CookieStore>,
    /// Classic script resource map, keyed by the URL before redirects.
    #[no_trace]
    imports:
        script_bindings::cell::DomRefCell<Vec<storage_traits::worker_registry::ImportedScript>>,
    /// Validated responses, promoted only when the new worker imports them.
    #[no_trace]
    checked_imports:
        script_bindings::cell::DomRefCell<Vec<storage_traits::worker_registry::ImportedScript>>,
    imports_frozen: std::cell::Cell<bool>,
    clients: MutNullableDom<super::clients::Clients>,
}

impl WorkerEventLoopMethods for ServiceWorkerGlobalScope {
    type WorkerMsg = ServiceWorkerScriptMsg;
    type ControlMsg = ServiceWorkerControlMsg;
    type Event = MixedMessage;

    fn task_queue(&self) -> &TaskQueue<ServiceWorkerScriptMsg> {
        &self.task_queue
    }

    fn handle_event(&self, event: MixedMessage, cx: &mut JSContext) -> bool {
        self.handle_mixed_message(event, cx)
    }

    fn handle_worker_post_event(
        &self,
        _worker: &TrustedWorkerAddress,
    ) -> Option<AutoWorkerReset<'_>> {
        None
    }

    fn from_control_msg(msg: ServiceWorkerControlMsg) -> MixedMessage {
        MixedMessage::Control(msg)
    }

    fn from_worker_msg(msg: ServiceWorkerScriptMsg) -> MixedMessage {
        MixedMessage::ServiceWorker(msg)
    }

    #[cfg(feature = "devtools")]
    fn from_devtools_msg(msg: DevtoolScriptControlMsg) -> MixedMessage {
        MixedMessage::Devtools(msg)
    }

    fn from_timer_msg() -> MixedMessage {
        MixedMessage::Timer
    }

    fn control_receiver(&self) -> &Receiver<ServiceWorkerControlMsg> {
        &self.control_receiver
    }
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct ResponseCompletion {
    sender: GenericSender<ServiceWorkerMsg>,
    scope: ServoUrl,
    id: ServiceWorkerId,
}

impl ResponseCompletion {
    pub(crate) fn finish(&self) {
        let _ = self
            .sender
            .send(ServiceWorkerMsg::EventSettled(self.scope.clone(), self.id));
    }
}

#[derive(Clone)]
pub(crate) struct ScriptSnapshot {
    pub(crate) source: Arc<Vec<u8>>,
    pub(crate) imports: Arc<Vec<storage_traits::worker_registry::ImportedScript>>,
}

impl ServiceWorkerGlobalScope {
    // Check the previous graph only until the first change. Replay the validated
    // prefix during evaluation, and let the new code determine the rest of the graph.
    fn imports_unchanged(
        &self,
        cx: &mut JSContext,
        previous: &ScriptSnapshot,
    ) -> Result<bool, JobError> {
        for old in previous.imports.iter() {
            let url = crate::url::ensure_blob_referenced_by_url_is_kept_alive(
                self.upcast(),
                old.request_url.clone(),
            );
            let (response_url, bytes, muted_errors) = self
                .upcast::<WorkerGlobalScope>()
                .fetch_worker_import(cx, url, old.kind, old.referrer.clone())
                .map_err(|_| JobError::TypeError)?;
            let unchanged = bytes == old.bytes;
            self.checked_imports.borrow_mut().push(
                storage_traits::worker_registry::ImportedScript {
                    request_url: old.request_url.clone(),
                    kind: old.kind,
                    referrer: old.referrer.clone(),
                    response_url,
                    bytes,
                    muted_errors,
                },
            );
            if !unchanged {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_inherited(
        init: WorkerGlobalScopeInit,
        registration_id: ServiceWorkerRegistrationId,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        worker_url: ServoUrl,
        worker_type: WorkerType,
        from_devtools_receiver: Option<RoutedReceiver<WorkerDevtoolsControlMsg>>,
        runtime: Runtime,
        own_sender: Sender<ServiceWorkerScriptMsg>,
        receiver: Receiver<ServiceWorkerScriptMsg>,
        time_out_port: Receiver<Instant>,
        swmanager_sender: GenericSender<ServiceWorkerMsg>,
        scope_url: ServoUrl,
        control_receiver: Receiver<ServiceWorkerControlMsg>,
        closing: Arc<AtomicBool>,
        font_context: Arc<FontContext>,
        image_cache: Arc<dyn ImageCache>,
        worker_id: ServiceWorkerId,
    ) -> ServiceWorkerGlobalScope {
        ServiceWorkerGlobalScope {
            workerglobalscope: WorkerGlobalScope::new_inherited(
                init,
                webview_id,
                browsing_context_id,
                DOMString::new(),
                worker_type,
                worker_url,
                runtime,
                from_devtools_receiver,
                closing,
                #[cfg(feature = "webgpu")]
                Arc::new(IdentityHub::default()),
                // FIXME: investigate what environment this value comes from for service workers.
                InsecureRequestsPolicy::DoNotUpgrade,
                font_context,
                Some(ScriptEventLoopSender::ServiceWorker(own_sender.clone())),
                image_cache.codec(),
            ),
            task_queue: TaskQueue::new(receiver),
            own_sender,
            time_out_port,
            swmanager_sender,
            scope_url,
            control_receiver,
            worker_id,
            registration_id,
            image_cache,
            cookie_store: Default::default(),
            imports: Default::default(),
            checked_imports: Default::default(),
            imports_frozen: Default::default(),
            clients: Default::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        init: WorkerGlobalScopeInit,
        registration_id: ServiceWorkerRegistrationId,
        browsing_context_id: BrowsingContextId,
        webview_id: WebViewId,
        worker_url: ServoUrl,
        worker_type: WorkerType,
        from_devtools_receiver: Option<RoutedReceiver<WorkerDevtoolsControlMsg>>,
        runtime: Runtime,
        own_sender: Sender<ServiceWorkerScriptMsg>,
        receiver: Receiver<ServiceWorkerScriptMsg>,
        time_out_port: Receiver<Instant>,
        swmanager_sender: GenericSender<ServiceWorkerMsg>,
        scope_url: ServoUrl,
        control_receiver: Receiver<ServiceWorkerControlMsg>,
        closing: Arc<AtomicBool>,
        font_context: Arc<FontContext>,
        image_cache: Arc<dyn ImageCache>,
        debugger_global: Option<&WorkerDebuggerGlobalScope>,
        worker_id: ServiceWorkerId,
        cx: &mut JSContext,
    ) -> DomRoot<ServiceWorkerGlobalScope> {
        let scope = Box::new(ServiceWorkerGlobalScope::new_inherited(
            init,
            registration_id,
            browsing_context_id,
            webview_id,
            worker_url,
            worker_type,
            from_devtools_receiver,
            runtime,
            own_sender,
            receiver,
            time_out_port,
            swmanager_sender,
            scope_url,
            control_receiver,
            closing,
            font_context,
            image_cache,
            worker_id,
        ));
        let scope = ServiceWorkerGlobalScopeBinding::Wrap::<crate::DomTypeHolder>(
            cx,
            &scope.origin(),
            scope,
        );
        #[cfg(feature = "devtools")]
        scope
            .upcast::<WorkerGlobalScope>()
            .init_debugger_global(debugger_global, cx);

        scope
    }

    /// <https://w3c.github.io/ServiceWorker/#run-service-worker-algorithm>
    #[expect(unsafe_code)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_serviceworker_scope(
        registration_id: ServiceWorkerRegistrationId,
        scope_things: ScopeThings,
        own_sender: Sender<ServiceWorkerScriptMsg>,
        receiver: Receiver<ServiceWorkerScriptMsg>,
        devtools_receiver: Option<GenericReceiver<WorkerDevtoolsControlMsg>>,
        swmanager_sender: GenericSender<ServiceWorkerMsg>,
        scope_url: ServoUrl,
        control_receiver: Receiver<ServiceWorkerControlMsg>,
        context_sender: Sender<ThreadSafeJSContext>,
        closing: Arc<AtomicBool>,
        font_context: Arc<FontContext>,
        image_cache: Arc<dyn ImageCache>,
        worker_id: ServiceWorkerId,
        installed_source: Option<storage_traits::worker_registry::InstalledScript>,
        previous_source: Option<ScriptSnapshot>,
    ) -> JoinHandle<()> {
        let ScopeThings {
            is_module,
            script_url,
            init,
            worker_load_origin,
            browsing_context_id,
            webview_id,
            ..
        } = scope_things;

        let startup_sender = swmanager_sender.clone();
        let startup_scope = scope_url.clone();
        let origin = scope_url.origin();
        thread::Builder::new()
            .name(format!("SW:{}", script_url.debug_compact()))
            .spawn(move || {
                thread_state::initialize(ThreadState::SCRIPT | ThreadState::IN_WORKER);
                // There is no parent event loop to inherit from:
                // the service worker manager thread has none installed,
                // so each service worker gets its own, like shared workers do.
                ScriptEventLoopId::install(ScriptEventLoopId::new());
                let script_event_loop_sender =
                    ScriptEventLoopSender::ServiceWorker(own_sender.clone());
                let runtime = Runtime::new(Some(script_event_loop_sender.clone()));
                // SAFETY: We are in a new thread, so this first cx.
                // It is OK to have it separated of runtime here,
                // because it will never outlive it (runtime destruction happens at the end of this function
                let mut cx = unsafe { runtime.cx() };
                let cx = &mut cx;
                let context_for_interrupt = runtime.thread_safe_js_context();
                let _ = context_sender.send(context_for_interrupt);

                let WorkerScriptLoadOrigin {
                    referrer_url,
                    referrer_policy,
                    pipeline_id,
                } = worker_load_origin;

                #[cfg(feature = "devtools")]
                let debugger_global = DebuggerGlobalScope::new_if_needed(
                    cx,
                    pipeline_id,
                    &init.to_devtools_sender,
                    &init.from_devtools_sender,
                    &init.mem_profiler_chan,
                    &init.time_profiler_chan,
                    &init.script_to_constellation_chan,
                    &init.script_to_embedder_chan,
                    &init.resource_threads,
                    &init.storage_threads,
                    #[cfg(feature = "webgpu")]
                    &Arc::new(IdentityHub::default()),
                );

                // Service workers are time limited
                // https://w3c.github.io/ServiceWorker/#service-worker-lifetime
                let sw_lifetime_timeout = pref!(dom_serviceworker_timeout_seconds) as u64;
                let time_out_port = after(Duration::new(sw_lifetime_timeout, 0));

                #[cfg(feature = "devtools")]
                let devtools_mpsc_port =
                    devtools_receiver.map(|receiver| receiver.route_preserving_errors());
                #[cfg(not(feature = "devtools"))]
                let devtools_mpsc_port = None;
                #[cfg(feature = "devtools")]
                let debugger_global_for_scope = debugger_global.as_deref();
                #[cfg(not(feature = "devtools"))]
                let debugger_global_for_scope: Option<&WorkerDebuggerGlobalScope> = None;

                let resource_threads_sender = init.resource_threads.sender();
                #[cfg(feature = "devtools")]
                let devtools_enabled = init.to_devtools_sender.is_some();
                let service_worker_global_scope = ServiceWorkerGlobalScope::new(
                    init,
                    registration_id,
                    browsing_context_id,
                    webview_id,
                    script_url.clone(),
                    if is_module {
                        WorkerType::Module
                    } else {
                        WorkerType::Classic
                    },
                    devtools_mpsc_port,
                    runtime,
                    own_sender,
                    receiver,
                    time_out_port,
                    swmanager_sender,
                    scope_url,
                    control_receiver,
                    closing,
                    font_context,
                    image_cache,
                    debugger_global_for_scope,
                    worker_id,
                    cx,
                );

                let worker_global_scope = service_worker_global_scope.upcast::<WorkerGlobalScope>();
                let global_scope = service_worker_global_scope.upcast::<GlobalScope>();

                #[cfg(feature = "devtools")]
                if devtools_enabled && let Some(debugger_global) = &debugger_global {
                    debugger_global.fire_add_debuggee(
                        cx,
                        global_scope,
                        pipeline_id,
                        Some(worker_global_scope.worker_id()),
                    );
                }

                let referrer = referrer_url
                    .map(Referrer::ReferrerUrl)
                    .unwrap_or_else(|| global_scope.get_referrer());

                let mut request = RequestBuilder::new(
                    None,
                    UrlWithBlobClaim::for_url(script_url.clone())
                        .expect("blob URLs are rejected during registration"),
                    referrer,
                )
                .destination(Destination::ServiceWorker)
                .redirect_mode(RedirectMode::Error)
                .credentials_mode(CredentialsMode::Include)
                .parser_metadata(ParserMetadata::NotParserInserted)
                .use_url_credentials(true)
                .pipeline_id(Some(pipeline_id))
                .referrer_policy(referrer_policy)
                // TODO: Use policy container from ScopeThings
                .policy_container(global_scope.policy_container())
                .origin(origin);

                request
                    .headers
                    .insert("service-worker", http::HeaderValue::from_static("script"));
                let report_startup = |result| {
                    let _ = startup_sender.send(ServiceWorkerMsg::ScriptEvaluated(
                        startup_scope.clone(),
                        worker_id,
                        result,
                    ));
                };
                let restoring = installed_source.is_some();
                let loaded = if let Some(record) = installed_source {
                    *service_worker_global_scope.imports.borrow_mut() = record.imports;
                    service_worker_global_scope.imports_frozen.set(true);
                    Ok((script_url, record.source))
                } else {
                    load_whole_resource(
                        request,
                        &resource_threads_sender,
                        service_worker_global_scope.upcast(),
                        &ServiceWorkerCspProcessor {},
                        cx,
                    )
                    .map_err(|error| match error {
                        NetworkError::RedirectError => JobError::SecurityError,
                        _ => JobError::TypeError,
                    })
                    .and_then(|(metadata, bytes, _)| {
                        validate_worker_script(&metadata, &startup_scope)?;
                        Ok((metadata.final_url, bytes))
                    })
                };
                let (url, source) = match loaded {
                    Ok(script) => script,
                    Err(error) => {
                        report_startup(Err(error));
                        global_scope.tear_down();
                        worker_global_scope.clear_js_runtime();
                        return;
                    },
                };

                let unchanged = match previous_source {
                    Some(previous) if *previous.source == source => {
                        service_worker_global_scope.imports_unchanged(cx, &previous)
                    },
                    _ => Ok(false),
                };
                if !matches!(unchanged, Ok(false)) {
                    report_startup(unchanged.map(|_| None));
                    global_scope.tear_down();
                    worker_global_scope.clear_js_runtime();
                    return;
                }

                unsafe {
                    // Handle interrupt requests
                    JS_AddInterruptCallback(cx.raw_cx(), Some(interrupt_callback));
                }

                let evaluated = {
                    // TODO: use AutoWorkerReset as in dedicated worker?
                    let mut realm = enter_auto_realm(cx, worker_global_scope);
                    let mut realm = realm.current_realm();
                    define_all_exposed_interfaces(&mut realm, global_scope);

                    if is_module {
                        crate::scripting::script_module::run_service_worker_module(
                            &mut realm,
                            global_scope,
                            url,
                            &source,
                        )
                    } else {
                        let script = global_scope.create_a_classic_script(
                            &mut realm,
                            String::from_utf8_lossy(&source),
                            url,
                            ScriptOptions::External,
                            ScriptFetchOptions::default(),
                            Some(IntroductionType::WORKER),
                            1,
                        );
                        global_scope
                            .run_a_classic_script(
                                &mut realm,
                                script,
                                RethrowErrors::No,
                                None, // return_value
                            )
                            .is_ok()
                    }
                };
                if !evaluated {
                    report_startup(Err(JobError::TypeError));
                    global_scope.tear_down();
                    worker_global_scope.clear_js_runtime();
                    return;
                }
                if !restoring {
                    report_startup(Ok(Some(source)));
                }

                let reporter_name = format!("service-worker-reporter-{}", random::<u64>());
                global_scope.mem_profiler_chan().run_with_memory_reporting(
                    || {
                        // Step 18, Run the responsible event loop specified
                        // by inside settings until it is destroyed.
                        // The worker processing model remains on this step
                        // until the event loop is destroyed,
                        // which happens after the closing flag is set to true,
                        // or until the worker has run beyond its allocated time.
                        while !worker_global_scope.is_closing() &&
                            !service_worker_global_scope.has_timed_out()
                        {
                            run_worker_event_loop(&*service_worker_global_scope, None, cx);
                        }
                    },
                    reporter_name,
                    script_event_loop_sender,
                    CommonScriptMsg::CollectReports,
                );

                global_scope.tear_down();
                worker_global_scope.clear_js_runtime();
            })
            .expect("Thread spawning failed")
    }

    fn handle_mixed_message(&self, msg: MixedMessage, cx: &mut JSContext) -> bool {
        match msg {
            #[cfg(feature = "devtools")]
            MixedMessage::Devtools(msg) => self
                .upcast::<WorkerGlobalScope>()
                .handle_devtools_message(msg, cx),
            MixedMessage::ServiceWorker(msg) => {
                self.handle_script_event(msg, cx);
            },
            MixedMessage::Control(ServiceWorkerControlMsg::Exit) => {
                return false;
            },
            MixedMessage::Control(ServiceWorkerControlMsg::ServiceWorkerUpdateFound(
                registration_id,
            )) => {
                self.upcast::<GlobalScope>()
                    .fire_update_found(cx, registration_id);
            },
            MixedMessage::Timer => {},
        }
        true
    }

    fn has_timed_out(&self) -> bool {
        // TODO: https://w3c.github.io/ServiceWorker/#service-worker-lifetime
        false
    }

    fn handle_script_event(&self, msg: ServiceWorkerScriptMsg, cx: &mut JSContext) {
        match msg {
            ServiceWorkerScriptMsg::ClientMessage(msg) => {
                let scope = self.upcast::<WorkerGlobalScope>();
                let target = self.upcast();

                let mut realm = enter_auto_realm(cx, scope);
                let cx = &mut realm.current_realm();

                rooted!(&in(cx) let mut message = UndefinedValue());
                let client = self.client_object(cx, msg.client);
                if let Ok(ports) =
                    structuredclone::read(cx, scope.upcast(), msg.data, message.handle_mut())
                {
                    ExtendableMessageEvent::dispatch_jsval(
                        cx,
                        target,
                        scope.upcast(),
                        message.handle(),
                        msg.origin.ascii_serialization().into(),
                        Some(&ClientOrServiceWorkerOrMessagePort::Client(client)),
                        ports,
                    );
                } else {
                    ExtendableMessageEvent::dispatch_error(cx, target, scope.upcast());
                }
            },
            ServiceWorkerScriptMsg::CommonWorker(msg) => {
                self.upcast::<WorkerGlobalScope>().process_event(msg, cx);
            },
            ServiceWorkerScriptMsg::Response(mediator) => {
                super::fetchevent::FetchEvent::dispatch_request(cx, self, mediator);
            },
            ServiceWorkerScriptMsg::WakeUp => {},
            ServiceWorkerScriptMsg::SetNetworkOnlineState(online) => {
                self.upcast::<WorkerGlobalScope>()
                    .set_network_online_state(online);
            },
            ServiceWorkerScriptMsg::InstallEvent => {
                self.dispatch_install_event(cx);
            },
            ServiceWorkerScriptMsg::ActivateEvent => {
                self.dispatch_activate_event(cx);
            },
        }
    }

    /// Step 10.3.1 of <https://www.w3.org/TR/service-workers/#install>
    fn dispatch_install_event(&self, cx: &mut JSContext) {
        // Step 10.3.1.1. Let e be the result of creating an event with InstallEvent.
        // Step 10.3.1.2. Initialize e’s type attribute to install.
        let event = InstallEvent::new(
            cx,
            self,
            atom!("install"),
            EventBubbles::DoesNotBubble,
            EventCancelable::NotCancelable,
        );
        // Step 10.3.1.3. Dispatch e at installingWorker’s global object.
        event.upcast::<Event>().fire(cx, self.upcast());
        event
            .upcast::<ExtendableEvent>()
            .wait_for_extensions(LifecycleEvent::Install);
    }

    /// Step 10.1.1 of <https://w3c.github.io/ServiceWorker/#activate>
    fn dispatch_activate_event(&self, cx: &mut JSContext) {
        // Step 10.1.1.1. Let e be the result of creating an event with ExtendableEvent.
        // Step 10.1.1.2. Initialize e’s type attribute to activate.
        let event = ExtendableEvent::new(cx, self, atom!("activate"), false, false);
        // Step 10.1.1.3. Dispatch e at activeWorker’s global object.
        event.upcast::<Event>().fire(cx, self.upcast());
        event.wait_for_extensions(LifecycleEvent::Activate);
    }

    pub(crate) fn lookup_import(
        &self,
        kind: storage_traits::worker_registry::ImportKind,
        url: &ServoUrl,
    ) -> Result<
        Option<storage_traits::worker_registry::ImportedScript>,
        crate::dom::bindings::error::Error,
    > {
        if let Some(script) = self
            .imports
            .borrow()
            .iter()
            .find(|script| script.request_url == *url && script.kind == kind)
        {
            return Ok(Some(script.clone()));
        }
        let mut checked = self.checked_imports.borrow_mut();
        if let Some(index) = checked
            .iter()
            .position(|script| script.request_url == *url && script.kind == kind)
        {
            let script = checked.swap_remove(index);
            self.remember_import(script.clone());
            return Ok(Some(script));
        }
        if self.imports_frozen.get() {
            return Err(crate::dom::bindings::error::Error::Network(None));
        }
        Ok(None)
    }

    pub(crate) fn remember_import(&self, script: storage_traits::worker_registry::ImportedScript) {
        self.imports.borrow_mut().push(script);
    }

    pub(crate) fn lifecycle_settled(&self, event: LifecycleEvent, failed: bool) {
        let message = match event {
            LifecycleEvent::Functional => {
                ServiceWorkerMsg::EventSettled(self.scope_url(), self.worker_id)
            },
            LifecycleEvent::Install => {
                self.checked_imports.borrow_mut().clear();
                self.imports_frozen.set(true);
                ServiceWorkerMsg::InstallSettled(
                    self.scope_url(),
                    self.worker_id,
                    failed,
                    self.imports.borrow().clone(),
                )
            },
            LifecycleEvent::Activate => {
                ServiceWorkerMsg::ActivationSettled(self.scope_url(), self.worker_id)
            },
        };
        let _ = self.swmanager_sender.send(message);
    }

    pub(crate) fn response_completion(&self) -> ResponseCompletion {
        ResponseCompletion {
            sender: self.swmanager_sender.clone(),
            scope: self.scope_url(),
            id: self.worker_id,
        }
    }

    pub(crate) fn event_loop_sender(&self) -> ScriptEventLoopSender {
        ScriptEventLoopSender::ServiceWorker(self.own_sender.clone())
    }

    pub(crate) fn client_object(
        &self,
        cx: &mut JSContext,
        client: servo_constellation_traits::ServiceWorkerClient,
    ) -> DomRoot<Client> {
        Client::new(
            cx,
            self.upcast(),
            self.swmanager_sender.clone(),
            self.scope_url(),
            client,
            self.worker_id,
        )
    }

    pub(crate) fn query_clients(
        &self,
        include_uncontrolled: bool,
        reply: servo_base::generic_channel::GenericCallback<
            Vec<servo_constellation_traits::ServiceWorkerClient>,
        >,
    ) -> bool {
        self.swmanager_sender
            .send(ServiceWorkerMsg::QueryClients(
                self.scope_url(),
                self.worker_id,
                include_uncontrolled,
                reply,
            ))
            .is_ok()
    }

    pub(crate) fn claim_clients(
        &self,
        reply: servo_base::generic_channel::GenericCallback<bool>,
    ) -> bool {
        self.swmanager_sender
            .send(ServiceWorkerMsg::ClaimClients(
                self.scope_url(),
                self.worker_id,
                reply,
            ))
            .is_ok()
    }

    pub(crate) fn scope_url(&self) -> ServoUrl {
        self.scope_url.clone()
    }

    pub(crate) fn image_cache(&self) -> Arc<dyn ImageCache> {
        self.image_cache.clone()
    }
}

#[expect(unsafe_code)]
unsafe extern "C" fn interrupt_callback(cx: *mut RawJSContext) -> bool {
    // SAFETY: it is safe to construct a JSContext from engine hook.
    let mut cx = unsafe { JSContext::from_ptr(std::ptr::NonNull::new(cx).unwrap()) };
    let mut realm = CurrentRealm::assert(&mut cx);

    let global = GlobalScope::from_current_realm(&mut realm);
    let worker =
        DomRoot::downcast::<WorkerGlobalScope>(global).expect("global is not a worker scope");
    assert!(worker.is::<ServiceWorkerGlobalScope>());

    // A false response causes the script to terminate
    !worker.is_closing()
}

impl ServiceWorkerGlobalScopeMethods<crate::DomTypeHolder> for ServiceWorkerGlobalScope {
    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-skipwaiting>
    fn SkipWaiting(&self, cx: &mut JSContext) -> crate::dom::RootedPromise {
        let promise = crate::dom::promise::Promise::new(cx, self.upcast::<GlobalScope>());
        if self
            .swmanager_sender
            .send(ServiceWorkerMsg::SkipWaiting(
                self.scope_url(),
                self.worker_id,
            ))
            .is_ok()
        {
            promise.resolve_native(cx, &());
        } else {
            promise.reject_error(cx, crate::dom::bindings::error::Error::InvalidState(None));
        }
        promise
    }

    fn Clients(&self, cx: &mut JSContext) -> DomRoot<super::clients::Clients> {
        self.clients
            .or_init(|| super::clients::Clients::new(cx, self))
    }

    event_handler!(fetch, GetOnfetch, SetOnfetch);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onmessage
    event_handler!(message, GetOnmessage, SetOnmessage);

    // https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-onmessageerror
    event_handler!(messageerror, GetOnmessageerror, SetOnmessageerror);

    /// <https://w3c.github.io/ServiceWorker/#dom-serviceworkerglobalscope-registration>
    fn Registration(&self, cx: &mut JSContext) -> DomRoot<ServiceWorkerRegistration> {
        // > The registration getter steps are to return the result of
        // > getting the service worker registration object representing
        // > this’s service worker’s containing service worker registration
        // > in this’s relevant settings object.
        let scope_url = self.scope_url();
        self.upcast::<GlobalScope>().get_serviceworker_registration(
            cx,
            &scope_url, // Pass in dummy value as `script_url` which is actually unused
            &scope_url,
            self.registration_id,
            None,
            None,
            None,
        )
    }

    /// <https://cookiestore.spec.whatwg.org/#ServiceWorkerGlobalScope>
    fn CookieStore(&self, cx: &mut JSContext) -> DomRoot<CookieStore> {
        self.cookie_store
            .or_init(|| CookieStore::new(cx, self.upcast::<GlobalScope>()))
    }

    // https://cookiestore.spec.whatwg.org/#dom-serviceworkerglobalscope-oncookiechange
    event_handler!(cookiechange, GetOncookiechange, SetOncookiechange);

    // https://www.w3.org/TR/service-workers/#dom-serviceworkerglobalscope-oninstall
    event_handler!(install, GetOninstall, SetOninstall);

    // https://www.w3.org/TR/service-workers/#dom-serviceworkerglobalscope-onactivate
    event_handler!(activate, GetOnactivate, SetOnactivate);
}

impl HasOrigin for ServiceWorkerGlobalScope {
    fn origin(&self) -> MutableOrigin {
        self.upcast::<WorkerGlobalScope>().origin()
    }
}
