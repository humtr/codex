//! Abstract `DriverBackend` trait + real CDP-backed `CdpDriver` executing
//! the clean-room `page_driver.js` inside the owned Linux ChatGPT AppHost.

use crate::cdp::{LaneSender, NativeLaneFence, STREAM_BINDING};
use crate::config::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::host::OwnedHost;
use crate::session::{
    NativeLaneEvidence, NativeOutcome, NativeRejection, NativeTurnReceipt, ResponseThreadMap,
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

fn local_observation_without_driver(arg: &Value, evidence: &NativeLaneEvidence) -> Value {
    if let Some(receipt) = &evidence.receipt {
        return receipt.observation();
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
        if let Some(rejected) = &evidence.rejection {
            return Ok(if rejected.matches_destination(arg["chat_id"].as_str()) {
                rejected.value()
            } else {
                observation_identity_error(&arg)
            });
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
                tokio::task::spawn_blocking(move || store.reconcile_native(original, None))
                    .await
                    .map_err(|_| {
                        ProviderError::internal(
                            "native_selection_owner",
                            "selection owner unavailable",
                        )
                    })??;
            }
            // A historical failed/stopped result, or a successful result
            // without a saved public message, needs no remote owner call.
            if receipt.outcome != NativeOutcome::Settled || receipt.message_id.is_none() {
                return Ok(receipt.observation());
            }
            arg["durable_lane"] = receipt.value();
        }
        if let Some(admission) = &evidence.admission {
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
            if local_only && (!self.running() || guard.host.is_none() || guard.session_id.is_none())
            {
                if title_observation {
                    return Ok(json!({"state":"pending","error":"title_reconciliation_required"}));
                }
                if self.running() && evidence.receipt.is_none() && evidence.admission.is_none() {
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
            if let Some(obj) = arg.as_object_mut() {
                obj.remove("consumer");
            }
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
            let source = arg["chat_id"]
                .as_str()
                .or_else(|| arg["selection_source_chat"].as_str());
            if let Some(chat) = source {
                let store = Arc::clone(&self.threads);
                let chat = chat.to_owned();
                let receipts =
                    tokio::task::spawn_blocking(move || store.native_bindings(&chat)).await;
                match receipts {
                    Ok(Ok(values)) => arg["bound_selections"] = json!(values),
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
            "if (globalThis.__termuxChatGptDriver.selectionAuthorityVersion !== 7) return {state:'error',error:'model_authority_generation_mismatch',pre_dispatch:true}; if (globalThis.__termuxChatGptDriver.titleAuthorityVersion !== 2) return {state:'error',error:'title_authority_generation_mismatch',pre_dispatch:true};"
        } else if matches!(method, "sendMessage" | "observeChat") {
            "if (globalThis.__termuxChatGptDriver.selectionAuthorityVersion !== 7) return {state:'error',error:'model_authority_generation_mismatch',pre_dispatch:true};"
        } else {
            ""
        };
        let initialization = if local_only {
            "if (!globalThis.__termuxChatGptDriver) return {state:'error',error:'local_driver_unavailable'};".to_owned()
        } else {
            format!("if (!globalThis.__termuxChatGptDriver) {{ {PAGE_DRIVER_JS}; }}")
        };
        let expr=format!("(async () => {{ {initialization} {method_guard} return await globalThis.__termuxChatGptDriver.{method}({arg_json}); }})()");
        let result = client.evaluate_json(&sid, &expr, timeout).await;
        match result {
            Ok(mut val) => {
                if let Some(receipt) = evidence.receipt.as_ref().filter(|_| observation) {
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
                    return Ok(historical);
                }
                if observation
                    && local_only
                    && val["error"] == "local_driver_unavailable"
                    && evidence.admission.is_some()
                {
                    return Ok(local_observation_without_driver(&arg, &evidence));
                }
                if matches!(method, "sendMessage" | "observeChat") {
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
                                    || arg["lane_id"].as_str() == Some(r.lane_id.as_str())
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
                    } else if requires_receipt {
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
                                if recovered && val["state"] != "settled" {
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
                                val["pre_dispatch"] = json!(false);
                                val["admission_persistence_error"] =
                                    json!("native_reconciliation_required");
                            }
                        }
                    } else if fence.admission().temporary
                        && val["state"] == "settled"
                        && val["native_completed"] == true
                    {
                        let store = Arc::clone(&self.threads);
                        let admission = fence.admission().clone();
                        if matches!(
                            tokio::task::spawn_blocking(move || store
                                .release_temporary(&admission.lane_id, &admission.nonce))
                            .await,
                            Ok(Ok(()))
                        ) {
                            val["temporary_completion_durable"] = json!(true);
                        } else {
                            val["admission_persistence_error"] =
                                json!("native_reconciliation_required");
                        }
                    }
                    if val["state"] != "in_progress" {
                        client.finish_native_lane(&sid, fence);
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
                if observation && local_only {
                    // Loss of a live route isn't absence evidence. Durable
                    // historical proof remains usable without remote reads.
                    if let Some(receipt) = &evidence.receipt {
                        return Ok(receipt.observation());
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
