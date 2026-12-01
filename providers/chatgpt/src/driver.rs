//! Abstract `DriverBackend` trait + real CDP-backed `CdpDriver` executing
//! the clean-room `page_driver.js` inside the owned Linux ChatGPT AppHost.

use crate::cdp::{IdentityEvent, LaneSender, ORCH_WAKE_BINDING, STREAM_BINDING};
use crate::config::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::host::OwnedHost;
use crate::session::{control_user_uuid, DispatchIdentity, PendingBinding};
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

pub use crate::chatgpt_control::TurnOutcome;

pub fn parse_turn_outcome(value: &Value) -> Result<TurnOutcome> {
    TurnOutcome::parse(value)
        .map_err(|detail| ProviderError::unavailable("completion_outcome_unknown", detail))
}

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
    fn send_message(
        &self,
        params: Value,
        binding: Option<PendingBinding>,
    ) -> BoxFuture<'_, Result<Value>>;
    fn stream_message(
        &self,
        params: Value,
        _events: LaneSender,
        binding: Option<PendingBinding>,
        mut stop: watch::Receiver<bool>,
    ) -> BoxFuture<'_, Result<Value>> {
        // Substitute drivers share the explicit stop convention. The CDP
        // implementation below owns the exact native reservation boundary.
        Box::pin(async move {
            let lane = params["lane_id"].clone();
            let mut result = self.send_message(params, binding);
            tokio::select! {
                biased;
                result = &mut result => result,
                request = async { stop.wait_for(|v| *v).await.map(|_| ()) } => {
                    if request.is_ok() {
                        let _ = self.stop_generation(json!({"lane_id":lane})).await;
                    }
                    result.await
                }
            }
        })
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
}

impl CdpDriver {
    pub fn new(
        config: ProviderConfig,
        home: PathBuf,
        listen_port: u16,
        viewer_slot: ViewerSlot,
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
        self.while_serving(self.call_host(method, arg, timeout, None, None, None))
            .await
    }

    async fn call_host(
        &self,
        method: &str,
        mut arg: Value,
        timeout: Duration,
        events: Option<LaneSender>,
        binding: Option<PendingBinding>,
        stop: Option<watch::Receiver<bool>>,
    ) -> Result<Value> {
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
                    client
                        .request(
                            "Runtime.addBinding",
                            json!({"name": ORCH_WAKE_BINDING}),
                            Some(s.clone()),
                        )
                        .await?;
                    client.route_orch_wake(&s, self.orch_wake.clone());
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
        let mut lane = String::new();
        let _route = if method == "sendMessage" {
            lane = arg["lane_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or(format!("lane_{}", crate::config::random_hex(16)?));
            admission_token = crate::config::random_hex(16)?;
            arg["lane_id"] = json!(lane);
            arg["admission_token"] = json!(admission_token);
            if arg["native_candidate"].is_null() {
                arg["user_message_id"] = json!(control_user_uuid(&lane));
            }
            if stop.as_ref().is_some_and(|rx| *rx.borrow()) {
                return Ok(json!({"state":"rejected","executed":false,"lane_id":lane,
                    "error":"chatgpt_generation_stopped","detail":"client closed before native invocation"}));
            }
            let (identity_tx, rx) = tokio::sync::mpsc::channel(3);
            identity_rx = Some(rx);
            Some(client.route_stream(&sid, &lane, events, Some(identity_tx))?)
        } else {
            None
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
                return await globalThis.__termuxChatGptDriver.{method}({arg_json});\
            }})()"
        );
        let result = if let Some(rx) = identity_rx {
            evaluate_turn(
                &client,
                &sid,
                &expr,
                timeout,
                &lane,
                &admission_token,
                binding.as_ref(),
                rx,
                stop,
            )
            .await
        } else {
            client.evaluate_json(&sid, &expr, timeout).await
        };
        match result {
            Ok(val) => Ok(val),
            Err(err) => {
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
                    } else if (err.code == "cdp_operation_rejected"
                        || err.detail.contains("Execution context was destroyed")
                        || err.detail.contains("Session with given id not found"))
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

    fn send_message(
        &self,
        params: Value,
        binding: Option<PendingBinding>,
    ) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let wait_ms = params
                .get("wait_ms")
                .and_then(Value::as_u64)
                .unwrap_or(30_000)
                .min(300_000);
            self.while_serving(self.call_host(
                "sendMessage",
                params,
                Duration::from_millis(wait_ms + 45_000),
                None,
                binding,
                None,
            ))
            .await
        })
    }

    fn stream_message(
        &self,
        mut params: Value,
        events: LaneSender,
        binding: Option<PendingBinding>,
        stop: watch::Receiver<bool>,
    ) -> BoxFuture<'_, Result<Value>> {
        params["push_events"] = json!(true);
        Box::pin(self.while_serving(self.call_host(
            "sendMessage",
            params,
            Duration::from_secs(2 * 60 * 60 + 30),
            Some(events),
            binding,
            Some(stop),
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

/// The lane's narrow effect-boundary exchange on the captured CDP pipe.
#[allow(clippy::too_many_arguments)]
async fn evaluate_turn(
    client: &crate::cdp::CdpClient,
    sid: &str,
    expr: &str,
    timeout: Duration,
    lane: &str,
    admission_token: &str,
    binding: Option<&PendingBinding>,
    mut rx: tokio::sync::mpsc::Receiver<IdentityEvent>,
    mut stop: Option<watch::Receiver<bool>>,
) -> Result<Value> {
    let mut evaluation = std::pin::pin!(client.evaluate_json(sid, expr, timeout));
    let mut admitted: Option<DispatchIdentity> = None;
    let mut identity_open = true;
    let mut reserved = false;
    let mut stop_requested = false;
    let mut stopping = None;
    let value = loop {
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
                    if stop.as_ref().is_some_and(|rx| *rx.borrow()) {
                        continue;
                    }
                    if let Some(binding) = binding {
                        binding.admit(lane, &identity)?;
                    }
                    // This exact CDP generation, page and token own the one-shot gate.
                    // A failed/uncertain ACK must never be retried through a new host.
                    let ack = format!("globalThis.__termuxChatGptDriver.acknowledgeAdmission({}, {})",
                        json!(lane), json!(admission_token));
                    if client.evaluate_json(sid, &ack, Duration::from_secs(10)).await? != true {
                        return Err(ProviderError::unavailable("dispatch_admission_unknown", "native admission gate no longer accepts ACK"));
                    }
                    admitted = Some(identity);
                }
                Some(IdentityEvent::ConversationIdentity { token, chat_id }) => {
                    let Some(identity) = admitted.as_mut() else {
                        return Err(ProviderError::unavailable("dispatch_identity_invalid", "conversation identity preceded admission"));
                    };
                    if token != admission_token || identity.chat_id.as_ref().is_some_and(|id| id != &chat_id) {
                        return Err(ProviderError::unavailable("dispatch_identity_changed", "native conversation differs from admitted identity"));
                    }
                    if let Some(binding) = binding {
                        binding.observe_chat(lane, &chat_id)?;
                    }
                    identity.chat_id = Some(chat_id);
                    if !identity.valid() {
                        return Err(ProviderError::unavailable("dispatch_identity_invalid", "invalid native conversation identity"));
                    }
                }
                None => identity_open = false,
            },
            result = &mut evaluation => break result?,
            request = async {
                stop.as_mut().unwrap().wait_for(|v| *v).await.map(|_| ())
            }, if reserved && !stop_requested && stop.is_some() => {
                stop_requested = true;
                if request.is_ok() {
                    // Same CDP session and invocation token. Continue polling
                    // the native result while the scoped stop is outstanding.
                    let expr = format!("globalThis.__termuxChatGptDriver.stopGeneration({})",
                        json!({"lane_id":lane,"admission_token":admission_token}));
                    stopping = Some(Box::pin(async move {
                        client.evaluate_json(sid, &expr, Duration::from_secs(15)).await
                    }));
                }
            }
            _ = async { stopping.as_mut().unwrap().await }, if stopping.is_some() => {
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
        if admitted.is_some() {
            return Err(ProviderError::unavailable(
                "dispatch_admission_unknown",
                "rejection after possible dispatch",
            ));
        }
    } else {
        let observed = DispatchIdentity::from_result(&value, lane).ok_or_else(|| {
            ProviderError::unavailable(
                "dispatch_identity_invalid",
                "native result lacks admission identity",
            )
        })?;
        if admitted
            .as_ref()
            .is_none_or(|identity| !observed.agrees_with(identity))
            || admitted
                .as_ref()
                .and_then(|identity| identity.chat_id.as_ref())
                != observed.chat_id.as_ref()
        {
            return Err(ProviderError::unavailable(
                "dispatch_identity_changed",
                "native result does not match original admission",
            ));
        }
    }
    Ok(value)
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
            "missing_gate",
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
            store
                .mark_sending(
                    key,
                    PendingSend {
                        lane_id: "lane".into(),
                        user_message_id: Some("user".into()),
                        parent: Some("planned".into()),
                        project_id: Some("project".into()),
                        input_len: 1,
                        input_sha256: [7; 32],
                        ..PendingSend::default()
                    },
                )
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
                .route_stream("session", "lane", None, Some(tx))
                .unwrap();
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
                if mode == "missing_gate" {
                    let r = json!({"id":initial["id"],"result":{"result":{"value":result}}});
                    rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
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
                let r = json!({"id":ack["id"],"result":{"result":{"value":true}}});
                rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
                rw.write_all(native_event(json!({"kind":"conversation_identity","lane_id":"lane","token":"token","chat_id":"new-chat"})).as_bytes()).await.unwrap();
                let r = json!({"id":initial["id"],"result":{"result":{"value":result}}});
                rw.write_all(format!("{r}\0").as_bytes()).await.unwrap();
                // Give the actor time to deliver its final reply before closing.
                tokio::time::sleep(Duration::from_millis(20)).await;
            });
            let binding = PendingBinding {
                threads: store.clone(),
                key: key.into(),
            };
            let result = evaluate_turn(
                &client,
                "session",
                "fixture_start()",
                Duration::from_secs(3),
                "lane",
                "token",
                Some(&binding),
                rx,
                None,
            )
            .await;
            peer.await.unwrap();
            let p = store.get(key).unwrap().sending.unwrap();
            if mode == "accept" {
                assert_eq!(result.unwrap()["chat_id"], "new-chat");
                assert_eq!(p.chat_id.as_deref(), Some("new-chat"));
                assert!(p.admitted);
            } else {
                assert!(result.is_err(), "{mode}");
                assert_eq!(p.admitted, mode == "lost_ack");
                assert!(p.chat_id.is_none());
            }
            drop(binding);
            drop(store);
            drop(_route);
            drop(client);
            let reopened = ResponseThreadMap::open(&root).unwrap();
            assert_eq!(reopened.get(key).unwrap().sending.unwrap(), p);
            drop(reopened);
            std::fs::remove_dir_all(root).unwrap();
        }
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
