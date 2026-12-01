//! Durable `Work Ledger` (`work.json`, `checkpoint.md`) and `Typed Inbox` (`events.jsonl`)
//! for `@TermuxOrch` and `termux-orch relay`.
//!
//! Security & crash-safety invariants:
//! - Private `0700` directories and `0600` files (`O_NOFOLLOW`, owner UID checked).
//! - Per-work exclusive advisory `flock` so concurrent `termux-orch mcp` and
//!   `termux-orch relay` processes serialize mutations cleanly.
//! - Atomic write-temp + `fsync(file)` + `rename` + `fsync(dir)` for `work.json`
//!   and `checkpoint.md`; `fsync` on append for `events.jsonl`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WORK_SCHEMA: &str = "termux-orch-work-v1";
/// Read compatibility with the deployed continuity-only writer. New
/// canonical round/scope state is written using the full v2 contract.
pub const ROUND_SCHEMA: &str = "termux-orch-work-round-v1";
pub const SCOPED_REVIEW_SCHEMA: &str = "termux-orch-work-v2";
/// Administrative revocation is not an owner settlement. Earlier writers
/// must reject this schema rather than treat the new state as runnable.
pub const DETACHED_WORK_SCHEMA: &str = "termux-orch-work-detached-v1";
pub const DEFAULT_MAX_WAKEUPS: u32 = 20;
pub const DEFAULT_MAX_WALL_SECS: u64 = 14_400; // 4 hours
pub const DEFAULT_MAX_CONCURRENT_WORKERS: u32 = 8;
pub const DEFAULT_MIN_COOLDOWN_SECS: u64 = 3;
const MAX_CHECKPOINT_BYTES: usize = 64 * 1024;
static TMP_SERIAL: AtomicU64 = AtomicU64::new(1);

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn generate_id(prefix: &str) -> String {
    let mut bytes = [0u8; 8];
    if let Ok(mut f) = File::open("/dev/urandom") {
        let _ = f.read_exact(&mut bytes);
    } else {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        let seq = TMP_SERIAL.fetch_add(1, Ordering::Relaxed);
        bytes[..4].copy_from_slice(&(nanos as u32).to_le_bytes());
        bytes[4..].copy_from_slice(&(seq as u32).to_le_bytes());
    }
    let mut hex = String::with_capacity(prefix.len() + 17);
    hex.push_str(prefix);
    hex.push('_');
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionPrefixes {
    pub front: Option<String>,
    pub lead: Option<String>,
    pub worker: Option<String>,
    pub verifier: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ProjectBinding {
    pub name: String,
    pub id: Option<String>,
}

fn session_title(prefix: &str, number: u32, slug: &str, title: &str) -> String {
    let prefix = prefix
        .replace("{n}", &number.to_string())
        .replace("{slug}", slug);
    let title = format!("{prefix} {}", title.trim());
    let title = title.trim();
    let limit = title
        .char_indices()
        .map(|(i, _)| i)
        .take_while(|i| *i <= 180)
        .last();
    if title.len() > 180 {
        title[..limit.unwrap_or(0)].trim_end().to_owned()
    } else {
        title.to_owned()
    }
}

pub fn format_front_title(prefixes: &SessionPrefixes, generation: u32, work_title: &str) -> String {
    session_title(
        prefixes.front.as_deref().unwrap_or("[F{n}]"),
        generation,
        "",
        work_title,
    )
}

pub fn format_lead_title(prefixes: &SessionPrefixes, generation: u32, work_title: &str) -> String {
    session_title(
        prefixes.lead.as_deref().unwrap_or("[L{n}]"),
        generation,
        "",
        work_title,
    )
}

pub fn format_participant_title(
    prefixes: &SessionPrefixes,
    role: &str,
    index: u32,
    slug: &str,
    subtask: &str,
) -> String {
    let clean_slug: String = slug
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    let (custom, with_slug, without_slug) = if role == "verifier" {
        (&prefixes.verifier, "[V{n}-{slug}]", "[V{n}]")
    } else {
        (&prefixes.worker, "[W{n}-{slug}]", "[W{n}]")
    };
    let prefix = custom.as_deref().unwrap_or(if clean_slug.is_empty() {
        without_slug
    } else {
        with_slug
    });
    session_title(prefix, index, &clean_slug, subtask)
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        s.chars().take(max_chars).collect()
    }
}

pub fn is_safe_work_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontHistoryEntry {
    pub generation: u32,
    pub chat_id: String,
    pub bound_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrontBinding {
    pub latest_chat_id: Option<String>,
    pub generation: u32,
    /// The snapshot is the binding authority. None identifies old event-first
    /// records; a lower generation identifies a pending event projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_generation: Option<u32>,
    #[serde(default)]
    pub history: Vec<FrontHistoryEntry>,
}

use codex_daemon_client::AssignedIdentity;
pub use codex_daemon_client::CodexBinding;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadHistoryEntry {
    pub generation: u32,
    pub kind: String,
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_unix: Option<u64>,
    #[serde(default = "default_true")]
    pub bound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

impl LeadHistoryEntry {
    fn owner(&self) -> String {
        if self.bound {
            format!("L{}", self.generation)
        } else {
            format!(
                "L{}/unbound:{}",
                self.generation,
                self.dispatch_id.as_deref().unwrap_or(&self.ref_id)
            )
        }
    }

    fn from_binding(lead: &LeadBinding, started_at_unix: Option<u64>) -> Self {
        Self {
            generation: lead.generation,
            kind: lead.kind.clone(),
            ref_id: lead.ref_id.clone(),
            started_at_unix,
            bound: true,
            profile: lead.profile.clone(),
            codex_binding: lead.codex_binding.clone(),
            dispatch_id: lead.dispatch_id.clone(),
            turn_id: lead.turn_id.clone(),
        }
    }

    fn matches_round(&self, round: &LeadRound) -> bool {
        self.generation == round.generation
            && self.kind == round.backend
            && self.ref_id == round.ref_id
            && self.codex_binding == round.codex_binding
            && (self.dispatch_id.as_deref() == Some(round.lane_id.as_str())
                || (self.bound && self.dispatch_id.is_none()))
    }
}

/// A validated Provider wire receipt's effective selection, not the
/// requested intent, a physical picker observation, or engine evidence.
/// Work account/project and participant lane/chat own the correlation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeSelection {
    pub model: String,
    pub thinking_effort: Option<String>,
}

impl NativeSelection {
    pub fn wire_effort(&self) -> String {
        match self.thinking_effort.as_deref() {
            None => "chatgpt-no-effort".to_owned(),
            Some(e @ ("none" | "low" | "medium" | "high" | "chatgpt-no-effort")) => {
                format!("chatgpt-native:{e}")
            }
            Some(e) if e.starts_with("chatgpt-native:") => format!("chatgpt-native:{e}"),
            Some(e) => e.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadBinding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_title: Option<String>,
    /// `"chatgpt"` or `"codex"`
    pub kind: String,
    pub ref_id: String,
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<NativeSelection>,
    pub generation: u32,
    /// Read the old nested history only; canonical lineage belongs to Work.
    #[serde(default, skip_serializing)]
    pub history: Vec<LeadHistoryEntry>,
    #[serde(default)]
    pub rollover_internal_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

impl LeadBinding {
    pub fn has_admitted_chatgpt_selection(&self) -> bool {
        self.kind == "chatgpt"
            && self.dispatch_id.as_deref().is_some_and(|id| !id.is_empty())
            && self.selection.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

/// An advisory review binds the actual workspace and the exact settled
/// assignments being inspected. The existing participant remains the
/// attempt/result owner; no second verification ledger is needed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewScope {
    pub workspace: PathBuf,
    pub participants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ReviewScope>,
    pub subject: String,
    pub challenge: String,
    pub verdict: Option<Verdict>,
    // Subject at adjudication, including a fresh stale-subject inconclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_subject: Option<String>,
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_issues: Vec<String>,
}

/// Positive completion of this exact managed Codex assignment, independent
/// of output availability or consumer settlement. Never inferred from notices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalCodexCompletion {
    participant_id: String,
    dispatch_id: String,
    ref_id: String,
    turn_id: String,
    codex_binding: CodexBinding,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Participant {
    #[serde(default)]
    pub next_remote_observe_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_title: Option<String>,
    /// First assignment of a reused verifier session. Absent for its
    /// original binding. Each participant owns only its own attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_origin: Option<String>,
    pub participant_id: String,
    pub index: u32,
    /// `"worker"` or `"verifier"`
    pub role: String,
    /// `"codex"`, `"chatgpt"`, or `"shell"`
    pub backend: String,
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_codex_completion: Option<OriginalCodexCompletion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<NativeSelection>,
    pub slug: String,
    pub task_summary: String,
    pub owner_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_workspace: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<crate::workspace::WorkerTree>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_paths: Vec<String>,
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    /// `"dispatching"`, `"running"`, `"reconciliation_required"`, or terminal state.
    pub state: String,
    pub result_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Participant {
    /// Only a managed assignment with the original persisted daemon identity
    /// may acquire a completion fact. Attachments have no original dispatch.
    pub fn managed_codex_identity(&self) -> Option<OriginalCodexCompletion> {
        let dispatch_id = self
            .dispatch_id
            .as_ref()
            .filter(|id| !id.trim().is_empty())?;
        let turn_id = self.turn_id.as_ref().filter(|id| !id.trim().is_empty())?;
        if self.backend != "codex"
            || !matches!(self.role.as_str(), "worker" | "verifier")
            || self.participant_id.trim().is_empty()
            || self.ref_id.trim().is_empty()
        {
            return None;
        }
        Some(OriginalCodexCompletion {
            participant_id: self.participant_id.clone(),
            dispatch_id: dispatch_id.clone(),
            ref_id: self.ref_id.clone(),
            turn_id: turn_id.clone(),
            codex_binding: self.codex_binding.clone()?,
        })
    }

    pub fn known_codex_completion(&self) -> io::Result<bool> {
        let Some(fact) = &self.original_codex_completion else {
            return Ok(false);
        };
        if self.managed_codex_identity().as_ref() != Some(fact)
            || !matches!(
                self.state.as_str(),
                "running" | "reconciliation_required" | "completed" | "failed" | "cancelled"
            )
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "original_codex_completion_conflict",
            ));
        }
        Ok(true)
    }

    pub fn session_id(&self) -> &str {
        self.session_origin
            .as_deref()
            .unwrap_or(&self.participant_id)
    }

    pub fn is_final_verifier(&self) -> bool {
        self.role == "verifier" && self.verification.as_ref().is_none_or(|v| v.scope.is_none())
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "completed" | "failed" | "cancelled")
    }
}

/// The existing settlement event commits the outcome before the Work
/// projection. This is not a second result store or another attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ParticipantSettlement {
    participant_id: String,
    role: String,
    backend: String,
    ref_id: String,
    profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codex_binding: Option<CodexBinding>,
    dispatch_id: Option<String>,
    turn_id: Option<String>,
    session_origin: Option<String>,
    call_id: Option<String>,
    state: String,
    result_summary: String,
    changed_paths: Vec<String>,
    verification: Option<Verification>,
}

impl ParticipantSettlement {
    fn from_participant(p: &Participant) -> Self {
        Self {
            participant_id: p.participant_id.clone(),
            role: p.role.clone(),
            backend: p.backend.clone(),
            ref_id: p.ref_id.clone(),
            profile: p.profile.clone(),
            codex_binding: p.codex_binding.clone(),
            dispatch_id: p.dispatch_id.clone(),
            turn_id: p.turn_id.clone(),
            session_origin: p.session_origin.clone(),
            call_id: p.call_id.clone(),
            state: p.state.clone(),
            result_summary: p.result_summary.clone().unwrap_or_default(),
            changed_paths: p.changed_paths.clone(),
            verification: p.verification.clone(),
        }
    }

    fn event_id(p: &Participant) -> String {
        format!("settle:{}:{}", p.participant_id, p.ref_id)
    }

    fn event_kind(&self) -> &'static str {
        match (
            self.role.as_str(),
            self.state.as_str(),
            self.verification.as_ref().and_then(|v| v.verdict),
        ) {
            ("verifier", "cancelled", _) => "verifier.cancelled",
            ("verifier", _, Some(Verdict::Pass)) => "verifier.passed",
            ("verifier", _, Some(Verdict::Fail)) => "verifier.rejected",
            ("verifier", _, _) => "verifier.inconclusive",
            (_, "completed", _) => "worker.completed",
            (_, "cancelled", _) => "worker.cancelled",
            _ => "worker.failed",
        }
    }

    fn validate(&self, p: &Participant, event: &InboxEvent) -> io::Result<()> {
        let same_assignment = match (&self.verification, &p.verification) {
            (None, None) => true,
            (Some(v), Some(old)) => {
                v.scope == old.scope
                    && v.subject == old.subject
                    && v.challenge == old.challenge
                    && if self.state == "cancelled" {
                        v.verdict.is_none()
                    } else {
                        v.verdict.is_some()
                            && v.settled_subject.is_some()
                            && (v.verdict != Some(Verdict::Pass)
                                || (self.state == "completed"
                                    && v.settled_subject.as_deref() == Some(&v.subject)
                                    && WorkRecord::verification_subject_available(&v.subject)
                                    && !v.evidence.is_empty()
                                    && v.blocking_issues.is_empty()))
                    }
            }
            _ => false,
        };
        if !same_assignment
            || !matches!(self.state.as_str(), "completed" | "failed" | "cancelled")
            || self.participant_id != p.participant_id
            || self.role != p.role
            || self.backend != p.backend
            || self.ref_id != p.ref_id
            || self.profile != p.profile
            || self.codex_binding != p.codex_binding
            || self.dispatch_id != p.dispatch_id
            || self.turn_id != p.turn_id
            || self.session_origin != p.session_origin
            || self.call_id != p.call_id
            || event.event_id != Self::event_id(p)
            || event.actor != p.participant_id
            || event.kind != self.event_kind()
            || self.result_summary.chars().count() > 1500
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "participant settlement conflict",
            ));
        }
        Ok(())
    }

    fn project(self, p: &mut Participant, ts: u64) {
        p.state = self.state;
        p.result_summary = Some(self.result_summary);
        p.changed_paths = self.changed_paths;
        p.verification = self.verification;
        p.updated_at_unix = ts;
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    #[default]
    SharedSerial,
    Worktree,
    Readonly,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepFailure {
    WakeLead,
    #[default]
    FailWork,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerificationPolicy {
    #[default]
    None,
    Automated,
    IndependentReview,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepSpec {
    pub step_id: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub command: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub write_paths: Vec<String>,
    #[serde(default)]
    pub isolation: Isolation,
    #[serde(default)]
    pub on_failure: StepFailure,
    #[serde(default)]
    pub auto_verify: bool,
}

impl StepSpec {
    pub fn validate_plan(steps: &mut [Self]) -> Result<(), String> {
        if steps.len() > 16 {
            return Err("at most 16 steps are supported".to_owned());
        }
        if steps
            .iter()
            .enumerate()
            .any(|(i, step)| step.auto_verify && i + 1 != steps.len())
        {
            return Err("the verification command must be the final step".to_owned());
        }
        let mut preceding = std::collections::HashSet::new();
        for step in steps {
            if step.step_id.is_empty()
                || step.step_id.len() > 48
                || !step
                    .step_id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
                || preceding.contains(&step.step_id)
                || !step.depends_on.iter().all(|id| preceding.contains(id))
            {
                return Err(
                    "step IDs must be unique and dependencies must precede their consumers"
                        .to_owned(),
                );
            }
            preceding.insert(step.step_id.clone());
            if step.command.trim().is_empty()
                || step.command.len() > 65536
                || step.command.contains('\0')
            {
                return Err(format!("invalid command for step {}", step.step_id));
            }
            let root = crate::workspace::root(&step.cwd)?;
            step.cwd = step.cwd.canonicalize().map_err(|err| err.to_string())?;
            if step.isolation == Isolation::Worktree && step.cwd != root {
                return Err("worktree steps require a repository root".to_owned());
            }
            crate::workspace::validate_paths(&step.write_paths)?;
            if step.isolation == Isolation::Worktree && step.write_paths.is_empty() {
                return Err("worktree steps require declared write_paths".to_owned());
            }
            if step.isolation == Isolation::Readonly && !step.write_paths.is_empty() {
                return Err("readonly steps cannot declare write_paths".to_owned());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellContinuation {
    pub command: String,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitSet {
    pub wait_id: String,
    /// `"lead"` or `"front"`
    pub wake_target: String,
    #[serde(default)]
    pub all_of: Vec<String>,
    #[serde(default)]
    pub any_of: Vec<String>,
    #[serde(default = "default_true")]
    pub on_user_event: bool,
    pub deadline_unix: Option<u64>,
    pub armed: bool,
    pub created_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub then_verify_shell: Option<ShellContinuation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_id: Option<String>,
    /// Already satisfied terminal fact, recorded only from a projected
    /// substantive round. The lane is provenance, not a dependency on
    /// the mutable current round; bootstrap/replay preserve this wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_round: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryDispatch {
    pub backend: String,
    pub ref_id: String,
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    pub lane_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingDelivery {
    pub delivery_id: String,
    /// `"front"` or `"lead"`
    pub target: String,
    pub kind: String,
    pub title: String,
    pub payload_text: String,
    pub advance_seq_to: Option<u64>,
    /// The original admission decision, not the most recent retry error.
    /// Once set, this outbox item can only notify, never inject a chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_only_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch: Option<DeliveryDispatch>,
    #[serde(default)]
    pub receipts_tracked: bool,
    pub notified: bool,
    pub attempts: u32,
    pub next_attempt_unix: u64,
    pub last_error: Option<String>,
    pub created_at_unix: u64,
}

fn default_lead_rollover_turns() -> u32 {
    80
}

/// Scheduling purpose of the same Work-owned model execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LeadRoundPurpose {
    Launch,
    Wake { delivery_id: String },
    Bootstrap,
    Replay { through_seq: u64, final_batch: bool },
}

impl LeadRoundPurpose {
    pub fn marker(&self, lane: &str) -> String {
        let label = match self {
            Self::Launch => "ORCH_DISPATCH",
            Self::Wake { .. } => "ORCH_DELIVERY",
            Self::Bootstrap => "ORCH_ROLLOVER",
            Self::Replay { .. } => "ORCH_INBOX_REPLAY",
        };
        format!("[{label} {lane}]")
    }

    pub fn substantive(&self) -> bool {
        matches!(
            self,
            Self::Launch
                | Self::Wake { .. }
                | Self::Replay {
                    final_batch: true,
                    ..
                }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundDisposition {
    Completed,
    Failed,
    Stopped,
    RejectedBeforeDispatch,
}

/// Scheduling policy applies only after positive proof that no effect was
/// dispatched. The exact receipt remains the execution authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeadRejection {
    RetryAt(u64),
    Context,
    Selection,
    Authority,
    Pause,
}

impl LeadRejection {
    pub(crate) fn for_error(error: &str, retry_at: Option<u64>) -> Self {
        if crate::owners::codex_binding_unconfirmed(error) {
            return Self::Authority;
        }
        if crate::owners::codex_preflight_retryable(error) {
            return retry_at.map(Self::RetryAt).unwrap_or(Self::Pause);
        }
        match error {
            "input_too_large"
            | "context_length_exceeded"
            | "context_window_exceeded"
            | "conversation_too_long"
            | "max_context_length_exceeded" => Self::Context,
            "model_authority_generation_mismatch"
            | "model_authority_unconfirmed"
            | "model_authority_account_unconfirmed"
            | "model_authority_changed"
            | "model_selection_unconfirmed"
            | "managed_send_required"
            | "managed_selection_unverified"
            | "managed_selection_unsupported" => Self::Selection,
            // Only known transient owner admissions. Unknown, stopped,
            // authentication and scope errors require explicit recovery.
            "backend_http_429"
            | "retry_after_cooldown"
            | "local_rate_limit"
            | "backend_http_502"
            | "backend_http_503"
            | "backend_http_504"
            | "generation_already_active"
            | "too_many_active_generations"
            | "completion_client_unavailable"
            | "conversation_busy" => retry_at.map(Self::RetryAt).unwrap_or(Self::Pause),
            _ => Self::Pause,
        }
    }
}

/// One current execution, not another conversation binding or a second
/// scheduler. The accepted/terminal receipt is saved before projection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadRound {
    pub lane_id: String,
    pub generation: u32,
    pub backend: String,
    pub ref_id: String,
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    pub turn_id: Option<String>,
    pub purpose: LeadRoundPurpose,
    pub accepted: bool,
    pub disposition: Option<RoundDisposition>,
    pub error: Option<String>,
    /// Absolute deadline derived once from the positively rejected attempt.
    /// No historical observation or relay restart may reset it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_not_before_unix: Option<u64>,
    pub projected: bool,
    #[serde(default)]
    pub next_probe_at_unix: u64,
    #[serde(default)]
    pub next_remote_observe_unix: u64,
    #[serde(default)]
    pub unconfirmed_reads: u32,
}

impl LeadRound {
    pub fn new(lane_id: String, lead: &LeadBinding, purpose: LeadRoundPurpose) -> Self {
        Self {
            lane_id,
            generation: lead.generation,
            backend: lead.kind.clone(),
            ref_id: lead.ref_id.clone(),
            profile: lead.profile.clone(),
            codex_binding: lead.codex_binding.clone(),
            turn_id: None,
            purpose,
            accepted: false,
            disposition: None,
            error: None,
            retry_not_before_unix: None,
            projected: false,
            next_probe_at_unix: 0,
            next_remote_observe_unix: 0,
            unconfirmed_reads: 0,
        }
    }

    pub fn rejected(&mut self, reason: &str, retry_after: Option<u64>) {
        self.disposition = Some(RoundDisposition::RejectedBeforeDispatch);
        self.error = Some(truncate_chars(reason, 240));
        let fallback = if matches!(reason, "backend_http_429" | "retry_after_cooldown") {
            crate::owners::DEFAULT_429_COOLDOWN_SECS
        } else {
            5
        };
        let due = now_unix().saturating_add(retry_after.unwrap_or(fallback).clamp(5, 600));
        self.retry_not_before_unix = match LeadRejection::for_error(reason, Some(due)) {
            LeadRejection::RetryAt(at) => Some(at),
            _ => None,
        };
    }

    pub(crate) fn rejection(&self) -> Option<LeadRejection> {
        (self.disposition == Some(RoundDisposition::RejectedBeforeDispatch) && !self.accepted).then(
            || {
                LeadRejection::for_error(
                    self.error.as_deref().unwrap_or(""),
                    self.retry_not_before_unix,
                )
            },
        )
    }

    pub fn unresolved(&self) -> bool {
        self.disposition.is_none()
    }

    pub fn ready_to_replace(&self) -> bool {
        self.disposition.is_some() && self.projected
    }

    pub fn owns_lead(&self, lead: &LeadBinding) -> bool {
        self.generation == lead.generation
            && self.backend == lead.kind
            && self.ref_id == lead.ref_id
            && self.profile == lead.profile
            && self.codex_binding == lead.codex_binding
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadRollover {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_title: Option<String>,
    pub lane_id: String,
    pub reason: String,
    #[serde(default = "chatgpt_backend")]
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<NativeSelection>,
    /// Input evidence from the former mirrored execution fields. Current
    /// execution belongs to LeadRound; snapshot/API views derive these fields.
    #[serde(default, rename = "dispatched")]
    pub legacy_dispatched: bool,
    #[serde(default, rename = "chat_id")]
    pub legacy_chat_id: Option<String>,
    // Legacy marker-poll deadline, imported into the current round when
    // adopting an old attempted handoff. Never written as a retry policy.
    #[serde(default)]
    pub next_probe_at_unix: u64,
    #[serde(default)]
    pub size_rejection: bool,
}

fn chatgpt_backend() -> String {
    "chatgpt".to_owned()
}

impl LeadRollover {
    pub(crate) fn lead_plan(&self, generation: u32) -> LeadBinding {
        LeadBinding {
            registration_title: self.registration_title.clone(),
            kind: self.backend.clone(),
            ref_id: String::new(),
            profile: self.profile.clone(),
            codex_binding: self.codex_binding.clone(),
            model: self.model.clone(),
            model_provider: self.model_provider.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            selection: self.selection.clone(),
            generation,
            history: vec![],
            rollover_internal_turns: 1,
            dispatch_id: Some(self.lane_id.clone()),
            turn_id: None,
        }
    }

    pub fn new(backend: &str, reason: &str) -> Self {
        Self {
            registration_title: None,
            lane_id: generate_id("rollover"),
            reason: truncate_chars(reason, 240),
            backend: backend.to_owned(),
            profile: None,
            codex_binding: None,
            model_provider: None,
            model: None,
            reasoning_effort: None,
            selection: None,
            legacy_dispatched: false,
            legacy_chat_id: None,
            next_probe_at_unix: 0,
            size_rejection: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadReplay {
    pub through_seq: u64,
    /// Input-only compatibility evidence. A valid legacy attempt is absorbed
    /// into LeadRound at load; current scheduling never writes this field.
    #[serde(
        default,
        rename = "dispatched_until",
        skip_serializing_if = "Option::is_none"
    )]
    pub legacy_dispatched_until: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkBudget {
    pub max_wakeups: u32,
    pub wakeups_used: u32,
    pub max_wall_secs: u64,
    pub max_concurrent_workers: u32,
    pub min_cooldown_secs: u64,
    pub last_wakeup_unix: u64,
    #[serde(default = "default_lead_rollover_turns")]
    pub lead_rollover_turns: u32,
}

impl Default for WorkBudget {
    fn default() -> Self {
        Self {
            max_wakeups: DEFAULT_MAX_WAKEUPS,
            wakeups_used: 0,
            max_wall_secs: DEFAULT_MAX_WALL_SECS,
            max_concurrent_workers: DEFAULT_MAX_CONCURRENT_WORKERS,
            min_cooldown_secs: DEFAULT_MIN_COOLDOWN_SECS,
            last_wakeup_unix: 0,
            lead_rollover_turns: 0,
        }
    }
}

/// Exact admitted binding and frozen desired name, projected once into the
/// existing Typed Inbox. Pending naming references this immutable event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRegistration {
    pub participant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_origin: Option<String>,
    pub role: String,
    pub backend: String,
    pub ref_id: String,
    pub session_title: String,
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_binding: Option<CodexBinding>,
    pub dispatch_id: Option<String>,
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_user_id: Option<String>,
    pub project_id: Option<String>,
}

impl SessionRegistration {
    pub fn event_id(&self) -> String {
        let prefix = if self.session_origin.is_some() {
            "assigned"
        } else {
            "registered"
        };
        format!("{prefix}:{}:{}", self.participant_id, self.ref_id)
    }

    pub fn event_kind(&self) -> String {
        format!(
            "{}.{}",
            self.role,
            if self.session_origin.is_some() {
                "assigned"
            } else {
                "registered"
            }
        )
    }

    pub fn verified_event_id(&self) -> String {
        format!("title-verified:{}:{}", self.participant_id, self.ref_id)
    }

    pub fn superseded_event_id(&self) -> String {
        format!("title-superseded:{}:{}", self.participant_id, self.ref_id)
    }

    /// Title repair must not race the original model launch's generated
    /// title. Later Lead rounds and lineage are admitted only after that
    /// original round has settled. An attached session has no managed launch.
    pub fn ready(&self, work: &WorkRecord) -> bool {
        let origin = (self.role == "verifier").then_some(self.participant_id.as_str());
        if self.session_origin.is_some()
            || work.session_claimed(&self.backend, &self.ref_id, &self.participant_id, origin)
        {
            return false;
        }
        if self.backend == "chatgpt"
            && (self.account_id != work.account_id
                || self.project_id != work.project_id
                || self.account_user_id.is_none()
                || self.account_user_id != work.account_user_id)
        {
            return false;
        }
        if self.role == "lead" {
            let Some(lead) = &work.lead else {
                return false;
            };
            if self.participant_id == format!("L{}", lead.generation) {
                return lead.ref_id == self.ref_id
                    && lead.kind == self.backend
                    && lead.profile == self.profile
                    && lead.codex_binding == self.codex_binding
                    && lead.dispatch_id == self.dispatch_id
                    && (self.dispatch_id.is_none()
                        || work.lead_round.as_ref().is_some_and(|r| {
                            r.generation == lead.generation
                                && r.owns_lead(lead)
                                && (Some(&r.lane_id) != self.dispatch_id.as_ref()
                                    || (!r.unresolved() && r.accepted))
                        }));
            }
            return work.lead_history.iter().any(|h| {
                h.bound
                    && h.generation < lead.generation
                    && format!("L{}", h.generation) == self.participant_id
                    && h.ref_id == self.ref_id
                    && h.kind == self.backend
                    && h.profile == self.profile
                    && h.codex_binding == self.codex_binding
                    && h.dispatch_id == self.dispatch_id
            });
        }
        if work.participants.iter().any(|p| {
            p.backend == self.backend
                && p.ref_id == self.ref_id
                && p.session_id() == self.participant_id
                && !p.is_terminal()
                && p.dispatch_id.is_some()
        }) {
            return false;
        }
        work.participants.iter().any(|p| {
            p.participant_id == self.participant_id
                && p.role == self.role
                && p.backend == self.backend
                && p.ref_id == self.ref_id
                && p.profile == self.profile
                && p.codex_binding == self.codex_binding
                && p.dispatch_id == self.dispatch_id
                && (self.dispatch_id.is_none() || p.is_terminal())
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingSessionTitle {
    pub registration_id: String,
    /// MAX means no scheduled retry after a positive authority conflict.
    /// The original intent remains until explicit supersession/recovery.
    pub next_attempt_unix: u64,
    pub last_error: Option<String>,
}

/// A derived claim over an opaque model-session identity. Provider chat
/// IDs and daemon thread UUIDs cannot safely be made distinct by merely
/// supplying a different account, project or profile hint. Front is a
/// user-selected notification route and may serve more than one Work;
/// it cannot also be a managed model role.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct SessionClaim {
    backend: String,
    reference: String,
    owner: String,
}
impl SessionClaim {
    fn new(backend: &str, reference: &str, owner: &str) -> Option<Self> {
        (matches!(backend, "chatgpt" | "codex") && !reference.is_empty()).then(|| Self {
            backend: backend.into(),
            reference: reference.into(),
            owner: owner.into(),
        })
    }

    fn conflicts(&self, other: &Self, same_work: bool) -> bool {
        self.backend == other.backend
            && self.reference == other.reference
            && !(self.owner == "front" && other.owner == "front")
            && !(same_work && self.owner == other.owner)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkRecord {
    /// In-memory baseline of the existing locked transaction, never another
    /// persisted registry. Refreshed only after an atomic snapshot commit.
    #[serde(skip)]
    pub(crate) admitted_claims: RefCell<Option<(String, BTreeSet<SessionClaim>)>>,
    pub schema: String,
    pub work_id: String,
    pub title: String,
    /// `"direct"` (Tier 1) or `"orchestrated"` (Tier 2/3)
    pub tier: String,
    pub goal: String,
    #[serde(default)]
    pub completion_criteria: Vec<String>,
    /// `"running"`, `"waiting"`, `"waiting_user"`, `"completed"`, `"failed"`, `"cancelled"`
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detachment: Option<WorkDetachment>,
    pub account_id: Option<String>,
    /// Verified user paired with the native account at Work admission.
    /// Older records do not gain authority by reading the current user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_user_id: Option<String>,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    #[serde(default)]
    pub project_scope: Option<String>,
    #[serde(default)]
    pub session_prefixes: SessionPrefixes,
    /// `"inject_and_notify"` (default) or `"notify_only"`
    pub delivery_mode: String,
    pub front: FrontBinding,
    pub lead: Option<LeadBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lead_history: Vec<LeadHistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_lead: Option<LeadBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_round: Option<LeadRound>,
    #[serde(default)]
    pub lead_rollover: Option<LeadRollover>,
    #[serde(default)]
    pub lead_replay: Option<LeadReplay>,
    #[serde(default)]
    pub participants: Vec<Participant>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepSpec>,
    #[serde(default)]
    pub verification_policy: VerificationPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_dispositions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_cwd: Option<PathBuf>,
    pub wait_set: Option<WaitSet>,
    #[serde(default)]
    pub pending_deliveries: Vec<PendingDelivery>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_session_titles: Vec<PendingSessionTitle>,
    pub consumed_seq: u64,
    pub last_seq: u64,
    pub budget: WorkBudget,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// The Work snapshot owns local scheduling revocation. Original owner
/// records remain in place and keep their unresolved disposition and claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkDetachment {
    pub call_id: String,
    pub reason: String,
    pub previous_state: String,
    pub detached_at_unix: u64,
}

/// Borrow the existing durable Work authority without copying or storing
/// a second identity. Legacy missing user pins permit only original-lane
/// historical evidence, never a new managed ChatGPT effect.
#[derive(Debug, Clone, Copy)]
pub struct ChatGptScope<'a> {
    pub account: Option<&'a str>,
    pub user: Option<&'a str>,
    pub project: Option<&'a str>,
}

impl WorkRecord {
    pub fn chatgpt_scope(&self) -> ChatGptScope<'_> {
        ChatGptScope {
            account: self.account_id.as_deref(),
            user: self.account_user_id.as_deref(),
            project: self.project_id.as_deref(),
        }
    }

    fn check_schema(&self) -> io::Result<()> {
        let detached = self.schema == DETACHED_WORK_SCHEMA;
        if detached != self.is_detached()
            || detached != self.detachment.is_some()
            || self.detachment.as_ref().is_some_and(|revocation| {
                revocation.call_id.is_empty()
                    || revocation.call_id.len() > 160
                    || revocation.call_id.contains('\0')
                    || revocation.reason.trim().is_empty()
                    || revocation.reason.len() > 2000
                    || revocation.reason.contains('\0')
                    || revocation.previous_state == "detached"
                    || self.wait_set.as_ref().is_some_and(|wait| wait.armed)
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Work scheduling revocation",
            ));
        }
        for participant in &self.participants {
            participant.known_codex_completion()?;
        }
        let scoped = self.participants.iter().any(|p| {
            p.session_origin.is_some() || p.verification.as_ref().is_some_and(|v| v.scope.is_some())
        });
        let bound_codex = self
            .lead
            .iter()
            .chain(self.pending_lead.iter())
            .any(|l| l.codex_binding.is_some())
            || self.lead_history.iter().any(|h| h.codex_binding.is_some())
            || self.lead_round.iter().any(|r| r.codex_binding.is_some())
            || self.lead_rollover.iter().any(|r| r.codex_binding.is_some())
            || self.participants.iter().any(|p| p.codex_binding.is_some())
            || self
                .pending_deliveries
                .iter()
                .filter_map(|d| d.dispatch.as_ref())
                .any(|d| d.codex_binding.is_some());
        let notification_only = self
            .pending_deliveries
            .iter()
            .any(|d| d.notification_only_reason.is_some());
        if self.pending_deliveries.iter().any(|d| {
            d.notification_only_reason.as_ref().is_some_and(|reason| {
                reason.is_empty()
                    || d.target != "lead"
                    || d.advance_seq_to.is_some()
                    || d.dispatch.is_some()
                    || !d.receipts_tracked
                    || self.lead_round.as_ref().is_some_and(|round|
                        matches!(&round.purpose, LeadRoundPurpose::Wake { delivery_id } if delivery_id == &d.delivery_id)
                            && round.rejection().is_none())
            })
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "notification_only_disposition_conflict",
            ));
        }
        if detached
            || self.schema == SCOPED_REVIEW_SCHEMA
            || (matches!(self.schema.as_str(), WORK_SCHEMA | ROUND_SCHEMA)
                && !notification_only
                && !scoped
                && !bound_codex
                && self.account_user_id.is_none()
                && (self.schema == ROUND_SCHEMA || self.lead_round.is_none()))
        {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported Work schema",
            ))
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self.state.as_str(),
            "completed" | "failed" | "failed_verification" | "cancelled" | "detached"
        )
    }

    pub fn is_detached(&self) -> bool {
        self.state == "detached"
    }

    /// Common admission gate for local control and managed metadata. Reading
    /// historical evidence remains available without reviving scheduling.
    pub(crate) fn require_attached(&self) -> Result<(), &'static str> {
        if self.is_detached() {
            Err("work_detached")
        } else {
            Ok(())
        }
    }

    pub(crate) fn detach(&mut self, call_id: &str, reason: &str) -> Result<(), &'static str> {
        if self.is_terminal() {
            return Err("work_already_terminal");
        }
        if call_id.is_empty()
            || call_id.len() > 160
            || call_id.contains('\0')
            || reason.trim().is_empty()
            || reason.len() > 2000
            || reason.contains('\0')
        {
            return Err("invalid_detachment");
        }
        self.detachment = Some(WorkDetachment {
            call_id: call_id.to_owned(),
            reason: reason.to_owned(),
            previous_state: self.state.clone(),
            detached_at_unix: now_unix(),
        });
        self.state = "detached".to_owned();
        self.schema = DETACHED_WORK_SCHEMA.to_owned();
        if let Some(wait) = self.wait_set.as_mut() {
            wait.armed = false;
        }
        self.updated_at_unix = now_unix();
        Ok(())
    }

    pub fn can_start(&self) -> bool {
        !self.is_terminal() && self.state != "cancelling"
    }

    /// Wakeup count bounds logical wakes, not observations or internal
    /// attempts of an already authorized continuation.
    pub fn exhausted_budget(&self, now: u64, needs_wake_slot: bool) -> Option<(&'static str, u64)> {
        if now.saturating_sub(self.created_at_unix) >= self.budget.max_wall_secs {
            Some(("max_wall_secs", self.budget.max_wall_secs))
        } else if needs_wake_slot && self.budget.wakeups_used >= self.budget.max_wakeups {
            Some(("max_wakeups", u64::from(self.budget.max_wakeups)))
        } else {
            None
        }
    }

    /// Construct a candidate from its intent and the sole execution owner.
    /// Empty old mirrors carry no identity; a different known identity remains
    /// contradictory evidence and is never replaced by this view.
    pub fn creation_candidate(&self, round: &LeadRound) -> Option<LeadBinding> {
        let mut candidate = match round.purpose {
            LeadRoundPurpose::Launch => {
                let pending = self.pending_lead.as_ref()?;
                if pending.dispatch_id.as_deref() != Some(round.lane_id.as_str())
                    || pending.generation != round.generation
                    || pending.kind != round.backend
                    || pending.profile != round.profile
                    || pending.codex_binding != round.codex_binding
                    || !pending.ref_id.is_empty() && pending.ref_id != round.ref_id
                    || pending
                        .turn_id
                        .as_ref()
                        .is_some_and(|turn| Some(turn) != round.turn_id.as_ref())
                {
                    return None;
                }
                pending.clone()
            }
            LeadRoundPurpose::Bootstrap => {
                let intent = self.lead_rollover.as_ref()?;
                let generation = self.lead.as_ref()?.generation.checked_add(1)?;
                if intent.lane_id != round.lane_id
                    || generation != round.generation
                    || intent.backend != round.backend
                    || intent.profile != round.profile
                    || intent.codex_binding != round.codex_binding
                    || intent
                        .legacy_chat_id
                        .as_ref()
                        .is_some_and(|id| !id.is_empty() && id != &round.ref_id)
                {
                    return None;
                }
                intent.lead_plan(generation)
            }
            _ => return None,
        };
        candidate.ref_id = round.ref_id.clone();
        candidate.turn_id = round.turn_id.clone();
        Some(candidate)
    }

    pub fn pending_lead_view(&self) -> Option<LeadBinding> {
        self.lead_round
            .as_ref()
            .filter(|round| round.purpose == LeadRoundPurpose::Launch)
            .and_then(|round| self.creation_candidate(round))
            .or_else(|| self.pending_lead.clone())
    }

    pub fn rollover_round(&self) -> Option<&LeadRound> {
        self.lead_round.as_ref().filter(|round| {
            round.purpose == LeadRoundPurpose::Bootstrap && self.creation_candidate(round).is_some()
        })
    }

    /// The complete inventory of retained attempted scheduling records.
    /// Legacy records can be imported only if exactly one original effect
    /// is identifiable, and it agrees with any current round already saved.
    pub fn retained_lead_effect(&self) -> Result<Option<LeadRound>, &'static str> {
        let mut found: Option<LeadRound> = None;
        let mut add = |round: LeadRound| -> Result<(), &'static str> {
            if round.lane_id.is_empty() || !matches!(round.backend.as_str(), "chatgpt" | "codex") {
                return Err("legacy_lead_effect_identity_unconfirmed");
            }
            if found.is_some() {
                return Err("multiple_retained_lead_effects");
            }
            if let Some(current) = self.lead_round.as_ref() {
                if current.lane_id != round.lane_id
                    || current.purpose != round.purpose
                    || current.generation != round.generation
                    || current.backend != round.backend
                    || current.profile != round.profile
                    || current.codex_binding != round.codex_binding
                    || current.ref_id != round.ref_id
                    || round
                        .turn_id
                        .as_ref()
                        .is_some_and(|turn| current.turn_id.as_ref() != Some(turn))
                    || current.projected
                {
                    return Err("retained_lead_effect_conflicts_with_current_round");
                }
            }
            found = Some(round);
            Ok(())
        };
        if let Some(lead) = self.pending_lead.as_ref() {
            let lane = lead
                .dispatch_id
                .clone()
                .ok_or("legacy_lead_effect_identity_unconfirmed")?;
            if let Some(round) = self.lead_round.as_ref().filter(|round| {
                round.purpose == LeadRoundPurpose::Launch
                    && self.creation_candidate(round).is_some()
            }) {
                add(round.clone())?;
            } else {
                let mut round = LeadRound::new(lane, lead, LeadRoundPurpose::Launch);
                round.turn_id = lead.turn_id.clone();
                add(round)?;
            }
        }
        if let Some(intent) = self.lead_rollover.as_ref().filter(|intent| {
            intent.legacy_dispatched
                || self.rollover_round().is_some_and(|round| !round.projected)
                || intent
                    .legacy_chat_id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty())
                    && self.rollover_round().is_none()
        }) {
            if let Some(round) = self.rollover_round() {
                add(round.clone())?;
            } else {
                let generation = self
                    .lead
                    .as_ref()
                    .ok_or("legacy_lead_effect_identity_unconfirmed")?
                    .generation
                    .checked_add(1)
                    .ok_or("lead_generation_exhausted")?;
                let mut next = intent.lead_plan(generation);
                next.ref_id = intent.legacy_chat_id.clone().unwrap_or_default();
                let mut round =
                    LeadRound::new(intent.lane_id.clone(), &next, LeadRoundPurpose::Bootstrap);
                round.next_probe_at_unix = intent.next_probe_at_unix;
                add(round)?;
            }
        }
        if let Some(replay) = self
            .lead_replay
            .as_ref()
            .filter(|r| r.legacy_dispatched_until.is_some())
        {
            let lead = self
                .lead
                .as_ref()
                .ok_or("legacy_lead_effect_identity_unconfirmed")?;
            let through = replay
                .legacy_dispatched_until
                .expect("legacy dispatched replay");
            if through <= self.consumed_seq || through > replay.through_seq {
                return Err("legacy_lead_effect_identity_unconfirmed");
            }
            let purpose = LeadRoundPurpose::Replay {
                through_seq: through,
                final_batch: through == replay.through_seq,
            };
            // New records derive the attempt lane from the canonical round;
            // only the historical format without a current round derives
            // its lane from the historical replay marker contract.
            let lane = self
                .lead_round
                .as_ref()
                .filter(|r| r.purpose == purpose && r.owns_lead(lead))
                .map(|r| r.lane_id.clone())
                .unwrap_or_else(|| {
                    format!("{}_L{}_inbox_{}", self.work_id, lead.generation, through)
                });
            add(LeadRound::new(lane, lead, purpose))?;
        } else if let Some(round) = self.replay_round().filter(|round| !round.projected) {
            let LeadRoundPurpose::Replay { through_seq, .. } = round.purpose else {
                unreachable!("replay round");
            };
            let replay = self.lead_replay.as_ref().expect("replay intent");
            if through_seq > replay.through_seq || replay.through_seq > self.last_seq {
                return Err("legacy_lead_effect_identity_unconfirmed");
            }
            add(round.clone())?;
        }
        for delivery in self
            .pending_deliveries
            .iter()
            .filter(|d| d.target == "lead" && d.dispatch.is_some())
        {
            let dispatch = delivery.dispatch.as_ref().expect("dispatched delivery");
            let lead = self
                .lead
                .as_ref()
                .filter(|l| {
                    l.kind == dispatch.backend
                        && l.ref_id == dispatch.ref_id
                        && l.profile == dispatch.profile
                        && l.codex_binding == dispatch.codex_binding
                })
                .ok_or("legacy_delivery_identity_unconfirmed")?;
            add(LeadRound::new(
                dispatch.lane_id.clone(),
                lead,
                LeadRoundPurpose::Wake {
                    delivery_id: delivery.delivery_id.clone(),
                },
            ))?;
        }
        if found.is_none() && self.lead_round.is_none() && self.state == "cancelling" {
            if let Some(lead) = self.lead.as_ref() {
                if self.budget.wakeups_used != 0 || lead.rollover_internal_turns != 0 {
                    // V1 discarded accepted wake/replay identities. We cannot
                    // claim the creation turn represents the last owned round.
                    return Err("legacy_cancel_latest_lead_round_unconfirmed");
                }
                if let Some(dispatch) = lead.dispatch_id.as_ref() {
                    if !dispatch.starts_with("dispatch_") || lead.ref_id.is_empty() {
                        return Err("legacy_cancel_launch_identity_unconfirmed");
                    }
                    let mut round =
                        LeadRound::new(dispatch.clone(), lead, LeadRoundPurpose::Launch);
                    round.turn_id = lead.turn_id.clone();
                    round.accepted = true; // the original bound launch receipt
                    found = Some(round);
                }
            }
        }
        if let Some(round) = self.lead_round.as_ref().filter(|r| r.unresolved()) {
            let bound = self.lead.as_ref().is_some_and(|lead| round.owns_lead(lead));
            let valid = match round.purpose {
                LeadRoundPurpose::Launch => bound || found.is_some(),
                LeadRoundPurpose::Wake { .. } => bound,
                LeadRoundPurpose::Bootstrap | LeadRoundPurpose::Replay { .. } => found.is_some(),
            };
            if !valid {
                return Err("current_lead_round_owner_unconfirmed");
            }
        }
        Ok(found)
    }

    /// The current batch belongs to the round, not a second dispatch flag.
    /// A completed batch ceases to be pending when its cursor is projected;
    /// a rejected batch retains its exact deadline until a new round replaces it.
    pub fn replay_round(&self) -> Option<&LeadRound> {
        self.lead_replay.as_ref()?;
        let lead = self.lead.as_ref()?;
        self.lead_round.as_ref().filter(|round| {
            round.owns_lead(lead)
                && matches!(round.purpose, LeadRoundPurpose::Replay { through_seq, .. }
                    if through_seq > self.consumed_seq)
        })
    }

    /// Preserve conflicting legacy evidence for the existing reconciliation
    /// path. A successful import only supplies the original identity; it does
    /// not establish admission, completion or a new scheduling permission.
    fn import_lead_round(&mut self) {
        let Ok(original) = self.retained_lead_effect() else {
            return;
        };
        if let Some(round) = original {
            self.lead_round.get_or_insert(round);
            if self.schema == WORK_SCHEMA {
                self.schema = SCOPED_REVIEW_SCHEMA.to_owned();
            }
        }
        let Some(round) = self.lead_round.as_ref() else {
            return;
        };
        if self.creation_candidate(round).is_some() {
            match round.purpose {
                LeadRoundPurpose::Launch => {
                    let pending = self.pending_lead.as_mut().expect("launch intent");
                    pending.ref_id.clear();
                    pending.turn_id = None;
                }
                LeadRoundPurpose::Bootstrap => {
                    let intent = self.lead_rollover.as_mut().expect("rollover intent");
                    intent.legacy_dispatched = false;
                    intent.legacy_chat_id = None;
                }
                _ => unreachable!("creation candidate"),
            }
        }
        if let Some(replay) = self.lead_replay.as_mut() {
            if matches!(round.purpose, LeadRoundPurpose::Replay { .. }) {
                replay.legacy_dispatched_until = None;
            }
        }
    }

    pub fn lead_effect_available(&self) -> bool {
        self.retained_lead_effect()
            .is_ok_and(|effect| effect.is_none())
            && self
                .lead_round
                .as_ref()
                .is_none_or(LeadRound::ready_to_replace)
    }

    pub fn can_wake_lead(&self) -> bool {
        self.can_start() && self.state != "waiting_user" && self.retained_lead_effect().is_ok()
    }

    pub fn owns_delivery(&self, delivery: &PendingDelivery) -> bool {
        delivery.target=="lead" && self.lead_round.as_ref().is_some_and(|round|
            matches!(&round.purpose, LeadRoundPurpose::Wake { delivery_id } if delivery_id == &delivery.delivery_id)
            && self.lead.as_ref().is_some_and(|lead|round.owns_lead(lead))
            && delivery.dispatch.as_ref().is_none_or(|dispatch|dispatch.lane_id==round.lane_id
                && dispatch.backend==round.backend && dispatch.ref_id==round.ref_id
                && dispatch.profile==round.profile && dispatch.codex_binding==round.codex_binding))
    }

    pub fn derive_lead_continuation(&mut self, now: u64) -> bool {
        let Some(round) = self.lead_round.as_ref().filter(|r| r.ready_to_replace()) else {
            return false;
        };
        let disposition = round.disposition.expect("terminal round");
        let eligible = self.can_wake_lead()
            && round.purpose.substantive()
            && disposition != RoundDisposition::RejectedBeforeDispatch
            && self.lead.as_ref().is_some_and(|l| round.owns_lead(l))
            && self.steps.is_empty()
            && self.lead_rollover.is_none()
            && self.lead_replay.is_none()
            && !self.wait_set.as_ref().is_some_and(|w| w.armed)
            && !self.pending_deliveries.iter().any(|d| d.target == "lead")
            && !self.independent_review_unstarted()
            && self.pending_negative_verifier().is_none();
        if eligible {
            let outstanding: Vec<_> = self
                .participants
                .iter()
                .filter(|p| !p.is_terminal())
                .map(|p| p.participant_id.clone())
                .collect();
            let wait = WaitSet {
                wait_id: format!("round:{}", round.lane_id),
                wake_target: "lead".to_owned(),
                settled_round: outstanding.is_empty().then(|| round.lane_id.clone()),
                all_of: outstanding,
                any_of: vec![],
                on_user_event: false,
                deadline_unix: None,
                armed: true,
                created_at_unix: now,
                then_verify_shell: None,
                continuation_id: None,
                extra: Default::default(),
            };
            self.wait_set = Some(wait);
            self.state = "waiting".to_owned();
            return true;
        }
        false
    }

    /// A known created session cannot disappear when its settled creation
    /// round is replaced. It never becomes a successfully bound Lead merely
    /// because it has a durable reference.
    pub fn retain_unbound_creation(&mut self) {
        let Some(round) = self.lead_round.as_ref().filter(|r| {
            r.ready_to_replace()
                && !r.ref_id.is_empty()
                && matches!(
                    r.purpose,
                    LeadRoundPurpose::Launch | LeadRoundPurpose::Bootstrap
                )
        }) else {
            return;
        };
        if self.lead.as_ref().is_some_and(|l| round.owns_lead(l))
            || self.lead_history.iter().any(|h| h.matches_round(round))
        {
            return;
        }
        self.lead_history.push(LeadHistoryEntry {
            generation: round.generation,
            kind: round.backend.clone(),
            ref_id: round.ref_id.clone(),
            started_at_unix: None,
            bound: false,
            profile: round.profile.clone(),
            codex_binding: round.codex_binding.clone(),
            dispatch_id: Some(round.lane_id.clone()),
            turn_id: round.turn_id.clone(),
        });
        self.schema = SCOPED_REVIEW_SCHEMA.to_owned();
    }

    pub fn begin_lead_round(&mut self, round: LeadRound) -> Result<(), String> {
        if !self.lead_effect_available() {
            return Err("lead_round_unresolved".to_owned());
        }
        self.retain_unbound_creation();
        self.schema = SCOPED_REVIEW_SCHEMA.to_owned();
        self.lead_round = Some(round);
        Ok(())
    }

    fn retain_bound_lead(&mut self, lead: &LeadBinding, started_at_unix: Option<u64>) {
        if lead.ref_id.is_empty() {
            return;
        }
        let mut original = LeadHistoryEntry::from_binding(lead, started_at_unix);
        if let Some(entry) = self.lead_history.iter_mut().find(|h| {
            h.bound
                && h.generation == lead.generation
                && h.kind == lead.kind
                && h.ref_id == lead.ref_id
        }) {
            original.started_at_unix = entry.started_at_unix.or(started_at_unix);
            // The current binding is the actual original creation authority.
            *entry = original;
        } else {
            self.lead_history.push(original);
        }
    }

    fn import_lead_history(&mut self) -> io::Result<()> {
        let mut legacy = self
            .lead
            .as_mut()
            .map(|l| std::mem::take(&mut l.history))
            .unwrap_or_default();
        if let Some(pending) = self.pending_lead.as_mut() {
            legacy.append(&mut pending.history);
        }
        if !legacy.is_empty() {
            if !self.lead_history.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "lead_lineage_conflict",
                ));
            }
            self.lead_history = legacy;
        }
        if let Some(lead) = self.lead.clone() {
            if lead.kind == "codex"
                && self.lead_history.iter().any(|entry| {
                    entry.bound
                        && entry.generation == lead.generation
                        && entry.kind == lead.kind
                        && entry.ref_id == lead.ref_id
                        && entry.codex_binding != lead.codex_binding
                })
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "codex_lead_lineage_route_conflict",
                ));
            }
            self.retain_bound_lead(&lead, None);
        }
        if !self.lead_history.is_empty() {
            self.schema = SCOPED_REVIEW_SCHEMA.to_owned();
        }
        Ok(())
    }

    /// Existing public consumers may read successful Lead history under the
    /// Lead binding. It is a projection, never another stored claim ledger.
    pub fn lead_view(&self) -> Option<Value> {
        self.lead.as_ref().map(|lead| {
            let mut value = serde_json::to_value(lead).expect("serializable Lead binding");
            value["history"] = serde_json::to_value(
                self.lead_history
                    .iter()
                    .filter(|h| h.bound)
                    .collect::<Vec<_>>(),
            )
            .expect("serializable Lead history");
            value
        })
    }

    /// Existing v2 readers receive their historical dispatch view, derived
    /// from the current owner. The compatibility field is never a new writer.
    fn snapshot(&self) -> serde_json::Result<Value> {
        let mut value = serde_json::to_value(self)?;
        if self.pending_lead.is_some() {
            value["pending_lead"] = serde_json::to_value(self.pending_lead_view())?;
        }
        if let Some(round) = self.rollover_round() {
            value["lead_rollover"]["dispatched"] = serde_json::json!(
                !round.projected && !matches!(round.rejection(), Some(LeadRejection::RetryAt(_)))
            );
            value["lead_rollover"]["chat_id"] =
                serde_json::json!((!round.ref_id.is_empty()).then_some(&round.ref_id));
        }
        if let Some(replay) = &self.lead_replay {
            let attempted = self
                .replay_round()
                .filter(|round| !round.projected)
                .and_then(|round| match round.purpose {
                    LeadRoundPurpose::Replay { through_seq, .. } => Some(through_seq),
                    _ => None,
                });
            value["lead_replay"]["dispatched_until"] =
                serde_json::json!(replay.legacy_dispatched_until.or(attempted));
        }
        Ok(value)
    }

    pub fn work_view(&self) -> Value {
        let mut value = self.snapshot().expect("serializable Work");
        value["lead"] = serde_json::to_value(self.lead_view()).expect("serializable Lead view");
        value
    }

    pub fn bind_lead(&mut self, mut lead: LeadBinding) {
        if let Some(old) = self.lead.take() {
            self.retain_bound_lead(&old, None);
        }
        lead.history.clear();
        self.retain_bound_lead(&lead, Some(now_unix()));
        self.schema = SCOPED_REVIEW_SCHEMA.to_owned();
        self.lead = Some(lead);
        self.pending_lead = None;
        self.tier = "orchestrated".to_owned();
        if let Some(wait) = self.wait_set.as_mut().filter(|wait| wait.armed) {
            wait.wake_target = "lead".to_owned();
        }
    }

    pub fn active_worker_count(&self) -> u32 {
        self.participants
            .iter()
            .filter(|p| p.role == "worker" && !p.is_terminal())
            .count() as u32
    }

    pub fn verification_subject(&self) -> String {
        let workers: Vec<_> = self
            .participants
            .iter()
            .filter(|p| p.role == "worker")
            .map(|p| (&p.participant_id, &p.ref_id, &p.turn_id, &p.state))
            .collect();
        let mut subject = serde_json::json!([self.goal, self.completion_criteria, workers]);
        let mut unavailable = false;
        // The file snapshot is scoped to workspaces the Work is managing.
        if self.verification_policy != VerificationPolicy::None {
            let roots: std::collections::BTreeSet<_> = self
                .steps
                .iter()
                .map(|step| &step.cwd)
                .chain(self.review_cwd.iter())
                .chain(self.participants.iter().filter_map(|p| {
                    if p.role != "worker" {
                        return None;
                    }
                    p.worktree
                        .as_ref()
                        .map(|tree| &tree.path)
                        .or(p.write_workspace.as_ref())
                }))
                .collect();
            let mut snapshots = Vec::new();
            for root in &roots {
                match crate::workspace::verification_fingerprint(root) {
                    Ok(Some(hash)) => snapshots.push((*root, hash)),
                    Ok(None) => (),
                    Err(_) => {
                        unavailable = true;
                        snapshots.push((*root, "unavailable".to_owned()));
                    }
                }
            }
            if unavailable {
                // Include even the non-Git roots in a negative-only context.
                subject
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!(roots));
            }
            if !snapshots.is_empty() {
                subject
                    .as_array_mut()
                    .expect("verification subject is an array")
                    .push(serde_json::json!(snapshots));
            }
        }
        let hash = mcp_kit::sha256_hex(subject.to_string().as_bytes());
        if unavailable {
            format!("unavailable:{hash}")
        } else {
            hash
        }
    }

    pub fn verification_subject_available(subject: &str) -> bool {
        !subject.starts_with("unavailable:")
    }

    pub fn required_steps_completed(&self) -> bool {
        self.steps.iter().all(|step| {
            self.participants
                .iter()
                .any(|p| p.step_id.as_deref() == Some(&step.step_id) && p.state == "completed")
        })
    }

    pub fn has_failed_fixed_verifier(&self) -> bool {
        self.participants.iter().any(|p| {
            p.state == "failed"
                && self
                    .steps
                    .iter()
                    .any(|s| s.auto_verify && p.step_id.as_deref() == Some(&s.step_id))
        })
    }

    pub fn independent_review_unstarted(&self) -> bool {
        self.verification_policy == VerificationPolicy::IndependentReview
            && self.review_cwd.is_some()
            && !self
                .participants
                .iter()
                .any(|p| p.is_final_verifier() && p.backend != "shell")
    }

    pub fn latest_final_verifiers(&self) -> impl Iterator<Item = &Participant> {
        let mut checked = std::collections::HashSet::new();
        self.participants
            .iter()
            .rev()
            .filter(move |p| p.is_final_verifier() && checked.insert(&p.slug))
    }

    pub fn pending_negative_verifier(&self) -> Option<&Participant> {
        let subject = self.verification_subject();
        self.latest_final_verifiers().find(|p| {
            p.verification.as_ref().is_some_and(|v| {
                matches!(v.verdict, Some(Verdict::Fail | Verdict::Inconclusive))
                    && v.settled_subject.as_deref().unwrap_or(&v.subject) == subject
                    && !self.verification_dispositions.contains(&v.challenge)
            })
        })
    }

    pub fn verification_passed_with_shell_pending(&self, shell_pending: bool) -> bool {
        let subject = self.verification_subject();
        let latest: Vec<_> = self.latest_final_verifiers().collect();
        let any_required = match self.verification_policy {
            VerificationPolicy::None => true,
            VerificationPolicy::Automated => {
                shell_pending || latest.iter().any(|p| p.backend == "shell")
            }
            VerificationPolicy::IndependentReview => latest.iter().any(|p| p.backend != "shell"),
        };
        any_required
            && Self::verification_subject_available(&subject)
            && latest.into_iter().all(|p| {
                p.verification
                    .as_ref()
                    .is_some_and(|v| v.subject == subject && v.verdict == Some(Verdict::Pass))
            })
    }

    /// Derive the entire claim inventory from the existing Work bindings.
    /// History and pending destinations retain ownership. A reused verifier
    /// has its original session owner, but not its original assignment.
    fn session_claims(&self) -> BTreeSet<SessionClaim> {
        let mut claims = BTreeSet::new();
        let mut add = |backend: &str, reference: &str, owner: &str| {
            if let Some(claim) = SessionClaim::new(backend, reference, owner) {
                claims.insert(claim);
            }
        };
        for front in self
            .front
            .latest_chat_id
            .iter()
            .map(String::as_str)
            .chain(self.front.history.iter().map(|h| h.chat_id.as_str()))
        {
            add("chatgpt", front, "front");
        }
        for lead in self.lead.iter().chain(self.pending_lead.iter()) {
            add(&lead.kind, &lead.ref_id, &format!("L{}", lead.generation));
        }
        for history in &self.lead_history {
            add(&history.kind, &history.ref_id, &history.owner());
        }
        if let Some(rollover) = &self.lead_rollover {
            if let Some(reference) = &rollover.legacy_chat_id {
                // An unbound replacement is still the next Lead's claim.
                let generation = self
                    .lead
                    .as_ref()
                    .map_or(1, |l| l.generation.saturating_add(1));
                add(&rollover.backend, reference, &format!("L{generation}"));
            }
        }
        if let Some(round) = &self.lead_round {
            let owner = self
                .lead_history
                .iter()
                .find(|h| h.matches_round(round))
                .map(LeadHistoryEntry::owner)
                .unwrap_or_else(|| format!("L{}", round.generation));
            add(&round.backend, &round.ref_id, &owner);
        }
        for delivery in &self.pending_deliveries {
            if let Some(dispatch) = &delivery.dispatch {
                if delivery.target == "front" {
                    add(&dispatch.backend, &dispatch.ref_id, "front");
                } else if delivery.target == "lead" {
                    let owner = self
                        .lead
                        .as_ref()
                        .filter(|l| {
                            l.kind == dispatch.backend
                                && l.ref_id == dispatch.ref_id
                                && l.profile == dispatch.profile
                                && l.codex_binding == dispatch.codex_binding
                        })
                        .map(|l| format!("L{}", l.generation))
                        .or_else(|| {
                            self.lead_history
                                .iter()
                                .find(|h| {
                                    h.kind == dispatch.backend
                                        && h.ref_id == dispatch.ref_id
                                        && h.profile == dispatch.profile
                                        && h.codex_binding == dispatch.codex_binding
                                })
                                .map(LeadHistoryEntry::owner)
                        })
                        .or_else(|| {
                            self.lead_round
                                .as_ref()
                                .filter(|r| {
                                    r.lane_id == dispatch.lane_id
                                        && r.backend == dispatch.backend
                                        && r.ref_id == dispatch.ref_id
                                        && r.profile == dispatch.profile
                                        && r.codex_binding == dispatch.codex_binding
                                })
                                .map(|r| format!("L{}", r.generation))
                        })
                        .unwrap_or_else(|| format!("retained-delivery:{}", dispatch.lane_id));
                    add(&dispatch.backend, &dispatch.ref_id, &owner);
                }
            }
        }
        let verifier_origins: BTreeMap<_, _> = self
            .participants
            .iter()
            .filter(|p| p.role == "verifier" && p.session_origin.is_none())
            .map(|p| (p.participant_id.as_str(), p))
            .collect();
        for p in &self.participants {
            let origin = p.session_origin.as_deref().filter(|origin| {
                p.role == "verifier"
                    && verifier_origins.get(origin).is_some_and(|old| {
                        old.backend == p.backend
                            && old.ref_id == p.ref_id
                            && old.profile == p.profile
                            && old.codex_binding == p.codex_binding
                    })
            });
            add(&p.backend, &p.ref_id, origin.unwrap_or(&p.participant_id));
        }
        claims
    }

    pub fn session_claimed(
        &self,
        backend: &str,
        reference: &str,
        own_id: &str,
        verifier_origin: Option<&str>,
    ) -> bool {
        if backend == "shell" {
            return reference.is_empty()
                || self.participants.iter().any(|p| {
                    p.backend == "shell" && p.ref_id == reference && p.participant_id != own_id
                });
        }
        let Some(claim) = SessionClaim::new(backend, reference, verifier_origin.unwrap_or(own_id))
        else {
            // Shell receipt IDs are scoped to the Work and validated by
            // their own receipt owner, not a global model-session namespace.
            return reference.is_empty() && backend != "shell";
        };
        self.session_claims()
            .iter()
            .any(|old| claim.conflicts(old, true))
    }

    /// Resolve a reference's exact logical claim, including history.
    /// Multiple distinct roles in this Work are contradictory evidence.
    pub(crate) fn session_owner(
        &self,
        backend: &str,
        reference: &str,
    ) -> io::Result<Option<String>> {
        let claims = self.session_claims();
        let mut matching = claims
            .iter()
            .filter(|c| c.backend == backend && c.reference == reference);
        let first = matching.next();
        if matching.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session_binding_conflict",
            ));
        }
        Ok(first.map(|c| c.owner.clone()))
    }

    /// Explicit metadata is not allowed to race an unresolved Work-owned
    /// launch or a later assignment that can still generate its own title.
    pub(crate) fn manual_title_ready(&self, backend: &str, reference: &str) -> bool {
        !self.is_detached()
            && !self
                .pending_lead_view()
                .iter()
                .any(|l| l.kind == backend && l.ref_id == reference)
            && !self.lead_rollover.iter().any(|r| {
                r.backend == backend
                    && (r.legacy_chat_id.as_deref() == Some(reference)
                        || self
                            .rollover_round()
                            .is_some_and(|round| round.ref_id == reference))
            })
            && !self
                .lead_round
                .iter()
                .any(|r| r.backend == backend && r.ref_id == reference && r.unresolved())
            && !self.participants.iter().any(|p| {
                p.backend == backend
                    && p.ref_id == reference
                    && !p.is_terminal()
                    && (p.dispatch_id.is_some()
                        || p.registration_title.is_some() && p.state != "running")
            })
            && self.state != "cancelling"
    }

    /// Locate the original Codex binding through the existing session lineage.
    /// Metadata callers have only a reference; a matching UUID is not route
    /// proof. Missing/conflicting retained evidence fences the effect.
    pub fn codex_session_binding(
        &self,
        reference: &str,
        profile: Option<&str>,
    ) -> Result<&CodexBinding, String> {
        let mut matches = Vec::new();
        for lead in self.lead.iter().chain(self.pending_lead.iter()) {
            if lead.kind == "codex" && lead.ref_id == reference {
                matches.push((lead.profile.as_deref(), lead.codex_binding.as_ref()));
            }
        }
        for h in &self.lead_history {
            if h.kind == "codex" && h.ref_id == reference {
                matches.push((h.profile.as_deref(), h.codex_binding.as_ref()));
            }
        }
        for p in &self.participants {
            if p.backend == "codex" && p.ref_id == reference {
                matches.push((p.profile.as_deref(), p.codex_binding.as_ref()));
            }
        }
        if let Some(r) = self
            .lead_round
            .as_ref()
            .filter(|r| r.backend == "codex" && r.ref_id == reference)
        {
            matches.push((r.profile.as_deref(), r.codex_binding.as_ref()));
        }
        if let Some(r) = self
            .lead_rollover
            .as_ref()
            .filter(|r| r.backend == "codex" && r.legacy_chat_id.as_deref() == Some(reference))
        {
            matches.push((r.profile.as_deref(), r.codex_binding.as_ref()));
        }
        for d in self
            .pending_deliveries
            .iter()
            .filter_map(|d| d.dispatch.as_ref())
        {
            if d.backend == "codex" && d.ref_id == reference {
                matches.push((d.profile.as_deref(), d.codex_binding.as_ref()));
            }
        }
        let (label, binding) = matches
            .first()
            .copied()
            .ok_or("codex_original_route_unconfirmed")?;
        let binding = binding.ok_or("codex_original_route_unconfirmed")?;
        if profile.is_some_and(|requested| Some(requested) != label)
            || matches
                .iter()
                .any(|(p, b)| *p != label || *b != Some(binding))
        {
            return Err("codex_session_route_conflict".to_owned());
        }
        Ok(binding)
    }

    pub fn next_role_index(&self, role: &str) -> u32 {
        self.participants
            .iter()
            .filter(|p| p.role == role)
            .map(|p| p.index)
            .max()
            .unwrap_or(0)
            + 1
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxEvent {
    pub seq: u64,
    pub event_id: String,
    pub kind: String,
    pub timestamp_unix: u64,
    pub actor: String,
    pub summary: String,
    #[serde(default)]
    pub data: Value,
}

pub struct WorkLock {
    _file: File,
}

/// The per-reference metadata lease carries an exact unresolved transport
/// receipt, not a second session-ownership registry. The Work inventory
/// still decides ownership. A dropped file lock is not effect settlement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MetadataScope {
    pub account: String,
    pub user: String,
    pub project: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MetadataRegistration {
    pub work_id: String,
    pub registration_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MetadataTerminal {
    pub outcome: Result<(), String>,
    pub retry_at: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MetadataAttempt {
    pub schema: String,
    pub attempt_id: String,
    pub title_nonce: Option<String>,
    pub backend: String,
    pub reference: String,
    pub title: String,
    pub scope: Option<MetadataScope>,
    pub codex_binding: Option<CodexBinding>,
    pub registration: Option<MetadataRegistration>,
    pub terminal: Option<MetadataTerminal>,
}
impl MetadataAttempt {
    pub fn valid(&self) -> bool {
        self.schema == "session-metadata-v2"
            && self.valid_request()
            && self.registration.as_ref().is_none_or(|r| {
                is_safe_work_id(&r.work_id)
                    && !r.registration_id.is_empty()
                    && r.registration_id.len() <= 300
                    && !r.registration_id.chars().any(char::is_control)
            })
            && self.terminal.as_ref().is_none_or(|t| match &t.outcome {
                Ok(()) => t.retry_at.is_none(),
                Err(error) => {
                    !error.is_empty()
                        && error.chars().count() <= 240
                        && t.retry_at.is_some() == self.registration.is_some()
                }
            })
            && match self.backend.as_str() {
                "chatgpt" => self.title_nonce.as_ref().is_some_and(|n| {
                    n.len() == 32
                        && n.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                }),
                "codex" => self.title_nonce.is_none(),
                _ => false,
            }
    }
    pub fn valid_request(&self) -> bool {
        self.attempt_id.len() == 64
            && self
                .attempt_id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && !self.reference.is_empty()
            && self.reference.len() <= 128
            && !self.reference.chars().any(char::is_control)
            && !self.title.is_empty()
            && self.title.len() <= 200
            && !self.title.chars().any(char::is_control)
            && match self.backend.as_str() {
                "chatgpt" => {
                    self.codex_binding.is_none()
                        && self
                            .scope
                            .as_ref()
                            .is_none_or(|s| !s.account.is_empty() && !s.user.is_empty())
                }
                "codex" => self.scope.is_none() && self.codex_binding.is_some(),
                _ => false,
            }
    }
    fn matches_registration(&self, work: &WorkRecord, registration: &SessionRegistration) -> bool {
        self.registration.as_ref().is_some_and(|r| {
            r.work_id == work.work_id && r.registration_id == registration.event_id()
        }) && self.backend == registration.backend
            && self.reference == registration.ref_id
            && self.title == registration.session_title
            && self.codex_binding == registration.codex_binding
            && (if self.backend == "chatgpt" {
                self.scope.as_ref().is_some_and(|s| {
                    Some(&s.account) == registration.account_id.as_ref()
                        && Some(&s.user) == registration.account_user_id.as_ref()
                        && s.project == registration.project_id
                })
            } else {
                self.scope.is_none()
            })
    }
}
pub(crate) struct MetadataLease {
    _lock: WorkLock,
    receipt: PathBuf,
    pub backend: String,
    pub reference: String,
}
impl MetadataLease {
    pub fn pending(&self) -> io::Result<Option<MetadataAttempt>> {
        match read_private_file(&self.receipt, 16_384) {
            Ok(bytes) => {
                let record: MetadataAttempt = serde_json::from_slice(&bytes)?;
                if !record.valid()
                    || record.backend != self.backend
                    || record.reference != self.reference
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "session_metadata_receipt_conflict",
                    ));
                }
                // A prior rename followed by a directory sync failure is
                // still a fence; make its durability explicit before use.
                File::open(self.receipt.parent().expect("metadata directory"))?.sync_all()?;
                Ok(Some(record))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn begin(&self, attempt: &MetadataAttempt) -> io::Result<()> {
        if !attempt.valid()
            || attempt.terminal.is_some()
            || attempt.backend != self.backend
            || attempt.reference != self.reference
            || self.pending()?.is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "session_metadata_reconciliation_required",
            ));
        }
        File::open(
            self.receipt
                .parent()
                .and_then(Path::parent)
                .expect("metadata state root"),
        )?
        .sync_all()?;
        write_atomic_private(&self.receipt, &serde_json::to_vec(attempt)?)
    }
    /// Capture the exact terminal outcome durably before any projection.
    /// This also protects a finished Codex RPC if the next local step fails.
    pub(crate) fn record_terminal(
        &self,
        attempt: &MetadataAttempt,
        terminal: MetadataTerminal,
    ) -> io::Result<MetadataAttempt> {
        if attempt.terminal.is_some() || self.pending()?.as_ref() != Some(attempt) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session_metadata_receipt_conflict",
            ));
        }
        let mut settled = attempt.clone();
        settled.terminal = Some(terminal);
        if !settled.valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session_metadata_terminal_invalid",
            ));
        }
        write_atomic_private(&self.receipt, &serde_json::to_vec(&settled)?)?;
        Ok(settled)
    }
    // Only the ledger's disposition projector may release an exact
    // terminal receipt. No transport observer can delete it on its own.
    fn release_terminal(&self, attempt: &MetadataAttempt) -> io::Result<()> {
        if attempt.terminal.is_none() || self.pending()?.as_ref() != Some(attempt) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "session_metadata_receipt_conflict",
            ));
        }
        fs::remove_file(&self.receipt)?;
        File::open(self.receipt.parent().expect("metadata directory"))?.sync_all()
    }
}

#[derive(Debug, Clone)]
pub struct Ledger {
    root: PathBuf,
    bounded_work_locks: bool,
}

impl Ledger {
    pub fn open(state_root: PathBuf) -> io::Result<Self> {
        ensure_private_dir(&state_root)?;
        ensure_private_dir(&state_root.join("jobs"))?;
        Ok(Self {
            root: state_root,
            bounded_work_locks: false,
        })
    }

    /// Inspect the same retained Work inventory without initializing or
    /// repairing the state root. Used by the status/activation reader.
    pub fn inspect_works(state_root: PathBuf) -> io::Result<Vec<(String, WorkRecord)>> {
        // O_NOFOLLOW protects the final component, not a preceding symlink
        // followed by a trailing separator or ".". Normalize spelling
        // without resolving symlinks or traversing a parent component.
        if state_root
            .components()
            .any(|part| part == Component::ParentDir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "parent traversal in state root",
            ));
        }
        let state_root: PathBuf = state_root.components().collect();
        if !matches!(
            state_root.components().next_back(),
            Some(Component::Normal(_))
        ) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid state root",
            ));
        }
        match fs::symlink_metadata(&state_root) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
            Ok(_) => (),
        }
        require_private_directory(&state_root)?;
        Self {
            root: state_root,
            bounded_work_locks: false,
        }
        .list_works_with_schema()
    }

    pub fn with_bounded_locks(mut self) -> Self {
        self.bounded_work_locks = true;
        self
    }

    pub fn lock_relay(&self) -> io::Result<WorkLock> {
        Self::lock(&self.root.join("relay.lock"), true)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn jobs_dir(&self) -> PathBuf {
        self.root.join("jobs")
    }

    pub fn work_dir(&self, work_id: &str) -> io::Result<PathBuf> {
        if !is_safe_work_id(work_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid work_id",
            ));
        }
        Ok(self.jobs_dir().join(work_id))
    }

    pub fn lock_work(&self, work_id: &str) -> io::Result<WorkLock> {
        let dir = self.work_dir(work_id)?;
        ensure_private_dir(&dir)?;
        self.lock_mutation(&dir.join(".lock"))
    }

    pub fn lock_writers(&self) -> io::Result<WorkLock> {
        self.lock_mutation(&self.root.join("writers.lock"))
    }

    pub fn writer_busy(&self, workspace: &Path) -> io::Result<bool> {
        for id in self.list_work_ids()? {
            let work = self.load_work(&id)?;
            if work.participants.iter().any(|p| {
                !p.is_terminal()
                    && p.write_workspace
                        .as_ref()
                        .is_some_and(|old| workspace.starts_with(old) || old.starts_with(workspace))
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn lock_project_scope(&self, account: &str, key: &str) -> io::Result<(WorkLock, PathBuf)> {
        let dir = self.root.join("projects");
        ensure_private_dir(&dir)?;
        Ok((
            self.lock_mutation(&dir.join(format!("{account}.lock")))?,
            dir.join(format!("{key}.json")),
        ))
    }

    fn lock_mutation(&self, path: &Path) -> io::Result<WorkLock> {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        loop {
            match Self::lock(path, self.bounded_work_locks) {
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        && start.elapsed() < Duration::from_millis(150) =>
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                result => return result,
            }
        }
    }

    pub(crate) fn lock(lock_path: &Path, nonblocking: bool) -> io::Result<WorkLock> {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(lock_path)?;
        let flags = libc::LOCK_EX | if nonblocking { libc::LOCK_NB } else { 0 };
        loop {
            let rc = unsafe { libc::flock(file.as_raw_fd(), flags) };
            if rc == 0 {
                break;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
        Ok(WorkLock { _file: file })
    }

    /// Advisory check before owner operations. The atomic Work write below
    /// is the admission boundary; this read alone grants no reservation.
    pub fn session_claimed(
        &self,
        work: &WorkRecord,
        backend: &str,
        reference: &str,
        own_id: &str,
        origin: Option<&str>,
    ) -> io::Result<bool> {
        if work.session_claimed(backend, reference, own_id, origin) {
            return Ok(true);
        }
        let Some(claim) = SessionClaim::new(backend, reference, origin.unwrap_or(own_id)) else {
            return Ok(false);
        };
        self.other_session_claims_conflict(&work.work_id, std::iter::once(&claim))
    }

    /// Historical verdicts remain evidence, but a legacy conflicting
    /// model-session claim cannot establish independent final approval.
    pub fn verification_passed(&self, work: &WorkRecord, shell_pending: bool) -> bool {
        work.verification_passed_with_shell_pending(shell_pending)
            && work.latest_final_verifiers().all(|p| {
                p.backend == "shell"
                    || !self
                        .session_claimed(
                            work,
                            &p.backend,
                            &p.ref_id,
                            &p.participant_id,
                            p.session_origin.as_deref(),
                        )
                        .unwrap_or(true)
            })
    }

    fn other_session_claims_conflict<'a>(
        &self,
        work_id: &str,
        claims: impl Iterator<Item = &'a SessionClaim>,
    ) -> io::Result<bool> {
        let mut wanted = BTreeMap::new();
        for claim in claims {
            let managed = wanted
                .entry((claim.backend.as_str(), claim.reference.as_str()))
                .or_insert(false);
            *managed |= claim.owner != "front";
        }
        if wanted.is_empty() {
            return Ok(false);
        }
        for id in self.list_work_ids()?.into_iter().filter(|id| id != work_id) {
            let mut other = self.load_work(&id)?;
            // A legacy durable rebind event may precede its snapshot. New
            // writes always reserve the claim in the snapshot first.
            self.import_legacy_front(&mut other)?;
            if other.session_claims().iter().any(|old| {
                wanted
                    .get(&(old.backend.as_str(), old.reference.as_str()))
                    .is_some_and(|managed| *managed || old.owner != "front")
            }) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn metadata_key(backend: &str, reference: &str) -> String {
        mcp_kit::sha256_hex(
            serde_json::json!([backend, reference])
                .to_string()
                .as_bytes(),
        )
    }
    pub(crate) fn metadata_receipt_exists(
        &self,
        backend: &str,
        reference: &str,
    ) -> io::Result<bool> {
        let path = self.root.join("session-metadata-locks").join(format!(
            "{}.pending.json",
            Self::metadata_key(backend, reference)
        ));
        match fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// A short per-reference lease excludes concurrent admission and
    /// metadata effects. Durable pending evidence survives lease release.
    /// Never wait on it while holding the global admission lock.
    pub(crate) fn lock_session_metadata(
        &self,
        backend: &str,
        reference: &str,
    ) -> io::Result<MetadataLease> {
        let dir = self.root.join("session-metadata-locks");
        ensure_private_dir(&dir)?;
        let key = Self::metadata_key(backend, reference);
        Ok(MetadataLease {
            _lock: Self::lock(&dir.join(&key), true)?,
            receipt: dir.join(format!("{key}.pending.json")),
            backend: backend.to_owned(),
            reference: reference.to_owned(),
        })
    }

    /// Scan the same retained claims (including committed legacy Front
    /// projection). Multiple managed owners or managed+Front is conflict.
    pub(crate) fn managed_title_work(
        &self,
        backend: &str,
        reference: &str,
    ) -> io::Result<Option<String>> {
        let mut owner = None;
        let mut front = false;
        for id in self.list_work_ids()? {
            let mut work = self.load_work(&id)?;
            self.import_legacy_front(&mut work)?;
            if let Some(role) = work.session_owner(backend, reference)? {
                if role == "front" {
                    if owner.is_some() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "session_binding_conflict",
                        ));
                    }
                    front = true;
                } else if owner.replace(id).is_some() || front {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "session_binding_conflict",
                    ));
                }
            }
        }
        Ok(owner)
    }

    fn admit_session_changes(
        &self,
        work: &WorkRecord,
        current: &BTreeSet<SessionClaim>,
        required: &BTreeSet<SessionClaim>,
    ) -> io::Result<Option<(WorkLock, Vec<MetadataLease>)>> {
        let mut baseline = work.admitted_claims.borrow_mut();
        if baseline.as_ref().is_none_or(|(id, _)| id != &work.work_id) {
            // New records and direct fixture writes have no loaded transaction.
            let claims = match self.load_work(&work.work_id) {
                Ok(old) => old.session_claims(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
                Err(e) => return Err(e),
            };
            *baseline = Some((work.work_id.clone(), claims));
        }
        let previous = &baseline.as_ref().expect("transaction baseline").1;
        let checked: BTreeSet<_> = current
            .difference(previous)
            .chain(required.iter())
            .collect();
        if checked.is_empty() {
            return Ok(None);
        }
        let lease = self.lock_mutation(&self.root.join("session-admission.lock"))?;
        // Equal opaque references are adjacent in the ordered inventory.
        // A reused original verifier is one claim, not a new owner.
        if !required.is_subset(current)
            || current
                .iter()
                .zip(current.iter().skip(1))
                .any(|(left, right)| {
                    left.conflicts(right, true)
                        && (checked.contains(left) || checked.contains(right))
                })
            || self.other_session_claims_conflict(&work.work_id, checked.iter().copied())?
        {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "session_binding_conflict",
            ));
        }
        // Only new opaque references take these short leases. Rechecking
        // an existing registration and ordinary snapshot saves do not.
        let mut metadata = Vec::new();
        let mut keys = BTreeSet::new();
        for claim in current.difference(previous) {
            if keys.insert((&claim.backend, &claim.reference)) {
                let guard = self
                    .lock_session_metadata(&claim.backend, &claim.reference)
                    .map_err(|e| {
                        if e.kind() == io::ErrorKind::WouldBlock {
                            io::Error::new(io::ErrorKind::AlreadyExists, "session_metadata_busy")
                        } else {
                            e
                        }
                    })?;
                if guard.pending()?.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "session_metadata_reconciliation_required",
                    ));
                }
                metadata.push(guard);
            }
        }
        Ok(Some((lease, metadata)))
    }

    fn save_with_claims(
        &self,
        work: &WorkRecord,
        required: &BTreeSet<SessionClaim>,
    ) -> io::Result<()> {
        work.check_schema()?;
        let current = work.session_claims();
        let _admission = self.admit_session_changes(work, &current, required)?;
        let dir = self.work_dir(&work.work_id)?;
        ensure_private_dir(&dir)?;
        let bytes = work
            .snapshot()
            .and_then(|value| serde_json::to_vec_pretty(&value))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic_private(&dir.join("work.json"), &bytes)?;
        work.admitted_claims
            .replace(Some((work.work_id.clone(), current)));
        Ok(())
    }

    pub fn save_work(&self, work: &WorkRecord) -> io::Result<()> {
        self.save_with_claims(work, &BTreeSet::new())
    }

    /// The relay holds the Work lock and has observed exact completed status
    /// through the pinned owner connection. Publish the original fact before
    /// any notice or dependent settlement; a failed write aborts this tick.
    pub fn record_codex_completion(
        &self,
        work: &mut WorkRecord,
        index: usize,
        observed: OriginalCodexCompletion,
    ) -> io::Result<()> {
        let p = &mut work.participants[index];
        if p.managed_codex_identity().as_ref() != Some(&observed) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "original_codex_completion_conflict",
            ));
        }
        if p.known_codex_completion()? {
            return Ok(());
        }
        if !matches!(p.state.as_str(), "running" | "reconciliation_required") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "original_codex_completion_state_unconfirmed",
            ));
        }
        p.original_codex_completion = Some(observed);
        if let Err(error) = self.save_work(work) {
            work.participants[index].original_codex_completion = None;
            return Err(error);
        }
        Ok(())
    }

    /// Persist daemon-assigned identities in the already reserved Work slot.
    /// A failed publication cannot authorize the next daemon RPC. No new
    /// admission or registration is created by these callbacks.
    pub fn record_codex_participant(
        &self,
        work: &mut WorkRecord,
        position: usize,
        assigned: AssignedIdentity<'_>,
    ) -> Result<(), String> {
        let p = work
            .participants
            .get_mut(position)
            .ok_or("participant reservation missing")?;
        if p.backend != "codex" || p.state != "dispatching" || p.dispatch_id.is_none() {
            return Err("original Codex participant reservation changed".into());
        }
        let previous = p.clone();
        match assigned {
            AssignedIdentity::Thread(thread)
                if p.turn_id.is_none() && (p.ref_id.is_empty() || p.ref_id == thread) =>
            {
                p.ref_id = thread.to_owned();
            }
            AssignedIdentity::Turn { thread_id, turn_id }
                if p.ref_id == thread_id && p.turn_id.is_none() =>
            {
                p.turn_id = Some(turn_id.to_owned());
            }
            _ => return Err("original Codex participant identity changed".into()),
        }
        if let Err(error) = self.save_work(work) {
            work.participants[position] = previous;
            return Err(error.to_string());
        }
        Ok(())
    }

    /// Persist daemon-assigned identity in the original round. Creation intent
    /// and its v2 compatibility view never receive a second execution write.
    pub fn record_codex_round(
        &self,
        work: &mut WorkRecord,
        assigned: AssignedIdentity<'_>,
    ) -> Result<(), String> {
        let previous = work
            .lead_round
            .clone()
            .ok_or("original Lead round missing")?;
        let mut round = previous.clone();
        if round.backend != "codex" || !round.unresolved() || round.accepted {
            return Err("original Codex round reservation changed".into());
        }
        match assigned {
            AssignedIdentity::Thread(thread)
                if round.turn_id.is_none()
                    && (round.ref_id.is_empty() || round.ref_id == thread) =>
            {
                round.ref_id = thread.to_owned();
            }
            AssignedIdentity::Turn { thread_id, turn_id }
                if round.ref_id == thread_id && round.turn_id.is_none() =>
            {
                round.turn_id = Some(turn_id.to_owned());
                round.accepted = true;
            }
            _ => return Err("original Codex round identity changed".into()),
        }
        work.lead_round = Some(round);
        if let Err(error) = self.save_work(work) {
            work.lead_round = Some(previous);
            return Err(error.to_string());
        }
        Ok(())
    }

    /// Import the old event-first binding without treating a current remote
    /// chat as proof. Cross-Work checks use this same read-only projection.
    fn import_legacy_front(&self, work: &mut WorkRecord) -> io::Result<bool> {
        if work.front.projected_generation.is_some() {
            return Ok(false);
        }
        let events = self.read_committed_events(work, |e| {
            e.kind == "front.rebound" || e.event_id.starts_with("rebind:")
        })?;
        let conflict = || io::Error::new(io::ErrorKind::InvalidData, "front_rebind_event_conflict");
        for event in events {
            let generation = event.data["generation"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(conflict)?;
            let reference = event.data["chat_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(conflict)?;
            if event.kind != "front.rebound"
                || event.actor != format!("F{generation}")
                || event.event_id != format!("rebind:{generation}:{reference}")
                || event.data != serde_json::json!({"generation":generation,"chat_id":reference})
                || work
                    .front
                    .history
                    .iter()
                    .any(|h| h.generation == generation && h.chat_id != reference)
                || (generation == work.front.generation
                    && work.front.latest_chat_id.as_deref() != Some(reference))
            {
                return Err(conflict());
            }
            if generation > work.front.generation {
                if work.front.generation.checked_add(1) != Some(generation) {
                    return Err(conflict());
                }
                work.front.generation = generation;
                work.front.latest_chat_id = Some(reference.to_owned());
            }
            if !work
                .front
                .history
                .iter()
                .any(|h| h.generation == generation)
            {
                work.front.history.push(FrontHistoryEntry {
                    generation,
                    chat_id: reference.to_owned(),
                    bound_at_unix: event.timestamp_unix,
                });
            }
            work.last_seq = work.last_seq.max(event.seq);
            work.updated_at_unix = work.updated_at_unix.max(event.timestamp_unix);
        }
        work.front.projected_generation = Some(work.front.generation);
        Ok(true)
    }

    /// The snapshot reserves the destination before the event append. A
    /// crash at either boundary can only resume this original projection.
    fn project_front_rebind(&self, work: &mut WorkRecord) -> io::Result<()> {
        let generation = work.front.generation;
        let projected = work.front.projected_generation.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "front_binding_unconfirmed")
        })?;
        if projected == generation {
            return Ok(());
        }
        let reference = work
            .front
            .latest_chat_id
            .clone()
            .filter(|reference| {
                projected.checked_add(1) == Some(generation)
                    && work
                        .front
                        .history
                        .last()
                        .is_some_and(|h| h.generation == generation && h.chat_id == *reference)
            })
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "front_binding_unconfirmed")
            })?;
        let id = format!("rebind:{generation}:{reference}");
        let actor = format!("F{generation}");
        let data = serde_json::json!({"generation":generation,"chat_id":reference});
        self.read_committed_event(work, &id)?;
        let (event, _) = self.append_event_if_absent(
            work,
            &id,
            "front.rebound",
            &actor,
            &format!("Front rebound to F{generation} ({reference})"),
            data.clone(),
        )?;
        if event.kind != "front.rebound" || event.actor != actor || event.data != data {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "front_rebind_event_conflict",
            ));
        }
        work.front.projected_generation = Some(generation);
        self.save_work(work)
    }

    pub fn commit_front_rebind(&self, work: &mut WorkRecord) -> io::Result<()> {
        // The admitted Work snapshot, not an unprojected event, is the
        // reservation. The event is recoverable from the same binding.
        self.save_work(work)?;
        self.project_front_rebind(work)
    }

    pub fn load_work(&self, work_id: &str) -> io::Result<WorkRecord> {
        self.load_work_with_schema(work_id).map(|(_, work)| work)
    }

    fn load_work_with_schema(&self, work_id: &str) -> io::Result<(String, WorkRecord)> {
        let dir = self.work_dir(work_id)?;
        let path = dir.join("work.json");
        let raw = read_private_file(&path, 2 * 1024 * 1024)?;
        let mut work: WorkRecord = serde_json::from_slice(&raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        work.check_schema()?;
        if work.work_id != work_id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Work ID does not match its directory",
            ));
        }
        let stored_schema = work.schema.clone();
        if !work.is_detached() {
            work.import_lead_round();
            work.import_lead_history()?;
            if stored_schema == ROUND_SCHEMA {
                work.schema = SCOPED_REVIEW_SCHEMA.to_owned();
            }
        }
        Ok((stored_schema, work))
    }

    /// Call only while holding the Work lock. Restore committed outcomes
    /// before any new effect or adjudication, including MCP mutations.
    pub fn load_work_for_update(&self, work_id: &str) -> io::Result<WorkRecord> {
        let mut work = self.load_work(work_id)?;
        work.admitted_claims
            .replace(Some((work.work_id.clone(), work.session_claims())));
        if work.is_detached() {
            self.project_detachment(&mut work)?;
            return Ok(work);
        }
        if self.import_legacy_front(&mut work)? {
            self.save_work(&work)?;
        }
        self.project_front_rebind(&mut work)?;
        self.recover_participant_settlements(&mut work)?;
        Ok(work)
    }

    /// Snapshot-first revocation fences scheduling even if the audit append
    /// fails. The existing Inbox projection is recoverable without an owner
    /// call; no participant, round, delivery or claim is rewritten.
    pub(crate) fn commit_detachment(&self, work: &mut WorkRecord) -> io::Result<()> {
        self.save_work(work)?;
        self.project_detachment(work)
    }

    fn project_detachment(&self, work: &mut WorkRecord) -> io::Result<()> {
        let Some(revocation) = work.detachment.clone() else {
            return Ok(());
        };
        let data = serde_json::to_value(&revocation).map_err(io::Error::other)?;
        let old_seq = work.last_seq;
        let (event, appended) = self.append_event_if_absent(
            work,
            "work:detached",
            "work.detached",
            "operator",
            "Local scheduling revoked; original owner outcomes and claims retained",
            data.clone(),
        )?;
        if event.kind != "work.detached" || event.actor != "operator" || event.data != data {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Work detachment audit conflict",
            ));
        }
        if appended || work.last_seq != old_seq {
            self.save_work(work)?;
        }
        Ok(())
    }

    fn recover_participant_settlements(&self, work: &mut WorkRecord) -> io::Result<()> {
        let active: BTreeMap<_, _> = work
            .participants
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.is_terminal())
            .map(|(index, p)| (p.participant_id.clone(), index))
            .collect();
        if active.is_empty() {
            return Ok(());
        }
        let events = self.read_committed_events(work, |event| {
            event
                .event_id
                .strip_prefix("settle:")
                .and_then(|id| id.split_once(':'))
                .is_some_and(|(pid, _)| active.contains_key(pid))
        })?;
        if events.is_empty() {
            return Ok(());
        }
        // Check the whole batch before changing any projection. A legacy
        // sparse outcome cannot establish its historical adjudicated subject.
        let mut outcomes = Vec::with_capacity(events.len());
        let mut seen = std::collections::HashSet::new();
        for event in events {
            let index = active[event
                .event_id
                .strip_prefix("settle:")
                .unwrap()
                .split_once(':')
                .unwrap()
                .0];
            if !seen.insert(index) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "multiple participant settlement claims",
                ));
            }
            let outcome: ParticipantSettlement = serde_json::from_value(event.data.clone())
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "participant settlement evidence incomplete",
                    )
                })?;
            outcome.validate(&work.participants[index], &event)?;
            outcomes.push((index, outcome, event.seq, event.timestamp_unix));
        }
        for (index, outcome, seq, ts) in outcomes {
            outcome.project(&mut work.participants[index], ts);
            work.last_seq = work.last_seq.max(seq);
            work.updated_at_unix = work.updated_at_unix.max(ts);
        }
        self.save_work(work)
    }

    /// Record and project a single terminal outcome. The caller supplies an
    /// already adjudicated participant; the durable receipt is never
    /// overwritten or reinterpreted on retry.
    pub fn commit_participant_settlement(
        &self,
        work: &mut WorkRecord,
        index: usize,
        settled: &Participant,
    ) -> io::Result<()> {
        let p = &work.participants[index];
        let outcome = ParticipantSettlement::from_participant(settled);
        let id = ParticipantSettlement::event_id(p);
        let actor = p.participant_id.clone();
        let kind = outcome.event_kind();
        let summary = format!(
            "{} {} ({}, {}) {}: {}",
            p.role,
            p.participant_id,
            p.slug,
            p.ref_id,
            outcome.state,
            truncate_chars(&outcome.result_summary, 400)
        );
        let data = serde_json::to_value(&outcome)?;
        let expected = InboxEvent {
            seq: 0,
            event_id: id.clone(),
            kind: kind.to_owned(),
            timestamp_unix: 0,
            actor: actor.clone(),
            summary: summary.clone(),
            data: data.clone(),
        };
        outcome.validate(p, &expected)?;
        let event = if let Some(event) = self.read_committed_event(work, &id)? {
            // The original outcome, not a later observation, is authoritative.
            event
        } else {
            // The execution settlement is distinct from the verdict. Retain
            // the existing public event, but validate the exact turn state.
            if p.role == "verifier" && outcome.state != "cancelled" {
                let receipt = serde_json::json!({"state":outcome.state,"ref_id":outcome.ref_id});
                let (event, _) = self.append_event_if_absent(
                    work,
                    &format!("verifier-settled:{actor}:{}", outcome.ref_id),
                    "verifier.settled",
                    &actor,
                    "Verifier turn settled",
                    receipt.clone(),
                )?;
                if event.kind != "verifier.settled" || event.actor != actor || event.data != receipt
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "verifier execution settlement conflict",
                    ));
                }
            }
            self.append_event_if_absent(work, &id, kind, &actor, &summary, data)?
                .0
        };
        let original: ParticipantSettlement = serde_json::from_value(event.data.clone())?;
        original.validate(&work.participants[index], &event)?;
        if work.participants[index].is_terminal()
            && ParticipantSettlement::from_participant(&work.participants[index]) != original
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "terminal participant projection conflict",
            ));
        }
        original.project(&mut work.participants[index], event.timestamp_unix);
        work.last_seq = work.last_seq.max(event.seq);
        work.updated_at_unix = work.updated_at_unix.max(event.timestamp_unix);
        self.save_work(work)
    }

    pub fn scoped_review_subject(&self, work: &WorkRecord, scope: &ReviewScope) -> String {
        let mut available = !scope.participants.windows(2).any(|ids| ids[0] >= ids[1]);
        let participants: Vec<_> = scope
            .participants
            .iter()
            .map(|id| {
                let found = work
                    .participants
                    .iter()
                    .find(|p| p.participant_id == *id && p.role == "worker" && p.is_terminal());
                available &= found.is_some();
                found.map(|p| {
                    let shell_evidence = if p.backend == "shell" {
                        let evidence =
                            crate::shell_job::ShellJob::new(self, &work.work_id, &p.ref_id)
                                .and_then(|job| job.review_evidence(&p.state))
                                .ok();
                        available &= evidence.is_some();
                        evidence
                    } else {
                        None
                    };
                    serde_json::json!([
                        p.participant_id,
                        p.backend,
                        p.ref_id,
                        p.dispatch_id,
                        p.turn_id,
                        p.state,
                        p.result_summary,
                        p.changed_paths,
                        shell_evidence
                    ])
                })
            })
            .collect();
        let fingerprint = crate::workspace::verification_fingerprint(&scope.workspace)
            .ok()
            .flatten();
        available &= fingerprint.is_some();
        let subject = serde_json::json!([
            "scoped_review",
            work.work_id,
            work.goal,
            work.completion_criteria,
            scope,
            participants,
            fingerprint
        ]);
        let hash = mcp_kit::sha256_hex(subject.to_string().as_bytes());
        if available {
            hash
        } else {
            format!("unavailable:{hash}")
        }
    }

    pub fn review_subject(&self, work: &WorkRecord, verification: &Verification) -> String {
        match verification.scope.as_ref() {
            Some(scope) => self.scoped_review_subject(work, scope),
            None => work.verification_subject(),
        }
    }

    pub fn list_work_ids(&self) -> io::Result<Vec<String>> {
        let mut ids = Vec::new();
        let jobs = self.jobs_dir();
        require_private_directory(&jobs)?;
        for entry in fs::read_dir(&jobs)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !is_safe_work_id(&name) {
                continue;
            }
            // Do not interpret a linked/non-private Work directory as
            // absence. The only skipped Work entry is a private directory
            // whose snapshot genuinely does not exist yet.
            let dir = entry.path();
            require_private_directory(&dir)?;
            let snapshot = dir.join("work.json");
            match fs::symlink_metadata(&snapshot) {
                Ok(meta) if meta.is_file() => ids.push(name),
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("nonregular Work snapshot {}", snapshot.display()),
                    ))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        ids.sort();
        Ok(ids)
    }

    pub fn list_works(&self) -> io::Result<Vec<WorkRecord>> {
        Ok(self
            .list_works_with_schema()?
            .into_iter()
            .map(|(_, work)| work)
            .collect())
    }

    fn list_works_with_schema(&self) -> io::Result<Vec<(String, WorkRecord)>> {
        let mut out = Vec::new();
        for id in self.list_work_ids()? {
            let rec = self.load_work_with_schema(&id).map_err(|err| {
                io::Error::new(err.kind(), format!("cannot read Work {id}: {err}"))
            })?;
            out.push(rec);
        }
        out.sort_by(|(_, a), (_, b)| {
            b.updated_at_unix
                .cmp(&a.updated_at_unix)
                .then_with(|| a.work_id.cmp(&b.work_id))
        });
        Ok(out)
    }

    pub fn write_checkpoint(&self, work_id: &str, markdown: &str) -> io::Result<()> {
        let dir = self.work_dir(work_id)?;
        ensure_private_dir(&dir)?;
        let mut end = markdown.len().min(MAX_CHECKPOINT_BYTES);
        while !markdown.is_char_boundary(end) {
            end -= 1;
        }
        let bounded = &markdown[..end];
        write_atomic_private(&dir.join("checkpoint.md"), bounded.as_bytes())
    }

    pub fn read_checkpoint(&self, work_id: &str) -> io::Result<Option<String>> {
        let dir = self.work_dir(work_id)?;
        let path = dir.join("checkpoint.md");
        match read_private_file(&path, MAX_CHECKPOINT_BYTES as u64 + 1024) {
            Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Append an immutable `InboxEvent` deduplicated by `event_id`.
    /// Must be called while holding `lock_work(&work.work_id)`.
    pub fn append_event_if_absent(
        &self,
        work: &mut WorkRecord,
        event_id: &str,
        kind: &str,
        actor: &str,
        summary: &str,
        data: Value,
    ) -> io::Result<(InboxEvent, bool)> {
        let dir = self.work_dir(&work.work_id)?;
        ensure_private_dir(&dir)?;
        let path = dir.join("events.jsonl");

        let mut max_seq = work.last_seq;
        let mut already_present = None;
        if path.exists() {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)?;
            let mut reader = BufReader::new(&file);
            let mut offset = 0;
            let mut previous_seq = 0;
            let mut line = Vec::new();
            loop {
                line.clear();
                let read = reader.read_until(b'\n', &mut line)?;
                if read == 0 {
                    break;
                }
                if line.last() != Some(&b'\n') {
                    // A previous writer can die during the final append. Every
                    // committed row includes its newline, so discard that tail.
                    file.set_len(offset)?;
                    file.sync_all()?;
                    break;
                }
                offset += read as u64;
                let ev = serde_json::from_slice::<InboxEvent>(&line).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("corrupt complete ledger event at byte {offset}: {e}"),
                    )
                })?;
                if ev.seq <= previous_seq {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "ledger event sequence is not strictly increasing",
                    ));
                }
                previous_seq = ev.seq;
                max_seq = max_seq.max(ev.seq);
                if ev.event_id == event_id {
                    already_present = Some(ev);
                }
            }
        }
        if let Some(event) = already_present {
            work.last_seq = max_seq;
            return Ok((event, false));
        }

        let next_seq = max_seq + 1;
        let event = InboxEvent {
            seq: next_seq,
            event_id: event_id.to_owned(),
            kind: kind.to_owned(),
            timestamp_unix: now_unix(),
            actor: actor.to_owned(),
            summary: truncate_chars(summary, 2000),
            data,
        };
        let mut line = serde_json::to_string(&event)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        file.write_all(line.as_bytes())?;
        file.sync_all()?;
        sync_dir(&dir)?;

        work.last_seq = next_seq;
        work.updated_at_unix = event.timestamp_unix;
        Ok((event, true))
    }

    /// Normal dispatch, delayed receipt recovery, automatic review, and
    /// rollover all project the same durable registration. The binding is
    /// saved first; the original title intent survives an interrupted append.
    /// This method never calls a model or renames a session.
    pub fn project_session_registrations(&self, work: &mut WorkRecord) -> io::Result<()> {
        let mut entries = Vec::new();
        if let Some(lead) = work.lead.as_ref().filter(|l| !l.ref_id.is_empty()) {
            if let Some(title) = &lead.registration_title {
                entries.push((
                    None,
                    SessionRegistration {
                        participant_id: format!("L{}", lead.generation),
                        session_origin: None,
                        role: "lead".to_owned(),
                        backend: lead.kind.clone(),
                        ref_id: lead.ref_id.clone(),
                        session_title: title.clone(),
                        profile: lead.profile.clone(),
                        codex_binding: lead.codex_binding.clone(),
                        dispatch_id: lead.dispatch_id.clone(),
                        account_id: work.account_id.clone(),
                        account_user_id: work.account_user_id.clone(),
                        project_id: work.project_id.clone(),
                    },
                ));
            }
        }
        for (idx, p) in work.participants.iter().enumerate() {
            // A reference assigned by the exact owner proves the session,
            // not a successful model selection or completed execution.
            // Keep dispatching attempts unprojected until identity is settled.
            if let Some(title) = p.registration_title.as_ref().filter(|_| {
                !p.ref_id.is_empty()
                    && matches!(
                        p.state.as_str(),
                        "running" | "completed" | "failed" | "cancelled"
                    )
            }) {
                entries.push((
                    Some(idx),
                    SessionRegistration {
                        participant_id: p.participant_id.clone(),
                        session_origin: p.session_origin.clone(),
                        role: p.role.clone(),
                        backend: p.backend.clone(),
                        ref_id: p.ref_id.clone(),
                        session_title: title.clone(),
                        profile: p.profile.clone(),
                        codex_binding: p.codex_binding.clone(),
                        dispatch_id: p.dispatch_id.clone(),
                        account_id: work.account_id.clone(),
                        account_user_id: work.account_user_id.clone(),
                        project_id: work.project_id.clone(),
                    },
                ));
            }
        }
        if entries.is_empty() {
            return Ok(());
        }
        let mut required = BTreeSet::new();
        for (_, registration) in &entries {
            let owner = registration
                .session_origin
                .as_deref()
                .unwrap_or(&registration.participant_id);
            if let Some(claim) =
                SessionClaim::new(&registration.backend, &registration.ref_id, owner)
            {
                required.insert(claim);
            } else if work.session_claimed(
                &registration.backend,
                &registration.ref_id,
                &registration.participant_id,
                registration.session_origin.as_deref(),
            ) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "session binding conflict",
                ));
            }
        }
        self.save_with_claims(work, &required)?;
        for (idx, registration) in entries {
            let id = registration.event_id();
            let kind = registration.event_kind();
            let data = serde_json::to_value(&registration)?;
            self.read_committed_event(work, &id)?;
            let (event, _) = self.append_event_if_absent(
                work,
                &id,
                &kind,
                &registration.participant_id,
                &format!(
                    "{} ({}:{})",
                    registration.session_title, registration.backend, registration.ref_id
                ),
                data.clone(),
            )?;
            let legacy = event.data.get("session_title").is_none()
                && event.data["participant_id"] == registration.participant_id
                && event.data["backend"] == registration.backend
                && event.data["ref_id"] == registration.ref_id;
            if event.kind != kind
                || event.actor != registration.participant_id
                || (event.data != data && !legacy)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "session registration projection conflict",
                ));
            }
            // A historical registration lacking this contract is not
            // authority to rename that already-existing session.
            if !legacy
                && registration.session_origin.is_none()
                && registration.backend != "shell"
                && !work
                    .pending_session_titles
                    .iter()
                    .any(|p| p.registration_id == id)
            {
                work.pending_session_titles.push(PendingSessionTitle {
                    registration_id: id,
                    next_attempt_unix: 0,
                    last_error: None,
                });
            }
            if let Some(idx) = idx {
                work.participants[idx].registration_title = None;
            } else {
                work.lead
                    .as_mut()
                    .expect("registered Lead")
                    .registration_title = None;
            }
        }
        // Registration never expands a replacement's frozen replay prefix.
        self.save_work(work)
    }

    /// One reader for canonical title authority and both disposition types.
    /// A supersession is not proof that the new title was actually applied.
    pub(crate) fn pending_title_registration(
        &self,
        work: &WorkRecord,
        pending: &PendingSessionTitle,
    ) -> io::Result<(InboxEvent, SessionRegistration)> {
        let conflict = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "session_registration_event_conflict",
            )
        };
        let event = self
            .read_committed_event(work, &pending.registration_id)?
            .ok_or_else(conflict)?;
        let registration: SessionRegistration =
            serde_json::from_value(event.data.clone()).map_err(|_| conflict())?;
        if event.seq > work.last_seq
            || event.event_id != registration.event_id()
            || event.kind != registration.event_kind()
            || event.actor != registration.participant_id
            || registration.session_origin.is_some()
            || !matches!(registration.backend.as_str(), "chatgpt" | "codex")
            || registration.ref_id.is_empty()
            || registration.session_title.is_empty()
        {
            return Err(conflict());
        }
        Ok((event, registration))
    }

    pub(crate) fn recover_title_disposition(
        &self,
        work: &mut WorkRecord,
        original: &InboxEvent,
        registration: &SessionRegistration,
    ) -> io::Result<bool> {
        let verified = registration.verified_event_id();
        let superseded = registration.superseded_event_id();
        let events = self
            .read_committed_events(work, |e| e.event_id == verified || e.event_id == superseded)?;
        let conflict = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "session_title_disposition_conflict",
            )
        };
        if events.len() > 1 {
            return Err(conflict());
        }
        let Some(event) = events.first() else {
            return Ok(false);
        };
        if event.seq <= original.seq {
            return Err(conflict());
        }
        let evidence =
            serde_json::json!({"registration_id":original.event_id,"registration":registration});
        if event.event_id == verified {
            if event.kind != "session.title_verified"
                || event.actor != registration.participant_id
                || event.data != evidence
            {
                return Err(conflict());
            }
        } else {
            let request = event.data["request_id"]
                .as_str()
                .filter(|s| {
                    s.len() == 64
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                })
                .ok_or_else(conflict)?;
            let title = event.data["requested_title"]
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && *s == s.trim()
                        && s.len() <= 180
                        && !s.chars().any(char::is_control)
                })
                .ok_or_else(conflict)?;
            if event.kind != "session.title_superseded"
                || event.actor != "runtime"
                || event.data
                    != serde_json::json!({"registration_id":original.event_id,"registration":registration,"request_id":request,"requested_title":title})
            {
                return Err(conflict());
            }
        }
        // Re-establish durability of a complete suffix which might have
        // survived an interrupted append before its directory fsync.
        let dir = self.work_dir(&work.work_id)?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join("events.jsonl"))?;
        if !file.metadata()?.is_file() {
            return Err(conflict());
        }
        file.sync_all()?;
        sync_dir(&dir)?;
        work.last_seq = work.last_seq.max(event.seq);
        Ok(true)
    }

    /// Project exact terminal evidence while holding the original Work
    /// lock and reference lease. The receipt remains durable until both
    /// the immutable event and the pending cursor are committed. A
    /// standalone observer cannot consume an automatic registration.
    pub(crate) fn project_metadata_terminal(
        &self,
        lease: &MetadataLease,
        attempt: &MetadataAttempt,
        work: Option<&mut WorkRecord>,
    ) -> io::Result<()> {
        let conflict = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "session_metadata_registration_conflict",
            )
        };
        let terminal = attempt.terminal.as_ref().ok_or_else(conflict)?;
        if lease.pending()?.as_ref() != Some(attempt) {
            return Err(conflict());
        }
        if let Some(origin) = &attempt.registration {
            let work = work
                .filter(|w| w.work_id == origin.work_id)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "session_metadata_registration_owner_required",
                    )
                })?;
            let pending = PendingSessionTitle {
                registration_id: origin.registration_id.clone(),
                next_attempt_unix: 0,
                last_error: None,
            };
            let (original, registration) = self.pending_title_registration(work, &pending)?;
            if !attempt.matches_registration(work, &registration)
                || work
                    .session_owner(&registration.backend, &registration.ref_id)?
                    .as_deref()
                    != Some(&registration.participant_id)
            {
                return Err(conflict());
            }
            // Historical disposition is immutable, including a valid event
            // left by a crash before its snapshot projection.
            let disposed = self.recover_title_disposition(work, &original, &registration)?;
            let index = work
                .pending_session_titles
                .iter()
                .position(|p| p.registration_id == origin.registration_id);
            if !disposed && index.is_none() {
                return Err(conflict());
            }
            if !disposed {
                match &terminal.outcome {
                    Ok(()) => {
                        let evidence = serde_json::json!({"registration_id":original.event_id,"registration":registration});
                        let (verified, _) = self.append_event_if_absent(
                            work,
                            &registration.verified_event_id(),
                            "session.title_verified",
                            &registration.participant_id,
                            &registration.session_title,
                            evidence.clone(),
                        )?;
                        if verified.kind != "session.title_verified"
                            || verified.actor != registration.participant_id
                            || verified.data != evidence
                            || verified.seq <= original.seq
                        {
                            return Err(conflict());
                        }
                    }
                    Err(error) => {
                        let entry =
                            &mut work.pending_session_titles[index.expect("pending registration")];
                        entry.next_attempt_unix = terminal.retry_at.ok_or_else(conflict)?;
                        entry.last_error = Some(error.clone());
                    }
                }
            }
            if disposed || terminal.outcome.is_ok() {
                work.pending_session_titles
                    .retain(|p| p.registration_id != origin.registration_id);
            }
            self.save_work(work)?;
        }
        lease.release_terminal(attempt)
    }

    /// An explicit rename replaces the pending automatic desire before any
    /// remote title write. The immutable event survives a crash before the
    /// outbox removal. The existing request journal owns the one-shot manual
    /// result; a lost reply is not permission to reassert the old title.
    pub(crate) fn supersede_session_title(
        &self,
        work: &mut WorkRecord,
        backend: &str,
        reference: &str,
        owner: &str,
        call_id: &str,
        title: &str,
    ) -> io::Result<()> {
        let mut index = 0;
        while index < work.pending_session_titles.len() {
            let pending = work.pending_session_titles[index].clone();
            let (original, registration) = self.pending_title_registration(work, &pending)?;
            if registration.backend != backend || registration.ref_id != reference {
                index += 1;
                continue;
            }
            if registration.participant_id != owner || !registration.ready(work) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "session_title_owner_unconfirmed",
                ));
            }
            if !self.recover_title_disposition(work, &original, &registration)? {
                // Do not let an old reader ignore a newer title disposition.
                if work.schema != SCOPED_REVIEW_SCHEMA {
                    work.schema = SCOPED_REVIEW_SCHEMA.to_owned();
                    self.save_work(work)?;
                }
                let data = serde_json::json!({"registration_id":original.event_id,"registration":registration,
                    "request_id":mcp_kit::sha256_hex(call_id.as_bytes()),"requested_title":title});
                let (event, _) = self.append_event_if_absent(
                    work,
                    &registration.superseded_event_id(),
                    "session.title_superseded",
                    "runtime",
                    "Explicit rename supersedes the pending registered title",
                    data.clone(),
                )?;
                if event.kind != "session.title_superseded"
                    || event.actor != "runtime"
                    || event.data != data
                    || event.seq <= original.seq
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "session_title_disposition_conflict",
                    ));
                }
            }
            work.pending_session_titles.remove(index);
            self.save_work(work)?;
        }
        Ok(())
    }

    /// Read an immutable receipt by identity, including a valid suffix
    /// left by a crash after event fsync and before work.json projection.
    /// Malformed, duplicate or noncontiguous evidence authorizes no write.
    pub fn read_committed_event(
        &self,
        work: &WorkRecord,
        id: &str,
    ) -> io::Result<Option<InboxEvent>> {
        Ok(self
            .read_committed_events(work, |event| event.event_id == id)?
            .pop())
    }

    pub(crate) fn read_committed_events(
        &self,
        work: &WorkRecord,
        mut select: impl FnMut(&InboxEvent) -> bool,
    ) -> io::Result<Vec<InboxEvent>> {
        let mut found = Vec::new();
        let mut ids = std::collections::HashSet::new();
        let mut seq = 0;
        let mut conflict = false;
        self.visit_events_impl(&work.work_id, 0, true, |event| {
            if event.seq != seq + 1 {
                conflict = true;
                return false;
            }
            seq = event.seq;
            if select(&event) {
                if !ids.insert(event.event_id.clone()) {
                    conflict = true;
                    return false;
                }
                found.push(event);
            }
            true
        })?;
        if conflict || seq < work.last_seq {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "committed event prefix unconfirmed",
            ));
        }
        Ok(found)
    }

    pub fn read_events(
        &self,
        work_id: &str,
        after_seq: u64,
        limit: usize,
    ) -> io::Result<Vec<InboxEvent>> {
        let mut events = std::collections::VecDeque::new();
        self.visit_events(work_id, after_seq, |event| {
            if limit != 0 {
                if events.len() == limit {
                    events.pop_front();
                }
                events.push_back(event);
            }
            true
        })?;
        Ok(events.into())
    }

    /// A legacy plan event has no challenge. Recover only a unique covered
    /// settlement whose recorded verdict and identity match the plan event.
    /// Terminal recovery must also be the unsuperseded terminal round.
    pub fn legacy_verification_disposition(&self, work: &WorkRecord) -> io::Result<Option<String>> {
        let terminal = work.state == "failed_verification";
        let mut settled = std::collections::HashMap::new();
        let mut disposition = None;
        let mut plan_seen = false;
        let mut covered_seq = 0;
        self.visit_events(&work.work_id, 0, |event| {
            if terminal && event.seq != covered_seq + 1 {
                disposition = None;
                return false;
            }
            if event.seq > work.last_seq {
                // An uncommitted Inbox suffix cannot prove the terminal round
                // is still current. Do not reopen an ambiguous legacy record.
                if terminal {
                    disposition = None;
                }
                return false;
            }
            covered_seq = event.seq;
            if plan_seen {
                if terminal
                    && (event.kind == "plan.finished" || event.kind.starts_with("verifier."))
                {
                    disposition = None;
                    return false;
                }
                return terminal;
            }
            if terminal && event.kind == "plan.finished" && event.event_id != "plan:finished" {
                return false;
            }
            if matches!(
                event.kind.as_str(),
                "verifier.rejected" | "verifier.inconclusive"
            ) {
                // Duplicate settlement identities are ambiguous, not evidence.
                settled
                    .entry(event.event_id.clone())
                    .and_modify(|old| *old = None)
                    .or_insert(Some(event));
            } else if event.event_id == "plan:finished" {
                plan_seen = true;
                if event.kind != "plan.finished"
                    || !event.data["verification_challenge"].is_null()
                    || (terminal && event.data["state"] != "failed_verification")
                {
                    return false;
                }
                let mut candidates = work.participants.iter().filter_map(|p| {
                    let v = p.verification.as_ref()?;
                    let (state, kind) = match v.verdict? {
                        Verdict::Fail => ("failed_verification", "verifier.rejected"),
                        Verdict::Inconclusive => ("waiting_user", "verifier.inconclusive"),
                        Verdict::Pass => return None,
                    };
                    let detail = p.result_summary.as_deref()?;
                    let settlement = settled
                        .get(&format!("settle:{}:{}", p.participant_id, p.ref_id))?
                        .as_ref()?;
                    (p.is_final_verifier()
                        && p.is_terminal()
                        && v.settled_subject.is_none()
                        && event.data["state"] == state
                        && settlement.kind == kind
                        && [
                            ("participant_id", p.participant_id.as_str()),
                            ("ref_id", p.ref_id.as_str()),
                            ("role", p.role.as_str()),
                            ("state", p.state.as_str()),
                        ]
                        .into_iter()
                        .all(|(key, value)| {
                            settlement
                                .data
                                .get(key)
                                .is_none_or(|actual| actual == value)
                        })
                        && (event.summary == truncate_chars(detail, 2000)
                            || (!work.steps.is_empty()
                                && event.summary.contains(&format!(
                                    "{} {}: {}\n",
                                    p.participant_id,
                                    p.slug,
                                    truncate_chars(detail, 180)
                                )))))
                    .then_some((p, v))
                });
                if let Some((p, v)) = candidates.next() {
                    if candidates.next().is_none()
                        && (!terminal
                            || (work.participants.iter().all(Participant::is_terminal)
                                && work
                                    .latest_final_verifiers()
                                    .any(|latest| latest.participant_id == p.participant_id)))
                    {
                        disposition = Some(v.challenge.clone());
                    }
                }
                return terminal;
            }
            true
        })?;
        Ok(if terminal && covered_seq != work.last_seq {
            None
        } else {
            disposition
        })
    }

    pub fn read_first_events(
        &self,
        work_id: &str,
        after_seq: u64,
        limit: usize,
    ) -> io::Result<Vec<InboxEvent>> {
        let mut events = Vec::new();
        if limit != 0 {
            self.visit_events(work_id, after_seq, |event| {
                events.push(event);
                events.len() < limit
            })?;
        }
        Ok(events)
    }

    /// Execution admission consumes a committed, contiguous prefix. General
    /// Inbox inspection remains able to display readable records around
    /// corruption; no effect may acknowledge a missing required sequence.
    pub fn read_contiguous_prefix(
        &self,
        work_id: &str,
        after_seq: u64,
        through_seq: u64,
        limit: usize,
    ) -> io::Result<Vec<InboxEvent>> {
        if through_seq < after_seq {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Inbox cursor exceeds committed prefix",
            ));
        }
        let required = through_seq.saturating_sub(after_seq).min(limit as u64) as usize;
        let mut events = Vec::new();
        if required != 0 {
            self.visit_events_impl(work_id, after_seq, true, |event| {
                events.push(event);
                events.len() < required
            })?;
        }
        if events.len() != required
            || events
                .iter()
                .enumerate()
                .any(|(i, event)| event.seq != after_seq.saturating_add(i as u64 + 1))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Inbox contiguous prefix unconfirmed",
            ));
        }
        Ok(events)
    }

    pub fn has_user_event_after(&self, work_id: &str, after_seq: u64) -> io::Result<bool> {
        let mut found = false;
        self.visit_events(work_id, after_seq, |event| {
            found = matches!(event.kind.as_str(), "user.message" | "user.scope_updated");
            !found
        })?;
        Ok(found)
    }

    pub fn delivery_recorded(&self, work_id: &str, delivery_id: &str) -> io::Result<bool> {
        let id = format!("delivered:{delivery_id}");
        let mut found = false;
        self.visit_events(work_id, 0, |event| {
            found = event.event_id == id;
            !found
        })?;
        Ok(found)
    }

    fn visit_events(
        &self,
        work_id: &str,
        after_seq: u64,
        visit: impl FnMut(InboxEvent) -> bool,
    ) -> io::Result<()> {
        self.visit_events_impl(work_id, after_seq, false, visit)
    }

    fn visit_events_impl(
        &self,
        work_id: &str,
        after_seq: u64,
        strict: bool,
        mut visit: impl FnMut(InboxEvent) -> bool,
    ) -> io::Result<()> {
        let path = self.work_dir(work_id)?.join("events.jsonl");
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Inbox is not a regular file",
            ));
        }
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            if reader.read_until(b'\n', &mut line)? == 0 || line.last() != Some(&b'\n') {
                break;
            }
            match serde_json::from_slice::<InboxEvent>(&line) {
                Ok(event) => {
                    if event.seq > after_seq && !visit(event) {
                        break;
                    }
                }
                Err(error) if strict => {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, error))
                }
                Err(_) => (),
            }
        }
        Ok(())
    }
}

pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        if !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    let directory = open_owned_directory(path)?;
    if directory.metadata()?.mode() & 0o777 != 0o700 {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn require_private_directory(path: &Path) -> io::Result<()> {
    let directory = open_owned_directory(path)?;
    if directory.metadata()?.mode() & 0o777 != 0o700 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("unsafe directory {}", path.display()),
        ));
    }
    Ok(())
}

fn open_owned_directory(path: &Path) -> io::Result<File> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)?;
    if directory.metadata()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("unsafe directory {}", path.display()),
        ));
    }
    Ok(directory)
}

pub(crate) fn read_private_file(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let euid = unsafe { libc::geteuid() };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != euid || meta.mode() & 0o077 != 0 || meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("unsafe or oversized file {}", path.display()),
        ));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private file grew beyond its limit",
        ));
    }
    Ok(buf)
}

pub(crate) fn write_atomic_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing filename"))?;
    let serial = TMP_SERIAL.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.tmp.{}.{serial}", std::process::id()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    sync_dir(parent)
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    let d = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)?;
    d.sync_all()
}
