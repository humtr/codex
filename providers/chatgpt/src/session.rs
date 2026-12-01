//! Lightweight persistent Responses session store (`response_threads.json`),
//! per-session single-flight leasing, original project operations, and active MCP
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
pub const THREAD_SCHEMA_VERSION: u32 = 9;
pub const ACTIVATION_FENCE_VERSION: u32 = 3;
mod activation_cutoff;
pub use activation_cutoff::CutoffAction;
mod undispatched_context;
pub use undispatched_context::UndispatchedContext;
const MAX_ORIGINAL_OPERATIONS: usize = 4096;
const MAX_CURRENT_BINDINGS: usize = 4096;
const MAX_STATE_BYTES: usize = 32 * 1024 * 1024;
const MAX_ORIGINAL_OUTPUT: usize = 32 * 1024;
const MAX_FULL_ORIGINAL_OUTPUTS: usize = 128;
const MAX_ORIGINAL_ATTEMPTS: usize = 8;
const CONNECTOR_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadBinding {
    pub response_id: String,
    #[serde(default)]
    pub lane_id: Option<String>,
    #[serde(default)]
    pub remote_head: Option<String>,
    #[serde(default)]
    pub request_input_len: usize,
    #[serde(default)]
    pub request_input_sha256: [u8; 32],
    #[serde(default)]
    pub output_unavailable: bool,
}

impl ThreadBinding {
    pub fn original_lane(&self) -> &str {
        self.lane_id.as_deref().unwrap_or(&self.response_id)
    }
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
type NativeHeadKey<'a> = (&'a str, Option<&'a str>, &'a str, Option<&'a str>, &'a str);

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

    fn head_key(&self) -> NativeHeadKey<'_> {
        (
            &self.selection.account_id,
            self.selection.user_id.as_deref(),
            &self.chat_id,
            self.selection.project_id.as_deref(),
            &self.remote_head,
        )
    }
    fn same_head(&self, other: &Self) -> bool {
        self.head_key() == other.head_key()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeInputIdentity {
    pub id: String,
    pub role: String,
}
impl NativeInputIdentity {
    pub fn candidate_inputs(messages: &[Value]) -> Result<Vec<Self>> {
        let inputs: Vec<_> = messages
            .iter()
            .map(|m| {
                Some(Self {
                    id: native_token(&m["id"])?,
                    role: m["role"].as_str()?.to_owned(),
                })
            })
            .collect::<Option<_>>()
            .ok_or_else(original_pending)?;
        if !Self::valid_batch(&inputs) {
            return Err(original_pending());
        }
        Ok(inputs)
    }
    fn valid_batch(inputs: &[Self]) -> bool {
        !inputs.is_empty()
            && inputs.len() <= 64
            && inputs.iter().enumerate().all(|(i, m)| {
                crate::producer::token(&m.id)
                    && matches!(m.role.as_str(), "user" | "developer")
                    && !inputs[..i].iter().any(|old| old.id == m.id)
            })
    }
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

    pub fn matches_receipt(&self, r: &NativeTurnReceipt) -> bool {
        self.lane_id == r.lane_id
            && !self.temporary
            && self.chat_id.as_ref().is_none_or(|c| c == &r.chat_id)
            && self
                .prepared
                .as_ref()
                .is_some_and(|p| p.selection == r.selection)
            && self.accepts_selection(&r.selection)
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
/// Retained positive completion of an isolated temporary native effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeTemporaryCompletion {
    pub lane_id: String,
    pub nonce: String,
    pub chat_id: Option<String>,
    pub prepared: NativePrepared,
}
impl NativeTemporaryCompletion {
    pub fn from_value(v: &Value) -> Option<Self> {
        if v["temporary"] != true
            || v["dispatched"] != true
            || v["completed"] != true
            || v["generating"] != false
            || v["stopped"] != false
            || v["failed"] != false
        {
            return None;
        }
        let nonce = native_token(&v["nonce"])?;
        if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self {
            lane_id: native_token(&v["lane_id"])?,
            nonce,
            chat_id: nullable_native_token(v.get("chat_id"))?,
            prepared: NativePrepared::from_value(&v["prepared"])?,
        })
    }
    pub fn matches_admission(&self, a: &NativeAdmission) -> bool {
        self.lane_id == a.lane_id
            && self.nonce == a.nonce
            && a.temporary
            && !a.stop_confirmed
            && a.chat_id
                .as_ref()
                .is_none_or(|c| self.chat_id.as_ref() == Some(c))
            && a.prepared.as_ref() == Some(&self.prepared)
            && a.accepts_selection(&self.prepared.selection)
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
            || [
                ("expected_account_id", json!(admission.expected_account_id)),
                ("expected_user_id", json!(admission.expected_user_id)),
                ("project_id", json!(admission.expected_project_id)),
                ("strict_project", json!(admission.strict_project)),
            ]
            .iter()
            .any(|(k, expected)| value.get(k).is_some_and(|v| v != expected))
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

    fn contradicts_accepted(&self, a: &NativeAdmission, original: &OriginalOperation) -> bool {
        let mut initial = a.clone();
        if let Some(intent) = &original.intent {
            initial.chat_id = intent.prior.as_ref().map(|p| p.chat_id.clone());
        }
        self.matches_admission(&initial) || self.matches_admission(a)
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
    pub conflicted: bool,
    pub continuation_unavailable: bool,
    pub continuation_blocks_projection: bool,
    pub archived_attempt: Option<NativeAdmission>,
    pub rejection: Option<NativeRejection>,
    pub receipt: Option<NativeTurnReceipt>,
    pub admission: Option<NativeAdmission>,
    pub temporary_completed: Option<NativeAdmission>,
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

/// The Responses original-operation identity belongs to this same private
/// state owner. Output retention is independent of identity retention.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalOperation {
    request: crate::producer::OriginalRequest,
    response_id: String,
    lane_id: String,
    #[serde(default)]
    covered: Vec<crate::producer::CoveredItem>,
    base: Option<[u8; 32]>,
    adopted_from: Option<String>,
    owner: crate::project::OwnerIdentity,
    // Legacy v5 originals have no frozen intent. They remain historical
    // claims, not authority to resume a missing phase.
    #[serde(default)]
    intent: Option<OriginalIntent>,
    #[serde(default)]
    temporary_completed: Option<String>,
    // Completed or positively rejected native attempts retain their exact
    // original nonce, scope, preparation and assigned identity. No payload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attempts: Vec<NativeAdmission>,
    /// None until the exact destination is resolved; Some(None) is an
    /// explicitly admitted unscoped/temporary destination.
    project: Option<OriginalProject>,
    result: Option<OriginalResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalIntent {
    pub project_scope: crate::producer::ProjectScope,
    pub prior: Option<OriginalHead>,
    pub input: Option<NativeResponseInput>,
    pub parent: String,
    pub candidate_digest: [u8; 32],
    pub candidate_inputs: Vec<NativeInputIdentity>,
    pub evidence_digest: Option<[u8; 32]>,
    pub physical_rollout: Option<crate::producer::PhysicalRollout>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub temporary: bool,
}
impl OriginalIntent {
    fn valid(&self) -> bool {
        self.project_scope.valid()
            && crate::producer::token(&self.parent)
            && NativeInputIdentity::valid_batch(&self.candidate_inputs)
            && !self.candidate_inputs.iter().any(|i| i.id == self.parent)
            && self
                .prior
                .as_ref()
                .is_none_or(|p| p.valid() && p.head == self.parent)
            && self.input.as_ref().is_none_or(|i| i.len <= 1_048_576)
            && self
                .physical_rollout
                .as_ref()
                .is_none_or(|p| p.path.is_absolute() && self.evidence_digest.is_some())
            && self.cwd.as_ref().is_none_or(|c| {
                c.starts_with('/') && c.len() <= 4096 && !c.chars().any(char::is_control)
            })
            && [&self.model, &self.effort].iter().all(|v| {
                v.as_ref()
                    .is_none_or(|v| !v.trim().is_empty() && v.len() <= 128)
            })
            && (!self.temporary
                || (self.prior.is_none()
                    && self.input.is_none()
                    && self.project_scope == crate::producer::ProjectScope::Unscoped))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalHead {
    chat_id: String,
    lane_id: String,
    head: String,
    response_id: String,
    prefix: NativeResponseInput,
}
impl OriginalHead {
    pub fn from_entry(entry: &ThreadEntry) -> Result<Self> {
        let native = entry.native.as_ref().ok_or_else(original_pending)?;
        let head = Self {
            chat_id: entry.chat_id.clone(),
            lane_id: native.original_lane().to_owned(),
            head: native.remote_head.clone().ok_or_else(original_pending)?,
            response_id: native.response_id.clone(),
            prefix: NativeResponseInput {
                len: entry.input_len,
                digest: entry.prefix_sha256,
            },
        };
        if !head.valid() {
            return Err(original_pending());
        }
        Ok(head)
    }
    fn valid(&self) -> bool {
        [&self.chat_id, &self.lane_id, &self.head, &self.response_id]
            .into_iter()
            .all(|v| crate::producer::token(v))
    }
    fn matches(&self, entry: &ThreadEntry) -> bool {
        Self::from_entry(entry).as_ref().is_ok_and(|e| e == self)
    }
}
pub struct OriginalResume {
    pub response_id: String,
    pub lane_id: String,
    pub parent: String,
    pub inputs: Vec<NativeInputIdentity>,
}
fn original_conflict() -> ProviderError {
    ProviderError::unavailable(
        "original_operation_conflict",
        "original native evidence is contradictory",
    )
}
fn continuation_unavailable() -> ProviderError {
    ProviderError::unavailable(
        "original_continuation_unavailable",
        "known contradictory predecessor fences further native effects",
    )
}
fn original_pending() -> ProviderError {
    ProviderError::unavailable(
        "native_reconciliation_required",
        "original operation has no published disposition",
    )
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalProject {
    project_id: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginalResult {
    public_digest: Option<[u8; 32]>,
    compaction_summary_digest: Option<[u8; 32]>,
    public_response: Option<Value>,
    disposition: OriginalDisposition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OriginalDisposition {
    Settled,
    ProjectionUnavailable,
    NativeRejected,
    NativeFailed,
    NativeStopped,
    TemporaryUnavailable,
}
impl OriginalResult {
    fn unavailable(disposition: OriginalDisposition) -> Self {
        Self {
            public_digest: None,
            compaction_summary_digest: None,
            public_response: None,
            disposition,
        }
    }
    fn response(&self) -> Result<Option<Value>> {
        match self.disposition {
            OriginalDisposition::NativeRejected => Err(ProviderError::unavailable(
                "original_native_rejected",
                "the original native attempt was positively rejected",
            )),
            OriginalDisposition::NativeFailed => Err(ProviderError::unavailable(
                "original_native_failed",
                "the original native effect failed",
            )),
            OriginalDisposition::NativeStopped => Err(ProviderError::unavailable(
                "original_native_stopped",
                "the original native effect stopped",
            )),
            _ => self.public_response.clone().map(Some).ok_or_else(|| {
                ProviderError::unavailable(
                    "original_output_unavailable",
                    "original operation is retained but its public response is unavailable",
                )
            }),
        }
    }
}
impl OriginalOperation {
    // The frozen current lane has not crossed Native admission. Archived
    // rejected attempts do not change the phase of a newly reserved retry.
    fn is_pre_native(&self, data: &ThreadFile) -> bool {
        self.intent.is_some()
            && self.result.is_none()
            && self.temporary_completed.is_none()
            && !self.attempts.iter().any(|a| a.lane_id == self.lane_id)
            && !data
                .native_admissions
                .iter()
                .any(|a| a.lane_id == self.lane_id)
            && !data
                .native_selections
                .iter()
                .any(|r| r.lane_id == self.lane_id)
            && !data
                .native_rejections
                .iter()
                .any(|r| r.lane_id == self.lane_id)
            && !data
                .native_conflicts
                .iter()
                .any(|r| r.lane() == self.lane_id)
    }

    fn owns_lane(&self, lane: &str) -> bool {
        self.lane_id == lane || self.attempts.iter().any(|a| a.lane_id == lane)
    }
    fn prior_prepared_selection(&self) -> Option<&NativeWireSelection> {
        self.attempts
            .iter()
            .filter(|a| a.lane_id != self.lane_id)
            .find_map(|a| a.prepared.as_ref().map(|p| &p.selection))
    }
    fn accepts_receipt(&self, r: &NativeTurnReceipt) -> bool {
        r.lane_id == self.lane_id
            && r.selection.account_id == self.owner.account_id
            && r.selection.user_id.as_deref() == Some(self.owner.user_id.as_str())
            && self
                .project
                .as_ref()
                .is_some_and(|p| p.project_id == r.selection.project_id)
            && self.intent.as_ref().is_none_or(|i| {
                !i.temporary && i.prior.as_ref().is_none_or(|p| p.chat_id == r.chat_id)
            })
    }
    fn retryable_rejection(&self, data: &ThreadFile) -> bool {
        self.intent.is_some()
            && self
                .result
                .as_ref()
                .is_some_and(|r| r.disposition == OriginalDisposition::NativeRejected)
            && self.attempts.len() < MAX_ORIGINAL_ATTEMPTS
            && self.attempts.iter().any(|a| a.lane_id == self.lane_id)
            && data.native_rejections.iter().any(|r| {
                r.lane_id == self.lane_id
                    && !r.stopped
                    && r.retry_after.is_none()
                    && matches!(
                        r.error.as_str(),
                        "native_selection_owner" | "native_preparation_unconfirmed"
                    )
            })
            && !data.original_conflicted(self)
            && !data
                .native_selections
                .iter()
                .any(|r| r.lane_id == self.lane_id)
            && !data
                .native_admissions
                .iter()
                .any(|a| a.lane_id == self.lane_id)
    }
    fn archive_attempt(
        &mut self,
        mut admission: NativeAdmission,
        assigned: Option<&str>,
    ) -> Result<()> {
        if let Some(chat) = assigned {
            if admission.chat_id.as_deref().is_some_and(|c| c != chat) {
                return Err(original_pending());
            }
            admission.chat_id = Some(chat.to_owned());
        }
        if let Some(old) = self
            .attempts
            .iter()
            .find(|a| a.lane_id == admission.lane_id)
        {
            if old.nonce != admission.nonce
                || old.prepared != admission.prepared
                || old.chat_id != admission.chat_id
            {
                return Err(original_pending());
            }
            return Ok(());
        }
        if self.attempts.len() >= MAX_ORIGINAL_ATTEMPTS {
            return Err(original_pending());
        }
        self.attempts.push(admission);
        Ok(())
    }
    fn matches_attempt(&self, a: &NativeAdmission) -> bool {
        self.intent.as_ref().is_some_and(|i| {
            self.project
                .as_ref()
                .is_some_and(|p| p.project_id == a.expected_project_id)
                && a.expected_account_id.as_deref() == Some(self.owner.account_id.as_str())
                && a.expected_user_id.as_deref() == Some(self.owner.user_id.as_str())
                && a.strict_project
                && a.temporary == i.temporary
                && a.source_chat.is_none()
                && i.prior
                    .as_ref()
                    .is_none_or(|p| a.chat_id.as_deref() == Some(p.chat_id.as_str()))
                && a.response_input == i.input
                && a.response_key.as_deref()
                    == i.input.as_ref().map(|_| self.request.thread_key.as_str())
                && a.prepared
                    .as_ref()
                    .is_none_or(|p| p.parent_id == i.parent && p.inputs == i.candidate_inputs)
        })
    }
    fn accepts_admission(&self, a: &NativeAdmission) -> bool {
        self.intent.as_ref().is_some_and(|i| {
            self.result.is_none()
                && self.temporary_completed.is_none()
                && self
                    .project
                    .as_ref()
                    .is_some_and(|p| p.project_id == a.expected_project_id)
                && a.expected_account_id.as_deref() == Some(self.owner.account_id.as_str())
                && a.expected_user_id.as_deref() == Some(self.owner.user_id.as_str())
                && a.strict_project
                && a.temporary == i.temporary
                && a.source_chat.is_none()
                && a.chat_id.as_deref() == i.prior.as_ref().map(|p| p.chat_id.as_str())
                && a.response_input == i.input
                && a.response_key.as_deref()
                    == i.input.as_ref().map(|_| self.request.thread_key.as_str())
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeTemporaryConflict {
    lane_id: String,
    nonce: String,
    chat_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum NativeConflict {
    Accepted(NativeTurnReceipt),
    Rejected {
        rejection: NativeRejection,
    },
    Temporary {
        temporary_completion: NativeTemporaryConflict,
    },
}
impl NativeConflict {
    fn lane(&self) -> &str {
        match self {
            Self::Accepted(r) => &r.lane_id,
            Self::Rejected { rejection } => &rejection.lane_id,
            Self::Temporary {
                temporary_completion,
            } => &temporary_completion.lane_id,
        }
    }
    fn affects(&self, receipt: &NativeTurnReceipt) -> bool {
        self.lane() == receipt.lane_id || matches!(self, Self::Accepted(r) if r.same_head(receipt))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadFile {
    schema_version: u32,
    entries: VecDeque<(String, ThreadEntry)>,
    #[serde(default)]
    originals: Vec<OriginalOperation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    producer_cohorts: Vec<crate::producer::ProducerCohort>,
    #[serde(default)]
    project_creates: Vec<crate::project::CreateRecord>,
    #[serde(default)]
    native_selections: VecDeque<NativeTurnReceipt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    native_conflicts: Vec<NativeConflict>,
    // A failed conflict write cannot re-enable a retry in this process.
    // The exact fact stays in this owner and is flushed on the next valid
    // update; never serialize a second ledger or claim durable recovery.
    #[serde(skip)]
    conflict_write_pending: bool,
    #[serde(default)]
    native_admissions: Vec<NativeAdmission>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    native_rejections: VecDeque<NativeRejection>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    title_attempts: VecDeque<TitleAttempt>,
}
// Disposable authorization view of the one owner's retained facts. Neither
// a second ledger nor a new head selector: no field is serialized, and no
// historical fact is changed. Build in bounded passes, not by recursively
// walking predecessors or scanning all history once per receipt.
type ConversationScope<'a> = (&'a str, &'a str, Option<&'a str>);

#[derive(Default)]
struct ContinuationFence<'a> {
    lanes: HashSet<&'a str>,
    threads: HashSet<&'a str>,
    raw_threads: HashSet<String>,
    scopes: HashMap<ConversationScope<'a>, HashSet<Option<&'a str>>>,
}
impl<'a> ContinuationFence<'a> {
    fn insert_thread(&mut self, key: &'a str) {
        self.threads.insert(key);
        if let Some(raw) = crate::producer::OriginalRequest::raw_id(key) {
            self.raw_threads.insert(raw);
        }
    }
    fn thread_fenced(&self, key: &str) -> bool {
        self.threads.contains(key)
            || (!self.raw_threads.is_empty()
                && crate::producer::OriginalRequest::raw_id(key)
                    .is_some_and(|id| self.raw_threads.contains(&id)))
    }
    fn insert_scope(&mut self, chat: &'a str, s: &'a NativeWireSelection) {
        self.scopes
            .entry((chat, &s.account_id, s.project_id.as_deref()))
            .or_default()
            .insert(s.user_id.as_deref());
    }
    fn scope_fenced(
        &self,
        chat: &str,
        account: &str,
        user: Option<&str>,
        project: Option<&str>,
    ) -> bool {
        self.scopes
            .get(&(chat, account, project))
            .is_some_and(|users| user.is_none() || users.contains(&None) || users.contains(&user))
    }
    fn receipt_fenced(&self, r: &NativeTurnReceipt) -> bool {
        self.lanes.contains(r.lane_id.as_str())
            || self.scope_fenced(
                &r.chat_id,
                &r.selection.account_id,
                r.selection.user_id.as_deref(),
                r.selection.project_id.as_deref(),
            )
    }
    fn prior_fenced(&self, data: &ThreadFile, p: &OriginalHead) -> bool {
        self.lanes.contains(p.lane_id.as_str())
            || (!self.scopes.is_empty()
                && data.native_selections.iter().any(|r| {
                    r.lane_id == p.lane_id
                        && r.chat_id == p.chat_id
                        && r.remote_head == p.head
                        && self.receipt_fenced(r)
                }))
    }
    fn original_fenced(&self, data: &ThreadFile, o: &OriginalOperation) -> bool {
        self.thread_fenced(&o.request.thread_key)
            || o.intent
                .as_ref()
                .and_then(|i| i.prior.as_ref())
                .is_some_and(|p| self.prior_fenced(data, p))
    }
    fn admission_fenced(
        &self,
        data: &ThreadFile,
        a: &NativeAdmission,
        preparing: Option<&NativeWireSelection>,
    ) -> bool {
        if self.lanes.contains(a.lane_id.as_str())
            || a.response_key
                .as_deref()
                .is_some_and(|key| self.thread_fenced(key))
            || (!self.lanes.is_empty()
                && data
                    .original_for_lane(&a.lane_id)
                    .is_some_and(|o| self.original_fenced(data, o)))
        {
            return true;
        }
        // Raw chat equality alone is not owner authority. At reservation
        // use only known account/project; at preparation use actual scope.
        let known = preparing.or(a.prepared.as_ref().map(|p| &p.selection));
        [a.chat_id.as_deref(), a.source_chat.as_deref()]
            .into_iter()
            .flatten()
            .any(|chat| {
                if let Some(s) = known {
                    self.scope_fenced(
                        chat,
                        &s.account_id,
                        s.user_id.as_deref(),
                        s.project_id.as_deref(),
                    )
                } else {
                    a.expected_account_id.as_deref().is_some_and(|account| {
                        (a.strict_project || a.expected_project_id.is_some())
                            && self.scope_fenced(
                                chat,
                                account,
                                a.expected_user_id.as_deref(),
                                a.expected_project_id.as_deref(),
                            )
                    })
                }
            })
    }
    fn lane_fenced(&self, data: &ThreadFile, lane: &str) -> bool {
        self.lanes.contains(lane)
            || (!self.lanes.is_empty()
                && (data
                    .original_for_lane(lane)
                    .is_some_and(|o| self.original_fenced(data, o))
                    || data
                        .native_admissions
                        .iter()
                        .find(|a| a.lane_id == lane)
                        .is_some_and(|a| self.admission_fenced(data, a, None))
                    || data
                        .native_selections
                        .iter()
                        .find(|r| r.lane_id == lane)
                        .is_some_and(|r| self.receipt_fenced(r))))
    }
}
impl ThreadFile {
    // Shared live/cold activation view. An inactive frozen pre-Native
    // reservation survives replacement without pretending it has a result.
    fn pending_effects(&self) -> usize {
        self.native_admissions.len()
            + self
                .originals
                .iter()
                .filter(|o| o.result.is_none() && !o.is_pre_native(self))
                .count()
            + self.project_creates.iter().filter(|r| !r.verified).count()
            + self
                .title_attempts
                .iter()
                .filter(|t| t.started && t.result.is_none())
                .count()
    }

    fn lane_fact_conflicted(&self, lane: &str) -> bool {
        self.native_conflicts.iter().any(|c| c.lane() == lane)
            || self.native_selections.iter().any(|r| {
                r.lane_id == lane
                    && (r.conflicted || self.native_conflicts.iter().any(|c| c.affects(r)))
            })
    }
    fn original_conflicted(&self, original: &OriginalOperation) -> bool {
        self.lane_fact_conflicted(&original.lane_id)
            || original
                .attempts
                .iter()
                .any(|a| self.lane_fact_conflicted(&a.lane_id))
    }
    fn original_for_lane(&self, lane: &str) -> Option<&OriginalOperation> {
        self.originals.iter().find(|o| o.owns_lane(lane))
    }
    fn lane_conflicted(&self, lane: &str) -> bool {
        self.lane_fact_conflicted(lane)
            || self
                .original_for_lane(lane)
                .is_some_and(|o| self.original_conflicted(o))
    }
    fn conflicted(&self, r: &NativeTurnReceipt) -> bool {
        r.conflicted
            || self.native_conflicts.iter().any(|c| c.affects(r))
            || self.lane_conflicted(&r.lane_id)
    }
    // Start from exact contradictory facts, then expand only the existing
    // same-logical and same-thread continuation relationships. Historical
    // contradiction identity remains solely in the methods above.
    fn continuation_fence(&self) -> ContinuationFence<'_> {
        let mut f = ContinuationFence::default();
        if self.native_conflicts.is_empty() && !self.native_selections.iter().any(|r| r.conflicted)
        {
            return f;
        }
        let mut heads = HashSet::new();
        for c in &self.native_conflicts {
            f.lanes.insert(c.lane());
            if let NativeConflict::Accepted(r) = c {
                heads.insert(r.head_key());
                f.insert_scope(&r.chat_id, &r.selection);
            }
        }
        for r in &self.native_selections {
            if r.conflicted || heads.contains(&r.head_key()) {
                f.lanes.insert(&r.lane_id);
            }
        }
        for o in &self.originals {
            if f.lanes.contains(o.lane_id.as_str())
                || o.attempts
                    .iter()
                    .any(|a| f.lanes.contains(a.lane_id.as_str()))
            {
                f.insert_thread(&o.request.thread_key);
                f.lanes.insert(&o.lane_id);
                f.lanes
                    .extend(o.attempts.iter().map(|a| a.lane_id.as_str()));
            }
        }
        // Legacy response bindings and admissions may establish the same
        // relationship even without a durable OriginalOperation record.
        for (key, entry) in &self.entries {
            if entry
                .native
                .as_ref()
                .is_some_and(|n| f.lanes.contains(n.original_lane()))
            {
                f.insert_thread(key);
            }
        }
        for a in &self.native_admissions {
            if f.lanes.contains(a.lane_id.as_str()) {
                if let Some(key) = a.response_key.as_deref() {
                    f.insert_thread(key);
                }
            }
        }
        for o in &self.originals {
            if f.thread_fenced(&o.request.thread_key) {
                f.lanes.insert(&o.lane_id);
                for a in &o.attempts {
                    f.lanes.insert(&a.lane_id);
                    if let Some(p) = &a.prepared {
                        for chat in [a.chat_id.as_deref(), a.source_chat.as_deref()]
                            .into_iter()
                            .flatten()
                        {
                            f.insert_scope(chat, &p.selection);
                        }
                    }
                }
            }
        }
        for (key, entry) in &self.entries {
            if f.thread_fenced(key) {
                if let Some(n) = &entry.native {
                    f.lanes.insert(n.original_lane());
                }
            }
        }
        for a in &self.native_admissions {
            if a.response_key
                .as_deref()
                .is_some_and(|key| f.thread_fenced(key))
            {
                f.lanes.insert(&a.lane_id);
            }
            if f.lanes.contains(a.lane_id.as_str()) {
                if let Some(p) = &a.prepared {
                    for chat in [a.chat_id.as_deref(), a.source_chat.as_deref()]
                        .into_iter()
                        .flatten()
                    {
                        f.insert_scope(chat, &p.selection);
                    }
                }
            }
        }
        for r in &self.native_selections {
            if f.lanes.contains(r.lane_id.as_str()) {
                f.insert_scope(&r.chat_id, &r.selection);
            }
        }
        f
    }

    fn thread_continuation_fenced(&self, key: &str) -> bool {
        self.continuation_fence().thread_fenced(key)
    }
    fn prior_continuation_fenced(&self, prior: &OriginalHead) -> bool {
        self.continuation_fence().prior_fenced(self, prior)
    }
    fn original_continuation_fenced(&self, o: &OriginalOperation) -> bool {
        self.continuation_fence().original_fenced(self, o)
    }
    fn admission_continuation_fenced(
        &self,
        a: &NativeAdmission,
        preparing: Option<&NativeWireSelection>,
    ) -> bool {
        self.continuation_fence()
            .admission_fenced(self, a, preparing)
    }
    fn lane_continuation_fenced(&self, lane: &str) -> bool {
        self.continuation_fence().lane_fenced(self, lane)
    }

    fn native_gate(
        &self,
        lane: &str,
        nonce: &str,
        preparing: Option<&NativeWireSelection>,
    ) -> Result<&NativeAdmission> {
        let a = self
            .native_admissions
            .iter()
            .find(|a| a.lane_id == lane && a.nonce == nonce)
            .ok_or_else(original_pending)?;
        if self.lane_conflicted(lane) {
            return Err(original_conflict());
        }
        if self.admission_continuation_fenced(a, preparing) {
            return Err(continuation_unavailable());
        }
        Ok(a)
    }

    fn retain_conflict(&mut self, conflict: NativeConflict) -> Result<bool> {
        if self.native_conflicts.contains(&conflict)
            || (self.original_for_lane(conflict.lane()).is_some()
                && self
                    .native_conflicts
                    .iter()
                    .any(|c| c.lane() == conflict.lane()))
        {
            return Ok(false);
        }
        let logical = self.original_for_lane(conflict.lane()).is_some();
        // At most one first contradiction per archived logical attempt.
        // Legacy receipt conflicts retain their existing independent bound;
        // the native lane quota plus receipt-free temporaries bound logical
        // facts separately, so a legacy conflict cannot exhaust their slots.
        if self.native_conflicts.len() >= MAX_ORIGINAL_OPERATIONS * 3
            || (!logical
                && self
                    .native_conflicts
                    .iter()
                    .filter(|c| self.original_for_lane(c.lane()).is_none())
                    .count()
                    >= MAX_ORIGINAL_OPERATIONS)
        {
            return Err(ProviderError::unavailable(
                "native_selection_store_full",
                "contradiction retention quota exhausted",
            ));
        }
        self.native_conflicts.push(conflict);
        if !logical {
            self.reserve_room()?;
        }
        Ok(true)
    }
    fn visible_receipt(&self, r: &NativeTurnReceipt) -> NativeTurnReceipt {
        let mut result = r.clone();
        result.conflicted = self.conflicted(r);
        result
    }
    // Reserve enough remaining bytes for bounded preparation, terminal
    // disposition and projection before admitting another possible effect.
    fn reserve_room(&self) -> Result<()> {
        let reserved = self
            .originals
            .iter()
            .flat_map(|o| o.attempts.iter())
            .filter(|a| !self.native_conflicts.iter().any(|c| c.lane() == a.lane_id))
            .count()
            * 4096
            + self.originals.iter().filter(|o| o.result.is_none()).count() * 65536
            + self.native_admissions.len() * 32768
            + self.project_creates.iter().filter(|r| !r.verified).count() * 4096
            + self
                .title_attempts
                .iter()
                .filter(|t| t.result.is_none())
                .count()
                * 8192;
        let used = serde_json::to_vec(self)
            .map_err(|e| ProviderError::internal("response_thread_map_encode", e.to_string()))?
            .len();
        if used.saturating_add(reserved) > MAX_STATE_BYTES {
            return Err(ProviderError::unavailable(
                "response_thread_map_full",
                "storage reservation cannot cover pending effects",
            ));
        }
        Ok(())
    }
}
impl Default for ThreadFile {
    fn default() -> Self {
        Self {
            schema_version: THREAD_SCHEMA_VERSION,
            entries: VecDeque::new(),
            originals: Vec::new(),
            producer_cohorts: Vec::new(),
            project_creates: Vec::new(),
            native_selections: VecDeque::new(),
            native_conflicts: Vec::new(),
            conflict_write_pending: false,
            native_admissions: Vec::new(),
            native_rejections: VecDeque::new(),
            title_attempts: VecDeque::new(),
        }
    }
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
                && v["activation_fence_version"] == ACTIVATION_FENCE_VERSION
        })
    }
}

type ProjectLocks = AsyncMutex<HashMap<(String, String, String), Arc<AsyncMutex<()>>>>;
#[derive(Default)]
pub struct ResponseThreadMap {
    data: Mutex<ThreadFile>,
    active: Mutex<HashSet<String>>,
    project_locks: ProjectLocks,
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
        if data.thread_continuation_fenced(key) {
            return Err(continuation_unavailable());
        }
        if data.native_admissions.iter().any(|a| {
            a.response_key.as_deref() == Some(key)
                && !data.entries.iter().any(|(k, e)| {
                    k == key
                        && e.native
                            .as_ref()
                            .is_some_and(|n| n.original_lane() == a.lane_id)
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

    /// Inspect the exact historical operation before any current owner read.
    /// A pending operation is not absence and never authorizes a second lane.
    #[cfg(test)]
    pub fn original_result(
        &self,
        request: &crate::producer::OriginalRequest,
    ) -> Result<Option<Value>> {
        self.inspect_original(request, false, None)
    }
    pub fn inspect_original(
        &self,
        request: &crate::producer::OriginalRequest,
        retry: bool,
        local_source: Option<&crate::producer::PhysicalRollout>,
    ) -> Result<Option<Value>> {
        // The same lease lock serializes recovery with the live Responses
        // projection. Never retire the live owner's still-pending result.
        let active = self.active.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread lease lock poisoned")
        })?;
        let mut answer = None;
        self.update(|data| {
            if data
                .originals
                .iter()
                .filter(|o| o.request.same_operation(request))
                .count()
                > 1
            {
                return Err(ProviderError::unavailable(
                    "original_operation_conflict",
                    "ambiguous legacy logical identity",
                ));
            }
            let Some(pos) = data.originals.iter().position(|o| {
                o.request.same_operation(request)
                    || (o.request.turn_key == request.turn_key
                        && o.request.purpose == request.purpose
                        && o.request.fingerprint == request.fingerprint)
            }) else {
                if data.thread_continuation_fenced(&request.thread_key)
                    || data.originals.iter().any(|o| {
                        o.request.same_thread(request)
                            && (!o.request.same_authority(request)
                                || (o.result.is_none()
                                    && o.undispatched_rejections(data).is_none()))
                    })
                {
                    return Err(original_pending());
                }
                if data.originals.iter().any(|o| {
                    o.request.turn_key == request.turn_key
                        && o.request.purpose != request.purpose
                        && !(matches!(
                            o.request.purpose,
                            crate::producer::Purpose::Ordinary
                                | crate::producer::Purpose::Compaction
                        ) && matches!(
                            request.purpose,
                            crate::producer::Purpose::Ordinary
                                | crate::producer::Purpose::Compaction
                        ))
                }) {
                    return Err(ProviderError::bad_request(
                        "original_operation_conflict",
                        "original purpose changed",
                    ));
                }
                if retry {
                    return Err(ProviderError::bad_request(
                        "original_retry_unavailable",
                        "no original operation to retry",
                    ));
                }
                return Ok(false);
            };
            let original = &data.originals[pos];
            // Compare against the current original under the same owner lock.
            // Another request may have created it after source access was read.
            // Never recover or publish a local result from a different or
            // unknown physical source, including an older logical alias.
            if local_source.is_some_and(|source| {
                original
                    .intent
                    .as_ref()
                    .and_then(|intent| intent.physical_rollout.as_ref())
                    .is_none_or(|frozen| !frozen.same_object(source))
            }) {
                return Err(ProviderError::unavailable(
                    "producer_local_stock_source_unavailable",
                    "original source identity is unavailable for local stock access",
                ));
            }
            if !original.request.matches_history(request) {
                return Err(ProviderError::bad_request(
                    "original_operation_conflict",
                    "original operation identity, authority or payload changed",
                ));
            }
            if data.original_conflicted(original) {
                return Err(ProviderError::unavailable(
                    "original_operation_conflict",
                    "original native evidence is contradictory",
                ));
            }
            if let Some(result) = &original.result {
                if retry && original.retryable_rejection(data) {
                    if data.original_continuation_fenced(original) {
                        return Err(continuation_unavailable());
                    }
                    if active.contains(&original.request.thread_key) {
                        return Err(original_pending());
                    }
                    return Ok(false);
                }
                answer = Some(result.clone());
                return Ok(false);
            }
            if active.contains(&original.request.thread_key) {
                return Err(original_pending());
            }
            let changed = Self::recover_original_at(data, pos)?;
            let original = &data.originals[pos];
            if let Some(result) = &original.result {
                answer = Some(result.clone());
                return Ok(changed);
            }
            // An exact retry can resume the pre-native phase ONLY when
            // the durable original was frozen by this writer. No admission
            // means the native boundary was never granted (or legacy/unknown).
            if original.is_pre_native(data) {
                if data.original_continuation_fenced(original) {
                    return Err(continuation_unavailable());
                }
                return Ok(changed);
            }
            Err(original_pending())
        })?;
        match answer {
            Some(result) => result.response(),
            None => Ok(None),
        }
    }

    // A committed native fact is sufficient to retire a lost projection,
    // not to invent its bytes. Retain a newer binding independently.
    fn recover_original_at(data: &mut ThreadFile, pos: usize) -> Result<bool> {
        let original = &data.originals[pos];
        if data.original_conflicted(original) {
            return Err(original_conflict());
        }
        if original.result.is_some() {
            return Ok(false);
        }
        let lane = original.lane_id.clone();
        let receipt = data
            .native_selections
            .iter()
            .find(|r| r.lane_id == lane)
            .cloned();
        let disposition = if data.native_rejections.iter().any(|r| r.lane_id == lane) {
            OriginalDisposition::NativeRejected
        } else if original.temporary_completed.is_some() {
            OriginalDisposition::TemporaryUnavailable
        } else if let Some(receipt) = &receipt {
            if data.conflicted(receipt) || !original.accepts_receipt(receipt) {
                return Err(original_pending());
            }
            let admission = data.native_admissions.iter().find(|a| a.lane_id == lane);
            let input = original
                .intent
                .as_ref()
                .and_then(|i| i.input.as_ref())
                .or_else(|| admission.and_then(|a| a.response_input.as_ref()));
            if let Some(input) = input.filter(|_| {
                !data.original_continuation_fenced(original)
                    && !data.lane_continuation_fenced(&lane)
            }) {
                let key = original.request.thread_key.clone();
                let current = data.entries.iter().position(|(k, _)| k == &key);
                let is_original = current
                    .is_some_and(|i| Self::response_matches_receipt(&data.entries[i].1, receipt));
                let is_prior = match (current, original.intent.as_ref()) {
                    (Some(i), Some(intent)) => intent
                        .prior
                        .as_ref()
                        .is_some_and(|p| p.matches(&data.entries[i].1)),
                    (None, Some(intent)) => intent.prior.is_none(),
                    // Legacy recovery retains a different existing binding
                    // without assuming whether it is newer or older.
                    (None, None) => admission.is_some(),
                    _ => false,
                };
                if !is_original && is_prior {
                    let entry = ThreadEntry {
                        chat_id: receipt.chat_id.clone(),
                        account_id: Some(receipt.selection.account_id.clone()),
                        project_id: receipt.selection.project_id.clone(),
                        input_len: input.len,
                        prefix_sha256: input.digest,
                        native: Some(ThreadBinding {
                            response_id: original.response_id.clone(),
                            lane_id: Some(lane.clone()),
                            remote_head: Some(receipt.remote_head.clone()),
                            request_input_len: input.len,
                            request_input_sha256: input.digest,
                            output_unavailable: true,
                        }),
                    };
                    if let Some(i) = current {
                        data.entries.remove(i);
                    }
                    if data.entries.len() >= MAX_CURRENT_BINDINGS {
                        return Err(ProviderError::unavailable(
                            "response_thread_map_full",
                            "current binding quota exhausted",
                        ));
                    }
                    data.entries.push_back((key, entry));
                }
            }
            match receipt.outcome {
                NativeOutcome::Settled => OriginalDisposition::ProjectionUnavailable,
                NativeOutcome::Failed => OriginalDisposition::NativeFailed,
                NativeOutcome::Stopped => OriginalDisposition::NativeStopped,
            }
        } else {
            return Ok(false);
        };
        data.originals[pos].result = Some(OriginalResult::unavailable(disposition));
        data.native_admissions.retain(|a| a.lane_id != lane);
        Ok(true)
    }

    /// Stable response/lane and prepared parent of an exact pre-native
    /// original. Call under its session lease; reserve_original rechecks
    /// all frozen authority before permitting the next phase.
    pub fn original_resume_ids(
        &self,
        request: &crate::producer::OriginalRequest,
        retry: bool,
    ) -> Result<Option<OriginalResume>> {
        let data = self.data.lock().map_err(|_| original_pending())?;
        let Some(o) = data
            .originals
            .iter()
            .find(|o| o.request.same_operation(request))
        else {
            return Ok(None);
        };
        if data.original_conflicted(o) {
            return Err(original_conflict());
        }
        if data.original_continuation_fenced(o) {
            return Err(continuation_unavailable());
        }
        if &o.request != request
            || !(o.is_pre_native(&data) || (retry && o.retryable_rejection(&data)))
        {
            return Err(original_pending());
        }
        let intent = o.intent.as_ref().ok_or_else(original_pending)?;
        Ok(Some(OriginalResume {
            response_id: o.response_id.clone(),
            lane_id: if retry && o.retryable_rejection(&data) {
                format!("lane_{}", random_hex(16)?)
            } else {
                o.lane_id.clone()
            },
            parent: intent.parent.clone(),
            inputs: intent.candidate_inputs.clone(),
        }))
    }

    fn adoption_prefix_for(
        data: &ThreadFile,
        request: &crate::producer::OriginalRequest,
        evidence: Option<&crate::producer::ProducerEvidence>,
    ) -> Result<Option<usize>> {
        use crate::producer::Purpose;
        let Some(last) = data
            .originals
            .iter()
            .rev()
            .find(|o| o.request.same_thread(request) && !o.request.same_operation(request))
        else {
            if evidence.is_some_and(|e| e.context_import.is_some()) {
                return Ok(None);
            }
            if request.purpose == Purpose::Compaction
                || evidence.is_some_and(|e| e.adoption.is_some())
            {
                return Err(ProviderError::unavailable(
                    "producer_compaction_adoption_required",
                    "no original source window is established",
                ));
            }
            return Ok(None);
        };
        if last.request.purpose == Purpose::Compaction {
            let e = evidence.ok_or_else(|| {
                ProviderError::unavailable(
                    "producer_compaction_adoption_required",
                    "persistent replacement lineage is required",
                )
            })?;
            let proof = e.adoption.as_ref().ok_or_else(|| {
                ProviderError::unavailable(
                    "producer_compaction_adoption_required",
                    "original compaction has not been adopted",
                )
            })?;
            if last.request.window.as_deref() != Some(&proof.previous_window)
                || request.window.as_deref() != Some(&proof.window)
                || last.response_id != proof.response_id
                || last.base != e.base
                || last
                    .result
                    .as_ref()
                    .and_then(|r| r.compaction_summary_digest)
                    != Some(proof.summary_digest)
                || proof.prefix_len == 0
            {
                return Err(ProviderError::unavailable(
                    "producer_compaction_adoption_required",
                    "replacement does not match the original compaction response and source window",
                ));
            }
            return Ok(Some(proof.prefix_len));
        }
        if last.request.window != request.window {
            let hydration = last.request.purpose == Purpose::Ordinary
                && request.purpose == Purpose::Ordinary
                && last.request.same_authority(request)
                && evidence.is_some_and(|evidence| {
                    request.window.as_deref() == Some(evidence.window.as_str())
                        && last
                            .request
                            .window
                            .as_deref()
                            .zip(
                                last.intent
                                    .as_ref()
                                    .and_then(|intent| intent.physical_rollout.as_ref()),
                            )
                            .is_some_and(|(previous, physical)| {
                                evidence.permits_hydration(previous, physical)
                            })
                });
            if !hydration {
                return Err(ProviderError::unavailable(
                    "producer_compaction_adoption_required",
                    "unadmitted context window change",
                ));
            }
            // No replacement-prefix permission: the ordinary complete prefix,
            // covered user, settled prior and exact Native head gates still run.
        }
        Ok(None)
    }
    pub fn compaction_adoption_prefix(
        &self,
        request: &crate::producer::OriginalRequest,
        evidence: Option<&crate::producer::ProducerEvidence>,
    ) -> Result<Option<usize>> {
        let data = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        Self::adoption_prefix_for(&data, request, evidence)
    }

    /// One explicit source transition admits historical context. It does
    /// not certify an earlier native attempt or synthesize its Original.
    fn context_import_admitted(
        data: &ThreadFile,
        request: &crate::producer::OriginalRequest,
        evidence: Option<(&crate::producer::ProducerEvidence, usize)>,
    ) -> bool {
        let Some((evidence, tail)) = evidence else {
            return false;
        };
        let Some(proof) = &evidence.context_import else {
            return false;
        };
        proof.prefix_len == tail
            && request.thread_key == format!("session:{}", proof.frontier.thread_id)
            && request.authority.as_ref().is_some_and(|authority| {
                data.producer_cohorts.iter().any(|cohort| {
                    &cohort.authority == authority && cohort.contexts.contains(&proof.frontier)
                })
            })
    }

    fn positive_binding_anchor(entry: &ThreadEntry) -> Option<OriginalHead> {
        let native = entry.native.as_ref()?;
        if native.output_unavailable
            || entry.input_len == 0
            || entry.prefix_sha256 == [0; 32]
            || entry
                .account_id
                .as_deref()
                .is_none_or(|id| !crate::producer::token(id))
        {
            return None;
        }
        OriginalHead::from_entry(entry).ok()
    }

    /// The current binding itself remains the anchor for the first new
    /// Original after explicit context admission. Every later operation
    /// uses the ordinary Original/receipt lifecycle. No legacy ledger is
    /// created and no missing receipt becomes a successful old outcome.
    fn imported_binding<'a>(
        data: &'a ThreadFile,
        request: &crate::producer::OriginalRequest,
        evidence: Option<(&crate::producer::ProducerEvidence, usize)>,
    ) -> Option<&'a ThreadEntry> {
        if !Self::context_import_admitted(data, request, evidence)
            || evidence.is_none_or(|(_, tail)| tail == 0)
            || data
                .originals
                .iter()
                .any(|original| original.request.same_thread(request))
            || data.thread_continuation_fenced(&request.thread_key)
        {
            return None;
        }
        let (_, entry) = data
            .entries
            .iter()
            .find(|(key, _)| key == &request.thread_key)?;
        let anchor = Self::positive_binding_anchor(entry)?;
        if data.prior_continuation_fenced(&anchor)
            || data.native_admissions.iter().any(|admission| {
                admission.response_key.as_deref() == Some(&request.thread_key)
                    || admission.chat_id.as_deref() == Some(&entry.chat_id)
                    || admission.source_chat.as_deref() == Some(&entry.chat_id)
            })
        {
            return None;
        }
        Some(entry)
    }

    // Keep the original authorization, exact evidence and phase intent explicit at the owner boundary.
    #[allow(clippy::too_many_arguments)]
    pub fn reserve_original(
        &self,
        request: &crate::producer::OriginalRequest,
        response_id: &str,
        lane_id: &str,
        clean: bool,
        evidence: Option<(&crate::producer::ProducerEvidence, usize)>,
        owner: &crate::project::OwnerIdentity,
        intent: OriginalIntent,
        retry: bool,
        undispatched: Option<(&UndispatchedContext, &[Value])>,
    ) -> Result<()> {
        if !intent.valid() {
            return Err(ProviderError::bad_request(
                "original_intent_invalid",
                "invalid frozen original intent",
            ));
        }
        self.update(|next| {
            if let Some(physical) = &intent.physical_rollout {
                if !request.authority.as_ref().is_some_and(|a| {
                    next.producer_cohorts.iter().any(|c| {
                        &c.authority == a
                            && c.physical_root == Some(physical.root)
                            && c.physical_sqlite_home == Some(physical.sqlite_home)
                            && a.persistent
                                .as_ref()
                                .is_some_and(|p| physical.path.starts_with(&p.sessions_root))
                    })
                }) {
                    return Err(original_pending());
                }
            }
            if let Some((proof, canonical)) = undispatched {
                let current = Self::undispatched_context_for(
                    next,
                    request,
                    evidence.map(|(e, _)| e),
                    canonical,
                )?;
                if current.as_ref() != Some(proof)
                    || evidence.is_none_or(|(_, tail)| tail != proof.end)
                    || intent.prior.as_ref() != Some(&proof.anchor)
                    || owner != &proof.owner
                    || intent.input.as_ref()
                        != Some(&NativeResponseInput {
                            len: canonical.len(),
                            digest: prefix_extend([0; 32], canonical),
                        })
                {
                    return Err(original_pending());
                }
            }
            if let Some(pos) = next
                .originals
                .iter()
                .position(|o| o.request.same_operation(request))
            {
                let o = &next.originals[pos];
                if next.original_conflicted(o) {
                    return Err(original_conflict());
                }
                if next.original_continuation_fenced(o) {
                    return Err(continuation_unavailable());
                }
                // The existing Original owns the frozen locator and evidence.
                // Compare a verified same-object relocation in that original
                // representation; never rewrite its persisted authority.
                let mut comparison = intent.clone();
                if let (Some(frozen), Some((observed, _))) = (o.intent.as_ref(), evidence) {
                    if let Some(physical) = frozen
                        .physical_rollout
                        .as_ref()
                        .filter(|physical| Some(*physical) != intent.physical_rollout.as_ref())
                    {
                        let captured = Self::context_import_admitted(next, request, evidence);
                        if observed.physical == intent.physical_rollout
                            && intent.evidence_digest == Some(observed.fingerprint())
                            && observed
                                .fingerprint_at_frozen_source(physical, captured)
                                .is_some_and(|digest| frozen.evidence_digest == Some(digest))
                        {
                            comparison.physical_rollout = Some(physical.clone());
                            comparison.evidence_digest = frozen.evidence_digest;
                        }
                    }
                }
                if retry
                    && o.retryable_rejection(next)
                    && &o.request == request
                    && o.owner == *owner
                    && o.intent.as_ref() == Some(&comparison)
                    && o.response_id == response_id
                    && o.lane_id != lane_id
                    && !next.originals.iter().any(|x| {
                        x.lane_id == lane_id || x.attempts.iter().any(|a| a.lane_id == lane_id)
                    })
                    && !next.native_admissions.iter().any(|a| a.lane_id == lane_id)
                    && !next.native_selections.iter().any(|r| r.lane_id == lane_id)
                    && !next.native_rejections.iter().any(|r| r.lane_id == lane_id)
                {
                    let o = &mut next.originals[pos];
                    o.lane_id = lane_id.to_owned();
                    o.result = None;
                    next.reserve_room()?;
                    return Ok(true);
                }
                if &o.request == request
                    && o.is_pre_native(next)
                    && o.owner == *owner
                    && o.intent.as_ref() == Some(&comparison)
                    && o.lane_id == lane_id
                    && o.response_id == response_id
                {
                    return Ok(false);
                }
                return Err(original_pending());
            }
            if next
                .originals
                .iter()
                .any(|o| o.owns_lane(lane_id) || o.response_id == response_id)
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "original operation already admitted",
                ));
            }
            let history: Vec<_> = next
                .originals
                .iter()
                .filter(|o| o.request.same_thread(request))
                .collect();
            if next.thread_continuation_fenced(&request.thread_key)
                || intent
                    .prior
                    .as_ref()
                    .is_some_and(|p| next.prior_continuation_fenced(p))
            {
                return Err(continuation_unavailable());
            }
            if history.iter().any(|o| {
                !o.request.same_authority(request)
                    || o.owner != *owner
                    || (o.result.is_none() && o.undispatched_rejections(next).is_none())
            }) {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "producer scope or pending original requires reconciliation",
                ));
            }
            let adoption = Self::adoption_prefix_for(next, request, evidence.map(|(e, _)| e))?;
            let compacting = request.purpose == crate::producer::Purpose::Compaction;
            if compacting
                && history.iter().any(|o| {
                    o.request.purpose == request.purpose && o.request.window == request.window
                })
            {
                return Err(ProviderError::bad_request(
                    "original_operation_conflict",
                    "source window already has a compaction operation",
                ));
            }
            let mut covered = Vec::new();
            let latest = match undispatched {
                Some((proof, _)) => history.iter().copied().find(|o| {
                    o.response_id == proof.anchor.response_id && o.lane_id == proof.anchor.lane_id
                }),
                None => history.last().copied(),
            };
            if history.iter().any(|o| {
                o.request.turn_key == request.turn_key
                    && o.request.purpose != request.purpose
                    && !(matches!(
                        o.request.purpose,
                        crate::producer::Purpose::Ordinary | crate::producer::Purpose::Compaction
                    ) && matches!(
                        request.purpose,
                        crate::producer::Purpose::Ordinary | crate::producer::Purpose::Compaction
                    ))
            }) {
                return Err(ProviderError::bad_request(
                    "original_operation_conflict",
                    "original turn purpose changed",
                ));
            }
            if let Some(last) = latest {
                if (last.request.purpose.utility() || request.purpose.utility())
                    && last.request.purpose != request.purpose
                {
                    return Err(ProviderError::unavailable(
                        "producer_utility_continuity_unavailable",
                        "a utility conversation cannot change its declared purpose",
                    ));
                }
                let binding = next
                    .entries
                    .iter()
                    .find(|(k, _)| k == &request.thread_key)
                    .map(|(_, e)| e)
                    .ok_or_else(|| {
                        ProviderError::unavailable(
                            "native_reconciliation_required",
                            "original current binding unavailable",
                        )
                    })?;
                if !next.native_selections.iter().any(|r| {
                    r.lane_id == last.lane_id
                        && !next.conflicted(r)
                        && r.outcome == NativeOutcome::Settled
                        && Self::response_matches_receipt(binding, r)
                }) {
                    return Err(ProviderError::unavailable(
                        "native_reconciliation_required",
                        "prior original native head not settled",
                    ));
                }
                if evidence.is_none()
                    && history
                        .iter()
                        .any(|o| o.request.turn_key == request.turn_key)
                {
                    return Err(ProviderError::unavailable(
                        "producer_provenance_unavailable",
                        "same-turn additional batch requires positive producer provenance",
                    ));
                }
            } else {
                let source_admitted = (clean
                    && request.authority.as_ref().is_some_and(|authority| {
                        next.producer_cohorts.iter().any(|cohort| {
                            &cohort.authority == authority
                                && !cohort.context_only
                                && cohort.cutoff.as_ref().is_none_or(|cutoff| {
                                    let Some(route) = authority.persistent.as_ref() else {
                                        return false;
                                    };
                                    let Some(home) = route.sqlite_home.as_deref() else {
                                        return false;
                                    };
                                    request
                                        .thread_key
                                        .strip_prefix("session:")
                                        .is_some_and(|id| {
                                            cutoff.allows_first_thread(id)
                                                && cutoff
                                                    .validate_scope(home, &route.sessions_root)
                                                    .is_ok()
                                                && intent.physical_rollout.as_ref().is_some_and(
                                                    |pin| cutoff.contains_source(home, &pin.path),
                                                )
                                        })
                                })
                        })
                    }))
                    || Self::context_import_admitted(next, request, evidence);
                let binding_admitted = !next
                    .entries
                    .iter()
                    .any(|(key, _)| key == &request.thread_key)
                    || Self::imported_binding(next, request, evidence).is_some_and(|entry| {
                        entry.account_id.as_deref() == Some(owner.account_id.as_str())
                            && intent
                                .prior
                                .as_ref()
                                .is_some_and(|prior| prior.matches(entry))
                    });
                if !source_admitted || !binding_admitted {
                    return Err(ProviderError::unavailable(
                        "producer_context_unavailable",
                        "new producer authority or exact legacy adoption is not established",
                    ));
                }
            }
            if let Some((e, tail_start)) = evidence {
                if e.context_indices.iter().any(|index| *index >= tail_start) {
                    return Err(ProviderError::bad_request(
                        "producer_context_conflict",
                        "historical context cannot be submitted as current input",
                    ));
                }
                if request.window.as_deref() != Some(e.window.as_str()) {
                    return Err(ProviderError::bad_request(
                        "producer_provenance_conflict",
                        "producer window mismatch",
                    ));
                }
                for (index, item) in &e.users {
                    let old = history
                        .iter()
                        .flat_map(|o| o.covered.iter())
                        .find(|old| old.id == item.id);
                    if old.is_some_and(|old| old != item) {
                        return Err(ProviderError::bad_request(
                            "producer_provenance_conflict",
                            "covered source item changed",
                        ));
                    }
                    if old.is_some() && *index >= tail_start {
                        return Err(ProviderError::bad_request(
                            "producer_context_conflict",
                            "covered user item would be submitted again",
                        ));
                    }
                    if old.is_none() {
                        let adopted_context =
                            adoption.is_some_and(|prefix| *index < prefix) && !item.genuine;
                        if (!adopted_context && *index < tail_start)
                            || (item.genuine && item.turn_id != e.turn_id)
                            || (compacting && !adopted_context)
                        {
                            return Err(ProviderError::bad_request(
                                "producer_context_conflict",
                                "new source identity is not a fresh current-turn input",
                            ));
                        }
                        covered.push(item.clone());
                    }
                }
                let new_input = e.users.iter().any(|(index, item)| {
                    item.turn_id == e.turn_id
                        && covered.contains(item)
                        && (item.genuine
                            || (request.purpose.utility() && e.hidden_indices.contains(index)))
                });
                if !compacting && !new_input {
                    return Err(ProviderError::unavailable(
                        "producer_provenance_unavailable",
                        "no positively new genuine source input",
                    ));
                }
            }
            if next.originals.len() >= MAX_ORIGINAL_OPERATIONS
                || next.entries.len() >= MAX_CURRENT_BINDINGS
            {
                return Err(ProviderError::unavailable(
                    "original_operation_quota",
                    "original identity or current binding quota exhausted",
                ));
            }
            next.originals.push(OriginalOperation {
                request: request.clone(),
                response_id: response_id.to_owned(),
                lane_id: lane_id.to_owned(),
                covered,
                base: evidence.and_then(|(e, _)| e.base),
                adopted_from: adoption.and_then(|_| latest.map(|o| o.response_id.clone())),
                owner: owner.clone(),
                intent: Some(intent),
                temporary_completed: None,
                attempts: Vec::new(),
                project: None,
                result: None,
            });
            next.reserve_room()?;
            Ok(true)
        })
    }

    pub fn provision_producer_cohort(
        &self,
        authority: crate::producer::ProducerAuthority,
    ) -> Result<()> {
        let cohort = crate::producer::ProducerCohort::capture(authority)?;
        self.update(|data| {
            if data
                .producer_cohorts
                .iter()
                .any(|existing| existing.same_identity(&cohort) && !existing.context_only)
            {
                return Ok(false);
            }
            if data.producer_cohorts.iter().any(|c| c.overlaps(&cohort))
                || data.originals.iter().any(|o| {
                    o.request.scope == cohort.authority.scope
                        || o.request.authority.as_ref().is_some_and(|a| {
                            a.route == cohort.authority.route
                                || a.corpus_id == cohort.authority.corpus_id
                                || a.installation_id == cohort.authority.installation_id
                        })
                })
                || data.producer_cohorts.len() >= 256
            {
                return Err(ProviderError::unavailable(
                    "producer_cohort_conflict",
                    "existing or changed corpus cannot be provisioned as unused",
                ));
            }
            data.producer_cohorts.push(cohort);
            Ok(true)
        })
    }
    pub fn producer_cohort_admitted(
        &self,
        request: &crate::producer::OriginalRequest,
    ) -> Result<bool> {
        let Some(authority) = &request.authority else {
            return Ok(false);
        };
        let data = self.data.lock().map_err(|_| original_pending())?;
        if !data
            .producer_cohorts
            .iter()
            .any(|c| &c.authority == authority)
        {
            return Ok(false);
        }
        let cohort = crate::producer::ProducerCohort::capture(authority.clone())?;
        if !data
            .producer_cohorts
            .iter()
            .any(|c| c.same_identity(&cohort))
            || data
                .producer_cohorts
                .iter()
                .any(|c| !c.same_identity(&cohort) && c.overlaps(&cohort))
        {
            return Err(ProviderError::unavailable(
                "producer_cohort_conflict",
                "physical corpus changed",
            ));
        }
        Ok(data
            .producer_cohorts
            .iter()
            .any(|c| c.same_identity(&cohort) && !c.context_only))
    }

    /// Import one exact source frontier through the existing state writer.
    /// It never changes an existing original, native binding, or outcome.
    pub fn adopt_producer_context(
        &self,
        authority: crate::producer::ProducerAuthority,
        frontier: crate::producer::ContextFrontier,
    ) -> Result<()> {
        let mut cohort = crate::producer::ProducerCohort::capture(authority)?;
        cohort.context_only = true;
        cohort.contexts.push(frontier.clone());
        if !cohort.valid() {
            return Err(ProviderError::bad_request(
                "producer_context_invalid",
                "exact contained context frontier required",
            ));
        }
        self.update(|data| {
            let key = format!("session:{}", frontier.thread_id);
            if data.entries.iter().any(|(current, entry)| {
                current == &key && Self::positive_binding_anchor(entry).is_none()
            }) || data
                .originals
                .iter()
                .any(|original| original.request.thread_key == key)
            {
                return Err(ProviderError::unavailable(
                    "producer_context_conflict",
                    "context import cannot replace an Original or an unanchored native binding",
                ));
            }
            if let Some(existing) = data
                .producer_cohorts
                .iter_mut()
                .find(|existing| existing.same_identity(&cohort))
            {
                if existing.contexts.contains(&frontier) {
                    return Ok(false);
                }
                if existing
                    .contexts
                    .iter()
                    .any(|old| old.thread_id == frontier.thread_id)
                    || existing.contexts.len() >= 4096
                {
                    return Err(ProviderError::unavailable(
                        "producer_context_conflict",
                        "a context frontier cannot be advanced or replaced",
                    ));
                }
                existing.contexts.push(frontier.clone());
            } else {
                if data
                    .producer_cohorts
                    .iter()
                    .any(|existing| existing.overlaps(&cohort))
                    || data.producer_cohorts.len() >= 256
                {
                    return Err(ProviderError::unavailable(
                        "producer_cohort_conflict",
                        "context import cannot replace an overlapping corpus authority",
                    ));
                }
                data.producer_cohorts.push(cohort.clone());
            }
            data.reserve_room()?;
            Ok(true)
        })
    }

    pub fn producer_context_frontier(
        &self,
        request: &crate::producer::OriginalRequest,
    ) -> Result<Option<(crate::producer::ContextFrontier, bool)>> {
        let Some(authority) = &request.authority else {
            return Ok(None);
        };
        let data = self.data.lock().map_err(|_| original_pending())?;
        let Some(cohort) = data
            .producer_cohorts
            .iter()
            .find(|c| &c.authority == authority)
        else {
            return Ok(None);
        };
        let captured = crate::producer::ProducerCohort::capture(authority.clone())?;
        if !cohort.same_identity(&captured) {
            return Err(ProviderError::unavailable(
                "producer_cohort_conflict",
                "physical corpus changed",
            ));
        }
        Ok(cohort
            .contexts
            .iter()
            .find(|context| request.thread_key == format!("session:{}", context.thread_id))
            .map(|context| {
                // Original identities are append-only and are not pruned
                // when full output expires. Retrying changes the attempt,
                // never this first admitted operation's request identity.
                let initial = data
                    .originals
                    .iter()
                    .find(|original| original.request.same_thread(request))
                    .is_none_or(|original| original.request.same_operation(request));
                (context.clone(), initial)
            }))
    }
    pub fn profile_route_admitted(
        state_dir: &Path,
        authority: &crate::producer::ProducerAuthority,
    ) -> Result<bool> {
        let (data, _, _) = Self::read_disk(&state_dir.join("response_threads.json"))
            .map_err(|e| ProviderError::internal("response_thread_map_open", e.to_string()))?;
        let cohort = crate::producer::ProducerCohort::capture(authority.clone())?;
        Ok(data
            .producer_cohorts
            .iter()
            .any(|c| c.same_identity(&cohort)))
    }
    pub fn original_project(
        &self,
        request: &crate::producer::OriginalRequest,
    ) -> Result<Option<Option<String>>> {
        let data = self.data.lock().map_err(|_| original_pending())?;
        let original = data
            .originals
            .iter()
            .find(|o| &o.request == request)
            .ok_or_else(original_pending)?;
        if data.original_conflicted(original) {
            return Err(original_conflict());
        }
        if data.original_continuation_fenced(original) {
            return Err(continuation_unavailable());
        }
        Ok(original.project.as_ref().map(|p| p.project_id.clone()))
    }
    pub fn check_unresolved_project_scope(
        &self,
        owner: &crate::project::OwnerIdentity,
        name: &str,
    ) -> Result<()> {
        let data = self.data.lock().map_err(|_| original_pending())?;
        if data
            .project_creates
            .iter()
            .any(|r| !r.verified && &r.owner == owner && r.name == name)
        {
            return Err(ProviderError::unavailable(
                "project_create_reconciliation_required",
                "original project assignment unresolved",
            ));
        }
        Ok(())
    }

    pub fn bind_original_project(
        &self,
        request: &crate::producer::OriginalRequest,
        project_id: Option<String>,
    ) -> Result<()> {
        self.update(|next| {
            if let Some(o) = next.originals.iter().find(|o| &o.request == request) {
                if next.original_conflicted(o) {
                    return Err(original_conflict());
                }
                if next.original_continuation_fenced(o) {
                    return Err(continuation_unavailable());
                }
            }
            let o = next
                .originals
                .iter_mut()
                .find(|o| &o.request == request)
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "original_operation_missing",
                        "original reservation missing",
                    )
                })?;
            let intent = o.intent.as_ref().ok_or_else(original_pending)?;
            if !match &intent.project_scope {
                crate::producer::ProjectScope::Unscoped => project_id.is_none(),
                crate::producer::ProjectScope::Existing { project_id: id } => {
                    project_id.as_ref() == Some(id)
                }
                crate::producer::ProjectScope::AuthorizedCreate { .. } => {
                    project_id.as_deref().is_some_and(crate::producer::token)
                }
            } {
                return Err(original_pending());
            }
            let target = OriginalProject { project_id };
            if let Some(previous) = &o.project {
                if previous == &target {
                    return Ok(false);
                }
                return Err(ProviderError::unavailable(
                    "original_operation_conflict",
                    "original project destination changed",
                ));
            }
            o.project = Some(target);
            Ok(true)
        })
    }

    pub fn settle_original(
        &self,
        request: &crate::producer::OriginalRequest,
        response: Option<&Value>,
        entry: Option<(String, ThreadEntry)>,
    ) -> Result<()> {
        let encoded = response.map(serde_json::to_vec).transpose().map_err(|_| {
            ProviderError::internal("original_output_invalid", "cannot encode original output")
        })?;
        let result = OriginalResult {
            public_digest: encoded.as_ref().map(|b| sha256_bytes(b)),
            compaction_summary_digest: if request.purpose == crate::producer::Purpose::Compaction {
                response.and_then(|r| {
                    let mut answers = r["output"]
                        .as_array()?
                        .iter()
                        .filter(|o| o["type"] == "message" && o["phase"] == "final_answer");
                    let answer = answers.next()?;
                    if answers.next().is_some() {
                        return None;
                    }
                    let content = answer["content"].as_array()?;
                    if content.len() != 1 {
                        return None;
                    }
                    let text = content[0]["text"].as_str().filter(|t| !t.is_empty())?;
                    Some(sha256_bytes(text.as_bytes()))
                })
            } else {
                None
            },
            public_response: response
                .filter(|_| {
                    encoded
                        .as_ref()
                        .is_some_and(|b| b.len() <= MAX_ORIGINAL_OUTPUT)
                })
                .cloned(),
            disposition: if response.is_some() {
                OriginalDisposition::Settled
            } else {
                OriginalDisposition::ProjectionUnavailable
            },
        };
        self.update(|next| {
            let pos = next
                .originals
                .iter()
                .position(|o| &o.request == request)
                .ok_or_else(|| {
                    ProviderError::internal("original_operation_missing", "no original reservation")
                })?;
            let original = &next.originals[pos];
            if next.original_conflicted(original) {
                return Err(original_conflict());
            }
            if response
                .is_some_and(|r| r["id"] != original.response_id || r["status"] != "completed")
            {
                return Err(ProviderError::internal(
                    "original_output_invalid",
                    "output does not belong to the original response",
                ));
            }
            if let Some(old) = &original.result {
                if old.public_digest == result.public_digest
                    && old.disposition == result.disposition
                {
                    return Ok(false);
                }
                return Err(ProviderError::unavailable(
                    "original_operation_conflict",
                    "original disposition is immutable",
                ));
            }
            let intent = original.intent.as_ref().ok_or_else(original_pending)?;
            let lane = original.lane_id.clone();
            if next.lane_continuation_fenced(&lane) {
                return Err(continuation_unavailable());
            }
            if intent.temporary {
                if original.temporary_completed.is_none() || entry.is_some() {
                    return Err(original_pending());
                }
            } else {
                let receipt = next
                    .native_selections
                    .iter()
                    .find(|r| {
                        r.lane_id == lane
                            && r.outcome == NativeOutcome::Settled
                            && !next.conflicted(r)
                            && original.accepts_receipt(r)
                    })
                    .ok_or_else(original_pending)?;
                if let Some((key, binding)) = entry.as_ref() {
                    if key != &original.request.thread_key
                        || !Self::response_matches_receipt(binding, receipt)
                        || binding.account_id.as_deref() != Some(original.owner.account_id.as_str())
                        || binding.native.as_ref().is_none_or(|n| {
                            n.response_id != original.response_id
                                || intent.input.as_ref().is_none_or(|i| {
                                    n.request_input_len != i.len
                                        || n.request_input_sha256 != i.digest
                                })
                        })
                    {
                        return Err(original_pending());
                    }
                    let input = intent.input.as_ref().ok_or_else(original_pending)?;
                    let output = response
                        .map(|r| r["output"].as_array().ok_or_else(original_pending))
                        .transpose()?;
                    let canonical = output
                        .into_iter()
                        .flatten()
                        .filter_map(|item| crate::turn::canonical_item(item).transpose())
                        .collect::<Result<Vec<_>>>()?;
                    if binding.input_len != input.len + canonical.len()
                        || binding.prefix_sha256 != prefix_extend(input.digest, &canonical)
                        || binding
                            .native
                            .as_ref()
                            .is_none_or(|n| n.output_unavailable != response.is_none())
                    {
                        return Err(original_pending());
                    }
                    if let Some((_, current)) = next.entries.iter().find(|(k, _)| k == key) {
                        if !Self::response_matches_receipt(current, receipt)
                            && intent.prior.as_ref().is_none_or(|p| !p.matches(current))
                        {
                            return Err(original_pending());
                        }
                    }
                } else if intent.input.is_some() {
                    return Err(original_pending());
                }
            }
            if let Some(entry) = entry {
                Self::record_entries(next, [entry])?;
            }
            let mut result = result;
            if next.originals[pos].temporary_completed.is_some()
                && result.disposition == OriginalDisposition::ProjectionUnavailable
            {
                result.disposition = OriginalDisposition::TemporaryUnavailable;
            }
            next.originals[pos].result = Some(result);
            next.native_admissions.retain(|a| a.lane_id != lane);
            let mut count = 0;
            for original in next.originals.iter_mut().rev() {
                if let Some(r) = &mut original.result {
                    if r.public_response.is_some() {
                        count += 1;
                        if count > MAX_FULL_ORIGINAL_OUTPUTS {
                            r.public_response = None;
                        }
                    }
                }
            }
            Ok(true)
        })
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
                file.take((MAX_STATE_BYTES + 1) as u64)
                    .read_to_end(&mut data)?;
                if data.len() > MAX_STATE_BYTES {
                    return Err(io::Error::other(
                        "response thread map exceeds storage bound",
                    ));
                }
                if let Ok(disk) = serde_json::from_slice::<ThreadFile>(&data) {
                    if !matches!(
                        disk.schema_version,
                        3 | 4 | 5 | 6 | 7 | 8 | THREAD_SCHEMA_VERSION
                    ) || (disk.schema_version < 5
                        && (!disk.originals.is_empty()
                            || !disk.project_creates.is_empty()
                            || !disk.native_conflicts.is_empty()))
                        || (disk.schema_version < 6
                            && (!disk.producer_cohorts.is_empty()
                                || disk.originals.iter().any(|o| {
                                    o.intent.is_some()
                                        || !o.attempts.is_empty()
                                        || o.temporary_completed.is_some()
                                })))
                        || (disk.schema_version < 7
                            && disk
                                .producer_cohorts
                                .iter()
                                .any(|c| c.context_only || !c.contexts.is_empty()))
                        || (disk.schema_version < 8
                            && disk.producer_cohorts.iter().any(|cohort| {
                                cohort
                                    .contexts
                                    .iter()
                                    .any(|context| !context.fragments.is_empty())
                            }))
                        || (disk.schema_version < 9
                            && disk
                                .producer_cohorts
                                .iter()
                                .any(|cohort| cohort.cutoff.is_some()))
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
        if data.entries.len() > MAX_CURRENT_BINDINGS
            || data.entries.iter().enumerate().any(|(i, (key, entry))| {
                entry.chat_id.is_empty()
                    || key.is_empty()
                    || data
                        .entries
                        .iter()
                        .skip(i + 1)
                        .any(|(other, _)| key == other)
            })
            || data.producer_cohorts.len() > 256
            || data.producer_cohorts.iter().enumerate().any(|(i, c)| {
                !c.valid()
                    || data
                        .producer_cohorts
                        .iter()
                        .skip(i + 1)
                        .any(|d| c.overlaps(d))
            })
            || data.originals.len() > MAX_ORIGINAL_OPERATIONS
            || data.originals.iter().enumerate().any(|(i, original)| {
                !original.request.valid()
                    || !original.owner.valid()
                    || !crate::producer::token(&original.response_id)
                    || !crate::producer::token(&original.lane_id)
                    || original
                        .intent
                        .as_ref()
                        .is_some_and(|i| !i.valid() || original.request.authority.is_none())
                    || original.attempts.len() > MAX_ORIGINAL_ATTEMPTS
                    || original
                        .attempts
                        .iter()
                        .filter_map(|a| a.prepared.as_ref())
                        .any(|p| {
                            original
                                .attempts
                                .iter()
                                .filter_map(|a| a.prepared.as_ref())
                                .next()
                                .is_some_and(|first| first.selection != p.selection)
                        })
                    || original.attempts.iter().enumerate().any(|(i, a)| {
                        !a.valid()
                            || !original.matches_attempt(a)
                            || original.attempts[..i]
                                .iter()
                                .any(|b| b.lane_id == a.lane_id || b.nonce == a.nonce)
                            || data.originals.iter().any(|other| {
                                other.response_id != original.response_id
                                    && (other.owns_lane(&a.lane_id)
                                        || other.attempts.iter().any(|b| b.nonce == a.nonce))
                            })
                            || (a.lane_id != original.lane_id
                                && !data
                                    .native_rejections
                                    .iter()
                                    .any(|r| r.matches_admission(a)))
                    })
                    || original.temporary_completed.as_ref().is_some_and(|n| {
                        n.len() != 32
                            || !n.bytes().all(|b| b.is_ascii_hexdigit())
                            || original.intent.as_ref().is_none_or(|i| !i.temporary)
                            || !original.attempts.iter().any(|a| {
                                a.lane_id == original.lane_id
                                    && a.nonce == *n
                                    && a.temporary
                                    && a.prepared.is_some()
                            })
                    })
                    || original.result.as_ref().is_some_and(|r| {
                        let proof = if original.intent.is_none() {
                            true
                        } else {
                            let attempt = original
                                .attempts
                                .iter()
                                .find(|a| a.lane_id == original.lane_id);
                            match r.disposition {
                                OriginalDisposition::NativeRejected => data
                                    .native_rejections
                                    .iter()
                                    .any(|r| attempt.is_some_and(|a| r.matches_admission(a))),
                                OriginalDisposition::NativeFailed
                                | OriginalDisposition::NativeStopped => {
                                    data.native_selections.iter().any(|n| {
                                        original.accepts_receipt(n)
                                            && attempt.is_some_and(|a| {
                                                a.prepared
                                                    .as_ref()
                                                    .is_some_and(|p| p.selection == n.selection)
                                            })
                                            && n.outcome
                                                == if r.disposition
                                                    == OriginalDisposition::NativeFailed
                                                {
                                                    NativeOutcome::Failed
                                                } else {
                                                    NativeOutcome::Stopped
                                                }
                                    })
                                }
                                OriginalDisposition::TemporaryUnavailable => {
                                    original.temporary_completed.is_some()
                                }
                                OriginalDisposition::Settled
                                | OriginalDisposition::ProjectionUnavailable => {
                                    original.temporary_completed.is_some()
                                        || data.native_selections.iter().any(|n| {
                                            original.accepts_receipt(n)
                                                && n.outcome == NativeOutcome::Settled
                                                && attempt.is_some_and(|a| {
                                                    a.prepared
                                                        .as_ref()
                                                        .is_some_and(|p| p.selection == n.selection)
                                                })
                                        })
                                }
                            }
                        };
                        !proof
                            || (r.disposition == OriginalDisposition::Settled)
                                != r.public_digest.is_some()
                            || (r.disposition != OriginalDisposition::Settled
                                && r.compaction_summary_digest.is_some())
                            || r.public_response.as_ref().is_some_and(|value| {
                                let encoded = serde_json::to_vec(value).unwrap_or_default();
                                value["id"] != original.response_id
                                    || value["status"] != "completed"
                                    || encoded.len() > MAX_ORIGINAL_OUTPUT
                                    || r.public_digest != Some(sha256_bytes(&encoded))
                                    || r.disposition != OriginalDisposition::Settled
                            })
                    })
                    || data.originals.iter().skip(i + 1).any(|other| {
                        other.request.key == original.request.key
                            || other.lane_id == original.lane_id
                            || other.response_id == original.response_id
                    })
            })
        {
            return Err(io::Error::other(
                "invalid original operation or current binding",
            ));
        }
        if data.project_creates.len() > MAX_ORIGINAL_OPERATIONS
            || data.project_creates.iter().enumerate().any(|(i, r)| {
                !r.valid()
                    || data
                        .project_creates
                        .iter()
                        .skip(i + 1)
                        .any(|b| b.operation_id == r.operation_id)
            })
        {
            return Err(io::Error::other(
                "invalid or conflicting original project creation",
            ));
        }
        if data.native_selections.len() > MAX_ORIGINAL_OPERATIONS {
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
                        .any(|b| a.nonce == b.nonce)
                    || data.originals.iter().any(|o| {
                        o.attempts
                            .iter()
                            .any(|b| a.nonce == b.nonce && a.lane_id != b.lane_id)
                    })
                    || data.original_for_lane(&a.lane_id).is_some_and(|o| {
                        o.lane_id != a.lane_id
                            || !o.matches_attempt(a)
                            || o.attempts
                                .iter()
                                .find(|b| b.lane_id == a.lane_id)
                                .is_some_and(|b| {
                                    a.nonce != b.nonce
                                        || a.prepared != b.prepared
                                        || a.chat_id
                                            .as_ref()
                                            .is_some_and(|c| b.chat_id.as_ref() != Some(c))
                                })
                            || a.prepared.as_ref().is_some_and(|p| {
                                o.prior_prepared_selection()
                                    .is_some_and(|prior| prior != &p.selection)
                            })
                    })
                    || a.prepared.as_ref().is_some_and(|p| {
                        !p.inputs.iter().any(|i| i.role == "user")
                            && !data.originals.iter().any(|o| {
                                o.lane_id == a.lane_id
                                    && o.intent.is_some()
                                    && o.request.purpose.utility()
                            })
                    })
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
        if data.native_conflicts.len() > MAX_ORIGINAL_OPERATIONS * 3
            || data
                .native_conflicts
                .iter()
                .filter(|c| data.original_for_lane(c.lane()).is_none())
                .count()
                > MAX_ORIGINAL_OPERATIONS
            || data.native_conflicts.iter().enumerate().any(|(i, r)| {
                data.native_conflicts.iter().skip(i + 1).any(|c| c == r)
                    || match r {
                        NativeConflict::Accepted(receipt) => {
                            NativeTurnReceipt::from_value(&receipt.value()).as_ref()
                                != Some(receipt)
                                || (if let Some(o) = data
                                    .original_for_lane(&receipt.lane_id)
                                    .filter(|o| o.intent.is_some())
                                {
                                    !o.attempts.iter().any(|a| {
                                        a.lane_id == receipt.lane_id
                                            && a.matches_receipt(receipt)
                                            && (data
                                                .native_rejections
                                                .iter()
                                                .any(|r| r.matches_admission(a))
                                                || data
                                                    .native_selections
                                                    .iter()
                                                    .any(|r| r.lane_id == receipt.lane_id))
                                    })
                                } else {
                                    !data.native_selections.iter().any(|c| {
                                        c.lane_id == receipt.lane_id || c.same_head(receipt)
                                    })
                                })
                        }
                        NativeConflict::Temporary {
                            temporary_completion:
                                NativeTemporaryConflict {
                                    lane_id,
                                    nonce,
                                    chat_id,
                                },
                        } => !data.original_for_lane(lane_id).is_some_and(|o| {
                            o.attempts.iter().any(|a| {
                                &a.lane_id == lane_id
                                    && &a.nonce == nonce
                                    && a.temporary
                                    && a.prepared.is_some()
                                    && !a.stop_confirmed
                                    && chat_id
                                        .as_ref()
                                        .is_none_or(|c| native_token(&json!(c)).is_some())
                                    && a.chat_id
                                        .as_ref()
                                        .is_none_or(|c| chat_id.as_ref() == Some(c))
                                    && (data
                                        .native_rejections
                                        .iter()
                                        .any(|r| r.matches_admission(a))
                                        || data
                                            .native_admissions
                                            .iter()
                                            .any(|b| b.lane_id == a.lane_id && b.nonce == a.nonce))
                            })
                        }),
                        NativeConflict::Rejected { rejection } => {
                            !rejection.valid()
                                || !data.original_for_lane(&rejection.lane_id).is_some_and(|o| {
                                    o.attempts.iter().any(|a| {
                                        a.lane_id == rejection.lane_id
                                            && rejection.contradicts_accepted(a, o)
                                            && (data
                                                .native_selections
                                                .iter()
                                                .any(|r| r.lane_id == a.lane_id)
                                                || o.temporary_completed.as_deref()
                                                    == Some(a.nonce.as_str()))
                                    })
                                })
                        }
                    }
            })
        {
            return Err(io::Error::other(
                "invalid or conflicting native contradiction evidence",
            ));
        }
        for (i, receipt) in data.native_selections.iter().enumerate() {
            let mut valid = receipt.clone();
            valid.conflicted = false;
            if NativeTurnReceipt::from_value(&valid.value()).as_ref() != Some(&valid)
                || data.native_selections.iter().skip(i + 1).any(|other| {
                    other.lane_id == receipt.lane_id
                        || (other.same_head(receipt)
                            && !(data.conflicted(other) && data.conflicted(receipt)))
                })
            {
                return Err(io::Error::other(
                    "invalid or conflicting native selection receipt",
                ));
            }
        }
        if data.native_rejections.len() > MAX_ORIGINAL_OPERATIONS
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

    fn state_path(state_dir: &Path) -> Result<PathBuf> {
        std::path::absolute(state_dir)
            .map(|directory| directory.join("response_threads.json"))
            .map_err(|error| ProviderError::internal("response_thread_map_open", error.to_string()))
    }

    pub fn activation_check(state_dir: &Path, bind: &str) -> Result<Value> {
        let path = Self::state_path(state_dir)?;
        let state_dir = path.parent().expect("state path parent");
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
        let (data, disk_schema, digest) = Self::read_disk(&path)
            .map_err(|e| ProviderError::internal("response_thread_map_open", e.to_string()))?;
        Ok(
            json!({"activation_fence_version":ACTIVATION_FENCE_VERSION,"writer_schema":THREAD_SCHEMA_VERSION,
            "disk_schema":disk_schema,
            "state_identity":Self::state_path_identity(&path),
            "state_digest":digest.map(|d|d.iter().map(|b|format!("{b:02x}")).collect::<String>()),
            "native_pending":data.pending_effects(),"bind":bind}),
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
            let crate::activation::InstalledImage {
                executable,
                version,
                image_digest,
            } = crate::activation::installed_image(home)?;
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
                && self
                    .data
                    .lock()
                    .ok()
                    .is_some_and(|data| data.pending_effects() == 0)
        });
        let fenced = self
            .activation_permit()
            .is_err_and(|e| e.code == "provider_activation_in_progress");
        json!({"activation_fence_version":self.activation_lock.as_ref().map(|_|ACTIVATION_FENCE_VERSION),
            "activation_fenced":fenced,"activation_idle":idle,
            "activation_supervised":self.activation_commit.is_some(),
            "activation_committed":self.activation_commit.as_ref().is_none_or(ActivationCommit::confirmed),
            "state_identity":self.store.as_ref().map(|(path,_)|Self::state_path_identity(path))})
    }

    pub fn open(state_dir: &Path) -> Result<Self> {
        // Retain the resolved path in the owner as well as in its admission
        // identity. A relative argument in another working directory cannot
        // identify a copy of the original state as the same store.
        let path = Self::state_path(state_dir)?;
        let open = || -> io::Result<Self> {
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path.with_file_name("response_threads.lock"))?;
            check_private_file(&lock)?;
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let (data, _, _) = Self::read_disk(&path)?;
            Ok(Self {
                data: Mutex::new(data),
                store: Some((path, lock)),
                ..Self::default()
            })
        };
        open().map_err(|err| ProviderError::internal("response_thread_map_open", err.to_string()))
    }

    pub async fn project_scope_lock(
        &self,
        owner: &crate::project::OwnerIdentity,
        name: &str,
    ) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let key = (
            owner.account_id.clone(),
            owner.user_id.clone(),
            name.to_owned(),
        );
        let mutex = {
            let mut locks = self.project_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            if locks.len() >= 256 && !locks.contains_key(&key) {
                return Err(ProviderError::unavailable(
                    "project_scope_busy",
                    "project scope lock quota exhausted",
                ));
            }
            Arc::clone(
                locks
                    .entry(key)
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        Ok(mutex.lock_owned().await)
    }
    pub fn project_original(
        &self,
        request: &crate::project::CreateRequest,
    ) -> Result<Option<crate::project::CreateRecord>> {
        let data = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        let Some(r) = data
            .project_creates
            .iter()
            .find(|r| r.operation_id == request.operation_id)
        else {
            return Ok(None);
        };
        if r.fingerprint != request.fingerprint() {
            return Err(ProviderError::bad_request(
                "project_original_conflict",
                "original project intent changed",
            ));
        }
        self.sync_store_directory()?;
        Ok(Some(r.clone()))
    }
    pub fn reserve_project(&self, record: &crate::project::CreateRecord) -> Result<()> {
        self.update(|next| {
            if !record.valid() || record.assigned_id.is_some() || record.verified {
                return Err(ProviderError::bad_request(
                    "project_request_invalid",
                    "invalid original project preparation",
                ));
            }
            if next.project_creates.iter().any(|r| {
                r.operation_id == record.operation_id
                    || (!r.verified && r.owner == record.owner && r.name == record.name)
            }) {
                return Err(ProviderError::unavailable(
                    "project_create_reconciliation_required",
                    "original or same scoped project creation is unresolved",
                ));
            }
            if next.project_creates.len() >= MAX_ORIGINAL_OPERATIONS {
                return Err(ProviderError::unavailable(
                    "project_create_quota",
                    "original project identity quota exhausted",
                ));
            }
            next.project_creates.push(record.clone());
            next.reserve_room()?;
            Ok(true)
        })
    }
    pub fn record_project(&self, record: &crate::project::CreateRecord) -> Result<()> {
        self.update(|next| {
            let original = next
                .project_creates
                .iter_mut()
                .find(|r| r.operation_id == record.operation_id)
                .ok_or_else(|| {
                    ProviderError::unavailable(
                        "project_create_reconciliation_required",
                        "original project preparation missing",
                    )
                })?;
            if !record.valid()
                || original.fingerprint != record.fingerprint
                || original.owner != record.owner
                || original.name != record.name
                || original
                    .assigned_id
                    .as_ref()
                    .is_some_and(|id| Some(id) != record.assigned_id.as_ref())
                || (original.verified && !record.verified)
            {
                return Err(ProviderError::unavailable(
                    "project_original_conflict",
                    "original assigned project identity or disposition changed",
                ));
            }
            if original == record {
                return Ok(false);
            }
            *original = record.clone();
            Ok(true)
        })
    }
    /// Existing receipts keep their exact account/user authority. An
    /// explicitly imported binding without an Original instead anchors
    /// the first new operation to its preserved account and current
    /// authenticated user; Native preparation must still confirm that
    /// exact chat/project/head before any send. This does not identify or
    /// settle the historical user or execution.
    pub fn check_original_binding_owner(
        &self,
        request: &crate::producer::OriginalRequest,
        entry: &ThreadEntry,
        evidence: Option<(&crate::producer::ProducerEvidence, usize)>,
        current: &crate::project::OwnerIdentity,
    ) -> Result<()> {
        let state = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        let receipt = state.native_selections.iter().find(|r| {
            !state.conflicted(r)
                && r.outcome == NativeOutcome::Settled
                && Self::response_matches_receipt(entry, r)
        });
        let Some(receipt) = receipt else {
            // Once the new Original exists, its frozen authority owns exact
            // pre-native reentry, including a positively rejected attempt.
            // original_resume_ids and reserve_original retain the sole phase
            // and retry decision; do not require a fictional legacy receipt.
            let resumed = state.originals.iter().any(|original| {
                &original.request == request
                    && &original.owner == current
                    && !state.original_conflicted(original)
                    && !state.original_continuation_fenced(original)
                    && original.intent.as_ref().is_some_and(|intent| {
                        intent
                            .prior
                            .as_ref()
                            .is_some_and(|prior| prior.matches(entry))
                            && match &intent.project_scope {
                                crate::producer::ProjectScope::Unscoped => {
                                    entry.project_id.is_none()
                                }
                                crate::producer::ProjectScope::Existing { project_id } => {
                                    entry.project_id.as_ref() == Some(project_id)
                                }
                                _ => false,
                            }
                    })
            });
            if current.valid()
                && entry.account_id.as_deref() == Some(current.account_id.as_str())
                && (resumed
                    || Self::imported_binding(&state, request, evidence).is_some_and(|bound| {
                        bound.project_id == entry.project_id
                            && OriginalHead::from_entry(bound)
                                .is_ok_and(|anchor| anchor.matches(entry))
                    }))
            {
                return Ok(());
            }
            return Err(ProviderError::unavailable(
                "native_reconciliation_required",
                "original binding owner or explicitly imported continuation is unavailable",
            ));
        };
        if state.lane_continuation_fenced(&receipt.lane_id) {
            return Err(continuation_unavailable());
        }
        let owner = crate::project::OwnerIdentity {
            account_id: receipt.selection.account_id.clone(),
            user_id: receipt.selection.user_id.clone().unwrap_or_default(),
        };
        if !owner.valid() {
            return Err(ProviderError::unavailable(
                "native_reconciliation_required",
                "original account/user pair unavailable",
            ));
        }
        if &owner != current {
            return Err(ProviderError::unavailable(
                "project_owner_mismatch",
                "current native owner differs from original binding",
            ));
        }
        Ok(())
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
            if next.admission_continuation_fenced(&admission, None) {
                return Err(continuation_unavailable());
            }
            if let Some(o) = next.original_for_lane(&admission.lane_id) {
                if o.lane_id != admission.lane_id || !o.accepts_admission(&admission) {
                    return Err(original_pending());
                }
            } else if next.originals.iter().any(|o| {
                admission
                    .response_key
                    .as_deref()
                    .is_some_and(|key| o.request.matches_thread_key(key))
                    && o.result.is_none()
            }) {
                return Err(original_pending());
            }
            if next
                .native_admissions
                .iter()
                .any(|a| a.nonce == admission.nonce)
                || next
                    .originals
                    .iter()
                    .any(|o| o.attempts.iter().any(|a| a.nonce == admission.nonce))
                || next
                    .native_rejections
                    .iter()
                    .any(|r| r.nonce == admission.nonce)
            {
                return Err(original_pending());
            }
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
            if next.native_selections.len()
                + next.native_rejections.len()
                + next.native_admissions.len()
                >= MAX_ORIGINAL_OPERATIONS
            {
                return Err(ProviderError::unavailable(
                    "native_selection_store_full",
                    "original lane retention quota exhausted",
                ));
            }
            if admission.response_key.as_ref().is_some_and(|key| {
                !next.entries.iter().any(|(k, _)| k == key)
                    && next.entries.len() + next.native_admissions.len() >= MAX_CURRENT_BINDINGS
            }) {
                return Err(ProviderError::unavailable(
                    "response_thread_map_full",
                    "current binding quota exhausted",
                ));
            }
            if next.native_admissions.len() >= MAX_RESPONSE_THREADS {
                return Err(ProviderError::unavailable(
                    "native_admission_full",
                    "unresolved native admissions at bound",
                ));
            }
            next.native_admissions.push(admission);
            next.reserve_room()?;
            Ok(true)
        })
    }

    /// Only the durable owner may supply the retry pair. No wire caller
    /// can override this evidence or create a second selection policy.
    pub fn retry_prepared_selection(&self, lane: &str, nonce: &str) -> Result<Option<Value>> {
        let data = self.data.lock().map_err(|_| original_pending())?;
        data.native_gate(lane, nonce, None)?;
        self.sync_store_directory()?;
        Ok(data
            .original_for_lane(lane)
            .and_then(|o| o.prior_prepared_selection())
            .map(NativeWireSelection::value))
    }

    /// Check the same preparation owner immediately before acknowledging
    /// the admitted phase. This is not a second effect grant.
    pub fn confirm_native_preparation(&self, lane: &str, nonce: &str) -> Result<()> {
        let data = self.data.lock().map_err(|_| original_pending())?;
        let a = data.native_gate(lane, nonce, None)?;
        if a.prepared.is_none() || a.stop_confirmed {
            return Err(original_pending());
        }
        self.sync_store_directory()
    }

    pub fn prepare_native(&self, lane: &str, nonce: &str, prepared: NativePrepared) -> Result<()> {
        if NativePrepared::from_value(&prepared.value()).as_ref() != Some(&prepared) {
            return Err(ProviderError::bad_request(
                "native_preparation_invalid",
                "invalid prepared native request evidence",
            ));
        }
        self.update(|next| {
            next.native_gate(lane, nonce, Some(&prepared.selection))?;
            let original = next.original_for_lane(lane);
            if original.is_some_and(|o| o.lane_id != lane) {
                return Err(original_conflict());
            }
            if original
                .and_then(|o| o.prior_prepared_selection())
                .is_some_and(|p| p != &prepared.selection)
            {
                return Err(ProviderError::unavailable(
                    "original_preparation_conflict",
                    "retry must preserve the previously prepared effective selection",
                ));
            }
            if original.and_then(|o| o.intent.as_ref()).is_some_and(|i| {
                i.parent != prepared.parent_id || i.candidate_inputs != prepared.inputs
            }) || (!prepared.inputs.iter().any(|i| i.role == "user")
                && !original.is_some_and(|o| o.request.purpose.utility()))
            {
                return Err(ProviderError::unavailable(
                    "original_preparation_conflict",
                    "native preparation changed the frozen parent or inputs",
                ));
            }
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
                    || next
                        .original_for_lane(lane)
                        .and_then(|o| {
                            o.attempts
                                .iter()
                                .find(|a| a.lane_id == lane && a.nonce == nonce)
                        })
                        .and_then(|a| a.chat_id.as_deref())
                        .is_some_and(|c| c != chat)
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
        let mut contradiction = false;
        self.update(|next| {
            if let Some(original) = next.original_for_lane(&rejection.lane_id) {
                if let Some(a) = original
                    .attempts
                    .iter()
                    .find(|a| a.lane_id == rejection.lane_id)
                {
                    if next
                        .native_selections
                        .iter()
                        .any(|r| r.lane_id == rejection.lane_id)
                        || (original.temporary_completed.as_deref() == Some(a.nonce.as_str()))
                    {
                        if !rejection.contradicts_accepted(a, original) {
                            return Err(original_pending());
                        }
                        contradiction = true;
                        return next.retain_conflict(NativeConflict::Rejected {
                            rejection: rejection.clone(),
                        });
                    }
                }
            }
            if next.lane_conflicted(&rejection.lane_id) {
                return Err(original_conflict());
            }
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
            let admission = next.native_admissions.remove(pos);
            if let Some(o) = next
                .originals
                .iter_mut()
                .find(|o| o.lane_id == rejection.lane_id)
            {
                if o.result.is_some() || o.temporary_completed.is_some() {
                    return Err(original_pending());
                }
                if o.intent.is_some() {
                    o.archive_attempt(admission, None)?;
                }
                o.result = Some(OriginalResult::unavailable(
                    OriginalDisposition::NativeRejected,
                ));
            }
            next.native_rejections.push_back(rejection);
            if next.native_rejections.len() > MAX_ORIGINAL_OPERATIONS {
                return Err(ProviderError::unavailable(
                    "native_selection_store_full",
                    "original lane retention quota exhausted",
                ));
            }
            Ok(true)
        })?;
        if contradiction {
            return Err(original_conflict());
        }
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
        if state.conflict_write_pending && state.lane_conflicted(lane) {
            return Err(original_pending());
        }
        let continuation_unavailable = state.lane_continuation_fenced(lane);
        Ok(NativeLaneEvidence {
            conflicted: state.lane_conflicted(lane),
            continuation_unavailable,
            continuation_blocks_projection: continuation_unavailable
                && (state.native_admissions.iter().any(|a| a.lane_id == lane)
                    || state.original_for_lane(lane).is_some_and(|o| {
                        o.result
                            .as_ref()
                            .is_none_or(|r| r.disposition != OriginalDisposition::Settled)
                    })),
            archived_attempt: state
                .original_for_lane(lane)
                .and_then(|o| o.attempts.iter().find(|a| a.lane_id == lane))
                .cloned(),
            temporary_completed: state
                .originals
                .iter()
                .find(|o| o.lane_id == lane && o.temporary_completed.is_some())
                .and_then(|o| o.attempts.iter().find(|a| a.lane_id == lane))
                .cloned(),
            rejection: state
                .native_rejections
                .iter()
                .find(|r| r.lane_id == lane)
                .cloned(),
            receipt: state
                .native_selections
                .iter()
                .find(|r| r.lane_id == lane)
                .map(|r| state.visible_receipt(r)),
            admission: state
                .native_admissions
                .iter()
                .find(|a| a.lane_id == lane)
                .cloned(),
        })
    }

    /// Invalidate only still-active local attempts whose continuation is
    /// fenced. This is not cancellation or remote cessation evidence.
    pub fn conflicted_native_attempts(&self) -> Result<Vec<Value>> {
        let state = self.data.lock().map_err(|_| original_pending())?;
        let fence = state.continuation_fence();
        Ok(state
            .native_admissions
            .iter()
            .filter(|a| fence.admission_fenced(&state, a, None))
            .map(|a| json!({"lane_id":a.lane_id,"nonce":a.nonce}))
            .collect())
    }

    pub fn native_attempt_for_event(
        &self,
        lane: &str,
        nonce: &str,
    ) -> Result<Option<NativeAdmission>> {
        let state = self.data.lock().map_err(|_| original_pending())?;
        self.sync_store_directory()?;
        Ok(state
            .original_for_lane(lane)
            .and_then(|o| {
                o.attempts
                    .iter()
                    .find(|a| a.lane_id == lane && a.nonce == nonce)
            })
            .or_else(|| {
                state
                    .native_admissions
                    .iter()
                    .find(|a| a.lane_id == lane && a.nonce == nonce)
            })
            .cloned())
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

    /// Commit positive temporary cessation before releasing the admission.
    /// The active Responses lease still exclusively owns public projection.
    pub fn release_temporary(&self, proof: NativeTemporaryCompletion) -> Result<()> {
        let mut contradiction = false;
        self.update(|next| {
            let lane = &proof.lane_id;
            if let Some(a) = next
                .original_for_lane(lane)
                .and_then(|o| o.attempts.iter().find(|a| proof.matches_admission(a)))
            {
                if next
                    .native_rejections
                    .iter()
                    .any(|r| r.matches_admission(a))
                {
                    contradiction = true;
                    return next.retain_conflict(NativeConflict::Temporary {
                        temporary_completion: NativeTemporaryConflict {
                            lane_id: lane.clone(),
                            nonce: proof.nonce.clone(),
                            chat_id: proof.chat_id.clone(),
                        },
                    });
                }
            }
            if next.lane_conflicted(lane) {
                // A possible effect on an already-fenced retry is not a
                // new grant or public settlement. Retain its exact fact.
                if let Some(a) = next
                    .native_admissions
                    .iter()
                    .find(|a| proof.matches_admission(a))
                    .cloned()
                {
                    if let Some(o) = next.originals.iter_mut().find(|o| o.lane_id == *lane) {
                        if !o.matches_attempt(&a) {
                            return Err(original_pending());
                        }
                        o.archive_attempt(a, proof.chat_id.as_deref())?;
                        contradiction = true;
                        return next.retain_conflict(NativeConflict::Temporary {
                            temporary_completion: NativeTemporaryConflict {
                                lane_id: lane.clone(),
                                nonce: proof.nonce.clone(),
                                chat_id: proof.chat_id.clone(),
                            },
                        });
                    }
                }
                return Err(original_conflict());
            }
            let Some(pos) = next
                .native_admissions
                .iter()
                .position(|a| &a.lane_id == lane && a.nonce == proof.nonce)
            else {
                if let Some(o) = next.original_for_lane(lane) {
                    if o.temporary_completed.as_deref() != Some(proof.nonce.as_str())
                        || !o
                            .attempts
                            .iter()
                            .any(|a| proof.matches_admission(a) && a.chat_id == proof.chat_id)
                    {
                        return Err(original_pending());
                    }
                } else if next.native_admissions.iter().any(|a| &a.lane_id == lane)
                    || next.native_rejections.iter().any(|r| &r.lane_id == lane)
                {
                    return Err(original_pending());
                }
                // Non-original control temporaries have no retained chat.
                return Ok(false);
            };
            let admission = next.native_admissions[pos].clone();
            if !proof.matches_admission(&admission)
                || next.native_selections.iter().any(|r| &r.lane_id == lane)
            {
                return Err(original_pending());
            }
            if let Some(o) = next.originals.iter_mut().find(|o| &o.lane_id == lane) {
                if o.result.is_some()
                    || o.intent.as_ref().is_none_or(|i| !i.temporary)
                    || !o.matches_attempt(&admission)
                {
                    return Err(original_pending());
                }
                o.archive_attempt(admission, proof.chat_id.as_deref())?;
                o.temporary_completed = Some(proof.nonce.clone());
            }
            next.native_admissions.remove(pos);
            Ok(true)
        })?;
        if contradiction {
            return Err(original_conflict());
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn native_receipt(&self, lane: &str) -> Option<NativeTurnReceipt> {
        let state = self.data.lock().ok()?;
        state
            .native_selections
            .iter()
            .find(|r| r.lane_id == lane)
            .map(|r| state.visible_receipt(r))
    }

    pub fn continuation_bindings(&self, lane: &str, nonce: &str, chat: &str) -> Result<Vec<Value>> {
        let state = self.data.lock().map_err(|_| original_pending())?;
        let a = state.native_gate(lane, nonce, None)?;
        if ![a.chat_id.as_deref(), a.source_chat.as_deref()].contains(&Some(chat)) {
            return Err(original_pending());
        }
        self.sync_store_directory()?;
        let fence = state.continuation_fence();
        Ok(state
            .native_selections
            .iter()
            .filter(|r| {
                r.chat_id == chat && r.outcome == NativeOutcome::Settled && !fence.receipt_fenced(r)
            })
            .map(NativeTurnReceipt::value)
            .collect())
    }

    #[cfg(test)]
    pub fn native_bindings(&self, chat: &str) -> Result<Vec<Value>> {
        let state = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread map lock poisoned")
        })?;
        self.sync_store_directory()?;
        Ok(state
            .native_selections
            .iter()
            .filter(|r| {
                r.chat_id == chat && !state.conflicted(r) && r.outcome == NativeOutcome::Settled
            })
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
        receipt: NativeTurnReceipt,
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
        let mut continuation_blocked = false;
        self.update(|next| {
            let admission = next
                .native_admissions
                .iter()
                .find(|a| a.lane_id == receipt.lane_id)
                .cloned();
            let original = next.original_for_lane(&receipt.lane_id);
            let archived =
                original.and_then(|o| o.attempts.iter().find(|a| a.lane_id == receipt.lane_id));
            let proof = archived.or(admission.as_ref());
            let exact_existing = next.native_selections.iter().any(|r| r == &receipt);
            if (!exact_existing && nonce.is_none())
                || (nonce.is_some() && proof.is_some_and(|a| nonce != Some(a.nonce.as_str())))
                || (!exact_existing
                    && original.is_some_and(|o| o.intent.is_some())
                    && proof.is_none())
            {
                return Err(ProviderError::unavailable(
                    "native_selection_receipt_unadmitted",
                    "receipt does not match original admission nonce",
                ));
            }
            if proof.is_some_and(|a| {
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
                            && !proof.is_some_and(|a| a.stop_confirmed))))
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "terminal effect lacks original owner recovery proof",
                ));
            }
            if let Some(a) = archived {
                if next
                    .native_rejections
                    .iter()
                    .any(|r| r.matches_admission(a))
                {
                    // A later accepted fact contradicts positive no-effect
                    // evidence. Do not install it as a selection or rewrite
                    // the previous attempt/result, even after a retry.
                    conflict = true;
                    return next.retain_conflict(NativeConflict::Accepted(receipt.clone()));
                }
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
            if let Some(o) = original {
                if !o.accepts_receipt(&receipt) {
                    return Err(original_pending());
                }
            }
            let existing_lane = next
                .native_selections
                .iter()
                .any(|r| r.lane_id == receipt.lane_id);
            let exact = next.native_selections.iter().any(|r| r == &receipt);
            conflict = next.conflicted(&receipt)
                || next.native_selections.iter().any(|r| {
                    r != &receipt && (r.lane_id == receipt.lane_id || r.same_head(&receipt))
                });
            let mut changed = false;
            if conflict && !exact {
                // An already-fenced retry may still produce an actual
                // accepted effect. Retain its exact fact without publishing
                // a binding or marking the original recovered.
                if let Some(a) = admission.clone() {
                    if let Some(o) = next
                        .originals
                        .iter_mut()
                        .find(|o| o.lane_id == receipt.lane_id)
                    {
                        if o.intent.is_some() {
                            if !o.matches_attempt(&a) {
                                return Err(original_pending());
                            }
                            o.archive_attempt(a, Some(&receipt.chat_id))?;
                        }
                    }
                }
                changed |= next.retain_conflict(NativeConflict::Accepted(receipt.clone()))?;
            }
            if !existing_lane && !exact {
                next.native_selections.push_back(receipt.clone());
                changed = true;
            }
            if !conflict {
                let original = next
                    .originals
                    .iter()
                    .position(|o| o.lane_id == receipt.lane_id);
                continuation_blocked = next.lane_continuation_fenced(&receipt.lane_id)
                    && (!exact || admission.is_some());
                if let Some(pos) = original {
                    if next.originals[pos].intent.is_some() {
                        if let Some(admission) = admission.clone() {
                            if !next.originals[pos].matches_attempt(&admission) {
                                return Err(original_pending());
                            }
                            let before = next.originals[pos].attempts.len();
                            next.originals[pos]
                                .archive_attempt(admission, Some(&receipt.chat_id))?;
                            changed |= next.originals[pos].attempts.len() != before;
                        }
                    }
                    if recovery.is_some_and(|active| {
                        !active.contains(&next.originals[pos].request.thread_key)
                    }) {
                        changed |= Self::recover_original_at(next, pos)?;
                    }
                }
                if original.is_none() && !continuation_blocked {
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
                                        response_id: next
                                            .originals
                                            .iter()
                                            .find(|o| o.lane_id == receipt.lane_id)
                                            .map(|o| o.response_id.clone())
                                            .unwrap_or_else(|| receipt.lane_id.clone()),
                                        lane_id: Some(receipt.lane_id.clone()),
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
                                if next.entries.len() > MAX_CURRENT_BINDINGS {
                                    return Err(ProviderError::unavailable(
                                        "response_thread_map_full",
                                        "current binding quota exhausted",
                                    ));
                                }
                                changed = true;
                            }
                        }
                    }
                }
                let before = next.native_admissions.len();
                next.native_admissions.retain(|a| {
                    if a.lane_id != receipt.lane_id {
                        return true;
                    }
                    if let Some(o) = next.originals.iter().find(|o| o.lane_id == a.lane_id) {
                        return o.result.is_none();
                    }
                    continuation_blocked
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
            if next.native_selections.len() > MAX_ORIGINAL_OPERATIONS {
                return Err(ProviderError::unavailable(
                    "native_selection_store_full",
                    "original lane retention quota exhausted",
                ));
            }
            Ok(changed)
        })?;
        if conflict {
            return Err(ProviderError::unavailable(
                "native_selection_receipt_conflict",
                "conflicting original lane or conversation head",
            ));
        }
        if continuation_blocked {
            return Err(continuation_unavailable());
        }
        Ok(())
    }

    fn response_matches_receipt(entry: &ThreadEntry, receipt: &NativeTurnReceipt) -> bool {
        entry.chat_id == receipt.chat_id
            && entry.project_id == receipt.selection.project_id
            && entry.native.as_ref().is_some_and(|n| {
                n.original_lane() == receipt.lane_id
                    && n.remote_head.as_deref() == Some(receipt.remote_head.as_str())
            })
    }

    pub fn record(&self, entries: impl IntoIterator<Item = (String, ThreadEntry)>) -> Result<()> {
        self.update(|next| {
            Self::record_entries(next, entries)?;
            Ok(true)
        })
    }
    fn record_entries(
        next: &mut ThreadFile,
        entries: impl IntoIterator<Item = (String, ThreadEntry)>,
    ) -> Result<()> {
        for (key, entry) in entries {
            let lane = entry.native.as_ref().map(|n| n.original_lane());
            if next.thread_continuation_fenced(&key)
                || lane.is_some_and(|l| next.lane_continuation_fenced(l))
            {
                return Err(continuation_unavailable());
            }
            if next
                .native_admissions
                .iter()
                .any(|a| a.response_key.as_ref() == Some(&key) && Some(a.lane_id.as_str()) != lane)
            {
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
                .any(|r| !next.conflicted(r) && Self::response_matches_receipt(&entry, r))
            {
                next.native_admissions.retain(|a| {
                    Some(a.lane_id.as_str()) != lane
                        || next
                            .originals
                            .iter()
                            .any(|o| o.lane_id == a.lane_id && o.result.is_none())
                });
            }
            if let Some(pos) = next
                .entries
                .iter()
                .position(|(existing, _)| existing == &key)
            {
                next.entries.remove(pos);
            }
            next.entries.push_back((key, entry));
            if next.entries.len() > MAX_CURRENT_BINDINGS {
                return Err(ProviderError::unavailable(
                    "response_thread_map_full",
                    "current binding quota exhausted",
                ));
            }
        }
        Ok(())
    }

    // One atomic publication path for normal facts and a proven metadata-only
    // activation rollback. The caller updates its in-memory owner after rename,
    // before directory fsync, so an ambiguous sync never enables replay.
    fn write_store_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
        if bytes.len() > MAX_STATE_BYTES {
            return Err(ProviderError::unavailable(
                "response_thread_map_full",
                "response thread map exceeds storage bound",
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
            writer.write_all(bytes)?;
            writer.flush()?;
            writer.get_ref().sync_all()?;
            fs::rename(&tmp, path)
        };
        if let Err(err) = write() {
            let _ = fs::remove_file(&tmp);
            return Err(ProviderError::internal(
                "response_thread_map_write",
                err.to_string(),
            ));
        }
        Ok(())
    }

    fn update(&self, change: impl FnOnce(&mut ThreadFile) -> Result<bool>) -> Result<()> {
        let mut guard = self.data.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_write", "thread map lock poisoned")
        })?;
        let mut next = guard.clone();
        if !change(&mut next)? && !guard.conflict_write_pending {
            // A prior rename followed by directory sync failure remains a
            // no-replay receipt; re-establish durability before success.
            self.sync_store_directory()?;
            return Ok(());
        }
        next.conflict_write_pending = false;
        if let Some((path, _)) = &self.store {
            let bytes = serde_json::to_vec(&next).map_err(|err| {
                ProviderError::internal("response_thread_map_write", err.to_string())
            })?;
            if let Err(err) = Self::write_store_bytes(path, &bytes) {
                if next.native_conflicts != guard.native_conflicts {
                    next.conflict_write_pending = true;
                    *guard = next;
                }
                return Err(err);
            }
            *guard = next;
            self.sync_store_directory()?;
        } else {
            *guard = next;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod native_receipt_tests {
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
        assert_eq!(before["writer_schema"], THREAD_SCHEMA_VERSION);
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
            "writer_schema":THREAD_SCHEMA_VERSION,"activation_fence_version":ACTIVATION_FENCE_VERSION,"phase":"committed",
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
        assert_eq!(upgraded["disk_schema"], THREAD_SCHEMA_VERSION);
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
                lane_id: None,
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
        assert_eq!(disk["schema_version"], THREAD_SCHEMA_VERSION);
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
        let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            disk["native_selections"][1],
            serde_json::to_value(&latest).unwrap()
        );
        assert_eq!(disk["native_conflicts"].as_array().unwrap().len(), 1);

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
    fn original_identity_and_current_binding_survive_beyond_retention_windows() {
        use crate::{
            producer::{OriginalRequest, Purpose},
            project::OwnerIdentity,
        };
        let map = ResponseThreadMap::default();
        let owner = OwnerIdentity {
            account_id: "account-fixture".into(),
            user_id: "user-fixture".into(),
        };
        let authority = crate::producer::ProducerAuthority {
            route: "fixture".into(),
            scope: "scope".into(),
            corpus_id: Some("corpus".into()),
            installation_id: Some("install".into()),
            wire_only: true,
            persistent: None,
        };
        map.provision_producer_cohort(authority.clone()).unwrap();
        let intent = || OriginalIntent {
            project_scope: crate::producer::ProjectScope::Existing {
                project_id: "g-p-fixture".into(),
            },
            prior: None,
            input: Some(NativeResponseInput {
                len: 1,
                digest: [7; 32],
            }),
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
            temporary: false,
        };
        let request = |i: usize| OriginalRequest {
            key: format!("raw:\"op{i}\""),
            thread_key: format!("raw:\"thread{i}\""),
            turn_key: format!("raw:\"op{i}\""),
            purpose: Purpose::Raw,
            window: None,
            scope: "scope".into(),
            fingerprint: sha256_bytes(i.to_string().as_bytes()),
            authority: Some(authority.clone()),
        };
        for i in 0..520 {
            let op = request(i);
            let response = format!("resp_{i}");
            let lane = format!("lane_{i}");
            map.reserve_original(
                &op,
                &response,
                &lane,
                true,
                None,
                &owner,
                intent(),
                false,
                None,
            )
            .unwrap();
            map.bind_original_project(&op, Some("g-p-fixture".into()))
                .unwrap();
            let mut r = receipt(&lane, &format!("head-{i}"), "max");
            r.selection.user_id = Some("user-fixture".into());
            let mut a = admission(&lane, Some(&op.thread_key));
            a.chat_id = None;
            a.expected_user_id = Some("user-fixture".into());
            map.reserve_native(a.clone()).unwrap();
            map.prepare_native(&lane, &a.nonce, prepared(&r)).unwrap();
            map.record_native(r, Some(&a.nonce)).unwrap();
            let entry = (
                op.thread_key.clone(),
                ThreadEntry {
                    chat_id: "chat-fixture".into(),
                    account_id: Some("account-fixture".into()),
                    project_id: Some("g-p-fixture".into()),
                    input_len: 1,
                    prefix_sha256: [7; 32],
                    native: Some(ThreadBinding {
                        response_id: response.clone(),
                        lane_id: Some(lane),
                        remote_head: Some(format!("head-{i}")),
                        request_input_len: 1,
                        request_input_sha256: [7; 32],
                        output_unavailable: false,
                    }),
                },
            );
            map.settle_original(
                &op,
                Some(&json!({"id":response,"status":"completed","output":[]})),
                Some(entry),
            )
            .unwrap();
        }
        assert_eq!(
            map.original_result(&request(0)).unwrap_err().code,
            "original_output_unavailable"
        );
        let mut changed = request(0);
        changed.fingerprint = [3; 32];
        assert_eq!(
            map.original_result(&changed).unwrap_err().code,
            "original_operation_conflict"
        );
        assert!(map.get(&request(0).thread_key).is_some());
        assert!(map.native_receipt("lane_0").is_some());
        assert_eq!(
            map.original_result(&request(519)).unwrap().unwrap()["id"],
            "resp_519"
        );
        assert!(map
            .reserve_original(
                &request(0),
                "resp_replay",
                "lane_replay",
                true,
                None,
                &owner,
                intent(),
                false,
                None
            )
            .is_err());
    }

    #[test]
    fn original_phase_fault_prefix_first_and_legacy_newer_head_recovery() {
        use crate::{
            producer::{OriginalRequest, ProducerAuthority, ProjectScope, Purpose},
            project::OwnerIdentity,
        };
        for legacy in [false, true] {
            let dir =
                std::env::temp_dir().join(format!("original-fault-{}", random_hex(8).unwrap()));
            crate::config::ensure_private_dir(&dir).unwrap();
            let path = dir.join("response_threads.json");
            let saved = dir.join("saved");
            let map = ResponseThreadMap::open(&dir).unwrap();
            let authority = ProducerAuthority {
                route: "fixture".into(),
                scope: "scope".into(),
                corpus_id: Some("corpus".into()),
                installation_id: Some("install".into()),
                wire_only: true,
                persistent: None,
            };
            map.provision_producer_cohort(authority.clone()).unwrap();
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
                project_scope: ProjectScope::Existing {
                    project_id: "g-p-fixture".into(),
                },
                prior: None,
                input: Some(NativeResponseInput {
                    len: 1,
                    digest: [7; 32],
                }),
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
                temporary: false,
            };
            let before = fs::read(&path).unwrap();
            fs::rename(&path, &saved).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(map
                .reserve_original(
                    &op,
                    "resp",
                    "lane",
                    true,
                    None,
                    &owner,
                    intent.clone(),
                    false,
                    None
                )
                .is_err());
            assert!(map.original_resume_ids(&op, false).unwrap().is_none());
            fs::remove_dir(&path).unwrap();
            fs::rename(&saved, &path).unwrap();
            assert_eq!(fs::read(&path).unwrap(), before);
            map.reserve_original(&op, "resp", "lane", true, None, &owner, intent, false, None)
                .unwrap();
            map.bind_original_project(&op, Some("g-p-fixture".into()))
                .unwrap();
            let mut r = receipt("lane", "head", "max");
            r.selection.user_id = Some("user-fixture".into());
            let mut a = admission("lane", Some(&op.thread_key));
            a.chat_id = None;
            a.expected_user_id = Some("user-fixture".into());
            map.reserve_native(a.clone()).unwrap();
            let mut bad = prepared(&r);
            bad.parent_id = "wrong-parent".into();
            assert!(map.prepare_native("lane", &a.nonce, bad).is_err());
            assert!(map.native_admission("lane").unwrap().prepared.is_none());
            map.prepare_native("lane", &a.nonce, prepared(&r)).unwrap();
            map.record_native(r.clone(), Some(&a.nonce)).unwrap();
            let entry = ThreadEntry {
                chat_id: r.chat_id.clone(),
                account_id: Some(owner.account_id.clone()),
                project_id: r.selection.project_id.clone(),
                input_len: 2,
                prefix_sha256: [8; 32],
                native: Some(ThreadBinding {
                    response_id: "resp".into(),
                    lane_id: Some("lane".into()),
                    remote_head: Some("head".into()),
                    request_input_len: 1,
                    request_input_sha256: [7; 32],
                    output_unavailable: false,
                }),
            };
            map.record([(op.thread_key.clone(), entry.clone())])
                .unwrap();
            assert!(map.native_admission("lane").is_some());
            drop(map);
            if legacy {
                // Exact v5 crash shape: prefix committed, original result missing,
                // admission already removed by the old writer, later current head.
                let mut disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                disk["schema_version"] = json!(5);
                disk.as_object_mut().unwrap().remove("producer_cohorts");
                disk["native_admissions"] = json!([]);
                let orig = disk["originals"][0].as_object_mut().unwrap();
                for field in ["intent", "attempts", "temporary_completed"] {
                    orig.remove(field);
                }
                let request = orig["request"].as_object_mut().unwrap();
                request.remove("authority");
                request.insert("key".into(), json!("raw:[\"scope\",\"op\"]"));
                request.insert("turn_key".into(), json!("raw:[\"scope\",\"op\"]"));
                request.insert("thread_key".into(), json!("raw:[\"scope\",\"thread\"]"));
                let mut newer = entry.clone();
                newer.native.as_mut().unwrap().response_id = "resp-newer".into();
                newer.native.as_mut().unwrap().lane_id = Some("lane-newer".into());
                newer.native.as_mut().unwrap().remote_head = Some("head-newer".into());
                disk["entries"] = json!([["raw:[\"scope\",\"thread\"]", newer]]);
                fs::write(&path, serde_json::to_vec(&disk).unwrap()).unwrap();
            }
            let map = ResponseThreadMap::open(&dir).unwrap();
            assert_eq!(
                map.original_result(&op).unwrap_err().code,
                "original_output_unavailable"
            );
            assert!(map.native_admission("lane").is_none());
            let after: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                after["originals"][0]["result"]["disposition"],
                "projection_unavailable"
            );
            assert_eq!(
                after["entries"][0][1]["native"]["response_id"],
                if legacy { "resp-newer" } else { "resp" }
            );
            assert_eq!(
                after["entries"][0][1]["prefix_sha256"],
                json!(vec![8u8; 32])
            );
            drop(map);
            let reopened = ResponseThreadMap::open(&dir).unwrap();
            assert_eq!(
                reopened.original_result(&op).unwrap_err().code,
                "original_output_unavailable"
            );
            drop(reopened);
            fs::remove_dir_all(dir).unwrap();
        }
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
                lane_id: None,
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
    pub(crate) fn w37_original_fixture(
        map: &ResponseThreadMap,
    ) -> (
        crate::producer::OriginalRequest,
        crate::project::OwnerIdentity,
        OriginalIntent,
        NativeAdmission,
        NativeTurnReceipt,
    ) {
        w37_original_fixture_mode(map, true, true)
    }

    fn w37_original_fixture_mode(
        map: &ResponseThreadMap,
        prepare: bool,
        reject: bool,
    ) -> (
        crate::producer::OriginalRequest,
        crate::project::OwnerIdentity,
        OriginalIntent,
        NativeAdmission,
        NativeTurnReceipt,
    ) {
        use crate::{
            producer::{OriginalRequest, ProducerAuthority, ProjectScope, Purpose},
            project::OwnerIdentity,
        };
        let authority = ProducerAuthority {
            route: "fixture".into(),
            scope: "scope".into(),
            corpus_id: Some("corpus".into()),
            installation_id: Some("install".into()),
            wire_only: true,
            persistent: None,
        };
        map.provision_producer_cohort(authority.clone()).unwrap();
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
            project_scope: ProjectScope::Existing {
                project_id: "g-p-fixture".into(),
            },
            prior: None,
            input: Some(NativeResponseInput {
                len: 1,
                digest: [7; 32],
            }),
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
            temporary: false,
        };
        map.reserve_original(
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
        map.bind_original_project(&op, Some("g-p-fixture".into()))
            .unwrap();
        let mut a = admission("lane", Some(&op.thread_key));
        a.chat_id = None;
        a.expected_user_id = Some("user-fixture".into());
        let mut r = receipt("lane", "head", "max");
        r.selection.user_id = Some("user-fixture".into());
        map.reserve_native(a.clone()).unwrap();
        if prepare {
            map.prepare_native("lane", &a.nonce, prepared(&r)).unwrap();
        }
        // Prepared owner wrote successfully but ACK was unavailable. A
        // positive pre-dispatch rejection from that same attempt is stored.
        let rejection = NativeRejection::from_value(
            &a,
            &json!({
                "state":"error","error":"native_preparation_unconfirmed",
                "pre_dispatch":true,"lane_id":"lane","generating":false
            }),
        )
        .unwrap();
        if reject {
            map.reject_native(rejection).unwrap();
        }
        (op, owner, intent, a, r)
    }

    #[test]
    fn w36_late_exact_contradiction_fences_retry() {
        let dir = std::env::temp_dir().join(format!("w36-conflict-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let map = ResponseThreadMap::open(&dir).unwrap();
        let (op, owner, intent, a, r) = w37_original_fixture(&map);
        assert!(map.record_native(r.clone(), Some("wrong-nonce")).is_err());
        let mut wrong = r.clone();
        wrong.selection.user_id = Some("wrong-user".into());
        assert!(map.record_native(wrong, Some(&a.nonce)).is_err());
        assert!(map.inspect_original(&op, true, None).is_ok());
        let file = dir.join("response_threads.json");
        let backup = dir.join("backup");
        std::fs::rename(&file, &backup).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert_eq!(
            map.record_native(r.clone(), Some(&a.nonce))
                .unwrap_err()
                .code,
            "response_thread_map_write"
        );
        // Even before persistence is restored, the owner cannot grant a retry.
        assert!(map.inspect_original(&op, true, None).is_err());
        assert!(map
            .reserve_original(
                &op,
                "resp",
                "lane-retry",
                true,
                None,
                &owner,
                intent.clone(),
                true,
                None
            )
            .is_err());
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&backup, &file).unwrap();
        let err = map.record_native(r.clone(), Some(&a.nonce)).unwrap_err();
        assert_eq!(err.code, "native_selection_receipt_conflict");
        assert_eq!(
            map.record_native(r, Some(&a.nonce)).unwrap_err().code,
            err.code
        );
        assert!(map.native_lane_evidence("lane").unwrap().conflicted);
        assert!(map.native_receipt("lane").is_none());
        println!("late exact accepted receipt returned {}", err.code);
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        let inspect = map.inspect_original(&op, true, None);
        let reserve = map.reserve_original(
            &op,
            "resp",
            "lane-retry",
            true,
            None,
            &owner,
            intent,
            true,
            None,
        );
        println!("after restart inspect={:?} reserve={:?}", inspect, reserve);
        assert!(inspect.is_err());
        assert!(
            reserve.is_err(),
            "same-nonce positive contradictory evidence must fence every retry"
        );
        assert!(map.native_lane_evidence("lane").unwrap().conflicted);
        drop(map);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w36_retry_retains_prepared_pair() {
        let dir = std::env::temp_dir().join(format!("w37-retry-pair-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let map = ResponseThreadMap::open(&dir).unwrap();
        let (op, owner, intent, a, mut r) = w37_original_fixture(&map);
        map.reserve_original(
            &op,
            "resp",
            "lane-retry",
            true,
            None,
            &owner,
            intent,
            true,
            None,
        )
        .unwrap();
        let mut b = admission("lane-retry", Some(&op.thread_key));
        b.chat_id = None;
        b.expected_user_id = Some("user-fixture".into());
        map.reserve_native(b.clone()).unwrap();
        assert_eq!(
            map.retry_prepared_selection("lane-retry", &b.nonce)
                .unwrap(),
            Some(r.selection.value())
        );
        let old = r.clone();
        r.selection.thinking_effort = Some("standard".into());
        let changed = map.prepare_native("lane-retry", &b.nonce, prepared(&r));
        println!("archived prepared max -> retry standard: {:?}", changed);
        assert!(
            changed.is_err(),
            "retry must not silently change already prepared selection"
        );
        map.prepare_native("lane-retry", &b.nonce, prepared(&old))
            .unwrap();
        map.confirm_native_preparation("lane-retry", &b.nonce)
            .unwrap();
        assert!(map.record_native(old.clone(), Some(&a.nonce)).is_err());
        assert!(map
            .confirm_native_preparation("lane-retry", &b.nonce)
            .is_err());
        assert!(map
            .prepare_native("lane-retry", &b.nonce, prepared(&r))
            .is_err());
        assert!(map.native_lane_evidence("lane-retry").unwrap().conflicted);
        assert!(map.inspect_original(&op, true, None).is_err());
        // A real possible effect on the newer lane is not stopped or made
        // public by the conflict. Retain the fact without releasing it.
        let mut accepted = old;
        accepted.lane_id = "lane-retry".into();
        accepted.chat_id = "retry-assigned".into();
        accepted.remote_head = "retry-head".into();
        assert!(map.record_native(accepted, Some(&b.nonce)).is_err());
        assert!(map.native_bindings("retry-assigned").unwrap().is_empty());
        assert!(map.native_admission("lane-retry").is_some());
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert!(map.native_lane_evidence("lane").unwrap().conflicted);
        assert!(map.native_lane_evidence("lane-retry").unwrap().conflicted);
        assert!(map.native_admission("lane-retry").is_some());
        drop(map);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w37_converse_late_rejection_preserves_first_public_result() {
        let dir = std::env::temp_dir().join(format!("w37-converse-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let map = ResponseThreadMap::open(&dir).unwrap();
        let (op, _, _, a, r) = w37_original_fixture_mode(&map, true, false);
        map.record_native(r.clone(), Some(&a.nonce)).unwrap();
        let response = json!({"id":"resp","status":"completed","output":[]});
        let binding = ThreadEntry {
            chat_id: r.chat_id.clone(),
            account_id: Some(r.selection.account_id.clone()),
            project_id: r.selection.project_id.clone(),
            input_len: 1,
            prefix_sha256: [7; 32],
            native: Some(ThreadBinding {
                response_id: "resp".into(),
                lane_id: Some("lane".into()),
                remote_head: Some(r.remote_head.clone()),
                request_input_len: 1,
                request_input_sha256: [7; 32],
                output_unavailable: false,
            }),
        };
        map.settle_original(&op, Some(&response), Some((op.thread_key.clone(), binding)))
            .unwrap();
        let file = dir.join("response_threads.json");
        let before: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let raw = json!({"state":"error","error":"native_preparation_unconfirmed","pre_dispatch":true,
            "lane_id":"lane","generating":false});
        let mut wrong = a.clone();
        wrong.nonce = random_hex(16).unwrap();
        assert!(map
            .reject_native(NativeRejection::from_value(&wrong, &raw).unwrap())
            .is_err());
        wrong = a.clone();
        wrong.expected_user_id = Some("wrong-user".into());
        assert!(map
            .reject_native(NativeRejection::from_value(&wrong, &raw).unwrap())
            .is_err());
        assert_eq!(
            map.inspect_original(&op, false, None).unwrap(),
            Some(response)
        );
        let rejected = NativeRejection::from_value(&a, &raw).unwrap();
        for _ in 0..2 {
            assert_eq!(
                map.reject_native(rejected.clone()).unwrap_err().code,
                "original_operation_conflict"
            );
        }
        let after: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(after["originals"], before["originals"]);
        assert_eq!(after["entries"], before["entries"]);
        assert_eq!(after["native_selections"], before["native_selections"]);
        assert_eq!(after["native_conflicts"].as_array().unwrap().len(), 1);
        assert!(map.native_bindings(&r.chat_id).unwrap().is_empty());
        assert!(map.inspect_original(&op, false, None).is_err());
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert!(map.native_lane_evidence("lane").unwrap().conflicted);
        assert!(map.inspect_original(&op, true, None).is_err());
        drop(map);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w37_no_prior_preparation_uses_existing_resolver_and_reserved_retry_fences() {
        for prepare in [false, true] {
            let map = ResponseThreadMap::default();
            let (op, owner, intent, a, mut r) = w37_original_fixture_mode(&map, prepare, true);
            map.reserve_original(
                &op,
                "resp",
                "retry",
                true,
                None,
                &owner,
                intent.clone(),
                true,
                None,
            )
            .unwrap();
            // The archived rejection belongs to the prior lane. The reserved
            // retry has not been admitted and can exactly reenter without
            // creating a third lane or forgetting that archived attempt.
            assert!(map.original_result(&op).unwrap().is_none());
            let resumed = map.original_resume_ids(&op, false).unwrap().unwrap();
            assert_eq!(resumed.lane_id, "retry");
            map.reserve_original(
                &op, "resp", "retry", true, None, &owner, intent, false, None,
            )
            .unwrap();
            let mut b = admission("retry", Some(&op.thread_key));
            b.chat_id = None;
            b.expected_user_id = Some("user-fixture".into());
            map.reserve_native(b.clone()).unwrap();
            if prepare {
                assert!(map.record_native(r.clone(), Some(&a.nonce)).is_err());
                assert!(map.retry_prepared_selection("retry", &b.nonce).is_err());
                assert!(map.prepare_native("retry", &b.nonce, prepared(&r)).is_err());
            } else {
                assert_eq!(
                    map.retry_prepared_selection("retry", &b.nonce).unwrap(),
                    None
                );
                r.selection.thinking_effort = Some("standard".into());
                map.prepare_native("retry", &b.nonce, prepared(&r)).unwrap();
                map.confirm_native_preparation("retry", &b.nonce).unwrap();
            }
        }
    }

    #[test]
    fn w37_canonical_daemon_corpus_containment_and_revalidation() {
        use crate::producer::{
            OriginalRequest, PersistentRoute, ProducerAuthority, ProducerCohort, Purpose,
        };
        use codex_daemon_client::{CodexAuthEvidence, CodexBinding, CodexRoute};

        let tmp = std::env::temp_dir().join(format!("cohort-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&tmp).unwrap();
        let tmp = fs::canonicalize(tmp).unwrap();
        let make = |name: &str, sessions: &str, home: &str| {
            let root = tmp.join(sessions);
            let home = tmp.join(home);
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(&home).unwrap();
            ProducerAuthority {
                route: name.into(),
                scope: format!("scope-{name}"),
                corpus_id: Some(format!("corpus-{name}")),
                installation_id: Some(format!("install-{name}")),
                wire_only: false,
                persistent: Some(PersistentRoute {
                    owner: Some(CodexBinding {
                        route: CodexRoute::Socket {
                            path: tmp.join(format!("{name}.sock")),
                        },
                        reported_home: home.clone(),
                        auth: CodexAuthEvidence {
                            requires_openai_auth: true,
                            account_type: Some("chatgpt".into()),
                            user_id: Some("fixture".into()),
                        },
                    }),
                    sqlite_index: None,
                    sqlite_home: Some(home),
                    sessions_root: root,
                    model_provider: "fixture-provider".into(),
                }),
            }
        };
        let a = make("a", "sessions", "home-a");
        let b = make("b", "sessions/nested", "home-b");
        let c = make("c", "sessions-disjoint", "home-c");
        let d = make("d", "sessions-d", "home-a/nested");
        let e = make("e", "home-a/cross", "home-e");
        let f = make("f", "sessions", "home-f");
        let req = |authority: &ProducerAuthority| OriginalRequest {
            key: "raw:\"fixture\"".into(),
            thread_key: "raw:\"thread\"".into(),
            turn_key: "raw:\"fixture\"".into(),
            purpose: Purpose::Raw,
            window: None,
            scope: authority.scope.clone(),
            fingerprint: [9; 32],
            authority: Some(authority.clone()),
        };
        for (i, (first, second)) in [
            (&a, &b),
            (&b, &a),
            (&a, &d),
            (&d, &a),
            (&a, &e),
            (&e, &a),
            (&a, &f),
        ]
        .into_iter()
        .enumerate()
        {
            let state = tmp.join(format!("state-{i}"));
            crate::config::ensure_private_dir(&state).unwrap();
            let map = ResponseThreadMap::open(&state).unwrap();
            map.provision_producer_cohort(first.clone()).unwrap();
            let file = state.join("response_threads.json");
            let before = fs::read(&file).unwrap();
            map.provision_producer_cohort(first.clone()).unwrap();
            assert_eq!(fs::read(&file).unwrap(), before);
            assert_eq!(
                map.provision_producer_cohort(second.clone())
                    .unwrap_err()
                    .code,
                "producer_cohort_conflict"
            );
            assert_eq!(fs::read(&file).unwrap(), before);
            assert!(map.producer_cohort_admitted(&req(first)).unwrap());
            assert!(!map.producer_cohort_admitted(&req(second)).unwrap());
            assert!(ResponseThreadMap::profile_route_admitted(&state, first).unwrap());
            map.provision_producer_cohort(c.clone()).unwrap();
            assert!(map.producer_cohort_admitted(&req(&c)).unwrap());
            drop(map);
            assert!(ResponseThreadMap::open(&state).is_ok());
            let mut disk: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            disk["producer_cohorts"].as_array_mut().unwrap().push(
                serde_json::to_value(ProducerCohort::capture(second.clone()).unwrap()).unwrap(),
            );
            let invalid = serde_json::to_vec(&disk).unwrap();
            fs::write(&file, &invalid).unwrap();
            assert!(ResponseThreadMap::open(&state).is_err());
            assert!(ResponseThreadMap::profile_route_admitted(&state, first).is_err());
            assert_eq!(fs::read(&file).unwrap(), invalid);
        }
        let state = tmp.join("revalidation");
        crate::config::ensure_private_dir(&state).unwrap();
        let map = ResponseThreadMap::open(&state).unwrap();
        map.provision_producer_cohort(a.clone()).unwrap();
        let alias = tmp.join("alias");
        std::os::unix::fs::symlink(tmp.join("sessions"), &alias).unwrap();
        let mut alias_authority = a.clone();
        alias_authority.persistent.as_mut().unwrap().sessions_root = alias;
        assert!(ProducerCohort::capture(alias_authority).is_err());
        fs::rename(tmp.join("sessions"), tmp.join("old-sessions")).unwrap();
        fs::create_dir(tmp.join("sessions")).unwrap();
        assert_eq!(
            map.producer_cohort_admitted(&req(&a)).unwrap_err().code,
            "producer_cohort_conflict"
        );
        assert!(!ResponseThreadMap::profile_route_admitted(&state, &a).unwrap());
        assert_eq!(
            map.provision_producer_cohort(a.clone()).unwrap_err().code,
            "producer_cohort_conflict"
        );
        drop(map);
        let file = state.join("response_threads.json");
        let mut disk: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        disk["producer_cohorts"][0]
            .as_object_mut()
            .unwrap()
            .remove("physical_sqlite_home");
        let invalid = serde_json::to_vec(&disk).unwrap();
        fs::write(&file, &invalid).unwrap();
        assert!(ResponseThreadMap::open(&state).is_err());
        assert_eq!(fs::read(&file).unwrap(), invalid);
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn w37_temporary_retained_completion_write_failure_and_restart() {
        use crate::{
            producer::{OriginalRequest, ProducerAuthority, ProjectScope, Purpose},
            project::OwnerIdentity,
        };
        let dir = std::env::temp_dir().join(format!("w37-temp-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let map = ResponseThreadMap::open(&dir).unwrap();
        let authority = ProducerAuthority {
            route: "fixture".into(),
            scope: "scope".into(),
            corpus_id: Some("corpus".into()),
            installation_id: Some("install".into()),
            wire_only: true,
            persistent: None,
        };
        map.provision_producer_cohort(authority.clone()).unwrap();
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
        map.reserve_original(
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
        map.bind_original_project(&op, None).unwrap();
        let mut a = admission("lane", None);
        a.chat_id = None;
        a.expected_project_id = None;
        a.expected_user_id = Some("user-fixture".into());
        a.temporary = true;
        let mut r = receipt("lane", "head", "max");
        r.selection.user_id = Some("user-fixture".into());
        r.selection.project_id = None;
        r.selection.catalog_scope = "chat".into();
        let prep = prepared(&r);
        map.reserve_native(a.clone()).unwrap();
        map.prepare_native("lane", &a.nonce, prep.clone()).unwrap();
        let proof = NativeTemporaryCompletion {
            lane_id: "lane".into(),
            nonce: a.nonce.clone(),
            chat_id: Some("temporary-assigned".into()),
            prepared: prep,
        };
        let file = dir.join("response_threads.json");
        let backup = dir.join("backup");
        let mut wrong = proof.clone();
        wrong.nonce = "00000000000000000000000000000000".into();
        assert!(map.release_temporary(wrong).is_err());
        let mut wrong = proof.clone();
        wrong.prepared.parent_id = "wrong-parent".into();
        assert!(map.release_temporary(wrong).is_err());
        let mut wrong = proof.clone();
        wrong.prepared.selection.user_id = Some("wrong-user".into());
        assert!(map.release_temporary(wrong).is_err());
        std::fs::rename(&file, &backup).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(map.release_temporary(proof.clone()).is_err());
        assert!(map
            .native_lane_evidence("lane")
            .unwrap()
            .temporary_completed
            .is_none());
        std::fs::remove_dir(&file).unwrap();
        std::fs::rename(&backup, &file).unwrap();
        map.release_temporary(proof.clone()).unwrap();
        map.release_temporary(proof).unwrap();
        assert!(map.native_receipt("lane").is_none());
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(
            map.native_lane_evidence("lane")
                .unwrap()
                .temporary_completed
                .unwrap()
                .chat_id
                .as_deref(),
            Some("temporary-assigned")
        );
        assert!(map.inspect_original(&op, true, None).is_err());
        assert!(map
            .reserve_original(
                &op,
                "resp",
                "lane-retry",
                true,
                None,
                &owner,
                intent,
                true,
                None
            )
            .is_err());
        drop(map);
        std::fs::remove_dir_all(dir).unwrap();
    }
    pub(crate) struct W39SuccessorFixture {
        pub predecessor: crate::producer::OriginalRequest,
        pub successor: crate::producer::OriginalRequest,
        pub old: NativeAdmission,
        pub late: NativeTurnReceipt,
        pub next: NativeAdmission,
        pub prepared: NativePrepared,
        pub positive: NativeTurnReceipt,
        pub binding: ThreadEntry,
        pub owner: crate::project::OwnerIdentity,
        pub intent: OriginalIntent,
    }
    pub(crate) fn w39_successor_fixture(map: &ResponseThreadMap) -> W39SuccessorFixture {
        let (op, owner, intent, old, mut r) = w37_original_fixture(map);
        map.reserve_original(
            &op,
            "resp",
            "retry",
            true,
            None,
            &owner,
            intent.clone(),
            true,
            None,
        )
        .unwrap();
        let mut a = admission("retry", Some(&op.thread_key));
        a.chat_id = None;
        a.expected_user_id = Some(owner.user_id.clone());
        map.reserve_native(a.clone()).unwrap();
        r.lane_id = "retry".into();
        r.remote_head = "retry-head".into();
        r.message_id = Some("retry-head".into());
        map.prepare_native("retry", &a.nonce, prepared(&r)).unwrap();
        map.confirm_native_preparation("retry", &a.nonce).unwrap();
        map.record_native(r.clone(), Some(&a.nonce)).unwrap();
        let binding = ThreadEntry {
            chat_id: r.chat_id.clone(),
            account_id: Some(r.selection.account_id.clone()),
            project_id: r.selection.project_id.clone(),
            input_len: 1,
            prefix_sha256: [7; 32],
            native: Some(ThreadBinding {
                response_id: "resp".into(),
                lane_id: Some("retry".into()),
                remote_head: Some(r.remote_head.clone()),
                request_input_len: 1,
                request_input_sha256: [7; 32],
                output_unavailable: false,
            }),
        };
        let response = json!({"id":"resp","status":"completed","output":[]});
        map.settle_original(
            &op,
            Some(&response),
            Some((op.thread_key.clone(), binding.clone())),
        )
        .unwrap();
        let mut successor = op.clone();
        successor.key = "raw:\"next-op\"".into();
        successor.turn_key = successor.key.clone();
        successor.fingerprint = [5; 32];
        let mut ni = intent;
        ni.prior = Some(OriginalHead::from_entry(&binding).unwrap());
        ni.parent = r.remote_head.clone();
        ni.candidate_inputs[0].id = "next-user".into();
        ni.candidate_digest = [9; 32];
        let mut next = admission("next", Some(&op.thread_key));
        next.expected_user_id = Some(owner.user_id.clone());
        map.reserve_original(
            &successor,
            "resp-next",
            "next",
            true,
            None,
            &owner,
            ni.clone(),
            false,
            None,
        )
        .unwrap();
        map.bind_original_project(&successor, Some("g-p-fixture".into()))
            .unwrap();
        let mut p = prepared(&r);
        p.parent_id = ni.parent.clone();
        p.inputs = ni.candidate_inputs.clone();
        let mut late = r.clone();
        late.lane_id = "lane".into();
        late.remote_head = "old-head".into();
        late.message_id = Some("old-head".into());
        let mut positive = r;
        positive.lane_id = "next".into();
        positive.remote_head = "next-head".into();
        positive.message_id = Some("next-head".into());
        W39SuccessorFixture {
            predecessor: op,
            successor,
            old,
            late,
            next,
            prepared: p,
            positive,
            binding,
            owner,
            intent: ni,
        }
    }

    fn w39_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("w39-{label}-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        dir
    }
    fn w39_disk(dir: &Path) -> Value {
        serde_json::from_slice(&fs::read(dir.join("response_threads.json")).unwrap()).unwrap()
    }
    fn w39_assert_fence<T>(result: Result<T>) {
        assert!(matches!(result, Err(e) if e.code == "original_continuation_unavailable"));
    }
    #[test]
    fn w39_before_native_reservation_preflight_alias_direct_and_disjoint_scope() {
        let dir = w39_dir("reserve");
        let map = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let f = w39_successor_fixture(&map);
        let before = w39_disk(&dir);
        assert_eq!(
            map.record_native(f.late.clone(), Some(&f.old.nonce))
                .unwrap_err()
                .code,
            "native_selection_receipt_conflict"
        );
        w39_assert_fence(map.inspect_original(&f.successor, false, None));
        w39_assert_fence(map.original_resume_ids(&f.successor, false));
        w39_assert_fence(map.original_project(&f.successor));
        w39_assert_fence(map.bind_original_project(&f.successor, Some("g-p-fixture".into())));
        w39_assert_fence(map.reserve_original(
            &f.successor,
            "resp-next",
            "next",
            true,
            None,
            &f.owner,
            f.intent.clone(),
            false,
            None,
        ));
        w39_assert_fence(map.reserve_native(f.next.clone()));
        let alias = "raw:[\"scope\",\"thread\"]";
        assert!(f.successor.matches_thread_key(alias));
        w39_assert_fence(map.lease(alias));
        let mut direct = admission("alias", Some(alias));
        direct.chat_id = None;
        w39_assert_fence(map.reserve_native(direct));
        let mut direct = admission("handoff", None);
        direct.source_chat = direct.chat_id.take();
        direct.expected_user_id = Some(f.owner.user_id.clone());
        w39_assert_fence(map.reserve_native(direct));
        let after = w39_disk(&dir);
        assert_eq!(before["originals"], after["originals"]);
        assert_eq!(before["native_selections"], after["native_selections"]);
        assert_eq!(before["entries"], after["entries"]);
        assert_eq!(after["native_conflicts"].as_array().unwrap().len(), 1);

        // A direct request with no positive pinned account/project can
        // reach the prepared boundary but cannot ACK a known fenced scope.
        let mut unknown = admission("unknown", None);
        unknown.expected_account_id = None;
        unknown.expected_project_id = None;
        unknown.strict_project = false;
        map.reserve_native(unknown.clone()).unwrap();
        assert!(map
            .continuation_bindings("unknown", &unknown.nonce, "chat-fixture")
            .unwrap()
            .is_empty());
        w39_assert_fence(map.prepare_native("unknown", &unknown.nonce, f.prepared.clone()));
        assert!(map
            .confirm_native_preparation("unknown", &unknown.nonce)
            .is_err());
        let rejection = NativeRejection::from_value(&unknown, &json!({"state":"error",
            "error":"native_preparation_unconfirmed","pre_dispatch":true,"lane_id":"unknown","generating":false})).unwrap();
        map.reject_native(rejection).unwrap();

        // Identical chat spelling alone is not owner authority. Different
        // known account, user, or project must not inherit the fence.
        for (lane, account, user, project) in [
            (
                "other-account",
                "other-account",
                "user-fixture",
                "g-p-fixture",
            ),
            ("other-user", "account-fixture", "other-user", "g-p-fixture"),
            (
                "other-project",
                "account-fixture",
                "user-fixture",
                "other-project",
            ),
        ] {
            let mut a = admission(lane, None);
            a.expected_account_id = Some(account.into());
            a.expected_user_id = Some(user.into());
            a.expected_project_id = Some(project.into());
            let mut r = f.positive.clone();
            r.lane_id = lane.into();
            r.remote_head = lane.into();
            r.message_id = Some(lane.into());
            r.selection.account_id = account.into();
            r.selection.user_id = Some(user.into());
            r.selection.project_id = Some(project.into());
            map.reserve_native(a.clone()).unwrap();
            map.prepare_native(lane, &a.nonce, prepared(&r)).unwrap();
            map.confirm_native_preparation(lane, &a.nonce).unwrap();
            map.record_native(r, Some(&a.nonce)).unwrap();
            let evidence = map.native_lane_evidence(lane).unwrap();
            assert!(!evidence.conflicted && !evidence.continuation_unavailable);
        }
        drop(map);
        let map = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        w39_assert_fence(map.lease(alias));
        w39_assert_fence(map.reserve_native(f.next));
        assert!(
            !map.native_lane_evidence("other-user")
                .unwrap()
                .continuation_unavailable
        );
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w39_dirty_conflict_fences_exact_successor_and_preserves_late_positive_fact() {
        let dir = w39_dir("dirty");
        let map = ResponseThreadMap::open(&dir).unwrap();
        let f = w39_successor_fixture(&map);
        map.reserve_native(f.next.clone()).unwrap();
        map.prepare_native("next", &f.next.nonce, f.prepared.clone())
            .unwrap();
        let mut disjoint = admission("disjoint", Some("raw:\"disjoint-thread\""));
        disjoint.chat_id = Some("disjoint-chat".into());
        map.reserve_native(disjoint.clone()).unwrap();
        map.prepare_native("disjoint", &disjoint.nonce, f.prepared.clone())
            .unwrap();
        // Wrong old nonce and wrong known user cannot create a contradiction.
        assert!(map
            .record_native(f.late.clone(), Some("00000000000000000000000000000000"))
            .is_err());
        let mut wrong = f.late.clone();
        wrong.selection.user_id = Some("wrong".into());
        assert!(map.record_native(wrong, Some(&f.old.nonce)).is_err());
        assert!(map.conflicted_native_attempts().unwrap().is_empty());
        map.confirm_native_preparation("next", &f.next.nonce)
            .unwrap();
        let before = w39_disk(&dir);
        let path = dir.join("response_threads.json");
        let backup = dir.join("original-fixture-state");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(
            map.record_native(f.late.clone(), Some(&f.old.nonce))
                .unwrap_err()
                .code,
            "response_thread_map_write"
        );
        w39_assert_fence(map.retry_prepared_selection("next", &f.next.nonce));
        w39_assert_fence(map.continuation_bindings("next", &f.next.nonce, "chat-fixture"));
        w39_assert_fence(map.prepare_native("next", &f.next.nonce, f.prepared.clone()));
        w39_assert_fence(map.confirm_native_preparation("next", &f.next.nonce));
        assert_eq!(
            map.conflicted_native_attempts().unwrap(),
            vec![json!({"lane_id":"next","nonce":f.next.nonce})]
        );
        map.confirm_native_preparation("disjoint", &disjoint.nonce)
            .unwrap();
        fs::remove_dir(&path).unwrap();
        fs::rename(&backup, &path).unwrap();
        assert_eq!(
            map.record_native(f.late.clone(), Some(&f.old.nonce))
                .unwrap_err()
                .code,
            "native_selection_receipt_conflict"
        );
        let after = w39_disk(&dir);
        assert_eq!(after["originals"], before["originals"]);
        assert_eq!(after["native_selections"], before["native_selections"]);
        assert_eq!(after["entries"], before["entries"]);
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        w39_assert_fence(map.confirm_native_preparation("next", &f.next.nonce));
        map.confirm_native_preparation("disjoint", &disjoint.nonce)
            .unwrap();
        // ACK was possible before the conflict. The later exact positive
        // terminal evidence must survive, not fabricate a new contradiction.
        w39_assert_fence(map.record_native(f.positive.clone(), Some(&f.next.nonce)));
        let e = map.native_lane_evidence("next").unwrap();
        assert!(!e.conflicted && e.continuation_unavailable && e.continuation_blocks_projection);
        assert_eq!(e.receipt.as_ref(), Some(&f.positive));
        let mut new_binding = f.binding.clone();
        let b = new_binding.native.as_mut().unwrap();
        b.response_id = "resp-next".into();
        b.lane_id = Some("next".into());
        b.remote_head = Some("next-head".into());
        w39_assert_fence(map.settle_original(
            &f.successor,
            Some(&json!({"id":"resp-next","status":"completed","output":[]})),
            Some((f.successor.thread_key.clone(), new_binding)),
        ));
        w39_assert_fence(map.reconcile_native(f.positive.clone(), None));
        assert_eq!(
            map.inspect_original(&f.successor, false, None)
                .unwrap_err()
                .code,
            "original_output_unavailable"
        );
        let after = w39_disk(&dir);
        assert_eq!(after["native_conflicts"].as_array().unwrap().len(), 1);
        assert_eq!(after["originals"][0], before["originals"][0]);
        assert_eq!(
            after["native_selections"][0],
            before["native_selections"][0]
        );
        assert_eq!(after["entries"], before["entries"]);
        drop(map);
        let map = ResponseThreadMap::open(&dir).unwrap();
        let e = map.native_lane_evidence("next").unwrap();
        assert!(!e.conflicted && e.continuation_blocks_projection);
        assert_eq!(e.receipt, Some(f.positive));
        assert!(
            !map.native_lane_evidence("disjoint")
                .unwrap()
                .continuation_unavailable
        );
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w39_historical_distinct_success_not_retroactively_contradictory() {
        let dir = w39_dir("historical");
        let map = ResponseThreadMap::open(&dir).unwrap();
        let f = w39_successor_fixture(&map);
        map.reserve_native(f.next.clone()).unwrap();
        map.prepare_native("next", &f.next.nonce, f.prepared.clone())
            .unwrap();
        map.confirm_native_preparation("next", &f.next.nonce)
            .unwrap();
        map.record_native(f.positive.clone(), Some(&f.next.nonce))
            .unwrap();
        let mut entry = f.binding.clone();
        let b = entry.native.as_mut().unwrap();
        b.response_id = "resp-next".into();
        b.lane_id = Some("next".into());
        b.remote_head = Some("next-head".into());
        let response = json!({"id":"resp-next","status":"completed","output":[]});
        map.settle_original(
            &f.successor,
            Some(&response),
            Some((f.successor.thread_key.clone(), entry)),
        )
        .unwrap();
        let before = w39_disk(&dir);
        assert_eq!(
            map.record_native(f.late, Some(&f.old.nonce))
                .unwrap_err()
                .code,
            "native_selection_receipt_conflict"
        );
        let e = map.native_lane_evidence("next").unwrap();
        assert!(!e.conflicted && e.continuation_unavailable && !e.continuation_blocks_projection);
        assert_eq!(e.receipt, Some(f.positive));
        assert_eq!(
            map.inspect_original(&f.successor, false, None).unwrap(),
            Some(response)
        );
        assert!(map.inspect_original(&f.predecessor, false, None).is_err());
        let after = w39_disk(&dir);
        assert_eq!(after["originals"], before["originals"]);
        assert_eq!(after["native_selections"], before["native_selections"]);
        assert_eq!(after["entries"], before["entries"]);
        drop(map);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn w38_late_contradiction_fences_already_reserved_successor_before_ack() {
        let dir = std::env::temp_dir().join(format!("w38-successor-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let map = ResponseThreadMap::open(&dir).unwrap();
        let (op, owner, intent, old, mut r) = w37_original_fixture(&map);
        map.reserve_original(
            &op,
            "resp",
            "retry",
            true,
            None,
            &owner,
            intent.clone(),
            true,
            None,
        )
        .unwrap();
        let mut a = admission("retry", Some(&op.thread_key));
        a.chat_id = None;
        a.expected_user_id = Some(owner.user_id.clone());
        map.reserve_native(a.clone()).unwrap();
        r.lane_id = "retry".into();
        r.remote_head = "retry-head".into();
        r.message_id = Some("retry-head".into());
        map.prepare_native("retry", &a.nonce, prepared(&r)).unwrap();
        map.confirm_native_preparation("retry", &a.nonce).unwrap();
        map.record_native(r.clone(), Some(&a.nonce)).unwrap();
        let binding = ThreadEntry {
            chat_id: r.chat_id.clone(),
            account_id: Some(r.selection.account_id.clone()),
            project_id: r.selection.project_id.clone(),
            input_len: 1,
            prefix_sha256: [7; 32],
            native: Some(ThreadBinding {
                response_id: "resp".into(),
                lane_id: Some("retry".into()),
                remote_head: Some(r.remote_head.clone()),
                request_input_len: 1,
                request_input_sha256: [7; 32],
                output_unavailable: false,
            }),
        };
        let response = json!({"id":"resp","status":"completed","output":[]});
        map.settle_original(
            &op,
            Some(&response),
            Some((op.thread_key.clone(), binding.clone())),
        )
        .unwrap();
        let mut successor = op.clone();
        successor.key = "raw:\"next-op\"".into();
        successor.turn_key = successor.key.clone();
        successor.fingerprint = [5; 32];
        let mut ni = intent;
        ni.prior = Some(OriginalHead::from_entry(&binding).unwrap());
        ni.parent = r.remote_head.clone();
        ni.candidate_inputs[0].id = "next-user".into();
        ni.candidate_digest = [9; 32];
        let mut next = admission("next", Some(&op.thread_key));
        next.expected_user_id = Some(owner.user_id.clone());
        map.reserve_original(
            &successor,
            "resp-next",
            "next",
            true,
            None,
            &owner,
            ni.clone(),
            false,
            None,
        )
        .unwrap();
        map.bind_original_project(&successor, Some("g-p-fixture".into()))
            .unwrap();
        map.reserve_native(next.clone()).unwrap();
        let mut p = prepared(&r);
        p.parent_id = ni.parent.clone();
        p.inputs = ni.candidate_inputs.clone();
        map.prepare_native("next", &next.nonce, p).unwrap();
        // No ACK or dispatch of successor yet. The attached owner now sees
        // the exact late accepted fact for the old positively rejected lane.
        let mut late = r.clone();
        late.lane_id = "lane".into();
        late.remote_head = "old-head".into();
        late.message_id = Some("old-head".into());
        let err = map.record_native(late, Some(&old.nonce)).unwrap_err();
        assert_eq!(err.code, "native_selection_receipt_conflict");
        assert!(map.native_lane_evidence("retry").unwrap().conflicted);
        let disk = std::fs::read(dir.join("response_threads.json")).unwrap();
        let state: Value = serde_json::from_slice(&disk).unwrap();
        assert_eq!(state["native_conflicts"].as_array().unwrap().len(), 1);
        let ack = map.confirm_native_preparation("next", &next.nonce);
        let fences = map.conflicted_native_attempts().unwrap();
        println!(
            "late contradiction persisted: {}; successor ACK={:?}, active invalidation={:?}",
            err.code, ack, fences
        );
        // Reject before effect, not a demand for a distributed post-ACK stop.
        assert!(ack.is_err(),"known contradicted predecessor must fence already-prepared same-thread successor BEFORE ACK");
        assert!(fences.iter().any(|f| f["lane_id"] == "next"));
    }

    #[test]
    fn w38_late_contradiction_fences_successor_before_prepare_and_ack() {
        let dir = std::env::temp_dir().join(format!("w38-successor-{}", random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let map = ResponseThreadMap::open(&dir).unwrap();
        let (op, owner, intent, old, mut r) = w37_original_fixture(&map);
        map.reserve_original(
            &op,
            "resp",
            "retry",
            true,
            None,
            &owner,
            intent.clone(),
            true,
            None,
        )
        .unwrap();
        let mut a = admission("retry", Some(&op.thread_key));
        a.chat_id = None;
        a.expected_user_id = Some(owner.user_id.clone());
        map.reserve_native(a.clone()).unwrap();
        r.lane_id = "retry".into();
        r.remote_head = "retry-head".into();
        r.message_id = Some("retry-head".into());
        map.prepare_native("retry", &a.nonce, prepared(&r)).unwrap();
        map.confirm_native_preparation("retry", &a.nonce).unwrap();
        map.record_native(r.clone(), Some(&a.nonce)).unwrap();
        let binding = ThreadEntry {
            chat_id: r.chat_id.clone(),
            account_id: Some(r.selection.account_id.clone()),
            project_id: r.selection.project_id.clone(),
            input_len: 1,
            prefix_sha256: [7; 32],
            native: Some(ThreadBinding {
                response_id: "resp".into(),
                lane_id: Some("retry".into()),
                remote_head: Some(r.remote_head.clone()),
                request_input_len: 1,
                request_input_sha256: [7; 32],
                output_unavailable: false,
            }),
        };
        let response = json!({"id":"resp","status":"completed","output":[]});
        map.settle_original(
            &op,
            Some(&response),
            Some((op.thread_key.clone(), binding.clone())),
        )
        .unwrap();
        let mut successor = op.clone();
        successor.key = "raw:\"next-op\"".into();
        successor.turn_key = successor.key.clone();
        successor.fingerprint = [5; 32];
        let mut ni = intent;
        ni.prior = Some(OriginalHead::from_entry(&binding).unwrap());
        ni.parent = r.remote_head.clone();
        ni.candidate_inputs[0].id = "next-user".into();
        ni.candidate_digest = [9; 32];
        let mut next = admission("next", Some(&op.thread_key));
        next.expected_user_id = Some(owner.user_id.clone());
        map.reserve_original(
            &successor,
            "resp-next",
            "next",
            true,
            None,
            &owner,
            ni.clone(),
            false,
            None,
        )
        .unwrap();
        map.bind_original_project(&successor, Some("g-p-fixture".into()))
            .unwrap();
        map.reserve_native(next.clone()).unwrap();
        let mut p = prepared(&r);
        p.parent_id = ni.parent.clone();
        p.inputs = ni.candidate_inputs.clone();
        // No ACK or dispatch of successor yet. The attached owner now sees
        // the exact late accepted fact for the old positively rejected lane.
        let mut late = r.clone();
        late.lane_id = "lane".into();
        late.remote_head = "old-head".into();
        late.message_id = Some("old-head".into());
        let err = map.record_native(late, Some(&old.nonce)).unwrap_err();
        assert_eq!(err.code, "native_selection_receipt_conflict");
        assert!(map.native_lane_evidence("retry").unwrap().conflicted);
        let disk = std::fs::read(dir.join("response_threads.json")).unwrap();
        let state: Value = serde_json::from_slice(&disk).unwrap();
        assert_eq!(state["native_conflicts"].as_array().unwrap().len(), 1);
        let prep = map.prepare_native("next", &next.nonce, p);
        let ack = map.confirm_native_preparation("next", &next.nonce);
        println!(
            "successor preparation after durable contradiction={:?}",
            prep
        );
        let fences = map.conflicted_native_attempts().unwrap();
        println!(
            "late contradiction persisted: {}; successor ACK={:?}, active invalidation={:?}",
            err.code, ack, fences
        );
        // Reject before effect, not a demand for a distributed post-ACK stop.
        assert!(prep.is_err() && ack.is_err(),"known contradicted predecessor must fence already-prepared same-thread successor BEFORE ACK");
        assert!(fences.iter().any(|f| f["lane_id"] == "next"));
    }
}
