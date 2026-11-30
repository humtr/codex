//! Abstract `DriverBackend` trait + real CDP-backed `CdpDriver` executing
//! the clean-room `page_driver.js` inside the owned Linux ChatGPT AppHost.

use crate::cdp::{LaneSender, NativeLaneFence, STREAM_BINDING};
use crate::config::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::host::OwnedHost;
use crate::session::{
    NativeLaneEvidence, NativeOutcome, NativeRejection, NativeTemporaryCompletion,
    NativeTurnReceipt, ResponseThreadMap,
};
use crate::viewer::{Viewer, ViewerSlot};
use serde_json::{json, Value};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{watch, Mutex};

pub const PAGE_DRIVER_JS: &str = include_str!("page_driver.js");

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait DriverBackend: Send + Sync {
    #[cfg(test)]
    fn attach_test_store(&self, _store: Arc<ResponseThreadMap>) {}
    fn host_running(&self) -> BoxFuture<'_, bool>;
    fn status(&self) -> BoxFuture<'_, Result<Value>>;
    fn account_status(&self) -> BoxFuture<'_, Result<Value>> {
        self.status()
    }
    fn list_chats(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn read_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn rename_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn list_projects(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn read_project(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn create_project(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn send_message(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn stream_message(&self, params: Value, _events: LaneSender) -> BoxFuture<'_, Result<Value>> {
        self.send_message(params)
    }
    fn observe_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn stop_generation(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn viewer_info(&self) -> BoxFuture<'_, Result<Value>>;
    fn restart_host(&self) -> BoxFuture<'_, Result<Value>>;
    fn list_connectors(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn register_connector(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn refresh_connector(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
}

struct LiveHostState {
    host: Option<OwnedHost>,
    session_id: Option<String>,
}

pub struct CdpDriver {
    config: ProviderConfig,
    home: PathBuf,
    listen_port: u16,
    viewer_slot: ViewerSlot,
    host_running: RwLock<Option<Arc<AtomicBool>>>,
    stopping: watch::Sender<bool>,
    state: Mutex<LiveHostState>,
    orch_wake: tokio::sync::mpsc::Sender<()>,
    threads: Arc<ResponseThreadMap>,
}

fn observation_identity_error(arg: &Value) -> Value {
    json!({"state":"error","error":"durable_lane_identity_unconfirmed",
        "generating":false,"lane_id":arg["lane_id"],"chat_id":arg["chat_id"]})
}

fn original_conflict_observation(arg: &Value) -> Value {
    json!({"state":"error","error":"original_operation_conflict","lane_id":arg["lane_id"],
        "chat_id":arg["chat_id"],"pre_dispatch":false,"native_disposition_durable":false,
        "selection_durable":false,"recovery_required":true})
}

fn continuation_unavailable_observation(arg: &Value, evidence: &NativeLaneEvidence) -> Value {
    // An exact terminal fact can be durable without authorizing public
    // success or a continuation binding. Keep its historical disposition
    // separate from the failed continuation decision.
    let mut result = json!({"state":"error","error":"original_continuation_unavailable",
        "lane_id":arg["lane_id"],"chat_id":arg["chat_id"],"pre_dispatch":false,
        "selection_durable":false,"native_disposition_durable":false,
        "continuation_unavailable":true,"recovery_required":true});
    if let Some(receipt) = &evidence.receipt {
        result["chat_id"] = json!(receipt.chat_id);
        result["native_disposition_durable"] = json!(true);
        result["original_native_disposition"] = receipt.observation();
    }
    result
}

fn local_observation_without_driver(arg: &Value, evidence: &NativeLaneEvidence) -> Value {
    if evidence.conflicted {
        return original_conflict_observation(arg);
    }
    if let Some(rejection) = &evidence.rejection {
        return if rejection.matches_destination(arg["chat_id"].as_str()) {
            rejection.value()
        } else {
            observation_identity_error(arg)
        };
    }
    if evidence.continuation_blocks_projection {
        return continuation_unavailable_observation(arg, evidence);
    }
    if let Some(receipt) = &evidence.receipt {
        let mut historical = receipt.observation();
        if evidence.continuation_unavailable {
            historical["continuation_unavailable"] = json!(true);
        }
        return historical;
    }
    if let Some(admission) = &evidence.admission {
        let chat = admission.chat_id.as_deref().or(arg["chat_id"].as_str());
        return json!({"state":"error","error":"native_reconciliation_required",
            "lane_id":admission.lane_id,"chat_id":chat,"generating":false,
            "selection":admission.prepared.as_ref().map(|p|p.selection.value()),
            "remote_recovery_required":admission.prepared.is_some() && chat.is_some() && !admission.temporary});
    }
    let mut value = json!({"state":"not_found","generating":false});
    if arg["lane_id"].is_string() {
        value["lane_id"] = arg["lane_id"].clone();
        value["chat_id"] = arg["chat_id"].clone();
        value["local_identity_missing"] = json!(true);
    }
    value
}

// The same actual driver boundary handles retained temporary facts after a
// lost callback. Local-only reads validate without writing or releasing.
pub(crate) fn recover_retained_temporary(
    store: &ResponseThreadMap,
    proof: NativeTemporaryCompletion,
    local_only: bool,
) -> Result<bool> {
    if local_only {
        let evidence = store.native_lane_evidence(&proof.lane_id)?;
        if evidence.conflicted
            || !evidence
                .admission
                .as_ref()
                .or(evidence.archived_attempt.as_ref())
                .is_some_and(|a| proof.matches_admission(a))
        {
            return Err(ProviderError::unavailable(
                "native_reconciliation_required",
                "retained temporary identity is unconfirmed",
            ));
        }
        return Ok(false);
    }
    store.release_temporary(proof)?;
    Ok(true)
}

impl CdpDriver {
    pub fn new(
        config: ProviderConfig,
        home: PathBuf,
        listen_port: u16,
        viewer_slot: ViewerSlot,
        threads: Arc<ResponseThreadMap>,
    ) -> Arc<Self> {
        let orch_wake = crate::orch_wake::start(&home);
        Arc::new(Self {
            config,
            home,
            listen_port,
            viewer_slot,
            host_running: RwLock::new(None),
            stopping: watch::Sender::new(false),
            orch_wake,
            threads,
            state: Mutex::new(LiveHostState {
                host: None,
                session_id: None,
            }),
        })
    }

    async fn driver_status(&self, account_only: bool) -> Result<Value> {
        let running_meta = {
            let guard = self.state.lock().await;
            guard.host.as_ref().filter(|_| self.running()).map(|h| {
                (
                    h.rootfs.display().to_string(),
                    h.client.generation.to_string(),
                )
            })
        };
        let Some((rootfs_str, host_gen)) = running_meta else {
            let rootfs = self.config.resolved_rootfs(&self.home);
            let profile = self.config.profile_dir(&self.home);
            return Ok(json!({
                "state": "ok",
                "host_running": false,
                "rootfs_ready": rootfs.join("usr/bin/chatgpt").is_file(),
                "rootfs": rootfs.display().to_string(),
                "profile_dir": profile.display().to_string(),
                "auth_state": "host_stopped",
                "models": self.config.model.available,
                "default_model": self.config.model.default,
            }));
        };
        let mut st = self
            .ensure_ready_and_call(
                "status",
                json!({"account_only": account_only}),
                Duration::from_secs(30),
            )
            .await?;
        st["host_running"] = json!(true);
        st["rootfs"] = json!(rootfs_str);
        st["host_generation"] = json!(host_gen);
        st["default_model"] = json!(self.config.model.default);
        Ok(st)
    }

    pub async fn eager_status(&self) -> Result<Value> {
        self.ensure_ready_and_call("status", json!({}), Duration::from_secs(30))
            .await
    }

    fn configured_selection(&self) -> Value {
        let model = self.config.model.default.trim();
        let effort = self.config.model.reasoning_effort.trim();
        json!({
            "model": (!model.is_empty() && model != crate::catalog::FOLLOW_LATEST).then_some(model),
            "reasoning_effort": (!effort.is_empty()).then_some(effort)
        })
    }

    fn running(&self) -> bool {
        self.host_running.read().is_ok_and(|state| {
            state
                .as_ref()
                .is_some_and(|value| value.load(Ordering::Acquire))
        })
    }

    pub fn begin_shutdown(&self) {
        self.stopping.send_replace(true);
    }

    async fn while_serving<T>(&self, action: impl Future<Output = Result<T>>) -> Result<T> {
        let mut stopping = self.stopping.subscribe();
        tokio::select! {
            biased;
            _ = stopping.wait_for(|&value| value) => Err(ProviderError::unavailable(
                "provider_shutting_down", "provider is shutting down",
            )),
            result = action => result,
        }
    }

    fn set_host(&self, guard: &mut LiveHostState, host: OwnedHost) {
        if let Some(assets) = self.config.resolved_viewer_assets(&self.home) {
            if let Ok(viewer) = Viewer::new(
                host.viewer_socket(),
                assets,
                self.listen_port,
                host.running.clone(),
            ) {
                if let Ok(mut slot) = self.viewer_slot.write() {
                    *slot = Some(viewer);
                }
            }
        }
        if let Ok(mut running) = self.host_running.write() {
            *running = Some(host.running.clone());
        }
        guard.host = Some(host);
        guard.session_id = None;
    }

    async fn stop_host(&self, guard: &mut LiveHostState) -> Result<()> {
        if let Ok(mut slot) = self.viewer_slot.write() {
            *slot = None;
        }
        if let Ok(mut running) = self.host_running.write() {
            *running = None;
        }
        guard.session_id = None;
        let Some(host) = guard.host.as_mut() else {
            return Ok(());
        };
        let result = host.shutdown().await;
        if !result
            .as_ref()
            .is_err_and(|error| error.code == "host_cleanup_pending")
        {
            guard.host.take();
        }
        result
    }

    /// Ensure the owned host & page session are attached under `self.state`, then
    /// release the mutex BEFORE invoking `evaluate_json` so concurrent `/healthz`,
    /// `/control/observe`, `/control/stop`, `/control/status`, and `SIGTERM` shutdown
    /// never block behind a long-running `sendMessage` turn.
    async fn ensure_ready_and_call(
        &self,
        method: &str,
        arg: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.while_serving(self.call_host(method, arg, timeout, None))
            .await
    }

    async fn call_host(
        &self,
        method: &str,
        mut arg: Value,
        timeout: Duration,
        events: Option<LaneSender>,
    ) -> Result<Value> {
        let observation = method == "observeChat";
        // Only the durable native owner supplies these internal fields.
        if let Some(obj) = arg.as_object_mut() {
            for key in [
                "retained_only",
                "frozen_retry_selection",
                "owner_receipt_nonce",
                "pending_native",
                "durable_lane",
                "bound_selections",
            ] {
                obj.remove(key);
            }
        }
        let title_observation = method == "renameChat" && arg["observe_only"] == true;
        let local_only = observation && arg["local_only"] == true || title_observation;
        let evidence = if observation {
            if let Some(lane) = arg["lane_id"].as_str() {
                let store = Arc::clone(&self.threads);
                let lane = lane.to_owned();
                tokio::task::spawn_blocking(move || store.native_lane_evidence(&lane))
                    .await
                    .map_err(|_| {
                        ProviderError::internal(
                            "native_selection_owner",
                            "selection owner unavailable",
                        )
                    })??
            } else {
                NativeLaneEvidence::default()
            }
        } else {
            NativeLaneEvidence::default()
        };
        if evidence.conflicted {
            return Ok(original_conflict_observation(&arg));
        }
        let retained_attempt = evidence
            .admission
            .as_ref()
            .or(evidence.archived_attempt.as_ref());
        let attached_only = local_only
            || observation
                && (evidence.rejection.is_some() || retained_attempt.is_some_and(|a| a.temporary));
        if let Some(rejected) = &evidence.rejection {
            if !rejected.matches_destination(arg["chat_id"].as_str()) {
                return Ok(observation_identity_error(&arg));
            }
            // The old durable rejection remains historical. An explicit
            // read of the still-attached original may retain a contradictory
            // positive completion; never boot/reattach or read remote chat.
            if local_only || evidence.archived_attempt.is_none() {
                return Ok(rejected.value());
            }
            arg["retained_only"] = json!(true);
        }
        if let Some(completed) = &evidence.temporary_completed {
            return Ok(
                if arg["chat_id"]
                    .as_str()
                    .is_none_or(|id| completed.chat_id.as_deref() == Some(id))
                {
                    json!({"state":"settled","generating":false,"temporary":true,
                    "lane_id":completed.lane_id,"chat_id":completed.chat_id,
                    "output_unavailable":true,"native_disposition_durable":true,
                    "selection_durable":false,"historical_disposition":true})
                } else {
                    observation_identity_error(&arg)
                },
            );
        }
        if let Some(receipt) = &evidence.receipt {
            if receipt.conflicted
                || arg["chat_id"]
                    .as_str()
                    .is_some_and(|chat| chat != receipt.chat_id)
            {
                return Ok(observation_identity_error(&arg));
            }
            if !local_only && evidence.admission.is_some() {
                let store = Arc::clone(&self.threads);
                let original = receipt.clone();
                let recovered =
                    tokio::task::spawn_blocking(move || store.reconcile_native(original, None))
                        .await
                        .map_err(|_| {
                            ProviderError::internal(
                                "native_selection_owner",
                                "selection owner unavailable",
                            )
                        })?;
                match recovered {
                    Ok(()) => (),
                    Err(e) if e.code == "original_continuation_unavailable" => {
                        return Ok(continuation_unavailable_observation(&arg, &evidence));
                    }
                    Err(e) => return Err(e),
                }
            }
            if evidence.continuation_blocks_projection {
                return Ok(continuation_unavailable_observation(&arg, &evidence));
            }
            // A historical failed/stopped result, or a successful result
            // without a saved public message, needs no remote owner call.
            if receipt.outcome != NativeOutcome::Settled || receipt.message_id.is_none() {
                let mut historical = receipt.observation();
                if evidence.continuation_unavailable {
                    historical["continuation_unavailable"] = json!(true);
                }
                return Ok(historical);
            }
            arg["durable_lane"] = receipt.value();
        }
        if let Some(admission) = retained_attempt {
            if arg["chat_id"]
                .as_str()
                .zip(admission.chat_id.as_deref())
                .is_some_and(|(a, b)| a != b)
            {
                return Ok(observation_identity_error(&arg));
            }
            arg["pending_native"] = json!({"lane_id":admission.lane_id,"nonce":admission.nonce,
                "chat_id":admission.chat_id,"temporary":admission.temporary,
                "stop_confirmed":admission.stop_confirmed,
                "expected_account_id":admission.expected_account_id,
                "expected_user_id":admission.expected_user_id,
                "expected_project_id":admission.expected_project_id,
                "strict_project":admission.strict_project,
                "prepared":admission.prepared.as_ref().map(|p|p.value())});
        }
        // Classify positive failures at their actual boundary, before the
        // title-bearing evaluation is issued. A later evaluation failure
        // cannot make this assertion, even when it uses the same error code.
        let title_start = method == "renameChat" && !title_observation;
        macro_rules! host_preflight {
            ($result:expr) => {match $result {
                Ok(value)=>value,
                Err(error) if title_start=>return Ok(json!({"state":"error","error":error.code,"title_attempt_id":arg["title_attempt_id"],"title_nonce":arg["title_nonce"],"chat_id":arg["chat_id"],"title_effect_settled":true,"pre_dispatch":true})),
                Err(error)=>return Err(error),
            }};
        }
        // The existing host lock fences local observation from cold boot.
        let (client, sid) = {
            let mut guard = self.state.lock().await;
            if attached_only
                && (!self.running() || guard.host.is_none() || guard.session_id.is_none())
            {
                if title_observation {
                    return Ok(json!({"state":"pending","error":"title_reconciliation_required"}));
                }
                if self.running()
                    && evidence.receipt.is_none()
                    && evidence.admission.is_none()
                    && evidence.rejection.is_none()
                {
                    return Ok(json!({"state":"error","error":"local_driver_unavailable"}));
                }
                return Ok(local_observation_without_driver(&arg, &evidence));
            }
            if guard.host.is_some() && !self.running() {
                host_preflight!(self.stop_host(&mut guard).await);
            }
            if guard.host.is_none() {
                let rootfs = self.config.resolved_rootfs(&self.home);
                let profile = self.config.profile_dir(&self.home);
                let host = host_preflight!(OwnedHost::start(&rootfs, &profile).await);
                self.set_host(&mut guard, host);
            }
            let client = guard.host.as_ref().unwrap().client.clone();
            let (sid, freshly_attached) = match &guard.session_id {
                Some(s) => (s.clone(), false),
                None => {
                    let s = host_preflight!(client.attach_chatgpt_page().await);
                    host_preflight!(
                        client
                            .request("Runtime.enable", json!({}), Some(s.clone()))
                            .await
                    );
                    host_preflight!(
                        client
                            .request(
                                "Runtime.addBinding",
                                json!({"name":STREAM_BINDING}),
                                Some(s.clone())
                            )
                            .await
                    );
                    host_preflight!(client.route_native_owner(
                        &s,
                        Arc::clone(&self.threads),
                        self.orch_wake.clone()
                    ));
                    guard.session_id = Some(s.clone());
                    (s, true)
                }
            };
            if freshly_attached {
                // Wait for the initial `about:blank` -> `app://-/index.html` document commit
                // before injecting `page_driver.js`, avoiding transient
                // "Execution context was destroyed" errors during cold boot without ever
                // replaying a mutation.
                let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
                while tokio::time::Instant::now() < ready_deadline {
                    match client
                        .evaluate_json(
                            &sid,
                            "(document.readyState === 'complete' && location.protocol !== 'about:')",
                            Duration::from_secs(3),
                        )
                        .await
                    {
                        Ok(Value::Bool(true)) => break,
                        Ok(_) => {}
                        Err(e) if e.code == "cdp_disconnected" => {
                            let _ = self.stop_host(&mut guard).await;
                            host_preflight!(Err::<(),_>(e));
                        }
                        Err(_) => {}
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            (client, sid)
        };

        let _route = if let Some(events) = events {
            let lane = arg["lane_id"]
                .as_str()
                .ok_or_else(|| ProviderError::internal("cdp_stream_lane", "missing stream lane"))?;
            Some(client.route_stream(&sid, lane, events)?)
        } else {
            None
        };
        let fence = if method == "sendMessage" {
            let fence = NativeLaneFence::new(&arg)?;
            arg["owner_receipt_nonce"] = json!(fence.nonce());
            client.register_native_lane(&sid, fence.clone())?;
            let store = Arc::clone(&self.threads);
            let admission = fence.admission().clone();
            let reserved = tokio::task::spawn_blocking(move || store.reserve_native(admission))
                .await
                .map_err(|_| {
                    ProviderError::internal("native_selection_owner", "selection owner unavailable")
                })?;
            if let Err(e) = reserved {
                client.finish_native_lane(&sid, &fence);
                return Ok(json!({"state":"error","error":e.code,"detail":e.detail,
                    "lane_id":arg["lane_id"],"pre_dispatch":false}));
            }
            let store = Arc::clone(&self.threads);
            let lane = fence.admission().lane_id.clone();
            let nonce = fence.nonce().to_owned();
            match tokio::task::spawn_blocking(move || store.retry_prepared_selection(&lane, &nonce))
                .await
            {
                Ok(Ok(Some(pair))) => arg["frozen_retry_selection"] = pair,
                Ok(Ok(None)) => (),
                Ok(Err(e)) => {
                    return Ok(json!({"state":"error","error":e.code,
                        "lane_id":arg["lane_id"],"pre_dispatch":false}));
                }
                _ => {
                    return Ok(
                        json!({"state":"error","error":"native_reconciliation_required",
                        "lane_id":arg["lane_id"],"pre_dispatch":false}),
                    );
                }
            }
            let source = arg["chat_id"]
                .as_str()
                .or_else(|| arg["selection_source_chat"].as_str());
            if let Some(chat) = source {
                let store = Arc::clone(&self.threads);
                let chat = chat.to_owned();
                let lane = fence.admission().lane_id.clone();
                let nonce = fence.nonce().to_owned();
                let receipts = tokio::task::spawn_blocking(move || {
                    store.continuation_bindings(&lane, &nonce, &chat)
                })
                .await;
                match receipts {
                    Ok(Ok(values)) => arg["bound_selections"] = json!(values),
                    Ok(Err(e))
                        if e.code == "original_continuation_unavailable"
                            || e.code == "original_operation_conflict" =>
                    {
                        return Ok(json!({"state":"error","error":e.code,
                            "lane_id":arg["lane_id"],"pre_dispatch":false}));
                    }
                    _ => {
                        let store = Arc::clone(&self.threads);
                        let raw = json!({"state":"error","error":"native_selection_owner",
                            "lane_id":arg["lane_id"],"pre_dispatch":true});
                        let rejection = NativeRejection::from_value(fence.admission(), &raw)
                            .ok_or_else(|| {
                                ProviderError::internal(
                                    "native_rejection_invalid",
                                    "invalid owner rejection",
                                )
                            })?;
                        let saved =
                            tokio::task::spawn_blocking(move || store.reject_native(rejection))
                                .await;
                        client.finish_native_lane(&sid, &fence);
                        return Ok(match saved {
                            Ok(Ok(receipt)) => receipt.value(),
                            _ => json!({"state":"error","error":"native_reconciliation_required",
                                "lane_id":arg["lane_id"],"pre_dispatch":false}),
                        });
                    }
                }
            }
            Some(fence)
        } else {
            None
        };
        let arg_json = serde_json::to_string(&arg)
            .map_err(|e| ProviderError::internal("driver_encode_failed", e.to_string()))?;
        // Ensure page_driver.js is installed and invoke the requested method atomically
        // in one evaluation so Electron page reloads cannot drop the global between calls.
        // One current embedded owner generation fences both native
        // execution and metadata effects before invoking stale code.
        let method_guard = if method == "renameChat" {
            "if (globalThis.__termuxChatGptDriver.selectionAuthorityVersion !== 10) return {state:'error',error:'model_authority_generation_mismatch',pre_dispatch:true}; if (globalThis.__termuxChatGptDriver.titleAuthorityVersion !== 2) return {state:'error',error:'title_authority_generation_mismatch',pre_dispatch:true};"
        } else if matches!(method, "sendMessage" | "observeChat") {
            "if (globalThis.__termuxChatGptDriver.selectionAuthorityVersion !== 10) return {state:'error',error:'model_authority_generation_mismatch',pre_dispatch:true};"
        } else {
            ""
        };
        let initialization = if attached_only {
            "if (!globalThis.__termuxChatGptDriver) return {state:'error',error:'local_driver_unavailable'};".to_owned()
        } else {
            format!("if (!globalThis.__termuxChatGptDriver) {{ {PAGE_DRIVER_JS}; }}")
        };
        let expr=format!("(async () => {{ {initialization} {method_guard} return await globalThis.__termuxChatGptDriver.{method}({arg_json}); }})()");
        let result = client.evaluate_json(&sid, &expr, timeout).await;
        match result {
            Ok(mut val) => {
                if let Some(lane) = arg["lane_id"].as_str().filter(|_| {
                    observation
                        && val["native_settlement"].is_null()
                        && val["native_temporary_completion"].is_null()
                        && val["native_retained_rejection"].is_null()
                }) {
                    let store = Arc::clone(&self.threads);
                    let lane = lane.to_owned();
                    if tokio::task::spawn_blocking(move || store.native_lane_evidence(&lane))
                        .await
                        .map_err(|_| {
                            ProviderError::internal(
                                "native_selection_owner",
                                "selection owner unavailable",
                            )
                        })??
                        .conflicted
                    {
                        return Ok(original_conflict_observation(&arg));
                    }
                }
                let retained_fact = !val["native_settlement"].is_null()
                    || !val["native_temporary_completion"].is_null()
                    || !val["native_retained_rejection"].is_null();
                if observation && !retained_fact {
                    if let Some(rejection) = &evidence.rejection {
                        return Ok(rejection.value());
                    }
                }
                if let Some(receipt) = evidence
                    .receipt
                    .as_ref()
                    .filter(|_| observation && !retained_fact)
                {
                    // Only the exact persisted identity can carry original
                    // output. A later/mismatched turn cannot replace it.
                    let mut historical = receipt.observation();
                    if val["historical_disposition"] == true
                        && NativeTurnReceipt::from_value(&val).as_ref() == Some(receipt)
                    {
                        if val["output_unavailable"] == false {
                            if let Some(text) = val["assistant_text"].as_str() {
                                historical["assistant_text"] = json!(text);
                                historical["output_unavailable"] = json!(false);
                            }
                        }
                        if val["output_error"].is_string() {
                            historical["output_error"] = val["output_error"].clone();
                            if val["output_retry_after"].is_string() {
                                historical["output_retry_after"] =
                                    val["output_retry_after"].clone();
                            }
                        }
                    } else if !local_only && val["error"].is_string() {
                        historical["output_error"] = val["error"].clone();
                        if val["retry_after"].is_string() {
                            historical["output_retry_after"] = val["retry_after"].clone();
                        }
                    }
                    if evidence.continuation_unavailable {
                        historical["continuation_unavailable"] = json!(true);
                    }
                    return Ok(historical);
                }
                if observation
                    && attached_only
                    && val["error"] == "local_driver_unavailable"
                    && evidence.admission.is_some()
                {
                    return Ok(local_observation_without_driver(&arg, &evidence));
                }
                if matches!(method, "sendMessage" | "observeChat") {
                    let temporary = val
                        .as_object_mut()
                        .and_then(|o| o.remove("native_temporary_completion"));
                    let retained_rejection = val
                        .as_object_mut()
                        .and_then(|o| o.remove("native_retained_rejection"));
                    let recovered = val
                        .as_object_mut()
                        .and_then(|obj| obj.remove("native_recovered"))
                        == Some(Value::Bool(true))
                        && method == "observeChat";
                    let receipt = val
                        .as_object_mut()
                        .and_then(|obj| obj.remove("native_settlement"));
                    let observed_nonce = val
                        .as_object_mut()
                        .and_then(|obj| obj.remove("native_receipt_nonce"))
                        .and_then(|v| v.as_str().map(str::to_owned));
                    let nonce = fence
                        .as_ref()
                        .map(|f| f.nonce().to_owned())
                        .or(observed_nonce);
                    if let Some(raw) = temporary {
                        let proof = NativeTemporaryCompletion::from_value(&raw).filter(|p| {
                            arg["lane_id"] == p.lane_id
                                && val["lane_id"] == p.lane_id
                                && val["chat_id"] == json!(p.chat_id)
                                && arg["chat_id"]
                                    .as_str()
                                    .is_none_or(|c| p.chat_id.as_deref() == Some(c))
                                && (fence.as_ref().is_some_and(|f| {
                                    f.nonce() == p.nonce && f.admission().temporary
                                }) || retained_attempt.is_some_and(|a| p.matches_admission(a)))
                        });
                        let mut result = json!({"state":"error","error":"native_reconciliation_required",
                            "lane_id":arg["lane_id"],"chat_id":val["chat_id"],"generating":false,
                            "native_disposition_durable":false,"selection_durable":false,"recovery_required":true});
                        if let Some(proof) = proof {
                            let lane = proof.lane_id.clone();
                            let nonce = proof.nonce.clone();
                            let store = Arc::clone(&self.threads);
                            match tokio::task::spawn_blocking(move || {
                                recover_retained_temporary(&store, proof, local_only)
                            })
                            .await
                            {
                                Ok(Ok(false)) => {
                                    result["native_completion_retained"] = json!(true);
                                    return Ok(result);
                                }
                                Ok(Ok(true)) => {
                                    client.finish_native_lane_identity(&sid, &lane, &nonce);
                                    val["native_disposition_durable"] = json!(true);
                                    val["selection_durable"] = json!(false);
                                    val.as_object_mut().unwrap().remove("recovery_required");
                                    if observation {
                                        return Ok(
                                            json!({"state":"settled","temporary":true,"generating":false,
                                            "lane_id":lane,"chat_id":val["chat_id"],"output_unavailable":true,
                                            "native_disposition_durable":true,"selection_durable":false,"historical_disposition":true}),
                                        );
                                    }
                                    return Ok(val);
                                }
                                Ok(Err(e)) => {
                                    result["admission_persistence_error"] = json!(e.code);
                                    if !local_only {
                                        client
                                            .fence_conflicted_attempts(
                                                &sid,
                                                Arc::clone(&self.threads),
                                            )
                                            .await;
                                    }
                                    if e.code == "original_operation_conflict" {
                                        return Ok(original_conflict_observation(&arg));
                                    }
                                }
                                Err(_) => (),
                            }
                        }
                        return Ok(result);
                    }
                    if let Some(raw) = retained_rejection {
                        let mut result = json!({"state":"error","error":"native_reconciliation_required",
                            "lane_id":arg["lane_id"],"chat_id":arg["chat_id"],"generating":false,
                            "native_disposition_durable":false,"recovery_required":true});
                        if let Some(a) = retained_attempt.filter(|a| {
                            nonce.as_deref() == Some(a.nonce.as_str())
                                && arg["lane_id"] == a.lane_id
                        }) {
                            if let Some(rejection) = NativeRejection::from_value(a, &raw) {
                                if local_only {
                                    result["native_rejection_retained"] = json!(true);
                                    return Ok(result);
                                }
                                let store = Arc::clone(&self.threads);
                                match tokio::task::spawn_blocking(move || {
                                    store.reject_native(rejection)
                                })
                                .await
                                {
                                    Ok(Ok(r)) => {
                                        client.finish_native_lane_identity(
                                            &sid, &a.lane_id, &a.nonce,
                                        );
                                        return Ok(r.value());
                                    }
                                    Ok(Err(e)) => {
                                        client
                                            .fence_conflicted_attempts(
                                                &sid,
                                                Arc::clone(&self.threads),
                                            )
                                            .await;
                                        if e.code == "original_operation_conflict" {
                                            return Ok(original_conflict_observation(&arg));
                                        }
                                    }
                                    _ => (),
                                }
                            }
                        }
                        return Ok(result);
                    }
                    if local_only && receipt.is_some() {
                        // Local-only observation must never reconcile, even if
                        // the page retains an exact positive receipt.
                        let exact = receipt
                            .as_ref()
                            .and_then(NativeTurnReceipt::from_value)
                            .is_some_and(|r| {
                                retained_attempt.is_some_and(|a| {
                                    a.matches_receipt(&r)
                                        && nonce.as_deref() == Some(a.nonce.as_str())
                                })
                            });
                        return Ok(
                            json!({"state":"error","error":"native_reconciliation_required",
                            "lane_id":arg["lane_id"],"chat_id":val["chat_id"],"generating":false,
                            "native_disposition_durable":false,"selection_durable":false,
                            "native_completion_retained":exact,"recovery_required":true}),
                        );
                    }
                    let requires_receipt = val["state"] == "settled"
                        && ((method == "sendMessage" && arg["temporary"] != true)
                            || (method == "observeChat" && arg["lane_id"].is_string()));
                    let persistence = if let Some(raw) = receipt {
                        match NativeTurnReceipt::from_value(&raw)
                            .filter(|r| fence.as_ref().is_none_or(|f| f.accepts(r)))
                            .filter(|r| {
                                r.lane_id == val["lane_id"].as_str().unwrap_or("")
                                    && r.chat_id == val["chat_id"].as_str().unwrap_or("")
                            })
                            .filter(|r| {
                                method == "sendMessage"
                                    || (arg["lane_id"].as_str() == Some(r.lane_id.as_str())
                                        && arg["chat_id"].as_str().is_none_or(|c| c == r.chat_id))
                            }) {
                            Some(receipt) => {
                                let store = Arc::clone(&self.threads);
                                Some(
                                    match tokio::task::spawn_blocking(move || {
                                        if recovered {
                                            store.reconcile_native(receipt, nonce.as_deref())
                                        } else {
                                            store.record_native(receipt, nonce.as_deref())
                                        }
                                    })
                                    .await
                                    {
                                        Ok(result) => result,
                                        Err(_) => Err(ProviderError::internal(
                                            "native_selection_owner",
                                            "selection owner unavailable",
                                        )),
                                    },
                                )
                            }
                            None => Some(Err(ProviderError::unavailable(
                                "native_selection_receipt_invalid",
                                "settlement receipt does not match original lane",
                            ))),
                        }
                    } else if requires_receipt
                        || (val["state"] == "settled"
                            && fence.as_ref().is_some_and(|f| f.admission().temporary))
                    {
                        Some(Err(ProviderError::unavailable(
                            "native_selection_settlement_unconfirmed",
                            "native completion did not establish a selection head",
                        )))
                    } else {
                        None
                    };
                    if let Some(result) = persistence {
                        match result {
                            Ok(()) => {
                                val["native_disposition_durable"] = json!(true);
                                val["selection_durable"] = json!(val["state"] == "settled");
                            }
                            Err(e) => {
                                // A post-effect storage failure must not erase
                                // the already settled conversation/prefix.
                                // Keep the actual effect receipt, mark its
                                // selection evidence unavailable, and never
                                // classify it as a pre-dispatch rejection.
                                val["selection_durable"] = json!(false);
                                val["native_disposition_durable"] = json!(false);
                                val["selection_persistence_error"] = json!(e.code);
                                client
                                    .fence_conflicted_attempts(&sid, Arc::clone(&self.threads))
                                    .await;
                                if e.code == "original_continuation_unavailable" {
                                    let store = Arc::clone(&self.threads);
                                    let lane =
                                        arg["lane_id"].as_str().unwrap_or_default().to_owned();
                                    let evidence = tokio::task::spawn_blocking(move || {
                                        store.native_lane_evidence(&lane)
                                    })
                                    .await
                                    .map_err(|_| {
                                        ProviderError::internal(
                                            "native_selection_owner",
                                            "selection owner unavailable",
                                        )
                                    })??;
                                    return Ok(continuation_unavailable_observation(
                                        &arg, &evidence,
                                    ));
                                }
                                if matches!(
                                    e.code,
                                    "original_operation_conflict"
                                        | "native_selection_receipt_conflict"
                                ) {
                                    return Ok(original_conflict_observation(&arg));
                                }
                                if recovered
                                    || fence.as_ref().is_some_and(|f| f.admission().temporary)
                                {
                                    val["state"] = json!("error");
                                    val["error"] = json!("native_reconciliation_required");
                                    val["terminal_turn"] = json!(false);
                                }
                            }
                        }
                    }
                }
                if method == "stopGeneration" {
                    let observed = val
                        .as_object_mut()
                        .and_then(|obj| obj.remove("native_stop_observations"));
                    if let Some(Value::Array(rows)) = observed {
                        let store = Arc::clone(&self.threads);
                        let saved = tokio::task::spawn_blocking(move || -> Result<()> {
                            for row in rows {
                                let lane = row["lane_id"].as_str().ok_or_else(|| {
                                    ProviderError::internal(
                                        "native_stop_identity",
                                        "missing original lane",
                                    )
                                })?;
                                let nonce = row["nonce"].as_str().ok_or_else(|| {
                                    ProviderError::internal(
                                        "native_stop_identity",
                                        "missing original nonce",
                                    )
                                })?;
                                store.observe_native_identity(
                                    lane,
                                    nonce,
                                    row["chat_id"].as_str(),
                                    true,
                                )?;
                            }
                            Ok(())
                        })
                        .await;
                        if !matches!(saved, Ok(Ok(()))) {
                            val["native_stop_persistence_error"] =
                                json!("native_reconciliation_required");
                        }
                    }
                }
                if let Some(fence) = &fence {
                    if val["pre_dispatch"] == true {
                        let saved = if let Some(rejection) =
                            NativeRejection::from_value(fence.admission(), &val)
                        {
                            let store = Arc::clone(&self.threads);
                            tokio::task::spawn_blocking(move || store.reject_native(rejection))
                                .await
                                .ok()
                        } else {
                            None
                        };
                        match saved {
                            Some(Ok(receipt)) => val = receipt.value(),
                            _ => {
                                client
                                    .fence_conflicted_attempts(&sid, Arc::clone(&self.threads))
                                    .await;
                                val["pre_dispatch"] = json!(false);
                                val["admission_persistence_error"] =
                                    json!("native_reconciliation_required");
                            }
                        }
                    }
                    if val["native_disposition_durable"] == true
                        || val["native_pre_dispatch_durable"] == true
                        || (val["pre_dispatch"] == true
                            && val["admission_persistence_error"].is_null())
                    {
                        client.finish_native_lane(&sid, fence);
                    }
                    let store = Arc::clone(&self.threads);
                    let lane = fence.admission().lane_id.clone();
                    let evidence =
                        tokio::task::spawn_blocking(move || store.native_lane_evidence(&lane))
                            .await
                            .map_err(|_| {
                                ProviderError::internal(
                                    "native_selection_owner",
                                    "selection owner unavailable",
                                )
                            })??;
                    if evidence.conflicted {
                        return Ok(original_conflict_observation(&arg));
                    }
                    if evidence.continuation_unavailable
                        && val["native_pre_dispatch_durable"] != true
                    {
                        return Ok(continuation_unavailable_observation(&arg, &evidence));
                    }
                }
                Ok(val)
            }
            Err(err) => {
                if title_observation || title_start {
                    // An unresolved title evaluation must not be treated as
                    // cancellation or cause its evidence route to be removed.
                    return Err(err);
                }
                if observation && attached_only {
                    // Loss of a live route isn't absence evidence. Durable
                    // historical proof remains usable without remote reads.
                    if let Some(receipt) = &evidence.receipt {
                        return Ok(receipt.observation());
                    }
                    if evidence.rejection.is_some() || retained_attempt.is_some_and(|a| a.temporary)
                    {
                        return Ok(local_observation_without_driver(&arg, &evidence));
                    }
                    return Err(err);
                }
                // Re-acquire lock only for cleanup and verify matching host generation so a
                // stale failure can never tear down a newly restarted host.
                let mut guard = self.state.lock().await;
                let same_generation = guard
                    .host
                    .as_ref()
                    .is_some_and(|h| Arc::ptr_eq(&h.client.generation, &client.generation));
                if same_generation {
                    if err.code == "cdp_disconnected" {
                        let _ = self.stop_host(&mut guard).await;
                    } else if err.code != "cdp_timeout"
                        && guard.session_id.as_deref() == Some(sid.as_str())
                    {
                        guard.session_id = None;
                    }
                }
                Err(err)
            }
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.begin_shutdown();
        let mut guard = self.state.lock().await;
        self.stop_host(&mut guard).await
    }
}

impl DriverBackend for CdpDriver {
    fn host_running(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.running() })
    }

    fn status(&self) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.driver_status(false))
    }

    fn account_status(&self) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.driver_status(true))
    }

    fn list_chats(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("listChats", params, Duration::from_secs(20))
                .await
        })
    }

    fn read_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("readChat", params, Duration::from_secs(20))
                .await
        })
    }

    fn rename_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("renameChat", params, Duration::from_secs(20))
                .await
        })
    }

    fn list_projects(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("listProjects", params, Duration::from_secs(20))
                .await
        })
    }

    fn read_project(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("readProject", params, Duration::from_secs(20))
                .await
        })
    }

    fn create_project(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("createProject", params, Duration::from_secs(20))
                .await
        })
    }

    fn send_message(&self, mut params: Value) -> BoxFuture<'_, Result<Value>> {
        params["configured_selection"] = self.configured_selection();
        Box::pin(async move {
            let wait_ms = params
                .get("wait_ms")
                .and_then(Value::as_u64)
                .unwrap_or(30_000)
                .min(300_000);
            self.ensure_ready_and_call(
                "sendMessage",
                params,
                Duration::from_millis(wait_ms + 45_000),
            )
            .await
        })
    }

    fn stream_message(
        &self,
        mut params: Value,
        events: LaneSender,
    ) -> BoxFuture<'_, Result<Value>> {
        params["configured_selection"] = self.configured_selection();
        params["push_events"] = json!(true);
        Box::pin(self.while_serving(self.call_host(
            "sendMessage",
            params,
            Duration::from_secs(2 * 60 * 60 + 30),
            Some(events),
        )))
    }

    fn observe_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("observeChat", params, Duration::from_secs(20))
                .await
        })
    }

    fn stop_generation(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("stopGeneration", params, Duration::from_secs(15))
                .await
        })
    }

    fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let url = self
                .viewer_slot
                .read()
                .ok()
                .and_then(|g| g.as_ref().filter(|v| v.running()).map(|v| v.url()));
            Ok(json!({
                "state": "ok",
                "available": url.is_some(),
                "url": url
            }))
        })
    }

    fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.while_serving(async {
            let mut guard = self.state.lock().await;
            if self.threads.title_pending() {
                return Err(ProviderError::unavailable(
                    "title_reconciliation_required",
                    "original metadata effect is unresolved",
                ));
            }
            self.stop_host(&mut guard).await?;
            let rootfs = self.config.resolved_rootfs(&self.home);
            let profile = self.config.profile_dir(&self.home);
            let host = OwnedHost::start(&rootfs, &profile).await?;
            let display = host.display;
            self.set_host(&mut guard, host);
            Ok(json!({
                "state": "ok",
                "restarted": true,
                "display": display
            }))
        }))
    }

    fn list_connectors(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("listConnectors", params, Duration::from_secs(45))
                .await
        })
    }

    fn register_connector(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("registerConnector", params, Duration::from_secs(90))
                .await
        })
    }

    fn refresh_connector(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("refreshConnector", params, Duration::from_secs(90))
                .await
        })
    }
}

#[cfg(test)]
mod original_owner_tests {
    use super::*;
    use crate::cdp::CdpClient;
    use crate::session::{
        native_receipt_tests::w37_original_fixture, NativeInputIdentity, NativePrepared,
        NativeResponseInput, OriginalIntent,
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    fn attached_fixture(
        store: Arc<ResponseThreadMap>,
        dir: &std::path::Path,
    ) -> (
        Arc<CdpDriver>,
        BufReader<DuplexStream>,
        tokio::sync::mpsc::Receiver<()>,
    ) {
        let (pipe, peer) = tokio::io::duplex(1024 * 1024);
        let (reader, writer) = tokio::io::split(pipe);
        let client = CdpClient::from_pipe(reader, writer, "w37-fixture-generation".into());
        let (wake, wake_rx) = tokio::sync::mpsc::channel(16);
        client
            .route_native_owner("fixture", store.clone(), wake.clone())
            .unwrap();
        let host = OwnedHost::attached_fixture(client, dir.to_owned());
        let driver = Arc::new(CdpDriver {
            config: ProviderConfig::default(),
            home: dir.to_owned(),
            listen_port: 0,
            viewer_slot: Arc::new(RwLock::new(None)),
            host_running: RwLock::new(Some(host.running.clone())),
            stopping: watch::channel(false).0,
            state: Mutex::new(LiveHostState {
                host: Some(host),
                session_id: Some("fixture".into()),
            }),
            orch_wake: wake,
            threads: store,
        });
        (driver, BufReader::new(peer), wake_rx)
    }
    async fn read_eval(peer: &mut BufReader<DuplexStream>) -> Value {
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), peer.read_until(0, &mut bytes))
            .await
            .expect("fixture CDP evaluation timeout")
            .unwrap();
        let request: Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(request["method"], "Runtime.evaluate");
        assert_eq!(request["sessionId"], "fixture");
        request
    }
    async fn send_frame(peer: &mut BufReader<DuplexStream>, v: Value) {
        peer.get_mut()
            .write_all(format!("{v}\0").as_bytes())
            .await
            .unwrap();
    }
    async fn reply(peer: &mut BufReader<DuplexStream>, request: &Value, value: Value) {
        send_frame(
            peer,
            json!({"id":request["id"],"result":{"result":{"value":value}}}),
        )
        .await;
    }
    async fn binding(peer: &mut BufReader<DuplexStream>, session: &str, payload: Value) {
        send_frame(
            peer,
            json!({"method":"Runtime.bindingCalled","sessionId":session,
            "params":{"name":STREAM_BINDING,"payload":payload.to_string()}}),
        )
        .await;
    }
    fn eval_args(request: &Value, method: &str) -> Value {
        let expr = request["params"]["expression"].as_str().unwrap();
        let (_, arg) = expr.rsplit_once(&format!(".{method}(")).unwrap();
        serde_json::from_str(arg.strip_suffix("); })()").unwrap()).unwrap()
    }
    fn fixture_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "w37-{label}-{}",
            crate::config::random_hex(8).unwrap()
        ));
        crate::config::ensure_private_dir(&dir).unwrap();
        dir
    }
    async fn close_fixture(
        driver: Arc<CdpDriver>,
        peer: BufReader<DuplexStream>,
        store: &Arc<ResponseThreadMap>,
    ) {
        drop(driver);
        drop(peer);
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(store) > 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fixture CDP owner released");
    }
    #[tokio::test]
    async fn actual_driver_generation_fence_refuses_stale_page_before_dispatch() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        for version in [9, 10] {
            let dir = fixture_dir("page-generation");
            let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
            let (driver, mut peer, _) = attached_fixture(store.clone(), &dir);
            let d = driver.clone();
            let sending = tokio::spawn(async move {
                d.send_message(json!({"lane_id":"generation-lane","prompt":"owned fixture",
                    "expected_account_id":"account-fixture","expected_user_id":"user-fixture",
                    "strict_project":true,"wait_ms":0}))
                    .await
                    .unwrap()
            });
            let request = read_eval(&mut peer).await;
            // Execute the real generated CDP expression in a JS VM. An old
            // global remains installed; the fixture counts any method call.
            // Neither generation can reach an actual CompletionClient.
            let mut node = Command::new("node")
                .args([
                    "--input-type=module",
                    "-e",
                    r#"
import fs from 'node:fs';
import vm from 'node:vm';
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
let calls = 0;
const sandbox = {__termuxChatGptDriver: {
  selectionAuthorityVersion: input.version,
  async sendMessage(arg) {
    calls++;
    return {state:'error',error:'owned_fixture_rejection',pre_dispatch:true,lane_id:arg.lane_id};
  }
}};
sandbox.globalThis = sandbox;
const value = await vm.runInNewContext(input.expression, sandbox, {timeout:1000});
process.stdout.write(JSON.stringify({value,calls}));
"#,
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("Node is required by the page-driver test suite");
            node.stdin
                .take()
                .unwrap()
                .write_all(
                    serde_json::to_vec(&json!({"version":version,
                        "expression":request["params"]["expression"]}))
                    .unwrap()
                    .as_slice(),
                )
                .unwrap();
            let output = node.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let evaluated: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(evaluated["calls"], if version == 9 { 0 } else { 1 });
            reply(&mut peer, &request, evaluated["value"].clone()).await;
            let result = sending.await.unwrap();
            assert_eq!(result["state"], "error");
            assert_eq!(result["pre_dispatch"], true);
            assert_eq!(
                result["error"],
                if version == 9 {
                    "model_authority_generation_mismatch"
                } else {
                    "owned_fixture_rejection"
                }
            );
            assert!(store
                .native_lane_evidence("generation-lane")
                .unwrap()
                .admission
                .is_none());
            close_fixture(driver, peer, &store).await;
            drop(store);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn w37_actual_driver_cdp_temporary_lost_callback_write_and_readonly_recovery() {
        use crate::{
            producer::{OriginalRequest, ProducerAuthority, ProjectScope, Purpose},
            project::OwnerIdentity,
        };
        let dir = fixture_dir("actual-temp");
        let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let authority = ProducerAuthority {
            route: "fixture".into(),
            scope: "scope".into(),
            corpus_id: Some("corpus".into()),
            installation_id: Some("install".into()),
            wire_only: true,
            persistent: None,
        };
        store.provision_producer_cohort(authority.clone()).unwrap();
        let op = OriginalRequest {
            key: "raw:\"op\"".into(),
            thread_key: "raw:\"thread\"".into(),
            turn_key: "raw:\"op\"".into(),
            purpose: Purpose::Raw,
            window: None,
            scope: "scope".into(),
            fingerprint: [3; 32],
            authority: Some(authority),
        };
        let owner = OwnerIdentity {
            account_id: "account-fixture".into(),
            user_id: "user-fixture".into(),
        };
        let intent = OriginalIntent {
            project_scope: ProjectScope::Unscoped,
            prior: None,
            input: None,
            parent: "parent".into(),
            candidate_digest: [1; 32],
            candidate_inputs: vec![NativeInputIdentity {
                id: "original-user".into(),
                role: "user".into(),
            }],
            evidence_digest: None,
            physical_rollout: None,
            cwd: None,
            model: None,
            effort: None,
            temporary: true,
        };
        store
            .reserve_original(
                &op,
                "resp",
                "lane",
                true,
                None,
                &owner,
                intent.clone(),
                false,
                None,
            )
            .unwrap();
        store.bind_original_project(&op, None).unwrap();
        let (driver, mut peer, mut wake) = attached_fixture(store.clone(), &dir);
        let arg = json!({"lane_id":"lane","strict_project":true,"expected_account_id":owner.account_id,
            "expected_user_id":owner.user_id,"temporary":true,"orch_wake":true,
            "native_candidate":{"parent_message_id":"parent","messages":[{"id":"original-user","role":"user","parts":["fixture"]}]}});
        let d = driver.clone();
        let sending = tokio::spawn(async move { d.send_message(arg).await.unwrap() });
        let send = read_eval(&mut peer).await;
        let args = eval_args(&send, "sendMessage");
        let nonce = args["owner_receipt_nonce"].as_str().unwrap().to_owned();
        let selection = json!({"scope":"wire_only","picker_verified":false,"account_id":"account-fixture",
            "user_id":"user-fixture","project_id":null,"catalog_scope":"chat","model":"future-reasoner","thinking_effort":"max"});
        let prepared = json!({"parent_id":"parent","inputs":[{"id":"original-user","role":"user"}],"selection":selection});
        binding(
            &mut peer,
            "fixture",
            json!({"kind":"native_prepared","lane_id":"lane","nonce":nonce,"prepared":prepared}),
        )
        .await;
        let ack = read_eval(&mut peer).await;
        assert!(ack["params"]["expression"]
            .as_str()
            .unwrap()
            .contains("\"ok\":true"));
        reply(&mut peer, &ack, json!(true)).await;
        reply(
            &mut peer,
            &send,
            json!({"state":"in_progress","lane_id":"lane","generating":true}),
        )
        .await;
        assert_eq!(sending.await.unwrap()["state"], "in_progress");
        let proof = json!({"temporary":true,"dispatched":true,"completed":true,"generating":false,"stopped":false,"failed":false,
            "lane_id":"lane","nonce":nonce,"chat_id":"temporary-assigned","prepared":prepared});
        assert!(NativeTemporaryCompletion::from_value(&proof).is_some());
        let file = dir.join("response_threads.json");
        let backup = dir.join("backup");
        std::fs::rename(&file, &backup).unwrap();
        std::fs::create_dir(&file).unwrap();
        binding(
            &mut peer,
            "fixture",
            json!({"kind":"native_finished","lane_id":"lane","nonce":nonce,
            "dispatched":true,"completed":true,"temporary_completion":proof}),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), wake.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(store
            .native_lane_evidence("lane")
            .unwrap()
            .temporary_completed
            .is_none());
        assert!(store
            .native_lane_evidence("lane")
            .unwrap()
            .admission
            .is_some());
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&backup, &file).unwrap();
        let before = std::fs::read(&file).unwrap();
        for local in [true, false] {
            let d = driver.clone();
            let observation = tokio::spawn(async move {
                d.observe_chat(json!({"lane_id":"lane",
                "chat_id":"temporary-assigned","local_only":local}))
                    .await
                    .unwrap()
            });
            let request = read_eval(&mut peer).await;
            let args = eval_args(&request, "observeChat");
            assert_eq!(args["pending_native"]["nonce"], nonce);
            assert_eq!(args["pending_native"]["prepared"], prepared);
            assert_eq!(args["local_only"], local);
            let result = json!({"state":if local{"error"}else{"settled"},"lane_id":"lane","chat_id":"temporary-assigned",
                "generating":false,"native_disposition_durable":false,"native_temporary_completion":proof});
            reply(&mut peer, &request, result).await;
            let result = observation.await.unwrap();
            if local {
                assert_eq!(result["state"], "error");
                assert_eq!(result["native_completion_retained"], true);
                assert_eq!(result["native_disposition_durable"], false);
                assert_eq!(std::fs::read(&file).unwrap(), before);
            } else {
                assert_eq!(result["state"], "settled");
                assert_eq!(result["native_disposition_durable"], true);
                assert_eq!(result["selection_durable"], false);
                assert_eq!(result["output_unavailable"], true);
            }
        }
        assert!(store
            .native_lane_evidence("lane")
            .unwrap()
            .admission
            .is_none());
        assert!(store
            .native_bindings("temporary-assigned")
            .unwrap()
            .is_empty());
        let historical = driver
            .observe_chat(json!({"lane_id":"lane","local_only":true}))
            .await
            .unwrap();
        assert_eq!(historical["native_disposition_durable"], true);
        assert!(store
            .reserve_original(&op, "resp", "retry", true, None, &owner, intent, true, None)
            .is_err());
        close_fixture(driver, peer, &store).await;
        drop(store);
        let store = ResponseThreadMap::open(&dir).unwrap();
        assert!(store
            .native_lane_evidence("lane")
            .unwrap()
            .temporary_completed
            .is_some());
        assert!(store.inspect_original(&op, true, None).is_err());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn w37_actual_driver_retry_pair_and_late_cdp_conflict_fence() {
        let dir = fixture_dir("actual-retry");
        let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let (op, owner, intent, old, r) = w37_original_fixture(&store);
        let (driver, mut peer, _wake) = attached_fixture(store.clone(), &dir);
        for (lane, changed) in [("retry-changed", true), ("retry-exact", false)] {
            store
                .reserve_original(
                    &op,
                    "resp",
                    lane,
                    true,
                    None,
                    &owner,
                    intent.clone(),
                    true,
                    None,
                )
                .unwrap();
            let arg = json!({"lane_id":lane,"strict_project":true,"expected_account_id":owner.account_id,
                "expected_user_id":owner.user_id,"project_id":"g-p-fixture","response_key":op.thread_key,
                "response_input":NativeResponseInput{len:1,digest:[7;32]},
                "native_candidate":{"parent_message_id":"parent","messages":[{"id":"original-user","role":"user","parts":["fixture"]}]},
                "frozen_retry_selection":{"model":"untrusted","thinking_effort":"standard"}});
            let d = driver.clone();
            let sending = tokio::spawn(async move { d.send_message(arg).await.unwrap() });
            let send = read_eval(&mut peer).await;
            let args = eval_args(&send, "sendMessage");
            assert_eq!(args["frozen_retry_selection"], r.selection.value());
            let nonce = args["owner_receipt_nonce"].as_str().unwrap().to_owned();
            let mut prep = json!({"parent_id":"parent","inputs":[{"id":"original-user","role":"user"}],"selection":r.selection.value()});
            if changed {
                prep["selection"]["thinking_effort"] = json!("standard");
            }
            // A wrong session/nonce/owner cannot poison the logical original.
            let mut wrong = r.value();
            wrong["selection"]["user_id"] = json!("wrong-user");
            for (sid, n, receipt) in [
                ("wrong", old.nonce.as_str(), r.value()),
                ("fixture", "00000000000000000000000000000000", r.value()),
                ("fixture", old.nonce.as_str(), wrong),
            ] {
                binding(
                    &mut peer,
                    sid,
                    json!({"kind":"native_finished","lane_id":"lane","nonce":n,
                    "dispatched":true,"completed":true,"receipt":receipt}),
                )
                .await;
            }
            binding(
                &mut peer,
                "fixture",
                json!({"kind":"native_prepared","lane_id":lane,"nonce":nonce,"prepared":prep}),
            )
            .await;
            let ack = read_eval(&mut peer).await;
            assert!(ack["params"]["expression"]
                .as_str()
                .unwrap()
                .contains(&format!("\"ok\":{}", !changed)));
            reply(&mut peer, &ack, json!(true)).await;
            if changed {
                reply(
                    &mut peer,
                    &send,
                    json!({"state":"error","error":"native_preparation_unconfirmed",
                    "pre_dispatch":true,"lane_id":lane,"generating":false}),
                )
                .await;
                assert_eq!(sending.await.unwrap()["native_pre_dispatch_durable"], true);
                continue;
            }
            assert_eq!(
                store
                    .native_lane_evidence(lane)
                    .unwrap()
                    .admission
                    .unwrap()
                    .prepared,
                NativePrepared::from_value(&prep)
            );
            // The old route is already absent. A valid late fact from this
            // attached session must still reach its archived owner.
            binding(
                &mut peer,
                "fixture",
                json!({"kind":"native_finished","lane_id":"lane","nonce":old.nonce,
                "dispatched":true,"completed":true,"receipt":r.value()}),
            )
            .await;
            let invalidation = read_eval(&mut peer).await;
            let expr = invalidation["params"]["expression"].as_str().unwrap();
            assert!(
                expr.contains("fenceNativeAttempts")
                    && expr.contains(lane)
                    && expr.contains(&nonce)
            );
            assert!(store.native_lane_evidence(lane).unwrap().conflicted);
            assert!(store.confirm_native_preparation(lane, &nonce).is_err());
            reply(&mut peer, &invalidation, json!(true)).await;
            // Even if the actual synchronous response reports a possible
            // accepted effect, it must not expose public success.
            let mut accepted = r.value();
            accepted["lane_id"] = json!(lane);
            accepted["chat_id"] = json!("retry-assigned");
            accepted["remote_head"] = json!("retry-head");
            reply(
                &mut peer,
                &send,
                json!({"state":"settled","lane_id":lane,"chat_id":"retry-assigned",
                "native_settlement":accepted,"assistant_text":"must-not-publish"}),
            )
            .await;
            let invalidation = read_eval(&mut peer).await;
            assert!(invalidation["params"]["expression"]
                .as_str()
                .unwrap()
                .contains("fenceNativeAttempts"));
            reply(&mut peer, &invalidation, json!(true)).await;
            let result = sending.await.unwrap();
            assert_eq!(result["error"], "original_operation_conflict");
            assert_eq!(result["state"], "error");
            assert!(result["assistant_text"].is_null());
            assert!(store.native_bindings("retry-assigned").unwrap().is_empty());
            assert!(store
                .native_lane_evidence(lane)
                .unwrap()
                .admission
                .is_some());
        }
        close_fixture(driver, peer, &store).await;
        drop(store);
        let store = ResponseThreadMap::open(&dir).unwrap();
        assert!(store.native_lane_evidence("lane").unwrap().conflicted);
        assert!(
            store
                .native_lane_evidence("retry-exact")
                .unwrap()
                .conflicted
        );
        assert!(store.inspect_original(&op, true, None).is_err());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn eval_owner_argument(request: &Value, method: &str) -> Value {
        let expr = request["params"]["expression"].as_str().unwrap();
        let prefix = format!("globalThis.__termuxChatGptDriver?.{method}(");
        serde_json::from_str(
            expr.strip_prefix(&prefix)
                .unwrap()
                .strip_suffix(')')
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn w39_actual_cdp_successor_fence_ack_false_and_late_positive() {
        use crate::session::native_receipt_tests::w39_successor_fixture;
        for ack_before_conflict in [false, true] {
            let dir = fixture_dir("w39-actual-successor");
            let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
            let f = w39_successor_fixture(&store);
            let (driver, mut peer, _wake) = attached_fixture(store.clone(), &dir);
            let arg = json!({"lane_id":"next","chat_id":"chat-fixture","strict_project":true,
                "expected_account_id":f.owner.account_id,"expected_user_id":f.owner.user_id,
                "project_id":"g-p-fixture","response_key":f.successor.thread_key,
                "response_input":f.next.response_input,"native_candidate":{
                    "parent_message_id":f.prepared.parent_id,
                    "messages":[{"id":"next-user","role":"user","parts":["fixture"]}]}});
            let d = driver.clone();
            let sending = tokio::spawn(async move { d.send_message(arg).await.unwrap() });
            let send = read_eval(&mut peer).await;
            let args = eval_args(&send, "sendMessage");
            let nonce = args["owner_receipt_nonce"].as_str().unwrap().to_owned();
            let prepared = json!({"kind":"native_prepared","lane_id":"next","nonce":nonce,
                "prepared":f.prepared.value()});
            let late = json!({"kind":"native_finished","lane_id":"lane","nonce":f.old.nonce,
                "dispatched":true,"completed":true,"receipt":f.late.value()});
            let mut wrong = late.clone();
            wrong["receipt"]["selection"]["user_id"] = json!("wrong-user");
            binding(&mut peer, "fixture", wrong).await;
            if ack_before_conflict {
                binding(&mut peer, "fixture", prepared.clone()).await;
                let ack = read_eval(&mut peer).await;
                assert_eq!(
                    eval_owner_argument(&ack, "ackNativePreparation"),
                    json!({"lane_id":"next","nonce":nonce,"ok":true})
                );
                reply(&mut peer, &ack, json!(true)).await;
            }
            binding(&mut peer, "fixture", late).await;
            let invalidation = read_eval(&mut peer).await;
            let exact = json!([{"lane_id":"next","nonce":nonce}]);
            assert_eq!(
                eval_owner_argument(&invalidation, "fenceNativeAttempts"),
                exact
            );
            reply(&mut peer, &invalidation, json!(true)).await;
            let evidence = store.native_lane_evidence("next").unwrap();
            assert!(!evidence.conflicted && evidence.continuation_unavailable);
            assert!(store.confirm_native_preparation("next", &nonce).is_err());
            if !ack_before_conflict {
                binding(&mut peer, "fixture", prepared).await;
                let ack = read_eval(&mut peer).await;
                assert_eq!(
                    eval_owner_argument(&ack, "ackNativePreparation"),
                    json!({"lane_id":"next","nonce":nonce,"ok":false})
                );
                reply(&mut peer, &ack, json!(true)).await;
                assert!(store
                    .native_lane_evidence("next")
                    .unwrap()
                    .admission
                    .unwrap()
                    .prepared
                    .is_none());
                reply(&mut peer, &send, json!({"state":"error","error":"native_preparation_unconfirmed",
                    "pre_dispatch":true,"lane_id":"next","chat_id":"chat-fixture","generating":false})).await;
                let result = sending.await.unwrap();
                assert_eq!(result["state"], "error");
                assert_eq!(result["native_pre_dispatch_durable"], true);
                assert!(result["assistant_text"].is_null());
            } else {
                // The possible pre-conflict effect is not assumed stopped.
                // An exact later positive fact must be retained separately
                // from the forbidden public/current continuation projection.
                reply(
                    &mut peer,
                    &send,
                    json!({"state":"settled","lane_id":"next","chat_id":"chat-fixture",
                    "native_settlement":f.positive.value(),"assistant_text":"must-not-publish"}),
                )
                .await;
                let invalidation = read_eval(&mut peer).await;
                assert_eq!(
                    eval_owner_argument(&invalidation, "fenceNativeAttempts"),
                    exact
                );
                reply(&mut peer, &invalidation, json!(true)).await;
                let result = sending.await.unwrap();
                assert_eq!(result["state"], "error");
                assert_eq!(result["error"], "original_continuation_unavailable");
                assert_eq!(result["native_disposition_durable"], true);
                assert_eq!(result["selection_durable"], false);
                assert_eq!(
                    result["original_native_disposition"]["remote_head"],
                    "next-head"
                );
                assert!(result["assistant_text"].is_null());
                let observed = driver
                    .observe_chat(json!({"lane_id":"next","chat_id":"chat-fixture",
                    "local_only":true}))
                    .await
                    .unwrap();
                assert_eq!(observed["error"], "original_continuation_unavailable");
                assert_eq!(
                    observed["original_native_disposition"]["remote_head"],
                    "next-head"
                );
                assert!(observed["assistant_text"].is_null());
                assert_eq!(
                    store.native_lane_evidence("next").unwrap().receipt,
                    Some(f.positive)
                );
            }
            assert_eq!(
                store
                    .get(&f.successor.thread_key)
                    .unwrap()
                    .native
                    .unwrap()
                    .original_lane(),
                "retry"
            );
            assert!(store.inspect_original(&f.successor, false, None).is_err());

            // Exercise the real HTTP control handler with the actual
            // attached CdpDriver, not a mock selection resolver.
            let router = crate::control::control_router(crate::control::ControlState {
                driver: driver.clone(),
                token: Arc::from("fixture-token"),
                catalog_path: None,
                parallel_tool_calls: false,
                threads: store.clone(),
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let control = json!({"lane_id":"direct-control","chat_id":"chat-fixture","strict_project":true,
                "expected_account_id":f.owner.account_id,"expected_user_id":f.owner.user_id,
                "project_id":"g-p-fixture","prompt":"fixture"});
            let body = serde_json::to_vec(&control).unwrap();
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            let header = format!("POST /control/send HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nAuthorization: Bearer fixture-token\r\nContent-Type: application/vnd.codex.selection-v2\r\nContent-Length: {}\r\n\r\n", body.len());
            socket.write_all(header.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            let mut raw = Vec::new();
            tokio::time::timeout(
                Duration::from_secs(5),
                tokio::io::AsyncReadExt::read_to_end(&mut socket, &mut raw),
            )
            .await
            .unwrap()
            .unwrap();
            server.abort();
            let _ = server.await;
            let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let result: Value = serde_json::from_slice(&raw[split + 4..]).unwrap();
            assert_eq!(result["state"], "error");
            assert_eq!(result["error"], "original_continuation_unavailable");
            assert!(result["assistant_text"].is_null());
            // No additional send evaluation, stop, or reattach was issued.
            let mut unexpected = Vec::new();
            assert!(tokio::time::timeout(
                Duration::from_millis(100),
                peer.read_until(0, &mut unexpected)
            )
            .await
            .is_err());
            assert!(unexpected.is_empty());
            close_fixture(driver, peer, &store).await;
            drop(store);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
