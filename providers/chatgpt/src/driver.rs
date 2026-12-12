//! Abstract `DriverBackend` trait + real CDP-backed `CdpDriver` executing
//! the clean-room `page_driver.js` inside the owned Linux ChatGPT AppHost.

use crate::cdp::{IdentityEvent, LaneSender, STREAM_BINDING};
use crate::config::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::host::OwnedHost;
use crate::session::{DispatchIdentity, ThreadLease};
use crate::viewer::{Viewer, ViewerSlot};
use serde_json::{json, Value};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{watch, Mutex};

pub const PAGE_DRIVER_JS: &str = include_str!("page_driver.js");
const PROJECT_BUDGET: Duration = Duration::from_secs(30);
const PROJECT_REPLY_HEADROOM: Duration = Duration::from_secs(2);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub use crate::chatgpt_control::TurnOutcome;

pub fn parse_turn_outcome(value: &Value) -> Result<TurnOutcome> {
    TurnOutcome::parse(value)
        .map_err(|detail| ProviderError::unavailable("completion_outcome_unknown", detail))
}

// This proof is produced only at a known pre-invocation or unacknowledged
// validated gate. The caller (not the CDP transport) settles durable intent.
fn rejection(lane: &str, identity: Option<&DispatchIdentity>, error: ProviderError) -> Value {
    let mut proof = identity.map(|id| json!(id)).unwrap_or_else(|| json!({}));
    proof["state"] = json!("rejected");
    proof["executed"] = json!(false);
    proof["lane_id"] = json!(lane);
    proof["error"] = json!(error.code);
    proof["detail"] = json!(error.detail);
    if let Some(retry_after) = error.retry_after {
        proof["retry_after"] = json!(retry_after);
    }
    proof
}

pub trait DriverBackend: Send + Sync {
    fn host_running(&self) -> BoxFuture<'_, bool>;
    fn status(&self) -> BoxFuture<'_, Result<Value>>;
    fn account_status(&self) -> BoxFuture<'_, Result<Value>> {
        self.status()
    }
    fn catalog_status(&self) -> BoxFuture<'_, Result<Value>> {
        self.status()
    }
    fn list_chats(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn read_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn rename_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn list_projects(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn read_project(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    /// `Err` proves the create did not dispatch. An uncertain effect is a
    /// page outcome with `creation_outcome: unknown`.
    fn create_project(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn send_message<'a>(
        &'a self,
        params: Value,
        events: Option<LaneSender>,
        binding: Option<&'a ThreadLease>,
        stop: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'a, Result<Value>>;
    fn observe_chat(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn stop_generation(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn viewer_info(&self) -> BoxFuture<'_, Result<Value>>;
    fn restart_host(&self) -> BoxFuture<'_, Result<Value>>;
    fn list_connectors(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn register_connector(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn refresh_connector(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    fn control_op(&self, op: &str, _params: Value) -> BoxFuture<'_, Result<Value>> {
        let op = op.to_owned();
        Box::pin(async move {
            Err(ProviderError::unavailable(
                "control_op_unsupported",
                format!("driver does not implement control_op '{op}'"),
            ))
        })
    }
}

#[derive(Clone, Copy)]
enum StatusScope {
    Full,
    Account,
    Catalog,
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
}

impl CdpDriver {
    pub fn new(
        config: ProviderConfig,
        home: PathBuf,
        listen_port: u16,
        viewer_slot: ViewerSlot,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            home,
            listen_port,
            viewer_slot,
            host_running: RwLock::new(None),
            stopping: watch::Sender::new(false),
            state: Mutex::new(LiveHostState {
                host: None,
                session_id: None,
            }),
        })
    }

    async fn driver_status(&self, scope: StatusScope) -> Result<Value> {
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
                json!({"account_only": matches!(scope, StatusScope::Account), "catalog_only": matches!(scope, StatusScope::Catalog)}),
                Duration::from_secs(30),
            )
            .await?;
        st["host_running"] = json!(true);
        st["rootfs"] = json!(rootfs_str);
        st["host_generation"] = json!(host_gen);
        st["default_model"] = json!(self.config.model.default);
        Ok(st)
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
        self.call_host(method, arg, timeout, None, None, None).await
    }

    async fn call_host(
        &self,
        method: &str,
        mut arg: Value,
        timeout: Duration,
        events: Option<LaneSender>,
        binding: Option<&ThreadLease>,
        stop: Option<watch::Receiver<bool>>,
    ) -> Result<Value> {
        let lane = arg["lane_id"].as_str().unwrap_or_default().to_owned();
        let cancelled = || {
            rejection(
                &lane,
                None,
                ProviderError::unavailable(
                    "chatgpt_generation_stopped",
                    "client closed before native invocation",
                ),
            )
        };
        if method == "sendMessage" && stop.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Ok(cancelled());
        }
        // Native startup, attachment, route registration and encoding do not
        // invoke the original mutation. Distinguish that boundary by control
        // flow, never by guessing whether an error code means no effect.
        let prepared: Result<_> = self.while_serving(async {
            let (client, sid) = {
                let mut guard = self.state.lock().await;
                if guard.host.is_some() && !self.running() {
                    self.stop_host(&mut guard).await?;
                }
                if guard.host.is_none() {
                    let rootfs = self.config.resolved_rootfs(&self.home);
                    let profile = self.config.profile_dir(&self.home);
                    let host = OwnedHost::start(&rootfs, &profile).await?;
                    self.set_host(&mut guard, host);
                }
                let client = guard.host.as_ref().unwrap().client.clone();
                let (sid, freshly_attached) = match &guard.session_id {
                    Some(s) => (s.clone(), false),
                    None => {
                        let s = client.attach_chatgpt_page().await?;
                        client
                            .request("Runtime.enable", json!({}), Some(s.clone()))
                            .await?;
                        client
                            .request(
                                "Runtime.addBinding",
                                json!({"name": STREAM_BINDING}),
                                Some(s.clone()),
                            )
                            .await?;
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
                            Err(e) if matches!(e.code, "cdp_disconnected" | "cdp_queue_closed") => {
                                let _ = self.stop_host(&mut guard).await;
                                return Err(e);
                            }
                            Err(_) => {}
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
                (client, sid)
            };

            let mut identity_rx = None;
            let mut admission_token = String::new();
            let route = if method == "sendMessage" {
                if lane.is_empty() {
                    return Err(ProviderError::bad_request("dispatch_lane_required", "send requires its original lane"));
                }
                admission_token = crate::config::random_hex(16)?;
                arg["admission_token"] = json!(admission_token);
                let (identity_tx, rx) = tokio::sync::mpsc::channel(3);
                identity_rx = Some(rx);
                Some(client.route_stream(&sid, &lane, events, Some(identity_tx))?)
            } else {
                None
            };
            let project = matches!(method, "listProjects" | "readProject" | "createProject");
            let deadline = tokio::time::Instant::now() + timeout;
            let (expires_at, headroom) = if project {
                // The renderer and the pipe spend the same budget even if
                // the evaluation waits in transit or on the renderer thread.
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|err| {
                    ProviderError::internal("project_clock_unavailable", err.to_string())
                })?;
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                (format!(", {}", (now + remaining).as_millis()), PROJECT_REPLY_HEADROOM)
            } else {
                (String::new(), Duration::ZERO)
            };
            let arg_json = serde_json::to_string(&arg)
                .map_err(|e| ProviderError::internal("driver_encode_failed", e.to_string()))?;
            // Ensure page_driver.js is installed and invoke the requested method atomically
            // in one evaluation so Electron page reloads cannot drop the global between calls.
            let expr = format!(
                "(async () => {{\
                    if (!globalThis.__termuxChatGptDriver) {{\
                        {PAGE_DRIVER_JS};\
                    }}\
                    return await globalThis.__termuxChatGptDriver.{method}({arg_json}{expires_at});\
                }})()"
            );
            Ok((client, sid, route, identity_rx, admission_token, expr, deadline, headroom))
        }).await;
        let (client, sid, _route, identity_rx, admission_token, expr, deadline, headroom) =
            match prepared {
                Ok(prepared) => prepared,
                Err(error) => {
                    return if method == "sendMessage" {
                        Ok(rejection(&lane, None, error))
                    } else {
                        Err(error)
                    };
                }
            };
        if method == "sendMessage" && stop.as_ref().is_some_and(|rx| *rx.borrow()) {
            return Ok(cancelled());
        }
        // Consume received native identity evidence before abandoning
        // the invocation on shutdown; do not race it outside the lane.
        let result = if let Some(rx) = identity_rx {
            evaluate_turn(
                &client,
                &sid,
                &expr,
                timeout,
                &lane,
                &admission_token,
                binding,
                rx,
                stop,
                self.stopping.subscribe(),
            )
            .await
        } else {
            self.while_serving(client.evaluate_json_until(&sid, &expr, deadline, headroom))
                .await
        };
        match result {
            Ok(val)
                if method == "createProject"
                    && val["state"] != "ok"
                    && !(val["state"] == "error"
                        && matches!(
                            val["creation_outcome"].as_str(),
                            Some("rejected" | "unknown")
                        )) =>
            {
                Ok(json!({"state":"error", "error":"project_create_unknown",
                    "detail":"page driver returned no creation outcome", "phase":"cdp_reply",
                    "creation_outcome":"unknown"}))
            }
            Ok(val) => Ok(val),
            Err(err) => {
                let disconnected = matches!(err.code, "cdp_disconnected" | "cdp_queue_closed");
                let detached = err.code == "cdp_operation_rejected"
                    || err.detail.contains("Execution context was destroyed")
                    || err.detail.contains("Session with given id not found");
                if disconnected || detached {
                    // A stale reply cannot tear down a replacement host.
                    let mut guard = self.state.lock().await;
                    if guard.host.as_ref().is_some_and(|host| {
                        Arc::ptr_eq(&host.client.generation, &client.generation)
                    }) {
                        if disconnected {
                            let _ = self.stop_host(&mut guard).await;
                        } else if guard.session_id.as_deref() == Some(sid.as_str()) {
                            guard.session_id = None;
                        }
                    }
                }
                if method == "createProject"
                    && !matches!(
                        err.code,
                        "cdp_queue_timeout"
                            | "cdp_queue_closed"
                            | "cdp_queue_full"
                            | "cdp_request_too_large"
                    )
                {
                    Ok(
                        json!({"state":"error", "error":err.code, "detail":err.detail,
                        "phase":"cdp_reply", "creation_outcome":"unknown"}),
                    )
                } else {
                    Err(err)
                }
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
        Box::pin(self.driver_status(StatusScope::Full))
    }

    fn account_status(&self) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.driver_status(StatusScope::Account))
    }

    fn catalog_status(&self) -> BoxFuture<'_, Result<Value>> {
        Box::pin(self.driver_status(StatusScope::Catalog))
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
            self.ensure_ready_and_call("listProjects", params, PROJECT_BUDGET)
                .await
        })
    }

    fn read_project(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("readProject", params, PROJECT_BUDGET)
                .await
        })
    }

    fn create_project(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            self.ensure_ready_and_call("createProject", params, PROJECT_BUDGET)
                .await
        })
    }

    fn send_message<'a>(
        &'a self,
        mut params: Value,
        events: Option<LaneSender>,
        binding: Option<&'a ThreadLease>,
        stop: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'a, Result<Value>> {
        let timeout = if events.is_some() {
            params["push_events"] = json!(true);
            Duration::from_secs(2 * 60 * 60 + 30)
        } else {
            let wait_ms = params["wait_ms"].as_u64().unwrap_or(30_000).min(300_000);
            Duration::from_millis(wait_ms + 45_000)
        };
        Box::pin(self.call_host("sendMessage", params, timeout, events, binding, stop))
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

    fn control_op(&self, op: &str, params: Value) -> BoxFuture<'_, Result<Value>> {
        let timeout = match op {
            "deleteConnector"
            | "updateConnector"
            | "connectorActions"
            | "dotRuntime"
            | "dotStartThread"
            | "dotDm"
            | "dotRoomSend"
            | "dotAutomationManage"
            | "manageAutomation"
            | "libraryWriteInline"
            | "updateProject"
            | "deleteProject"
            | "branchChat" => Duration::from_secs(45),
            "searchChats"
            | "updateChat"
            | "deleteChat"
            | "listChatFiles"
            | "lockChat"
            | "projectMemberships"
            | "listProjectFiles"
            | "dotPrimary"
            | "dotGet"
            | "dotThreads"
            | "dotActivity"
            | "dotRoomMessages"
            | "dotAutomationsList"
            | "listMemories"
            | "deleteMemory"
            | "updateMemoryStatus"
            | "getInstructions"
            | "updateInstructions"
            | "listAutomations"
            | "getUserSettings"
            | "setDefaultModel"
            | "libraryList"
            | "libraryRecents"
            | "librarySearch"
            | "libraryGetFile"
            | "libraryStorage"
            | "libraryMkdir"
            | "libraryRename"
            | "libraryMove"
            | "libraryTrash"
            | "libraryRestore"
            | "libraryFavorites"
            | "libraryFavoriteAdd"
            | "libraryFavoriteRemove" => Duration::from_secs(30),
            other => {
                let bad = other.to_owned();
                return Box::pin(async move {
                    Err(ProviderError::bad_request(
                        "unknown_control_op",
                        format!("unsupported control operation '{bad}'"),
                    ))
                });
            }
        };
        let method = op.to_owned();
        Box::pin(async move { self.ensure_ready_and_call(&method, params, timeout).await })
    }
}

/// The lane's narrow effect-boundary exchange on the captured CDP pipe.
#[allow(clippy::too_many_arguments)]
async fn evaluate_turn(
    client: &crate::cdp::CdpClient,
    sid: &str,
    expr: &str,
    timeout: Duration,
    lane: &str,
    admission_token: &str,
    binding: Option<&ThreadLease>,
    mut rx: tokio::sync::mpsc::Receiver<IdentityEvent>,
    mut stop: Option<watch::Receiver<bool>>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<Value> {
    let shutting_down =
        || ProviderError::unavailable("provider_shutting_down", "provider is shutting down");
    let stopped = || {
        ProviderError::unavailable(
            "chatgpt_generation_stopped",
            "native generation stopped before admission",
        )
    };
    let reject_before_effect = |identity: Option<&DispatchIdentity>,
                                error: ProviderError|
     -> Result<Value> { Ok(rejection(lane, identity, error)) };
    if *shutdown.borrow() {
        return reject_before_effect(None, shutting_down());
    }
    if stop.as_ref().is_some_and(|rx| *rx.borrow()) {
        return reject_before_effect(None, stopped());
    }
    let stop_expr = format!(
        "globalThis.__termuxChatGptDriver.stopGeneration({})",
        json!({"lane_id":lane,"admission_token":admission_token})
    );
    let mut evaluation = std::pin::pin!(client.evaluate_json(sid, expr, timeout));
    let mut admitted: Option<DispatchIdentity> = None;
    let mut ack_reply = None;
    let mut identity_open = true;
    let mut reserved = false;
    let mut stop_requested = false;
    let mut stopping: Option<BoxFuture<'_, Result<Value>>> = None;
    let mut end: Option<Result<Value>> = None;
    let value = loop {
        // Closing the receiver is the boundary: drain all accepted
        // identity events, including those queued during select polling.
        if !identity_open {
            if let Some(result) = end.take() {
                break result?;
            }
        }
        tokio::select! {
            biased;
            event = rx.recv(), if identity_open => match event {
                Some(IdentityEvent::Reserved { token }) => {
                    if token != admission_token || reserved {
                        return Err(ProviderError::unavailable("dispatch_identity_invalid", "invalid native reservation"));
                    }
                    reserved = true;
                }
                Some(IdentityEvent::Admission { token, identity }) => {
                    if token != admission_token || !reserved || admitted.is_some() || !identity.valid() {
                        return Err(ProviderError::unavailable("dispatch_identity_invalid", "invalid or duplicate native admission"));
                    }
                    // A visited, validated gate without an ACK proves
                    // nonexecution. Never discard that proof on cancellation.
                    if *shutdown.borrow() {
                        return reject_before_effect(Some(&identity), shutting_down());
                    }
                    if end.as_ref().is_some_and(Result::is_err) {
                        // The drained gate still proves nonexecution even
                        // when the evaluation error won the select.
                        return reject_before_effect(Some(&identity), end.take().unwrap().unwrap_err());
                    }
                    if end.is_some() { continue; }
                    if stop.as_ref().is_some_and(|rx| *rx.borrow()) {
                        let result = reject_before_effect(Some(&identity), stopped());
                        if let Some(f) = stopping.take() { let _ = f.await; }
                        else if !stop_requested {
                            let _ = client.evaluate_json(sid, &stop_expr, Duration::from_secs(15)).await;
                        }
                        return result;
                    }
                    if let Some(binding) = binding {
                        if let Err(error) = binding.refine_identity(lane, &identity) {
                            // No ACK was attempted. Preserve the storage/identity
                            // failure as an error; do not clear an uncertain row.
                            return Err(ProviderError {
                                detail: format!("native dispatch not acknowledged; pending identity refinement failed: {}", error.detail),
                                ..error
                            });
                        }
                    }
                    if *shutdown.borrow() {
                        return reject_before_effect(Some(&identity), shutting_down());
                    }
                    if stop.as_ref().is_some_and(|rx| *rx.borrow()) {
                        let result = reject_before_effect(Some(&identity), stopped());
                        if let Some(f) = stopping.take() { let _ = f.await; }
                        else if !stop_requested {
                            let _ = client.evaluate_json(sid, &stop_expr, Duration::from_secs(15)).await;
                        }
                        return result;
                    }
                    // This exact CDP generation, page and token own the one-shot gate.
                    // A failed/uncertain ACK must never be retried through a new host.
                    let ack = format!("globalThis.__termuxChatGptDriver.acknowledgeAdmission({}, {})",
                        json!(lane), json!(admission_token));
                    admitted = Some(identity);
                    ack_reply = client.evaluate_json(sid, &ack, Duration::from_secs(10)).await.ok().and_then(|value| value.as_bool());
                    // A false or lost ACK reply does not by itself prove
                    // nonexecution. Keep the original result/identity route,
                    // never submit another ACK or move to a new host.
                }
                Some(IdentityEvent::ConversationIdentity { token, chat_id }) => {
                    let Some(identity) = admitted.as_mut() else {
                        return Err(ProviderError::unavailable("dispatch_identity_invalid", "conversation identity preceded admission"));
                    };
                    if token != admission_token || identity.chat_id.as_ref().is_some_and(|id| id != &chat_id) {
                        return Err(ProviderError::unavailable("dispatch_identity_changed", "native conversation differs from admitted identity"));
                    }
                    identity.chat_id = Some(chat_id);
                    if !identity.valid() {
                        return Err(ProviderError::unavailable("dispatch_identity_invalid", "invalid native conversation identity"));
                    }
                    if let Some(binding) = binding {
                        binding.refine_identity(lane, identity)?;
                    }
                }
                None => identity_open = false,
            },
            result = &mut evaluation, if end.is_none() => {
                rx.close();
                end = Some(result);
            }
            // Absence of a gate event alone cannot qualify the hook in
            // an unverified native version. Preserve possible effects.
            _ = async { shutdown.wait_for(|v| *v).await.map(|_| ()) }, if end.is_none() => {
                rx.close();
                end = Some(Err(shutting_down()));
            }
            request = async {
                stop.as_mut().unwrap().wait_for(|v| *v).await.map(|_| ())
            }, if end.is_none() && reserved && !stop_requested && stop.is_some() => {
                stop_requested = true;
                if request.is_ok() {
                    // Same CDP session and invocation token. Continue polling
                    // the native result while the scoped stop is outstanding.
                    let expr = stop_expr.clone();
                    stopping = Some(Box::pin(async move {
                        client.evaluate_json(sid, &expr, Duration::from_secs(15)).await
                    }));
                }
            }
            _ = async { stopping.as_mut().unwrap().await }, if end.is_none() && stopping.is_some() => {
                stopping = None;
            }
        }
    };
    let outcome = parse_turn_outcome(&value)?;
    if value["lane_id"] != lane {
        return Err(ProviderError::unavailable(
            "dispatch_identity_changed",
            "native result differs from requested lane",
        ));
    }
    if outcome == TurnOutcome::Rejected {
        if admitted.as_ref().is_some_and(|original| {
            ack_reply == Some(true)
                || DispatchIdentity::read(&value, lane).as_ref() != Some(original)
        }) {
            return Err(ProviderError::unavailable(
                "dispatch_admission_unknown",
                "rejection contradicts native admission",
            ));
        }
    } else if ack_reply == Some(false) && outcome != TurnOutcome::Unknown {
        return Err(ProviderError::unavailable(
            "dispatch_admission_unknown",
            "native execution contradicts explicit admission refusal",
        ));
    } else if let Some(observed) = DispatchIdentity::from_result(&value, lane) {
        if !admitted.as_ref().is_some_and(|identity| {
            observed.agrees_with(identity) && observed.chat_id == identity.chat_id
        }) {
            return Err(ProviderError::unavailable(
                "dispatch_identity_changed",
                "native result does not match original admission",
            ));
        }
    } else if outcome != TurnOutcome::Unknown {
        return Err(ProviderError::unavailable(
            "dispatch_identity_invalid",
            "native result lacks admission identity",
        ));
    }
    Ok(value)
}

// Synthetic Native callbacks are produced by the real Page Driver in Node.
// Replay only those public/identity binding envelopes through the actual CDP
// parser, lane and admission owner. No real renderer or account is contacted.
#[cfg(test)]
pub(crate) async fn fixture_page_driver_stream(
    params: &Value,
    mode: &str,
    events: Option<LaneSender>,
    binding: Option<&ThreadLease>,
    stop: Option<watch::Receiver<bool>>,
    gap: Duration,
) -> Result<Value> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let run = tokio::process::Command::new("node")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "--test",
            "--test-reporter=tap",
            "--test-name-pattern=^A5 native callback fixture for official Responses consumer$",
            "tests/page_driver.test.mjs",
        ])
        .env(
            "TERMUX_TEST_A5_SEND",
            json!({"params":params,"mode":mode}).to_string(),
        )
        .output()
        .await
        .unwrap();
    let stdout = String::from_utf8(run.stdout).unwrap();
    assert!(run.status.success(), "{stdout}");
    // TAP escapes backslashes in diagnostics; hex is a test-only envelope.
    let raw = stdout
        .lines()
        .find_map(|line| line.strip_prefix("# A5_STREAM_RESULT="))
        .unwrap();
    assert_eq!(raw.len() % 2, 0);
    let bytes: Vec<_> = (0..raw.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).unwrap())
        .collect();
    let proof: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(proof["sends"], if mode == "ack-cooldown" { 0 } else { 1 });
    let lane = params["lane_id"].as_str().unwrap();
    let token = "fixture-gate-1";
    let (left, right) = tokio::io::duplex(65536);
    let (lr, lw) = tokio::io::split(left);
    let (rr, mut rw) = tokio::io::split(right);
    let client = crate::cdp::CdpClient::from_pipe(lr, lw, "fixture-page-driver".into());
    let (tx, rx) = tokio::sync::mpsc::channel(3);
    let _route = client
        .route_stream("session", lane, events, Some(tx))
        .unwrap();
    let (_shutdown, shutdown_rx) = watch::channel(false);
    let ack_expression = format!(
        "globalThis.__termuxChatGptDriver.acknowledgeAdmission({}, {})",
        json!(lane),
        json!(token)
    );
    let accepted_ack = mode != "ack-cooldown";
    let inline_gap = mode.starts_with("review-inline-");
    let r2_gap = mode.starts_with("r2-") || mode.starts_with("r3-") || mode.starts_with("w2-");
    let peer = tokio::spawn(async move {
        let mut reader = BufReader::new(rr);
        let mut frame = Vec::new();
        reader.read_until(0, &mut frame).await.unwrap();
        let initial: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
        let envelope = |payload: &Value| {
            format!(
                "{}\0",
                json!({"method":"Runtime.bindingCalled","sessionId":"session","params":{"name":STREAM_BINDING,"payload":payload.to_string()}})
            )
        };
        let identity = proof["identity"].as_array().unwrap();
        assert_eq!(identity[0]["kind"], "reserved");
        assert_eq!(identity[1]["kind"], "admission");
        for event in &identity[..2] {
            rw.write_all(envelope(event).as_bytes()).await.unwrap();
        }
        frame.clear();
        reader.read_until(0, &mut frame).await.unwrap();
        let ack: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
        assert_eq!(ack["params"]["expression"], ack_expression);
        rw.write_all(
            format!(
                "{}\0",
                json!({"id":ack["id"],"result":{"result":{"value":accepted_ack}}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        for event in &identity[2..] {
            rw.write_all(envelope(event).as_bytes()).await.unwrap();
        }
        // Delay later callbacks, not the initial public progress. For
        // held presentation fixtures also separate the first source switch
        // from the initial snapshot. The final gap exercises the idle limit.
        for event in proof["events"].as_array().unwrap() {
            if (r2_gap
                || event["item_id"] == "answer:final"
                || event["item_id"] == "mcp:result"
                || (inline_gap && event["item_id"] == "mcp:call" && event["committed"] == false))
                && !gap.is_zero()
            {
                tokio::time::sleep(gap).await;
            }
            rw.write_all(envelope(event).as_bytes()).await.unwrap();
        }
        rw.write_all(
            format!(
                "{}\0",
                json!({"id":initial["id"],"result":{"result":{"value":proof["result"]}}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        // Hold the pipe until evaluate_turn has drained original identities.
        reader.read_until(0, &mut Vec::new()).await.ok();
    });
    let result = evaluate_turn(
        &client,
        "session",
        "fixture_page_driver()",
        Duration::from_secs(45),
        lane,
        token,
        binding,
        rx,
        stop,
        shutdown_rx,
    )
    .await;
    peer.abort();
    result
}

#[cfg(test)]
pub(crate) async fn fixture_identity_at_delivery_deadline(
    payload: &Value,
    binding: &ThreadLease,
    stop: Option<watch::Receiver<bool>>,
) -> Result<Value> {
    use std::future::poll_fn;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let lane = payload["lane_id"].as_str().unwrap();
    let user = payload["native_candidate"]["messages"][0]["id"]
        .as_str()
        .unwrap();
    let identity = DispatchIdentity {
        account_id: "fixture-account".into(),
        project_id: payload["project_id"].as_str().map(ToOwned::to_owned),
        chat_id: None,
        user_message_id: user.into(),
        parent_message_id: "actual-parent".into(),
    };
    let deadline = tokio::time::Instant::now() + crate::stream::SSE_LIMIT;
    let (client_pipe, peer_pipe) = tokio::io::duplex(65536);
    let (reader, writer) = tokio::io::split(client_pipe);
    let (peer_reader, mut peer_writer) = tokio::io::split(peer_pipe);
    let client = crate::cdp::CdpClient::from_pipe(reader, writer, "fixture-generation".into());
    let (tx, rx) = tokio::sync::mpsc::channel(3);
    let _route = client
        .route_stream("session", lane, None, Some(tx.clone()))
        .unwrap();
    let peer_tx = tx.clone();
    let (_shutdown, shutdown_rx) = watch::channel(false);
    let (finish, finished) = tokio::sync::oneshot::channel();
    let ack_expression = format!(
        "globalThis.__termuxChatGptDriver.acknowledgeAdmission({}, \"token\")",
        json!(lane)
    );
    let peer = tokio::spawn(async move {
        let mut reader = BufReader::new(peer_reader);
        let mut frame = Vec::new();
        reader.read_until(0, &mut frame).await.unwrap();
        let initial: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
        assert_eq!(initial["sessionId"], "session");
        peer_tx
            .send(IdentityEvent::Reserved {
                token: "token".into(),
            })
            .await
            .unwrap();
        peer_tx
            .send(IdentityEvent::Admission {
                token: "token".into(),
                identity,
            })
            .await
            .unwrap();
        frame.clear();
        reader.read_until(0, &mut frame).await.unwrap();
        let ack: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
        assert_eq!(ack["params"]["expression"], ack_expression);
        let reply = json!({"id":ack["id"],"result":{"result":{"value":true}}});
        peer_writer
            .write_all(format!("{reply}\0").as_bytes())
            .await
            .unwrap();
        let _ = finished.await;
    });
    let mut owner = std::pin::pin!(evaluate_turn(
        &client,
        "session",
        "fixture_start()",
        crate::stream::SSE_LIMIT + Duration::from_secs(30),
        lane,
        "token",
        Some(binding),
        rx,
        stop,
        shutdown_rx,
    ));
    let mut injected = false;
    let result = poll_fn(|cx| {
        let result = owner.as_mut().poll(cx);
        if result.is_pending() && !injected && tokio::time::Instant::now() >= deadline {
            let pending = binding.entry().unwrap().sending.unwrap();
            assert!(pending.admitted && pending.chat_id.is_none());
            tx.try_send(IdentityEvent::ConversationIdentity {
                token: "token".into(),
                chat_id: "exact-deadline-chat".into(),
            })
            .unwrap();
            injected = true;
        }
        result
    })
    .await;
    let _ = finish.send(());
    peer.await.unwrap();
    assert!(injected);
    assert_eq!(
        binding.entry().unwrap().sending.unwrap().chat_id.as_deref(),
        Some("exact-deadline-chat")
    );
    result
}

#[cfg(test)]
mod outcome_tests {
    use super::*;

    #[tokio::test]
    async fn native_gate_persists_actual_identity_before_exact_session_ack_and_chat_before_result()
    {
        use crate::session::{PendingSend, ResponseThreadMap};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        for mode in [
            "accept",
            "wrong_token",
            "wrong_identity",
            "lost_ack",
            "ack_error_with_result",
            "ack_refused",
            "refused_with_result",
            "contradictory_rejection",
            "missing_gate",
            "unknown_before_gate",
            "shutdown_at_gate",
            "shutdown_with_identity",
            "shutdown_with_reserved_identity",
            "error_with_reserved_gate",
            "cancel_at_gate",
            "shutdown_without_gate",
        ] {
            let root = std::env::temp_dir().join(format!(
                "native-gate-{}",
                crate::config::random_hex(8).unwrap()
            ));
            std::fs::create_dir(&root).unwrap();
            std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
            let store = Arc::new(ResponseThreadMap::open(&root).unwrap());
            let key = "response:lane";
            let binding = store.lease(key).unwrap();
            binding
                .mark_sending(PendingSend {
                    lane_id: "lane".into(),
                    user_message_id: Some("user".into()),
                    parent: Some("planned".into()),
                    project_id: Some("project".into()),
                    input_len: 1,
                    input_sha256: [7; 32],
                    ..PendingSend::default()
                })
                .unwrap();
            let path = root.join("bindings").join(format!(
                "{}.json",
                crate::session::sha256_hex(key.as_bytes())
            ));
            let (left, right) = tokio::io::duplex(65536);
            let (lr, lw) = tokio::io::split(left);
            let (rr, mut rw) = tokio::io::split(right);
            let client = crate::cdp::CdpClient::from_pipe(lr, lw, "fixture-generation".into());
            let (tx, rx) = tokio::sync::mpsc::channel(3);
            let _route = client
                .route_stream("session", "lane", None, Some(tx.clone()))
                .unwrap();
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let _shutdown_guard = shutdown_tx.clone();
            let (stop_tx, stop_rx) = watch::channel(false);
            let _stop_guard = stop_tx.clone();
            let peer = tokio::spawn(async move {
                let mut br = BufReader::new(rr);
                let mut frame = Vec::new();
                br.read_until(0, &mut frame).await.unwrap();
                let initial: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
                assert_eq!(initial["sessionId"], "session");
                let identity = json!({"account_id":"account","project_id":"project","chat_id":null,
                    "user_message_id":if mode=="wrong_identity" {"wrong"} else {"user"}, "parent_message_id":"actual-parent"});
                let native_event = |payload: Value| {
                    let msg = json!({"method":"Runtime.bindingCalled","sessionId":"session","params":{
                        "name":STREAM_BINDING,"payload":payload.to_string()}});
                    format!("{msg}\0")
                };
                let mut result = identity.clone();
                result["state"] = json!("settled");
                result["lane_id"] = json!("lane");
                result["chat_id"] = json!("new-chat");
                if mode == "unknown_before_gate" {
                    let r = json!({"id":initial["id"],"result":{"result":{"value":{
                        "state":"unknown", "lane_id":"lane", "error":"backend_http_429", "retry_after":"45"
                    }}}});
                    rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    return;
                }
                if mode == "missing_gate" {
                    let r = json!({"id":initial["id"],"result":{"result":{"value":result}}});
                    rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
                    return;
                }
                if mode == "error_with_reserved_gate" {
                    tx.send(IdentityEvent::Reserved {
                        token: "token".into(),
                    })
                    .await
                    .unwrap();
                    let permit = tx.reserve().await.unwrap();
                    let reply = json!({"id":initial["id"],"error":{"message":"native evaluation failed before ACK"}});
                    rw.write_all(format!("{reply}\0").as_bytes()).await.unwrap();
                    tx.closed().await;
                    permit.send(IdentityEvent::Admission {
                        token: "token".into(),
                        identity: serde_json::from_value(identity.clone()).unwrap(),
                    });
                    assert!(tokio::time::timeout(
                        Duration::from_millis(150),
                        br.read_until(0, &mut Vec::new())
                    )
                    .await
                    .is_err());
                    return;
                }
                if matches!(
                    mode,
                    "shutdown_at_gate" | "shutdown_without_gate" | "cancel_at_gate"
                ) {
                    tx.send(IdentityEvent::Reserved {
                        token: "token".into(),
                    })
                    .await
                    .unwrap();
                    if mode != "shutdown_without_gate" {
                        tx.send(IdentityEvent::Admission {
                            token: "token".into(),
                            identity: serde_json::from_value(identity.clone()).unwrap(),
                        })
                        .await
                        .unwrap();
                    }
                    if mode == "cancel_at_gate" {
                        stop_tx.send_replace(true);
                        frame.clear();
                        br.read_until(0, &mut frame).await.unwrap();
                        let stop: Value =
                            serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
                        let expr = stop["params"]["expression"].as_str().unwrap();
                        let arg = expr
                            .strip_prefix("globalThis.__termuxChatGptDriver.stopGeneration(")
                            .unwrap()
                            .strip_suffix(')')
                            .unwrap();
                        assert_eq!(
                            serde_json::from_str::<Value>(arg).unwrap(),
                            json!({"lane_id":"lane","admission_token":"token"})
                        );
                        assert!(
                            path.exists(),
                            "driver must leave pending ownership to the caller"
                        );
                        shutdown_tx.send_replace(true);
                        let reply = json!({"id":stop["id"],"result":{"result":{"value":{"state":"rejected","executed":false,"lane_id":"lane"}}}});
                        rw.write_all(format!("{reply}\0").as_bytes()).await.unwrap();
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        return;
                    }
                    shutdown_tx.send_replace(true);
                    assert!(tokio::time::timeout(
                        Duration::from_millis(150),
                        br.read_until(0, &mut Vec::new())
                    )
                    .await
                    .is_err());
                    return;
                }
                let token = if mode == "wrong_token" {
                    "stale-token"
                } else {
                    "token"
                };
                rw.write_all(
                    native_event(json!({"kind":"reserved","lane_id":"lane","token":"token"}))
                        .as_bytes(),
                )
                .await
                .unwrap();
                rw.write_all(native_event(json!({"kind":"admission","lane_id":"lane","token":token,"identity":identity})).as_bytes()).await.unwrap();
                frame.clear();
                if mode == "wrong_identity" || mode == "wrong_token" {
                    assert!(
                        tokio::time::timeout(
                            Duration::from_millis(150),
                            br.read_until(0, &mut frame)
                        )
                        .await
                        .is_err(),
                        "unqualified gate must never emit an ACK"
                    );
                    return;
                }
                br.read_until(0, &mut frame).await.unwrap();
                let ack: Value = serde_json::from_slice(&frame[..frame.len() - 1]).unwrap();
                assert_eq!(ack["sessionId"], "session");
                assert_eq!(
                    ack["params"]["expression"],
                    r#"globalThis.__termuxChatGptDriver.acknowledgeAdmission("lane", "token")"#
                );
                let persisted: Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                assert_eq!(persisted["entry"]["sending"]["admitted"], true);
                assert_eq!(persisted["entry"]["sending"]["parent"], "actual-parent");
                assert_eq!(persisted["entry"]["sending"]["account_id"], "account");
                if mode == "lost_ack" {
                    return;
                }
                let r = if mode == "ack_error_with_result" {
                    json!({"id":ack["id"],"error":{"message":"ACK reply unavailable"}})
                } else {
                    json!({"id":ack["id"],"result":{"result":{"value":!matches!(mode,"ack_refused"|"refused_with_result")}}})
                };
                rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
                if mode == "shutdown_with_reserved_identity" {
                    let permit = tx.reserve().await.unwrap();
                    shutdown_tx.send_replace(true);
                    tx.closed().await;
                    permit.send(IdentityEvent::ConversationIdentity {
                        token: "token".into(),
                        chat_id: "new-chat".into(),
                    });
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    return;
                }
                if mode == "shutdown_with_identity" {
                    tx.send(IdentityEvent::ConversationIdentity {
                        token: "token".into(),
                        chat_id: "new-chat".into(),
                    })
                    .await
                    .unwrap();
                    shutdown_tx.send_replace(true);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    return;
                }
                if matches!(mode, "ack_refused" | "contradictory_rejection") {
                    result["state"] = json!("rejected");
                    result["executed"] = json!(false);
                    result["chat_id"] = Value::Null;
                } else {
                    rw.write_all(native_event(json!({"kind":"conversation_identity","lane_id":"lane","token":"token","chat_id":"new-chat"})).as_bytes()).await.unwrap();
                }
                let r = json!({"id":initial["id"],"result":{"result":{"value":result}}});
                rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
                // Give the actor time to deliver its final reply before closing.
                tokio::time::sleep(Duration::from_millis(20)).await;
            });
            let result = evaluate_turn(
                &client,
                "session",
                "fixture_start()",
                Duration::from_secs(3),
                "lane",
                "token",
                Some(&binding),
                rx,
                (mode == "cancel_at_gate").then_some(stop_rx),
                shutdown_rx,
            )
            .await;
            peer.await.unwrap();
            if matches!(
                mode,
                "shutdown_at_gate" | "cancel_at_gate" | "error_with_reserved_gate"
            ) {
                let value = result.unwrap();
                assert_eq!(TurnOutcome::parse(&value), Ok(TurnOutcome::Rejected));
                if mode == "error_with_reserved_gate" {
                    assert!(value["detail"]
                        .as_str()
                        .unwrap()
                        .contains("native evaluation failed before ACK"));
                } else {
                    assert_eq!(
                        value["error"],
                        if mode == "cancel_at_gate" {
                            "chatgpt_generation_stopped"
                        } else {
                            "provider_shutting_down"
                        }
                    );
                }
                assert!(binding.entry().unwrap().sending.is_some());
                binding.reject_pending("lane", &value).unwrap();
                assert!(binding.entry().is_none());
                drop(binding);
                drop(store);
                drop(_route);
                drop(client);
                assert!(ResponseThreadMap::open(&root).unwrap().get(key).is_none());
                std::fs::remove_dir_all(root).unwrap();
                continue;
            }
            let p = store.get(key).unwrap().sending.unwrap();
            if matches!(mode, "accept" | "ack_error_with_result") {
                assert_eq!(result.unwrap()["chat_id"], "new-chat");
                assert_eq!(p.chat_id.as_deref(), Some("new-chat"));
                assert!(p.admitted);
            } else if mode == "ack_refused" {
                let value = result.unwrap();
                assert_eq!(value["state"], "rejected");
                assert!(p.admitted);
                binding.reject_pending("lane", &value).unwrap();
                assert!(binding.entry().is_none());
            } else if mode == "unknown_before_gate" {
                let value = result.unwrap();
                assert_eq!(value["error"], "backend_http_429");
                assert_eq!(value["retry_after"], "45");
                assert!(!p.admitted);
                assert!(p.chat_id.is_none());
            } else {
                assert!(result.is_err(), "{mode}");
                assert_eq!(
                    p.admitted,
                    matches!(
                        mode,
                        "lost_ack"
                            | "contradictory_rejection"
                            | "refused_with_result"
                            | "shutdown_with_identity"
                            | "shutdown_with_reserved_identity"
                    )
                );
                assert_eq!(
                    p.chat_id.as_deref(),
                    matches!(
                        mode,
                        "refused_with_result"
                            | "shutdown_with_identity"
                            | "shutdown_with_reserved_identity"
                    )
                    .then_some("new-chat")
                );
            }
            drop(binding);
            drop(store);
            drop(_route);
            drop(client);
            let reopened = ResponseThreadMap::open(&root).unwrap();
            if mode == "ack_refused" {
                assert!(reopened.get(key).is_none());
            } else {
                assert_eq!(reopened.get(key).unwrap().sending.unwrap(), p);
            }
            drop(reopened);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn pre_invocation_host_failure_does_not_strand_pending_intent() {
        use crate::session::{PendingSend, ResponseThreadMap};
        let root = std::env::temp_dir().join(format!(
            "cgp-no-rootfs-{}",
            crate::config::random_hex(8).unwrap()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let store = Arc::new(ResponseThreadMap::open(&root).unwrap());
        let cfg = ProviderConfig {
            host: crate::config::HostConfig {
                rootfs: Some(root.join("missing-rootfs")),
                profile_dir: Some(root.join("profile")),
                ..Default::default()
            },
            ..Default::default()
        };
        let driver = CdpDriver::new(cfg, root.clone(), 0, Arc::new(RwLock::new(None)));
        let binding = store.lease("session:probe").unwrap();
        for lane in ["first", "second"] {
            binding
                .mark_sending(PendingSend {
                    lane_id: lane.into(),
                    ..Default::default()
                })
                .unwrap();
            let value = driver
                .send_message(json!({"lane_id":lane}), None, Some(&binding), None)
                .await
                .unwrap();
            // OwnedHost self-execs the current executable as supervisor.
            // A Rust test harness cannot implement that command; qualify
            // the missing-rootfs error separately with the real binary.
            assert_eq!(value["error"], "host_supervisor_exited");
            assert_eq!(TurnOutcome::parse(&value), Ok(TurnOutcome::Rejected));
            assert!(binding.entry().unwrap().sending.is_some());
            binding.reject_pending(lane, &value).unwrap();
            assert!(binding.entry().is_none());
        }
        driver.begin_shutdown();
        binding
            .mark_sending(PendingSend {
                lane_id: "shutdown".into(),
                ..Default::default()
            })
            .unwrap();
        let value = driver
            .send_message(json!({"lane_id":"shutdown"}), None, Some(&binding), None)
            .await
            .unwrap();
        assert_eq!(value["error"], "provider_shutting_down");
        assert_eq!(TurnOutcome::parse(&value), Ok(TurnOutcome::Rejected));
        assert!(binding.entry().unwrap().sending.is_some());
        binding.reject_pending("shutdown", &value).unwrap();
        assert!(binding.entry().is_none());
        drop(binding);
        drop(store);
        assert!(ResponseThreadMap::open(&root)
            .unwrap()
            .get("session:probe")
            .is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typed_outcome_requires_consistent_pre_dispatch_evidence() {
        for state in ["settled", "stopped", "failed", "unknown", "in_progress"] {
            assert!(TurnOutcome::parse(&json!({"state":state})).is_ok());
            assert!(TurnOutcome::parse(&json!({"state":state,"executed":false})).is_err());
        }
        assert_eq!(
            TurnOutcome::parse(&json!({"state":"rejected","executed":false})).unwrap(),
            TurnOutcome::Rejected
        );
        for value in [
            json!({"state":"rejected"}),
            json!({"state":"error","executed":false}),
            json!({"state":"ready"}),
            json!({"state":"future"}),
            json!({}),
        ] {
            assert!(TurnOutcome::parse(&value).is_err());
        }
    }
}
