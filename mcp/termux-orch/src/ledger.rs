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
use std::collections::BTreeMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const WORK_SCHEMA: &str = "termux-orch-work-v1";
pub const ROUND_SCHEMA: &str = "termux-orch-work-round-v1";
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
    #[serde(default)]
    pub history: Vec<FrontHistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadHistoryEntry {
    pub generation: u32,
    pub kind: String,
    pub ref_id: String,
    pub started_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadBinding {
    /// `"chatgpt"` or `"codex"`
    pub kind: String,
    pub ref_id: String,
    pub profile: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub generation: u32,
    #[serde(default)]
    pub history: Vec<LeadHistoryEntry>,
    #[serde(default)]
    pub rollover_internal_turns: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dispatch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Pass,
    Fail,
    Inconclusive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Verification {
    pub subject: String,
    pub challenge: String,
    pub verdict: Option<Verdict>,
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_issues: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Participant {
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
    /// `"dispatching"`, `"running"`, `"completed"`, `"failed"`, `"cancelled"`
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
    pub fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "completed" | "failed" | "cancelled")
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
    /// Runtime-derived, already satisfied terminal fact. Its lane records
    /// provenance, not a dependency on the replaceable current LeadRound.
    /// Persist/consume it with the ordinary Wait-Set, including rollover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_round: Option<String>,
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

/// One current execution, not another conversation binding or a second
/// scheduler. The accepted/terminal receipt is saved before projection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadRound {
    pub lane_id: String,
    pub generation: u32,
    pub backend: String,
    pub ref_id: String,
    pub profile: Option<String>,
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

    pub fn rejected(&mut self, reason: &str) {
        self.disposition = Some(RoundDisposition::RejectedBeforeDispatch);
        self.error = Some(truncate_chars(reason, 240));
    }

    /// Called only after the owner confirmed a synchronous no-effect receipt.
    pub fn rejected_receipt(&mut self, receipt: &Value, fallback: &str) {
        self.rejected(receipt["error"].as_str().unwrap_or(fallback));
        if crate::owners::is_rate_limited(receipt) {
            let delay = crate::owners::parse_retry_after_secs(receipt).unwrap_or(
                if receipt["error"] == "local_rate_limit" {
                    2
                } else {
                    crate::owners::DEFAULT_429_COOLDOWN_SECS
                },
            );
            self.retry_not_before_unix = Some(now_unix().saturating_add(delay));
        }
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
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadRollover {
    pub lane_id: String,
    pub reason: String,
    #[serde(default)]
    pub dispatched: bool,
    pub chat_id: Option<String>,
    #[serde(default)]
    pub next_probe_at_unix: u64,
    #[serde(default)]
    pub size_rejection: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadReplay {
    pub through_seq: u64,
    pub dispatched_until: Option<u64>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkRecord {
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
    pub account_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_cwd: Option<PathBuf>,
    pub wait_set: Option<WaitSet>,
    #[serde(default)]
    pub pending_deliveries: Vec<PendingDelivery>,
    pub consumed_seq: u64,
    pub last_seq: u64,
    pub budget: WorkBudget,
    pub created_at_unix: u64,
    pub updated_at_unix: u64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl WorkRecord {
    fn check_schema(&self) -> io::Result<()> {
        if self.schema == ROUND_SCHEMA || (self.schema == WORK_SCHEMA && self.lead_round.is_none())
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
            "completed" | "failed" | "failed_verification" | "cancelled"
        )
    }

    pub fn can_start(&self) -> bool {
        !self.is_terminal() && self.state != "cancelling"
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
            let mut round = LeadRound::new(lane, lead, LeadRoundPurpose::Launch);
            round.turn_id = lead.turn_id.clone();
            add(round)?;
        }
        if let Some(intent) = self.lead_rollover.as_ref().filter(|r| r.dispatched) {
            let mut next = self
                .lead
                .clone()
                .ok_or("legacy_lead_effect_identity_unconfirmed")?;
            next.generation = next
                .generation
                .checked_add(1)
                .ok_or("lead_generation_exhausted")?;
            next.kind = "chatgpt".to_owned();
            next.profile = None;
            next.ref_id = intent.chat_id.clone().unwrap_or_default();
            let mut round =
                LeadRound::new(intent.lane_id.clone(), &next, LeadRoundPurpose::Bootstrap);
            round.next_probe_at_unix = intent.next_probe_at_unix;
            add(round)?;
        }
        if let Some(replay) = self
            .lead_replay
            .as_ref()
            .filter(|r| r.dispatched_until.is_some())
        {
            let lead = self
                .lead
                .as_ref()
                .ok_or("legacy_lead_effect_identity_unconfirmed")?;
            let through = replay.dispatched_until.expect("dispatched replay");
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

    pub fn lead_effect_available(&self) -> bool {
        self.retained_lead_effect()
            .is_ok_and(|effect| effect.is_none())
            && self.lead_round.as_ref().is_none_or(|r| {
                r.ready_to_replace() && r.retry_not_before_unix.is_none_or(|at| now_unix() >= at)
            })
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
                && dispatch.profile==round.profile))
    }

    pub fn begin_lead_round(&mut self, round: LeadRound) -> Result<(), String> {
        if !self.lead_effect_available() {
            return Err("lead_round_unresolved".to_owned());
        }
        self.schema = ROUND_SCHEMA.to_owned();
        self.lead_round = Some(round);
        Ok(())
    }

    pub fn derive_lead_continuation(&mut self, now: u64) -> bool {
        let Some(round) = self.lead_round.as_ref().filter(|r| r.ready_to_replace()) else {
            return false;
        };
        if !self.can_wake_lead()
            || !round.purpose.substantive()
            || round.disposition == Some(RoundDisposition::RejectedBeforeDispatch)
            || !self.lead.as_ref().is_some_and(|l| round.owns_lead(l))
            || !self.steps.is_empty()
            || self.lead_rollover.is_some()
            || self.lead_replay.is_some()
            || self.wait_set.as_ref().is_some_and(|w| w.armed)
            || self.pending_deliveries.iter().any(|d| d.target == "lead")
            || (self.verification_policy == VerificationPolicy::IndependentReview
                && self.review_cwd.is_some()
                && !self
                    .participants
                    .iter()
                    .any(|p| p.role == "verifier" && p.backend != "shell"))
        {
            return false;
        }
        let all_of: Vec<_> = self
            .participants
            .iter()
            .filter(|p| !p.is_terminal())
            .map(|p| p.participant_id.clone())
            .collect();
        self.wait_set = Some(WaitSet {
            wait_id: format!("round:{}", round.lane_id),
            wake_target: "lead".to_owned(),
            settled_round: all_of.is_empty().then(|| round.lane_id.clone()),
            all_of,
            any_of: vec![],
            on_user_event: false,
            deadline_unix: None,
            armed: true,
            created_at_unix: now,
            then_verify_shell: None,
            continuation_id: None,
            extra: Default::default(),
        });
        self.state = "waiting".to_owned();
        true
    }

    pub fn bind_lead(&mut self, mut lead: LeadBinding) {
        let mut history = self
            .lead
            .take()
            .map(|prev| prev.history)
            .unwrap_or_default();
        history.push(LeadHistoryEntry {
            generation: lead.generation,
            kind: lead.kind.clone(),
            ref_id: lead.ref_id.clone(),
            started_at_unix: now_unix(),
        });
        lead.history = history;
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
            for root in roots {
                match crate::workspace::verification_fingerprint(root) {
                    Ok(Some(hash)) => snapshots.push((root, hash)),
                    Ok(None) => (),
                    // Unreadable evidence must never match a previous review.
                    Err(_) => return generate_id("unreadable-evidence"),
                }
            }
            if !snapshots.is_empty() {
                subject
                    .as_array_mut()
                    .expect("verification subject is an array")
                    .push(serde_json::json!(snapshots));
            }
        }
        mcp_kit::sha256_hex(subject.to_string().as_bytes())
    }

    pub fn verification_passed(&self) -> bool {
        let subject = self.verification_subject();
        let mut checked = std::collections::HashSet::new();
        let latest: Vec<_> = self
            .participants
            .iter()
            .rev()
            .filter(|p| p.role == "verifier" && checked.insert(&p.slug))
            .collect();
        let any_required = match self.verification_policy {
            VerificationPolicy::None => true,
            VerificationPolicy::Automated => latest.iter().any(|p| p.backend == "shell"),
            VerificationPolicy::IndependentReview => latest.iter().any(|p| p.backend != "shell"),
        };
        any_required
            && latest.into_iter().all(|p| {
                p.verification
                    .as_ref()
                    .is_some_and(|v| v.subject == subject && v.verdict == Some(Verdict::Pass))
            })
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
    pub fn inspect_works(state_root: PathBuf) -> io::Result<Vec<WorkRecord>> {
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
        .list_works()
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

    pub fn save_work(&self, work: &WorkRecord) -> io::Result<()> {
        work.check_schema()?;
        let dir = self.work_dir(&work.work_id)?;
        ensure_private_dir(&dir)?;
        let bytes = serde_json::to_vec_pretty(work)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_atomic_private(&dir.join("work.json"), &bytes)
    }

    pub fn load_work(&self, work_id: &str) -> io::Result<WorkRecord> {
        let dir = self.work_dir(work_id)?;
        let path = dir.join("work.json");
        let raw = read_private_file(&path, 2 * 1024 * 1024)?;
        let work: WorkRecord = serde_json::from_slice(&raw)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        work.check_schema()?;
        if work.work_id != work_id {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Work ID does not match its directory",
            ));
        }
        Ok(work)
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
        let mut out = Vec::new();
        for id in self.list_work_ids()? {
            let rec = self.load_work(&id).map_err(|err| {
                io::Error::new(err.kind(), format!("cannot read Work {id}: {err}"))
            })?;
            out.push(rec);
        }
        out.sort_by(|a, b| {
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
            if let Ok(event) = serde_json::from_slice::<InboxEvent>(&line) {
                if event.seq > after_seq && !visit(event) {
                    break;
                }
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
