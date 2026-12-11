//! Lightweight persistent per-session store (`bindings/<sha256(key)>.json`),
//! per-session single-flight leasing, pending-send boundary, and live project lookup.

use crate::config::random_hex;
use crate::driver::{DriverBackend, TurnOutcome};
use crate::error::{ProviderError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Mutex as AsyncMutex;

pub const MAX_RESPONSE_THREADS: usize = 256;
pub const THREAD_SCHEMA: &str = "chatgpt-provider-binding";
// Monotonic rollback capability: this reader preserves pending creation and
// understands the canonical unnumbered row. A lower reader must not resume it.
pub const BINDING_READER_LEVEL: u32 = 3;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_TOTAL_BYTES: usize = 1_048_576;
// Eight pages of fifty 128-byte IDs, including JSON escaping.
const MAX_PROJECT_INTENT_BYTES: usize = 128 * 1024;
const PROJECT_KEY_PREFIX: &str = "project:";

pub use crate::chatgpt_control::DispatchIdentity;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSend {
    pub lane_id: String,
    #[serde(default)]
    pub user_message_id: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub core_thread_id: Option<String>,
    #[serde(default)]
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh_chat: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_window: Option<u64>,
    #[serde(default)]
    pub input_len: usize,
    #[serde(default)]
    pub input_sha256: [u8; 32],
}

impl PendingSend {
    fn accepts_identity(&self, identity: &DispatchIdentity, previous_chat: &str) -> bool {
        self.user_message_id.as_deref() == Some(identity.user_message_id.as_str())
            && self.project_id == identity.project_id
            && if self.admitted {
                self.account_id.as_deref() == Some(identity.account_id.as_str())
                    && self.parent.as_deref() == Some(identity.parent_message_id.as_str())
                    && self
                        .chat_id
                        .as_ref()
                        .is_none_or(|id| identity.chat_id.as_ref() == Some(id))
                    && !(self.chat_id.is_none()
                        && identity.chat_id.as_deref() == Some(previous_chat))
            } else {
                self.chat_id == identity.chat_id
                    && self
                        .account_id
                        .as_ref()
                        .is_none_or(|id| id == &identity.account_id)
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadBinding {
    pub response_id: String,
    #[serde(default)]
    pub remote_head: Option<String>,
    #[serde(default)]
    pub user_message_id: Option<String>,
    #[serde(default)]
    pub parent_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh_chat: bool,
    #[serde(default)]
    pub request_input_len: usize,
    #[serde(default)]
    pub request_input_sha256: [u8; 32],
    #[serde(default)]
    pub output_unavailable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffResult {
    pub window: u64,
    pub lane: String,
    /// A terminal handoff has a destination only on verified settlement.
    pub chat_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadEntry {
    pub chat_id: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub core_thread_id: Option<String>,
    #[serde(default)]
    pub input_len: usize,
    #[serde(default)]
    pub prefix_sha256: [u8; 32],
    #[serde(default)]
    pub native: Option<ThreadBinding>,
    #[serde(default)]
    pub sending: Option<PendingSend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_creation: Option<UnresolvedCreation>,
}

impl ThreadEntry {
    fn chat_claims(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        [
            (!self.chat_id.is_empty())
                .then_some((self.chat_id.as_str(), self.account_id.as_deref())),
            self.sending.as_ref().and_then(|p| {
                p.chat_id
                    .as_deref()
                    .map(|chat| (chat, p.account_id.as_deref()))
            }),
        ]
        .into_iter()
        .flatten()
    }

    fn core_claims(&self) -> impl Iterator<Item = &str> {
        [
            self.core_thread_id.as_deref(),
            self.sending
                .as_ref()
                .and_then(|p| p.core_thread_id.as_deref()),
        ]
        .into_iter()
        .flatten()
    }

    fn conflicts_with(&self, other: &Self) -> bool {
        self.core_claims()
            .any(|core| other.core_claims().any(|id| id == core))
            || self.chat_claims().any(|(chat, account)| {
                other.chat_claims().any(|(id, owner)| {
                    chat == id && (account.is_none() || owner.is_none() || account == owner)
                })
            })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowFile {
    schema: String,
    key: String,
    entry: ThreadEntry,
}

impl RowFile {
    fn current(key: &str, entry: &ThreadEntry) -> Self {
        Self {
            schema: THREAD_SCHEMA.to_owned(),
            key: key.to_owned(),
            entry: entry.clone(),
        }
    }

    fn check_schema(&self) -> io::Result<()> {
        if self.schema != THREAD_SCHEMA {
            return Err(io::Error::other("unsupported binding schema"));
        }
        Ok(())
    }
}

struct RowStore {
    bindings_dir: PathBuf,
    lock: File,
}

impl Drop for RowStore {
    fn drop(&mut self) {
        // End this owner's lease even if a transient child inherited the
        // open file description during fork before close-on-exec.
        unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) };
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct UnresolvedCreation {
    name: String,
    prior_ids: HashSet<String>,
}

impl UnresolvedCreation {
    fn observed_id<'a>(&self, projects: &'a HashMap<String, String>) -> Option<&'a str> {
        matching_project(projects, &self.name)
            .ok()
            .flatten()
            .filter(|id| !self.prior_ids.contains(*id))
    }
}

#[derive(Default)]
pub struct ResponseThreadMap {
    entries: Mutex<VecDeque<(String, ThreadEntry)>>,
    corrupt_hashes: Mutex<HashSet<String>>,
    active: Mutex<HashSet<String>>,
    project_locks: AsyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    store: Option<RowStore>,
}

pub struct ThreadLease(Arc<ResponseThreadMap>, String);

impl ThreadLease {
    pub fn entry(&self) -> Option<ThreadEntry> {
        self.0.get(&self.1)
    }

    /// Persist a pending-send marker before dispatching to AppHost.
    pub fn mark_sending(&self, pending: PendingSend) -> Result<()> {
        let Self(store, key) = self;
        store.update_key(
            key,
            |existing| {
                let mut entry = existing.cloned().unwrap_or_default();
                if entry.sending.is_some() {
                    return Err(conflict(
                        "response_pending_unknown",
                        "previous transmission is unresolved",
                    ));
                }
                if entry.core_thread_id.is_some()
                    && pending.core_thread_id.is_some()
                    && entry.core_thread_id != pending.core_thread_id
                {
                    return Err(conflict(
                        "binding_conflict",
                        "Core thread binding is write-once",
                    ));
                }
                entry.sending = Some(pending);
                Ok(Some(entry))
            },
            |path| File::open(path)?.sync_all(),
        )
    }

    /// Record exact native identity at the dispatch gate and refine it when
    /// the same operation first receives its conversation ID. Never regress
    /// a confirmed identity or borrow the predecessor's chat.
    pub fn refine_identity(&self, lane: &str, identity: &DispatchIdentity) -> Result<()> {
        let Self(store, key) = self;
        if !identity.valid() {
            return Err(conflict(
                "dispatch_identity_invalid",
                "native dispatch identity is incomplete",
            ));
        }
        store.update_key(
            key,
            |existing| {
                let mut entry = existing.cloned().ok_or_else(|| {
                    conflict("response_pending_unknown", "missing original intent")
                })?;
                let p = entry
                    .sending
                    .as_mut()
                    .filter(|p| p.lane_id == lane)
                    .ok_or_else(|| {
                        conflict("response_pending_unknown", "different pending lane")
                    })?;
                if !p.accepts_identity(identity, &entry.chat_id) {
                    return Err(conflict(
                        "dispatch_identity_changed",
                        "native dispatch differs from original intent",
                    ));
                }
                if !p.admitted {
                    p.fresh_chat = identity.chat_id.is_none();
                }
                p.chat_id = identity.chat_id.clone();
                p.account_id = Some(identity.account_id.clone());
                p.parent = Some(identity.parent_message_id.clone());
                p.admitted = true;
                Ok(Some(entry))
            },
            |path| File::open(path)?.sync_all(),
        )
    }

    /// Clear a pending-send marker ONLY when pre-dispatch rejection is proven for the same lane.
    pub fn reject_pending(&self, lane_id: &str, result: &Value) -> Result<()> {
        if TurnOutcome::parse(result) != Ok(TurnOutcome::Rejected) || result["lane_id"] != lane_id {
            return Err(conflict(
                "response_pending_unknown",
                "no exact nonexecution proof",
            ));
        }
        let Self(store, key) = self;
        store.update_key(
            key,
            |existing| {
                let Some(mut entry) = existing.cloned() else {
                    return Err(conflict(
                        "response_pending_unknown",
                        "original pending row missing",
                    ));
                };
                if !entry.sending.as_ref().is_some_and(|p| {
                    p.lane_id == lane_id
                        && (!p.admitted
                            || DispatchIdentity::read(result, lane_id)
                                .is_some_and(|id| p.accepts_identity(&id, &entry.chat_id)))
                }) {
                    return Err(conflict(
                        "response_pending_unknown",
                        "rejection contradicts original intent",
                    ));
                }
                entry.sending = None;
                if entry.chat_id.is_empty()
                    && entry.sending.is_none()
                    && entry.core_thread_id.is_none()
                {
                    Ok(None)
                } else {
                    Ok(Some(entry))
                }
            },
            |path| File::open(path)?.sync_all(),
        )
    }

    /// The only terminal write for a submitted ordinary Responses operation.
    /// Live delivery and recovery both compare the exact original intent.
    pub fn commit_pending(
        &self,
        lane: &str,
        result: &Value,
        output: Option<&[Value]>,
    ) -> Result<ThreadEntry> {
        let Self(store, key) = self;
        store.check_key_health(key)?;
        if !TurnOutcome::parse(result).is_ok_and(TurnOutcome::terminal) || result["lane_id"] != lane
        {
            return Err(conflict(
                "response_pending_unknown",
                "result is not terminal for the original lane",
            ));
        }
        let identity = DispatchIdentity::from_result(result, lane).ok_or_else(|| {
            conflict(
                "dispatch_identity_invalid",
                "terminal identity is incomplete or invalid",
            )
        })?;
        let chat = identity.chat_id.as_ref().ok_or_else(|| {
            conflict(
                "dispatch_identity_invalid",
                "terminal conversation is unknown",
            )
        })?;
        let mut guard = store.entries.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_write", "thread map lock poisoned")
        })?;
        let entry = guard
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, e)| e)
            .ok_or_else(|| conflict("response_pending_unknown", "original pending row missing"))?;
        let p = entry
            .sending
            .as_ref()
            .filter(|p| p.lane_id == lane && p.admitted)
            .ok_or_else(|| {
                conflict(
                    "response_pending_unknown",
                    "original admission is not proven",
                )
            })?;
        if !p.accepts_identity(&identity, &entry.chat_id) {
            return Err(conflict(
                "dispatch_identity_changed",
                "terminal result contradicts original admission",
            ));
        }
        let settled = matches!(TurnOutcome::parse(result), Ok(TurnOutcome::Settled));
        let handoff = p
            .handoff_window
            .map(|window| HandoffResult {
                window,
                lane: lane.to_owned(),
                chat_id: settled.then(|| chat.clone()),
            })
            .or_else(|| entry.handoff.clone());
        if p.handoff_window.is_some() && !settled {
            let next = ThreadEntry {
                sending: None,
                handoff,
                ..entry.clone()
            };
            store.persist_locked(&mut guard, key, Some(next.clone()), |path| {
                File::open(path)?.sync_all()
            })?;
            return Ok(next);
        }
        let core = p
            .core_thread_id
            .clone()
            .or_else(|| entry.core_thread_id.clone());
        let remote_head = result["remote_head"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned);
        // The native acknowledgement of a handoff is absent from Core's transcript.
        let projected = if p.handoff_window.is_some() {
            &[]
        } else {
            output.unwrap_or_default()
        };
        let next = ThreadEntry {
            chat_id: chat.clone(),
            account_id: Some(identity.account_id),
            project_id: identity.project_id,
            core_thread_id: core,
            input_len: p.input_len + projected.len(),
            prefix_sha256: prefix_extend(p.input_sha256, projected),
            native: Some(ThreadBinding {
                response_id: lane.to_owned(),
                remote_head,
                user_message_id: Some(identity.user_message_id),
                parent_message_id: Some(identity.parent_message_id),
                fresh_chat: p.fresh_chat,
                request_input_len: p.input_len,
                request_input_sha256: p.input_sha256,
                output_unavailable: output.is_none() && p.handoff_window.is_none(),
            }),
            sending: None,
            handoff,
            project_creation: None,
        };
        store.persist_locked(&mut guard, key, Some(next.clone()), |path| {
            File::open(path)?.sync_all()
        })?;
        Ok(next)
    }
}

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

pub fn sha256_hex(data: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in sha256_bytes(data) {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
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

fn check_private_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    let uid = unsafe { libc::geteuid() };
    if !meta.file_type().is_dir() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "response thread bindings directory must be a private directory",
        ));
    }
    Ok(())
}

fn write_row_atomic(bindings_dir: &Path, key: &str, entry: &ThreadEntry) -> Result<()> {
    let bytes = serde_json::to_vec(&RowFile::current(key, entry))
        .map_err(|err| ProviderError::internal("response_thread_map_write", err.to_string()))?;
    if bytes.len() > row_byte_limit(key) {
        return Err(ProviderError::unavailable(
            "response_thread_row_too_large",
            "binding row exceeds its size limit",
        ));
    }
    let stem = sha256_hex(key.as_bytes());
    let dest = bindings_dir.join(format!("{stem}.json"));
    let tmp = bindings_dir.join(format!(".{stem}.tmp-{}", random_hex(8)?));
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
        fs::rename(&tmp, &dest)?;
        Ok(())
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

fn conflict(code: &'static str, detail: impl Into<String>) -> ProviderError {
    let mut err = ProviderError::bad_request(code, detail);
    err.status = axum::http::StatusCode::CONFLICT;
    err
}

fn row_byte_limit(key: &str) -> usize {
    if key.starts_with(PROJECT_KEY_PREFIX) {
        MAX_PROJECT_INTENT_BYTES
    } else {
        MAX_ROW_BYTES
    }
}

fn serialized_row_size(key: &str, entry: &ThreadEntry) -> usize {
    serde_json::to_vec(&RowFile::current(key, entry))
        .map(|b| b.len())
        .unwrap_or(MAX_TOTAL_BYTES + 1)
}

fn row_usage(bindings_dir: &Path, exclude_key: &str) -> io::Result<(usize, usize)> {
    let exclude_name = format!("{}.json", sha256_hex(exclude_key.as_bytes()));
    let mut count = 0usize;
    let mut bytes = 0usize;
    for de in fs::read_dir(bindings_dir)? {
        let de = de?;
        if de
            .file_name()
            .to_str()
            .is_some_and(|n| !n.starts_with('.') && n.ends_with(".json") && n != exclude_name)
        {
            count += 1;
            bytes = bytes.saturating_add(de.metadata()?.len() as usize);
        }
    }
    Ok((count, bytes))
}

fn remove_row_file(bindings_dir: &Path, key: &str) -> Result<()> {
    let path = bindings_dir.join(format!("{}.json", sha256_hex(key.as_bytes())));
    fs::remove_file(path)
        .map_err(|err| ProviderError::internal("response_thread_map_write", err.to_string()))
}

fn project_account(res: &Value, expected: Option<&str>) -> Result<String> {
    let account = res["account_id"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            ProviderError::unavailable(
                "pinned_account_unavailable",
                "project response has no verified account",
            )
            .with_retry_after(res["retry_after"].as_str().map(str::to_owned))
        })?;
    if expected.is_some_and(|id| id != account) {
        return Err(conflict(
            "pinned_account_mismatch",
            "project response changed account",
        ));
    }
    Ok(account.to_owned())
}

fn matching_project<'a>(
    projects: &'a HashMap<String, String>,
    name: &str,
) -> Result<Option<&'a str>> {
    for exact in [true, false] {
        let mut matches = projects.iter().filter(|(_, candidate)| {
            if exact {
                *candidate == name
            } else {
                candidate.eq_ignore_ascii_case(name)
            }
        });
        if let Some((id, _)) = matches.next() {
            return if matches.next().is_none() {
                Ok(Some(id))
            } else {
                Err(conflict(
                    "project_name_ambiguous",
                    "multiple ChatGPT projects share this name; specify project_id explicitly",
                ))
            };
        }
    }
    Ok(None)
}

fn project_driver_error(res: &Value, operation: &str) -> ProviderError {
    let code = res["error"]
        .as_str()
        .unwrap_or("project_lookup_unavailable");
    let detail = res["detail"]
        .as_str()
        .unwrap_or("unknown project operation error");
    let phase = res["phase"].as_str().unwrap_or("unknown");
    if res["creation_outcome"] == "unknown" {
        return ProviderError::unavailable(
            "project_create_unknown",
            format!("{operation} ({phase}): {code}: {detail}; resolve the original project before retry"),
        )
        .with_retry_after(res["retry_after"].as_str().map(str::to_owned));
    }
    match code {
        "project_deadline_exceeded" => {
            return ProviderError::unavailable(
                "project_deadline_exceeded",
                format!("{operation} ({phase}): {detail}"),
            )
            .with_retry_after(res["retry_after"].as_str().map(str::to_owned))
        }
        "project_list_invalid" => {
            return ProviderError::unavailable("project_list_invalid", detail)
                .with_retry_after(res["retry_after"].as_str().map(str::to_owned))
        }
        "pinned_account_mismatch" => return conflict("pinned_account_mismatch", detail),
        "pinned_account_unavailable" => {
            return ProviderError::unavailable("pinned_account_unavailable", detail)
                .with_retry_after(res["retry_after"].as_str().map(str::to_owned))
        }
        _ => {}
    }
    crate::stream::classify_driver_error(
        code,
        &format!("{operation} ({phase}): {detail}"),
        res["retry_after"].as_str().map(str::to_owned),
    )
}

impl ResponseThreadMap {
    pub fn lease(self: &Arc<Self>, key: &str) -> Result<ThreadLease> {
        let mut active = self.active.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_lock", "thread lease lock poisoned")
        })?;
        if !active.insert(key.to_owned()) {
            return Err(ProviderError::unavailable(
                "response_thread_busy",
                "this Codex session has an active response",
            ));
        }
        Ok(ThreadLease(Arc::clone(self), key.to_owned()))
    }

    pub fn corrupt_row_count(&self) -> usize {
        self.corrupt_hashes.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn check_key_health(&self, key: &str) -> Result<()> {
        let stem = sha256_hex(key.as_bytes());
        let is_corrupt = self
            .corrupt_hashes
            .lock()
            .map(|g| g.contains(&stem))
            .unwrap_or(false);
        if is_corrupt {
            return Err(ProviderError::unavailable(
                "response_thread_corrupt",
                "stored binding file for this session is corrupt; inspect or rebind explicitly",
            ));
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<ThreadEntry> {
        let guard = self.entries.lock().ok()?;
        guard
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, entry)| entry.clone())
    }

    pub fn core_key(&self, core: &str) -> Option<String> {
        let guard = self.entries.lock().ok()?;
        guard
            .iter()
            .find(|(_, entry)| entry.core_claims().any(|id| id == core))
            .map(|(key, _)| key.clone())
    }

    pub fn current_response_key(&self, response_id: &str) -> Option<String> {
        let guard = self.entries.lock().ok()?;
        guard
            .iter()
            .find(|(_, e)| {
                e.native
                    .as_ref()
                    .is_some_and(|n| n.response_id == response_id)
            })
            .map(|(k, _)| k.clone())
    }

    pub fn find_by_chat(
        &self,
        account_id: Option<&str>,
        chat_id: &str,
    ) -> Option<(String, ThreadEntry)> {
        let guard = self.entries.lock().ok()?;
        guard
            .iter()
            .rev()
            .find(|(_, e)| {
                e.chat_id == chat_id
                    && (account_id.is_none()
                        || e.account_id.is_none()
                        || e.account_id.as_deref() == account_id)
            })
            .cloned()
    }

    /// Atomically bind `(chat_id, core_thread_id)` under a single lock hold.
    /// Write-once for `core_thread_id` (idempotent when already bound to the exact same UUID);
    /// returns 409 on conflict, pending send, or stale preconditions.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_chat_conditional(
        &self,
        chat_id: &str,
        live_account: Option<&str>,
        live_project: Option<&str>,
        live_head: Option<&str>,
        expected_account: Option<&str>,
        expected_project: Option<&str>,
        expected_head: Option<&str>,
        expected_core: Option<&str>,
        new_core: &str,
    ) -> Result<ThreadEntry> {
        let mut guard = self.entries.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_write", "thread map lock poisoned")
        })?;
        if guard.iter().any(|(_, entry)| {
            entry.sending.as_ref().is_some_and(|p| {
                p.chat_id.as_deref() == Some(chat_id)
                    && (live_account.is_none()
                        || p.account_id.is_none()
                        || p.account_id.as_deref() == live_account)
            })
        }) {
            return Err(conflict(
                "response_pending_unknown",
                "chat belongs to an unresolved original operation",
            ));
        }
        let existing_chat = guard
            .iter()
            .rev()
            .find(|(_, e)| {
                e.chat_id == chat_id
                    && (live_account.is_none()
                        || e.account_id.is_none()
                        || e.account_id.as_deref() == live_account)
            })
            .cloned();
        let existing_core = guard
            .iter()
            .rev()
            .find(|(_, e)| e.core_claims().any(|id| id == new_core))
            .cloned();
        if existing_chat.is_none() && self.corrupt_row_count() > 0 {
            return Err(conflict(
                "response_thread_corrupt",
                "corrupt binding rows exist; cannot safely create a new chat binding",
            ));
        }
        if let (Some((k1, _)), Some((k2, _))) = (&existing_chat, &existing_core) {
            if k1 != k2 {
                return Err(conflict(
                    "binding_conflict",
                    "chat and core thread are already bound to different entries",
                ));
            }
        }
        if existing_chat.is_none() && existing_core.is_some() {
            return Err(conflict(
                "binding_conflict",
                "core thread is already bound to a different chat",
            ));
        }

        let current_entry = existing_chat.as_ref().map(|(_, e)| e);
        if current_entry.is_some_and(|e| e.sending.is_some()) {
            return Err(conflict(
                "response_pending_unknown",
                "chat has an unresolved pending transmission; observe before rebinding",
            ));
        }
        if let Some(existing_tid) = current_entry.and_then(|e| e.core_thread_id.as_deref()) {
            if existing_tid != new_core {
                return Err(conflict(
                    "binding_conflict",
                    "chat is already bound to a different Core thread",
                ));
            }
            if expected_account != live_account
                || expected_project != live_project
                || (expected_head.is_some() && expected_head != live_head)
            {
                return Err(conflict(
                    "binding_precondition_failed",
                    "binding state or conversation head changed since last read",
                ));
            }
            return Ok(current_entry.unwrap().clone());
        }

        // Precondition verification (returns 409 on stale client view or conflicting Core UUID).
        if expected_account != live_account
            || expected_project != live_project
            || expected_head != live_head
            || expected_core.is_some()
        {
            return Err(conflict(
                "binding_precondition_failed",
                "binding state or conversation head changed since last read",
            ));
        }

        let mut next = current_entry.cloned().unwrap_or_default();
        let key = match existing_chat {
            Some((key, _)) => key,
            None => {
                let key = format!("session:{new_core}");
                if guard.iter().any(|(k, _)| k == &key) {
                    return Err(conflict(
                        "binding_conflict",
                        "Core session row already belongs to another binding",
                    ));
                }
                key
            }
        };
        if self
            .active
            .lock()
            .map_err(|_| {
                ProviderError::internal("response_thread_map_lock", "thread lease lock poisoned")
            })?
            .contains(&key)
        {
            return Err(conflict(
                "response_thread_busy",
                "cannot change an active Core session binding",
            ));
        }
        self.check_key_health(&key)?;
        next.chat_id = chat_id.to_owned();
        next.account_id = live_account
            .map(str::to_owned)
            .or_else(|| next.account_id.clone());
        next.project_id = live_project.map(str::to_owned);
        next.core_thread_id = Some(new_core.to_owned());
        if next.native.is_none() {
            next.native = Some(ThreadBinding {
                response_id: String::new(),
                remote_head: live_head.map(str::to_owned),
                user_message_id: None,
                parent_message_id: None,
                fresh_chat: false,
                request_input_len: 0,
                request_input_sha256: [0; 32],
                output_unavailable: false,
            });
        }
        self.persist_locked(&mut guard, &key, Some(next.clone()), |path| {
            File::open(path)?.sync_all()
        })?;
        Ok(next)
    }

    /// This owner's current persisted binding projection, not the MCP receipt
    /// store, remote AppHost, or native generation inventory.
    pub(crate) fn pending_counts(&self) -> Result<Value> {
        let lock_error = || {
            ProviderError::internal(
                "response_thread_map_lock",
                "binding snapshot is unavailable",
            )
        };
        let entries = self.entries.lock().map_err(|_| lock_error())?;
        let mut sending = 0;
        let mut admitted = 0;
        let mut project_creation = 0;
        for (_, entry) in entries.iter() {
            if let Some(pending) = &entry.sending {
                sending += 1;
                admitted += usize::from(pending.admitted);
            }
            project_creation += usize::from(entry.project_creation.is_some());
        }
        let corrupt = self.corrupt_hashes.lock().map_err(|_| lock_error())?.len();
        Ok(
            json!({"pending_sends":sending,"admitted_pending_sends":admitted,
            "pending_project_creations":project_creation,"unclassified_rows":corrupt}),
        )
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
            let bindings_dir = state_dir.join("bindings");
            if !bindings_dir.exists() {
                fs::DirBuilder::new().mode(0o700).create(&bindings_dir)?;
            }
            check_private_dir(&bindings_dir)?;

            let mut entries = VecDeque::new();
            let mut corrupt_hashes = HashSet::new();
            let mut total_bytes = 0usize;

            let mut files: Vec<_> = fs::read_dir(&bindings_dir)?
                .collect::<io::Result<Vec<_>>>()?
                .into_iter()
                .filter(|de| {
                    de.file_name()
                        .to_str()
                        .is_some_and(|n| !n.starts_with('.') && n.ends_with(".json"))
                })
                .collect();
            files.sort_by_key(|de| de.file_name());
            if files.len() > MAX_RESPONSE_THREADS {
                return Err(io::Error::other(
                    "binding directory exceeds row capacity; no rows discarded",
                ));
            }
            if files.iter().try_fold(0u64, |sum, de| {
                de.metadata().map(|m| sum.saturating_add(m.len()))
            })? > MAX_TOTAL_BYTES as u64
            {
                return Err(io::Error::other(
                    "binding directory exceeds byte capacity; no rows discarded",
                ));
            }

            for de in files {
                let path = de.path();
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_owned();
                let mut load_row = || -> io::Result<RowFile> {
                    let file = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                        .open(&path)?;
                    check_private_file(&file)?;
                    let mut data = Vec::new();
                    file.take((MAX_PROJECT_INTENT_BYTES + 1) as u64)
                        .read_to_end(&mut data)?;
                    if data.len() > MAX_PROJECT_INTENT_BYTES
                        || total_bytes + data.len() > MAX_TOTAL_BYTES
                    {
                        return Err(io::Error::other("binding row exceeds size budget"));
                    }
                    let row: RowFile = serde_json::from_slice(&data).map_err(io::Error::other)?;
                    row.check_schema()?;
                    if sha256_hex(row.key.as_bytes()) != stem {
                        return Err(io::Error::other("binding key hash mismatch"));
                    }
                    if data.len() > row_byte_limit(&row.key)
                        || row.key.starts_with(PROJECT_KEY_PREFIX)
                            != row.entry.project_creation.is_some()
                    {
                        return Err(io::Error::other("invalid binding row"));
                    }
                    total_bytes += data.len();
                    Ok(row)
                };
                match load_row() {
                    Ok(row) => {
                        if !row.entry.chat_id.is_empty()
                            || row.entry.sending.is_some()
                            || row.entry.project_creation.is_some()
                        {
                            if entries.iter().any(|(_, entry): &(String, ThreadEntry)| {
                                row.entry.conflicts_with(entry)
                            }) {
                                return Err(io::Error::other(
                                    "conflicting stored chat/Core bindings",
                                ));
                            }
                            entries.push_back((row.key, row.entry));
                        }
                    }
                    Err(err) => {
                        eprintln!("provider: isolating corrupt binding row {stem}: {err}");
                        corrupt_hashes.insert(stem);
                    }
                }
            }
            Ok(Self {
                entries: Mutex::new(entries),
                corrupt_hashes: Mutex::new(corrupt_hashes),
                store: Some(RowStore { bindings_dir, lock }),
                ..Self::default()
            })
        };
        open().map_err(|err| ProviderError::internal("response_thread_map_open", err.to_string()))
    }

    // Serialize explicit creation and lookup/create for the same name. Explicit
    // Control creation is unconditional; only lookup/create requires absence.
    async fn project_name_guard(&self, name: &str) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        let lower = name.trim().to_ascii_lowercase();
        let name_lock = {
            let mut locks = self.project_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            if !locks.contains_key(&lower) && locks.len() >= 256 {
                return Err(ProviderError::unavailable(
                    "project_lock_table_full",
                    "too many active project lookups",
                ));
            }
            Arc::clone(
                locks
                    .entry(lower)
                    .or_insert_with(|| Arc::new(AsyncMutex::default())),
            )
        };
        Ok(name_lock.lock_owned().await)
    }

    pub async fn create_project(
        &self,
        driver: &Arc<dyn DriverBackend>,
        params: Value,
    ) -> Result<Value> {
        let _guard = self
            .project_name_guard(params["name"].as_str().unwrap_or_default())
            .await?;
        driver.create_project(params).await
    }

    /// Resolve once within a verified account. Every subsequent page, create
    /// and turn carries the original pin; no absence can be inferred from an
    /// incomplete page or an uncertain response.
    pub async fn resolve_project_by_name(
        &self,
        driver: &Arc<dyn DriverBackend>,
        name: &str,
        memory_scope: Option<&str>,
    ) -> Result<(String, String)> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return Err(ProviderError::bad_request(
                "invalid_project_name",
                "invalid project name",
            ));
        }
        let _guard = self.project_name_guard(trimmed).await?;
        let (account, projects) = Self::list_project_names(driver, None).await?;
        let key = format!(
            "{PROJECT_KEY_PREFIX}{account}\0{}",
            trimmed.to_ascii_lowercase()
        );
        let clear = || self.update_key(&key, |_| Ok(None), |dir| File::open(dir)?.sync_all());
        let unknown = |detail: &str| {
            ProviderError::unavailable(
                "project_create_unknown",
                format!("{detail}; resolve the original project or specify project_id explicitly"),
            )
        };
        self.check_key_health(&key)?;
        if let Some(pending) = self.get(&key).and_then(|entry| entry.project_creation) {
            let id = pending
                .observed_id(&projects)
                .ok_or_else(|| unknown("the original project creation has no verified outcome"))?;
            clear()?;
            return Ok((id.to_owned(), account));
        }
        if let Some(id) = matching_project(&projects, trimmed)? {
            return Ok((id.to_owned(), account));
        }
        let pending = UnresolvedCreation {
            name: trimmed.to_owned(),
            prior_ids: projects.keys().cloned().collect(),
        };
        self.update_key(
            &key,
            |_| {
                Ok(Some(ThreadEntry {
                    project_creation: Some(pending.clone()),
                    ..ThreadEntry::default()
                }))
            },
            |dir| File::open(dir)?.sync_all(),
        )?;
        let created = match driver
            .create_project(json!({"name":trimmed,"instructions":"","memory_scope":memory_scope,"expected_account_id":account}))
            .await
        {
            Ok(created) => created,
            Err(error) => {
                clear()?;
                return Err(error);
            }
        };
        let creation = if created["state"] == "ok" {
            let unknown = |detail: String| {
                unknown(&detail)
                    .with_retry_after(created["retry_after"].as_str().map(str::to_owned))
            };
            project_account(&created, Some(&account))
                .map_err(|error| unknown(error.to_string()))
                .and_then(|_| {
                    created["project_id"]
                        .as_str()
                        .filter(|id| {
                            crate::control::is_safe_control_id(id) && !projects.contains_key(*id)
                        })
                        .filter(|_| {
                            created["name"].is_null()
                                || created["name"]
                                    .as_str()
                                    .is_some_and(|name| name.trim() == trimmed)
                        })
                        .ok_or_else(|| {
                            unknown(
                                "ChatGPT returned an invalid or contradictory project identity"
                                    .to_owned(),
                            )
                        })
                })
        } else {
            Err(project_driver_error(
                &created,
                "project creation before generation",
            ))
        };
        match creation {
            Ok(id) => {
                clear()?;
                Ok((id.to_owned(), account))
            }
            Err(error) if error.code == "project_create_unknown" => {
                if let Ok((_, observed)) = Self::list_project_names(driver, Some(&account)).await {
                    if let Some(id) = pending.observed_id(&observed) {
                        clear()?;
                        return Ok((id.to_owned(), account));
                    }
                }
                Err(error)
            }
            Err(error) => {
                clear()?;
                Err(error)
            }
        }
    }

    async fn list_project_names(
        driver: &Arc<dyn DriverBackend>,
        account: Option<&str>,
    ) -> Result<(String, HashMap<String, String>)> {
        let mut cursor: Option<String> = None;
        let mut account = account.map(str::to_owned);
        let mut seen_cursors = HashSet::new();
        let mut projects: HashMap<String, String> = HashMap::new();
        for _ in 0..8 {
            let res = driver
                .list_projects(json!({"cursor":cursor,"expected_account_id":account}))
                .await?;
            if res["state"] != "ok" {
                return Err(project_driver_error(
                    &res,
                    "project lookup before generation",
                ));
            }
            let pin = project_account(&res, account.as_deref())?;
            account = Some(pin);
            let invalid = |detail| {
                ProviderError::unavailable("project_list_invalid", detail)
                    .with_retry_after(res["retry_after"].as_str().map(str::to_owned))
            };
            let arr = res["projects"]
                .as_array()
                .ok_or_else(|| invalid("missing project list"))?;
            for project in arr {
                let pid = project
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| crate::control::is_safe_control_id(id));
                let pname = project
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|n| !n.is_empty());
                let (Some(pid), Some(pname)) = (pid, pname) else {
                    return Err(invalid("invalid project identity"));
                };
                if projects
                    .insert(pid.to_owned(), pname.to_owned())
                    .is_some_and(|old| old != pname)
                {
                    return Err(ProviderError::unavailable(
                        "project_list_invalid",
                        "project identity changed during pagination",
                    ));
                }
            }
            cursor = match res.get("next_cursor") {
                Some(Value::Null) => None,
                Some(Value::String(c)) if !c.trim().is_empty() => Some(c.clone()),
                _ => return Err(invalid("invalid project page cursor")),
            };
            let Some(next) = &cursor else { break };
            if !seen_cursors.insert(next.clone()) {
                return Err(ProviderError::unavailable(
                    "project_list_invalid",
                    "project list cursor repeated",
                ));
            }
        }
        if cursor.is_some() {
            return Err(ProviderError::unavailable(
                "project_list_truncated",
                "project list exceeded pagination bound; specify project_id explicitly",
            ));
        }
        Ok((
            account.expect("successful first page has a verified account"),
            projects,
        ))
    }

    #[cfg(test)]
    pub fn record(&self, entries: impl IntoIterator<Item = (String, ThreadEntry)>) -> Result<()> {
        for (key, entry) in entries {
            self.update_key(
                &key,
                |_| Ok(Some(entry)),
                |path| File::open(path)?.sync_all(),
            )?;
        }
        Ok(())
    }

    pub fn update_key(
        &self,
        key: &str,
        change: impl FnOnce(Option<&ThreadEntry>) -> Result<Option<ThreadEntry>>,
        sync_directory: impl Fn(&Path) -> io::Result<()>,
    ) -> Result<()> {
        self.check_key_health(key)?;
        let mut guard = self.entries.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_write", "thread map lock poisoned")
        })?;
        self.check_key_health(key)?;
        let existing_pos = guard.iter().position(|(k, _)| k == key);
        let existing = existing_pos.map(|i| &guard[i].1);
        let next_entry = change(existing)?;
        if next_entry.as_ref() == existing {
            return Ok(());
        }
        self.persist_locked(&mut guard, key, next_entry, sync_directory)
    }

    fn persist_locked(
        &self,
        guard: &mut VecDeque<(String, ThreadEntry)>,
        key: &str,
        next_entry: Option<ThreadEntry>,
        sync_directory: impl Fn(&Path) -> io::Result<()>,
    ) -> Result<()> {
        self.check_key_health(key)?;
        let existing_pos = guard.iter().position(|(k, _)| k == key);
        if next_entry.as_ref().is_some_and(|next| {
            guard
                .iter()
                .any(|(k, entry)| k != key && next.conflicts_with(entry))
        }) {
            return Err(conflict(
                "binding_conflict",
                "chat or Core identity belongs to another binding or unresolved submission",
            ));
        }
        // Evict oldest settled non-pending, non-active one-shot (`response:`) entry if at capacity.
        let (other_rows, mut other_bytes) = match &self.store {
            Some(store) => row_usage(&store.bindings_dir, key).map_err(|err| {
                ProviderError::internal("response_thread_map_write", err.to_string())
            })?,
            None => (guard.len() - usize::from(existing_pos.is_some()), 0),
        };
        let mut evict_pos: Option<usize> = None;
        if next_entry.is_some() && other_rows >= MAX_RESPONSE_THREADS {
            let active = self.active.lock().ok();
            let pos = guard.iter().position(|(k, e)| {
                k != key
                    && e.sending.is_none()
                    && e.core_thread_id.is_none()
                    && !active.as_ref().is_some_and(|a| a.contains(k))
                    && k.starts_with("response:")
            });
            let Some(pos) = pos else {
                return Err(ProviderError::unavailable(
                    "response_thread_map_full",
                    "all session slots are persistent, active, or pending",
                ));
            };
            evict_pos = Some(pos);
        }

        // Evict only a disposable row, durably BEFORE adding a new row.
        // A crash may leave one fewer disposable binding, never 257 rows
        // from which the loader might silently choose the wrong 256.
        if let Some(pos) = evict_pos {
            if let Some(store) = &self.store {
                remove_row_file(&store.bindings_dir, &guard[pos].0)?;
            }
            guard.remove(pos);
            if let Some(store) = &self.store {
                sync_directory(&store.bindings_dir).map_err(|err| {
                    ProviderError::internal("response_thread_map_sync", err.to_string())
                })?;
                let (count, bytes) = row_usage(&store.bindings_dir, key).map_err(|err| {
                    ProviderError::internal("response_thread_map_write", err.to_string())
                })?;
                if count >= MAX_RESPONSE_THREADS {
                    return Err(ProviderError::unavailable(
                        "response_thread_map_full",
                        "binding directory exceeds row budget",
                    ));
                }
                other_bytes = bytes;
            }
        }

        if let Some(store) = &self.store {
            if let Some(entry) = &next_entry {
                if other_bytes.saturating_add(serialized_row_size(key, entry)) > MAX_TOTAL_BYTES {
                    return Err(ProviderError::unavailable(
                        "response_thread_map_full",
                        "binding directory exceeds 1 MiB budget",
                    ));
                }
                write_row_atomic(&store.bindings_dir, key, entry)?;
            } else {
                remove_row_file(&store.bindings_dir, key)?;
            }
        }

        if let Some(pos) = guard.iter().position(|(k, _)| k == key) {
            guard.remove(pos);
        }
        if let Some(entry) = next_entry {
            guard.push_back((key.to_owned(), entry));
        }
        if let Some(store) = &self.store {
            if let Err(err) = sync_directory(&store.bindings_dir) {
                // The rename/removal already occurred. Reflect that state
                // but fence this key with the existing unhealthy-row set;
                // an identical retry must not bypass the failed fsync.
                self.corrupt_hashes
                    .lock()
                    .map_err(|_| {
                        ProviderError::internal(
                            "response_thread_map_lock",
                            "row health lock poisoned",
                        )
                    })?
                    .insert(sha256_hex(key.as_bytes()));
                return Err(ProviderError::internal(
                    "response_thread_map_sync",
                    err.to_string(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_row_requires_canonical_schema() {
        let row = RowFile::current("session:fixture", &ThreadEntry::default());
        let current = serde_json::to_value(&row).unwrap();
        assert_eq!(current["schema"], THREAD_SCHEMA);
        let parse = |v: Value| -> bool {
            serde_json::from_value::<RowFile>(v).is_ok_and(|row| row.check_schema().is_ok())
        };
        assert!(parse(current.clone()));
        for value in [json!("foreign"), json!(null), json!(4)] {
            let mut bad = current.clone();
            bad["schema"] = value;
            assert!(!parse(bad));
        }
        let mut extra = current.clone();
        extra["unexpected"] = json!(true);
        assert!(!parse(extra));
        let mut absent = current;
        absent.as_object_mut().unwrap().remove("schema");
        assert!(!parse(absent));
    }

    #[test]
    fn unsuccessful_handoff_preserves_binding_without_a_destination() {
        for outcome in ["stopped", "failed"] {
            let store = Arc::new(ResponseThreadMap::default());
            store
                .bind_chat_conditional(
                    "old-chat",
                    Some("account"),
                    None,
                    Some("old-head"),
                    Some("account"),
                    None,
                    Some("old-head"),
                    None,
                    "core",
                )
                .unwrap();
            let key = store.core_key("core").unwrap();
            let lease = store.lease(&key).unwrap();
            let old = lease.entry().unwrap();
            lease
                .mark_sending(PendingSend {
                    lane_id: "handoff".into(),
                    user_message_id: Some("user".into()),
                    account_id: Some("account".into()),
                    core_thread_id: Some("core".into()),
                    handoff_window: Some(1),
                    ..Default::default()
                })
                .unwrap();
            let mut identity = DispatchIdentity {
                account_id: "account".into(),
                project_id: None,
                chat_id: None,
                user_message_id: "user".into(),
                parent_message_id: "parent".into(),
            };
            lease.refine_identity("handoff", &identity).unwrap();
            identity.chat_id = Some("new-chat".into());
            lease.refine_identity("handoff", &identity).unwrap();
            let mut result = serde_json::to_value(identity).unwrap();
            result["state"] = serde_json::json!(outcome);
            result["lane_id"] = serde_json::json!("handoff");
            let mut after = lease.commit_pending("handoff", &result, None).unwrap();
            let receipt = after.handoff.take().unwrap();
            assert_eq!(receipt.lane, "handoff");
            assert_eq!(receipt.window, 1);
            assert_eq!(
                serde_json::to_value(receipt).unwrap()["chat_id"],
                Value::Null
            );
            assert_eq!(after, old);
        }
    }

    #[test]
    fn one_binding_claims_both_pending_and_committed_identities_before_dispatch() {
        use serde_json::json;
        let store = Arc::new(ResponseThreadMap::default());
        let first = store.lease("session:first").unwrap();
        let other = store.lease("session:other").unwrap();
        assert!(store.lease("session:first").is_err());
        let pending = |lane: &str, chat: Option<&str>, core: &str| PendingSend {
            lane_id: lane.into(),
            chat_id: chat.map(str::to_owned),
            core_thread_id: Some(core.into()),
            account_id: Some("account".into()),
            user_message_id: Some(format!("user-{lane}")),
            ..PendingSend::default()
        };
        let identity = |lane: &str, chat: Option<&str>| DispatchIdentity {
            account_id: "account".into(),
            project_id: None,
            chat_id: chat.map(str::to_owned),
            user_message_id: format!("user-{lane}"),
            parent_message_id: "parent".into(),
        };
        let terminal = |lane: &str, id: &DispatchIdentity| {
            let mut value = serde_json::to_value(id).unwrap();
            value["state"] = json!("settled");
            value["lane_id"] = json!(lane);
            value
        };
        first
            .mark_sending(pending("one", Some("old-chat"), "core-one"))
            .unwrap();
        assert_eq!(store.core_key("core-one").as_deref(), Some("session:first"));
        assert!(other
            .mark_sending(pending("two", Some("old-chat"), "core-two"))
            .is_err());
        assert!(other
            .mark_sending(pending("two", Some("different-chat"), "core-one"))
            .is_err());
        let old = identity("one", Some("old-chat"));
        first.refine_identity("one", &old).unwrap();
        first
            .commit_pending("one", &terminal("one", &old), None)
            .unwrap();

        first
            .mark_sending(pending("next", None, "core-one"))
            .unwrap();
        first
            .refine_identity("next", &identity("next", None))
            .unwrap();
        let new = identity("next", Some("new-chat"));
        first.refine_identity("next", &new).unwrap();
        assert!(other
            .mark_sending(pending("two", Some("old-chat"), "core-two"))
            .is_err());
        assert!(other
            .mark_sending(pending("two", Some("new-chat"), "core-two"))
            .is_err());
        assert!(other.entry().is_none());
        first
            .commit_pending("next", &terminal("next", &new), None)
            .unwrap();
        other
            .mark_sending(pending("two", Some("old-chat"), "core-two"))
            .unwrap();
        assert!(store
            .bind_chat_conditional(
                "third-chat",
                Some("account"),
                None,
                Some("head"),
                Some("account"),
                None,
                Some("head"),
                None,
                "other"
            )
            .is_err());
    }

    #[test]
    fn explicit_attachment_cannot_overwrite_a_reserved_core_row() {
        let store = Arc::new(ResponseThreadMap::default());
        let lease = store.lease("session:core").unwrap();
        assert!(store
            .bind_chat_conditional(
                "chat",
                Some("account"),
                None,
                Some("head"),
                Some("account"),
                None,
                Some("head"),
                None,
                "core"
            )
            .is_err());
        assert!(lease.entry().is_none());
        drop(lease);
        assert!(store
            .bind_chat_conditional(
                "chat",
                Some("account"),
                None,
                Some("head"),
                Some("account"),
                None,
                Some("head"),
                None,
                "core"
            )
            .is_ok());
    }

    #[test]
    fn capacity_evicts_only_unbound_one_shots_not_core_bindings() {
        let store = Arc::new(ResponseThreadMap::default());
        let rows = (0..MAX_RESPONSE_THREADS).map(|n| {
            (
                format!("response:{n}"),
                ThreadEntry {
                    chat_id: format!("chat-{n}"),
                    core_thread_id: (n != 1).then(|| format!("core-{n}")),
                    ..ThreadEntry::default()
                },
            )
        });
        store.record(rows).unwrap();
        let lease = store.lease("response:new").unwrap();
        lease
            .mark_sending(PendingSend {
                lane_id: "new".into(),
                ..PendingSend::default()
            })
            .unwrap();
        assert!(store.get("response:0").is_some());
        assert!(store.get("response:1").is_none());
        assert!(lease.entry().unwrap().sending.is_some());
    }

    #[test]
    fn persistent_capacity_removes_only_disposable_row_before_insert_and_refuses_oversize_image() {
        let root = std::env::temp_dir().join(format!("cgp-capacity-{}", random_hex(8).unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let store = ResponseThreadMap::open(&root).unwrap();
        let dir = root.join("bindings");
        let keys = (0..MAX_RESPONSE_THREADS)
            .map(|n| format!("response:slot-{n}"))
            .collect::<Vec<_>>();
        for (n, key) in keys.iter().enumerate() {
            store
                .record([(
                    key.clone(),
                    ThreadEntry {
                        chat_id: format!("chat-{n}"),
                        core_thread_id: (n != 1).then(|| format!("core-{n}")),
                        ..Default::default()
                    },
                )])
                .unwrap();
        }
        let new = ThreadEntry {
            chat_id: "new-chat".into(),
            core_thread_id: Some("new-core".into()),
            ..Default::default()
        };
        let syncs = std::cell::Cell::new(0);
        store
            .update_key(
                "session:new",
                |_| Ok(Some(new.clone())),
                |path| {
                    let n = syncs.get();
                    syncs.set(n + 1);
                    let (count, _) = row_usage(path, "").unwrap();
                    assert_eq!(
                        count,
                        if n == 0 {
                            MAX_RESPONSE_THREADS - 1
                        } else {
                            MAX_RESPONSE_THREADS
                        }
                    );
                    File::open(path)?.sync_all()
                },
            )
            .unwrap();
        assert_eq!(syncs.get(), 2);
        assert!(store.get(&keys[1]).is_none());
        assert_eq!(store.core_key("core-0").as_deref(), Some(keys[0].as_str()));
        drop(store);
        let store = ResponseThreadMap::open(&root).unwrap();
        assert_eq!(store.core_key("new-core").as_deref(), Some("session:new"));
        assert_eq!(store.entries.lock().unwrap().len(), MAX_RESPONSE_THREADS);
        drop(store);
        // Reproduce the old crash image: it must not silently discard any row.
        write_row_atomic(
            &dir,
            "response:extra",
            &ThreadEntry {
                chat_id: "extra-chat".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(ResponseThreadMap::open(&root).is_err());
        assert_eq!(row_usage(&dir, "").unwrap().0, MAX_RESPONSE_THREADS + 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn row_owner_drop_releases_lock_even_with_retained_file_description() {
        let root = std::env::temp_dir().join(format!("cgp-row-owner-{}", random_hex(8).unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let store = ResponseThreadMap::open(&root).unwrap();
        let retained = store.store.as_ref().unwrap().lock.try_clone().unwrap();
        assert!(ResponseThreadMap::open(&root).is_err());
        drop(store);
        let reopened = ResponseThreadMap::open(&root).unwrap();
        assert!(ResponseThreadMap::open(&root).is_err());
        drop(retained);
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
    }
}
