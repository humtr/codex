//! Lightweight persistent Responses session store (`response_threads.json`),
//! per-session single-flight leasing, project name cache, and active MCP
//! connector cache.

use crate::config::random_hex;
use crate::driver::DriverBackend;
use crate::error::{ProviderError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

pub const MAX_RESPONSE_THREADS: usize = 256;
pub const THREAD_SCHEMA_VERSION: u32 = 4;
const CONNECTOR_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadBinding {
    pub response_id: String,
    #[serde(default)]
    pub remote_head: Option<String>,
    #[serde(default)]
    pub request_input_len: usize,
    #[serde(default)]
    pub request_input_sha256: [u8; 32],
    #[serde(default)]
    pub output_unavailable: bool,
}

// One typed native wire pair shared by preparation and settlement.
fn native_token(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        .map(str::to_owned)
}
fn nullable_native_token(v: Option<&Value>) -> Option<Option<String>> {
    match v? {
        Value::Null => Some(None),
        value => Some(Some(native_token(value)?)),
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeWireSelection {
    pub account_id: String,
    #[serde(default)]
    pub user_id: Option<String>,
    pub project_id: Option<String>,
    pub catalog_scope: String,
    pub model: String,
    pub thinking_effort: Option<String>,
}
impl NativeWireSelection {
    fn from_value(selection: &Value) -> Option<Self> {
        if selection["scope"] != "wire_only" || selection["picker_verified"] != false {
            return None;
        }
        let project_id = nullable_native_token(selection.get("project_id"))?;
        let catalog_scope = native_token(&selection["catalog_scope"])?;
        if catalog_scope
            != if project_id.is_some() {
                "gizmo"
            } else {
                "chat"
            }
        {
            return None;
        }
        let model = native_token(&selection["model"])?;
        if model.len() > 128
            || model == crate::catalog::FOLLOW_LATEST
            || model.starts_with("chatgpt-native:")
            || model == "chatgpt-no-effort"
        {
            return None;
        }
        let thinking_effort = nullable_native_token(selection.get("thinking_effort"))?;
        if thinking_effort.as_ref().is_some_and(|s| s.len() > 128) {
            return None;
        }
        Some(Self {
            account_id: native_token(&selection["account_id"])?,
            user_id: nullable_native_token(selection.get("user_id").or(Some(&Value::Null)))?,
            project_id,
            catalog_scope,
            model,
            thinking_effort,
        })
    }
    pub fn value(&self) -> Value {
        json!({"scope":"wire_only","picker_verified":false,"account_id":self.account_id,"user_id":self.user_id,
            "project_id":self.project_id,"catalog_scope":self.catalog_scope,
            "model":self.model,"thinking_effort":self.thinking_effort})
    }
}

// Canonical conversation-scoped wire evidence, independent of Codex's
// input-prefix mapping. A receipt is not an observation of the picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeTurnReceipt {
    #[serde(default)]
    pub outcome: NativeOutcome,
    pub lane_id: String,
    pub chat_id: String,
    pub remote_head: String,
    pub message_id: Option<String>,
    #[serde(flatten)]
    pub selection: NativeWireSelection,
    #[serde(default)]
    pub conflicted: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeOutcome {
    #[default]
    Settled,
    Failed,
    Stopped,
}
impl NativeTurnReceipt {
    pub fn from_value(receipt: &Value) -> Option<Self> {
        if receipt["generating"] != false || receipt["conflicted"] == true {
            return None;
        }
        let outcome = match receipt["state"].as_str()? {
            "settled" if receipt["selection_settled"] == true => NativeOutcome::Settled,
            "error"
                if receipt["selection_settled"] == false
                    && receipt["terminal_turn"] == true
                    && receipt["error"] == "remote_stream_failed" =>
            {
                NativeOutcome::Failed
            }
            "stopped"
                if receipt["selection_settled"] == false && receipt["terminal_turn"] == true =>
            {
                NativeOutcome::Stopped
            }
            _ => return None,
        };
        Some(Self {
            outcome,
            lane_id: native_token(&receipt["lane_id"])?,
            chat_id: native_token(&receipt["chat_id"])?,
            remote_head: native_token(&receipt["remote_head"])?,
            message_id: nullable_native_token(receipt.get("message_id"))?,
            selection: NativeWireSelection::from_value(&receipt["selection"])?,
            conflicted: false,
        })
    }
    pub fn value(&self) -> Value {
        let state = match self.outcome {
            NativeOutcome::Settled => "settled",
            NativeOutcome::Failed => "error",
            NativeOutcome::Stopped => "stopped",
        };
        let mut value = json!({"state":state,"generating":false,
            "selection_settled":self.outcome==NativeOutcome::Settled&&!self.conflicted,
            "conflicted":self.conflicted,
            "lane_id":self.lane_id,"chat_id":self.chat_id,"remote_head":self.remote_head,
            "message_id":self.message_id,"selection":self.selection.value()});
        if self.outcome != NativeOutcome::Settled {
            value["terminal_turn"] = json!(true);
            if self.outcome == NativeOutcome::Failed {
                value["error"] = json!("remote_stream_failed");
            }
        }
        value
    }
    /// Historical execution evidence, not current chat readiness. Public
    /// output is retrieved separately; do not store another transcript.
    pub fn observation(&self) -> Value {
        let mut value = self.value();
        if self.conflicted {
            return json!({"state":"error","error":"durable_lane_identity_unconfirmed",
                "lane_id":self.lane_id,"chat_id":self.chat_id,"generating":false});
        }
        value["native_disposition_durable"] = json!(true);
        value["selection_durable"] = json!(self.outcome == NativeOutcome::Settled);
        value["historical_disposition"] = json!(true);
        if self.outcome == NativeOutcome::Settled {
            value["output_unavailable"] = json!(true);
        }
        value
    }

    fn same_head(&self, other: &Self) -> bool {
        self.selection.account_id == other.selection.account_id
            && self.selection.user_id == other.selection.user_id
            && self.chat_id == other.chat_id
            && self.selection.project_id == other.selection.project_id
            && self.remote_head == other.remote_head
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeInputIdentity {
    id: String,
    role: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativePrepared {
    pub parent_id: String,
    pub inputs: Vec<NativeInputIdentity>,
    pub selection: NativeWireSelection,
}
impl NativePrepared {
    pub fn from_value(value: &Value) -> Option<Self> {
        let inputs = value["inputs"].as_array()?;
        if inputs.is_empty() || inputs.len() > 64 {
            return None;
        }
        let mut seen = HashSet::new();
        let mut identities = Vec::with_capacity(inputs.len());
        for input in inputs {
            let id = native_token(&input["id"])?;
            if !seen.insert(id.clone()) {
                return None;
            }
            let role = input["role"]
                .as_str()
                .filter(|r| matches!(*r, "user" | "developer"))?
                .to_owned();
            identities.push(NativeInputIdentity { id, role });
        }
        if !identities.iter().any(|i| i.role == "user") {
            return None;
        }
        let parent_id = native_token(&value["parent_id"])?;
        if seen.contains(&parent_id) {
            return None;
        }
        Some(Self {
            parent_id,
            inputs: identities,
            selection: NativeWireSelection::from_value(&value["selection"])?,
        })
    }
    pub fn value(&self) -> Value {
        json!({"parent_id":self.parent_id,"inputs":self.inputs,
            "selection":self.selection.value()})
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeResponseInput {
    pub len: usize,
    pub digest: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadEntry {
    pub chat_id: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub input_len: usize,
    #[serde(default)]
    pub prefix_sha256: [u8; 32],
    #[serde(default)]
    pub native: Option<ThreadBinding>,
}

// Recovery metadata for the original effect, not a second selection
// resolver or a persisted prompt. The CDP route owns live event delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeAdmission {
    pub lane_id: String,
    pub nonce: String,
    pub chat_id: Option<String>,
    pub source_chat: Option<String>,
    #[serde(default)]
    pub expected_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_user_id: Option<String>,
    #[serde(default)]
    pub expected_project_id: Option<String>,
    #[serde(default)]
    pub strict_project: bool,
    pub response_key: Option<String>,
    #[serde(default)]
    pub response_input: Option<NativeResponseInput>,
    pub temporary: bool,
    #[serde(default)]
    pub prepared: Option<NativePrepared>,
    #[serde(default)]
    pub stop_confirmed: bool,
}
impl NativeAdmission {
    fn valid(&self) -> bool {
        let id = |s: &str| {
            !s.is_empty()
                && s.len() <= 256
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        };
        id(&self.lane_id)
            && self.nonce.len() == 32
            && self.nonce.bytes().all(|b| b.is_ascii_hexdigit())
            && self.chat_id.as_deref().is_none_or(id)
            && self.source_chat.as_deref().is_none_or(id)
            && self.expected_account_id.as_deref().is_none_or(id)
            && self.expected_user_id.as_deref().is_none_or(id)
            && (self.expected_user_id.is_none()
                || (self.strict_project && self.expected_account_id.is_some()))
            && self.expected_project_id.as_deref().is_none_or(id)
            && self.response_key.as_ref().is_none_or(|key| {
                !key.is_empty() && key.len() <= 521 && !key.chars().any(char::is_control)
            })
            && self.response_key.is_some() == self.response_input.is_some()
            && !(self.temporary && self.response_key.is_some())
            && self.prepared.as_ref().is_none_or(|p| {
                NativePrepared::from_value(&p.value()).as_ref() == Some(p)
                    && self.accepts_selection(&p.selection)
            })
    }
    pub fn accepts_selection(&self, selection: &NativeWireSelection) -> bool {
        ((!self.strict_project && self.expected_project_id.is_none())
            || self.expected_project_id == selection.project_id)
            && self
                .expected_account_id
                .as_ref()
                .is_none_or(|a| a == &selection.account_id)
            && self
                .expected_user_id
                .as_ref()
                .is_none_or(|u| selection.user_id.as_ref() == Some(u))
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.lane_id == other.lane_id
            || self
                .response_key
                .as_ref()
                .is_some_and(|k| other.response_key.as_ref() == Some(k))
            || [self.chat_id.as_ref(), self.source_chat.as_ref()]
                .into_iter()
                .flatten()
                .any(|c| other.chat_id.as_ref() == Some(c) || other.source_chat.as_ref() == Some(c))
    }
}
/// Positive proof that this exact admitted attempt never reached the
/// model effect. Unlike NativeTurnReceipt it has no selection/head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRejection {
    pub lane_id: String,
    nonce: String,
    chat_id: Option<String>,
    expected_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_user_id: Option<String>,
    project_id: Option<String>,
    strict_project: bool,
    stopped: bool,
    error: String,
    retry_after: Option<String>,
}

impl NativeRejection {
    pub fn from_value(admission: &NativeAdmission, value: &Value) -> Option<Self> {
        if value["pre_dispatch"] != true
            || value["generating"] == true
            || value["terminal_turn"] == true
            || value["native_disposition_durable"] == true
            || !matches!(value["state"].as_str(), Some("error" | "stopped"))
            || value
                .get("lane_id")
                .is_some_and(|id| !id.is_null() && id != &json!(admission.lane_id))
            || value
                .get("chat_id")
                .is_some_and(|id| !id.is_null() && id != &json!(admission.chat_id))
            || value.get("selection").is_some_and(|s| !s.is_null())
        {
            return None;
        }
        let stopped = value["state"] == "stopped";
        let error = if stopped {
            "native_stopped_before_dispatch".to_owned()
        } else {
            native_token(&value["error"])?
        };
        let retry_after = value["retry_after"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| value["retry_after"].as_u64().map(|n| n.to_string()));
        let rejection = Self {
            lane_id: admission.lane_id.clone(),
            nonce: admission.nonce.clone(),
            chat_id: admission.chat_id.clone(),
            expected_account_id: admission.expected_account_id.clone(),
            expected_user_id: admission.expected_user_id.clone(),
            project_id: admission.expected_project_id.clone(),
            strict_project: admission.strict_project,
            stopped,
            error,
            retry_after,
        };
        rejection.valid().then_some(rejection)
    }

    fn valid(&self) -> bool {
        let token = |s: &str| native_token(&json!(s)).is_some();
        token(&self.lane_id)
            && self.nonce.len() == 32
            && self.nonce.bytes().all(|b| b.is_ascii_hexdigit())
            && self.chat_id.as_deref().is_none_or(token)
            && self.expected_account_id.as_deref().is_none_or(token)
            && self.expected_user_id.as_deref().is_none_or(token)
            && (self.expected_user_id.is_none()
                || (self.strict_project && self.expected_account_id.is_some()))
            && self.project_id.as_deref().is_none_or(token)
            && token(&self.error)
            && (!self.stopped || self.error == "native_stopped_before_dispatch")
            && self
                .retry_after
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
    }

    fn matches_admission(&self, a: &NativeAdmission) -> bool {
        self.lane_id == a.lane_id
            && self.nonce == a.nonce
            && self.chat_id == a.chat_id
            && self.expected_account_id == a.expected_account_id
            && self.expected_user_id == a.expected_user_id
            && self.project_id == a.expected_project_id
            && self.strict_project == a.strict_project
    }

    pub fn value(&self) -> Value {
        let mut result = json!({"state":if self.stopped{"stopped"}else{"error"},"error":self.error,
            "lane_id":self.lane_id,"chat_id":self.chat_id,"expected_account_id":self.expected_account_id,
            "project_id":self.project_id,"strict_project":self.strict_project,
            "pre_dispatch":true,"generating":false,"native_pre_dispatch_durable":true});
        if let Some(user) = &self.expected_user_id {
            result["expected_user_id"] = json!(user);
        }
        if let Some(retry) = &self.retry_after {
            result["retry_after"] = json!(retry);
        }
        result
    }

    pub fn matches_destination(&self, chat: Option<&str>) -> bool {
        chat.is_none_or(|id| self.chat_id.as_deref() == Some(id))
    }
}

#[derive(Default)]
pub struct NativeLaneEvidence {
    pub rejection: Option<NativeRejection>,
    pub receipt: Option<NativeTurnReceipt>,
    pub admission: Option<NativeAdmission>,
}

/// Durable transport admission and terminal receipt for one metadata effect.
/// The conversation and title remain owned by the native backend; this is
/// only the exact original invocation and its observed disposition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TitleIntent {
    pub title_attempt_id: String,
    pub chat_id: String,
    pub title: String,
    pub expected_account_id: Option<String>,
    pub expected_user_id: Option<String>,
    pub strict_project: bool,
    pub expected_project_id: Option<String>,
}
impl TitleIntent {
    pub fn valid(&self) -> bool {
        self.title_attempt_id.len() == 64
            && self
                .title_attempt_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && native_token(&json!(self.chat_id)).is_some()
            && !self.title.is_empty()
            && self.title.len() <= 200
            && self.title == self.title.trim()
            && !self.title.chars().any(char::is_control)
            && self.expected_account_id.is_some() == self.expected_user_id.is_some()
            && [
                &self.expected_account_id,
                &self.expected_user_id,
                &self.expected_project_id,
            ]
            .into_iter()
            .all(|v| v.as_ref().is_none_or(|s| native_token(&json!(s)).is_some()))
            && (!self.strict_project || self.expected_account_id.is_some())
            && (self.strict_project || self.expected_project_id.is_none())
    }
    pub fn page_args(&self, nonce: &str, observe_only: bool) -> Value {
        let mut args = serde_json::to_value(self).expect("serializable title intent");
        args["title_nonce"] = json!(nonce);
        args["observe_only"] = json!(observe_only);
        args
    }
    pub fn pending(&self, nonce: &str) -> Value {
        json!({"state":"pending","error":"title_reconciliation_required","title_attempt_id":self.title_attempt_id,"title_nonce":nonce,"chat_id":self.chat_id})
    }
    fn valid_terminal(&self, nonce: &str, result: &Value) -> bool {
        if result["title_attempt_id"] != self.title_attempt_id
            || result["title_nonce"] != nonce
            || result["chat_id"] != self.chat_id
            || result["title_effect_settled"] != true
        {
            return false;
        }
        match result["state"].as_str() {
            Some("ok") => {
                result["title"] == self.title
                    && result["title_verified"] == true
                    && result["identity_verified"] == true
                    && native_token(&result["account_id"]).is_some()
                    && native_token(&result["user_id"]).is_some()
                    && self
                        .expected_account_id
                        .as_ref()
                        .is_none_or(|a| result["account_id"] == *a)
                    && self
                        .expected_user_id
                        .as_ref()
                        .is_none_or(|u| result["user_id"] == *u)
                    && (!self.strict_project
                        || result.get("gizmo_id") == Some(&json!(self.expected_project_id)))
            }
            Some("error") => result["error"]
                .as_str()
                .is_some_and(|s| !s.is_empty() && s.len() <= 160),
            _ => false,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TitleAttempt {
    intent: TitleIntent,
    nonce: String,
    started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
}
impl TitleAttempt {
    fn value(&self) -> Value {
        if let Some(result) = &self.result {
            let mut result = result.clone();
            result["title_receipt_durable"] = json!(true);
            result
        } else if self.started {
            self.intent.pending(&self.nonce)
        } else {
            json!({"state":"prepared","title_prepare_durable":true,"title_attempt_id":self.intent.title_attempt_id,"title_nonce":self.nonce,"chat_id":self.intent.chat_id})
        }
    }
    fn retire(&mut self, reason: &str) {
        debug_assert!(!self.started && self.result.is_none());
        self.result = Some(
            json!({"state":"error","error":reason,"title_attempt_id":self.intent.title_attempt_id,"title_nonce":self.nonce,"chat_id":self.intent.chat_id,"title_effect_settled":true,"pre_dispatch":true}),
        );
    }
}

pub enum TitleAdmission {
    Start(TitleIntent, String),
    Existing(TitleIntent, String, Value),
    Refused(Value),
}

#[derive(Clone, Serialize, Deserialize)]
struct ThreadFile {
    schema_version: u32,
    entries: VecDeque<(String, ThreadEntry)>,
    #[serde(default)]
    native_selections: VecDeque<NativeTurnReceipt>,
    #[serde(default)]
    native_admissions: Vec<NativeAdmission>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    native_rejections: VecDeque<NativeRejection>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    title_attempts: VecDeque<TitleAttempt>,
}
impl Default for ThreadFile {
    fn default() -> Self {
        Self {
            schema_version: THREAD_SCHEMA_VERSION,
            entries: VecDeque::new(),
            native_selections: VecDeque::new(),
            native_admissions: Vec::new(),
            native_rejections: VecDeque::new(),
            title_attempts: VecDeque::new(),
        }
    }
}

#[derive(Default)]
struct ProjectCache {
    loaded: bool,
    by_lower_name: HashMap<String, String>,
}

#[derive(Default)]
struct ConnectorCache {
    fetched_at: Option<Instant>,
    names: Vec<String>,
}

// The supervisor's existing activation receipt, not a second journal.
// On a supervised boot, an uncommitted generation remains fenced even
// if the supervisor dies and its exclusive file lock is released.
struct ActivationCommit {
    path: PathBuf,
    executable: PathBuf,
    current: PathBuf,
    previous: PathBuf,
    version: String,
    image_digest: String,
    state_identity: String,
}
impl ActivationCommit {
    fn confirmed(&self) -> bool {
        if self.current.canonicalize().ok().as_ref() != Some(&self.executable) {
            return false;
        }
        let read = || -> io::Result<Value> {
            let f = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&self.path)?;
            check_private_file(&f)?;
            let mut bytes = Vec::new();
            f.take(8193).read_to_end(&mut bytes)?;
            if bytes.len() > 8192 {
                return Err(io::Error::other("activation receipt exceeds bound"));
            }
            serde_json::from_slice(&bytes).map_err(io::Error::other)
        };
        read().is_ok_and(|v| {
            let rollback = match v.get("rollback_version") {
                Some(Value::Null) => {
                    v["rollback_sha256"].is_null()
                        && fs::symlink_metadata(&self.previous)
                            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
                }
                Some(Value::String(version)) => {
                    !version.is_empty()
                        && version.len() <= 64
                        && version != &self.version
                        && version.as_bytes()[0].is_ascii_alphanumeric()
                        && version
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
                        && v["rollback_sha256"].as_str().is_some_and(|d| {
                            d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())
                        })
                        && fs::read_link(&self.previous).ok()
                            == Some(PathBuf::from("generations").join(version))
                        && fs::symlink_metadata(self.previous.join("chatgpt-provider")).is_ok_and(
                            |meta| {
                                meta.is_file()
                                    && meta.uid() == unsafe { libc::geteuid() }
                                    && meta.mode() & 0o111 != 0
                            },
                        )
                }
                _ => false,
            };
            rollback
                && v["phase"] == "committed"
                && v["activation_id"]
                    .as_str()
                    .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                && v["component"] == "providers/chatgpt"
                && v["component_version"] == self.version
                && v["component_sha256"] == self.image_digest
                && v["state_identity"] == self.state_identity
                && v["writer_schema"] == THREAD_SCHEMA_VERSION
                && v["activation_fence_version"] == 2
        })
    }
}

#[derive(Default)]
pub struct ResponseThreadMap {
    data: Mutex<ThreadFile>,
    active: Mutex<HashSet<String>>,
    projects: Mutex<ProjectCache>,
    project_locks: AsyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    connectors: Mutex<ConnectorCache>,
    connector_lock: AsyncMutex<()>,
    store: Option<(PathBuf, File)>,
    activation_lock: Option<PathBuf>,
    activation_commit: Option<ActivationCommit>,
}

pub struct ThreadLease(Arc<ResponseThreadMap>, String);

impl Drop for ThreadLease {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.active.lock() {
            active.remove(&self.1);
        }
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&((data.len() as u64) * 8).to_be_bytes());
    for offset in (0..msg.len()).step_by(64) {
        let chunk = &msg[offset..offset + 64];
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[4 * i..4 * i + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }
    let mut out = [0u8; 32];
    for (i, word) in state.into_iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn prefix_extend(mut digest: [u8; 32], items: &[Value]) -> [u8; 32] {
    for item in items {
        let mut bytes = digest.to_vec();
        bytes.extend(serde_json::to_vec(item).expect("JSON value serializes"));
        digest = sha256_bytes(&bytes);
    }
    digest
}

pub fn wire_uuid() -> Result<String> {
    let hex = random_hex(16)?;
    Ok(format!(
        "{}-{}-4{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    ))
}

fn check_private_file(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    let uid = unsafe { libc::geteuid() };
    if !meta.file_type().is_file() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "response thread state file must be a private regular file",
        ));
    }
    Ok(())
}

impl ResponseThreadMap {
    pub fn lease(self: &Arc<Self>, key: &str) -> Result<ThreadLease> {
        let mut active = self.active.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread lease lock poisoned")
        })?;
        if active.contains(key) {
            return Err(ProviderError::unavailable(
                "response_thread_busy",
                "this Codex session has an active response",
            ));
        }
        let data = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        if data.native_admissions.iter().any(|a| {
            a.response_key.as_deref() == Some(key)
                && !data.entries.iter().any(|(k, e)| {
                    k == key
                        && e.native
                            .as_ref()
                            .is_some_and(|n| n.response_id == a.lane_id)
                })
        }) {
            return Err(ProviderError::unavailable(
                "native_reconciliation_required",
                "original Responses admission has no durable input disposition",
            ));
        }
        active.insert(key.to_owned());
        Ok(ThreadLease(Arc::clone(self), key.to_owned()))
    }

    pub fn get(&self, key: &str) -> Option<ThreadEntry> {
        let guard = self.data.lock().ok()?;
        guard
            .entries
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, entry)| entry.clone())
    }

    pub fn current_response_key(&self, response_id: &str) -> Option<String> {
        let guard = self.data.lock().ok()?;
        guard
            .entries
            .iter()
            .find(|(_, e)| {
                e.native
                    .as_ref()
                    .is_some_and(|n| n.response_id == response_id)
            })
            .map(|(k, _)| k.clone())
    }

    // Both startup and the signed supervisor's read-only compatibility
    // check use this one decoder. Do not rewrite or normalize on disk.
    fn read_disk(path: &Path) -> io::Result<(ThreadFile, u32, Option<[u8; 32]>)> {
        let (mut data, disk_schema, digest) = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => {
                check_private_file(&file)?;
                let mut data = Vec::new();
                file.take(1_048_577).read_to_end(&mut data)?;
                if data.len() > 1_048_576 {
                    return Err(io::Error::other("response thread map exceeds 1 MiB"));
                }
                if let Ok(disk) = serde_json::from_slice::<ThreadFile>(&data) {
                    if !matches!(disk.schema_version, 3 | THREAD_SCHEMA_VERSION)
                        || (disk.schema_version == 3
                            && (!disk.native_selections.is_empty()
                                || !disk.native_admissions.is_empty()
                                || !disk.native_rejections.is_empty()
                                || !disk.title_attempts.is_empty()))
                    {
                        return Err(io::Error::other(
                            "unsupported response thread schema version",
                        ));
                    }
                    let version = disk.schema_version;
                    (disk, version, Some(sha256_bytes(&data)))
                } else {
                    (
                        ThreadFile {
                            entries: serde_json::from_slice(&data).map_err(io::Error::other)?,
                            ..ThreadFile::default()
                        },
                        1,
                        Some(sha256_bytes(&data)),
                    )
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => (ThreadFile::default(), 0, None),
            Err(err) => return Err(err),
        };
        data.schema_version = THREAD_SCHEMA_VERSION;
        data.entries.retain(|(_, entry)| !entry.chat_id.is_empty());
        data.entries.truncate(MAX_RESPONSE_THREADS);
        if data.native_selections.len() > MAX_RESPONSE_THREADS {
            return Err(io::Error::other(
                "native selection receipt collection exceeds bound",
            ));
        }
        if data.native_admissions.len() > MAX_RESPONSE_THREADS
            || data.native_admissions.iter().enumerate().any(|(i, a)| {
                !a.valid()
                    || data
                        .native_admissions
                        .iter()
                        .skip(i + 1)
                        .any(|b| a.overlaps(b))
            })
        {
            return Err(io::Error::other(
                "invalid or conflicting unresolved native admissions",
            ));
        }
        for (i, receipt) in data.native_selections.iter().enumerate() {
            let mut valid = receipt.clone();
            valid.conflicted = false;
            if NativeTurnReceipt::from_value(&valid.value()).as_ref() != Some(&valid)
                || data.native_selections.iter().skip(i + 1).any(|other| {
                    other.lane_id == receipt.lane_id
                        || (other.same_head(receipt) && !(other.conflicted && receipt.conflicted))
                })
            {
                return Err(io::Error::other(
                    "invalid or conflicting native selection receipt",
                ));
            }
        }
        if data.native_rejections.len() > MAX_RESPONSE_THREADS
            || data.native_rejections.iter().enumerate().any(|(i, r)| {
                !r.valid()
                    || data
                        .native_rejections
                        .iter()
                        .skip(i + 1)
                        .any(|other| other.lane_id == r.lane_id)
                    || data
                        .native_admissions
                        .iter()
                        .any(|a| a.lane_id == r.lane_id)
                    || data
                        .native_selections
                        .iter()
                        .any(|s| s.lane_id == r.lane_id)
            })
        {
            return Err(io::Error::other(
                "invalid or conflicting native pre-dispatch receipt",
            ));
        }
        if data.title_attempts.len() > MAX_RESPONSE_THREADS
            || data.title_attempts.iter().enumerate().any(|(i, a)| {
                !a.intent.valid()
                    || a.nonce.len() != 32
                    || !a
                        .nonce
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    || a.result.as_ref().is_some_and(|r| {
                        !a.intent.valid_terminal(&a.nonce, r)
                            || (!a.started
                                && (r["state"] != "error"
                                    || r["pre_dispatch"] != true
                                    || !matches!(
                                        r["error"].as_str(),
                                        Some(
                                            "title_prepared_superseded" | "title_prepared_retired"
                                        )
                                    )))
                    })
                    || data.title_attempts.iter().skip(i + 1).any(|b| {
                        b.intent.title_attempt_id == a.intent.title_attempt_id
                            || b.nonce == a.nonce
                            || (a.intent.chat_id == b.intent.chat_id
                                && a.result.is_none()
                                && b.result.is_none())
                    })
            })
        {
            return Err(io::Error::other("invalid or conflicting title attempts"));
        }
        Ok((data, disk_schema, digest))
    }

    fn state_path_identity(path: &Path) -> String {
        sha256_bytes(path.as_os_str().as_encoded_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn activation_check(state_dir: &Path, bind: &str) -> Result<Value> {
        // The same private directory boundary as startup, but do not
        // create, chmod or otherwise modify any state during the probe.
        match fs::symlink_metadata(state_dir) {
            Ok(meta)
                if meta.is_dir()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && (meta.mode() & 0o077) == 0 => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => {
                return Err(ProviderError::internal(
                    "response_thread_map_open",
                    "unsafe response state directory",
                ))
            }
        }
        let path = state_dir.join("response_threads.json");
        let (data, disk_schema, digest) = Self::read_disk(&path)
            .map_err(|e| ProviderError::internal("response_thread_map_open", e.to_string()))?;
        Ok(
            json!({"activation_fence_version":2,"writer_schema":THREAD_SCHEMA_VERSION,
            "disk_schema":disk_schema,
            "state_identity":Self::state_path_identity(&path),
            "state_digest":digest.map(|d|d.iter().map(|b|format!("{b:02x}")).collect::<String>()),
            "native_pending":data.native_admissions.len()+data.title_attempts.iter().filter(|t|t.started&&t.result.is_none()).count(),"bind":bind}),
        )
    }

    pub fn with_activation_lock(mut self, home: &Path) -> Result<Self> {
        let root = home.join(".local/lib/codex/providers/chatgpt");
        crate::config::ensure_private_dir(&root)?;
        let path = root.join(".activation.lock");
        // Creating the existing supervisor lock does not change the store.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .and_then(|f| {
                check_private_file(&f)?;
                Ok(f)
            })
            .map_err(|e| {
                ProviderError::internal("provider_activation_fence_unavailable", e.to_string())
            })?;
        drop(file);
        self.activation_lock = Some(path);
        let installed = match fs::symlink_metadata(root.join("generations")) {
            Ok(meta) if meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            _ => {
                return Err(ProviderError::internal(
                    "provider_activation_fence_unavailable",
                    "unsafe installed generations directory",
                ))
            }
        };
        if installed {
            // Installed persistent state is fenced even before enrollment.
            // A source-tree executable requires a separate disposable home.
            let executable = std::env::current_exe()
                .and_then(|p| p.canonicalize())
                .map_err(|e| {
                    ProviderError::internal("provider_activation_fence_unavailable", e.to_string())
                })?;
            let generations = root.join("generations").canonicalize().map_err(|e| {
                ProviderError::internal("provider_activation_fence_unavailable", e.to_string())
            })?;
            let relative = executable.strip_prefix(&generations).ok();
            let version = relative
                .and_then(|p| {
                    let mut parts = p.components();
                    let version = parts.next()?.as_os_str().to_str()?;
                    (parts.next()?.as_os_str() == "chatgpt-provider" && parts.next().is_none())
                        .then_some(version)
                })
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "provider_activation_fence_unavailable",
                        "enrolled Provider must use an immutable installed generation",
                    )
                })?
                .to_owned();
            let mut image = Vec::new();
            File::open("/proc/self/exe")
                .and_then(|file| file.take(134_217_729).read_to_end(&mut image))
                .map_err(|e| {
                    ProviderError::internal("provider_activation_fence_unavailable", e.to_string())
                })?;
            if image.len() > 134_217_728 {
                return Err(ProviderError::internal(
                    "provider_activation_fence_unavailable",
                    "Provider executable exceeds bound",
                ));
            }
            let image_digest = sha256_bytes(&image)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let state_identity = self
                .store
                .as_ref()
                .map(|(path, _)| Self::state_path_identity(path))
                .ok_or_else(|| {
                    ProviderError::internal(
                        "provider_activation_fence_unavailable",
                        "supervised state owner missing",
                    )
                })?;
            self.activation_commit = Some(ActivationCommit {
                path: home
                    .join(".local/state/codex/services/chatgpt-provider/active-generation.json"),
                current: root.join("current/chatgpt-provider"),
                previous: root.join("previous"),
                executable,
                version,
                image_digest,
                state_identity,
            });
        }
        Ok(self)
    }

    pub fn activation_permit(&self) -> Result<Option<File>> {
        let Some(path) = &self.activation_lock else {
            return Ok(None);
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .and_then(|f| {
                check_private_file(&f)?;
                Ok(f)
            })
            .map_err(|e| {
                ProviderError::unavailable("provider_activation_fence_unavailable", e.to_string())
            })?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
            let err = io::Error::last_os_error();
            return Err(ProviderError::unavailable(
                if err.kind() == io::ErrorKind::WouldBlock {
                    "provider_activation_in_progress"
                } else {
                    "provider_activation_fence_unavailable"
                },
                err.to_string(),
            ));
        }
        if self
            .activation_commit
            .as_ref()
            .is_some_and(|c| !c.confirmed())
        {
            return Err(ProviderError::unavailable(
                "provider_activation_uncommitted",
                "supervised generation has no matching committed activation receipt",
            ));
        }
        Ok(Some(file))
    }

    pub fn activation_status(&self) -> Value {
        let idle = self.active.lock().ok().is_some_and(|active| {
            active.is_empty()
                && self.data.lock().ok().is_some_and(|data| {
                    data.native_admissions.is_empty()
                        && data
                            .title_attempts
                            .iter()
                            .all(|t| !t.started || t.result.is_some())
                })
        });
        let fenced = self
            .activation_permit()
            .is_err_and(|e| e.code == "provider_activation_in_progress");
        json!({"activation_fence_version":self.activation_lock.as_ref().map(|_|2),
            "activation_fenced":fenced,"activation_idle":idle,
            "activation_supervised":self.activation_commit.is_some(),
            "activation_committed":self.activation_commit.as_ref().is_none_or(ActivationCommit::confirmed),
            "state_identity":self.store.as_ref().map(|(path,_)|Self::state_path_identity(path))})
    }

    pub fn open(state_dir: &Path) -> Result<Self> {
        let open = || -> io::Result<Self> {
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(state_dir.join("response_threads.lock"))?;
            check_private_file(&lock)?;
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let path = state_dir.join("response_threads.json");
            let (data, _, _) = Self::read_disk(&path)?;
            Ok(Self {
                data: Mutex::new(data),
                store: Some((path, lock)),
                ..Self::default()
            })
        };
        open().map_err(|err| ProviderError::internal("response_thread_map_open", err.to_string()))
    }

    /// Resolve a ChatGPT Project ID by name (case-insensitive), caching `list_projects`
    /// once per process and creating the project if absent (with optional `memory_scope`).
    pub async fn resolve_project_by_name(
        &self,
        driver: &Arc<dyn DriverBackend>,
        name: &str,
        memory_scope: Option<&str>,
    ) -> Option<String> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return None;
        }
        let lower = trimmed.to_ascii_lowercase();
        let name_lock = {
            let mut locks = self.project_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            if !locks.contains_key(&lower) && locks.len() >= 256 {
                return None;
            }
            Arc::clone(
                locks
                    .entry(lower.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let _name_guard = name_lock.lock().await;
        let needs_load = {
            let guard = self.projects.lock().ok()?;
            if let Some(id) = guard.by_lower_name.get(&lower) {
                return Some(id.clone());
            }
            !guard.loaded
        };
        if needs_load {
            let res = driver.list_projects(json!({ "limit": 100 })).await.ok()?;
            if res.get("state").and_then(Value::as_str) != Some("ok") {
                return None;
            }
            if let Ok(mut guard) = self.projects.lock() {
                if let Some(arr) = res.get("projects").and_then(Value::as_array) {
                    for project in arr {
                        let pid = project
                            .get("project_id")
                            .or_else(|| project.get("id"))
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty());
                        let pname = project
                            .get("name")
                            .or_else(|| project.get("title"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|name| !name.is_empty());
                        if let (Some(pid), Some(pname)) = (pid, pname) {
                            guard
                                .by_lower_name
                                .insert(pname.to_ascii_lowercase(), pid.to_owned());
                        }
                    }
                }
                guard.loaded = true;
                if let Some(id) = guard.by_lower_name.get(&lower) {
                    return Some(id.clone());
                }
            }
        }
        let mut req = json!({ "name": trimmed, "instructions": "" });
        if let Some(scope) = memory_scope {
            req["memory_scope"] = json!(scope);
        }
        let created = driver.create_project(req).await.ok()?;
        let pid = created
            .get("project_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_owned();
        if let Ok(mut guard) = self.projects.lock() {
            guard.by_lower_name.insert(lower, pid.clone());
            guard.loaded = true;
        }
        Some(pid)
    }

    /// Best-effort cached discovery of active custom MCP connector names for the
    /// one-turn bridge directive (filters retired `@TermuxBridge`; fails open).
    pub async fn active_mcp_connectors(&self, driver: &Arc<dyn DriverBackend>) -> Vec<String> {
        if let Ok(guard) = self.connectors.lock() {
            if guard
                .fetched_at
                .is_some_and(|t| t.elapsed() < CONNECTOR_CACHE_TTL)
            {
                return guard.names.clone();
            }
        }
        let _guard = self.connector_lock.lock().await;
        if let Ok(guard) = self.connectors.lock() {
            if guard
                .fetched_at
                .is_some_and(|t| t.elapsed() < CONNECTOR_CACHE_TTL)
            {
                return guard.names.clone();
            }
        }
        let mut names = Vec::new();
        if let Ok(res) = driver.list_connectors(json!({})).await {
            if res.get("state").and_then(Value::as_str) == Some("ok") {
                if let Some(arr) = res.get("connectors").and_then(Value::as_array) {
                    for c in arr {
                        let has_tunnel = c
                            .get("tunnel_id")
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.trim().is_empty());
                        let name = c
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or("");
                        if has_tunnel
                            && !name.is_empty()
                            && !name.eq_ignore_ascii_case("@TermuxBridge")
                            && !name.eq_ignore_ascii_case("TermuxBridge")
                            && !names.iter().any(|n: &String| n.eq_ignore_ascii_case(name))
                        {
                            names.push(name.to_owned());
                        }
                    }
                }
            }
        }
        if let Ok(mut guard) = self.connectors.lock() {
            guard.fetched_at = Some(Instant::now());
            guard.names = names.clone();
        }
        names
    }

    #[cfg(test)]
    pub fn native_admission(&self, lane: &str) -> Option<NativeAdmission> {
        self.data
            .lock()
            .ok()?
            .native_admissions
            .iter()
            .find(|a| a.lane_id == lane)
            .cloned()
    }

    pub fn reserve_native(&self, admission: NativeAdmission) -> Result<()> {
        if !admission.valid() || admission.prepared.is_some() || admission.stop_confirmed {
            return Err(ProviderError::bad_request(
                "native_admission_invalid",
                "invalid original native admission",
            ));
        }
        self.update(|next| {
            if next
                .native_selections
                .iter()
                .any(|r| r.lane_id == admission.lane_id)
                || next
                    .native_rejections
                    .iter()
                    .any(|r| r.lane_id == admission.lane_id)
                || next
                    .native_admissions
                    .iter()
                    .any(|a| a.overlaps(&admission))
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "original native lane or continuation requires reconciliation",
                ));
            }
            if next.native_admissions.len() >= MAX_RESPONSE_THREADS {
                return Err(ProviderError::unavailable(
                    "native_admission_full",
                    "unresolved native admissions at bound",
                ));
            }
            next.native_admissions.push(admission);
            Ok(true)
        })
    }

    pub fn prepare_native(&self, lane: &str, nonce: &str, prepared: NativePrepared) -> Result<()> {
        if NativePrepared::from_value(&prepared.value()).as_ref() != Some(&prepared) {
            return Err(ProviderError::bad_request(
                "native_preparation_invalid",
                "invalid prepared native request evidence",
            ));
        }
        self.update(|next| {
            let admission = next
                .native_admissions
                .iter_mut()
                .find(|a| a.lane_id == lane && a.nonce == nonce)
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "native_reconciliation_required",
                        "original admission is absent",
                    )
                })?;
            if !admission.accepts_selection(&prepared.selection) {
                return Err(ProviderError::unavailable(
                    "native_preparation_scope_mismatch",
                    "prepared selection differs from original admitted scope",
                ));
            }
            match &admission.prepared {
                Some(existing) if existing == &prepared => Ok(false),
                Some(_) => Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "original prepared request changed",
                )),
                None => {
                    admission.prepared = Some(prepared);
                    Ok(true)
                }
            }
        })
    }

    pub fn observe_native_identity(
        &self,
        lane: &str,
        nonce: &str,
        chat: Option<&str>,
        stopped: bool,
    ) -> Result<()> {
        self.update(|next| {
            let Some(pos) = next
                .native_admissions
                .iter()
                .position(|a| a.lane_id == lane && a.nonce == nonce)
            else {
                return Ok(false);
            };
            let mut updated = next.native_admissions[pos].clone();
            if updated.prepared.is_none() {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "original request was not prepared",
                ));
            }
            if let Some(chat) = chat {
                if native_token(&json!(chat)).is_none()
                    || updated.chat_id.as_deref().is_some_and(|c| c != chat)
                {
                    return Err(ProviderError::unavailable(
                        "native_reconciliation_required",
                        "native conversation identity changed",
                    ));
                }
                updated.chat_id = Some(chat.to_owned());
            }
            updated.stop_confirmed |= stopped;
            if next
                .native_admissions
                .iter()
                .enumerate()
                .any(|(i, a)| i != pos && a.overlaps(&updated))
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "native assigned conversation overlaps another admission",
                ));
            }
            if next.native_admissions[pos] == updated {
                return Ok(false);
            }
            next.native_admissions[pos] = updated;
            Ok(true)
        })
    }

    /// Release and record positive no-effect proof in one atomic owner
    /// update. A duplicate callback may only retrieve the original receipt.
    pub fn reject_native(&self, rejection: NativeRejection) -> Result<NativeRejection> {
        if !rejection.valid() {
            return Err(ProviderError::bad_request(
                "native_rejection_invalid",
                "invalid original pre-dispatch proof",
            ));
        }
        let mut committed = rejection.clone();
        self.update(|next| {
            if let Some(existing) = next
                .native_rejections
                .iter()
                .find(|r| r.lane_id == rejection.lane_id)
            {
                // Retry-After may decay between the callback and HTTP reply.
                // The first committed reason and deadline remain authoritative.
                let mut expected = rejection.clone();
                expected.retry_after = existing.retry_after.clone();
                if existing != &expected {
                    return Err(ProviderError::unavailable(
                        "native_rejection_conflict",
                        "conflicting pre-dispatch receipt",
                    ));
                }
                committed = existing.clone();
                return Ok(false);
            }
            let pos = next
                .native_admissions
                .iter()
                .position(|a| rejection.matches_admission(a))
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "native_reconciliation_required",
                        "original admission nonce or scope missing",
                    )
                })?;
            if next
                .native_selections
                .iter()
                .any(|r| r.lane_id == rejection.lane_id)
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "accepted turn cannot be rejected before effect",
                ));
            }
            next.native_admissions.remove(pos);
            next.native_rejections.push_back(rejection);
            while next.native_rejections.len() > MAX_RESPONSE_THREADS {
                next.native_rejections.pop_front();
            }
            Ok(true)
        })?;
        Ok(committed)
    }

    /// Preparation cannot invoke a title write. A later preparation may
    /// retire a still-unused token. Only an exact live token can start an
    /// invocation, so expired terminal receipt history cannot replay it.
    pub fn prepare_title(&self, intent: &TitleIntent) -> Result<Value> {
        if !intent.valid() {
            return Err(ProviderError::bad_request(
                "invalid_title_attempt",
                "invalid title attempt identity",
            ));
        }
        let mut outcome = Value::Null;
        self.update(|next|{
            if let Some(old)=next.title_attempts.iter().find(|a|a.intent.title_attempt_id==intent.title_attempt_id) {
                outcome=if &old.intent==intent {old.value()}else{json!({"state":"error","error":"title_attempt_conflict"})};return Ok(false);
            }
            if let Some(old)=next.title_attempts.iter().find(|a|a.intent.chat_id==intent.chat_id&&a.started&&a.result.is_none()) {
                outcome=json!({"state":"error","error":"title_metadata_busy","title_pre_dispatch":true,"title_attempt_id":intent.title_attempt_id,"chat_id":intent.chat_id,"original_title_attempt_id":old.intent.title_attempt_id});return Ok(false);
            }
            for old in next.title_attempts.iter_mut().filter(|a|a.intent.chat_id==intent.chat_id&&a.result.is_none()) {old.retire("title_prepared_superseded");}
            if next.title_attempts.len()>=MAX_RESPONSE_THREADS {
                if let Some(index)=next.title_attempts.iter().position(|a|a.result.is_some()){next.title_attempts.remove(index);}
                else{outcome=json!({"state":"error","error":"title_receipt_capacity","title_pre_dispatch":true,"title_attempt_id":intent.title_attempt_id,"chat_id":intent.chat_id});return Ok(false);}
            }
            let record=TitleAttempt{intent:intent.clone(),nonce:random_hex(16)?,started:false,result:None};outcome=record.value();next.title_attempts.push_back(record);Ok(true)
        })?;
        Ok(outcome)
    }

    /// Atomic prepared -> started is the only authority to invoke page
    /// code. Observation can close an exact unused token, never replay it.
    pub fn admit_title(
        &self,
        chat: &str,
        attempt: &str,
        nonce: &str,
        observe_only: bool,
    ) -> Result<TitleAdmission> {
        let mut outcome = TitleAdmission::Refused(
            json!({"state":"pending","error":"title_reconciliation_required","chat_id":chat,"title_attempt_id":attempt,"title_nonce":nonce}),
        );
        self.update(|next| {
            let Some(record) = next.title_attempts.iter_mut().find(|a| {
                a.intent.title_attempt_id == attempt && a.intent.chat_id == chat && a.nonce == nonce
            }) else {
                return Ok(false);
            };
            if record.result.is_some() || record.started {
                outcome = TitleAdmission::Existing(
                    record.intent.clone(),
                    record.nonce.clone(),
                    record.value(),
                );
                return Ok(false);
            }
            if observe_only {
                record.retire("title_prepared_retired");
                outcome = TitleAdmission::Existing(
                    record.intent.clone(),
                    record.nonce.clone(),
                    record.value(),
                );
            } else {
                record.started = true;
                outcome = TitleAdmission::Start(record.intent.clone(), record.nonce.clone());
            }
            Ok(true)
        })?;
        Ok(outcome)
    }

    pub fn settle_title(&self, intent: &TitleIntent, nonce: &str, result: Value) -> Result<Value> {
        if !intent.valid_terminal(nonce, &result) {
            return Ok(intent.pending(nonce));
        }
        let mut result = result;
        result
            .as_object_mut()
            .expect("terminal object")
            .retain(|k, _| {
                matches!(
                    k.as_str(),
                    "state"
                        | "error"
                        | "title_attempt_id"
                        | "title_nonce"
                        | "chat_id"
                        | "title_effect_settled"
                        | "pre_dispatch"
                        | "title"
                        | "title_verified"
                        | "identity_verified"
                        | "account_id"
                        | "user_id"
                        | "gizmo_id"
                        | "changed"
                        | "retry_after"
                )
            });
        if serde_json::to_vec(&result).map_or(true, |b| b.len() > 4096) {
            return Ok(intent.pending(nonce));
        }
        let mut value = intent.pending(nonce);
        self.update(|next| {
            let record = next
                .title_attempts
                .iter_mut()
                .find(|a| &a.intent == intent && a.nonce == nonce && a.started)
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "title_reconciliation_required",
                        "original title admission unavailable",
                    )
                })?;
            if let Some(old) = &record.result {
                if old != &result {
                    return Err(ProviderError::unavailable(
                        "title_receipt_conflict",
                        "conflicting original title disposition",
                    ));
                }
                value = record.value();
                return Ok(false);
            }
            record.result = Some(result.clone());
            value = record.value();
            Ok(true)
        })?;
        Ok(value)
    }

    pub fn title_pending(&self) -> bool {
        self.data.lock().map_or(true, |data| {
            data.title_attempts
                .iter()
                .any(|t| t.started && t.result.is_none())
        })
    }

    pub fn native_lane_evidence(&self, lane: &str) -> Result<NativeLaneEvidence> {
        let state = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        self.sync_store_directory()?;
        Ok(NativeLaneEvidence {
            rejection: state
                .native_rejections
                .iter()
                .find(|r| r.lane_id == lane)
                .cloned(),
            receipt: state
                .native_selections
                .iter()
                .find(|r| r.lane_id == lane)
                .cloned(),
            admission: state
                .native_admissions
                .iter()
                .find(|a| a.lane_id == lane)
                .cloned(),
        })
    }

    #[cfg(test)]
    pub fn native_rejection(&self, lane: &str) -> Result<Option<NativeRejection>> {
        let state = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        let receipt = state
            .native_rejections
            .iter()
            .find(|r| r.lane_id == lane)
            .cloned();
        if receipt.is_some() {
            self.sync_store_directory()?;
        }
        Ok(receipt)
    }

    /// The only receipt-free release is an isolated temporary completion.
    pub fn release_temporary(&self, lane: &str, nonce: &str) -> Result<()> {
        self.update(|next| {
            let Some(pos) = next
                .native_admissions
                .iter()
                .position(|a| a.lane_id == lane && a.nonce == nonce)
            else {
                return Ok(false);
            };
            if !next.native_admissions[pos].temporary
                || next.native_selections.iter().any(|r| r.lane_id == lane)
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "only an isolated temporary completion may release without a receipt",
                ));
            }
            next.native_admissions.remove(pos);
            Ok(true)
        })
    }

    #[cfg(test)]
    pub fn native_receipt(&self, lane: &str) -> Option<NativeTurnReceipt> {
        self.data
            .lock()
            .ok()?
            .native_selections
            .iter()
            .find(|r| r.lane_id == lane)
            .cloned()
    }

    pub fn native_bindings(&self, chat: &str) -> Result<Vec<Value>> {
        let state = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        self.sync_store_directory()?;
        Ok(state
            .native_selections
            .iter()
            .filter(|r| r.chat_id == chat && !r.conflicted && r.outcome == NativeOutcome::Settled)
            .map(NativeTurnReceipt::value)
            .collect())
    }

    fn sync_store_directory(&self) -> Result<()> {
        if let Some((path, _)) = &self.store {
            File::open(path.parent().expect("state path parent"))
                .and_then(|f| f.sync_all())
                .map_err(|e| ProviderError::internal("response_thread_map_sync", e.to_string()))?;
        }
        Ok(())
    }

    pub fn record_native(&self, receipt: NativeTurnReceipt, nonce: Option<&str>) -> Result<()> {
        self.record_native_inner(receipt, nonce, None)
    }

    // Explicit original-lane recovery may dispose an abandoned response
    // without publishing a fabricated answer. An active Responses lease
    // remains the sole prefix projection owner.
    pub fn reconcile_native(&self, receipt: NativeTurnReceipt, nonce: Option<&str>) -> Result<()> {
        let active = self.active.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread lease lock poisoned")
        })?;
        self.record_native_inner(receipt, nonce, Some(&active))
    }

    fn record_native_inner(
        &self,
        mut receipt: NativeTurnReceipt,
        nonce: Option<&str>,
        recovery: Option<&HashSet<String>>,
    ) -> Result<()> {
        if NativeTurnReceipt::from_value(&receipt.value()).as_ref() != Some(&receipt) {
            return Err(ProviderError::internal(
                "native_selection_receipt_invalid",
                "invalid native selection receipt",
            ));
        }
        let mut conflict = false;
        self.update(|next| {
            let admission = next
                .native_admissions
                .iter()
                .find(|a| a.lane_id == receipt.lane_id)
                .cloned();
            let exact_existing = next.native_selections.iter().any(|r| r == &receipt);
            if !exact_existing
                && (nonce.is_none()
                    || admission
                        .as_ref()
                        .is_some_and(|a| nonce != Some(a.nonce.as_str())))
            {
                return Err(ProviderError::unavailable(
                    "native_selection_receipt_unadmitted",
                    "receipt does not match original admission nonce",
                ));
            }
            if admission.as_ref().is_some_and(|a| {
                a.temporary
                    || a.chat_id.as_ref().is_some_and(|c| c != &receipt.chat_id)
                    || a.prepared
                        .as_ref()
                        .is_none_or(|p| p.selection != receipt.selection)
            }) {
                return Err(ProviderError::unavailable(
                    "native_selection_receipt_conflict",
                    "receipt does not match the admitted conversation",
                ));
            }
            if receipt.outcome != NativeOutcome::Settled
                && (!exact_existing
                    && (recovery.is_none()
                        || (receipt.outcome == NativeOutcome::Stopped
                            && !admission.as_ref().is_some_and(|a| a.stop_confirmed))))
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "terminal effect lacks original owner recovery proof",
                ));
            }
            if admission.is_none()
                && !next
                    .native_selections
                    .iter()
                    .any(|r| r.lane_id == receipt.lane_id)
            {
                return Err(ProviderError::unavailable(
                    "native_selection_receipt_unadmitted",
                    "no original native admission or receipt",
                ));
            }
            let mut existing_lane = false;
            let mut exact = false;
            for prior in &mut next.native_selections {
                if prior == &receipt {
                    exact = true;
                    continue;
                }
                if prior.lane_id == receipt.lane_id || prior.same_head(&receipt) {
                    existing_lane |= prior.lane_id == receipt.lane_id;
                    prior.conflicted = true;
                    conflict = true;
                }
            }
            if conflict {
                receipt.conflicted = true;
            }
            let mut changed = conflict;
            if !existing_lane && !exact {
                next.native_selections.push_back(receipt.clone());
                changed = true;
            }
            if !conflict {
                if let (Some(active), Some(admission)) = (recovery, admission.as_ref()) {
                    if let (Some(key), Some(input)) =
                        (&admission.response_key, &admission.response_input)
                    {
                        if !active.contains(key)
                            && !next.entries.iter().any(|(k, e)| {
                                k == key && Self::response_matches_receipt(e, &receipt)
                            })
                        {
                            // Original admission already owns this session;
                            // record the submitted input, never guessed output.
                            let entry = ThreadEntry {
                                chat_id: receipt.chat_id.clone(),
                                account_id: Some(receipt.selection.account_id.clone()),
                                project_id: receipt.selection.project_id.clone(),
                                input_len: input.len,
                                prefix_sha256: input.digest,
                                native: Some(ThreadBinding {
                                    response_id: receipt.lane_id.clone(),
                                    remote_head: Some(receipt.remote_head.clone()),
                                    request_input_len: input.len,
                                    request_input_sha256: input.digest,
                                    output_unavailable: true,
                                }),
                            };
                            if let Some(pos) = next.entries.iter().position(|(k, _)| k == key) {
                                next.entries.remove(pos);
                            }
                            next.entries.push_back((key.clone(), entry));
                            while next.entries.len() > MAX_RESPONSE_THREADS {
                                let pos = next
                                    .entries
                                    .iter()
                                    .position(|(k, _)| {
                                        !next
                                            .native_admissions
                                            .iter()
                                            .any(|a| a.response_key.as_ref() == Some(k))
                                    })
                                    .ok_or_else(|| {
                                        ProviderError::unavailable(
                                            "response_thread_map_full",
                                            "all response entries belong to unresolved admissions",
                                        )
                                    })?;
                                next.entries.remove(pos);
                            }
                            changed = true;
                        }
                    }
                }
                let before = next.native_admissions.len();
                next.native_admissions.retain(|a| {
                    a.lane_id != receipt.lane_id
                        || a.response_key.as_ref().is_some_and(|key| {
                            !next.entries.iter().any(|(k, e)| {
                                k == key && Self::response_matches_receipt(e, &receipt)
                            })
                        })
                });
                changed |= before != next.native_admissions.len();
            }
            // Do not evict any selection needed to complete a still-pending
            // original Responses input disposition.
            while next.native_selections.len() > MAX_RESPONSE_THREADS {
                let pos = next
                    .native_selections
                    .iter()
                    .position(|r| {
                        !next
                            .native_admissions
                            .iter()
                            .any(|a| a.lane_id == r.lane_id)
                    })
                    .ok_or_else(|| {
                        ProviderError::unavailable(
                            "native_selection_store_full",
                            "all selection receipts belong to unresolved admissions",
                        )
                    })?;
                next.native_selections.remove(pos);
            }
            Ok(changed)
        })?;
        if conflict {
            return Err(ProviderError::unavailable(
                "native_selection_receipt_conflict",
                "conflicting original lane or conversation head",
            ));
        }
        Ok(())
    }

    fn response_matches_receipt(entry: &ThreadEntry, receipt: &NativeTurnReceipt) -> bool {
        entry.chat_id == receipt.chat_id
            && entry.project_id == receipt.selection.project_id
            && entry.native.as_ref().is_some_and(|n| {
                n.response_id == receipt.lane_id
                    && n.remote_head.as_deref() == Some(receipt.remote_head.as_str())
            })
    }

    pub fn record(&self, entries: impl IntoIterator<Item = (String, ThreadEntry)>) -> Result<()> {
        self.update(|next| {
            for (key, entry) in entries {
                let lane = entry.native.as_ref().map(|n| n.response_id.as_str());
                if next.native_admissions.iter().any(|a| {
                    a.response_key.as_ref() == Some(&key) && Some(a.lane_id.as_str()) != lane
                }) {
                    return Err(ProviderError::unavailable(
                        "native_reconciliation_required",
                        "cannot replace another unresolved response disposition",
                    ));
                }
                if let Some(a) = next
                    .native_admissions
                    .iter()
                    .find(|a| Some(a.lane_id.as_str()) == lane)
                {
                    if a.response_key.as_deref() != Some(key.as_str())
                        || a.chat_id.as_ref().is_some_and(|c| c != &entry.chat_id)
                        || a.response_input.as_ref().is_none_or(|input| {
                            entry.native.as_ref().is_none_or(|n| {
                                n.request_input_len != input.len
                                    || n.request_input_sha256 != input.digest
                            })
                        })
                    {
                        return Err(ProviderError::unavailable(
                            "native_reconciliation_required",
                            "response disposition does not match original admission",
                        ));
                    }
                }
                if next
                    .native_selections
                    .iter()
                    .any(|r| !r.conflicted && Self::response_matches_receipt(&entry, r))
                {
                    next.native_admissions
                        .retain(|a| Some(a.lane_id.as_str()) != lane);
                }
                if let Some(pos) = next
                    .entries
                    .iter()
                    .position(|(existing, _)| existing == &key)
                {
                    next.entries.remove(pos);
                }
                next.entries.push_back((key, entry));
                while next.entries.len() > MAX_RESPONSE_THREADS {
                    let pos = next
                        .entries
                        .iter()
                        .position(|(k, _)| {
                            !next
                                .native_admissions
                                .iter()
                                .any(|a| a.response_key.as_ref() == Some(k))
                        })
                        .ok_or_else(|| {
                            ProviderError::unavailable(
                                "response_thread_map_full",
                                "all response entries belong to unresolved admissions",
                            )
                        })?;
                    next.entries.remove(pos);
                }
            }
            Ok(true)
        })
    }

    fn update(&self, change: impl FnOnce(&mut ThreadFile) -> Result<bool>) -> Result<()> {
        let mut guard = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_write", "thread map lock poisoned")
        })?;
        let mut next = guard.clone();
        if !change(&mut next)? {
            // A prior rename followed by directory sync failure remains a
            // no-replay receipt; re-establish durability before success.
            self.sync_store_directory()?;
            return Ok(());
        }
        if let Some((path, _)) = &self.store {
            let bytes = serde_json::to_vec(&next).map_err(|err| {
                ProviderError::internal("response_thread_map_write", err.to_string())
            })?;
            if bytes.len() > 1_048_576 {
                return Err(ProviderError::unavailable(
                    "response_thread_map_full",
                    "response thread map exceeds 1 MiB",
                ));
            }
            let tmp = path.with_extension(format!("tmp-{}", random_hex(8)?));
            let write = || -> io::Result<()> {
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&tmp)?;
                let mut writer = io::BufWriter::new(file);
                writer.write_all(&bytes)?;
                writer.flush()?;
                writer.get_ref().sync_all()?;
                fs::rename(&tmp, path)?;
                Ok(())
            };
            if let Err(err) = write() {
                let _ = fs::remove_file(&tmp);
                return Err(ProviderError::internal(
                    "response_thread_map_write",
                    err.to_string(),
                ));
            }
            *guard = next;
            File::open(path.parent().expect("state path has a parent"))
                .and_then(|f| f.sync_all())
                .map_err(|err| {
                    ProviderError::internal("response_thread_map_sync", err.to_string())
                })?;
        } else {
            *guard = next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod native_receipt_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn receipt(lane: &str, head: &str, effort: &str) -> NativeTurnReceipt {
        NativeTurnReceipt::from_value(&json!({
            "state":"settled","generating":false,"selection_settled":true,
            "lane_id":lane,"chat_id":"chat-fixture","remote_head":head,"message_id":head,
            "selection":{"scope":"wire_only","picker_verified":false,"account_id":"account-fixture",
            "project_id":"g-p-fixture","catalog_scope":"gizmo","model":"future-reasoner","thinking_effort":effort}
        })).unwrap()
    }
    fn admission(lane: &str, key: Option<&str>) -> NativeAdmission {
        NativeAdmission {
            lane_id: lane.to_owned(),
            nonce: random_hex(16).unwrap(),
            chat_id: Some("chat-fixture".to_owned()),
            source_chat: None,
            expected_account_id: Some("account-fixture".to_owned()),
            expected_user_id: None,
            expected_project_id: Some("g-p-fixture".to_owned()),
            strict_project: true,
            response_key: key.map(str::to_owned),
            response_input: key.map(|_| NativeResponseInput {
                len: 1,
                digest: [7; 32],
            }),
            temporary: false,
            prepared: None,
            stop_confirmed: false,
        }
    }
    fn prepared(receipt: &NativeTurnReceipt) -> NativePrepared {
        NativePrepared::from_value(&json!({"parent_id":"parent","user_id":null,
            "inputs":[{"id":"original-user","role":"user"}],"selection":receipt.selection.value()}))
        .unwrap()
    }
    fn record_fixture(map: &ResponseThreadMap, receipt: NativeTurnReceipt) -> Result<()> {
        let a = admission(&receipt.lane_id, None);
        map.reserve_native(a.clone())?;
        map.prepare_native(&a.lane_id, &a.nonce, prepared(&receipt))?;
        map.record_native(receipt, Some(&a.nonce))
    }
    #[test]
    fn title_attempt_lifecycle_fences_started_and_retires_unused_tokens_across_restart() {
        let dir = std::env::temp_dir().join(format!("title-owner-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let intent = |id: char, chat: &str, title: &str| TitleIntent {
            title_attempt_id: id.to_string().repeat(64),
            chat_id: chat.to_owned(),
            title: title.to_owned(),
            expected_account_id: Some("account-fixture".to_owned()),
            expected_user_id: Some("user-fixture".to_owned()),
            strict_project: true,
            expected_project_id: None,
        };
        let first = intent('a', "chat-fixture", "First");
        let second = intent('b', "chat-fixture", "Second");
        let other = intent('c', "other-chat", "Other");
        let third = intent('d', "chat-fixture", "Third");
        let map = ResponseThreadMap::open(&dir).unwrap();
        let a = map.prepare_title(&first).unwrap();
        let an = a["title_nonce"].as_str().unwrap();
        assert_eq!(a["state"], "prepared");
        assert_eq!(map.prepare_title(&first).unwrap(), a);
        assert!(!map.title_pending());
        let b = map.prepare_title(&second).unwrap();
        let bn = b["title_nonce"].as_str().unwrap();
        assert_ne!(an, bn);
        assert!(
            matches!(map.admit_title(&first.chat_id,&first.title_attempt_id,an,false).unwrap(),TitleAdmission::Existing(_,_,r) if r["error"]=="title_prepared_superseded" && r["title_receipt_durable"]==true)
        );
        assert!(
            matches!(map.admit_title(&second.chat_id,&second.title_attempt_id,an,false).unwrap(),TitleAdmission::Refused(r) if r["state"]=="pending")
        );
        assert!(
            matches!(map.admit_title(&second.chat_id,&second.title_attempt_id,bn,false).unwrap(),TitleAdmission::Start(i,n) if i==second && n==bn)
        );
        assert!(map.title_pending());
        assert_eq!(map.activation_status()["activation_idle"], false);
        assert_eq!(
            map.prepare_title(&third).unwrap()["error"],
            "title_metadata_busy"
        );
        assert_eq!(map.prepare_title(&other).unwrap()["state"], "prepared");
        assert!(
            matches!(map.admit_title(&second.chat_id,&second.title_attempt_id,bn,false).unwrap(),TitleAdmission::Existing(_,_,r) if r["state"]=="pending")
        );
        assert_eq!(
            ResponseThreadMap::activation_check(&dir, "127.0.0.1:1").unwrap()["native_pending"],
            1
        );
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert!(map.title_pending());
        assert_eq!(
            map.prepare_title(&third).unwrap()["error"],
            "title_metadata_busy"
        );
        assert!(
            matches!(map.admit_title(&second.chat_id,&second.title_attempt_id,bn,true).unwrap(),TitleAdmission::Existing(_,_,r) if r["state"]=="pending")
        );
        let mut terminal = json!({"state":"ok","chat_id":second.chat_id,"title_attempt_id":second.title_attempt_id,"title_nonce":an,"title_effect_settled":true,"title_verified":true,"identity_verified":true,"title":second.title,"account_id":"account-fixture","user_id":"user-fixture","gizmo_id":null});
        assert_eq!(
            map.settle_title(&second, bn, terminal.clone()).unwrap()["state"],
            "pending"
        );
        terminal["title_nonce"] = json!(bn);
        terminal["user_id"] = json!("wrong-user");
        assert_eq!(
            map.settle_title(&second, bn, terminal.clone()).unwrap()["state"],
            "pending"
        );
        terminal["user_id"] = json!("user-fixture");
        let done = map.settle_title(&second, bn, terminal).unwrap();
        assert_eq!(done["title_receipt_durable"], true);
        assert!(!map.title_pending());
        let d = map.prepare_title(&third).unwrap();
        let dn = d["title_nonce"].as_str().unwrap();
        assert!(
            matches!(map.admit_title(&third.chat_id,&third.title_attempt_id,dn,true).unwrap(),TitleAdmission::Existing(_,_,r) if r["error"]=="title_prepared_retired" && r["pre_dispatch"]==true)
        );
        assert!(
            matches!(map.admit_title(&third.chat_id,&third.title_attempt_id,dn,false).unwrap(),TitleAdmission::Existing(_,_,r) if r["error"]=="title_prepared_retired")
        );
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert!(
            matches!(map.admit_title(&second.chat_id,&second.title_attempt_id,bn,false).unwrap(),TitleAdmission::Existing(_,_,r) if r==done)
        );
        assert_eq!(
            ResponseThreadMap::activation_check(&dir, "127.0.0.1:1").unwrap()["native_pending"],
            0
        );
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn activation_probe_is_read_only_and_commit_fences_unresolved_state() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("activation-owner-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let state = dir.join("state");
        let absent = ResponseThreadMap::activation_check(&state, "127.0.0.1:1").unwrap();
        assert_eq!(absent["disk_schema"], 0);
        assert!(absent["state_digest"].is_null());
        assert!(!state.exists());
        crate::config::ensure_private_dir(&state).unwrap();
        let path = state.join("response_threads.json");
        let raw = br#"{"schema_version":3,"entries":[]}"#;
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap()
            .write_all(raw)
            .unwrap();
        let before = ResponseThreadMap::activation_check(&state, "127.0.0.1:1").unwrap();
        assert_eq!(before["disk_schema"], 3);
        assert_eq!(before["writer_schema"], 4);
        assert_eq!(fs::read(&path).unwrap(), raw);
        let mut map = ResponseThreadMap::open(&state)
            .unwrap()
            .with_activation_lock(&dir)
            .unwrap();
        assert_eq!(
            ResponseThreadMap::activation_check(&state, "127.0.0.1:1").unwrap(),
            before
        );
        let image = dir.join("candidate");
        fs::write(&image, b"fixture executable").unwrap();
        let current = dir.join("current");
        symlink(&image, &current).unwrap();
        let marker = dir.join("active-generation.json");
        let image_digest = "b".repeat(64);
        map.activation_commit = Some(ActivationCommit {
            path: marker.clone(),
            executable: image.canonicalize().unwrap(),
            current: current.clone(),
            previous: dir.join("previous"),
            version: "candidate".into(),
            image_digest: image_digest.clone(),
            state_identity: before["state_identity"].as_str().unwrap().into(),
        });
        // Supervisor death before the receipt is committed does not open admission.
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        let mut receipt = json!({"component":"providers/chatgpt","component_version":"candidate",
            "component_sha256":image_digest,"state_identity":before["state_identity"],
            "writer_schema":4,"activation_fence_version":2,"phase":"committed",
            "activation_id":"0123456789abcdef0123456789abcdef",
            "rollback_version":null,"rollback_sha256":null});
        let write_marker = |receipt: &Value| {
            let mut f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(&marker)
                .unwrap();
            f.write_all(receipt.to_string().as_bytes()).unwrap();
        };
        receipt["component_sha256"] = json!("a".repeat(64));
        write_marker(&receipt);
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        receipt["component_sha256"] = json!("b".repeat(64));
        receipt["state_identity"] = json!("c".repeat(64));
        write_marker(&receipt);
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        receipt["state_identity"] = before["state_identity"].clone();
        receipt["phase"] = json!("pending");
        write_marker(&receipt);
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        receipt["phase"] = json!("committed");
        receipt["rollback_version"] = json!("rollback-fixture");
        receipt["rollback_sha256"] = json!("d".repeat(64));
        write_marker(&receipt);
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        symlink("generations/rollback-fixture", dir.join("previous")).unwrap();
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        let rollback = dir.join("generations/rollback-fixture");
        fs::create_dir_all(&rollback).unwrap();
        let executable = rollback.join("chatgpt-provider");
        fs::write(&executable, b"compatible fixture").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let permit = map.activation_permit().unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(map.activation_lock.as_ref().unwrap())
            .unwrap();
        assert_ne!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        drop(permit);
        assert_eq!(
            unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(map.activation_status()["activation_fenced"], true);
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_in_progress"
        );
        assert_eq!(fs::read(&path).unwrap(), raw);
        drop(lock);
        assert!(map.activation_permit().is_ok());
        let a = admission("lane-fixture", None);
        map.reserve_native(a.clone()).unwrap();
        let upgraded = ResponseThreadMap::activation_check(&state, "127.0.0.1:1").unwrap();
        assert_eq!(upgraded["disk_schema"], 4);
        assert_ne!(upgraded["state_digest"], before["state_digest"]);
        assert_eq!(upgraded["native_pending"], 1);
        assert_eq!(map.activation_status()["activation_idle"], false);
        assert!(map.native_admission(&a.lane_id).is_some());
        fs::remove_file(&current).unwrap();
        symlink(dir.join("different-image"), &current).unwrap();
        assert_eq!(
            map.activation_permit().unwrap_err().code,
            "provider_activation_uncommitted"
        );
        drop(map);
        let reopened = ResponseThreadMap::open(&state).unwrap();
        assert!(reopened.native_admission(&a.lane_id).is_some());
        drop(reopened);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_selection_store_migrates_v3_and_preserves_original_response_prefix() {
        let dir = std::env::temp_dir().join(format!("native-owner-{}", random_hex(8).unwrap()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("response_threads.json");
        let old = ThreadEntry {
            chat_id: "chat-fixture".into(),
            account_id: Some("account-fixture".into()),
            project_id: Some("g-p-fixture".into()),
            input_len: 7,
            prefix_sha256: [17; 32],
            native: Some(ThreadBinding {
                response_id: "resp-old".into(),
                remote_head: Some("head-old".into()),
                request_input_len: 6,
                request_input_sha256: [13; 32],
                output_unavailable: false,
            }),
        };
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        f.write_all(
            &serde_json::to_vec(&json!({"schema_version":3,"entries":[["session:old",old]]}))
                .unwrap(),
        )
        .unwrap();
        f.sync_all().unwrap();
        drop(f);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert!(map.native_bindings("chat-fixture").unwrap().is_empty());
        assert!(
            ResponseThreadMap::open(&dir).is_err(),
            "single private writer"
        );
        let latest = receipt("lane-new", "head-new", "future-power");
        let late = receipt("lane-old", "head-old", "max");
        record_fixture(&map, late.clone()).unwrap();
        record_fixture(&map, latest.clone()).unwrap();
        map.record_native(late.clone(), None).unwrap();
        assert_eq!(map.native_bindings("chat-fixture").unwrap().len(), 2);
        let after = map.get("session:old").unwrap();
        assert_eq!(
            serde_json::to_value(after).unwrap(),
            serde_json::to_value(old).unwrap()
        );
        drop(map);
        let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(disk["schema_version"], 4);
        assert_eq!(disk["native_selections"].as_array().unwrap().len(), 2);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(map.native_receipt("lane-new"), Some(latest.clone()));
        assert_eq!(map.native_receipt("lane-old"), Some(late.clone()));
        let changed = receipt("lane-conflict", "head-new", "different-power");
        assert_eq!(
            record_fixture(&map, changed).unwrap_err().code,
            "native_selection_receipt_conflict"
        );
        assert!(map.native_receipt("lane-new").unwrap().conflicted);
        assert!(map.native_receipt("lane-conflict").unwrap().conflicted);
        assert_eq!(
            map.native_bindings("chat-fixture").unwrap(),
            vec![late.value()]
        );
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert!(map.native_receipt("lane-new").unwrap().conflicted);
        assert_eq!(
            map.native_bindings("chat-fixture").unwrap(),
            vec![late.value()]
        );
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_admission_survives_failed_storage_and_both_settlement_orders() {
        let dir = std::env::temp_dir().join(format!("native-admission-{}", random_hex(8).unwrap()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("response_threads.json");
        let saved = dir.join("response_threads.fixture-saved");
        let key = "session:fixture";
        let entry = |lane: &str, head: &str| ThreadEntry {
            chat_id: "chat-fixture".into(),
            account_id: Some("account-fixture".into()),
            project_id: Some("g-p-fixture".into()),
            input_len: 1,
            prefix_sha256: [7; 32],
            native: Some(ThreadBinding {
                response_id: lane.into(),
                remote_head: Some(head.into()),
                request_input_len: 1,
                request_input_sha256: [7; 32],
                output_unavailable: true,
            }),
        };
        let a = admission("resp-a", Some(key));
        let r = receipt("resp-a", "head-a", "max");
        let map = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        map.reserve_native(a.clone()).unwrap();
        assert_eq!(
            map.reserve_native(a.clone()).unwrap_err().code,
            "native_reconciliation_required"
        );
        // A failed prepare write never authorizes an effect.
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            map.prepare_native(&a.lane_id, &a.nonce, prepared(&r))
                .unwrap_err()
                .code,
            "response_thread_map_write"
        );
        assert!(map.native_admission(&a.lane_id).unwrap().prepared.is_none());
        fs::remove_dir(&path).unwrap();
        fs::rename(&saved, &path).unwrap();
        assert!(
            map.record_native(r.clone(), Some(&a.nonce)).is_err(),
            "unprepared cannot settle"
        );
        map.prepare_native(&a.lane_id, &a.nonce, prepared(&r))
            .unwrap();
        let mut a = a;
        a.prepared = Some(prepared(&r));
        let mut changed = prepared(&r);
        changed.parent_id = "changed".into();
        assert!(map.prepare_native(&a.lane_id, &a.nonce, changed).is_err());
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            map.record_native(r.clone(), Some(&a.nonce))
                .unwrap_err()
                .code,
            "response_thread_map_write"
        );
        assert_eq!(
            map.record([(key.to_owned(), entry("resp-a", "head-a"))])
                .unwrap_err()
                .code,
            "response_thread_map_write"
        );
        assert_eq!(map.native_admission("resp-a"), Some(a.clone()));
        fs::remove_dir(&path).unwrap();
        fs::rename(&saved, &path).unwrap();
        drop(map);
        let map = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        assert_eq!(map.native_admission("resp-a"), Some(a.clone()));
        assert!(matches!(map.lease(key),Err(e) if e.code=="native_reconciliation_required"));
        assert!(map
            .reserve_native(admission("different-lane", Some(key)))
            .is_err());
        assert!(map
            .reserve_native(admission("different-chat-control", None))
            .is_err());
        let mut wrong = NativeRejection::from_value(
            &a,
            &json!({"state":"error","error":"fixture_rejection","pre_dispatch":true}),
        )
        .unwrap();
        wrong.nonce = random_hex(16).unwrap();
        assert!(map.reject_native(wrong).is_err());
        assert!(map.native_admission("resp-a").is_some());
        assert_eq!(
            map.record_native(r.clone(), Some("wrong-nonce"))
                .unwrap_err()
                .code,
            "native_selection_receipt_unadmitted"
        );
        map.record_native(r.clone(), Some(&a.nonce)).unwrap();
        assert!(map.native_admission("resp-a").is_some());
        assert!(map
            .reject_native(
                NativeRejection::from_value(
                    &a,
                    &json!({"state":"error","error":"fixture_rejection","pre_dispatch":true})
                )
                .unwrap()
            )
            .is_err());
        assert!(matches!(map.lease(key),Err(e) if e.code=="native_reconciliation_required"));
        map.record([(key.to_owned(), entry("resp-a", "head-a"))])
            .unwrap();
        assert!(map.native_admission("resp-a").is_none());
        assert!(map.reserve_native(a).is_err());
        let mut b = admission("resp-b", Some(key));
        map.reserve_native(b.clone()).unwrap();
        let pr = prepared(&receipt("resp-b", "head-b", "future-power"));
        map.prepare_native(&b.lane_id, &b.nonce, pr.clone())
            .unwrap();
        b.prepared = Some(pr);
        map.record([(key.to_owned(), entry("resp-b", "head-b"))])
            .unwrap();
        assert!(map.native_admission("resp-b").is_some());
        assert!(map.reserve_native(admission("resp-c", Some(key))).is_err());
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(map.native_admission("resp-b"), Some(b.clone()));
        map.record_native(receipt("resp-b", "head-b", "future-power"), Some(&b.nonce))
            .unwrap();
        assert!(map.native_admission("resp-b").is_none());
        assert_eq!(map.get(key).unwrap().native.unwrap().response_id, "resp-b");
        let c = admission("pre-effect", None);
        map.reserve_native(c.clone()).unwrap();
        let rejected =
            NativeRejection::from_value(&c, &json!({"state":"stopped","pre_dispatch":true}))
                .unwrap();
        // A storage failure cannot release the reservation or publish proof.
        fs::rename(&path, &saved).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            map.reject_native(rejected.clone()).unwrap_err().code,
            "response_thread_map_write"
        );
        assert!(map.native_admission(&c.lane_id).is_some());
        assert!(map.native_rejection(&c.lane_id).unwrap().is_none());
        fs::remove_dir(&path).unwrap();
        fs::rename(&saved, &path).unwrap();
        assert_eq!(map.reject_native(rejected.clone()).unwrap(), rejected);
        assert_eq!(map.reject_native(rejected.clone()).unwrap(), rejected);
        assert!(map.native_admission(&c.lane_id).is_none());
        assert_eq!(
            map.native_rejection(&c.lane_id).unwrap(),
            Some(rejected.clone())
        );
        assert!(map.reserve_native(c.clone()).is_err());
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(map.native_rejection(&c.lane_id).unwrap(), Some(rejected));
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_recovery_disposes_original_input_without_overwriting_live_projection() {
        let dir = std::env::temp_dir().join(format!("native-recovered-{}", random_hex(8).unwrap()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let map = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let key = "session:recovery";
        let lease = map.lease(key).unwrap();
        let mut a = admission("recover-success", Some(key));
        a.chat_id = None;
        let r = receipt(&a.lane_id, "head-success", "max");
        map.reserve_native(a.clone()).unwrap();
        map.prepare_native(&a.lane_id, &a.nonce, prepared(&r))
            .unwrap();
        map.observe_native_identity(&a.lane_id, &a.nonce, Some("chat-fixture"), false)
            .unwrap();
        assert!(map
            .observe_native_identity(&a.lane_id, &a.nonce, Some("wrong-chat"), false)
            .is_err());
        map.reconcile_native(r.clone(), Some(&a.nonce)).unwrap();
        assert!(
            map.get(key).is_none(),
            "do not replace active output projection"
        );
        assert!(map.native_admission(&a.lane_id).is_some());
        drop(lease);
        drop(map);
        let map = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        map.reconcile_native(r.clone(), None).unwrap();
        let recovered = map.get(key).unwrap();
        assert_eq!(recovered.prefix_sha256, [7; 32]);
        assert_eq!(recovered.input_len, 1);
        assert!(recovered.native.unwrap().output_unavailable);
        assert!(map.native_admission(&a.lane_id).is_none());
        for (lane, outcome) in [
            ("recover-failed", NativeOutcome::Failed),
            ("recover-stopped", NativeOutcome::Stopped),
        ] {
            let a = admission(lane, Some(key));
            let mut r = receipt(lane, lane, "max");
            r.outcome = outcome;
            r.message_id = None;
            map.reserve_native(a.clone()).unwrap();
            map.prepare_native(lane, &a.nonce, prepared(&r)).unwrap();
            assert!(
                map.record_native(r.clone(), Some(&a.nonce)).is_err(),
                "local terminal callback is not remote effect proof"
            );
            if outcome == NativeOutcome::Stopped {
                assert!(map.reconcile_native(r.clone(), Some(&a.nonce)).is_err());
                map.observe_native_identity(lane, &a.nonce, Some("chat-fixture"), true)
                    .unwrap();
            }
            map.reconcile_native(r.clone(), Some(&a.nonce)).unwrap();
            assert!(map.native_admission(lane).is_none());
            assert_eq!(map.native_receipt(lane), Some(r));
            assert_eq!(map.get(key).unwrap().native.unwrap().response_id, lane);
            assert!(
                map.reserve_native(a).is_err(),
                "terminal effect does not permit original lane replay"
            );
        }
        assert_eq!(
            map.native_bindings("chat-fixture").unwrap(),
            vec![r.value()]
        );
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(
            map.native_receipt("recover-stopped").unwrap().outcome,
            NativeOutcome::Stopped
        );
        assert_eq!(
            map.native_receipt("recover-failed").unwrap().outcome,
            NativeOutcome::Failed
        );
        assert!(map.get(key).unwrap().native.unwrap().output_unavailable);
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn native_selection_receipt_requires_successful_exact_shape() {
        let original = receipt("lane", "head", "future-power").value();
        for (path, value) in [
            ("/state", json!("error")),
            ("/generating", json!(true)),
            ("/selection_settled", json!(false)),
            ("/remote_head", json!(null)),
            ("/selection/scope", json!("picker")),
            ("/selection/picker_verified", json!(true)),
            ("/selection/account_id", json!("")),
            ("/selection/catalog_scope", json!("chat")),
            ("/selection/model", json!("chatgpt-follow-latest")),
            ("/selection/thinking_effort", json!(123)),
        ] {
            let mut bad = original.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(NativeTurnReceipt::from_value(&bad).is_none(), "{path}");
        }
        let mut missing = original.clone();
        missing["selection"]
            .as_object_mut()
            .unwrap()
            .remove("thinking_effort");
        assert!(NativeTurnReceipt::from_value(&missing).is_none());
        missing["selection"]["thinking_effort"] = Value::Null;
        assert!(NativeTurnReceipt::from_value(&missing)
            .unwrap()
            .selection
            .thinking_effort
            .is_none());
    }
}
