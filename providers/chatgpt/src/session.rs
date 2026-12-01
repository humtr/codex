//! Lightweight persistent per-session store (`bindings/<sha256(key)>.json`),
//! per-session single-flight leasing, pending-send boundary, account-scoped
//! project cache, and active MCP connector cache.

use crate::config::random_hex;
use crate::driver::DriverBackend;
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
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

pub const MAX_RESPONSE_THREADS: usize = 256;
pub const THREAD_SCHEMA_VERSION: u32 = 4;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_TOTAL_BYTES: usize = 1_048_576;
const CONNECTOR_CACHE_TTL: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub requested_model: String,
    #[serde(default)]
    pub requested_effort: Option<String>,
    pub wire_model: String,
    #[serde(default)]
    pub wire_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSend {
    pub lane_id: String,
    #[serde(default)]
    pub user_message_id: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub input_len: usize,
    #[serde(default)]
    pub input_sha256: [u8; 32],
    #[serde(default)]
    pub choice: Option<Choice>,
}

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
    #[serde(default)]
    pub compact_summary_sha256: Option<[u8; 32]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ThreadEntry {
    pub chat_id: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub core_thread_id: Option<String>,
    #[serde(default)]
    pub choice: Option<Choice>,
    #[serde(default)]
    pub remote_observed_head: Option<String>,
    #[serde(default)]
    pub input_len: usize,
    #[serde(default)]
    pub prefix_sha256: [u8; 32],
    #[serde(default)]
    pub native: Option<ThreadBinding>,
    #[serde(default)]
    pub sending: Option<PendingSend>,
}

#[derive(Serialize, Deserialize)]
struct RowFile {
    schema_version: u32,
    key: String,
    entry: ThreadEntry,
}

#[derive(Default)]
struct ProjectCache {
    by_account_lower_name: HashMap<(String, String), String>,
}

#[derive(Default)]
struct ConnectorCache {
    fetched_at: Option<Instant>,
    names: Vec<String>,
}

struct RowStore {
    bindings_dir: PathBuf,
    _lock: File,
}

#[derive(Default)]
pub struct ResponseThreadMap {
    entries: Mutex<VecDeque<(String, ThreadEntry)>>,
    corrupt_hashes: Mutex<HashSet<String>>,
    active: Mutex<HashSet<String>>,
    projects: Mutex<ProjectCache>,
    project_locks: AsyncMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    connectors: Mutex<ConnectorCache>,
    connector_lock: AsyncMutex<()>,
    store: Option<RowStore>,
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

fn write_row_atomic(
    bindings_dir: &Path,
    key: &str,
    entry: &ThreadEntry,
    sync_directory: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<()> {
    let bytes = serde_json::to_vec(&RowFile {
        schema_version: THREAD_SCHEMA_VERSION,
        key: key.to_owned(),
        entry: entry.clone(),
    })
    .map_err(|err| ProviderError::internal("response_thread_map_write", err.to_string()))?;
    if bytes.len() > MAX_ROW_BYTES {
        return Err(ProviderError::unavailable(
            "response_thread_row_too_large",
            "session binding row exceeds 16 KiB limit",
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
    sync_directory(bindings_dir)
        .map_err(|err| ProviderError::internal("response_thread_map_sync", err.to_string()))
}

fn conflict(code: &'static str, detail: impl Into<String>) -> ProviderError {
    let mut err = ProviderError::bad_request(code, detail);
    err.status = axum::http::StatusCode::CONFLICT;
    err
}

fn serialized_row_size(key: &str, entry: &ThreadEntry) -> usize {
    serde_json::to_vec(&RowFile {
        schema_version: THREAD_SCHEMA_VERSION,
        key: key.to_owned(),
        entry: entry.clone(),
    })
    .map(|b| b.len())
    .unwrap_or(MAX_ROW_BYTES + 1)
}

fn total_row_bytes(bindings_dir: &Path, exclude_key: Option<&str>) -> usize {
    let exclude_name = exclude_key.map(|k| format!("{}.json", sha256_hex(k.as_bytes())));
    fs::read_dir(bindings_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|de| {
            de.file_name().to_str().is_some_and(|n| {
                !n.starts_with('.') && n.ends_with(".json") && exclude_name.as_deref() != Some(n)
            })
        })
        .filter_map(|de| de.metadata().ok().map(|m| m.len() as usize))
        .sum()
}

fn remove_row_file(bindings_dir: &Path, key: &str) {
    let path = bindings_dir.join(format!("{}.json", sha256_hex(key.as_bytes())));
    let _ = fs::remove_file(path);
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

    pub fn find_by_core_thread(&self, core_thread_id: &str) -> Option<(String, ThreadEntry)> {
        let guard = self.entries.lock().ok()?;
        guard
            .iter()
            .rev()
            .find(|(_, e)| e.core_thread_id.as_deref() == Some(core_thread_id))
            .cloned()
    }

    /// Conditionally bind or update `(chat_id, core_thread_id, choice)` in one atomic check.
    /// Idempotent when target state already matches; returns 409 on conflict, pending send, or stale expected state.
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
        expected_choice: Option<&Choice>,
        new_core: Option<String>,
        new_choice: Option<Choice>,
    ) -> Result<ThreadEntry> {
        let existing_chat = self.find_by_chat(live_account, chat_id);
        let existing_core = new_core
            .as_deref()
            .and_then(|cid| self.find_by_core_thread(cid));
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

        // Idempotent no-op if already bound to the exact requested pair & choice.
        if let Some(cur) = current_entry {
            if cur.chat_id == chat_id
                && cur.core_thread_id == new_core
                && (new_choice.is_none() || cur.choice == new_choice)
                && (expected_head.is_none() || expected_head == live_head)
            {
                return Ok(cur.clone());
            }
        }

        // Precondition verification (returns 409 on stale client view or conflicting Core UUID).
        if expected_account != live_account
            || expected_project != live_project
            || expected_head != live_head
            || expected_core != current_entry.and_then(|e| e.core_thread_id.as_deref())
            || expected_choice != current_entry.and_then(|e| e.choice.as_ref())
        {
            return Err(conflict(
                "binding_precondition_failed",
                "binding state or conversation head changed since last read",
            ));
        }

        let mut next = current_entry.cloned().unwrap_or_default();
        let key = if let Some((k, _)) = existing_chat {
            k
        } else if let Some(ref cid) = new_core {
            format!("session:{cid}")
        } else {
            format!("chat:{}:{chat_id}", live_account.unwrap_or(""))
        };
        next.chat_id = chat_id.to_owned();
        next.account_id = live_account
            .map(str::to_owned)
            .or_else(|| next.account_id.clone());
        next.project_id = live_project.map(str::to_owned);
        next.core_thread_id = new_core;
        if let Some(ch) = new_choice {
            next.choice = Some(ch);
        }
        next.remote_observed_head = live_head.map(str::to_owned);
        if next.native.is_none() {
            next.native = Some(ThreadBinding {
                response_id: String::new(),
                remote_head: live_head.map(str::to_owned),
                request_input_len: 0,
                request_input_sha256: [0; 32],
                output_unavailable: false,
                compact_summary_sha256: None,
            });
        }
        self.record([(key, next.clone())])?;
        Ok(next)
    }

    /// Advance remote observed head & choice after a settled `/control/send` without
    /// clobbering Core's `native.remote_head` (`seen_head`) or `input_len`/`prefix_sha256`.
    pub fn advance_control_send(
        &self,
        account_id: Option<&str>,
        chat_id: &str,
        remote_head: Option<&str>,
        choice: Option<Choice>,
    ) {
        let Some((key, _)) = self.find_by_chat(account_id, chat_id) else {
            return;
        };
        let _ = self.update_key(
            &key,
            |existing| {
                let Some(mut entry) = existing.cloned() else {
                    return Ok(None);
                };
                if let Some(h) = remote_head.filter(|s| !s.is_empty() && s.len() <= 256) {
                    entry.remote_observed_head = Some(h.to_owned());
                }
                if let Some(ch) = choice {
                    entry.choice = Some(ch);
                }
                Ok(Some(entry))
            },
            |path| File::open(path)?.sync_all(),
        );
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
                .filter_map(|res| res.ok())
                .filter(|de| {
                    de.file_name()
                        .to_str()
                        .is_some_and(|n| !n.starts_with('.') && n.ends_with(".json"))
                })
                .collect();
            files.sort_by_key(|de| de.file_name());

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
                    file.take((MAX_ROW_BYTES + 1) as u64)
                        .read_to_end(&mut data)?;
                    if data.len() > MAX_ROW_BYTES || total_bytes + data.len() > MAX_TOTAL_BYTES {
                        return Err(io::Error::other("binding row exceeds size budget"));
                    }
                    let row: RowFile = serde_json::from_slice(&data).map_err(io::Error::other)?;
                    if row.schema_version != THREAD_SCHEMA_VERSION {
                        return Err(io::Error::other("unsupported binding schema version"));
                    }
                    if sha256_hex(row.key.as_bytes()) != stem {
                        return Err(io::Error::other("binding key hash mismatch"));
                    }
                    total_bytes += data.len();
                    Ok(row)
                };
                match load_row() {
                    Ok(row) => {
                        if (!row.entry.chat_id.is_empty() || row.entry.sending.is_some())
                            && entries.len() < MAX_RESPONSE_THREADS
                        {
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
                store: Some(RowStore {
                    bindings_dir,
                    _lock: lock,
                }),
                ..Self::default()
            })
        };
        open().map_err(|err| ProviderError::internal("response_thread_map_open", err.to_string()))
    }

    /// Persist a pending-send marker before dispatching to AppHost.
    pub fn mark_sending(&self, key: &str, pending: PendingSend) -> Result<()> {
        self.check_key_health(key)?;
        self.update_key(
            key,
            |existing| {
                let mut entry = existing.cloned().unwrap_or_default();
                if let Some(prev) = &entry.sending {
                    if prev.lane_id != pending.lane_id {
                        return Err(ProviderError::unavailable(
                            "response_pending_unknown",
                            "previous transmission on this session is unresolved; inspect remote chat before sending again",
                        ));
                    }
                }
                entry.sending = Some(pending);
                Ok(Some(entry))
            },
            |path| File::open(path)?.sync_all(),
        )
    }

    /// Clear a pending-send marker ONLY when pre-dispatch rejection is proven for the same lane.
    pub fn clear_sending(&self, key: &str, lane_id: &str) -> Result<()> {
        self.update_key(
            key,
            |existing| {
                let Some(mut entry) = existing.cloned() else {
                    return Ok(None);
                };
                if entry.sending.as_ref().is_some_and(|p| p.lane_id == lane_id) {
                    entry.sending = None;
                }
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

    /// Resolve a ChatGPT Project ID by name (account-scoped positive cache; returns Result so
    /// backend/list errors are never mistaken for "project does not exist").
    pub async fn resolve_project_by_name(
        &self,
        driver: &Arc<dyn DriverBackend>,
        name: &str,
        memory_scope: Option<&str>,
    ) -> Option<String> {
        self.resolve_project_by_name_scoped(driver, "", name, memory_scope)
            .await
            .ok()
            .flatten()
    }

    pub async fn resolve_project_by_name_scoped(
        &self,
        driver: &Arc<dyn DriverBackend>,
        account_scope: &str,
        name: &str,
        memory_scope: Option<&str>,
    ) -> Result<Option<String>> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return Ok(None);
        }
        let lower = trimmed.to_ascii_lowercase();
        let lock_key = format!("{account_scope}\0{lower}");
        let name_lock = {
            let mut locks = self.project_locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            if !locks.contains_key(&lock_key) && locks.len() >= 256 {
                return Err(ProviderError::unavailable(
                    "project_lock_table_full",
                    "too many concurrent project lookups",
                ));
            }
            Arc::clone(
                locks
                    .entry(lock_key)
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let _name_guard = name_lock.lock().await;
        if let Ok(guard) = self.projects.lock() {
            if let Some(id) = guard
                .by_account_lower_name
                .get(&(account_scope.to_owned(), trimmed.to_owned()))
            {
                return Ok(Some(id.clone()));
            }
        }
        let mut cursor: Option<String> = None;
        let mut exact_matched: Vec<String> = Vec::new();
        let mut ci_matched: Vec<String> = Vec::new();
        for _ in 0..8 {
            let mut req = json!({ "limit": 100 });
            if let Some(c) = &cursor {
                req["cursor"] = json!(c);
            }
            let res = driver.list_projects(req).await?;
            if res.get("state").and_then(Value::as_str) != Some("ok") {
                return Err(ProviderError::unavailable(
                    "project_lookup_unavailable",
                    "failed to list ChatGPT projects",
                ));
            }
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
                        .filter(|n| !n.is_empty());
                    if let (Some(pid), Some(pname)) = (pid, pname) {
                        if pname == trimmed && !exact_matched.iter().any(|m| m == pid) {
                            exact_matched.push(pid.to_owned());
                        }
                        if pname.to_ascii_lowercase() == lower
                            && !ci_matched.iter().any(|m| m == pid)
                        {
                            ci_matched.push(pid.to_owned());
                        }
                    }
                }
            }
            cursor = res
                .get("cursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        if exact_matched.len() == 1 {
            let pid = exact_matched.remove(0);
            if let Ok(mut guard) = self.projects.lock() {
                guard
                    .by_account_lower_name
                    .insert((account_scope.to_owned(), trimmed.to_owned()), pid.clone());
            }
            return Ok(Some(pid));
        }
        if exact_matched.len() > 1 || (exact_matched.is_empty() && ci_matched.len() > 1) {
            return Err(conflict(
                "project_name_ambiguous",
                "multiple ChatGPT projects share this name; specify project_id explicitly",
            ));
        }
        if exact_matched.is_empty() && ci_matched.len() == 1 {
            let pid = ci_matched.remove(0);
            if let Ok(mut guard) = self.projects.lock() {
                guard
                    .by_account_lower_name
                    .insert((account_scope.to_owned(), trimmed.to_owned()), pid.clone());
            }
            return Ok(Some(pid));
        }
        if cursor.is_some() {
            return Err(ProviderError::unavailable(
                "project_list_truncated",
                "project list exceeded pagination bound; specify project_id explicitly",
            ));
        }
        let mut req = json!({ "name": trimmed, "instructions": "" });
        if let Some(scope) = memory_scope {
            req["memory_scope"] = json!(scope);
        }
        let created = driver.create_project(req).await?;
        let pid = created
            .get("project_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ProviderError::unavailable(
                    "project_create_failed",
                    "ChatGPT did not return a project_id",
                )
            })?
            .to_owned();
        if let Ok(mut guard) = self.projects.lock() {
            guard
                .by_account_lower_name
                .insert((account_scope.to_owned(), trimmed.to_owned()), pid.clone());
        }
        Ok(Some(pid))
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
        sync_directory: impl FnOnce(&Path) -> io::Result<()>,
    ) -> Result<()> {
        self.check_key_health(key)?;
        let mut guard = self.entries.lock().map_err(|_| {
            ProviderError::internal("response_thread_map_write", "thread map lock poisoned")
        })?;
        let existing_pos = guard.iter().position(|(k, _)| k == key);
        let next_entry = change(existing_pos.map(|i| &guard[i].1))?;

        // Evict oldest settled non-pending, non-active one-shot (`response:`) entry if at capacity.
        let mut evict_pos: Option<usize> = None;
        if existing_pos.is_none() && next_entry.is_some() && guard.len() >= MAX_RESPONSE_THREADS {
            let active = self.active.lock().ok();
            let pos = guard.iter().position(|(k, e)| {
                e.sending.is_none()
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

        if let Some(store) = &self.store {
            if let Some(entry) = &next_entry {
                if total_row_bytes(&store.bindings_dir, Some(key)) + serialized_row_size(key, entry)
                    > MAX_TOTAL_BYTES
                {
                    return Err(ProviderError::unavailable(
                        "response_thread_map_full",
                        "binding directory exceeds 1 MiB budget",
                    ));
                }
                write_row_atomic(&store.bindings_dir, key, entry, sync_directory)?;
            } else {
                remove_row_file(&store.bindings_dir, key);
                sync_directory(&store.bindings_dir).map_err(|err| {
                    ProviderError::internal("response_thread_map_sync", err.to_string())
                })?;
            }
            if let Some(pos) = evict_pos {
                let evicted_key = guard[pos].0.clone();
                remove_row_file(&store.bindings_dir, &evicted_key);
            }
        }

        if let Some(pos) = evict_pos {
            guard.remove(pos);
        }
        if let Some(pos) = guard.iter().position(|(k, _)| k == key) {
            guard.remove(pos);
        }
        if let Some(entry) = next_entry {
            guard.push_back((key.to_owned(), entry));
        }
        Ok(())
    }
}
