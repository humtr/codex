//! Thin adapters to existing authoritative owners (zero second executor).
//!
//! - ChatGPT sessions/projects: loopback `chatgpt-provider` `/control/*`.
//! - Codex threads/turns: official `codex app-server daemon` via `crates/codex-daemon-client`.
//! - User notifications: `termux-notification` (optional, non-fatal if absent).

use crate::http_client::{
    parse_loopback_base_url, read_control_token, request_json, url_encode, HttpClientError,
    LoopbackEndpoint,
};
use crate::ledger::{
    now_unix, truncate_chars, ChatGptScope, CodexAuthEvidence, CodexBinding, CodexRoute, Ledger,
    MetadataAttempt, MetadataLease, MetadataRegistration, MetadataScope, MetadataTerminal,
    SessionRegistration, WorkRecord,
};
use codex_daemon_client::{extract_item_text, DaemonClient, DaemonError, TurnIntent};
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_PROVIDER_URL: &str = "http://127.0.0.1:4319";
pub const DEFAULT_429_COOLDOWN_SECS: u64 = 60;
pub const DEFAULT_MAX_CONCURRENT_CHATGPT: usize = 2;
const READ_TIMEOUT: Duration = Duration::from_secs(20);
const SEND_TIMEOUT: Duration = Duration::from_secs(90);
const SELECTION_SEND: &str = "/control/send";
pub const PICKER_UNVERIFIED: &str = "chatgpt_picker_selection_unverified";
pub const PICKER_WARNING: &str = "chatgpt_picker_selection_unverified: Provider selection receipt is wire-only; physical picker and inference engine are not attested";
const DAEMON_TIMEOUT: Duration = Duration::from_secs(15);

/// Codex pre-effect refusal retains its phase and original cause. Only
/// these locally produced envelopes prove no turn/start was attempted;
/// a transport failure after an uncertain effect is not a rejection.
#[derive(Debug, Clone, Copy)]
pub(crate) enum CodexPreEffect<'a> {
    Preflight(&'a str),
    Selection,
}

impl<'a> CodexPreEffect<'a> {
    pub(crate) fn parse(error: &'a str) -> Option<Self> {
        error
            .strip_prefix("codex_preflight_failed: ")
            .map(Self::Preflight)
            .or_else(|| {
                error
                    .strip_prefix("codex_selection_rejected_before_turn: ")
                    .map(|_| Self::Selection)
            })
    }

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Preflight(_) => "codex_preflight_failed",
            Self::Selection => "codex_selection_rejected_before_turn",
        }
    }
}

/// Authority decisions use the same cause before readiness and at actual
/// dispatch. The latter has an explicit positive preflight refusal envelope.
pub(crate) fn codex_authority_cause(error: &str) -> Option<&str> {
    let cause = match CodexPreEffect::parse(error) {
        Some(CodexPreEffect::Preflight(cause)) => cause,
        Some(CodexPreEffect::Selection) => return None,
        None => error,
    };
    matches!(
        cause,
        "codex_original_route_unconfirmed"
            | "codex_bound_identity_mismatch"
            | "codex_reported_home_mismatch"
            | "codex_reported_home_unconfirmed"
            | "codex_home_route_changed"
            | "codex_socket_route_not_absolute"
            | "codex_chatgpt_user_identity_unavailable"
            | "codex_authentication_required"
            | "codex_authentication_evidence_unconfirmed"
            | "codex_observation_thread_mismatch"
    )
    .then_some(cause)
}

pub fn codex_binding_unconfirmed(error: &str) -> bool {
    codex_authority_cause(error).is_some()
}

/// Only a positively refused connection/authentication preflight is safe
/// for automatic retry. Never classify an arbitrary RPC or selection error
/// after thread preparation as proof of a retryable effect.
pub(crate) fn codex_preflight_retryable(error: &str) -> bool {
    matches!(CodexPreEffect::parse(error), Some(CodexPreEffect::Preflight(cause))
        if cause.starts_with("codex_daemon_unavailable: ") || cause.starts_with("codex_authentication_unavailable: "))
}

pub fn codex_reconciliation_required(error: &str) -> bool {
    codex_binding_unconfirmed(error)
        || matches!(
            error,
            "codex_turn_history_unconfirmed"
                | "codex_delivery_marker_ambiguous"
                | "codex_marked_turn_identity_unconfirmed"
        )
}

/// An authority conflict is not a transient metadata transport retry.
pub(crate) fn title_authority_conflict(error: &str) -> bool {
    codex_binding_unconfirmed(error)
        || matches!(
            error,
            "rename_identity_unconfirmed"
                | "rename_project_mismatch"
                | "rename_account_unconfirmed"
                | "rename_user_unconfirmed"
                | "codex_rename_thread_mismatch"
                | "title_authority_generation_mismatch"
                | "model_authority_generation_mismatch"
        )
        || error.starts_with("chatgpt_provider_http_415: ")
}

enum TitleOutcome {
    Settled(Result<(), String>),
    Uncertain(String),
}
type SettledMetadata = Option<MetadataAttempt>;

type RecoveredDispatch = (
    String,
    Option<String>,
    Option<crate::ledger::NativeSelection>,
);

#[derive(Debug, Clone)]
pub struct OwnerConfig {
    pub provider_url: String,
    pub token_path: Option<PathBuf>,
    pub home: PathBuf,
    pub tmpdir: PathBuf,
    pub codex_socket_override: Option<PathBuf>,
    pub notify_cmd: Option<String>,
}

impl OwnerConfig {
    pub fn from_env() -> Self {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/home"));
        let tmpdir = env::var_os("TMPDIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let prefix = env::var_os("PREFIX")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/usr"));
                prefix.join("tmp")
            });
        let provider_url = env::var("CHATGPT_PROVIDER_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_PROVIDER_URL.to_owned());
        let token_path = env::var_os("CHATGPT_PROVIDER_TOKEN_FILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(home.join(".local/state/codex/providers/chatgpt/control.token")));
        let codex_socket_override = env::var_os("ORCH_CODEX_SOCKET")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let notify_cmd = env::var("ORCH_NOTIFY_CMD")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Self {
            provider_url,
            token_path,
            home,
            tmpdir,
            codex_socket_override,
            notify_cmd,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatGptObservation {
    pub state: String,
    pub generating: bool,
    pub remote_stream_status: Option<String>,
    pub ready_for_send: bool,
    pub assistant_text: String,
    pub output_unavailable: bool,
    pub error: Option<String>,
    pub terminal_turn: bool,
    pub local_identity_missing: bool,
    pub retry_after_secs: Option<u64>,
}

// Only a successful Provider receipt that echoes the exact local lookup can
// establish absence. Old/malformed not_found responses are not such evidence.
pub fn chatgpt_lane_missing(val: &Value, lane: &str, chat: Option<&str>) -> bool {
    val["state"] == "not_found"
        && val["local_identity_missing"] == true
        && val["lane_id"] == lane
        && val["chat_id"].as_str() == chat
        && val
            .get("chat_id")
            .is_some_and(|id| id.is_null() || id.is_string())
        && val["generating"] == false
        && (val["terminal_turn"].is_null() || val["terminal_turn"] == false)
        && val["remote_stream_status"].is_null()
        && val["error"].is_null()
        && val["retry_after"].is_null()
}

#[derive(Debug, Clone)]
pub struct CodexObservation {
    pub status_type: String,
    pub is_active: bool,
    pub last_assistant_text: String,
    pub turn_status: Option<String>,
}

#[derive(Debug, Default)]
struct OwnerGate {
    chatgpt_cooldown_until_unix: AtomicU64,
    rate_limit_hits: AtomicU64,
    remote_chatgpt_calls: AtomicU64,
    local_observe_calls: AtomicU64,
    local_rate_limit_hits: AtomicU64,
}

#[derive(Debug, Clone)]
pub struct OwnerClient {
    cfg: OwnerConfig,
    gate: Arc<OwnerGate>,
}

pub fn parse_retry_after_secs(val: &Value) -> Option<u64> {
    if let Some(n) = val.get("retry_after").and_then(Value::as_u64) {
        return Some(n.clamp(1, 600));
    }
    if let Some(s) = val.get("retry_after").and_then(Value::as_str) {
        if let Ok(n) = s.trim().parse::<u64>() {
            return Some(n.clamp(1, 600));
        }
    }
    None
}

pub fn is_rate_limited(val: &Value) -> bool {
    val.get("state").and_then(Value::as_str) == Some("error")
        && matches!(
            val.get("error").and_then(Value::as_str),
            Some("backend_http_429" | "retry_after_cooldown" | "local_rate_limit")
        )
}

impl OwnerClient {
    pub fn new(cfg: OwnerConfig) -> Self {
        Self {
            cfg,
            gate: Arc::new(OwnerGate::default()),
        }
    }

    pub fn chatgpt_cooldown_until_unix(&self) -> u64 {
        self.gate
            .chatgpt_cooldown_until_unix
            .load(Ordering::Acquire)
    }

    pub fn chatgpt_cooldown_remaining_secs(&self) -> u64 {
        self.chatgpt_cooldown_until_unix()
            .saturating_sub(now_unix())
    }

    pub fn rate_limit_hits(&self) -> u64 {
        self.gate.rate_limit_hits.load(Ordering::Acquire)
    }

    pub fn local_rate_limit_hits(&self) -> u64 {
        self.gate.local_rate_limit_hits.load(Ordering::Acquire)
    }

    pub fn remote_chatgpt_calls(&self) -> u64 {
        self.gate.remote_chatgpt_calls.load(Ordering::Acquire)
    }

    pub fn local_observe_calls(&self) -> u64 {
        self.gate.local_observe_calls.load(Ordering::Acquire)
    }

    pub fn note_chatgpt_rate_limit(&self, retry_after_secs: u64, context: &str) {
        let secs = retry_after_secs.clamp(1, 600);
        let target = now_unix().saturating_add(secs);
        self.gate
            .chatgpt_cooldown_until_unix
            .fetch_max(target, Ordering::AcqRel);
        let hits = self.gate.rate_limit_hits.fetch_add(1, Ordering::AcqRel) + 1;
        eprintln!(
            "{}",
            json!({
                "component": "termux-orch",
                "event": "chatgpt_rate_limit_cooldown",
                "context": context,
                "cooldown_secs": secs,
                "cooldown_until_unix": target,
                "rate_limit_hits": hits
            })
        );
    }

    pub fn max_concurrent_chatgpt(&self) -> usize {
        env::var("ORCH_MAX_CONCURRENT_CHATGPT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 8))
            .unwrap_or(DEFAULT_MAX_CONCURRENT_CHATGPT)
    }

    fn resolve_provider(&self) -> Result<(LoopbackEndpoint, String), String> {
        let ep = parse_loopback_base_url(&self.cfg.provider_url)
            .map_err(|e| format!("{}: {}", e.code(), e.detail()))?;
        let tok_path = self
            .cfg
            .token_path
            .as_deref()
            .ok_or_else(|| "chatgpt_control_token_unavailable: no token path".to_owned())?;
        let token =
            read_control_token(tok_path).map_err(|e| format!("{}: {}", e.code(), e.detail()))?;
        Ok((ep, token))
    }

    fn control_call(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let title_call =
            method == "POST" && path.starts_with("/control/chats/") && path.ends_with("/rename");
        let title_observe = title_call && body.is_some_and(|b| b["phase"] == "observe");
        let title_start = title_call && body.is_some_and(|b| b["phase"] == "execute");
        let local_observe = title_observe
            || path == "/control/observe" && body.is_some_and(|body| body["local_only"] == true);
        let exempt_from_cooldown =
            path.starts_with("/control/status?") || path == "/control/stop" || local_observe;
        if !exempt_from_cooldown {
            let rem = self.chatgpt_cooldown_remaining_secs();
            if rem > 0 {
                return Ok(json!({
                    "state": "error",
                    "error": "backend_http_429",
                    "detail": "OwnerGate cooldown active",
                    "pre_dispatch": path == SELECTION_SEND,
                    "title_pre_dispatch":title_start,
                    "retry_after": rem.to_string()
                }));
            }
        }
        let (ep, token) = self.resolve_provider().map_err(|e| {
            if title_start {
                format!("title_pre_dispatch: {e}")
            } else {
                e
            }
        })?;
        let counter = if local_observe {
            &self.gate.local_observe_calls
        } else {
            &self.gate.remote_chatgpt_calls
        };
        counter.fetch_add(1, Ordering::AcqRel);
        let resp =
            request_json(&ep, method, path, Some(&token), body, timeout).map_err(|e| match e {
                HttpClientError::Unavailable(c, d) | HttpClientError::Config(c, d) => {
                    if title_start {
                        format!("title_pre_dispatch: {c}: {d}")
                    } else {
                        format!("{c}: {d}")
                    }
                }
                HttpClientError::TransportLost(d) => {
                    format!("chatgpt_provider_transport_lost: {d}")
                }
            })?;
        // Older JSON extractors reject the new media type before any effect.
        if path == SELECTION_SEND && matches!(resp.status, 400 | 401 | 403 | 415) {
            return Ok(
                json!({"state":"error","error":if resp.status == 415 {"model_authority_generation_mismatch"}
                    else {resp.json.as_ref().and_then(|v|v["error"].as_str()).unwrap_or("control_send_rejected")},
                    "pre_dispatch":true}),
            );
        }
        if title_start
            && (matches!(resp.status, 400 | 401 | 403 | 415)
                || resp.json.as_ref().is_some_and(|v| {
                    v["pre_dispatch"] == true
                        && matches!(
                            v["error"].as_str(),
                            Some(
                                "provider_activation_in_progress"
                                    | "provider_activation_uncommitted"
                                    | "provider_activation_fence_unavailable"
                            )
                        )
                }))
        {
            return Ok(
                json!({"state":"error","error":if resp.status==415 {"title_authority_generation_mismatch"}else{resp.json.as_ref().and_then(|v|v["error"].as_str()).unwrap_or("control_title_rejected")},"title_pre_dispatch":true}),
            );
        }
        if resp.status == 429 {
            let secs = resp
                .json
                .as_ref()
                .and_then(parse_retry_after_secs)
                .unwrap_or(DEFAULT_429_COOLDOWN_SECS);
            if !local_observe {
                self.note_chatgpt_rate_limit(secs, path);
            }
            return Ok(json!({
                "state": "error",
                "error": "backend_http_429",
                "detail": resp.raw_text.chars().take(300).collect::<String>(),
                "retry_after": secs.to_string()
            }));
        }
        if (200..300).contains(&resp.status) {
            let val = resp.json.unwrap_or_else(|| json!({ "raw": resp.raw_text }));
            if local_observe {
                // Local historical evidence is never a new upstream error.
                return Ok(val);
            }
            let output_failure = if path == "/control/observe"
                && val["historical_disposition"] == true
                && val["output_error"].is_string()
            {
                Some(
                    json!({"state":"error","error":val["output_error"],"retry_after":val["output_retry_after"]}),
                )
            } else {
                None
            };
            if path == "/control/observe"
                && output_failure.is_none()
                && (val["terminal_turn"] == true
                    || val["native_pre_dispatch_durable"] == true
                    || val["historical_disposition"] == true)
            {
                return Ok(val);
            }
            let rate = output_failure.as_ref().unwrap_or(&val);
            if rate["error"] == "local_rate_limit" {
                self.gate
                    .local_rate_limit_hits
                    .fetch_add(1, Ordering::AcqRel);
                let secs = parse_retry_after_secs(rate).unwrap_or(2);
                self.gate
                    .chatgpt_cooldown_until_unix
                    .fetch_max(now_unix().saturating_add(secs), Ordering::AcqRel);
            } else if is_rate_limited(rate) {
                let secs = parse_retry_after_secs(rate).unwrap_or(DEFAULT_429_COOLDOWN_SECS);
                self.note_chatgpt_rate_limit(secs, path);
            }
            Ok(val)
        } else {
            Err(format!(
                "chatgpt_provider_http_{}: {}",
                resp.status,
                resp.raw_text.chars().take(300).collect::<String>()
            ))
        }
    }

    pub fn chatgpt_status(&self) -> Result<Value, String> {
        self.control_call(
            "GET",
            "/control/status?account_only=true",
            None,
            READ_TIMEOUT,
        )
    }

    pub fn chatgpt_read_chat(&self, chat_id: &str, limit: u64) -> Result<Value, String> {
        self.control_call(
            "GET",
            &format!(
                "/control/chats/{}?limit={}",
                url_encode(chat_id),
                limit.clamp(1, 100)
            ),
            None,
            READ_TIMEOUT,
        )
    }

    fn pinned_read(
        &self,
        path: &str,
        id_field: &str,
        id: &str,
        account: &str,
        user: &str,
    ) -> Result<Value, String> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let url = format!(
            "{path}{separator}expected_account_id={}&expected_user_id={}",
            url_encode(account),
            url_encode(user)
        );
        let receipt = self.control_call("GET", &url, None, READ_TIMEOUT)?;
        if receipt["state"] != "ok"
            || receipt[id_field] != id
            || receipt["identity_verified"] != true
            || receipt["account_id"] != account
            || receipt["user_id"] != user
        {
            return Err("pinned_read_identity_unconfirmed".to_owned());
        }
        Ok(receipt)
    }

    pub fn chatgpt_read_chat_pinned(
        &self,
        chat: &str,
        account: &str,
        user: &str,
    ) -> Result<Value, String> {
        self.pinned_read(
            &format!("/control/chats/{}?limit=200", url_encode(chat)),
            "chat_id",
            chat,
            account,
            user,
        )
    }

    /// Shared proof of a saved conversation's exact account/project.
    pub fn read_bound_chat(&self, chat: &str, scope: ChatGptScope<'_>) -> Result<Value, String> {
        let account = scope.account.ok_or("pinned_account_required")?;
        let user = scope.user.ok_or("pinned_user_required")?;
        let read = self.chatgpt_read_chat_pinned(chat, account, user)?;
        if read.get("gizmo_id") != Some(&json!(scope.project)) {
            return Err("session_project_unconfirmed".to_owned());
        }
        Ok(read)
    }

    /// Attaching a reference is not proof of identity or permission to
    /// start a turn. Use the same owner as recovery and explicit reuse.
    pub fn confirm_session(
        &self,
        work: &crate::ledger::WorkRecord,
        backend: &str,
        reference: &str,
        profile: Option<&str>,
    ) -> Result<Option<CodexBinding>, String> {
        match backend {
            "chatgpt" => self
                .read_bound_chat(reference, work.chatgpt_scope())
                .map(|_| None),
            "codex" => self.admit_codex(profile, Some(reference)).map(Some),
            _ => Err("unsupported_model_session".to_owned()),
        }
    }

    pub fn confirm_verifier_reuse(
        &self,
        work: &crate::ledger::WorkRecord,
        previous: &crate::ledger::Participant,
    ) -> Result<(), String> {
        match previous.backend.as_str() {
            "chatgpt" => {
                self.read_bound_chat(&previous.ref_id, work.chatgpt_scope())?;
                let lane = previous
                    .dispatch_id
                    .as_deref()
                    .ok_or("original_dispatch_unconfirmed")?;
                let receipt = self.chatgpt_observe_lane(lane)?;
                if receipt["state"] != "settled"
                    || !native_terminal_disposition(&receipt)
                    || native_selection_receipt(
                        &receipt,
                        lane,
                        Some(&previous.ref_id),
                        work.chatgpt_scope(),
                    )
                    .as_ref()
                        != previous.selection.as_ref()
                    || previous.selection.is_none()
                {
                    return Err("original_verifier_settlement_unconfirmed".to_owned());
                }
                let ready = self.chatgpt_observe(&previous.ref_id)?;
                if !ready.ready_for_send || ready.generating {
                    return Err("verifier_session_not_idle".to_owned());
                }
                Ok(())
            }
            "codex" => {
                let turn = previous
                    .turn_id
                    .as_deref()
                    .ok_or("original_turn_unconfirmed")?;
                let observed = self.codex_observe_turn(
                    previous.codex_binding.as_ref(),
                    &previous.ref_id,
                    Some(turn),
                )?;
                if observed.status_type != "idle"
                    || observed.turn_status.as_deref() != Some("completed")
                {
                    return Err("original_verifier_settlement_unconfirmed".to_owned());
                }
                Ok(())
            }
            _ => Err("unsupported_model_session".to_owned()),
        }
    }

    pub fn chatgpt_read_project_pinned(
        &self,
        project: &str,
        account: &str,
        user: &str,
    ) -> Result<(String, String), String> {
        let receipt = self.pinned_read(
            &format!(
                "/control/projects/{}?metadata_only=true",
                url_encode(project)
            ),
            "project_id",
            project,
            account,
            user,
        )?;
        let name = receipt["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("project_name_unavailable")?;
        Ok((project.to_owned(), name.to_owned()))
    }

    pub fn chatgpt_has_delivery_marker(
        &self,
        chat_id: &str,
        scope: ChatGptScope<'_>,
        marker: &str,
    ) -> Result<bool, String> {
        let chat = self.read_bound_chat(chat_id, scope)?;
        Ok(has_user_marker(&chat, marker))
    }

    /// A legacy Front delivery has no frozen project on its dispatch.
    /// Only the exact durable original lane can supply that historic scope;
    /// current-account chat history cannot manufacture it.
    pub fn chatgpt_original_front_delivery(
        &self,
        lane: &str,
        chat: &str,
        work_scope: ChatGptScope<'_>,
    ) -> Result<bool, String> {
        let receipt = self.chatgpt_observe_exact(lane, Some(chat), true)?;
        Ok(original_front_delivery_receipt(
            &receipt, lane, chat, work_scope,
        ))
    }

    /// Positive read-only title admission before a manual supersession.
    /// The actual write still verifies its own exact owner connection.
    pub fn confirm_title_target(
        &self,
        backend: &str,
        reference: &str,
        scope: ChatGptScope<'_>,
        binding: Option<&CodexBinding>,
    ) -> Result<(), String> {
        match backend {
            "chatgpt" => self.read_bound_chat(reference, scope).map(|_| ()),
            "codex" => {
                let mut client = self.connect_codex(binding)?;
                let thread = client
                    .read_thread(reference, false)
                    .map_err(|e| e.to_string());
                client.close();
                if thread?.id != reference {
                    return Err("codex_rename_thread_mismatch".to_owned());
                }
                Ok(())
            }
            _ => Err("session_title_backend_invalid".to_owned()),
        }
    }

    fn record_metadata_terminal(
        &self,
        lease: &MetadataLease,
        attempt: &MetadataAttempt,
        outcome: Result<(), String>,
    ) -> Result<MetadataAttempt, String> {
        let outcome = outcome.map_err(|e| truncate_chars(&e, 240));
        let retry_at = if attempt.registration.is_some() {
            outcome.as_ref().err().map(|e| {
                if title_authority_conflict(e) {
                    u64::MAX
                } else {
                    now_unix().saturating_add(60.max(if attempt.backend == "chatgpt" {
                        self.chatgpt_cooldown_remaining_secs()
                    } else {
                        0
                    }))
                }
            })
        } else {
            None
        };
        lease
            .record_terminal(attempt, MetadataTerminal { outcome, retry_at })
            .map_err(|e| e.to_string())
    }

    /// Resolve only the exact original transport attempt. Retain its
    /// terminal evidence; transport observation cannot consume Work intent.
    pub(crate) fn reconcile_metadata(
        &self,
        lease: &MetadataLease,
    ) -> Result<SettledMetadata, String> {
        let Some(original) = lease.pending().map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        if original.terminal.is_some() {
            return Ok(Some(original));
        }
        let outcome = if original.backend == "chatgpt" {
            self.chatgpt_title_attempt(&original, true)
        } else {
            TitleOutcome::Uncertain("codex_title_reconciliation_required".to_owned())
        };
        match outcome {
            TitleOutcome::Settled(result) => self
                .record_metadata_terminal(lease, &original, result)
                .map(Some),
            TitleOutcome::Uncertain(error) => Err(error),
        }
    }

    /// Every caller reconciles through the same original registration
    /// projector. A Work-less claim cannot consume a managed title receipt.
    pub(crate) fn reconcile_title_metadata(
        &self,
        ledger: &Ledger,
        lease: &MetadataLease,
        work: Option<&mut WorkRecord>,
    ) -> Result<SettledMetadata, String> {
        if let Some(original) = lease.pending().map_err(|e| e.to_string())? {
            if original
                .registration
                .as_ref()
                .is_some_and(|r| work.as_ref().is_none_or(|w| w.work_id != r.work_id))
            {
                return Err("session_metadata_registration_owner_required".to_owned());
            }
        }
        let Some(settled) = self.reconcile_metadata(lease)? else {
            return Ok(None);
        };
        ledger
            .project_metadata_terminal(lease, &settled, work)
            .map_err(|e| e.to_string())?;
        Ok(Some(settled))
    }

    fn start_title_attempt(
        &self,
        lease: &MetadataLease,
        title: &str,
        scope: Option<ChatGptScope<'_>>,
        binding: Option<&CodexBinding>,
        registration: Option<MetadataRegistration>,
    ) -> Result<MetadataAttempt, String> {
        let scope = if lease.backend == "chatgpt" {
            scope
                .map(|s| {
                    Ok::<_, String>(MetadataScope {
                        account: s.account.ok_or("rename_account_unconfirmed")?.to_owned(),
                        user: s.user.ok_or("rename_user_unconfirmed")?.to_owned(),
                        project: s.project.map(str::to_owned),
                    })
                })
                .transpose()?
        } else {
            None
        };
        let mut intent = MetadataAttempt {
            schema: "session-metadata-v2".to_owned(),
            attempt_id: mcp_kit::sha256_hex(crate::ledger::generate_id("title").as_bytes()),
            title_nonce: None,
            backend: lease.backend.clone(),
            reference: lease.reference.clone(),
            title: title.trim().to_owned(),
            scope,
            codex_binding: binding.cloned(),
            registration,
            terminal: None,
        };
        if !intent.valid_request() {
            return Err("session_title_intent_invalid".to_owned());
        }
        if lease.pending().map_err(|e| e.to_string())?.is_some() {
            return Err("session_metadata_reconciliation_required".to_owned());
        }
        if intent.backend == "chatgpt" {
            intent.title_nonce = Some(self.prepare_chatgpt_title(&intent)?);
        }
        lease.begin(&intent).map_err(|e| e.to_string())?;
        let outcome = if intent.backend == "chatgpt" {
            self.chatgpt_title_attempt(&intent, false)
        } else {
            self.codex_rename_thread(
                intent.codex_binding.as_ref(),
                &intent.reference,
                &intent.title,
            )
        };
        match outcome {
            TitleOutcome::Settled(result) => self.record_metadata_terminal(lease, &intent, result),
            TitleOutcome::Uncertain(error) => Err(error),
        }
    }

    /// Explicit titles have no automatic registration desire. They use
    /// the same transport receipt and release only after terminal capture.
    pub(crate) fn rename_session_title(
        &self,
        ledger: &Ledger,
        lease: &MetadataLease,
        title: &str,
        scope: Option<ChatGptScope<'_>>,
        binding: Option<&CodexBinding>,
    ) -> Result<(), String> {
        self.reconcile_title_metadata(ledger, lease, None)?;
        let settled = self.start_title_attempt(lease, title, scope, binding, None)?;
        ledger
            .project_metadata_terminal(lease, &settled, None)
            .map_err(|e| e.to_string())?;
        settled.terminal.expect("terminal receipt").outcome
    }

    /// Successful return means the original registered disposition (success
    /// or paced terminal error) was projected. It is never a new attempt
    /// when the same registration's original receipt was recovered.
    pub(crate) fn rename_registered_title(
        &self,
        ledger: &Ledger,
        work: &mut WorkRecord,
        lease: &MetadataLease,
        registration: &SessionRegistration,
    ) -> Result<(), String> {
        let origin = MetadataRegistration {
            work_id: work.work_id.clone(),
            registration_id: registration.event_id(),
        };
        if let Some(old) = self.reconcile_title_metadata(ledger, lease, Some(work))? {
            if old.registration.as_ref() == Some(&origin) {
                return Ok(());
            }
        }
        if !work
            .pending_session_titles
            .iter()
            .any(|p| p.registration_id == origin.registration_id)
        {
            return Ok(());
        }
        let settled = self.start_title_attempt(
            lease,
            &registration.session_title,
            Some(ChatGptScope {
                account: registration.account_id.as_deref(),
                user: registration.account_user_id.as_deref(),
                project: registration.project_id.as_deref(),
            }),
            registration.codex_binding.as_ref(),
            Some(origin),
        )?;
        ledger
            .project_metadata_terminal(lease, &settled, Some(work))
            .map_err(|e| e.to_string())
    }

    fn prepare_chatgpt_title(&self, intent: &MetadataAttempt) -> Result<String, String> {
        // Preparation cannot perform a PATCH. A missing reply requires no
        // local effect fence; a subsequent prepare retires the unused token.
        let mut body =
            json!({"phase":"prepare","title_attempt_id":intent.attempt_id,"title":intent.title});
        if let Some(scope) = &intent.scope {
            body["expected_account_id"] = json!(scope.account);
            body["expected_user_id"] = json!(scope.user);
            body["strict_project"] = json!(true);
            body["expected_project_id"] = json!(scope.project);
        }
        let receipt = self.control_call(
            "POST",
            &format!("/control/chats/{}/rename", url_encode(&intent.reference)),
            Some(&body),
            READ_TIMEOUT,
        )?;
        if receipt["state"] != "prepared"
            || receipt["title_prepare_durable"] != true
            || receipt["chat_id"] != intent.reference
            || receipt["title_attempt_id"] != intent.attempt_id
        {
            return Err(receipt["error"]
                .as_str()
                .unwrap_or("title_prepare_unconfirmed")
                .to_owned());
        }
        receipt["title_nonce"]
            .as_str()
            .filter(|n| {
                n.len() == 32
                    && n.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .map(str::to_owned)
            .ok_or_else(|| "title_prepare_unconfirmed".to_owned())
    }

    fn chatgpt_title_attempt(&self, intent: &MetadataAttempt, observe_only: bool) -> TitleOutcome {
        let body = json!({"phase":if observe_only{"observe"}else{"execute"},"title_attempt_id":intent.attempt_id,"title_nonce":intent.title_nonce});
        let result = self.control_call(
            "POST",
            &format!("/control/chats/{}/rename", url_encode(&intent.reference)),
            Some(&body),
            READ_TIMEOUT,
        );
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(error) => {
                if !observe_only {
                    if let Some(cause) = error.strip_prefix("title_pre_dispatch: ") {
                        return TitleOutcome::Settled(Err(cause.to_owned()));
                    }
                }
                return TitleOutcome::Uncertain(format!(
                    "session_metadata_reconciliation_required: {}",
                    intent.attempt_id
                ));
            }
        };
        let reject = || {
            receipt["error"]
                .as_str()
                .unwrap_or("chatgpt_rename_rejected")
                .to_owned()
        };
        if !observe_only && receipt["title_pre_dispatch"] == true && receipt["state"] == "error" {
            return TitleOutcome::Settled(Err(reject()));
        }
        if receipt["title_attempt_id"] != intent.attempt_id
            || receipt["title_nonce"] != json!(intent.title_nonce)
            || receipt["chat_id"] != intent.reference
            || receipt["title_receipt_durable"] != true
            || receipt["title_effect_settled"] != true
        {
            return TitleOutcome::Uncertain(format!(
                "session_metadata_reconciliation_required: {}",
                intent.attempt_id
            ));
        }
        if receipt["state"] == "error" {
            return TitleOutcome::Settled(Err(reject()));
        }
        if receipt["state"] != "ok" {
            return TitleOutcome::Uncertain(format!(
                "session_metadata_reconciliation_required: {}",
                intent.attempt_id
            ));
        }
        let result = if receipt["identity_verified"] != true
            || !receipt["account_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            || !receipt["user_id"].as_str().is_some_and(|s| !s.is_empty())
            || intent
                .scope
                .as_ref()
                .is_some_and(|s| receipt["account_id"] != s.account || receipt["user_id"] != s.user)
        {
            Err("rename_identity_unconfirmed".to_owned())
        } else if intent
            .scope
            .as_ref()
            .is_some_and(|s| receipt.get("gizmo_id") != Some(&json!(s.project)))
        {
            Err("rename_project_mismatch".to_owned())
        } else if receipt["title"] != intent.title || receipt["title_verified"] != true {
            Err("rename_title_readback_unconfirmed".to_owned())
        } else {
            Ok(())
        };
        TitleOutcome::Settled(result)
    }

    pub fn chatgpt_create_project(
        &self,
        name: &str,
        instructions: Option<&str>,
    ) -> Result<Value, String> {
        self.control_call(
            "POST",
            "/control/projects",
            Some(&json!({
                "name": name,
                "instructions": instructions.unwrap_or("")
            })),
            READ_TIMEOUT,
        )
    }

    pub fn chatgpt_find_project(
        &self,
        name: &str,
        id: Option<&str>,
    ) -> Result<Option<(String, String)>, String> {
        if let Some(id) = id {
            let project = self.control_call(
                "GET",
                &format!("/control/projects/{}?metadata_only=true", url_encode(id)),
                None,
                READ_TIMEOUT,
            )?;
            if project["state"] != "ok" || project["project_id"] != id {
                return Err(project["error"]
                    .as_str()
                    .unwrap_or("project_identity_unavailable")
                    .to_owned());
            }
            let label = project["name"]
                .as_str()
                .filter(|label| !label.is_empty())
                .ok_or("project_name_unavailable")?;
            return Ok(Some((id.to_owned(), label.to_owned())));
        }
        let mut cursor = None::<String>;
        let mut found = None::<(String, String)>;
        let mut cursors = std::collections::HashSet::new();
        for _ in 0..3 {
            let path = match cursor.as_deref() {
                Some(cursor) => {
                    format!("/control/projects?limit=100&cursor={}", url_encode(cursor))
                }
                None => "/control/projects?limit=100".to_owned(),
            };
            let page = self.control_call("GET", &path, None, READ_TIMEOUT)?;
            let projects = page["projects"].as_array().ok_or_else(|| {
                page["error"]
                    .as_str()
                    .unwrap_or("invalid project list")
                    .to_owned()
            })?;
            for project in projects {
                let (Some(pid), Some(label)) = (project["id"].as_str(), project["name"].as_str())
                else {
                    continue;
                };
                if label == name {
                    if found.as_ref().is_some_and(|(old, _)| old != pid) {
                        return Err(
                            "multiple projects match this name; supply project_id".to_owned()
                        );
                    }
                    found = Some((pid.to_owned(), label.to_owned()));
                }
            }
            let Some(next) = page["next_cursor"].as_str().filter(|s| !s.is_empty()) else {
                return Ok(found);
            };
            if !cursors.insert(next.to_owned()) {
                return Err("project list cursor repeated".to_owned());
            }
            cursor = Some(next.to_owned());
        }
        Err("project discovery exceeded three pages; supply project_id".to_owned())
    }

    pub fn chatgpt_observe(&self, chat_id: &str) -> Result<ChatGptObservation, String> {
        self.chatgpt_observe_chat(chat_id, false)
    }

    pub fn chatgpt_observe_chat(
        &self,
        chat_id: &str,
        local_only: bool,
    ) -> Result<ChatGptObservation, String> {
        self.chatgpt_observe_tracked(chat_id, None, local_only)
    }

    pub fn chatgpt_observe_tracked(
        &self,
        chat_id: &str,
        lane_id: Option<&str>,
        local_only: bool,
    ) -> Result<ChatGptObservation, String> {
        let mut args = json!({ "chat_id": chat_id, "local_only": local_only });
        if let Some(lane) = lane_id {
            args["lane_id"] = json!(lane);
        }
        let val = self.control_call("POST", "/control/observe", Some(&args), READ_TIMEOUT)?;
        Self::parse_chatgpt_observation(&val, chat_id, lane_id, local_only)
    }

    pub fn parse_chatgpt_observation(
        val: &Value,
        chat_id: &str,
        lane_id: Option<&str>,
        local_only: bool,
    ) -> Result<ChatGptObservation, String> {
        let state = val
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        if let Some(lane) = lane_id {
            if (matches!(state.as_str(), "settled" | "stopped") || val["terminal_turn"] == true)
                && (val["lane_id"] != lane
                    || val["chat_id"] != chat_id
                    || !native_terminal_disposition(val))
            {
                return Err("chatgpt_observation_identity_unconfirmed".to_owned());
            }
        }
        // A known-chat remote observation is not a tracked lane outcome.
        // Require an exact, positive owner readiness receipt before accepting
        // a remote settled result; older drivers and unknown states fail closed.
        let remote = !local_only && lane_id.is_none();
        let ready_for_send = remote
            && val["ready_for_send"] == true
            && val["chat_id"] == chat_id
            && val["generating"] == false
            && val["terminal_turn"] != true
            && ((state == "settled"
                && val["remote_stream_status"] == "COMPLETE"
                && val["error"].is_null())
                || (state == "error"
                    && val["remote_stream_status"] == "FAILURE"
                    && val["error"] == "remote_stream_failed"));
        if remote
            && ((state == "settled" && !ready_for_send)
                || !matches!(state.as_str(), "settled" | "in_progress" | "error")
                || val["terminal_turn"] == true
                || (val["ready_for_send"] == true && !ready_for_send))
        {
            return Err("chat_readiness_unconfirmed".to_owned());
        }
        let remote_stream_status = val
            .get("remote_stream_status")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let generating = val
            .get("generating")
            .and_then(Value::as_bool)
            .unwrap_or(state == "in_progress")
            || remote_stream_status.as_deref() == Some("IS_STREAMING");
        let assistant_text = val
            .get("assistant_text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let error = val
            .get("error")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let retry_after_secs = parse_retry_after_secs(val);
        Ok(ChatGptObservation {
            state,
            generating,
            remote_stream_status,
            ready_for_send,
            assistant_text,
            output_unavailable: val["output_unavailable"] == true,
            error,
            terminal_turn: val["terminal_turn"] == true,
            local_identity_missing: local_only
                && lane_id.is_some_and(|lane| chatgpt_lane_missing(val, lane, Some(chat_id))),
            retry_after_secs,
        })
    }

    /// Observe only the exact Work-owned effect. The caller persists the
    /// resulting receipt under the existing Work lock before projecting it.
    pub fn observe_lead_round(
        &self,
        work: &crate::ledger::WorkRecord,
        round: &mut crate::ledger::LeadRound,
        observed: Option<&Value>,
    ) -> Result<Option<crate::ledger::NativeSelection>, String> {
        use crate::ledger::RoundDisposition;
        if !round.unresolved() {
            return Ok(None);
        }
        match round.backend.as_str() {
            "chatgpt" => {
                let value = observed.ok_or("lead_round_observation_missing")?;
                if value["native_pre_dispatch_durable"] != true
                    && !native_terminal_disposition(value)
                    && (is_rate_limited(value) || value["error"] == "backend_http_503")
                {
                    return Err("remote_observe_deferred".into());
                }
                let bound = match &round.purpose {
                    crate::ledger::LeadRoundPurpose::Launch => work
                        .pending_lead
                        .as_ref()
                        .or_else(|| work.lead.as_ref().filter(|lead| round.owns_lead(lead)))
                        .and_then(|lead| lead.selection.as_ref()),
                    crate::ledger::LeadRoundPurpose::Bootstrap => work
                        .lead_rollover
                        .as_ref()
                        .filter(|intent| intent.lane_id == round.lane_id)
                        .and_then(|intent| intent.selection.as_ref()),
                    _ => work
                        .lead
                        .as_ref()
                        .filter(|lead| round.owns_lead(lead))
                        .and_then(|lead| lead.selection.as_ref()),
                };
                let selection = capture_native_round(round, value, work.chatgpt_scope(), bound)?;
                Ok(selection)
            }
            "codex" => {
                // The dispatch owner saves the thread UUID before turn/start.
                // This local pre-effect proof does not need a daemon route.
                if round.ref_id.is_empty() {
                    if round.accepted
                        || round.turn_id.is_some()
                        || !matches!(
                            round.purpose,
                            crate::ledger::LeadRoundPurpose::Launch
                                | crate::ledger::LeadRoundPurpose::Bootstrap
                        )
                    {
                        return Err("lead_round_thread_unconfirmed".to_owned());
                    }
                    round.rejected("Codex dispatch stopped before turn/start", None);
                    return Ok(None);
                }
                if round.turn_id.is_none() {
                    round.turn_id = self.codex_find_marked_turn(
                        round.codex_binding.as_ref(),
                        &round.ref_id,
                        &round.purpose.marker(&round.lane_id),
                    )?;
                    if round.turn_id.is_none() {
                        return Err("lead_round_marker_unconfirmed".to_owned());
                    }
                    round.accepted = true;
                }
                let observed = self.codex_observe_turn(
                    round.codex_binding.as_ref(),
                    &round.ref_id,
                    round.turn_id.as_deref(),
                )?;
                let status = observed.turn_status.as_deref();
                let disposition = match status {
                    Some("completed") => Some(RoundDisposition::Completed),
                    Some("failed") => Some(RoundDisposition::Failed),
                    Some("interrupted") => Some(RoundDisposition::Stopped),
                    Some("inProgress") => None,
                    _ => return Err("lead_round_turn_unconfirmed".to_owned()),
                };
                round.accepted = true;
                round.disposition = disposition;
                if disposition == Some(RoundDisposition::Failed) {
                    round.error = Some("codex_turn_failed".to_owned());
                }
                Ok(None)
            }
            _ => Err("unsupported_lead_round_backend".to_owned()),
        }
    }

    fn verified_chatgpt_status(&self) -> Result<Value, String> {
        let mut status = self.chatgpt_status()?;
        if status["auth_state"] == "host_stopped" {
            // A read-only control request starts the AppHost after a service restart.
            self.control_call("GET", "/control/projects?limit=1", None, READ_TIMEOUT)?;
            status = self.chatgpt_status()?;
        }
        if status["pinned_send"] != true {
            return Err("chatgpt_pinned_send_unavailable".to_owned());
        }
        if status["auth_state"] != "authenticated" {
            return Err("chatgpt_account_unavailable".to_owned());
        }
        Ok(status)
    }

    pub fn chatgpt_account_id(&self) -> Result<String, String> {
        let status = self.verified_chatgpt_status()?;
        chatgpt_account_identity(&status)
            .map(ToOwned::to_owned)
            .ok_or("chatgpt_account_unavailable".into())
    }

    pub fn chatgpt_identity(&self) -> Result<(String, String), String> {
        chatgpt_identity(&self.verified_chatgpt_status()?).ok_or("chatgpt_user_unavailable".into())
    }

    pub fn chatgpt_scope_current(&self, scope: ChatGptScope<'_>) -> bool {
        self.chatgpt_identity().is_ok_and(|(account, user)| {
            scope.account == Some(account.as_str()) && scope.user == Some(user.as_str())
        })
    }

    pub fn chatgpt_observe_lane(&self, lane_id: &str) -> Result<Value, String> {
        self.chatgpt_observe_exact(lane_id, None, true)
    }

    pub fn chatgpt_observe_exact(
        &self,
        lane_id: &str,
        chat_id: Option<&str>,
        local_only: bool,
    ) -> Result<Value, String> {
        self.control_call(
            "POST",
            "/control/observe",
            Some(&json!({"lane_id":lane_id,"chat_id":chat_id,"local_only":local_only})),
            READ_TIMEOUT,
        )
    }

    /// A durable owner-correlated terminal lane already establishes its
    /// original execution identity; do not re-prove it from today's head.
    /// An unresolved live launch still needs its original user marker.
    pub fn reconcile_model_dispatch(
        &self,
        participant: &crate::ledger::Participant,
        observed: Option<&Value>,
        scope: ChatGptScope<'_>,
    ) -> Result<Option<RecoveredDispatch>, String> {
        let Some(id) = participant.dispatch_id.as_deref() else {
            return Ok(None);
        };
        let marker = format!("[ORCH_DISPATCH {id}]");
        match participant.backend.as_str() {
            "codex" if !participant.ref_id.is_empty() => Ok(self
                .codex_find_marked_turn(
                    participant.codex_binding.as_ref(),
                    &participant.ref_id,
                    &marker,
                )?
                .map(|turn| (participant.ref_id.clone(), Some(turn), None))),
            "chatgpt" => {
                let Some(lane) = observed else {
                    return Ok(None);
                };
                let Some((chat, selection)) = native_dispatch_binding(lane, participant, scope)
                else {
                    return Ok(None);
                };
                if native_terminal_disposition(lane) {
                    return Ok(Some((chat, None, selection)));
                }
                let history = self.read_bound_chat(&chat, scope)?;
                Ok((history["state"] == "ok"
                    && history["chat_id"] == chat
                    && history.get("gizmo_id") == Some(&json!(scope.project))
                    && has_user_marker(&history, &marker))
                .then_some((chat, None, selection)))
            }
            _ => Ok(None),
        }
    }

    pub fn chatgpt_stop_lane(&self, lane_id: &str, chat_id: &str) -> Result<Value, String> {
        self.control_call(
            "POST",
            "/control/stop",
            Some(&json!({
                "lane_id":lane_id, "chat_id":chat_id,
            })),
            READ_TIMEOUT,
        )
    }

    pub fn chatgpt_recent_chats(&self, project: Option<&str>) -> Result<Value, String> {
        let path = project.map_or_else(
            || "/control/chats?limit=2&archived=false".to_owned(),
            |project| format!("/control/projects/{}?limit=2", url_encode(project)),
        );
        self.control_call("GET", &path, None, READ_TIMEOUT)
    }

    pub fn chatgpt_send(
        &self,
        work: &crate::ledger::WorkRecord,
        chat_id: Option<&str>,
        lane_id: &str,
        prompt: &str,
        model: Option<&str>,
        reasoning_effort: Option<&str>,
    ) -> Result<Value, String> {
        if work.account_id.is_none() || work.account_user_id.is_none() {
            return Ok(json!({"state":"error","error":"pinned_user_required","pre_dispatch":true}));
        }
        // A continuation asserts the existing receipt-derived pair; it
        // is not an instruction to change the user's current selection.
        let bound = if let Some(chat) = chat_id {
            let selection = work
                .lead
                .as_ref()
                .filter(|lead| lead.has_admitted_chatgpt_selection() && lead.ref_id == chat)
                .and_then(|lead| lead.selection.as_ref())
                .or_else(|| {
                    work.participants
                        .iter()
                        .find(|p| {
                            p.role == "verifier"
                                && p.backend == "chatgpt"
                                && p.ref_id == chat
                                && p.session_origin.is_some()
                                && p.state == "dispatching"
                                && p.dispatch_id.as_deref() == Some(lane_id)
                        })
                        .and_then(|p| p.selection.as_ref())
                })
                .filter(|selection| {
                    Some(selection.model.as_str()) == model
                        && selection.thinking_effort.as_deref() == reasoning_effort
                });
            match selection {
                Some(selection) => Some(selection),
                None => {
                    return Ok(
                        json!({"state":"error","error":"model_selection_unconfirmed","pre_dispatch":true}),
                    )
                }
            }
        } else {
            None
        };
        let encoded_effort = bound.map(|selection| selection.wire_effort());
        let reasoning_effort = encoded_effort.as_deref().or(reasoning_effort);
        let mut receipt = self.control_call(
            "POST",
            SELECTION_SEND,
            Some(&json!({
                "chat_id": chat_id,
                "project_id": work.project_id,
                "expected_account_id": work.account_id,
                "expected_user_id": work.account_user_id,
                "lane_id": lane_id,
                "prompt": prompt,
                "model": model,
                "reasoning_effort": reasoning_effort,
                "strict_project": true,
                "preserve_selection": chat_id.is_some(),
                "orch_wake": true,
                "wait_ms": 50
            })),
            SEND_TIMEOUT,
        )?;
        if (receipt["native_pre_dispatch_durable"] == true
            && !durable_pre_dispatch_rejection(&receipt, lane_id, chat_id, work.chatgpt_scope()))
            || (rejected_before_send(&receipt)
                && (receipt
                    .get("lane_id")
                    .is_some_and(|lane| lane.as_str() != Some(lane_id))
                    || receipt
                        .get("chat_id")
                        .is_some_and(|chat| chat != &json!(chat_id))))
        {
            receipt = json!({"state":"error","error":"native_rejection_identity_unconfirmed","pre_dispatch":false});
        }
        Ok(receipt)
    }

    pub fn resolve_codex_home(&self, profile: Option<&str>) -> Result<PathBuf, String> {
        let trimmed = profile.map(str::trim).filter(|s| !s.is_empty());
        match trimmed {
            None | Some("default") => Ok(env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| self.cfg.home.join(".codex"))),
            Some(name) => {
                if name.len() > 64
                    || name == "."
                    || name == ".."
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err("invalid codex profile name".to_owned());
                }
                let euid = unsafe { libc::geteuid() };
                let base = self.cfg.home.join(".local/share/codex/manager/profiles");
                let pdir = base.join(name);
                let home_dir = pdir.join("home");
                for check in [&base, &pdir, &home_dir] {
                    if let Ok(m) = fs::symlink_metadata(check) {
                        if m.file_type().is_symlink() || !m.is_dir() || m.uid() != euid {
                            return Err(format!("unsafe codex profile path: {}", check.display()));
                        }
                    }
                }
                Ok(home_dir)
            }
        }
    }

    fn absolute_route_path(path: &Path) -> bool {
        path.is_absolute()
            && path
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    }

    fn select_codex_route(&self, profile: Option<&str>) -> Result<CodexRoute, String> {
        let profile = profile.map(str::trim).filter(|s| !s.is_empty());
        if let Some(path) = self.cfg.codex_socket_override.as_ref() {
            if profile.is_some() {
                return Err("codex_profile_socket_conflict".to_owned());
            }
            if !Self::absolute_route_path(path) {
                return Err("codex_socket_route_not_absolute".to_owned());
            }
            return Ok(CodexRoute::Socket { path: path.clone() });
        }
        let home = self.resolve_codex_home(profile)?;
        if !Self::absolute_route_path(&home) || !Self::absolute_route_path(&self.cfg.tmpdir) {
            return Err("codex_home_route_not_absolute".to_owned());
        }
        let home =
            fs::canonicalize(home).map_err(|e| format!("codex_home_route_unavailable: {e}"))?;
        let tmpdir = fs::canonicalize(&self.cfg.tmpdir)
            .map_err(|e| format!("codex_tmpdir_route_unavailable: {e}"))?;
        Ok(CodexRoute::Home { home, tmpdir })
    }

    fn connect_codex_route(route: &CodexRoute) -> Result<DaemonClient, String> {
        let client = match route {
            CodexRoute::Home { home, tmpdir } => {
                // A later alias substitution must not turn the original route
                // into a different daemon. A normal daemon restart is allowed.
                if !Self::absolute_route_path(home)
                    || !Self::absolute_route_path(tmpdir)
                    || fs::canonicalize(home).ok().as_ref() != Some(home)
                    || fs::canonicalize(tmpdir).ok().as_ref() != Some(tmpdir)
                {
                    return Err("codex_home_route_changed".to_owned());
                }
                DaemonClient::connect(
                    home,
                    tmpdir,
                    DAEMON_TIMEOUT,
                    "termux-orch",
                    env!("CARGO_PKG_VERSION"),
                )
            }
            CodexRoute::Socket { path } => {
                if !Self::absolute_route_path(path) {
                    return Err("codex_socket_route_not_absolute".to_owned());
                }
                DaemonClient::connect_socket_path(
                    path,
                    DAEMON_TIMEOUT,
                    "termux-orch",
                    env!("CARGO_PKG_VERSION"),
                )
            }
        };
        client.map_err(|e| format!("codex_daemon_unavailable: {e}"))
    }

    fn codex_auth_evidence(client: &mut DaemonClient) -> Result<CodexAuthEvidence, String> {
        let response = client
            .call("account/read", json!({"refreshToken":false}))
            .map_err(|e| format!("codex_authentication_unavailable: {e}"))?;
        let malformed = || "codex_authentication_evidence_unconfirmed".to_owned();
        let requires_openai_auth = response["requiresOpenaiAuth"]
            .as_bool()
            .ok_or_else(malformed)?;
        let account_type = match response.get("account") {
            None | Some(Value::Null) if !requires_openai_auth => None,
            None | Some(Value::Null) => return Err("codex_authentication_required".to_owned()),
            Some(account) => Some(
                account["type"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(malformed)?
                    .to_owned(),
            ),
        };
        let user_id = match response.get("userId") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(malformed)?
                    .to_owned(),
            ),
        };
        if account_type.as_deref() == Some("chatgpt") && user_id.is_none() {
            return Err("codex_chatgpt_user_identity_unavailable".to_owned());
        }
        if account_type.is_none() && user_id.is_some() {
            return Err(malformed());
        }
        Ok(CodexAuthEvidence {
            requires_openai_auth,
            account_type,
            user_id,
        })
    }

    fn codex_connection_evidence(
        client: &mut DaemonClient,
        route: &CodexRoute,
    ) -> Result<CodexBinding, String> {
        let reported_home = client
            .reported_home()
            .filter(|p| Self::absolute_route_path(p))
            .ok_or("codex_reported_home_unconfirmed")?
            .to_path_buf();
        if let CodexRoute::Home { home, .. } = route {
            if fs::canonicalize(&reported_home).ok().as_ref() != Some(home) {
                return Err("codex_reported_home_mismatch".to_owned());
            }
        }
        let auth = Self::codex_auth_evidence(client)?;
        Ok(CodexBinding {
            route: route.clone(),
            reported_home,
            auth,
        })
    }

    /// Only new explicit admissions may resolve the environment/profile.
    /// The returned route is persisted before any thread/turn effect.
    pub fn admit_codex(
        &self,
        profile: Option<&str>,
        reference: Option<&str>,
    ) -> Result<CodexBinding, String> {
        let route = self.select_codex_route(profile)?;
        let mut client = Self::connect_codex_route(&route)?;
        let binding = Self::codex_connection_evidence(&mut client, &route)?;
        if let Some(reference) = reference {
            let thread = client
                .read_thread_raw(reference, false)
                .map_err(|e| e.to_string())?;
            if thread["thread"]["id"] != reference {
                return Err("codex_observation_thread_mismatch".to_owned());
            }
        }
        client.close();
        Ok(binding)
    }

    fn connect_codex(&self, binding: Option<&CodexBinding>) -> Result<DaemonClient, String> {
        let binding = binding.ok_or("codex_original_route_unconfirmed")?;
        let mut client = Self::connect_codex_route(&binding.route)?;
        let observed = Self::codex_connection_evidence(&mut client, &binding.route)?;
        if observed != *binding {
            return Err("codex_bound_identity_mismatch".to_owned());
        }
        Ok(client)
    }

    pub fn codex_preflight(&self, binding: Option<&CodexBinding>) -> Result<(), String> {
        self.connect_codex(binding).map(|mut client| client.close())
    }

    // Read only from the bound daemon/profile; never infer a current choice
    // from the original requested Work hints or a different provider.
    pub fn codex_thread_selection(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
    ) -> Result<Value, String> {
        let mut client = self
            .connect_codex(binding)
            .map_err(|e| format!("codex_preflight_failed: {e}"))?;
        let raw = client
            .read_thread_raw(thread_id, false)
            .map_err(|e| e.to_string())?;
        client.close();
        let thread = &raw["thread"];
        if thread["id"] != thread_id || thread["status"]["type"] != "idle" {
            return Err("current daemon thread is not an exact idle owner snapshot".to_owned());
        }
        let model = thread["model"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("daemon thread model unavailable")?;
        let provider = thread["modelProvider"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("daemon thread provider unavailable")?;
        let effort = thread
            .get("reasoningEffort")
            .filter(|v| v.is_null() || v.is_string())
            .ok_or("daemon thread effort unavailable")?;
        Ok(json!({"model":model,"model_provider":provider,"reasoning_effort":effort}))
    }

    pub fn codex_observe_thread(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
    ) -> Result<CodexObservation, String> {
        self.codex_observe_turn(binding, thread_id, None)
    }

    pub fn codex_observe_turn(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
        turn_id: Option<&str>,
    ) -> Result<CodexObservation, String> {
        let mut client = self.connect_codex(binding)?;
        let raw = client
            .read_thread_raw(thread_id, true)
            .map_err(|e| e.to_string())?;
        client.close();
        let thread = raw.get("thread").unwrap_or(&raw);
        if thread["id"] != thread_id {
            return Err("codex_observation_thread_mismatch".to_owned());
        }
        let status_type = thread
            .get("status")
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let is_active = status_type == "active";
        let (turn_status, last_assistant_text) = codex_turn_evidence(thread, turn_id);
        Ok(CodexObservation {
            status_type,
            is_active,
            last_assistant_text,
            turn_status,
        })
    }

    pub fn codex_interrupt_turn(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<(), String> {
        let mut client = self.connect_codex(binding)?;
        let result = client.call(
            "turn/interrupt",
            json!({"threadId":thread_id,"turnId":turn_id}),
        );
        client.close();
        result.map(|_| ()).map_err(|e| e.to_string())
    }

    pub fn codex_has_delivery_marker(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
        marker: &str,
    ) -> Result<bool, String> {
        Ok(self
            .codex_find_marked_turn(binding, thread_id, marker)?
            .is_some())
    }

    pub fn codex_find_marked_turn(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
        marker: &str,
    ) -> Result<Option<String>, String> {
        let mut client = self.connect_codex(binding)?;
        let raw = client
            .read_thread_raw(thread_id, true)
            .map_err(|e| e.to_string())?;
        client.close();
        let thread = raw.get("thread").unwrap_or(&raw);
        if thread["id"] != thread_id {
            return Err("codex_observation_thread_mismatch".to_owned());
        }
        let mut matches = thread["turns"]
            .as_array()
            .ok_or("codex_turn_history_unconfirmed")?
            .iter()
            .filter(|turn| {
                turn["items"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["type"] == "userMessage"
                            && item["content"]
                                .as_array()
                                .and_then(|parts| parts.first())
                                .is_some_and(|part| {
                                    part["type"] == "text"
                                        && part["text"]
                                            .as_str()
                                            .is_some_and(|text| text.lines().next() == Some(marker))
                                })
                    })
                })
            });
        let Some(found) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err("codex_delivery_marker_ambiguous".to_owned());
        }
        found["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| Some(id.to_owned()))
            .ok_or("codex_marked_turn_identity_unconfirmed".to_owned())
    }

    fn codex_rename_thread(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: &str,
        name: &str,
    ) -> TitleOutcome {
        let mut client = match self.connect_codex(binding) {
            Ok(c) => c,
            Err(e) => return TitleOutcome::Settled(Err(e)),
        };
        let mut invoked = false;
        let mut terminal = false;
        let result = (|| {
            let before = client
                .read_thread(thread_id, false)
                .map_err(|e| e.to_string())?;
            if before.id != thread_id {
                return Err("codex_rename_thread_mismatch".to_owned());
            }
            if before.name.as_deref() == Some(name) {
                return Ok(());
            }
            invoked = true;
            match client.call("thread/name/set", json!({"threadId":thread_id,"name":name})) {
                Ok(_) => terminal = true,
                Err(error) => {
                    terminal = matches!(error, DaemonError::Rpc { .. });
                    return Err(error.to_string());
                }
            }
            let after = client
                .read_thread(thread_id, false)
                .map_err(|e| e.to_string())?;
            if after.id != thread_id {
                return Err("codex_rename_thread_mismatch".to_owned());
            }
            if after.name.as_deref() != Some(name) {
                return Err("codex_rename_title_readback_unconfirmed".to_owned());
            }
            Ok(())
        })();
        client.close();
        if invoked && !terminal {
            TitleOutcome::Uncertain("codex_title_reconciliation_required".to_owned())
        } else {
            TitleOutcome::Settled(result)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn codex_dispatch_turn(
        &self,
        binding: Option<&CodexBinding>,
        thread_id: Option<&str>,
        cwd: Option<&str>,
        prompt: &str,
        model: Option<&str>,
        model_provider: Option<&str>,
        reasoning_effort: Option<&str>,
        approval_policy: Option<&str>,
        before_turn: impl FnOnce(&str) -> Result<(), String>,
    ) -> Result<(String, Option<String>), String> {
        let mut client = self
            .connect_codex(binding)
            .map_err(|e| format!("codex_preflight_failed: {e}"))?;
        let intent = TurnIntent {
            cwd,
            model,
            provider: model_provider,
            effort: reasoning_effort,
            approval_policy,
        };
        intent
            .validate()
            .map_err(|e| format!("codex_preflight_failed: {e}"))?;
        let bound = if let Some(existing) = thread_id {
            client
                .call("thread/resume", intent.thread_resume(existing))
                .map_err(|e| e.to_string())?
        } else {
            client
                .call("thread/start", intent.thread_start())
                .map_err(|e| e.to_string())?
        };
        let tid = bound["thread"]["id"]
            .as_str()
            .or_else(|| bound["threadId"].as_str())
            .ok_or_else(|| "codex thread owner response missing thread id".to_owned())?
            .to_owned();
        if thread_id.is_some_and(|existing| existing != tid) {
            return Err("codex resume returned a different thread identity".to_owned());
        }
        before_turn(&tid)?;
        intent
            .validate_bound(&mut client, &bound, thread_id.is_none())
            .map_err(|e| format!("codex_selection_rejected_before_turn: {e}"))?;
        let turn_params = intent.turn_start(&tid, prompt);
        let turn_res = client
            .call("turn/start", turn_params)
            .map_err(|e| e.to_string())?;
        client.close();
        let turn_id = turn_res
            .get("turn")
            .and_then(|t| t.get("id"))
            .or_else(|| turn_res.get("turnId"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        Ok((tid, turn_id))
    }

    /// Best-effort Android Termux notification (bounded 5s, non-fatal if absent).
    pub fn send_notification(&self, id: &str, title: &str, content: &str) -> bool {
        let program = self
            .cfg
            .notify_cmd
            .as_deref()
            .unwrap_or("termux-notification");
        let short_title: String = title.chars().take(120).collect();
        let short_body: String = content.chars().take(400).collect();
        let mut child = match Command::new(program)
            .args([
                "--id",
                id,
                "--title",
                &short_title,
                "--content",
                &short_body,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => return false,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(_) => break,
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        false
    }
}

pub fn chatgpt_identity(status: &Value) -> Option<(String, String)> {
    if status["auth_state"] != "authenticated" || status["pinned_send"] != true {
        return None;
    }
    let account = chatgpt_account_identity(status)?;
    let user = status["account"]["id"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    Some((account.to_owned(), user.to_owned()))
}

pub fn chatgpt_account_identity(status: &Value) -> Option<&str> {
    status["account"]["account_id"]
        .as_str()
        .filter(|id| !id.is_empty())
}

pub fn native_terminal_disposition(receipt: &Value) -> bool {
    receipt["native_disposition_durable"] == true
        && receipt["generating"] == false
        && (receipt["state"] == "settled"
            || (receipt["terminal_turn"] == true
                && matches!(receipt["state"].as_str(), Some("error" | "stopped"))))
}

/// A rejected lane has no accepted conversation or selection. Match its
/// immutable intended scope; a later live account is not historical proof.
pub(crate) fn durable_pre_dispatch_rejection(
    receipt: &Value,
    lane_id: &str,
    chat_id: Option<&str>,
    scope: ChatGptScope<'_>,
) -> bool {
    receipt["native_pre_dispatch_durable"] == true
        && receipt["pre_dispatch"] == true
        && receipt["generating"] == false
        && receipt["lane_id"] == lane_id
        && receipt.get("chat_id") == Some(&json!(chat_id))
        && receipt["strict_project"] == true
        && scope.account.is_some()
        && receipt["expected_account_id"].as_str() == scope.account
        && scope
            .user
            .is_none_or(|user| receipt["expected_user_id"] == user)
        && receipt.get("project_id") == Some(&json!(scope.project))
        && receipt["selection"].is_null()
        && matches!(receipt["state"].as_str(), Some("error" | "stopped"))
        && receipt["error"].as_str().is_some_and(|s| !s.is_empty())
}

pub(crate) fn native_receipt_identity(
    receipt: &Value,
    lane_id: &str,
    chat_id: Option<&str>,
    scope: ChatGptScope<'_>,
) -> bool {
    let selection = &receipt["selection"];
    receipt["lane_id"] == lane_id
        && receipt["chat_id"]
            .as_str()
            .is_some_and(|chat| !chat.is_empty() && chat_id.is_none_or(|expected| expected == chat))
        && scope.account.is_some()
        && selection["account_id"].as_str() == scope.account
        && scope.user.is_none_or(|user| selection["user_id"] == user)
        && selection["scope"] == "wire_only"
        && selection["picker_verified"] == false
        && selection["catalog_scope"]
            == if scope.project.is_some() {
                "gizmo"
            } else {
                "chat"
            }
        && selection.get("project_id") == Some(&json!(scope.project))
}

/// A synchronous reply from the original effect boundary can positively
/// reject before reserving a native lane. An observed rejection always
/// needs the durable exact-lane proof instead.
pub(crate) fn rejected_before_send(receipt: &Value) -> bool {
    matches!(receipt["state"].as_str(), Some("error" | "stopped"))
        && receipt["pre_dispatch"] == true
        && [
            "generating",
            "terminal_turn",
            "native_disposition_durable",
            "selection_durable",
        ]
        .iter()
        .all(|key| receipt.get(key).is_none_or(|v| v == false))
        && receipt["selection"].is_null()
}

pub(crate) fn capture_native_send(
    round: &mut crate::ledger::LeadRound,
    receipt: &Value,
    scope: ChatGptScope<'_>,
    bound: Option<&crate::ledger::NativeSelection>,
) -> Result<Option<crate::ledger::NativeSelection>, String> {
    if receipt["native_pre_dispatch_durable"] != true && rejected_before_send(receipt) {
        if round.accepted
            || !round.unresolved()
            || receipt
                .get("lane_id")
                .is_some_and(|lane| lane.as_str() != Some(round.lane_id.as_str()))
            || receipt.get("chat_id").is_some_and(|chat| {
                chat != &json!((!round.ref_id.is_empty()).then_some(round.ref_id.as_str()))
            })
        {
            return Err("native_rejection_identity_unconfirmed".into());
        }
        let reason = receipt["error"]
            .as_str()
            .unwrap_or(if receipt["state"] == "stopped" {
                "native_stopped_before_dispatch"
            } else {
                "lead_dispatch_rejected"
            });
        round.rejected(reason, parse_retry_after_secs(receipt));
        return Ok(None);
    }
    capture_native_round(round, receipt, scope, bound)
}

/// Capture positive native acceptance or durable exact terminal evidence
/// from a send/observe receipt. Never promote bare idle/marker/error to proof.
pub(crate) fn capture_native_round(
    round: &mut crate::ledger::LeadRound,
    receipt: &Value,
    scope: ChatGptScope<'_>,
    bound: Option<&crate::ledger::NativeSelection>,
) -> Result<Option<crate::ledger::NativeSelection>, String> {
    use crate::ledger::{LeadRoundPurpose, RoundDisposition};
    if !round.unresolved() {
        return Ok(None);
    }
    let expected = (!round.ref_id.is_empty()).then_some(round.ref_id.as_str());
    if receipt["native_pre_dispatch_durable"] == true {
        if round.accepted
            || !durable_pre_dispatch_rejection(receipt, &round.lane_id, expected, scope)
        {
            return Err("lead_round_native_disposition_unconfirmed".to_owned());
        }
        round.rejected(
            receipt["error"]
                .as_str()
                .expect("verified rejection reason"),
            parse_retry_after_secs(receipt),
        );
        return Ok(None);
    }
    if !native_receipt_identity(receipt, &round.lane_id, expected, scope) {
        return Err(if chatgpt_lane_missing(receipt, &round.lane_id, expected) {
            "lead_round_original_lane_missing"
        } else {
            "lead_round_native_identity_unconfirmed"
        }
        .to_owned());
    }
    let pair = native_selection_pair(&receipt["selection"])
        .ok_or("lead_round_native_selection_unconfirmed")?;
    if bound.is_some_and(|expected| expected != &pair)
        || (matches!(
            round.purpose,
            LeadRoundPurpose::Wake { .. } | LeadRoundPurpose::Replay { .. }
        ) && bound.is_none())
    {
        return Err("lead_round_native_selection_unconfirmed".to_owned());
    }
    let selection = native_selection_receipt(receipt, &round.lane_id, expected, scope);
    let terminal = native_terminal_disposition(receipt);
    if !terminal
        && !(receipt["state"] == "in_progress"
            && receipt["generating"] == true
            && selection.is_some())
    {
        return Err("lead_round_native_disposition_unconfirmed".to_owned());
    }
    if terminal && receipt["state"] == "settled" && selection.is_none() {
        return Err("lead_round_native_selection_unconfirmed".to_owned());
    }
    round.ref_id = receipt["chat_id"]
        .as_str()
        .expect("identity checked")
        .to_owned();
    round.accepted = true;
    if terminal {
        round.disposition = Some(match receipt["state"].as_str() {
            Some("settled") => RoundDisposition::Completed,
            Some("stopped") => RoundDisposition::Stopped,
            _ => RoundDisposition::Failed,
        });
        round.error = receipt["error"]
            .as_str()
            .map(|s| crate::ledger::truncate_chars(s, 240));
    }
    Ok(selection)
}

/// Historical terminal evidence must still identify this Work's original
/// execution, not just a coincident lane/chat string. Where wire evidence
/// is present, also compare the admitted participant pair.
pub(crate) fn participant_scope_matches(
    receipt: &Value,
    p: &crate::ledger::Participant,
    scope: ChatGptScope<'_>,
) -> bool {
    p.dispatch_id.as_deref().is_some_and(|lane| {
        native_receipt_identity(
            receipt,
            lane,
            (!p.ref_id.is_empty()).then_some(p.ref_id.as_str()),
            scope,
        )
    }) && native_selection_pair(&receipt["selection"])
        .is_some_and(|pair| p.selection.as_ref().is_none_or(|bound| bound == &pair))
}

pub(crate) fn native_dispatch_binding(
    receipt: &Value,
    p: &crate::ledger::Participant,
    scope: ChatGptScope<'_>,
) -> Option<(String, Option<crate::ledger::NativeSelection>)> {
    let lane = p.dispatch_id.as_deref()?;
    let expected = (!p.ref_id.is_empty()).then_some(p.ref_id.as_str());
    let chat = receipt["chat_id"].as_str()?;
    if !native_receipt_identity(receipt, lane, expected, scope)
        || !participant_scope_matches(receipt, p, scope)
    {
        return None;
    }
    let terminal = native_terminal_disposition(receipt);
    if !terminal && !(receipt["state"] == "in_progress" && receipt["generating"] == true) {
        return None;
    }
    let selection = native_selection_receipt(receipt, lane, Some(chat), scope);
    if selection.is_none() && !(terminal && receipt["state"] != "settled") {
        return None;
    }
    Some((chat.to_owned(), selection))
}

fn original_front_delivery_receipt(
    receipt: &Value,
    lane: &str,
    chat: &str,
    work_scope: ChatGptScope<'_>,
) -> bool {
    let selection = &receipt["selection"];
    let Some(user) = selection["user_id"]
        .as_str()
        .filter(|user| !user.is_empty())
    else {
        return false;
    };
    let Some(project) = selection
        .get("project_id")
        .filter(|v| v.is_null() || v.as_str().is_some_and(|s| !s.is_empty()))
    else {
        return false;
    };
    // Missing historical Work user pin is not inferred from today's login.
    // The original lane itself must carry the original user and project.
    let scope = ChatGptScope {
        account: work_scope.account,
        user: work_scope.user.or(Some(user)),
        project: project.as_str(),
    };
    native_terminal_disposition(receipt)
        && receipt["state"] == "settled"
        && native_selection_receipt(receipt, lane, Some(chat), scope).is_some()
}

pub fn native_selection_receipt(
    receipt: &Value,
    lane_id: &str,
    chat_id: Option<&str>,
    scope: ChatGptScope<'_>,
) -> Option<crate::ledger::NativeSelection> {
    let selection = &receipt["selection"];
    if !native_receipt_identity(receipt, lane_id, chat_id, scope)
        || !matches!(receipt["state"].as_str(), Some("in_progress" | "settled"))
        || receipt["selection_durable"] == false
        || (receipt["state"] == "settled" && receipt["selection_durable"] != true)
    {
        return None;
    }
    native_selection_pair(selection)
}

fn native_selection_pair(selection: &Value) -> Option<crate::ledger::NativeSelection> {
    let token = |v: &Value| {
        v.as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && s.as_bytes()[0].is_ascii_alphanumeric()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
            })
            .map(ToOwned::to_owned)
    };
    let model = token(&selection["model"])?;
    if model == "chatgpt-follow-latest" {
        return None;
    }
    let thinking_effort = if selection.get("thinking_effort")?.is_null() {
        None
    } else {
        Some(token(&selection["thinking_effort"])?)
    };
    Some(crate::ledger::NativeSelection {
        model,
        thinking_effort,
    })
}

#[cfg(test)]
#[test]
fn selection_receipt_requires_exact_original_identity_and_native_pair() {
    let scope = ChatGptScope {
        account: Some("acct-a"),
        user: Some("user-a"),
        project: Some("proj-a"),
    };
    let valid = json!({"state":"in_progress","generating":true,"lane_id":"lane-a","chat_id":"chat-a","selection":{
        "scope":"wire_only","picker_verified":false,"account_id":"acct-a","user_id":"user-a","project_id":"proj-a",
        "catalog_scope":"gizmo","model":"future-reasoner","thinking_effort":"future-power"
    }});
    let read = |receipt: &Value| native_selection_receipt(receipt, "lane-a", Some("chat-a"), scope);
    assert_eq!(
        read(&valid).unwrap().thinking_effort.as_deref(),
        Some("future-power")
    );
    for (path, value) in [
        ("/lane_id", json!("lane-b")),
        ("/chat_id", json!("chat-b")),
        ("/selection/account_id", json!("acct-b")),
        ("/selection/user_id", json!("other-user")),
        ("/selection/user_id", json!(null)),
        ("/selection/project_id", json!(null)),
        ("/selection/catalog_scope", json!("chat")),
        ("/selection/scope", json!("other")),
        ("/selection/picker_verified", json!(true)),
        ("/selection/model", json!("chatgpt-follow-latest")),
        ("/selection/thinking_effort", json!(12)),
    ] {
        let mut bad = valid.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(read(&bad).is_none(), "{path}: {bad}");
    }
    let mut settled = valid.clone();
    settled["state"] = json!("settled");
    assert!(
        read(&settled).is_none(),
        "legacy wire-only settlement is not durable"
    );
    settled["selection_durable"] = json!(false);
    assert!(read(&settled).is_none());
    settled["selection_durable"] = json!(true);
    assert!(read(&settled).is_some());
    let mut failed = settled.clone();
    failed["state"] = json!("error");
    failed["generating"] = json!(false);
    failed["terminal_turn"] = json!(true);
    failed["selection_durable"] = json!(false);
    failed["native_disposition_durable"] = json!(true);
    assert!(native_terminal_disposition(&failed));
    assert!(native_receipt_identity(
        &failed,
        "lane-a",
        Some("chat-a"),
        scope
    ));
    assert!(
        read(&failed).is_none(),
        "failed effect does not establish a selection"
    );
    failed["native_disposition_durable"] = json!(false);
    assert!(!native_terminal_disposition(&failed));
    let mut missing = valid.clone();
    missing["selection"]
        .as_object_mut()
        .unwrap()
        .remove("thinking_effort");
    assert!(read(&missing).is_none());
    missing["selection"]["thinking_effort"] = Value::Null;
    let no_effort = read(&missing).unwrap();
    assert_eq!(no_effort.wire_effort(), "chatgpt-no-effort");
    let pair = read(&valid).unwrap();
    let mut round = crate::ledger::LeadRound {
        lane_id: "lane-a".to_owned(),
        generation: 1,
        backend: "chatgpt".to_owned(),
        ref_id: "chat-a".to_owned(),
        profile: None,
        codex_binding: None,
        turn_id: None,
        purpose: crate::ledger::LeadRoundPurpose::Wake {
            delivery_id: "wake-a".to_owned(),
        },
        accepted: false,
        disposition: None,
        error: None,
        retry_not_before_unix: None,
        projected: false,
        next_probe_at_unix: 0,
        next_remote_observe_unix: 0,
        unconfirmed_reads: 0,
    };
    let rejected = json!({"state":"stopped","error":"native_stopped_before_dispatch",
        "lane_id":"lane-a","chat_id":"chat-a","expected_account_id":"acct-a","expected_user_id":"user-a","project_id":"proj-a",
        "strict_project":true,"pre_dispatch":true,"generating":false,"native_pre_dispatch_durable":true});
    let mut rejected_round = round.clone();
    for (key, value) in [
        ("lane_id", json!("other")),
        ("chat_id", json!(null)),
        ("expected_account_id", json!("other")),
        ("expected_user_id", json!("other-user")),
        ("expected_user_id", json!(null)),
        ("project_id", json!(null)),
        ("native_pre_dispatch_durable", json!(false)),
        ("strict_project", json!(false)),
    ] {
        let mut wrong = rejected.clone();
        wrong[key] = value;
        assert!(capture_native_round(&mut rejected_round, &wrong, scope, Some(&pair)).is_err());
        assert!(rejected_round.unresolved());
    }
    assert!(
        capture_native_round(&mut rejected_round, &rejected, scope, Some(&pair))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        rejected_round.disposition,
        Some(crate::ledger::RoundDisposition::RejectedBeforeDispatch)
    );
    // Synchronous no-effect proof and recovered durable proof use the same
    // deadline policy. Neither malformed explicit identity nor accepted
    // execution evidence can authorize a retry.
    let now = crate::ledger::now_unix();
    let raw =
        json!({"state":"error","error":"backend_http_429","pre_dispatch":true,"retry_after":"45"});
    for (key, value) in [
        ("lane_id", json!("wrong")),
        ("lane_id", json!(7)),
        ("chat_id", json!(null)),
        ("selection_durable", json!(true)),
        ("terminal_turn", json!(true)),
        ("generating", json!(true)),
    ] {
        let mut wrong = raw.clone();
        wrong[key] = value;
        let mut attempt = round.clone();
        assert!(capture_native_send(&mut attempt, &wrong, scope, Some(&pair)).is_err());
        assert!(attempt.unresolved());
    }
    let mut sync = round.clone();
    assert!(capture_native_send(&mut sync, &raw, scope, Some(&pair))
        .unwrap()
        .is_none());
    let due = sync.retry_not_before_unix.unwrap();
    assert!(due >= now + 45 && due <= crate::ledger::now_unix() + 45);
    assert_eq!(
        sync.rejection(),
        Some(crate::ledger::LeadRejection::RetryAt(due))
    );
    let mut historical = rejected.clone();
    historical["state"] = json!("error");
    historical["error"] = json!("backend_http_429");
    historical["retry_after"] = json!("45");
    let mut recovered = round.clone();
    assert!(
        capture_native_round(&mut recovered, &historical, scope, Some(&pair))
            .unwrap()
            .is_none()
    );
    let original_due = recovered.retry_not_before_unix;
    historical["retry_after"] = json!("600");
    assert!(
        capture_native_round(&mut recovered, &historical, scope, Some(&pair))
            .unwrap()
            .is_none()
    );
    assert_eq!(recovered.retry_not_before_unix, original_due);
    let mut legacy = recovered.clone();
    legacy.retry_not_before_unix = None;
    assert_eq!(
        legacy.rejection(),
        Some(crate::ledger::LeadRejection::Pause)
    );
    let mut accepted_round = round.clone();
    accepted_round.accepted = true;
    assert!(capture_native_round(&mut accepted_round, &rejected, scope, Some(&pair)).is_err());
    let mut mismatched = valid.clone();
    mismatched["selection"]["thinking_effort"] = json!("other-effort");
    assert!(capture_native_round(&mut round, &mismatched, scope, Some(&pair)).is_err());
    assert!(!round.accepted && round.unresolved());
    assert!(capture_native_round(&mut round, &valid, scope, None).is_err());
    assert_eq!(
        capture_native_round(&mut round, &valid, scope, Some(&pair)).unwrap(),
        Some(pair.clone())
    );
    assert!(round.accepted && round.unresolved());
    let mut failed = valid.clone();
    failed["state"] = json!("error");
    failed["error"] = json!("remote_stream_failed");
    failed["generating"] = json!(false);
    failed["terminal_turn"] = json!(true);
    failed["native_disposition_durable"] = json!(true);
    failed["selection_durable"] = json!(false);
    failed["selection"]["model"] = json!("wrong-model");
    assert!(capture_native_round(&mut round, &failed, scope, Some(&pair)).is_err());
    assert!(round.unresolved());
    failed["selection"]["model"] = json!(pair.model);
    assert!(
        capture_native_round(&mut round, &failed, scope, Some(&pair))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        round.disposition,
        Some(crate::ledger::RoundDisposition::Failed)
    );
    assert!(
        round.rejection().is_none(),
        "accepted failure is not a retry authorization"
    );
}

pub fn has_user_marker(chat: &Value, marker: &str) -> bool {
    chat["messages"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row["role"] == "user"
                && row["text"]
                    .as_str()
                    .is_some_and(|text| text.lines().next() == Some(marker))
        })
    })
}

fn codex_turn_evidence(thread: &Value, turn_id: Option<&str>) -> (Option<String>, String) {
    let turn = thread["turns"].as_array().and_then(|turns| match turn_id {
        Some(id) => turns.iter().find(|turn| turn["id"] == id),
        None => turns.last(),
    });
    let Some(turn) = turn else {
        return (None, String::new());
    };
    let status = turn["status"].as_str().map(ToOwned::to_owned);
    let result = turn["items"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .filter(|item| {
            matches!(
                item["type"].as_str(),
                Some("agentMessage" | "assistantMessage")
            )
        })
        .filter_map(|item| extract_item_text(item, |text| !text.trim().is_empty(), |_| true))
        .find(|text| !text.trim().is_empty())
        .map(|text| text.chars().take(2000).collect())
        .unwrap_or_default();
    (status, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_turn_start_params_forward_effort_without_hardcoded_models() {
        let params = TurnIntent {
            cwd: Some("/tmp/work"),
            effort: Some("high"),
            approval_policy: Some("never"),
            ..TurnIntent::default()
        }
        .turn_start("thread-1", "check status");
        assert_eq!(params["threadId"], "thread-1");
        assert_eq!(params["cwd"], "/tmp/work");
        assert_eq!(params["effort"], "high");
        assert_eq!(params["approvalPolicy"], "never");
        assert!(params.get("model").is_none());
    }

    #[test]
    fn codex_turn_evidence_uses_last_nonblank_agent_item_and_character_limit() {
        let long = "한".repeat(2001);
        let thread = json!({"turns":[{"id":"turn","status":"completed","items":[
            {"type":"agentMessage","text":"old"},
            {"type":"assistantMessage","text":" ","content":[{"text":""},{"text":long}]},
            {"type":"agentMessage","text":" ","content":[{"text":" "}]},
            {"type":"message","text":"ignored"}
        ]}]});
        let (status, text) = codex_turn_evidence(&thread, Some("turn"));
        assert_eq!(status.as_deref(), Some("completed"));
        assert_eq!(text, format!("\n{}", "한".repeat(1999)));
    }

    #[test]
    fn codex_turn_evidence_stays_attached_to_the_registered_turn() {
        let thread = json!({"turns":[
            {"id":"first","status":"failed","items":[]},
            {"id":"second","status":"completed","items":[{"type":"agentMessage","text":"new result"}]}
        ]});
        assert_eq!(
            codex_turn_evidence(&thread, Some("first")),
            (Some("failed".into()), String::new())
        );
        assert_eq!(
            codex_turn_evidence(&thread, Some("missing")),
            (None, String::new())
        );
        assert_eq!(
            codex_turn_evidence(&thread, None),
            (Some("completed".into()), "new result".into())
        );
        assert_eq!(codex_turn_evidence(&json!({}), None), (None, String::new()));
    }
}
