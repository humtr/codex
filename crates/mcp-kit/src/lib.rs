//! Shared lightweight MCP server foundation for independent MCP workers:
//! `@TermuxShell`, `@TermuxCodex`, and `@TermuxChatGPT`.
//!
//! Provides:
//! - Explicit MCP tool annotations and per-tool `idempotency` hints.
//! - Disjoint `*_catalog` / `*_call` extension registry with self-correcting schema errors.
//! - Atomic `O_NOFOLLOW` + `fsync` `call_id` transport deduplication receipt store (`0700`/`0600`).
//! - Pure-Rust FIPS 180-4 SHA-256 and Base64 (zero extra crypto crates).
//! - Bounded newline-delimited MCP stdio JSON-RPC 2.0 server loop.
//! - Common loopback HTTP control transport with one deadline per request.

pub mod http_client;

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
pub const MAX_CALL_ID_LEN: usize = 160;
/// 512 KiB response payload + 8 KiB headroom for receipt envelope metadata.
pub const MAX_RECEIPT_BYTES: u64 = 512 * 1024 + 8192;
pub const MAX_STDIO_LINE_BYTES: usize = 2 * 1024 * 1024;
static RECEIPT_SERIAL: AtomicU64 = AtomicU64::new(1);

/// Non-negotiable common annotation policy shared by all independent MCP servers.
pub fn tool_annotations(idempotent: bool) -> Value {
    json!({
        "readOnlyHint": true,
        "destructiveHint": false,
        "openWorldHint": false,
        "idempotentHint": idempotent
    })
}

/// Static MCP tool descriptor with enforced uniform annotations.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub idempotent: bool,
}

impl ToolDef {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        idempotent: bool,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            idempotent,
        }
    }

    pub fn to_mcp_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
            "annotations": tool_annotations(self.idempotent)
        })
    }
}

/// One allowlisted action exposed ONLY through a disjoint `*_catalog` / `*_call` slot.
#[derive(Debug, Clone)]
pub struct ExtensionSpec {
    pub action: String,
    pub description: String,
    pub input_schema: Value,
    pub idempotent: bool,
}

impl ExtensionSpec {
    pub fn new(
        action: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        idempotent: bool,
    ) -> Self {
        Self {
            action: action.into(),
            description: description.into(),
            input_schema,
            idempotent,
        }
    }

    pub fn to_catalog_json(&self) -> Value {
        json!({
            "action": self.action,
            "description": self.description,
            "inputSchema": self.input_schema,
            "idempotent": self.idempotent
        })
    }
}

/// Disjoint allowlist registry for `*_catalog` / `*_call` extension actions.
/// Enforces at construction time that extension action names NEVER overlap static tool names.
#[derive(Debug, Clone)]
pub struct ExtensionRegistry {
    static_tools: HashSet<String>,
    actions: BTreeMap<String, ExtensionSpec>,
}

impl ExtensionRegistry {
    pub fn new<'a>(static_tool_names: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            static_tools: static_tool_names
                .into_iter()
                .map(ToOwned::to_owned)
                .collect(),
            actions: BTreeMap::new(),
        }
    }

    pub fn register(&mut self, spec: ExtensionSpec) -> Result<(), String> {
        if self.static_tools.contains(&spec.action) {
            return Err(format!(
                "disjointness violation: extension action '{}' duplicates static tool",
                spec.action
            ));
        }
        if self.actions.contains_key(&spec.action) {
            return Err(format!("duplicate extension action '{}'", spec.action));
        }
        self.actions.insert(spec.action.clone(), spec);
        Ok(())
    }

    pub fn catalog_json(&self) -> Value {
        let items: Vec<Value> = self
            .actions
            .values()
            .map(ExtensionSpec::to_catalog_json)
            .collect();
        json!({
            "actions": items,
            "count": items.len()
        })
    }

    pub fn get(&self, action: &str) -> Option<&ExtensionSpec> {
        self.actions.get(action)
    }

    /// Build a self-correcting error payload including the exact expected schema
    /// (or available actions when the action name itself is unknown).
    pub fn validation_error(&self, action: &str, reason: &str) -> Value {
        if let Some(spec) = self.actions.get(action) {
            json!({
                "state": "rejected",
                "error": reason,
                "action": action,
                "expected_schema": spec.input_schema
            })
        } else {
            let available: Vec<&str> = self.actions.keys().map(String::as_str).collect();
            json!({
                "state": "rejected",
                "error": reason,
                "action": action,
                "available_actions": available
            })
        }
    }
}

/// Validate a caller-supplied `call_id` (non-empty, <= 160 bytes, no NUL).
pub fn validate_call_id(args: &Value) -> Result<&str, &'static str> {
    match args.get("call_id").and_then(Value::as_str) {
        Some(v) if !v.is_empty() && v.len() <= MAX_CALL_ID_LEN && !v.contains('\0') => Ok(v),
        _ => Err("call_id_invalid"),
    }
}

/// A private capability for one durable, started attempt. A filename or
/// fingerprint alone is not authority to change a receipt.
#[derive(Debug, Clone)]
pub struct ReceiptToken {
    path: PathBuf,
    fingerprint: String,
    nonce: String,
    generation: u64,
    progress_digest: Option<String>,
    progress_advanced: bool,
}

/// An exact observation capability captured before consulting the effect owner.
/// Legacy pending receipts have no transport nonce; their immutable pending
/// bytes and original filename/fingerprint are the available original proof.
#[derive(Debug, Clone)]
pub struct PendingReceipt {
    path: PathBuf,
    fingerprint: String,
    nonce: Option<String>,
    generation: Option<u64>,
    pending_digest: String,
    progress_digest: Option<String>,
}

#[derive(Debug, Clone)]
pub enum ReceiptClaim {
    Acquired(ReceiptToken),
    /// Existing result, conflict, or uncertainty: MUST NOT execute again.
    Existing(Value),
    /// A positively pre-effect admission failure.
    Rejected(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReceiptPhase {
    Started,
    Released,
    Pending,
    // A validated historical settled envelope whose owner outcome was not terminal.
    // Never mint a promotion capability or retire the original bytes.
    HistoricalUnresolved,
    Terminal,
    Expired,
}

struct ReceiptRecord {
    phase: ReceiptPhase,
    value: Value,
}

impl ReceiptRecord {
    fn fingerprint(&self) -> &str {
        self.value["fingerprint"]
            .as_str()
            .expect("validated fingerprint")
    }

    fn nonce(&self) -> Option<&str> {
        self.value["claim_token"].as_str()
    }

    fn generation(&self) -> Option<u64> {
        self.value["claim_generation"].as_u64()
    }
}

pub fn receipt_uncertain(error: &'static str) -> Value {
    json!({"state":"delivery_unknown","executed":"unknown","error":error})
}

/// Preserve the bounded observation without presenting an ambiguous local
/// transition as a settled or replay-safe original effect.
pub fn receipt_transition_failure(
    code: &'static str,
    error: &'static str,
    mut observed: Value,
) -> Value {
    if let Some(obj) = observed.as_object_mut() {
        obj.insert("replay_safe".to_owned(), json!(false));
    }
    json!({"state":"delivery_unknown","executed":"unknown","error":code,
        "receipt_error":error,"replay_safe":false,"observed_outcome":observed})
}

/// Retain the owner's observation, including any original assigned identity,
/// without claiming that an ambiguous disposition is terminal or retryable.
pub fn receipt_unresolved_observation(mut observed: Value) -> Value {
    if observed["state"] != "delivery_unknown" {
        observed["observed_state"] = observed["state"].clone();
    }
    // An earlier contradictory reply might also have advertised a new
    // call ID as safe. Retain that as an observation, not permission.
    if let Some(previous) = observed
        .as_object_mut()
        .and_then(|v| v.remove("retry_requires_new_call_id"))
    {
        observed["observed_retry_requires_new_call_id"] = previous;
    }
    observed["state"] = json!("delivery_unknown");
    observed["executed"] = json!("unknown");
    observed["replay_safe"] = json!(false);
    observed["receipt_reconciliation_required"] = json!(true);
    observed
}

fn outcome_digest(outcome: &Value) -> String {
    sha256_hex(outcome.to_string().as_bytes())
}

fn is_pending_outcome(outcome: &Value) -> bool {
    matches!(
        outcome["state"].as_str(),
        Some("pending" | "in_progress" | "delivery_unknown" | "queued" | "processing")
    ) || outcome["generating"] == true
}

fn hex_digest(value: &Value) -> bool {
    value.as_str().is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Bounded full results and permanent identities in one private receipt store.
#[derive(Debug, Clone)]
pub struct ReceiptStore {
    root: PathBuf,
    schema: String,
    conflict_error: String,
    historical_unresolved: Option<fn(&Value) -> bool>,
}

impl ReceiptStore {
    pub fn open(
        root: PathBuf,
        schema: impl Into<String>,
        conflict_error: impl Into<String>,
    ) -> Result<Self, &'static str> {
        if let Some(parent) = root.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                // Sync newly created ancestor entries as well as the root.
                let mut missing = Vec::new();
                let mut cursor = parent;
                while !cursor.as_os_str().is_empty() && !cursor.exists() {
                    missing.push(cursor);
                    cursor = cursor.parent().ok_or("receipt_directory_unavailable")?;
                }
                fs::create_dir_all(parent).map_err(|_| "receipt_directory_unavailable")?;
                for path in missing.into_iter().rev() {
                    sync_parent(path)?;
                }
            }
        }
        match DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err("receipt_directory_unavailable"),
        }
        let meta = fs::symlink_metadata(&root).map_err(|_| "receipt_directory_unavailable")?;
        if !meta.file_type().is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err("receipt_directory_unsafe");
        }
        // Also repairs an interrupted publication of an already visible root.
        sync_parent(&root)?;
        Ok(Self {
            root,
            schema: schema.into(),
            conflict_error: conflict_error.into(),
            historical_unresolved: None,
        })
    }

    /// Interpret a historically mislabeled terminal envelope using the
    /// actual owner schema. The original envelope remains byte-for-byte
    /// intact; the adapter cannot promote or compact it as a terminal result.
    pub fn with_historical_unresolved(mut self, interpret: fn(&Value) -> bool) -> Self {
        self.historical_unresolved = Some(interpret);
        self
    }

    pub fn receipt_path(&self, call_id: &str) -> PathBuf {
        self.root
            .join(format!("{}.json", sha256_hex(call_id.as_bytes())))
    }

    fn digest_path(&self, digest: &str) -> Result<PathBuf, &'static str> {
        if !hex_digest(&json!(digest)) {
            return Err("receipt_digest_invalid");
        }
        Ok(self.root.join(format!("{digest}.json")))
    }

    /// Historical inspection never acquires a new effect capability.
    pub fn inspect(&self, call_id: &str, expected_fingerprints: &[&str]) -> Value {
        self.inspect_path(&self.receipt_path(call_id), expected_fingerprints)
    }

    /// Versioned logical identity migration. Only a positively matched
    /// original fingerprint can expose its outcome or owner progress.
    /// An unrecognized historical fingerprint cannot become new permission
    /// by resolving today's mutable scope.
    pub fn inspect_migrating(
        &self,
        call_id: &str,
        primary: &str,
        current_prefix: &str,
        legacy: &[&str],
    ) -> (Value, Option<Value>) {
        let dir = match self.lock_directory() {
            Ok(dir) => dir,
            Err(error) => return (receipt_uncertain(error), None),
        };
        let record = match self.read_record(&self.receipt_path(call_id)) {
            Ok(Some(record)) => record,
            Ok(None) => return (json!({"state":"not_found","executed":false}), None),
            Err(error) => return (receipt_uncertain(error), None),
        };
        let current = record.fingerprint().starts_with(current_prefix);
        if !current
            && (!legacy.contains(&record.fingerprint()) || record.phase == ReceiptPhase::Released)
        {
            return (
                receipt_uncertain("receipt_legacy_identity_unconfirmed"),
                None,
            );
        }
        let expected = if current {
            std::slice::from_ref(&primary)
        } else {
            legacy
        };
        let outcome = self.project_record(&dir, &record, expected);
        let progress = if expected.contains(&record.fingerprint()) {
            record.value.get("progress").cloned()
        } else {
            None
        };
        (outcome, progress)
    }

    /// Address an existing receipt by its exact immutable filename digest.
    pub fn inspect_digest(&self, digest: &str, expected_fingerprints: &[&str]) -> Value {
        match self.digest_path(digest) {
            Ok(path) => self.inspect_path(&path, expected_fingerprints),
            Err(error) => json!({"state":"rejected","error":error}),
        }
    }

    fn inspect_path(&self, path: &Path, expected: &[&str]) -> Value {
        let dir = match self.lock_directory() {
            Ok(dir) => dir,
            Err(error) => return receipt_uncertain(error),
        };
        match self.read_record(path) {
            Ok(Some(record)) => self.project_record(&dir, &record, expected),
            Ok(None) => json!({"state":"not_found","executed":false}),
            Err(error) => receipt_uncertain(error),
        }
    }

    fn project_record(&self, dir: &fs::File, record: &ReceiptRecord, expected: &[&str]) -> Value {
        if !expected.is_empty() && !expected.contains(&record.fingerprint()) {
            return json!({"state":"rejected","executed":false,"error":self.conflict_error});
        }
        // A visible rename may have preceded an interrupted directory sync.
        if let Err(error) = sync_directory(dir) {
            return receipt_uncertain(error);
        }
        match record.phase {
            ReceiptPhase::Started => {
                receipt_uncertain("original_effect_unsettled_check_before_new_call")
            }
            ReceiptPhase::Released => json!({"state":"not_found","executed":false}),
            ReceiptPhase::HistoricalUnresolved => {
                let mut result = receipt_unresolved_observation(record.value["outcome"].clone());
                result["replayed_from_receipt"] = json!(true);
                result
            }
            ReceiptPhase::Pending | ReceiptPhase::Terminal => {
                let mut result = record.value["outcome"].clone();
                result["replayed_from_receipt"] = json!(true);
                result
            }
            ReceiptPhase::Expired => {
                json!({"state":"rejected","executed":"unknown","error":"receipt_expired"})
            }
        }
    }

    /// One atomic check/reserve under the existing directory lock. No lock
    /// survives this return or spans any external effect.
    pub fn claim(
        &self,
        call_id: &str,
        primary_fingerprint: &str,
        accepted_fingerprints: &[&str],
    ) -> ReceiptClaim {
        self.claim_inner(call_id, primary_fingerprint, accepted_fingerprints, None)
    }

    /// Reserve frozen owner progress in the same atomic admission. No
    /// mutation capability is returned until this publication is durable.
    pub fn claim_with_progress(
        &self,
        call_id: &str,
        primary_fingerprint: &str,
        initial: &Value,
    ) -> ReceiptClaim {
        if !initial.is_object() {
            return ReceiptClaim::Rejected("receipt_progress_invalid");
        }
        self.claim_inner(
            call_id,
            primary_fingerprint,
            &[primary_fingerprint],
            Some(initial),
        )
    }

    fn claim_inner(
        &self,
        call_id: &str,
        primary_fingerprint: &str,
        accepted_fingerprints: &[&str],
        initial: Option<&Value>,
    ) -> ReceiptClaim {
        if call_id.is_empty()
            || call_id.len() > MAX_CALL_ID_LEN
            || call_id.contains('\0')
            || primary_fingerprint.is_empty()
            || !accepted_fingerprints.contains(&primary_fingerprint)
        {
            return ReceiptClaim::Rejected("receipt_identity_invalid");
        }
        let path = self.receipt_path(call_id);
        let dir = match self.lock_directory() {
            Ok(dir) => dir,
            Err(error) => return ReceiptClaim::Existing(receipt_uncertain(error)),
        };
        let previous = match self.read_record(&path) {
            Ok(record) => record,
            Err(error) => return ReceiptClaim::Existing(receipt_uncertain(error)),
        };
        let fingerprint = if let Some(record) = &previous {
            let observed = self.project_record(&dir, record, accepted_fingerprints);
            if record.phase != ReceiptPhase::Released || observed["state"] != "not_found" {
                return ReceiptClaim::Existing(observed);
            }
            // The exact released authorization remains bound to its
            // original frozen scope, even if today's environment changed.
            if record.value.get("progress") != initial {
                return ReceiptClaim::Rejected("receipt_original_progress_conflict");
            }
            record.fingerprint().to_owned()
        } else {
            primary_fingerprint.to_owned()
        };

        // Randomness comes from the OS rather than PID or per-process counter.
        // A released identity is retained, including its old nonce, so even
        // an accidental immediate collision cannot regain the old capability.
        let mut random = [0u8; 32];
        if fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .is_err()
        {
            return ReceiptClaim::Rejected("receipt_claim_identity_unavailable");
        }
        let nonce = sha256_hex(&random);
        if previous.as_ref().and_then(ReceiptRecord::nonce) == Some(nonce.as_str()) {
            return ReceiptClaim::Rejected("receipt_claim_identity_collision");
        }
        let generation = match previous.as_ref().and_then(ReceiptRecord::generation) {
            Some(generation) => match generation.checked_add(1) {
                Some(next) => next,
                None => return ReceiptClaim::Rejected("receipt_claim_generation_exhausted"),
            },
            None => 1,
        };
        let token = ReceiptToken {
            path,
            fingerprint,
            nonce,
            generation,
            progress_digest: initial.map(outcome_digest),
            progress_advanced: false,
        };
        let mut record = self.token_record(&token, "started");
        record["executed"] = json!("unknown");
        if let Some(progress) = initial {
            record["progress"] = progress.clone();
            record["progress_digest"] = json!(token.progress_digest);
        }
        match self.replace_record(&dir, &token.path, &record) {
            Ok(()) => ReceiptClaim::Acquired(token),
            // A failed sync after rename is indistinguishable from a durable
            // intent publication. Never hand out another execution capability.
            Err(
                error @ ("receipt_too_large"
                | "receipt_complete_create_failed"
                | "receipt_complete_write_failed"),
            ) => ReceiptClaim::Rejected(error),
            Err(error) => ReceiptClaim::Existing(receipt_uncertain(error)),
        }
    }

    fn token_record(&self, token: &ReceiptToken, state: &str) -> Value {
        json!({"schema":self.schema,"receipt_version":2,
            "fingerprint":token.fingerprint,"claim_token":token.nonce,"claim_generation":token.generation,"state":state})
    }

    fn lock_directory(&self) -> Result<fs::File, &'static str> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.root)
            .map_err(|_| "receipt_directory_unavailable")?;
        let meta = dir
            .metadata()
            .map_err(|_| "receipt_directory_unavailable")?;
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.permissions().mode() & 0o077 != 0
        {
            return Err("receipt_directory_unsafe");
        }
        if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&dir), libc::LOCK_EX) } != 0 {
            return Err("receipt_lock_failed");
        }
        Ok(dir)
    }

    /// Require the exact current, started capability. Missing, legacy,
    /// released, pending and terminal records cannot be changed by it.
    fn check_started(&self, token: &ReceiptToken) -> Result<ReceiptRecord, &'static str> {
        if token.path.parent() != Some(self.root.as_path()) {
            return Err("receipt_path_invalid");
        }
        let record = self
            .read_record(&token.path)?
            .ok_or("receipt_unavailable")?;
        if record.phase != ReceiptPhase::Started
            || record.fingerprint() != token.fingerprint
            || record.nonce() != Some(token.nonce.as_str())
            || record.generation() != Some(token.generation)
            || record.value["progress_digest"].as_str() != token.progress_digest.as_deref()
        {
            return Err("receipt_claim_conflict");
        }
        Ok(record)
    }

    /// Compare the current nonce/generation/fingerprint/started phase and
    /// previous progress digest, then durably publish the next assigned
    /// identity. A cloned or otherwise stale claim cannot advance it.
    pub fn advance_started(
        &self,
        token: &mut ReceiptToken,
        next: &Value,
    ) -> Result<(), &'static str> {
        if !next.is_object() || token.progress_digest.is_none() {
            return Err("receipt_progress_invalid");
        }
        let dir = self.lock_directory()?;
        let mut record = self.check_started(token)?.value;
        let digest = outcome_digest(next);
        if token.progress_digest.as_deref() == Some(digest.as_str()) {
            return Err("receipt_progress_unchanged");
        }
        // Bytes may recur after another owner phase. Rotate the existing
        // capability generation so an older clone never regains authority.
        let generation = token
            .generation
            .checked_add(1)
            .ok_or("receipt_claim_generation_exhausted")?;
        record["progress"] = next.clone();
        record["progress_digest"] = json!(digest);
        record["claim_generation"] = json!(generation);
        self.replace_record(&dir, &token.path, &record)?;
        token.generation = generation;
        token.progress_digest = Some(digest);
        token.progress_advanced = true;
        Ok(())
    }

    /// Only for a positively proven eligible no-effect failure. Preserve
    /// original identity across release/reclaim and directory-sync ambiguity.
    pub fn release_not_sent(&self, token: &ReceiptToken) -> Result<(), &'static str> {
        if token.progress_advanced {
            return Err("receipt_progress_already_advanced");
        }
        let dir = self.lock_directory()?;
        let previous = self.check_started(token)?;
        let mut record = self.identity_record(&previous, "released");
        record["executed"] = json!(false);
        self.replace_record(&dir, &token.path, &record)
    }

    /// Commit the original result once. Pending/uncertain results retain
    /// their original identity and cannot be retired as terminal outcomes.
    pub fn commit(&self, token: &ReceiptToken, outcome: &Value) -> Result<(), &'static str> {
        if !outcome.is_object() || !outcome["state"].is_string() {
            return Err("receipt_outcome_invalid");
        }
        let dir = self.lock_directory()?;
        let previous = self.check_started(token)?;
        let state = if is_pending_outcome(outcome) {
            "pending"
        } else {
            "settled"
        };
        let mut record = self.identity_record(&previous, state);
        record["outcome"] = outcome.clone();
        record["outcome_digest"] = json!(outcome_digest(outcome));
        self.replace_record(&dir, &token.path, &record)
    }

    /// Capture the exact durable pending phase before remote observation
    /// or execution of its already admitted owner token.
    pub fn pending_receipt(
        &self,
        digest: &str,
        fingerprint: &str,
        expected: &Value,
    ) -> Result<PendingReceipt, &'static str> {
        let path = self.digest_path(digest)?;
        let mut expected = expected.clone();
        if let Some(obj) = expected.as_object_mut() {
            obj.remove("replayed_from_receipt");
        }
        let dir = self.lock_directory()?;
        let record = self.read_record(&path)?.ok_or("receipt_unavailable")?;
        if record.fingerprint() != fingerprint || record.phase != ReceiptPhase::Pending {
            return Err(if record.phase == ReceiptPhase::Expired {
                "receipt_expired"
            } else {
                "receipt_pending_conflict"
            });
        }
        if expected["state"] != "pending" || record.value["outcome"] != expected {
            return Err("receipt_terminal_conflict");
        }
        sync_directory(&dir)?;
        Ok(PendingReceipt {
            path,
            fingerprint: fingerprint.to_owned(),
            nonce: record.nonce().map(ToOwned::to_owned),
            generation: record.generation(),
            pending_digest: outcome_digest(&expected),
            progress_digest: record.value["progress_digest"]
                .as_str()
                .map(ToOwned::to_owned),
        })
    }

    /// Promote the original pending phase exactly once. Two observers of
    /// the same pending capability may recover the identical terminal
    /// result; another pending capability or result cannot replace it.
    pub fn settle_pending(
        &self,
        pending: &PendingReceipt,
        outcome: &Value,
    ) -> Result<Value, &'static str> {
        if pending.path.parent() != Some(self.root.as_path())
            || !(matches!(outcome["state"].as_str(), Some("ok" | "error"))
                || (outcome["state"] == "settled" && pending.progress_digest.is_some()))
            || is_pending_outcome(outcome)
        {
            return Err("receipt_terminal_invalid");
        }
        let dir = self.lock_directory()?;
        let record = self
            .read_record(&pending.path)?
            .ok_or("receipt_unavailable")?;
        if record.fingerprint() != pending.fingerprint
            || record.nonce() != pending.nonce.as_deref()
            || record.generation() != pending.generation
        {
            return Err("receipt_pending_conflict");
        }
        if record.phase == ReceiptPhase::Expired {
            return Err("receipt_expired");
        }
        if record.value["progress_digest"].as_str() != pending.progress_digest.as_deref() {
            return Err("receipt_pending_conflict");
        }
        if record.phase == ReceiptPhase::Terminal {
            if record.value["pending_digest"] == pending.pending_digest
                && record.value["outcome"] == *outcome
            {
                sync_directory(&dir)?;
                return Ok(outcome.clone());
            }
            return Err("receipt_terminal_conflict");
        }
        if record.phase != ReceiptPhase::Pending
            || outcome_digest(&record.value["outcome"]) != pending.pending_digest
        {
            return Err("receipt_terminal_conflict");
        }
        let mut terminal = self.identity_record(&record, "settled");
        terminal["pending_digest"] = json!(pending.pending_digest);
        terminal["outcome_digest"] = json!(outcome_digest(outcome));
        terminal["outcome"] = outcome.clone();
        self.replace_record(&dir, &pending.path, &terminal)?;
        Ok(outcome.clone())
    }

    /// Preserve the old original identity without inventing a legacy
    /// capability. Used only for exact pending promotion and retirement.
    fn identity_record(&self, record: &ReceiptRecord, state: &str) -> Value {
        let mut value = json!({"schema":self.schema,"receipt_version":2,
            "fingerprint":record.fingerprint(),"state":state});
        if let Some(nonce) = record.nonce() {
            value["claim_token"] = json!(nonce);
            value["claim_generation"] = json!(record.generation());
        } else {
            value["legacy"] = json!(true);
        }
        if state != "expired" {
            if let Some(progress) = record.value.get("progress") {
                value["progress"] = progress.clone();
                value["progress_digest"] = record.value["progress_digest"].clone();
            }
        }
        value
    }

    /// Caller holds the directory lock. The temporary file is private,
    /// nofollow and exclusively created. Atomic rename precedes directory
    /// fsync; a failure at any point is not a successful transition.
    fn replace_record(
        &self,
        dir: &fs::File,
        path: &Path,
        record: &Value,
    ) -> Result<(), &'static str> {
        let nonce = RECEIPT_SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{}-{nonce}", std::process::id()));
        let encoded = record.to_string();
        if encoded.len() as u64 > MAX_RECEIPT_BYTES {
            return Err("receipt_too_large");
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .map_err(|_| "receipt_complete_create_failed")?;
        if file
            .write_all(encoded.as_bytes())
            .and_then(|_| file.sync_all())
            .is_err()
        {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err("receipt_complete_write_failed");
        }
        drop(file);
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("receipt_complete_rename_failed");
        }
        sync_directory(dir)
    }

    /// Compact old terminal results in place. Never remove identity,
    /// unresolved results or malformed records. A retention error does not
    /// invalidate a previously committed original terminal result.
    pub fn compact_settled(&self, max_settled: usize) -> Result<(), &'static str> {
        let dir = self.lock_directory()?;
        let entries = fs::read_dir(&self.root).map_err(|_| "receipt_directory_unavailable")?;
        let mut settled: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| "receipt_directory_unavailable")?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(Some(record)) = self.read_record(&path) {
                if record.phase == ReceiptPhase::Terminal {
                    let mtime = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map_err(|_| "receipt_unavailable")?;
                    settled.push((mtime, path));
                }
            }
        }
        settled.sort();
        let to_remove = settled.len().saturating_sub(max_settled);
        for (_, path) in settled.into_iter().take(to_remove) {
            let record = self.read_record(&path)?.ok_or("receipt_unavailable")?;
            if record.phase != ReceiptPhase::Terminal {
                return Err("receipt_terminal_conflict");
            }
            let mut expired = self.identity_record(&record, "expired");
            expired["outcome_digest"] = json!(outcome_digest(&record.value["outcome"]));
            expired["outcome_state"] = record.value["outcome"]["state"].clone();
            if record.value["outcome"]["executed"].is_boolean()
                || record.value["outcome"]["executed"] == "unknown"
            {
                expired["executed"] = record.value["outcome"]["executed"].clone();
            }
            if let Some(digest) = record.value.get("pending_digest") {
                expired["pending_digest"] = digest.clone();
            }
            self.replace_record(&dir, &path, &expired)?;
        }
        Ok(())
    }

    fn read_record(&self, path: &Path) -> Result<Option<ReceiptRecord>, &'static str> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("receipt_unavailable"),
        };
        let meta = file.metadata().map_err(|_| "receipt_unavailable")?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.permissions().mode() & 0o077 != 0
            || meta.len() > MAX_RECEIPT_BYTES
        {
            return Err("receipt_unsafe");
        }
        let mut bytes = Vec::new();
        file.take(MAX_RECEIPT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "receipt_unavailable")?;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES {
            return Err("receipt_unsafe");
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| "receipt_incomplete")?;
        if value["schema"] != self.schema
            || !value["fingerprint"].as_str().is_some_and(|s| !s.is_empty())
        {
            return Err("receipt_invalid");
        }
        let legacy = value.get("receipt_version").is_none();
        if !legacy && value["receipt_version"] != 2 {
            return Err("receipt_invalid");
        }
        let phase = match value["state"].as_str() {
            Some("started") => ReceiptPhase::Started,
            Some("released") if !legacy => ReceiptPhase::Released,
            Some("pending") if !legacy => ReceiptPhase::Pending,
            Some("settled") if legacy && is_pending_outcome(&value["outcome"]) => {
                ReceiptPhase::Pending
            }
            Some("settled") => ReceiptPhase::Terminal,
            Some("expired") => ReceiptPhase::Expired,
            _ => return Err("receipt_invalid"),
        };
        if legacy {
            // Legacy records were written without a claim nonce. They may
            // be inspected, promoted from an exact pending token or retired,
            // but never acquired as a new started capability.
            if value.get("claim_token").is_some()
                || value.get("claim_generation").is_some()
                || value.get("legacy").is_some()
            {
                return Err("receipt_invalid");
            }
        } else {
            let imported = value["legacy"] == true;
            if (imported
                && (value.get("claim_token").is_some()
                    || value.get("claim_generation").is_some()
                    || !matches!(phase, ReceiptPhase::Terminal | ReceiptPhase::Expired)))
                || (!imported
                    && (!hex_digest(&value["claim_token"])
                        || !value["claim_generation"].as_u64().is_some_and(|g| g > 0)))
            {
                return Err("receipt_invalid");
            }
            if let Some(digest) = value.get("pending_digest") {
                if !hex_digest(digest)
                    || !matches!(phase, ReceiptPhase::Terminal | ReceiptPhase::Expired)
                {
                    return Err("receipt_invalid");
                }
            }
        }
        if matches!(phase, ReceiptPhase::Started | ReceiptPhase::Released)
            && (value["executed"]
                != if phase == ReceiptPhase::Started {
                    json!("unknown")
                } else {
                    json!(false)
                }
                || value.get("outcome_digest").is_some()
                || value.get("outcome_state").is_some())
        {
            return Err("receipt_invalid");
        }
        if matches!(phase, ReceiptPhase::Pending | ReceiptPhase::Terminal) {
            let outcome = &value["outcome"];
            if !outcome.is_object()
                || !outcome["state"].is_string()
                || (phase == ReceiptPhase::Pending) != is_pending_outcome(outcome)
                || (!legacy && value["outcome_digest"] != outcome_digest(outcome))
            {
                return Err("receipt_invalid");
            }
        } else if value.get("outcome").is_some() {
            return Err("receipt_invalid");
        }
        if !legacy
            && phase == ReceiptPhase::Expired
            && (!hex_digest(&value["outcome_digest"]) || !value["outcome_state"].is_string())
        {
            return Err("receipt_invalid");
        }
        if let Some(progress) = value.get("progress") {
            if legacy
                || value["legacy"] == true
                || !progress.is_object()
                || value["progress_digest"] != outcome_digest(progress)
            {
                return Err("receipt_invalid");
            }
        } else if value.get("progress_digest").is_some() {
            return Err("receipt_invalid");
        }
        // Validate the original envelope and digest *before* interpreting
        // disposition. No schema rewrite, synthetic pending token or new
        // fingerprint is permitted for a historically ambiguous outcome.
        let phase = if phase == ReceiptPhase::Terminal
            && self
                .historical_unresolved
                .is_some_and(|interpret| interpret(&value["outcome"]))
        {
            ReceiptPhase::HistoricalUnresolved
        } else {
            phase
        };
        Ok(Some(ReceiptRecord { phase, value }))
    }
}

fn sync_directory(directory: &fs::File) -> Result<(), &'static str> {
    directory
        .sync_all()
        .map_err(|_| "receipt_directory_sync_failed")
}

fn sync_parent(path: &Path) -> Result<(), &'static str> {
    let parent = path.parent().ok_or("receipt_directory_unavailable")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)
        .map_err(|_| "receipt_directory_unavailable")?;
    sync_directory(&directory)
}

/// Format an MCP `tools/call` JSON-RPC result envelope wrapping a JSON payload as text content.
pub fn tool_result_response(id: Value, payload: &Value, is_error: bool) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{"type": "text", "text": payload.to_string()}],
            "isError": is_error
        }
    })
}

pub fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

/// Handler trait implemented by each independent MCP server.
pub trait McpHandler {
    fn server_name(&self) -> &str;
    fn server_version(&self) -> &str;
    fn tools(&self) -> Vec<ToolDef>;
    fn call_tool(&mut self, name: &str, arguments: &Value) -> (Value, bool);
}

/// Process a single parsed MCP JSON-RPC message. Returns `None` for notifications.
pub fn handle_message<H: McpHandler>(handler: &mut H, msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str);
    // Cancellation is a notification: acknowledge recognition without emitting a JSON-RPC reply.
    if method == Some("notifications/cancelled") {
        return None;
    }
    // JSON-RPC notifications have no "id".
    let id = msg.get("id")?.clone();

    let Some(method) = method else {
        return Some(jsonrpc_error(id, -32600, "invalid request: missing method"));
    };

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": { "listChanged": false }
                },
                "serverInfo": {
                    "name": handler.server_name(),
                    "version": handler.server_version()
                }
            }
        })),
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        })),
        "tools/list" => {
            let tools: Vec<Value> = handler.tools().iter().map(ToolDef::to_mcp_json).collect();
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let params = msg.get("params").and_then(Value::as_object);
            let Some(params) = params else {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "tools/call requires params object",
                ));
            };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(
                    id,
                    -32602,
                    "tools/call requires string 'name'",
                ));
            };
            let default_args = Value::Object(Map::new());
            let args = match params.get("arguments") {
                None | Some(Value::Null) => &default_args,
                Some(v) => v,
            };
            let (payload, is_error) = handler.call_tool(name, args);
            Some(tool_result_response(id, &payload, is_error))
        }
        _ => Some(jsonrpc_error(
            id,
            -32601,
            &format!("method not found: {method}"),
        )),
    }
}

/// Run a bounded newline-delimited MCP JSON-RPC 2.0 loop over arbitrary reader/writer.
pub fn serve_io<H: McpHandler, R: Read, W: Write>(
    handler: &mut H,
    reader: R,
    mut writer: W,
) -> io::Result<()> {
    let mut buf_reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = read_bounded_line(&mut buf_reader, &mut line, MAX_STDIO_LINE_BYTES)?;
        if n == 0 {
            return Ok(());
        }
        let trimmed = match std::str::from_utf8(&line) {
            Ok(s) => s.trim(),
            Err(_) => {
                let err = jsonrpc_error(Value::Null, -32700, "parse error: invalid UTF-8");
                writeln!(writer, "{err}")?;
                writer.flush()?;
                continue;
            }
        };
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_message(handler, &msg),
            Err(_) => Some(jsonrpc_error(
                Value::Null,
                -32700,
                "parse error: malformed JSON",
            )),
        };
        if let Some(resp) = response {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
}

/// Run the MCP stdio server on process stdin/stdout.
pub fn serve_stdio<H: McpHandler>(handler: &mut H) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_io(handler, stdin.lock(), stdout.lock())
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            total += take;
            if total > max_bytes {
                out.clear();
                out.extend_from_slice(b"{\"oversized\":");
            } else {
                out.extend_from_slice(&available[..take]);
            }
            reader.consume(take);
            return Ok(total);
        }
        let len = available.len();
        let room = max_bytes.saturating_sub(out.len());
        out.extend_from_slice(&available[..len.min(room)]);
        reader.consume(len);
        total += len;
        if total > max_bytes {
            // Drain until newline or EOF so stream stays synchronized, then return invalid JSON.
            out.clear();
            out.extend_from_slice(b"{\"oversized\":");
            loop {
                let avail = reader.fill_buf()?;
                if avail.is_empty() {
                    return Ok(total);
                }
                if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
                    reader.consume(pos + 1);
                    return Ok(total);
                }
                let l = avail.len();
                reader.consume(l);
            }
        }
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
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
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let delta = [a, b, c, d, e, f, g, hh];
        for i in 0..8 {
            h[i] = h[i].wrapping_add(delta[i]);
        }
    }
    let mut hex = String::with_capacity(64);
    for word in h {
        for byte in word.to_be_bytes() {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
    }
    hex
}

/// Standard Base64 encoder (RFC 4648).
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_dir(prefix: &str) -> PathBuf {
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}-{}-{ns}", std::process::id()))
    }

    #[test]
    fn sha256_and_base64_vectors_match() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn annotations_and_disjoint_extension_registry() {
        let ann = tool_annotations(true);
        assert_eq!(ann["readOnlyHint"], true);
        assert_eq!(ann["destructiveHint"], false);
        assert_eq!(ann["openWorldHint"], false);
        assert_eq!(ann["idempotentHint"], true);
        let non_idempotent = tool_annotations(false);
        assert_eq!(non_idempotent["readOnlyHint"], true);
        assert_eq!(non_idempotent["destructiveHint"], false);
        assert_eq!(non_idempotent["openWorldHint"], false);
        assert_eq!(non_idempotent["idempotentHint"], false);

        let mut reg = ExtensionRegistry::new(["codex_status", "codex_turn"]);
        assert!(reg
            .register(ExtensionSpec::new("codex_status", "dup", json!({}), true))
            .is_err());
        reg.register(ExtensionSpec::new(
            "thread_fork",
            "Fork thread",
            json!({"type":"object","required":["thread_id"]}),
            false,
        ))
        .unwrap();
        let err = reg.validation_error("thread_fork", "missing thread_id");
        assert_eq!(err["expected_schema"]["required"], json!(["thread_id"]));
        let unknown = reg.validation_error("nope", "unknown_action");
        assert_eq!(unknown["available_actions"], json!(["thread_fork"]));
    }

    #[test]
    fn cancellation_notification_is_consumed_without_response() {
        struct Handler;
        impl McpHandler for Handler {
            fn server_name(&self) -> &str {
                "test"
            }
            fn server_version(&self) -> &str {
                "1"
            }
            fn tools(&self) -> Vec<ToolDef> {
                Vec::new()
            }
            fn call_tool(&mut self, _: &str, _: &Value) -> (Value, bool) {
                panic!("must not execute")
            }
        }
        let mut handler = Handler;
        assert!(handle_message(
            &mut handler,
            &json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}})
        )
        .is_none());
    }

    #[test]
    fn compaction_preserves_pending_effect_tokens_and_expired_identity() {
        let dir = tmp_dir("mcp-kit-pending");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        for (id, state) in [
            ("original-pending", "pending"),
            ("old", "ok"),
            ("new", "ok"),
        ] {
            let ReceiptClaim::Acquired(path) = store.claim(id, id, &[id]) else {
                panic!("initial claim failed")
            };
            store
                .commit(&path, &json!({"state":state,"token":id}))
                .unwrap();
        }
        store.compact_settled(1).unwrap();
        let ReceiptClaim::Existing(pending) = store.claim(
            "original-pending",
            "original-pending",
            &["original-pending"],
        ) else {
            panic!("lost pending identity")
        };
        assert_eq!(pending["state"], "pending");
        assert_eq!(pending["token"], "original-pending");
        assert_eq!(
            ["old", "new"]
                .iter()
                .filter(|id| store.inspect(id, &[id])["error"] == "receipt_expired")
                .count(),
            1
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn owner_progress_is_frozen_and_checked_at_every_transition() {
        let dir = tmp_dir("mcp-kit-progress");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "conflict").unwrap();
        let fp = "v2:original";
        let initial = json!({"phase":"reserved","route":"original"});
        let assigned = json!({"phase":"thread_bound","route":"original","thread_id":"t"});
        let ReceiptClaim::Acquired(mut first) = store.claim_with_progress("one", fp, &initial)
        else {
            panic!("claim");
        };
        let stale = first.clone();
        store.release_not_sent(&first).unwrap();
        assert!(matches!(
            store.claim_with_progress("one", fp, &json!({"route":"new"})),
            ReceiptClaim::Rejected("receipt_original_progress_conflict")
        ));
        let ReceiptClaim::Acquired(mut current) = store.claim_with_progress("one", fp, &initial)
        else {
            panic!("reclaim original");
        };
        assert!(store.advance_started(&mut first, &assigned).is_err());
        assert!(store.release_not_sent(&stale).is_err());
        let previous = current.clone();
        store.advance_started(&mut current, &assigned).unwrap();
        assert!(store.release_not_sent(&previous).is_err());
        assert_eq!(
            store.release_not_sent(&current),
            Err("receipt_progress_already_advanced")
        );
        assert!(store.commit(&previous, &json!({"state":"ok"})).is_err());
        let (state, progress) = store.inspect_migrating("one", fp, "v2:", &[]);
        assert_eq!(state["state"], "delivery_unknown");
        assert_eq!(progress, Some(assigned.clone()));
        let (wrong, hidden) = store.inspect_migrating("one", "v2:different", "v2:", &[]);
        assert_eq!(wrong["error"], "conflict");
        assert!(hidden.is_none());
        let pending = json!({"state":"pending","thread_id":"t","turn_id":"u"});
        store.commit(&current, &pending).unwrap();
        store.compact_settled(0).unwrap();
        let cap = store
            .pending_receipt(&sha256_hex(b"one"), fp, &pending)
            .unwrap();
        assert!(store.release_not_sent(&current).is_err());
        let terminal = json!({"state":"settled","thread_id":"t","turn_id":"u"});
        assert_eq!(store.settle_pending(&cap, &terminal).unwrap(), terminal);
        assert_eq!(store.settle_pending(&cap, &terminal).unwrap(), terminal);
        assert!(store
            .settle_pending(&cap, &json!({"state":"settled","turn_id":"different"}))
            .is_err());
        store.compact_settled(0).unwrap();
        assert_eq!(store.inspect("one", &[fp])["error"], "receipt_expired");
        let retired: Value =
            serde_json::from_slice(&fs::read(store.receipt_path("one")).unwrap()).unwrap();
        assert!(retired.get("progress").is_none());
        assert!(retired.get("progress_digest").is_none());
        assert_eq!(
            store.settle_pending(&cap, &terminal),
            Err("receipt_expired")
        );
        let ReceiptClaim::Acquired(old) = store.claim("old", "old-fp", &["old-fp"]) else {
            panic!("legacy fixture");
        };
        store
            .commit(&old, &json!({"state":"ok","private_result":"old result"}))
            .unwrap();
        let (unknown, hidden) = store.inspect_migrating("old", fp, "v2:", &[]);
        assert_eq!(unknown["error"], "receipt_legacy_identity_unconfirmed");
        assert!(unknown.get("private_result").is_none());
        assert!(hidden.is_none());
        let (known, _) = store.inspect_migrating("old", fp, "v2:", &["old-fp"]);
        assert_eq!(known["private_result"], "old result");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repeated_progress_never_revives_a_prior_effect_capability() {
        let dir = tmp_dir("mcp-kit-progress-aba");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "conflict").unwrap();
        let initial = json!({"phase":"reserved","route":"original"});
        let assigned = json!({"phase":"thread_bound","route":"original","thread_id":"t"});
        let ReceiptClaim::Acquired(mut current) =
            store.claim_with_progress("one", "original", &initial)
        else {
            panic!("claim");
        };
        let mut stale = current.clone();
        store.advance_started(&mut current, &assigned).unwrap();
        store.advance_started(&mut current, &initial).unwrap();
        assert!(
            store.release_not_sent(&stale).is_err(),
            "A→B→A must not renew no-effect authority"
        );
        assert!(store.advance_started(&mut stale, &assigned).is_err());
        assert!(store
            .commit(&stale, &json!({"state":"ok","result":"stale"}))
            .is_err());
        assert_eq!(
            store.release_not_sent(&current),
            Err("receipt_progress_already_advanced")
        );
        let terminal = json!({"state":"ok","result":"current"});
        store.commit(&current, &terminal).unwrap();
        assert_eq!(store.inspect("one", &["original"])["result"], "current");

        let ReceiptClaim::Acquired(mut boundary) =
            store.claim_with_progress("limit", "limit", &initial)
        else {
            panic!("claim");
        };
        let path = store.receipt_path("limit");
        let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        boundary.generation = u64::MAX;
        record["claim_generation"] = json!(u64::MAX);
        fs::write(&path, record.to_string()).unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(
            store.advance_started(&mut boundary, &assigned),
            Err("receipt_claim_generation_exhausted")
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(boundary.progress_digest, Some(outcome_digest(&initial)));
        store.commit(&boundary, &terminal).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_receipt_promotion_is_exact_durable_and_never_resurrects_expiry() {
        let dir = tmp_dir("mcp-kit-promote");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let id = "original";
        let digest = sha256_hex(id.as_bytes());
        let pending = json!({"state":"pending","token":"one"});
        let terminal = json!({"state":"ok","token":"one","verified":true});
        let ReceiptClaim::Acquired(path) = store.claim(id, "fp", &["fp"]) else {
            panic!("claim")
        };
        store.commit(&path, &pending).unwrap();
        let wrong = json!({"state":"pending","token":"two"});
        assert_eq!(
            store.pending_receipt(&digest, "fp", &wrong).unwrap_err(),
            "receipt_terminal_conflict"
        );
        assert_eq!(
            store
                .pending_receipt(&digest, "other", &pending)
                .unwrap_err(),
            "receipt_pending_conflict"
        );
        let capability = store.pending_receipt(&digest, "fp", &pending).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    barrier.wait();
                    assert_eq!(
                        store.settle_pending(&capability, &terminal).unwrap(),
                        terminal
                    );
                });
            }
        });
        let reopened = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        assert_eq!(reopened.inspect_digest(&digest, &["fp"])["verified"], true);
        let contradiction = json!({"state":"error","token":"one","error":"contradiction"});
        assert_eq!(
            reopened
                .settle_pending(&capability, &contradiction)
                .unwrap_err(),
            "receipt_terminal_conflict"
        );
        fs::File::open(store.receipt_path(id))
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap();
        let ReceiptClaim::Acquired(new) = store.claim("new", "new", &["new"]) else {
            panic!("claim new")
        };
        store.commit(&new, &json!({"state":"ok"})).unwrap();
        store.compact_settled(1).unwrap();
        assert_eq!(
            reopened.settle_pending(&capability, &terminal).unwrap_err(),
            "receipt_expired"
        );
        assert_eq!(reopened.inspect(id, &["fp"])["error"], "receipt_expired");
        assert!(
            matches!(reopened.claim(id,"fp",&["fp"]),ReceiptClaim::Existing(v)if v["error"]=="receipt_expired")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compacted_receipts_preserve_expired_identity_during_concurrent_retry() {
        let dir = tmp_dir("mcp-kit-compact");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        for id in ["old", "new"] {
            let ReceiptClaim::Acquired(path) = store.claim(id, id, &[id]) else {
                panic!("initial claim failed")
            };
            store
                .commit(&path, &json!({"state":"ok","result":"full result"}))
                .unwrap();
        }
        let old = store.receipt_path("old");
        fs::File::open(&old)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap();
        let ReceiptClaim::Acquired(_) = store.claim("started", "started", &["started"]) else {
            panic!("initial claim failed")
        };
        // Simulate interruption before the atomic replacement: a stranded
        // temp file is not an identity or a reason to remove the original.
        let tmp = old.with_extension("tmp-interrupted");
        fs::write(&tmp, b"{incomplete").unwrap();
        assert_eq!(store.inspect("old", &["old"])["state"], "ok");
        let invalid = store.receipt_path("invalid");
        let invalid_bytes =
            br#"{"schema":"test-receipt","state":"settled","fingerprint":"invalid"}"#;
        fs::write(&invalid, invalid_bytes).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                for _ in 0..32 {
                    let ReceiptClaim::Existing(result) = store.claim("old", "old", &["old"]) else {
                        panic!("compaction opened an execution gap")
                    };
                    assert!(result["state"] == "ok" || result["error"] == "receipt_expired");
                }
            });
            barrier.wait();
            store.compact_settled(1).unwrap();
        });
        let reopened = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        assert_eq!(
            reopened.inspect("old", &["old"])["error"],
            "receipt_expired"
        );
        assert_eq!(
            reopened.inspect("old", &["different"])["error"],
            "payload_conflict"
        );
        assert!(old.exists());
        assert_eq!(fs::read(&invalid).unwrap(), invalid_bytes);
        assert_eq!(reopened.inspect("new", &["new"])["state"], "ok");
        assert_eq!(
            reopened.inspect("started", &["started"])["state"],
            "delivery_unknown"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn receipt_store_prevents_replay_and_detects_conflict_and_unsettled() {
        let dir = tmp_dir("mcp-kit-rcpt");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let path = match store.claim("id-1", "fp-a", &["fp-a"]) {
            ReceiptClaim::Acquired(p) => p,
            other => panic!("expected Acquired, got {other:?}"),
        };
        // Unsettled intent -> delivery_unknown, never re-acquired!
        match store.claim("id-1", "fp-a", &["fp-a"]) {
            ReceiptClaim::Existing(v) => assert_eq!(v["state"], "delivery_unknown"),
            other => panic!("expected Existing delivery_unknown, got {other:?}"),
        }
        // Payload conflict
        match store.claim("id-1", "fp-b", &["fp-b"]) {
            ReceiptClaim::Existing(v) => assert_eq!(v["error"], "payload_conflict"),
            other => panic!("expected conflict, got {other:?}"),
        }
        // Commit settled outcome -> replay returns original outcome with replayed_from_receipt=true
        store
            .commit(&path, &json!({"state":"ok","stdout":"hi"}))
            .unwrap();
        match store.claim("id-1", "fp-a", &["fp-a"]) {
            ReceiptClaim::Existing(v) => {
                assert_eq!(v["stdout"], "hi");
                assert_eq!(v["replayed_from_receipt"], true);
            }
            other => panic!("expected settled replay, got {other:?}"),
        }
        // Bounded retirement keeps unsettled receipts and permanent original identity
        let p2 = match store.claim("id-2", "fp-2", &["fp-2"]) {
            ReceiptClaim::Acquired(p) => p,
            other => panic!("expected Acquired, got {other:?}"),
        };
        store.commit(&p2, &json!({"state":"ok"})).unwrap();
        let _unsettled = match store.claim("id-unsettled", "fp-u", &["fp-u"]) {
            ReceiptClaim::Acquired(p) => p,
            other => panic!("expected Acquired, got {other:?}"),
        };
        store.compact_settled(1).unwrap();
        assert_eq!(
            store.inspect("id-unsettled", &["fp-u"])["state"],
            "delivery_unknown"
        );
        let settled_remaining = [
            store.receipt_path("id-1").exists(),
            store.receipt_path("id-2").exists(),
        ]
        .into_iter()
        .filter(|&x| x)
        .count();
        assert_eq!(settled_remaining, 2);
        assert_eq!(
            [("id-1", "fp-a"), ("id-2", "fp-2")]
                .iter()
                .filter(|(id, fp)| store.inspect(id, &[fp])["error"] == "receipt_expired")
                .count(),
            1
        );
        assert_eq!(
            store.inspect("id-1", &["wrong"])["error"],
            "payload_conflict"
        );

        // Oversized single line ending with newline in the same chunk must still be rejected
        let mut cursor = io::Cursor::new(b"{\"id\":1,\"method\":\"ping\"}     \n".as_slice());
        let mut buf = Vec::new();
        let _ = read_bounded_line(&mut cursor, &mut buf, 20).unwrap();
        assert!(serde_json::from_slice::<Value>(&buf).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn released_claim_cannot_mutate_reclaimed_or_terminal_identity() {
        let dir = tmp_dir("mcp-kit-stale");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let ReceiptClaim::Acquired(a) = store.claim("same", "fp", &["fp"]) else {
            panic!("initial claim")
        };
        store.release_not_sent(&a).unwrap();
        assert_eq!(store.inspect("same", &["fp"])["state"], "not_found");
        assert_eq!(
            store.inspect("same", &["other"])["error"],
            "payload_conflict"
        );
        let reopened = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let barrier = std::sync::Barrier::new(8);
        let claims = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        reopened.claim("same", "fp", &["fp"])
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut active = None;
        for claim in claims {
            match claim {
                ReceiptClaim::Acquired(token) => assert!(active.replace(token).is_none()),
                ReceiptClaim::Existing(v) => assert_eq!(v["state"], "delivery_unknown"),
                other => panic!("unexpected claim {other:?}"),
            }
        }
        let b = active.unwrap();
        assert_ne!(a.nonce, b.nonce);
        assert_eq!(b.generation, a.generation + 1);
        let terminal = json!({"state":"ok","executed":true,"result":"original"});
        assert_eq!(store.release_not_sent(&a), Err("receipt_claim_conflict"));
        assert_eq!(store.commit(&a, &terminal), Err("receipt_claim_conflict"));
        assert_eq!(store.inspect("same", &["fp"])["state"], "delivery_unknown");
        reopened.commit(&b, &terminal).unwrap();
        assert_eq!(store.release_not_sent(&b), Err("receipt_claim_conflict"));
        assert_eq!(
            store.commit(&b, &json!({"state":"error"})),
            Err("receipt_claim_conflict")
        );
        assert_eq!(store.inspect("same", &["fp"])["result"], "original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn owner_interpretation_retains_historical_false_terminal_without_new_capability() {
        let dir = tmp_dir("mcp-kit-historical-uncertain");
        let old = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let outcome = json!({"state":"error","owner_write_uncertain":true,"owner_id":"original"});
        let ReceiptClaim::Acquired(token) = old.claim("v2", "fp", &["fp"]) else {
            panic!("initial claim")
        };
        old.commit(&token, &outcome).unwrap();
        let mut legacy = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(old.receipt_path("legacy"))
            .unwrap();
        write!(
            legacy,
            "{}",
            json!({"schema":"test-receipt","state":"settled","fingerprint":"fp","outcome":outcome})
        )
        .unwrap();
        legacy.sync_all().unwrap();
        drop(legacy);
        let originals = ["v2", "legacy"].map(|id| fs::read(old.receipt_path(id)).unwrap());
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict")
            .unwrap()
            .with_historical_unresolved(|v| v["owner_write_uncertain"] == true);
        let ReceiptClaim::Acquired(terminal) = store.claim("terminal", "fp", &["fp"]) else {
            panic!("claim")
        };
        store
            .commit(
                &terminal,
                &json!({"state":"error","owner_write_uncertain":false}),
            )
            .unwrap();
        store.compact_settled(0).unwrap();
        assert_eq!(
            store.inspect("terminal", &["fp"])["error"],
            "receipt_expired"
        );
        for (index, id) in ["v2", "legacy"].into_iter().enumerate() {
            let observed = store.inspect(id, &["fp"]);
            assert_eq!(observed["state"], "delivery_unknown");
            assert_eq!(observed["owner_id"], "original");
            assert_eq!(observed["replay_safe"], false);
            assert_eq!(store.inspect(id, &["other"])["error"], "payload_conflict");
            assert!(
                matches!(store.claim(id,"fp",&["fp"]),ReceiptClaim::Existing(v) if v==observed)
            );
            assert_eq!(
                store
                    .pending_receipt(&sha256_hex(id.as_bytes()), "fp", &outcome)
                    .err(),
                Some("receipt_pending_conflict")
            );
            assert_eq!(fs::read(store.receipt_path(id)).unwrap(), originals[index]);
        }
        assert_eq!(
            store.commit(&token, &json!({"state":"ok"})),
            Err("receipt_claim_conflict")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_records_remain_readable_and_unresolved_records_are_not_retired() {
        let dir = tmp_dir("mcp-kit-legacy");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let pending = json!({"state":"pending","token":"original"});
        for (id, record) in [
            ("started", json!({"state":"started","executed":"unknown"})),
            (
                "terminal",
                json!({"state":"settled","outcome":{"state":"ok","text":"original"}}),
            ),
            ("expired", json!({"state":"expired"})),
            ("pending", json!({"state":"settled","outcome":pending})),
            (
                "progress",
                json!({"state":"settled","outcome":{"state":"in_progress"}}),
            ),
            (
                "unknown",
                json!({"state":"settled","outcome":{"state":"delivery_unknown"}}),
            ),
        ] {
            let mut record = record;
            record["schema"] = json!("test-receipt");
            record["fingerprint"] = json!(id);
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(store.receipt_path(id))
                .unwrap();
            file.write_all(record.to_string().as_bytes()).unwrap();
            file.sync_all().unwrap();
        }
        assert_eq!(store.inspect("terminal", &["terminal"])["text"], "original");
        assert_eq!(
            store.inspect("started", &["started"])["state"],
            "delivery_unknown"
        );
        assert_eq!(
            store.inspect("expired", &["expired"])["error"],
            "receipt_expired"
        );
        assert_eq!(
            store.inspect("expired", &["different"])["error"],
            "payload_conflict"
        );
        let capability = store
            .pending_receipt(&sha256_hex(b"pending"), "pending", &pending)
            .unwrap();
        let terminal = json!({"state":"ok","token":"original"});
        assert_eq!(
            store.settle_pending(&capability, &terminal).unwrap(),
            terminal
        );
        let mut wrong = capability.clone();
        wrong.pending_digest = sha256_hex(b"wrong");
        assert_eq!(
            store.settle_pending(&wrong, &terminal),
            Err("receipt_terminal_conflict")
        );
        for state in ["in_progress", "delivery_unknown", "pending"] {
            let id = format!("v2-{state}");
            let ReceiptClaim::Acquired(token) = store.claim(&id, &id, &[&id]) else {
                panic!("claim")
            };
            store.commit(&token, &json!({"state":state})).unwrap();
        }
        store.compact_settled(0).unwrap();
        for id in ["terminal", "pending"] {
            assert_eq!(store.inspect(id, &[id])["error"], "receipt_expired");
            let stored: Value =
                serde_json::from_slice(&fs::read(store.receipt_path(id)).unwrap()).unwrap();
            assert_eq!(stored["receipt_version"], 2);
            assert!(hex_digest(&stored["outcome_digest"]));
            assert_eq!(stored["legacy"], true);
        }
        assert_eq!(
            store.inspect("progress", &["progress"])["state"],
            "in_progress"
        );
        assert_eq!(
            store.inspect("unknown", &["unknown"])["state"],
            "delivery_unknown"
        );
        assert_eq!(
            store.inspect("started", &["started"])["state"],
            "delivery_unknown"
        );
        for state in ["in_progress", "delivery_unknown", "pending"] {
            let id = format!("v2-{state}");
            assert_eq!(store.inspect(&id, &[&id])["state"], state);
        }
        assert_eq!(
            store.settle_pending(&capability, &terminal),
            Err("receipt_expired")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_and_failed_publication_never_grants_another_effect() {
        let dir = tmp_dir("mcp-kit-fault");
        let store = ReceiptStore::open(dir.clone(), "test-receipt", "payload_conflict").unwrap();
        let ReceiptClaim::Acquired(token) = store.claim("large", "fp", &["fp"]) else {
            panic!("claim")
        };
        assert_eq!(
            store.commit(
                &token,
                &json!({"state":"ok","data":"x".repeat(MAX_RECEIPT_BYTES as usize)})
            ),
            Err("receipt_too_large")
        );
        assert!(
            matches!(store.claim("large","fp",&["fp"]), ReceiptClaim::Existing(v) if v["state"]=="delivery_unknown")
        );
        let ReceiptClaim::Acquired(token) = store.claim("sync", "fp", &["fp"]) else {
            panic!("claim")
        };
        let outcome = json!({"state":"ok","executed":true});
        let mut record = store.token_record(&token, "settled");
        record["outcome"] = outcome.clone();
        record["outcome_digest"] = json!(outcome_digest(&outcome));
        {
            let _lock = store.lock_directory().unwrap();
            // Inject an actual fsync failure after the rename, using a
            // non-syncable descriptor instead of the directory descriptor.
            let invalid_sync = fs::File::open("/dev/null").unwrap();
            assert_eq!(
                store.replace_record(&invalid_sync, &token.path, &record),
                Err("receipt_directory_sync_failed")
            );
        }
        // A subsequent exact observation can establish durability but
        // neither the old capability nor a new claim can repeat the effect.
        assert_eq!(
            store.inspect("sync", &["fp"])["replayed_from_receipt"],
            true
        );
        assert_eq!(
            store.commit(&token, &outcome),
            Err("receipt_claim_conflict")
        );
        record["outcome"]["executed"] = json!(false);
        fs::write(&token.path, record.to_string()).unwrap();
        assert_eq!(store.inspect("sync", &["fp"])["state"], "delivery_unknown");
        assert!(
            matches!(store.claim("sync","fp",&["fp"]), ReceiptClaim::Existing(v) if v["state"]=="delivery_unknown")
        );
        assert_eq!(store.release_not_sent(&token), Err("receipt_invalid"));
        let bad = store.receipt_path("symlink");
        std::os::unix::fs::symlink(&token.path, &bad).unwrap();
        assert!(
            matches!(store.claim("symlink","fp",&["fp"]), ReceiptClaim::Existing(v) if v["state"]=="delivery_unknown")
        );
        assert_eq!(
            fs::metadata(&token.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(dir).unwrap();
    }

    struct DummyHandler;
    impl McpHandler for DummyHandler {
        fn server_name(&self) -> &str {
            "DummyMCP"
        }
        fn server_version(&self) -> &str {
            "0.1.0"
        }
        fn tools(&self) -> Vec<ToolDef> {
            vec![ToolDef::new(
                "ping_tool",
                "Ping",
                json!({"type":"object"}),
                true,
            )]
        }
        fn call_tool(&mut self, name: &str, _arguments: &Value) -> (Value, bool) {
            (json!({"tool": name, "ok": true}), false)
        }
    }

    #[test]
    fn stdio_loop_handles_initialize_list_call_and_notifications() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"ping_tool\",\"arguments\":{}}}\n"
        );
        let mut out = Vec::new();
        let mut h = DummyHandler;
        serve_io(&mut h, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(lines[1]["result"]["tools"][0]["name"], "ping_tool");
        assert_eq!(
            lines[1]["result"]["tools"][0]["annotations"]["readOnlyHint"],
            true
        );
        assert_eq!(lines[2]["result"]["isError"], false);
    }
}
