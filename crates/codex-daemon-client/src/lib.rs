//! Minimal public JSON-RPC client for the official `codex app-server daemon`.
//!
//! Shared by `codex-ext` (`cdx`) and `mcp/termux-codex`.
//! Uses direct RFC 6455 WebSocket-over-UDS framing against the daemon's
//! `app-server-control/app-server-control.sock` with `/proc/self/fd/<dirfd>/...`
//! resolution for Termux `termux-uds-fd35` short socket paths.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Extract an item's direct text, or join its text content parts with newlines.
/// The caller chooses whether direct text suppresses the fallback and which
/// content parts to retain; item kind, turn selection and limits stay with it.
pub fn extract_item_text(
    item: &Value,
    accept_direct: impl Fn(&str) -> bool,
    accept_part: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(text) = item["text"].as_str().filter(|text| accept_direct(text)) {
        return Some(text.to_owned());
    }
    item["content"].as_array().map(|parts| {
        parts
            .iter()
            .filter(|part| is_text_content_part(part))
            .filter_map(|part| part["text"].as_str())
            .filter(|text| accept_part(text))
            .collect::<Vec<_>>()
            .join("\n")
    })
}

// Supported legacy text content has an untyped text part or an explicit
// text/output_text discriminator. Other typed parts are not assistant text.
fn is_text_content_part(part: &Value) -> bool {
    part.get("type")
        .is_none_or(|kind| kind == "text" || kind == "output_text")
}

/// Coherent evidence from a single bound response. A nested nullable model
/// is explicitly unavailable in the upstream Thread schema, not a second
/// model choice. Effort null is a legitimate value, distinct from omission.
fn bound_selection_field<'a>(bound: &'a Value, key: &str) -> Result<Option<&'a str>> {
    let outer = bound.get(key);
    let nested = bound["thread"].get(key);
    let valid = |value: &Value, nullable: bool| {
        (nullable && value.is_null()) || value.as_str().is_some_and(|s| !s.trim().is_empty())
    };
    if outer.is_some_and(|v| !valid(v, key == "reasoningEffort"))
        || nested.is_some_and(|v| !valid(v, key != "modelProvider"))
    {
        return Err(DaemonError::Protocol(format!(
            "daemon malformed bound selection: {key}"
        )));
    }
    if let (Some(a), Some(b)) = (outer, nested) {
        if a != b && !(key == "model" && b.is_null()) {
            return Err(DaemonError::Protocol(format!(
                "daemon contradictory bound selection: {key}"
            )));
        }
    }
    Ok(outer.or(nested).and_then(Value::as_str))
}

/// Optional selection intent. This is protocol construction and validation
/// against the daemon's own bound thread/catalog, not model policy.
#[derive(Clone, Copy, Default)]
pub struct TurnIntent<'a> {
    pub cwd: Option<&'a str>,
    pub model: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub approval_policy: Option<&'a str>,
}

impl TurnIntent<'_> {
    pub fn validate(&self) -> std::result::Result<(), String> {
        for (name, value) in [
            ("model", self.model),
            ("model_provider", self.provider),
            ("reasoning_effort", self.effort),
        ] {
            if value.is_some_and(|s| {
                s.is_empty()
                    || s.len() > 128
                    || s.trim() != s
                    || s.chars().any(|c| c.is_control() || c.is_whitespace())
            }) {
                return Err(format!(
                    "{name} must be a non-empty bounded selection token"
                ));
            }
        }
        Ok(())
    }

    pub fn thread_start(self) -> Value {
        let mut params = json!({});
        for (key, value) in [
            ("cwd", self.cwd),
            ("model", self.model),
            ("modelProvider", self.provider),
            ("approvalPolicy", self.approval_policy),
        ] {
            if let Some(v) = value {
                params[key] = json!(v);
            }
        }
        if let Some(effort) = self.effort {
            params["config"] = json!({"model_reasoning_effort":effort});
        }
        params
    }

    pub fn thread_resume(self, thread_id: &str) -> Value {
        let mut params = json!({"threadId":thread_id});
        // Model and effort are turn-level overrides on a resumed thread;
        // absence must preserve the daemon's persisted selection.
        if let Some(provider) = self.provider {
            params["modelProvider"] = json!(provider);
        }
        params
    }

    pub fn turn_start(self, thread_id: &str, prompt: &str) -> Value {
        let mut params = json!({"threadId":thread_id,"input":[{"type":"text","text":prompt}]});
        for (key, value) in [
            ("cwd", self.cwd),
            ("model", self.model),
            ("effort", self.effort),
            ("approvalPolicy", self.approval_policy),
        ] {
            if let Some(v) = value {
                params[key] = json!(v);
            }
        }
        params
    }

    pub fn needs_selection_evidence(self) -> bool {
        self.model.is_some() || self.provider.is_some() || self.effort.is_some()
    }

    /// Bound thread data may be a thread/start or thread/resume response
    /// (top-level effective fields) or thread/read (thread fields).
    pub fn validate_bound(
        self,
        client: &mut DaemonClient,
        bound: &Value,
        new_thread: bool,
    ) -> Result<()> {
        let bound_provider = bound_selection_field(bound, "modelProvider")?;
        let bound_model = bound_selection_field(bound, "model")?;
        let bound_effort = bound_selection_field(bound, "reasoningEffort")?;
        if !self.needs_selection_evidence() {
            return Ok(());
        }
        let provider = bound_provider
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DaemonError::Protocol("daemon bound provider is unavailable".into()))?;
        if self.provider.is_some_and(|requested| requested != provider) {
            return Err(DaemonError::Protocol(
                "daemon did not bind requested model provider".into(),
            ));
        }
        // A newly created thread must actually establish the explicit
        // requested configuration. On an existing thread a deliberate
        // model/effort change belongs to turn/start instead.
        if new_thread
            && (self
                .model
                .is_some_and(|requested| bound_model != Some(requested))
                || self
                    .effort
                    .is_some_and(|requested| bound_effort != Some(requested)))
        {
            return Err(DaemonError::Protocol(
                "daemon did not bind requested new-thread model/effort".into(),
            ));
        }
        if self.model.is_none() && self.effort.is_none() {
            return Ok(());
        }
        let model = self
            .model
            .or(bound_model)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| DaemonError::Protocol("daemon bound model is unavailable".into()))?;
        let mut cursor = None::<String>;
        let mut matching = None::<Value>;
        let mut seen = std::collections::HashSet::new();
        // Use the exact upstream provider-scoped model/list contract. The
        // page bound prevents a corrupt cursor from trapping a caller.
        for _ in 0..64 {
            let mut params = json!({"modelProvider":provider,"includeHidden":true,"limit":100});
            if let Some(ref cursor) = cursor {
                params["cursor"] = json!(cursor);
            }
            let page = client.call("model/list", params)?;
            let rows = page["data"]
                .as_array()
                .ok_or_else(|| DaemonError::Protocol("daemon model/list lacks data".into()))?;
            for row in rows.iter().filter(|row| row["model"] == model) {
                if matching.replace(row.clone()).is_some() {
                    return Err(DaemonError::Protocol(
                        "ambiguous daemon model selection".into(),
                    ));
                }
            }
            match page.get("nextCursor") {
                None | Some(Value::Null) => {
                    let row = matching.ok_or_else(|| {
                        DaemonError::Protocol("requested model is not in daemon catalog".into())
                    })?;
                    if let Some(effort) = self.effort {
                        let choices =
                            row["supportedReasoningEfforts"].as_array().ok_or_else(|| {
                                DaemonError::Protocol("daemon model has no effort evidence".into())
                            })?;
                        let supported = choices
                            .iter()
                            .any(|v| v["reasoningEffort"].as_str() == Some(effort))
                            || (choices.is_empty()
                                && row["defaultReasoningEffort"].as_str() == Some(effort));
                        if !supported {
                            return Err(DaemonError::Protocol(
                                "requested reasoning effort is not in daemon model capabilities"
                                    .into(),
                            ));
                        }
                    }
                    return Ok(());
                }
                Some(Value::String(next))
                    if !next.is_empty() && next.len() <= 4096 && seen.insert(next.clone()) =>
                {
                    cursor = Some(next.clone());
                }
                _ => {
                    return Err(DaemonError::Protocol(
                        "invalid daemon model/list cursor".into(),
                    ))
                }
            }
        }
        Err(DaemonError::Protocol(
            "daemon model/list page limit exceeded".into(),
        ))
    }
}

const MAX_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const FD35_PREFIX: &str = "/proc/self/fd/35/";
static NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub enum DaemonError {
    Io(io::Error),
    SocketNotFound(PathBuf),
    Handshake(String),
    Protocol(String),
    Rpc { code: i64, message: String },
    Cli(String),
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "daemon I/O error: {err}"),
            Self::SocketNotFound(path) => {
                write!(
                    f,
                    "app-server daemon control socket not found: {}",
                    path.display()
                )
            }
            Self::Handshake(msg) => write!(f, "daemon WebSocket handshake failed: {msg}"),
            Self::Protocol(msg) => write!(f, "daemon protocol error: {msg}"),
            Self::Rpc { code, message } => write!(f, "daemon RPC error ({code}): {message}"),
            Self::Cli(msg) => write!(f, "daemon CLI error: {msg}"),
        }
    }
}

impl std::error::Error for DaemonError {}

impl From<io::Error> for DaemonError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

pub type Result<T> = std::result::Result<T, DaemonError>;

/// The admission owner resolves this once. A durable binding is never
/// reinterpreted through a current profile label or environment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CodexRoute {
    Home { home: PathBuf, tmpdir: PathBuf },
    Socket { path: PathBuf },
}

/// Non-secret evidence from the official account/read response. Upstream
/// retains ownership of credentials; no synthetic account or user ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexAuthEvidence {
    pub requires_openai_auth: bool,
    pub account_type: Option<String>,
    pub user_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexBinding {
    pub route: CodexRoute,
    pub reported_home: PathBuf,
    pub auth: CodexAuthEvidence,
}

fn absolute_route_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        && !path.as_os_str().as_encoded_bytes().contains(&0)
}

/// Named profile path checking is shared; the entrypoints deliberately
/// retain their different default/explicit-name and missing-profile policies.
pub fn named_profile_home(
    home: &Path,
    name: &str,
    require_existing: bool,
) -> std::result::Result<PathBuf, String> {
    if !absolute_route_path(home)
        || name.is_empty()
        || Path::new(name).components().count() != 1
        || !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
        || name.contains('\0')
    {
        return Err("invalid codex profile path".to_owned());
    }
    let base = home.join(".local/share/codex/manager/profiles");
    let pdir = base.join(name);
    let dir = pdir.join("home");
    let uid = unsafe { libc::geteuid() };
    for check in [&base, &pdir, &dir] {
        match fs::symlink_metadata(check) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() && m.uid() == uid => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound && !require_existing => (),
            _ => {
                return Err(format!(
                    "unsafe or unavailable codex profile path: {}",
                    check.display()
                ))
            }
        }
    }
    Ok(dir)
}

#[derive(Debug)]
pub enum CodexConnectError {
    Route(&'static str),
    RouteResolution(String),
    Daemon(DaemonError),
    OwnerEvidence(String),
}

impl fmt::Display for CodexConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Route(code) => f.write_str(code),
            Self::RouteResolution(detail) | Self::OwnerEvidence(detail) => f.write_str(detail),
            Self::Daemon(e) => write!(f, "codex_daemon_unavailable: {e}"),
        }
    }
}

impl CodexRoute {
    pub fn home(home: &Path, tmpdir: &Path) -> std::result::Result<Self, String> {
        if !absolute_route_path(home) || !absolute_route_path(tmpdir) {
            return Err("codex_home_route_not_absolute".to_owned());
        }
        let home =
            fs::canonicalize(home).map_err(|e| format!("codex_home_route_unavailable: {e}"))?;
        let tmpdir =
            fs::canonicalize(tmpdir).map_err(|e| format!("codex_tmpdir_route_unavailable: {e}"))?;
        Ok(Self::Home { home, tmpdir })
    }

    pub fn socket(path: &Path) -> std::result::Result<Self, String> {
        if !absolute_route_path(path) {
            return Err("codex_socket_route_not_absolute".to_owned());
        }
        Ok(Self::Socket {
            path: path.to_owned(),
        })
    }

    fn connect(
        &self,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> std::result::Result<DaemonClient, CodexConnectError> {
        match self {
            Self::Home { home, tmpdir } => {
                if !absolute_route_path(home)
                    || !absolute_route_path(tmpdir)
                    || fs::canonicalize(home).ok().as_ref() != Some(home)
                    || fs::canonicalize(tmpdir).ok().as_ref() != Some(tmpdir)
                {
                    return Err(CodexConnectError::Route("codex_home_route_changed"));
                }
                DaemonClient::connect(home, tmpdir, timeout, client_name, client_version)
            }
            Self::Socket { path } => {
                if !absolute_route_path(path) {
                    return Err(CodexConnectError::Route("codex_socket_route_not_absolute"));
                }
                DaemonClient::connect_socket_path(path, timeout, client_name, client_version)
            }
        }
        .map_err(CodexConnectError::Daemon)
    }

    /// Connect and verify owner evidence on that very connection, before
    /// returning a client usable for owner-scoped reads or effects.
    pub fn connect_bound(
        &self,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> std::result::Result<(DaemonClient, CodexBinding), CodexConnectError> {
        let (client, binding) = self.connect_observed(timeout, client_name, client_version)?;
        binding
            .auth
            .require_authenticated()
            .map_err(CodexConnectError::OwnerEvidence)?;
        Ok((client, binding))
    }

    /// Capture the exact source owner without granting an execution client.
    /// A signed-out daemon can still own persisted local thread metadata.
    pub fn source_binding(
        &self,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> std::result::Result<CodexBinding, CodexConnectError> {
        let (mut client, binding) = self.connect_observed(timeout, client_name, client_version)?;
        client.close();
        Ok(binding)
    }

    fn connect_observed(
        &self,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> std::result::Result<(DaemonClient, CodexBinding), CodexConnectError> {
        let mut client = self.connect(timeout, client_name, client_version)?;
        let binding = self
            .connection_evidence(&mut client)
            .map_err(CodexConnectError::OwnerEvidence)?;
        Ok((client, binding))
    }

    fn connection_evidence(
        &self,
        client: &mut DaemonClient,
    ) -> std::result::Result<CodexBinding, String> {
        let reported_home = client
            .reported_home()
            .filter(|p| absolute_route_path(p))
            .ok_or("codex_reported_home_unconfirmed")?
            .to_path_buf();
        if let Self::Home { home, .. } = self {
            if fs::canonicalize(&reported_home).ok().as_ref() != Some(home) {
                return Err("codex_reported_home_mismatch".to_owned());
            }
        }
        let response = client
            .call("account/read", json!({"refreshToken":false}))
            .map_err(|e| format!("codex_authentication_unavailable: {e}"))?;
        let auth = CodexAuthEvidence::from_response(&response)?;
        Ok(CodexBinding {
            route: self.clone(),
            reported_home,
            auth,
        })
    }
}

impl CodexAuthEvidence {
    fn from_response(response: &Value) -> std::result::Result<Self, String> {
        let malformed = || "codex_authentication_evidence_unconfirmed".to_owned();
        let requires_openai_auth = response["requiresOpenaiAuth"]
            .as_bool()
            .ok_or_else(malformed)?;
        let account_type = match response.get("account") {
            None if requires_openai_auth => return Err(malformed()),
            None | Some(Value::Null) => None,
            Some(account) => Some(
                account["type"]
                    .as_str()
                    .filter(|s| matches!(*s, "apiKey" | "chatgpt" | "amazonBedrock" | "gcp"))
                    .ok_or_else(malformed)?
                    .to_owned(),
            ),
        };
        let user_id = match response.get("userId") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_str()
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
        Ok(Self {
            requires_openai_auth,
            account_type,
            user_id,
        })
    }

    fn require_authenticated(&self) -> std::result::Result<(), String> {
        if self.requires_openai_auth && self.account_type.is_none() {
            return Err("codex_authentication_required".to_owned());
        }
        Ok(())
    }
}

impl CodexBinding {
    /// Read one exact stored thread from the frozen source owner. No client
    /// escapes this method and no model execution or thread loading occurs.
    /// Account evidence remains exact, including a genuinely signed-out owner.
    pub fn read_thread_metadata(
        &self,
        thread_id: &str,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> std::result::Result<ThreadMetadata, String> {
        if assigned_id(&Value::String(thread_id.to_owned())) != Some(thread_id) {
            return Err("codex_observation_thread_mismatch".to_owned());
        }
        let (mut client, observed) = self
            .route
            .connect_observed(timeout, client_name, client_version)
            .map_err(|e| e.to_string())?;
        if observed != *self {
            return Err("codex_bound_identity_mismatch".to_owned());
        }
        let raw = client.read_thread_raw(thread_id, false);
        client.close();
        ThreadMetadata::from_response(&raw.map_err(|e| e.to_string())?, thread_id)
    }

    pub fn connect(
        &self,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> std::result::Result<DaemonClient, String> {
        let (client, observed) = self
            .route
            .connect_bound(timeout, client_name, client_version)
            .map_err(|e| e.to_string())?;
        if observed != *self {
            return Err("codex_bound_identity_mismatch".to_owned());
        }
        Ok(client)
    }
}

/// Only the official owner's exact location and provider observation. The
/// consumer still verifies the configured physical corpus and source bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadMetadata {
    pub path: PathBuf,
    pub model_provider: String,
}

impl ThreadMetadata {
    fn from_response(raw: &Value, thread_id: &str) -> std::result::Result<Self, String> {
        let thread = exact_thread_snapshot(raw, thread_id)?;
        let path = thread["path"]
            .as_str()
            .map(PathBuf::from)
            .filter(|path| absolute_route_path(path))
            .ok_or("codex_thread_source_unconfirmed")?;
        let model_provider = assigned_id(&thread["modelProvider"])
            .ok_or("codex_thread_source_unconfirmed")?
            .to_owned();
        Ok(Self {
            path,
            model_provider,
        })
    }
}

/// Protocol-level target, not a profile/session policy. Loaded existing
/// threads preserve their deliberate turn-level model and effort choices.
#[derive(Clone, Copy)]
pub enum ThreadTarget<'a> {
    New { default_cwd: Option<&'a str> },
    Resume(&'a str),
    Loaded(&'a str),
}

/// The actual assigned identity must be synchronously persisted by the
/// caller's rightful owner. This helper never owns a receipt or Work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignedIdentity<'a> {
    Thread(&'a str),
    Turn {
        thread_id: &'a str,
        turn_id: &'a str,
    },
}

#[derive(Debug)]
pub enum DispatchFailure {
    Preflight(String),
    ThreadUncertain(String),
    ThreadRecord {
        thread_id: String,
        detail: String,
    },
    Selection {
        thread_id: String,
        thread_mutated: bool,
        detail: String,
    },
    TurnUncertain {
        thread_id: String,
        detail: String,
    },
    TurnRecord {
        thread_id: String,
        turn_id: String,
        detail: String,
    },
}

impl fmt::Display for DispatchFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preflight(detail) => write!(f, "codex_preflight_failed: {detail}"),
            Self::ThreadUncertain(detail) => {
                write!(f, "codex_thread_identity_unconfirmed: {detail}")
            }
            Self::ThreadRecord { thread_id, detail } => write!(
                f,
                "codex_thread_identity_persistence_unconfirmed: {thread_id}: {detail}"
            ),
            Self::Selection { detail, .. } => {
                write!(f, "codex_selection_rejected_before_turn: {detail}")
            }
            Self::TurnUncertain { thread_id, detail } => {
                write!(f, "codex_turn_identity_unconfirmed: {thread_id}: {detail}")
            }
            Self::TurnRecord {
                thread_id,
                turn_id,
                detail,
            } => write!(
                f,
                "codex_turn_identity_persistence_unconfirmed: {thread_id}/{turn_id}: {detail}"
            ),
        }
    }
}

fn assigned_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty() && id.len() <= 512 && id.trim() == *id && !id.chars().any(char::is_control)
    })
}

/// Verify an exact official thread/read snapshot before interpreting its
/// turn history. NotLoaded, malformed or a different thread is unavailable.
pub fn exact_thread<'a>(raw: &'a Value, thread_id: &str) -> std::result::Result<&'a Value, String> {
    let thread = exact_thread_snapshot(raw, thread_id)?;
    if thread["status"]["type"] == "notLoaded" {
        return Err("codex_thread_snapshot_unavailable".to_owned());
    }
    Ok(thread)
}

fn exact_thread_snapshot<'a>(
    raw: &'a Value,
    thread_id: &str,
) -> std::result::Result<&'a Value, String> {
    let thread = &raw["thread"];
    if assigned_id(&thread["id"]) != Some(thread_id) {
        return Err("codex_observation_thread_mismatch".to_owned());
    }
    if !matches!(
        thread["status"]["type"].as_str(),
        Some("idle" | "active" | "systemError" | "notLoaded")
    ) {
        return Err("codex_thread_snapshot_unavailable".to_owned());
    }
    Ok(thread)
}

/// Exact turn lookup never substitutes a different turn for missing identity.
pub fn exact_turn<'a>(thread: &'a Value, turn_id: &str) -> std::result::Result<&'a Value, String> {
    let turns = thread["turns"]
        .as_array()
        .ok_or("codex_turn_history_unconfirmed")?;
    let mut found = turns
        .iter()
        .filter(|t| assigned_id(&t["id"]) == Some(turn_id));
    let turn = found.next().ok_or("codex_original_turn_unavailable")?;
    if found.next().is_some()
        || !matches!(
            turn["status"].as_str(),
            Some("completed" | "failed" | "interrupted" | "inProgress")
        )
    {
        return Err("codex_original_turn_unconfirmed".to_owned());
    }
    Ok(turn)
}

/// Official agentMessage and the supported legacy assistant aliases.
/// An explicitly non-assistant role on a legacy message is not output.
pub fn is_assistant_item(item: &Value) -> bool {
    match item["type"].as_str() {
        Some("agentMessage") => true,
        Some("assistantMessage" | "message") => item
            .get("role")
            .is_none_or(|role| role.is_null() || role == "assistant"),
        _ => false,
    }
}

/// A full item view is necessary but not sufficient for available assistant
/// output. Validate output-bearing fields once, before any consumer selects
/// text. Unknown typed non-output items remain opaque, never assistant text.
/// An empty full view (or empty valid text) is available empty output.
pub fn checked_turn_items(turn: &Value) -> Option<&[Value]> {
    if turn.get("itemsView").is_some_and(|view| view != "full") {
        return None;
    }
    let items = turn["items"].as_array()?;
    for item in items {
        if item["type"].as_str().is_none_or(str::is_empty) {
            return None;
        }
        // Legacy role discriminators must not silently turn a malformed
        // assistant item into an unrelated item. Known non-assistant
        // generic message roles remain opaque.
        if matches!(item["type"].as_str(), Some("assistantMessage" | "message")) {
            if let Some(role) = item.get("role").filter(|role| !role.is_null()) {
                let role = role.as_str().filter(|role| !role.is_empty())?;
                if item["type"] == "assistantMessage" && role != "assistant" {
                    return None;
                }
            }
        }
        if !is_assistant_item(item) {
            continue;
        }
        let direct = match item.get("text") {
            Some(Value::String(_)) => true,
            None | Some(Value::Null) => false,
            _ => return None,
        };
        // The stock agentMessage schema requires a string text, not a
        // content fallback. Legacy aliases may have only content.
        if item["type"] == "agentMessage" && !direct {
            return None;
        }
        let content = match item.get("content") {
            None | Some(Value::Null) => false,
            Some(Value::Array(parts)) => {
                for part in parts {
                    if !part.is_object()
                        || part
                            .get("type")
                            .is_some_and(|kind| kind.as_str().is_none_or(str::is_empty))
                        || (is_text_content_part(part) && !part["text"].is_string())
                    {
                        return None;
                    }
                }
                true
            }
            _ => return None,
        };
        if !direct && !content {
            return None;
        }
    }
    Some(items)
}

/// Resolve the current active target, including an optional explicit
/// expected ID; a non-active or conflicting target is not a mutation grant.
pub fn active_turn(
    thread: &Value,
    expected: Option<&str>,
) -> std::result::Result<Option<String>, String> {
    let turns = thread["turns"]
        .as_array()
        .ok_or("codex_turn_history_unconfirmed")?;
    let mut found = turns.iter().filter(|t| t["status"] == "inProgress");
    let Some(turn) = found.next() else {
        return if thread["status"]["type"] == "idle" && expected.is_none() {
            Ok(None)
        } else {
            Err("codex_active_turn_unconfirmed".to_owned())
        };
    };
    let id = assigned_id(&turn["id"]).ok_or("codex_active_turn_unconfirmed")?;
    if found.next().is_some()
        || thread["status"]["type"] != "active"
        || expected.is_some_and(|expected| expected != id)
    {
        return Err("codex_active_turn_unconfirmed".to_owned());
    }
    // Reject duplicate identities even if only one copy says inProgress.
    exact_turn(thread, id)?;
    Ok(Some(id.to_owned()))
}

/// Holds any open temporary directory FD required to keep `/proc/self/fd/<fd>/...` valid.
pub struct ResolvedSocket {
    _dir_fd: Option<OwnedFd>,
    pub connect_path: PathBuf,
}

/// Resolve `$CODEX_HOME/app-server-control/app-server-control.sock` to a connectable path.
///
/// Under Termux `termux-uds-fd35`, the control socket symlink points to
/// `/proc/self/fd/35/<uid>/<hash>` to stay under Linux's 108-byte `SUN_LEN` limit.
/// Rebinding through a fresh `O_RDONLY | O_DIRECTORY | O_CLOEXEC` descriptor on
/// `tmpdir` yields `/proc/self/fd/<dirfd>/<uid>/<hash>` without touching FD 35.
pub fn discover_control_socket(codex_home: &Path, tmpdir: &Path) -> Result<ResolvedSocket> {
    let sock_entry = codex_home
        .join("app-server-control")
        .join("app-server-control.sock");
    let meta = match fs::symlink_metadata(&sock_entry) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(DaemonError::SocketNotFound(sock_entry));
        }
        Err(err) => return Err(DaemonError::Io(err)),
    };

    if meta.file_type().is_symlink() {
        let target = fs::read_link(&sock_entry)?;
        if let Some(target_str) = target.to_str() {
            if let Some(rel) = target_str.strip_prefix(FD35_PREFIX) {
                if rel.is_empty()
                    || rel.starts_with('/')
                    || rel
                        .split('/')
                        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
                {
                    return Err(DaemonError::Protocol(format!(
                        "unsafe FD 35 socket symlink target: {target_str}"
                    )));
                }
                let dir_fd = open_dir_readonly(tmpdir)?;
                let connect_path =
                    PathBuf::from(format!("/proc/self/fd/{}/{rel}", dir_fd.as_raw_fd()));
                return Ok(ResolvedSocket {
                    _dir_fd: Some(dir_fd),
                    connect_path,
                });
            }
        }
        let resolved = if target.is_absolute() {
            target
        } else {
            sock_entry
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(target)
        };
        return Ok(ResolvedSocket {
            _dir_fd: None,
            connect_path: resolved,
        });
    }

    Ok(ResolvedSocket {
        _dir_fd: None,
        connect_path: sock_entry,
    })
}

fn open_dir_readonly(dir: &Path) -> io::Result<OwnedFd> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "directory path contains NUL"))?;
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThreadSummary {
    pub id: String,
    pub status_type: String,
    pub active_flags: Vec<String>,
    pub cwd: Option<String>,
    pub name: Option<String>,
    pub model_provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    pub updated_at: Option<i64>,
}

impl ThreadSummary {
    pub fn is_active(&self) -> bool {
        self.status_type == "active"
    }

    fn from_thread_value(val: &Value) -> Result<Self> {
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DaemonError::Protocol("thread object missing string 'id'".to_owned()))?
            .to_owned();
        let status_obj = val.get("status");
        let status_type = status_obj
            .and_then(|s| s.get("type"))
            .and_then(Value::as_str)
            .ok_or_else(|| DaemonError::Protocol("thread object missing status.type".into()))?
            .to_owned();
        let active_flags = status_obj
            .and_then(|s| s.get("activeFlags"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let cwd = val
            .get("cwd")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let name = val
            .get("name")
            .or_else(|| val.get("threadName"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let model_provider = val
            .get("modelProvider")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let updated_at = val.get("updatedAt").and_then(Value::as_i64);
        Ok(Self {
            id,
            status_type,
            active_flags,
            cwd,
            name,
            model_provider,
            model: val["model"].as_str().map(ToOwned::to_owned),
            reasoning_effort: val["reasoningEffort"].as_str().map(ToOwned::to_owned),
            updated_at,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadListPage {
    pub threads: Vec<ThreadSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonVersionInfo {
    pub status: String,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub socket_path: Option<String>,
    #[serde(default)]
    pub cli_version: Option<String>,
    #[serde(default)]
    pub app_server_version: Option<String>,
}

fn remaining_budget(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "daemon request deadline elapsed"))
}

fn read_bounded_line(
    reader: &mut BufReader<UnixStream>,
    line: &mut String,
    remaining: usize,
    deadline: Instant,
) -> Result<usize> {
    let mut bytes = Vec::with_capacity(remaining.min(256));
    loop {
        if bytes.len() >= remaining {
            return Err(DaemonError::Handshake(
                "HTTP upgrade headers exceed limit".into(),
            ));
        }
        reader
            .get_ref()
            .set_read_timeout(Some(remaining_budget(deadline)?))?;
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(bytes.len());
        }
        let take = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1)
            .min(remaining - bytes.len());
        let done = available[..take].contains(&b'\n');
        bytes.extend_from_slice(&available[..take]);
        reader.consume(take);
        if done {
            break;
        }
    }
    *line = String::from_utf8(bytes)
        .map_err(|_| DaemonError::Handshake("HTTP header is not UTF-8".into()))?;
    Ok(line.len())
}

pub struct DaemonClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
    notifications: Vec<Value>,
    reported_home: Option<PathBuf>,
    poisoned: bool,
    timeout: Duration,
}

impl DaemonClient {
    /// Discover the daemon's control socket, perform WebSocket handshake, and complete
    /// the JSON-RPC `initialize` + `initialized` sequence.
    pub fn connect(
        codex_home: &Path,
        tmpdir: &Path,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> Result<Self> {
        let resolved = discover_control_socket(codex_home, tmpdir)?;
        Self::connect_socket_path(&resolved.connect_path, timeout, client_name, client_version)
    }

    /// Connect directly to a UDS path (also used by tests with local mock servers).
    pub fn connect_socket_path(
        sock_path: &Path,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> Result<Self> {
        let stream = UnixStream::connect(sock_path).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound
                || err.kind() == io::ErrorKind::ConnectionRefused
            {
                DaemonError::SocketNotFound(sock_path.to_path_buf())
            } else {
                DaemonError::Io(err)
            }
        })?;
        let writer = stream.try_clone()?;
        let reader = BufReader::new(stream);
        let mut client = Self {
            reader,
            writer,
            next_id: 1,
            notifications: Vec::new(),
            reported_home: None,
            poisoned: false,
            timeout: timeout.min(HANDSHAKE_TIMEOUT),
        };
        client.ws_handshake()?;
        client.initialize(client_name, client_version)?;
        client.timeout = timeout;
        Ok(client)
    }

    fn ws_handshake(&mut self) -> Result<()> {
        let deadline = self.deadline()?;
        let key_bytes = make_nonce_16();
        let ws_key = base64_encode(&key_bytes);
        let req = format!(
            "GET / HTTP/1.1\r\n\
             Host: localhost\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {ws_key}\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        self.write_all_before(req.as_bytes(), deadline)?;

        let mut total = 0usize;
        let mut status_line = String::new();
        let n = read_bounded_line(
            &mut self.reader,
            &mut status_line,
            MAX_HTTP_HEADER_BYTES,
            deadline,
        )?;
        if n == 0 {
            return Err(DaemonError::Handshake(
                "unexpected EOF during upgrade".to_owned(),
            ));
        }
        total += n;
        if !status_line.starts_with("HTTP/1.1 101") {
            return Err(DaemonError::Handshake(format!(
                "expected HTTP/1.1 101, got: {}",
                status_line.trim()
            )));
        }

        let mut accept_header: Option<String> = None;
        loop {
            let mut line = String::new();
            let n = read_bounded_line(
                &mut self.reader,
                &mut line,
                MAX_HTTP_HEADER_BYTES.saturating_sub(total),
                deadline,
            )?;
            if n == 0 {
                return Err(DaemonError::Handshake(
                    "truncated HTTP upgrade headers".to_owned(),
                ));
            }
            total += n;
            if total > MAX_HTTP_HEADER_BYTES {
                return Err(DaemonError::Handshake(
                    "HTTP upgrade headers exceed limit".to_owned(),
                ));
            }
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                if k.trim().eq_ignore_ascii_case("sec-websocket-accept") {
                    accept_header = Some(v.trim().to_owned());
                }
            }
        }

        let expected_accept = compute_ws_accept(&ws_key);
        match accept_header.as_deref() {
            Some(got) if got == expected_accept => Ok(()),
            Some(got) => Err(DaemonError::Handshake(format!(
                "Sec-WebSocket-Accept mismatch (expected {expected_accept}, got {got})"
            ))),
            None => Err(DaemonError::Handshake(
                "missing Sec-WebSocket-Accept header".to_owned(),
            )),
        }
    }

    fn initialize(&mut self, client_name: &str, client_version: &str) -> Result<()> {
        let result = self.call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "version": client_version
                }
            }),
        )?;
        self.reported_home = result
            .get("codexHome")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        self.notify("initialized", json!({}))?;
        Ok(())
    }

    /// The official initialize response is evidence from this connection,
    /// not a new profile preference or an inferred filesystem route.
    pub fn reported_home(&self) -> Option<&Path> {
        self.reported_home.as_deref()
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.ensure_usable()?;
        let deadline = self.deadline()?;
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
        .map_err(|err| DaemonError::Protocol(err.to_string()))?;
        let result = self.write_ws_frame(0x1, payload.as_bytes(), deadline);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn ensure_usable(&self) -> Result<()> {
        if self.poisoned {
            Err(DaemonError::Protocol(
                "daemon connection is unusable after a transport failure".into(),
            ))
        } else {
            Ok(())
        }
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.ensure_usable()?;
        // One request budget spans its write, unrelated events, fragments
        // and matching reply. Turn completion polling is a separate caller.
        let deadline = self.deadline()?;
        let id = self.next_id;
        self.next_id += 1;
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .map_err(|err| DaemonError::Protocol(err.to_string()))?;
        if let Err(err) = self.write_ws_frame(0x1, payload.as_bytes(), deadline) {
            self.poisoned = true;
            return Err(err);
        }

        loop {
            let text = match self.read_ws_text(deadline) {
                Ok(text) => text,
                Err(err) => {
                    self.poisoned = true;
                    return Err(err);
                }
            };
            let msg: Value = match serde_json::from_str(&text) {
                Ok(msg) => msg,
                Err(err) => {
                    self.poisoned = true;
                    return Err(DaemonError::Protocol(format!(
                        "invalid JSON-RPC frame: {err}"
                    )));
                }
            };
            if let Some(msg_id) = msg.get("id").and_then(Value::as_u64) {
                if msg_id == id {
                    if let Some(err) = msg.get("error") {
                        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                        let message = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown RPC error")
                            .to_owned();
                        return Err(DaemonError::Rpc { code, message });
                    }
                    return msg.get("result").cloned().ok_or_else(|| {
                        self.poisoned = true;
                        DaemonError::Protocol("JSON-RPC response missing result".into())
                    });
                }
            }
            if self.notifications.len() < 256 {
                self.notifications.push(msg);
            }
        }
    }

    pub fn drain_notifications(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.notifications)
    }

    pub fn loaded_threads(&mut self) -> Result<Vec<String>> {
        let mut all = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen_cursors = std::collections::HashSet::new();
        for page in 0..64 {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let res = self.call("thread/loaded/list", params)?;
            let arr = res.get("data").and_then(Value::as_array).ok_or_else(|| {
                DaemonError::Protocol("thread/loaded/list missing data array".into())
            })?;
            for item in arr {
                all.push(
                    item.as_str()
                        .ok_or_else(|| {
                            DaemonError::Protocol("loaded thread id is not a string".into())
                        })?
                        .to_owned(),
                );
            }
            cursor = res
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            if let Some(next) = cursor.as_ref() {
                if !seen_cursors.insert(next.clone()) {
                    return Err(DaemonError::Protocol(
                        "thread/loaded/list cursor repeated".into(),
                    ));
                }
                if page == 63 {
                    return Err(DaemonError::Protocol(
                        "thread/loaded/list exceeded 64-page safety limit".into(),
                    ));
                }
            } else {
                break;
            }
        }
        Ok(all)
    }

    pub fn read_thread_raw(&mut self, thread_id: &str, include_turns: bool) -> Result<Value> {
        self.call(
            "thread/read",
            json!({
                "threadId": thread_id,
                "includeTurns": include_turns
            }),
        )
    }

    pub fn read_thread(&mut self, thread_id: &str, include_turns: bool) -> Result<ThreadSummary> {
        let res = self.read_thread_raw(thread_id, include_turns)?;
        let thread = res.get("thread").unwrap_or(&res);
        ThreadSummary::from_thread_value(thread)
    }

    /// Dispatch one official thread/turn sequence. RPC errors in a mutating
    /// phase are not positive no-effect evidence. The callbacks are the
    /// caller's durable boundaries and must succeed before proceeding.
    pub fn dispatch_turn(
        &mut self,
        target: ThreadTarget<'_>,
        intent: TurnIntent<'_>,
        prompt: &str,
        mut record: impl FnMut(AssignedIdentity<'_>) -> std::result::Result<(), String>,
    ) -> std::result::Result<(String, String), DispatchFailure> {
        use DispatchFailure as Failure;
        intent.validate().map_err(Failure::Preflight)?;
        let existing = match target {
            ThreadTarget::New { .. } => None,
            ThreadTarget::Resume(id) | ThreadTarget::Loaded(id) => Some(id),
        };
        let mutated = !matches!(target, ThreadTarget::Loaded(_));
        let bound = match target {
            ThreadTarget::New { default_cwd } => self.call(
                "thread/start",
                TurnIntent {
                    cwd: intent.cwd.or(default_cwd),
                    ..intent
                }
                .thread_start(),
            ),
            ThreadTarget::Resume(id) => self.call("thread/resume", intent.thread_resume(id)),
            ThreadTarget::Loaded(id) => self.read_thread_raw(id, false),
        }
        .map_err(|e| {
            if mutated {
                Failure::ThreadUncertain(e.to_string())
            } else {
                Failure::Preflight(e.to_string())
            }
        })?;
        let thread_id = assigned_id(&bound["thread"]["id"])
            .filter(|id| {
                existing.is_none_or(|expected| expected == *id)
                    && bound
                        .get("threadId")
                        .is_none_or(|v| assigned_id(v) == Some(*id))
            })
            .ok_or_else(|| {
                if mutated {
                    Failure::ThreadUncertain("missing or mismatched thread identity".into())
                } else {
                    Failure::Preflight("codex_observation_thread_mismatch".into())
                }
            })?
            .to_owned();
        if !mutated {
            exact_thread(&bound, &thread_id).map_err(Failure::Preflight)?;
            // No mutation has happened, so failed read-only selection
            // validation can release the exact original claim.
            intent
                .validate_bound(self, &bound, false)
                .map_err(|e| Failure::Selection {
                    thread_id: thread_id.clone(),
                    thread_mutated: false,
                    detail: e.to_string(),
                })?;
        }
        record(AssignedIdentity::Thread(&thread_id)).map_err(|detail| Failure::ThreadRecord {
            thread_id: thread_id.clone(),
            detail,
        })?;
        if mutated {
            intent
                .validate_bound(self, &bound, existing.is_none())
                .map_err(|e| Failure::Selection {
                    thread_id: thread_id.clone(),
                    thread_mutated: true,
                    detail: e.to_string(),
                })?;
        }
        let response = self
            .call("turn/start", intent.turn_start(&thread_id, prompt))
            .map_err(|e| Failure::TurnUncertain {
                thread_id: thread_id.clone(),
                detail: e.to_string(),
            })?;
        let turn_id = assigned_id(&response["turn"]["id"])
            .filter(|id| {
                response
                    .get("turnId")
                    .is_none_or(|v| assigned_id(v) == Some(*id))
                    && response
                        .get("threadId")
                        .is_none_or(|v| assigned_id(v) == Some(thread_id.as_str()))
            })
            .ok_or_else(|| Failure::TurnUncertain {
                thread_id: thread_id.clone(),
                detail: "missing or mismatched turn identity".into(),
            })?
            .to_owned();
        record(AssignedIdentity::Turn {
            thread_id: &thread_id,
            turn_id: &turn_id,
        })
        .map_err(|detail| Failure::TurnRecord {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            detail,
        })?;
        Ok((thread_id, turn_id))
    }

    pub fn steer_exact(&mut self, thread_id: &str, turn_id: &str, prompt: &str) -> Result<()> {
        let response = self.call(
            "turn/steer",
            json!({
                "threadId":thread_id, "expectedTurnId":turn_id,
                "input":[{"type":"text","text":prompt}]
            }),
        )?;
        if assigned_id(&response["turnId"]) != Some(turn_id)
            || response
                .get("threadId")
                .is_some_and(|v| assigned_id(v) != Some(thread_id))
        {
            return Err(DaemonError::Protocol(
                "steer acknowledgement identity unconfirmed".into(),
            ));
        }
        Ok(())
    }

    pub fn interrupt_exact(&mut self, thread_id: &str, turn_id: &str) -> Result<()> {
        let response = self.call(
            "turn/interrupt",
            json!({"threadId":thread_id,"turnId":turn_id}),
        )?;
        if !response.is_object()
            || response
                .get("threadId")
                .is_some_and(|v| assigned_id(v) != Some(thread_id))
            || response
                .get("turnId")
                .is_some_and(|v| assigned_id(v) != Some(turn_id))
        {
            return Err(DaemonError::Protocol(
                "interrupt acknowledgement unconfirmed".into(),
            ));
        }
        Ok(())
    }

    pub fn list_threads(&mut self, limit: u32, cursor: Option<&str>) -> Result<ThreadListPage> {
        let mut params = json!({ "limit": limit });
        if let Some(c) = cursor {
            params["cursor"] = Value::String(c.to_owned());
        }
        let res = self.call("thread/list", params)?;
        let arr = res.get("data").and_then(Value::as_array).ok_or_else(|| {
            DaemonError::Protocol("thread/list response missing data array".into())
        })?;
        let mut threads = Vec::with_capacity(arr.len());
        for item in arr {
            threads.push(ThreadSummary::from_thread_value(item)?);
        }
        let next_cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Ok(ThreadListPage {
            threads,
            next_cursor,
        })
    }

    /// Inspect all currently loaded threads in the daemon and return those with an active turn.
    pub fn inspect_busy_threads(
        &mut self,
        exclude_thread: Option<&str>,
    ) -> Result<Vec<ThreadSummary>> {
        let ids = self.loaded_threads()?;
        let mut busy = Vec::new();
        for id in ids {
            if exclude_thread.is_some_and(|ex| ex == id) {
                continue;
            }
            let summary = self.read_thread(&id, false)?;
            if summary.is_active() {
                busy.push(summary);
            }
        }
        Ok(busy)
    }

    pub fn list_model_providers(&mut self) -> Result<Value> {
        self.call("modelProvider/list", json!({}))
    }

    pub fn close(&mut self) {
        let _ = self
            .deadline()
            .and_then(|deadline| self.write_ws_frame(0x8, &[], deadline));
    }

    fn deadline(&self) -> Result<Instant> {
        Instant::now()
            .checked_add(self.timeout)
            .ok_or_else(|| DaemonError::Protocol("daemon request timeout is too large".into()))
    }

    fn write_all_before(&mut self, mut bytes: &[u8], deadline: Instant) -> Result<()> {
        while !bytes.is_empty() {
            self.writer
                .set_write_timeout(Some(remaining_budget(deadline)?))?;
            match self.writer.write(bytes) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
                Ok(n) => bytes = &bytes[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn read_exact_before(&mut self, mut bytes: &mut [u8], deadline: Instant) -> Result<()> {
        while !bytes.is_empty() {
            self.reader
                .get_ref()
                .set_read_timeout(Some(remaining_budget(deadline)?))?;
            match self.reader.read(bytes) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
                Ok(n) => bytes = &mut bytes[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    fn write_ws_frame(&mut self, opcode: u8, payload: &[u8], deadline: Instant) -> Result<()> {
        if payload.len() > MAX_WS_FRAME_BYTES {
            return Err(DaemonError::Protocol(
                "outgoing WebSocket frame exceeds 16 MiB".to_owned(),
            ));
        }
        let mask = make_mask_4();
        let mut hdr = Vec::with_capacity(14);
        hdr.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            hdr.push(0x80 | (len as u8));
        } else if len <= 65535 {
            hdr.push(0x80 | 126);
            hdr.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            hdr.push(0x80 | 127);
            hdr.extend_from_slice(&(len as u64).to_be_bytes());
        }
        hdr.extend_from_slice(&mask);
        let mut masked = Vec::with_capacity(len);
        for (i, &b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i & 3]);
        }
        self.write_all_before(&hdr, deadline)?;
        self.write_all_before(&masked, deadline)?;
        Ok(())
    }

    fn read_ws_text(&mut self, deadline: Instant) -> Result<String> {
        let mut message = Vec::new();
        let mut in_continuation = false;
        loop {
            let mut hdr = [0u8; 2];
            self.read_exact_before(&mut hdr, deadline)?;
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7f) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.read_exact_before(&mut ext, deadline)?;
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.read_exact_before(&mut ext, deadline)?;
                len = u64::from_be_bytes(ext);
            }
            if len as usize > MAX_WS_FRAME_BYTES {
                return Err(DaemonError::Protocol(format!(
                    "incoming WebSocket frame exceeds limit ({len} bytes)"
                )));
            }
            let mask_key = if masked {
                let mut m = [0u8; 4];
                self.read_exact_before(&mut m, deadline)?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            self.read_exact_before(&mut payload, deadline)?;
            if let Some(m) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }

            match opcode {
                0x9 => {
                    // Ping -> reply Pong
                    self.write_ws_frame(0xA, &payload, deadline)?;
                }
                0xA => {
                    // Pong -> ignore
                }
                0x8 => {
                    return Err(DaemonError::Protocol(
                        "daemon closed WebSocket connection".to_owned(),
                    ));
                }
                0x1 => {
                    if in_continuation {
                        return Err(DaemonError::Protocol(
                            "unexpected text frame during continuation".to_owned(),
                        ));
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message).map_err(|err| {
                            DaemonError::Protocol(format!("non-UTF-8 text frame: {err}"))
                        });
                    }
                    in_continuation = true;
                }
                0x0 => {
                    if !in_continuation {
                        return Err(DaemonError::Protocol(
                            "unexpected continuation frame".to_owned(),
                        ));
                    }
                    if message.len() + payload.len() > MAX_WS_FRAME_BYTES {
                        return Err(DaemonError::Protocol(
                            "fragmented message exceeds 16 MiB".to_owned(),
                        ));
                    }
                    message.extend_from_slice(&payload);
                    if fin {
                        return String::from_utf8(message).map_err(|err| {
                            DaemonError::Protocol(format!("non-UTF-8 text frame: {err}"))
                        });
                    }
                }
                other => {
                    return Err(DaemonError::Protocol(format!(
                        "unsupported WebSocket opcode 0x{other:x}"
                    )));
                }
            }
        }
    }
}

/// Non-blocking check whether `$SHARED_HOME/thread-writer-locks/<thread_id>.lock` is actively locked via `flock`.
pub fn is_thread_writer_lock_held(shared_home: &Path, thread_id: &str) -> Result<bool> {
    if thread_id.is_empty()
        || thread_id.contains('/')
        || thread_id.contains('\0')
        || thread_id == "."
        || thread_id == ".."
    {
        return Err(DaemonError::Protocol(format!(
            "invalid thread id: {thread_id}"
        )));
    }
    let lock_path = shared_home
        .join("thread-writer-locks")
        .join(format!("{thread_id}.lock"));
    let file = match OpenOptions::new().read(true).open(&lock_path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(DaemonError::Io(err)),
    };
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        Ok(false)
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) || err.raw_os_error() == Some(libc::EAGAIN)
        {
            Ok(true)
        } else {
            Err(DaemonError::Io(err))
        }
    }
}

/// Poll until `<thread_id>.lock` is no longer held by a daemon writer, returning `true` if released.
pub fn wait_writer_lock_released(
    shared_home: &Path,
    thread_id: &str,
    timeout: Duration,
) -> Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        if !is_thread_writer_lock_held(shared_home, thread_id)? {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn configure_daemon_cli_env(cmd: &mut Command, codex_home: &Path, shared_home: Option<&Path>) {
    cmd.env("CODEX_HOME", codex_home);
    match shared_home {
        Some(shared) => {
            cmd.env("CODEX_SHARED_HOME", shared);
            cmd.env("CODEX_SQLITE_HOME", shared);
        }
        None => {
            cmd.env_remove("CODEX_SHARED_HOME");
            cmd.env_remove("CODEX_SQLITE_HOME");
        }
    }
}

/// Query official `codex app-server daemon version` JSON for a specific `$CODEX_HOME`.
pub fn daemon_version_via_cli(
    codex_bin: &Path,
    codex_home: &Path,
    shared_home: Option<&Path>,
) -> Result<DaemonVersionInfo> {
    let mut cmd = Command::new(codex_bin);
    cmd.args(["app-server", "daemon", "version"]);
    configure_daemon_cli_env(&mut cmd, codex_home, shared_home);
    let out = cmd.output()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .find(|l| l.trim_start().starts_with('{'))
        .unwrap_or(stdout.trim());
    if !out.status.success() && line.is_empty() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DaemonError::Cli(format!(
            "codex app-server daemon version exited {}: {}",
            out.status,
            stderr.trim()
        )));
    }
    serde_json::from_str(line).map_err(|err| {
        DaemonError::Cli(format!(
            "failed to parse daemon version JSON ({err}): {line}"
        ))
    })
}

/// Gracefully stop the managed daemon for a specific `$CODEX_HOME` via official upstream CLI.
pub fn daemon_stop_via_cli(
    codex_bin: &Path,
    codex_home: &Path,
    shared_home: Option<&Path>,
) -> Result<()> {
    let mut cmd = Command::new(codex_bin);
    cmd.args(["app-server", "daemon", "stop"]);
    configure_daemon_cli_env(&mut cmd, codex_home, shared_home);
    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DaemonError::Cli(format!(
            "codex app-server daemon stop exited {}: {}",
            out.status,
            stderr.trim()
        )));
    }
    Ok(())
}

fn make_nonce_16() -> [u8; 16] {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    let c = NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    buf[..8].copy_from_slice(&(nanos ^ (pid << 16)).to_le_bytes());
    buf[8..].copy_from_slice(&c.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_le_bytes());
    buf
}

fn make_mask_4() -> [u8; 4] {
    let n = make_nonce_16();
    [n[0], n[1], n[2], n[3]]
}

fn compute_ws_accept(ws_key: &str) -> String {
    let mut input = Vec::with_capacity(ws_key.len() + WS_GUID.len());
    input.extend_from_slice(ws_key.as_bytes());
    input.extend_from_slice(WS_GUID);
    base64_encode(&sha1(&input))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn pinned_route_and_nonsecret_auth_are_exact() {
        let root = temp_dir("dr");
        let home = root.join("home");
        let tmp = root.join("tmp");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&tmp).unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        let route = CodexRoute::home(&alias, &tmp).unwrap();
        assert_eq!(route, CodexRoute::home(&home, &tmp).unwrap());
        assert_eq!(serde_json::to_value(&route).unwrap()["kind"], "home");
        let socket = CodexRoute::socket(&alias).unwrap();
        assert_ne!(socket, route);
        assert_eq!(serde_json::to_value(&socket).unwrap()["path"], json!(alias));
        let replacement = root.join("replacement");
        fs::rename(&home, &replacement).unwrap();
        std::os::unix::fs::symlink(&replacement, &home).unwrap();
        assert!(matches!(
            route.connect(Duration::from_millis(1), "fixture", "1"),
            Err(CodexConnectError::Route("codex_home_route_changed"))
        ));
        assert!(CodexRoute::socket(Path::new("relative")).is_err());
        assert!(
            CodexAuthEvidence::from_response(&json!({"requiresOpenaiAuth":true,
            "account":{"type":"chatgpt"}}))
            .is_err()
        );
        for kind in ["apiKey", "amazonBedrock", "gcp"] {
            let evidence = CodexAuthEvidence::from_response(&json!({"requiresOpenaiAuth":true,
                "account":{"type":kind}}))
            .unwrap();
            assert_eq!(evidence.account_type.as_deref(), Some(kind));
            assert!(evidence.user_id.is_none());
        }
        let noauth =
            CodexAuthEvidence::from_response(&json!({"requiresOpenaiAuth":false,"account":null}))
                .unwrap();
        assert!(noauth.account_type.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exact_observation_never_uses_newer_or_partial_turn_as_original() {
        let mut raw = json!({"thread":{"id":"t","status":{"type":"active"},
            "turns":[{"id":"original","status":"completed","items":[],"itemsView":"notLoaded"},
            {"id":"new","status":"inProgress","items":[],"itemsView":"full"}]}});
        let thread = exact_thread(&raw, "t").unwrap();
        assert_eq!(
            exact_turn(thread, "original").unwrap()["status"],
            "completed"
        );
        assert!(checked_turn_items(exact_turn(thread, "original").unwrap()).is_none());
        assert!(exact_turn(thread, "absent").is_err());
        assert_eq!(active_turn(thread, None).unwrap().as_deref(), Some("new"));
        assert!(active_turn(thread, Some("original")).is_err());
        assert!(exact_thread(&raw, "wrong").is_err());
        raw["thread"]["status"]["type"] = json!("notLoaded");
        assert!(exact_thread(&raw, "t").is_err());
        raw["thread"]["status"]["type"] = json!("active");
        let duplicate = raw["thread"]["turns"][1].clone();
        raw["thread"]["turns"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        assert!(active_turn(exact_thread(&raw, "t").unwrap(), None).is_err());
    }

    #[test]
    fn signed_out_source_evidence_does_not_authorize_execution() {
        let raw = json!({"requiresOpenaiAuth":true,"account":null});
        let observed = CodexAuthEvidence::from_response(&raw).unwrap();
        assert!(observed.requires_openai_auth);
        assert_eq!(observed.account_type, None);
        assert_eq!(observed.user_id, None);
        assert_eq!(
            observed.require_authenticated().unwrap_err(),
            "codex_authentication_required"
        );
        let serialized = serde_json::to_value(&observed).unwrap();
        assert_eq!(serialized["requires_openai_auth"], true);
        assert!(serialized["account_type"].is_null());
        assert_eq!(
            serde_json::from_value::<CodexAuthEvidence>(serialized).unwrap(),
            observed
        );
        for raw in [
            json!({"requiresOpenaiAuth":true}),
            json!({"requiresOpenaiAuth":true,"account":null,"userId":"other"}),
            json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt"}}),
        ] {
            assert!(CodexAuthEvidence::from_response(&raw).is_err());
        }
        let signed_in = CodexAuthEvidence::from_response(&json!({
            "requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":"owner"
        }))
        .unwrap();
        assert_ne!(observed, signed_in);
        assert!(signed_in.require_authenticated().is_ok());
    }

    #[test]
    fn stored_metadata_accepts_not_loaded_without_relaxing_effect_observation() {
        let raw = json!({"thread":{"id":"saved", "status":{"type":"notLoaded"},
            "path":"/owner/sessions/rollout.jsonl", "modelProvider":"chatgpt_desktop"}});
        let metadata = ThreadMetadata::from_response(&raw, "saved").unwrap();
        assert_eq!(
            metadata.path,
            PathBuf::from("/owner/sessions/rollout.jsonl")
        );
        assert_eq!(metadata.model_provider, "chatgpt_desktop");
        assert!(exact_thread(&raw, "saved").is_err());
        assert!(ThreadMetadata::from_response(&raw, "different").is_err());
        for (field, value) in [
            ("path", Value::Null),
            ("path", json!("relative.jsonl")),
            ("path", json!("/owner/../elsewhere.jsonl")),
            ("modelProvider", json!("")),
            ("status", json!({"type":"future"})),
        ] {
            let mut bad = raw.clone();
            bad["thread"][field] = value;
            assert!(ThreadMetadata::from_response(&bad, "saved").is_err());
        }
        let mut active = raw.clone();
        active["thread"]["status"]["type"] = json!("active");
        assert!(exact_thread(&active, "saved").is_ok());
    }

    #[test]
    fn checked_output_never_discards_malformed_recognized_assistant_items() {
        for bad in [
            json!({"type":"agentMessage"}),
            json!({"type":"agentMessage","text":null}),
            json!({"type":"agentMessage","text":3}),
            json!({"type":"agentMessage","content":[{"text":"not official text"}]}),
            json!({"type":"assistantMessage","content":[{"type":"text"}]}),
            json!({"type":"message","role":"assistant","text":false}),
            json!({"type":"message","role":4,"text":"malformed role"}),
            json!({"type":"assistantMessage","role":"tool","text":"contradictory role"}),
            json!({"type":"assistantMessage","content":[{"type":null,"text":"malformed part"}]}),
            json!(null),
        ] {
            assert!(checked_turn_items(
                &json!({"items":[{"type":"agentMessage","text":"partial"},bad]})
            )
            .is_none());
        }
        for items in [
            json!([]),
            json!([{"type":"reasoning","text":"private"},{"type":"userMessage","content":[{"text":"user"}]},{"type":"commandExecution","text":"tool"}]),
            json!([{"type":"agentMessage","text":""},{"type":"assistantMessage","content":[{"type":"output_text","text":"visible"},{"type":"reasoning","text":"private"}]}]),
        ] {
            assert!(checked_turn_items(&json!({"items":items})).is_some());
        }
        assert_eq!(
            extract_item_text(
                &json!({"content":[{"type":"output_text","text":"visible"},{"type":"reasoning","text":"private"}]}),
                |_| true,
                |_| true
            ),
            Some("visible".into())
        );
        assert!(!is_assistant_item(
            &json!({"type":"message","role":"user","text":"user"})
        ));
        assert!(!is_assistant_item(
            &json!({"type":"reasoning","text":"private"})
        ));
        assert!(checked_turn_items(&json!({"itemsView":"summary","items":[]})).is_none());
    }

    #[test]
    fn bound_selection_distinguishes_omission_nullable_model_and_explicit_null_effort() {
        assert_eq!(
            bound_selection_field(&json!({"model":"m","thread":{"model":null}}), "model").unwrap(),
            Some("m")
        );
        assert_eq!(
            bound_selection_field(
                &json!({"thread":{"reasoningEffort":"high"}}),
                "reasoningEffort"
            )
            .unwrap(),
            Some("high")
        );
        assert_eq!(
            bound_selection_field(
                &json!({"reasoningEffort":null,"thread":{"reasoningEffort":null}}),
                "reasoningEffort"
            )
            .unwrap(),
            None
        );
        assert!(bound_selection_field(
            &json!({"reasoningEffort":null,"thread":{"reasoningEffort":"high"}}),
            "reasoningEffort"
        )
        .is_err());
        assert!(bound_selection_field(
            &json!({"modelProvider":"p","thread":{"modelProvider":null}}),
            "modelProvider"
        )
        .is_err());
    }

    #[test]
    fn item_text_preserves_caller_fallback_and_part_policies() {
        let item = json!({"text":"","content":[{"text":""},{"text":"first"},{"text":17},{"text":" "},{"text":"last"},{"text":""}]});
        assert_eq!(
            extract_item_text(&item, |_| true, |t| !t.is_empty()),
            Some(String::new())
        );
        assert_eq!(
            extract_item_text(&item, |t| !t.trim().is_empty(), |_| true),
            Some("\nfirst\n \nlast\n".into())
        );
        let content = json!({"text":null,"content":item["content"]});
        assert_eq!(
            extract_item_text(&content, |_| true, |t| !t.is_empty()),
            Some("first\n \nlast".into())
        );
        let direct = json!({"text":"  direct  ","content":[{"text":"ignored"}]});
        assert_eq!(
            extract_item_text(&direct, |t| !t.trim().is_empty(), |_| true),
            Some("  direct  ".into())
        );
        assert_eq!(extract_item_text(&json!({}), |_| true, |_| true), None);
    }

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn server_read_ws_text(reader: &mut BufReader<UnixStream>) -> (u8, Vec<u8>) {
        let mut hdr = [0u8; 2];
        reader.read_exact(&mut hdr).unwrap();
        let opcode = hdr[0] & 0x0f;
        let masked = (hdr[1] & 0x80) != 0;
        let mut len = (hdr[1] & 0x7f) as usize;
        if len == 126 {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext).unwrap();
            len = u16::from_be_bytes(ext) as usize;
        }
        let mask = if masked {
            let mut m = [0u8; 4];
            reader.read_exact(&mut m).unwrap();
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; len];
        reader.read_exact(&mut payload).unwrap();
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i & 3];
            }
        }
        (opcode, payload)
    }

    fn server_write_ws(writer: &mut UnixStream, fin: bool, opcode: u8, payload: &[u8]) {
        let mut hdr = Vec::new();
        hdr.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0f));
        if payload.len() < 126 {
            hdr.push(payload.len() as u8);
        } else {
            hdr.push(126);
            hdr.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        writer.write_all(&hdr).unwrap();
        writer.write_all(payload).unwrap();
        writer.flush().unwrap();
    }

    #[test]
    fn rfc6455_accept_vector_matches() {
        assert_eq!(
            compute_ws_accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn mock_ws_daemon_rpc_notifications_ping_fragmentation_and_busy_detection() {
        let root = temp_dir("dw");
        let tmp_sub = root.join("tmp");
        let home = root.join("home");
        fs::create_dir_all(tmp_sub.join("10593")).unwrap();
        fs::create_dir_all(home.join("app-server-control")).unwrap();
        let real_sock = tmp_sub.join("10593/mock.sock");
        let listener = UnixListener::bind(&real_sock).unwrap();

        // Simulate Termux FD 35 symlink
        std::os::unix::fs::symlink(
            "/proc/self/fd/35/10593/mock.sock",
            home.join("app-server-control/app-server-control.sock"),
        )
        .unwrap();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut key = String::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                        key = v.trim().to_owned();
                    }
                }
            }
            let accept = compute_ws_accept(&key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            writer.write_all(resp.as_bytes()).unwrap();
            writer.flush().unwrap();

            loop {
                let (op, data) = server_read_ws_text(&mut reader);
                if op == 0x8 {
                    break;
                }
                if op == 0xA {
                    continue;
                }
                let msg: Value = serde_json::from_slice(&data).unwrap();
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);
                match method {
                    "initialize" => {
                        let out =
                            json!({"id": id, "result": {"userAgent": "mock/0.172.0", "codexHome": "/fixture/reported-home"}}).to_string();
                        server_write_ws(&mut writer, true, 0x1, out.as_bytes());
                    }
                    "initialized" => {}
                    "thread/loaded/list" => {
                        // Send ping + unsolicited notification + fragmented response!
                        server_write_ws(&mut writer, true, 0x9, b"hi");
                        let notif = json!({"method": "remoteControl/status/changed", "params": {}})
                            .to_string();
                        server_write_ws(&mut writer, true, 0x1, notif.as_bytes());
                        let out = json!({"id": id, "result": {"data": ["t-idle", "t-busy"], "nextCursor": null}}).to_string();
                        let mid = out.len() / 2;
                        server_write_ws(&mut writer, false, 0x1, &out.as_bytes()[..mid]);
                        server_write_ws(&mut writer, true, 0x0, &out.as_bytes()[mid..]);
                    }
                    "thread/read" => {
                        let tid = msg["params"]["threadId"].as_str().unwrap();
                        let st = if tid == "t-busy" { "active" } else { "idle" };
                        let out = json!({
                            "id": id,
                            "result": {
                                "thread": {
                                    "id": tid,
                                    "status": {"type": st, "activeFlags": []},
                                    "cwd": "/tmp/work",
                                    "modelProvider": "openai"
                                }
                            }
                        })
                        .to_string();
                        server_write_ws(&mut writer, true, 0x1, out.as_bytes());
                    }
                    _ => {
                        let out =
                            json!({"id": id, "error": {"code": -32601, "message": "not found"}})
                                .to_string();
                        server_write_ws(&mut writer, true, 0x1, out.as_bytes());
                    }
                }
            }
        });

        let mut client =
            DaemonClient::connect(&home, &tmp_sub, Duration::from_secs(3), "test", "0.1").unwrap();
        assert_eq!(
            client.reported_home(),
            Some(Path::new("/fixture/reported-home"))
        );
        let busy = client.inspect_busy_threads(None).unwrap();
        assert_eq!(busy.len(), 1);
        assert_eq!(busy[0].id, "t-busy");
        assert!(busy[0].is_active());
        assert_eq!(client.drain_notifications().len(), 1);

        let err = client.call("unknown/method", json!({})).unwrap_err();
        assert!(matches!(err, DaemonError::Rpc { code: -32601, .. }));

        client.close();
        server.join().unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writer_lock_probe_detects_held_and_released_flock() {
        let root = temp_dir("codex-dc-lock");
        let lock_dir = root.join("thread-writer-locks");
        fs::create_dir_all(&lock_dir).unwrap();
        let tid = "01999999-0000-7000-8000-000000000001";
        assert!(!is_thread_writer_lock_held(&root, tid).unwrap());

        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_dir.join(format!("{tid}.lock")))
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        // Same process holds an open flock on another FD -> distinct FD probe sees EWOULDBLOCK!
        assert!(is_thread_writer_lock_held(&root, tid).unwrap());
        drop(lock_file);
        assert!(!is_thread_writer_lock_held(&root, tid).unwrap());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn transport_write_failure_poisons_client_and_prevents_reuse() {
        let (client_stream, server_stream) = UnixStream::pair().unwrap();
        server_stream.shutdown(std::net::Shutdown::Both).unwrap();
        let writer = client_stream.try_clone().unwrap();
        let mut client = DaemonClient {
            reader: BufReader::new(client_stream),
            writer,
            next_id: 1,
            notifications: Vec::new(),
            reported_home: None,
            poisoned: false,
            timeout: Duration::from_secs(1),
        };
        assert!(client.call("mutating/request", json!({})).is_err());
        assert!(client.poisoned);
        let second = client.call("mutating/request", json!({})).unwrap_err();
        assert!(matches!(second, DaemonError::Protocol(message) if message.contains("unusable")));
    }

    fn client_pair(timeout: Duration) -> (DaemonClient, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        stream.set_read_timeout(Some(timeout)).unwrap();
        stream.set_write_timeout(Some(timeout)).unwrap();
        let writer = stream.try_clone().unwrap();
        (
            DaemonClient {
                reader: BufReader::new(stream),
                writer,
                next_id: 1,
                notifications: Vec::new(),
                reported_home: None,
                poisoned: false,
                timeout,
            },
            peer,
        )
    }

    #[test]
    fn rpc_budget_is_not_renewed_by_notifications_pings_or_partial_payload() {
        for mode in ["notification", "ping", "partial"] {
            let (mut client, mut peer) = client_pair(Duration::from_millis(150));
            let server = thread::spawn(move || {
                let mut requests = BufReader::new(peer.try_clone().unwrap());
                let (_, request) = server_read_ws_text(&mut requests);
                assert_eq!(
                    serde_json::from_slice::<Value>(&request).unwrap()["method"],
                    "original/mutation"
                );
                let frame = match mode {
                    "notification" => {
                        let body = br#"{"method":"activity","params":{}}"#;
                        let mut frame = vec![0x81, body.len() as u8];
                        frame.extend_from_slice(body);
                        frame
                    }
                    "ping" => vec![0x89, 1, b'p'],
                    "partial" => {
                        peer.write_all(&[0x81, 100]).unwrap();
                        vec![b' ']
                    }
                    _ => unreachable!(),
                };
                let until = Instant::now() + Duration::from_millis(750);
                while Instant::now() < until {
                    if peer.write_all(&frame).is_err() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(15));
                }
            });
            let started = Instant::now();
            let result = client.call("original/mutation", json!({}));
            let elapsed = started.elapsed();
            assert!(result.is_err());
            assert!(client.poisoned);
            assert!(elapsed >= Duration::from_millis(100));
            assert!(
                elapsed < Duration::from_millis(500),
                "{mode} renewed the call budget: {elapsed:?}"
            );
            assert!(
                matches!(client.call("original/mutation", json!({})), Err(DaemonError::Protocol(message)) if message.contains("unusable"))
            );
            drop(client);
            server.join().unwrap();
        }
    }

    #[test]
    fn bounded_rpc_preserves_successful_interleaved_notifications_and_fragments() {
        let (mut client, mut peer) = client_pair(Duration::from_secs(2));
        let server = thread::spawn(move || {
            let mut requests = BufReader::new(peer.try_clone().unwrap());
            let (_, request) = server_read_ws_text(&mut requests);
            let id = serde_json::from_slice::<Value>(&request).unwrap()["id"].clone();
            server_write_ws(&mut peer, true, 0x9, b"ping");
            server_write_ws(&mut peer, true, 0x1, br#"{"method":"activity"}"#);
            let response = json!({"id":id,"result":{"original":"settled"}}).to_string();
            let mid = response.len() / 2;
            server_write_ws(&mut peer, false, 0x1, &response.as_bytes()[..mid]);
            server_write_ws(&mut peer, true, 0x0, &response.as_bytes()[mid..]);
            assert_eq!(server_read_ws_text(&mut requests), (0xA, b"ping".to_vec()));
        });
        assert_eq!(
            client.call("original/read", json!({})).unwrap(),
            json!({"original":"settled"})
        );
        assert!(!client.poisoned);
        assert_eq!(
            client.drain_notifications(),
            vec![json!({"method":"activity"})]
        );
        drop(client);
        server.join().unwrap();
    }

    #[test]
    fn thread_summary_rejects_missing_or_unknown_status_shape() {
        assert!(ThreadSummary::from_thread_value(&json!({"id":"t"})).is_err());
        assert!(ThreadSummary::from_thread_value(&json!({"id":"t","status":{"type":7}})).is_err());
        assert!(
            ThreadSummary::from_thread_value(&json!({"id":"t","status":{"type":"idle"}})).is_ok()
        );
    }
}
