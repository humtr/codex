//! Shared lightweight MCP server foundation for independent MCP workers:
//! `@TermuxShell`, `@TermuxCodex`, and `@TermuxChatGPT`.
//!
//! Provides:
//! - Explicit MCP tool annotations and per-tool `idempotency` hints.
//! - Disjoint `*_catalog` / `*_call` extension registry with self-correcting schema errors.
//! - Atomic `O_NOFOLLOW` + `fsync` `call_id` transport deduplication receipt store (`0700`/`0600`).
//! - Pure-Rust FIPS 180-4 SHA-256 and Base64 (zero extra crypto crates).
//! - Bounded newline-delimited MCP stdio JSON-RPC 2.0 server loop.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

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

/// Outcome of claiming an atomic `call_id` execution intent before spawning an effect.
#[derive(Debug, Clone)]
pub enum ReceiptClaim {
    /// New execution intent durably committed; caller owns running the effect and calling `commit`.
    Acquired(PathBuf),
    /// Existing settled or unsettled/conflict receipt found; caller MUST NOT execute again.
    Existing(Value),
    /// Receipt directory or intent write failed before any effect could start.
    Rejected(&'static str),
}

/// Bounded private (`0700`/`0600`, `O_NOFOLLOW`) `call_id` transport deduplication journal.
#[derive(Debug, Clone)]
pub struct ReceiptStore {
    root: PathBuf,
    schema: String,
    conflict_error: String,
}

impl ReceiptStore {
    pub fn open(
        root: PathBuf,
        schema: impl Into<String>,
        conflict_error: impl Into<String>,
    ) -> Result<Self, &'static str> {
        if let Some(parent) = root.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent).map_err(|_| "receipt_directory_unavailable")?;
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
        Ok(Self {
            root,
            schema: schema.into(),
            conflict_error: conflict_error.into(),
        })
    }

    pub fn receipt_path(&self, call_id: &str) -> PathBuf {
        self.root
            .join(format!("{}.json", sha256_hex(call_id.as_bytes())))
    }

    /// Inspect an existing receipt without creating a new intent.
    pub fn inspect(&self, call_id: &str, expected_fingerprints: &[&str]) -> Value {
        self.inspect_with_fingerprint(call_id, expected_fingerprints)
            .0
    }

    pub fn inspect_with_fingerprint(
        &self,
        call_id: &str,
        expected_fingerprints: &[&str],
    ) -> (Value, Option<String>) {
        let (result, fingerprint, _) = self.inspect_scoped(call_id, expected_fingerprints);
        (result, fingerprint)
    }

    pub fn inspect_scoped(
        &self,
        call_id: &str,
        expected_fingerprints: &[&str],
    ) -> (Value, Option<String>, Option<String>) {
        let path = self.receipt_path(call_id);
        match self.read_record(&path) {
            Ok(Some(record)) => {
                if record["schema"] != self.schema
                    || !matches!(record["state"].as_str(), Some("started" | "settled"))
                    || !record["fingerprint"]
                        .as_str()
                        .is_some_and(|v| !v.is_empty())
                    || (record["state"] == "settled" && !record["outcome"].is_object())
                    || (record.get("outcome").is_some() && !record["outcome"].is_object())
                {
                    return (
                        json!({
                            "state": "delivery_unknown",
                            "executed": "unknown",
                            "error": "receipt_invalid"
                        }),
                        None,
                        None,
                    );
                }
                let scope = record["scope"].as_str();
                if !record["scope"].is_null() && scope.is_none_or(str::is_empty) {
                    return (
                        json!({"state":"delivery_unknown","executed":"unknown","error":"receipt_invalid"}),
                        None,
                        None,
                    );
                }
                let fingerprint = record["fingerprint"].as_str().unwrap();
                if !expected_fingerprints.is_empty()
                    && !expected_fingerprints.contains(&fingerprint)
                {
                    return (self.conflict(), None, None);
                }
                let outcome = if record["outcome"].is_object() {
                    let mut result = record["outcome"].clone();
                    result["replayed_from_receipt"] = json!(true);
                    result
                } else {
                    json!({
                        "state": "delivery_unknown",
                        "executed": "unknown",
                        "error": "original_effect_unsettled_check_before_new_call"
                    })
                };
                (
                    outcome,
                    Some(fingerprint.to_owned()),
                    scope.map(str::to_owned),
                )
            }
            Ok(None) => (json!({"state": "not_found", "executed": false}), None, None),
            Err(error) => (
                json!({
                    "state": "delivery_unknown",
                    "executed": "unknown",
                    "error": error
                }),
                None,
                None,
            ),
        }
    }

    /// Atomically claim a `call_id` intent (`O_CREAT | O_EXCL | O_NOFOLLOW`, `0600`, `fsync`).
    /// Never executes twice on concurrent identical retries, and retries briefly if a
    /// concurrent pre-dispatch failure released the intent between check and inspect.
    pub fn claim(
        &self,
        call_id: &str,
        primary_fingerprint: &str,
        accepted_fingerprints: &[&str],
    ) -> ReceiptClaim {
        self.claim_scoped(call_id, primary_fingerprint, accepted_fingerprints, None)
    }

    pub fn claim_scoped(
        &self,
        call_id: &str,
        primary_fingerprint: &str,
        accepted_fingerprints: &[&str],
        scope: Option<&str>,
    ) -> ReceiptClaim {
        let path = self.receipt_path(call_id);
        for _ in 0..3 {
            if fs::symlink_metadata(&path).is_err() {
                match self.write_scoped_intent(&path, primary_fingerprint, scope) {
                    Ok(true) => return ReceiptClaim::Acquired(path),
                    Ok(false) => {}
                    Err(err) => return ReceiptClaim::Rejected(err),
                }
            }
            let (inspected, fingerprint, original_scope) =
                self.inspect_scoped(call_id, accepted_fingerprints);
            if inspected["state"] == "not_found" {
                continue;
            }
            if fingerprint.is_some() && scope.is_some() && original_scope.as_deref() != scope {
                return ReceiptClaim::Existing(self.conflict());
            }
            return ReceiptClaim::Existing(inspected);
        }
        ReceiptClaim::Rejected("receipt_race")
    }

    fn conflict(&self) -> Value {
        json!({"state":"rejected", "executed":false, "error":self.conflict_error})
    }

    /// Release a freshly claimed `started` receipt after a guaranteed pre-dispatch failure
    /// (zero bytes sent / no side effect executed) and durably fsync the parent directory.
    pub fn release_intent(&self, path: &Path) -> Result<(), &'static str> {
        let _lock = Self::lock_parent(path)?;
        let Some(current) = self.read_record(path)? else {
            return Ok(());
        };
        if current["schema"] != self.schema
            || current["state"] != "started"
            || current.get("outcome").is_some()
        {
            return Err("receipt_original_changed");
        }
        match fs::remove_file(path) {
            Ok(()) => sync_parent(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("receipt_release_failed"),
        }
    }

    pub fn write_intent(&self, path: &Path, fingerprint: &str) -> Result<bool, &'static str> {
        self.write_scoped_intent(path, fingerprint, None)
    }

    fn write_scoped_intent(
        &self,
        path: &Path,
        fingerprint: &str,
        scope: Option<&str>,
    ) -> Result<bool, &'static str> {
        let _lock = Self::lock_parent(path)?;
        if fs::symlink_metadata(path).is_ok() {
            return Ok(false);
        }
        let nonce = RECEIPT_SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("intent-{}-{nonce}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .map_err(|_| "receipt_create_failed")?;
        let mut intent = json!({
            "schema": self.schema,
            "fingerprint": fingerprint,
            "state": "started",
            "executed": "unknown"
        });
        if let Some(scope) = scope {
            intent["scope"] = json!(scope);
        }
        let bytes = intent.to_string();
        if file
            .write_all(bytes.as_bytes())
            .and_then(|_| file.sync_all())
            .is_err()
        {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err("receipt_intent_write_failed");
        }
        drop(file);
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("receipt_intent_publish_failed");
        }
        sync_parent(path)?;
        Ok(true)
    }

    pub fn commit(
        &self,
        path: &Path,
        fingerprint: &str,
        outcome: &Value,
    ) -> Result<(), &'static str> {
        self.update_started(path, fingerprint, |_| Some((outcome.clone(), true)))
            .map(|_| ())
    }

    /// Compare with the latest original outcome under the receipt lock. The
    /// caller chooses whether to retain evidence or settle the existing row.
    pub fn update_started(
        &self,
        path: &Path,
        fingerprint: &str,
        update: impl FnOnce(Option<&Value>) -> Option<(Value, bool)>,
    ) -> Result<Option<Value>, &'static str> {
        self.update_receipt(path, fingerprint, |_| true, update)
    }

    /// Keep proved settlements immutable, while allowing a caller to repair an
    /// older unscoped settlement once it has independently proved the original effect.
    pub fn update_receipt(
        &self,
        path: &Path,
        fingerprint: &str,
        proved_legacy_settlement: impl FnOnce(&Value) -> bool,
        update: impl FnOnce(Option<&Value>) -> Option<(Value, bool)>,
    ) -> Result<Option<Value>, &'static str> {
        let _lock = Self::lock_parent(path)?;
        let current = self.read_record(path)?.ok_or("receipt_original_missing")?;
        if current["schema"] != self.schema || current["fingerprint"] != fingerprint {
            return Err("receipt_original_changed");
        }
        if current["state"] == "settled" {
            // Late active readback must never replace a terminal receipt.
            let mut outcome = current["outcome"].clone();
            if !outcome.is_object() {
                return Err("receipt_invalid");
            }
            if current.get("scope").is_some() || proved_legacy_settlement(&outcome) {
                outcome["replayed_from_receipt"] = json!(true);
                return Ok(Some(outcome));
            }
        } else if current["state"] != "started" {
            return Err("receipt_original_changed");
        }
        let Some((outcome, terminal)) = update(current.get("outcome")) else {
            return Ok(None);
        };
        let nonce = RECEIPT_SERIAL.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("tmp-{}-{nonce}", std::process::id()));
        let mut complete = json!({
            "schema": self.schema,
            "fingerprint": fingerprint,
            "state": if terminal { "settled" } else { "started" },
            "outcome": outcome
        });
        if let Some(scope) = current.get("scope") {
            complete["scope"] = scope.clone();
        }
        let encoded = complete.to_string();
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
            let _ = fs::remove_file(&tmp);
            return Err("receipt_complete_write_failed");
        }
        drop(file);
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err("receipt_complete_rename_failed");
        }
        sync_parent(path)?;
        Ok(Some(outcome))
    }

    fn lock_parent(path: &Path) -> Result<File, &'static str> {
        let parent = path.parent().ok_or("receipt_path_invalid")?;
        Self::lock_dir(parent)
    }

    fn lock_dir(path: &Path) -> Result<File, &'static str> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)
            .map_err(|_| "receipt_directory_unavailable")?;
        if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&dir), libc::LOCK_EX) } != 0 {
            return Err("receipt_lock_failed");
        }
        Ok(dir)
    }

    /// Best-effort bounded retention: remove oldest *settled* receipts when count exceeds `max_settled`.
    /// Never removes `started` (unsettled) or unreadable/corrupt receipts so uncertainty is preserved.
    pub fn prune_settled(&self, max_settled: usize) {
        self.prune(max_settled, |_| true);
    }

    /// Preserve pre-scope records that may claim settlement without owner evidence.
    pub fn prune_scoped_settled(&self, max_settled: usize) {
        self.prune(max_settled, |record| record["scope"].is_string());
    }

    fn prune(&self, max_settled: usize, eligible: impl Fn(&Value) -> bool) {
        if max_settled == 0 {
            return;
        }
        let Ok(_lock) = Self::lock_dir(&self.root) else {
            return;
        };
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        let mut settled: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(Some(record)) = self.read_record(&path) {
                if record["schema"] == self.schema
                    && record["state"] == "settled"
                    && record["outcome"].is_object()
                    && eligible(&record)
                {
                    let mtime = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(std::time::UNIX_EPOCH);
                    settled.push((mtime, path));
                }
            }
        }
        if settled.len() <= max_settled {
            return;
        }
        settled.sort_by_key(|(mtime, _)| *mtime);
        let to_remove = settled.len() - max_settled;
        for (_, path) in settled.into_iter().take(to_remove) {
            let _ = fs::remove_file(path);
        }
    }

    fn read_record(&self, path: &Path) -> Result<Option<Value>, &'static str> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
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
        file.take(MAX_RECEIPT_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|_| "receipt_unavailable")?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "receipt_incomplete")
    }
}

fn sync_parent(path: &Path) -> Result<(), &'static str> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path.parent().ok_or("receipt_directory_unavailable")?)
        .map_err(|_| "receipt_directory_unavailable")?;
    directory
        .sync_all()
        .map_err(|_| "receipt_directory_sync_failed")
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
        let response = match parse_stdio_line(&line) {
            Ok(Some(msg)) => handle_message(handler, &msg),
            Ok(None) => continue,
            Err(err) => Some(err),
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

/// Run independent calls with bounded admission and a single reply writer.
/// Stateful consumers continue to use the serial entrypoint.
pub fn serve_concurrent_stdio<H: McpHandler + Clone + Send>(handler: H) -> io::Result<()> {
    serve_concurrent(handler, io::stdin().lock(), io::stdout())
}

fn serve_concurrent<H: McpHandler + Clone + Send, R: Read, W: Write + Send>(
    mut handler: H,
    reader: R,
    writer: W,
) -> io::Result<()> {
    const MAX_ACTIVE: usize = 4;
    let writer = std::sync::Mutex::new(writer);
    let reply = |message: Value| -> io::Result<()> {
        let mut output = writer
            .lock()
            .map_err(|_| io::Error::other("MCP writer poisoned"))?;
        writeln!(output, "{message}")?;
        output.flush()
    };
    std::thread::scope(|scope| {
        let mut reader = BufReader::new(reader);
        let mut line = Vec::new();
        let mut active: Vec<std::thread::ScopedJoinHandle<'_, io::Result<()>>> = Vec::new();
        loop {
            line.clear();
            if read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)? == 0 {
                break;
            }
            let msg = match parse_stdio_line(&line) {
                Ok(Some(msg)) => msg,
                Ok(None) => continue,
                Err(err) => {
                    reply(err)?;
                    continue;
                }
            };
            let mut i = 0;
            while i < active.len() {
                if active[i].is_finished() {
                    active
                        .swap_remove(i)
                        .join()
                        .map_err(|_| io::Error::other("MCP handler panicked"))??;
                } else {
                    i += 1;
                }
            }
            if msg["method"] != "tools/call" || msg.get("id").is_none() {
                if let Some(response) = handle_message(&mut handler, &msg) {
                    reply(response)?;
                }
            } else if active.len() == MAX_ACTIVE {
                reply(jsonrpc_error(
                    msg["id"].clone(),
                    -32001,
                    "MCP request capacity exhausted; request was not executed",
                ))?;
            } else {
                let mut request_handler = handler.clone();
                let reply = &reply;
                active.push(scope.spawn(move || {
                    if let Some(response) = handle_message(&mut request_handler, &msg) {
                        reply(response)?;
                    }
                    Ok(())
                }));
            }
        }
        for job in active {
            job.join()
                .map_err(|_| io::Error::other("MCP handler panicked"))??;
        }
        Ok(())
    })
}

struct Semaphore {
    active: Mutex<usize>,
    limit: usize,
    ready: Condvar,
}

struct SemaphorePermit {
    sem: Arc<Semaphore>,
}

impl Drop for SemaphorePermit {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.sem.active.lock() {
            *guard = guard.saturating_sub(1);
            self.sem.ready.notify_one();
        }
    }
}

impl Semaphore {
    fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            active: Mutex::new(0),
            limit: limit.max(1),
            ready: Condvar::new(),
        })
    }

    fn acquire(self: &Arc<Self>) -> SemaphorePermit {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *guard >= self.limit {
            guard = self.ready.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        *guard += 1;
        SemaphorePermit {
            sem: Arc::clone(self),
        }
    }

    fn try_acquire(self: &Arc<Self>) -> Option<SemaphorePermit> {
        let mut guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if *guard >= self.limit {
            return None;
        }
        *guard += 1;
        Some(SemaphorePermit {
            sem: Arc::clone(self),
        })
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("socket parent is not a directory: {}", path.display()),
        ));
    }
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "socket parent not owned by current user: {}",
                path.display()
            ),
        ));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Bind a private (`0700` dir, `0600` socket) Unix domain socket listener for Streamable HTTP MCP.
/// Refuses to unlink non-socket paths.
pub fn bind_unix_http(socket_path: &Path) -> io::Result<UnixListener> {
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_private_dir(parent)?;
        }
    }
    match fs::symlink_metadata(socket_path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "refusing to replace non-socket path {}",
                        socket_path.display()
                    ),
                ));
            }
            fs::remove_file(socket_path)?;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let listener = UnixListener::bind(socket_path)?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Serve stateless MCP Streamable HTTP over an already-bound Unix domain socket listener.
/// Each HTTP connection is served on a bounded worker thread; concurrent `tools/call` requests
/// execute in parallel up to `max_concurrent.clamp(1, 32)`.
pub fn serve_unix_listener<H: McpHandler + Clone + Send + 'static>(
    listener: UnixListener,
    handler: H,
    max_concurrent: usize,
) -> io::Result<()> {
    let max_calls = max_concurrent.clamp(1, 32);
    let conn_sem = Semaphore::new(max_calls.saturating_mul(4).max(16));
    let call_sem = Semaphore::new(max_calls);

    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(s) => s,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        let conn_permit = conn_sem.acquire();
        let h = handler.clone();
        let calls = Arc::clone(&call_sem);
        if std::thread::Builder::new()
            .spawn(move || {
                let _permit = conn_permit;
                let _ = handle_unix_http_conn(stream, h, calls);
            })
            .is_err()
        {
            // Closure (with stream + conn_permit) is dropped on spawn failure; keep accepting.
        }
    }
    Ok(())
}

/// Bind `socket_path` (`0700`/`0600`) and serve stateless MCP Streamable HTTP concurrently.
pub fn serve_unix_http<H: McpHandler + Clone + Send + 'static>(
    handler: H,
    socket_path: &Path,
    max_concurrent: usize,
) -> io::Result<()> {
    let listener = bind_unix_http(socket_path)?;
    serve_unix_listener(listener, handler, max_concurrent)
}

enum HttpReadError {
    Eof,
    BadRequest,
    PayloadTooLarge,
    Io(io::Error),
}

struct HttpRequest {
    method: String,
    body: Vec<u8>,
    close: bool,
}

fn read_http_request(
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
) -> Result<HttpRequest, HttpReadError> {
    const MAX_HEADER_BYTES: usize = 32 * 1024;
    const MAX_HEADERS: usize = 64;

    let mut line = Vec::new();
    let n = read_bounded_line(reader, &mut line, MAX_HEADER_BYTES).map_err(|err| {
        if matches!(
            err.kind(),
            io::ErrorKind::WouldBlock
                | io::ErrorKind::TimedOut
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::BrokenPipe
        ) {
            HttpReadError::Eof
        } else {
            HttpReadError::Io(err)
        }
    })?;
    if n == 0 {
        return Err(HttpReadError::Eof);
    }
    if n > MAX_HEADER_BYTES {
        return Err(HttpReadError::BadRequest);
    }
    let req_line = std::str::from_utf8(&line)
        .map_err(|_| HttpReadError::BadRequest)?
        .trim_end_matches(['\r', '\n']);
    let mut parts = req_line.split(' ');
    let method = parts.next().ok_or(HttpReadError::BadRequest)?.to_owned();
    let _target = parts.next().ok_or(HttpReadError::BadRequest)?;
    let version = parts.next().ok_or(HttpReadError::BadRequest)?;
    if parts.next().is_some() || !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(HttpReadError::BadRequest);
    }
    let is_http10 = version == "HTTP/1.0";
    let mut saw_close = false;
    let mut saw_keep_alive = false;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    let mut expect_continue = false;
    let mut header_bytes = n;
    let mut header_count = 0usize;

    loop {
        line.clear();
        let hn =
            read_bounded_line(reader, &mut line, MAX_HEADER_BYTES).map_err(HttpReadError::Io)?;
        if hn == 0 {
            return Err(HttpReadError::BadRequest);
        }
        header_bytes = header_bytes.saturating_add(hn);
        if header_bytes > MAX_HEADER_BYTES || hn > MAX_HEADER_BYTES {
            return Err(HttpReadError::BadRequest);
        }
        let hline = std::str::from_utf8(&line)
            .map_err(|_| HttpReadError::BadRequest)?
            .trim_end_matches(['\r', '\n']);
        if hline.is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(HttpReadError::BadRequest);
        }
        let Some((name, val)) = hline.split_once(':') else {
            return Err(HttpReadError::BadRequest);
        };
        let name = name.trim();
        let val = val.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HttpReadError::BadRequest);
            }
            let parsed = val
                .parse::<usize>()
                .map_err(|_| HttpReadError::BadRequest)?;
            if let Some(prev) = content_length {
                if prev != parsed {
                    return Err(HttpReadError::BadRequest);
                }
            }
            content_length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            let codings: Vec<&str> = val
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !chunked && codings.len() == 1 && codings[0].eq_ignore_ascii_case("chunked") {
                chunked = true;
            } else {
                return Err(HttpReadError::BadRequest);
            }
        } else if name.eq_ignore_ascii_case("connection") {
            for part in val.split(',').map(str::trim) {
                if part.eq_ignore_ascii_case("close") {
                    saw_close = true;
                } else if part.eq_ignore_ascii_case("keep-alive") {
                    saw_keep_alive = true;
                }
            }
        } else if name.eq_ignore_ascii_case("expect") && val.eq_ignore_ascii_case("100-continue") {
            expect_continue = true;
        }
    }

    let close = saw_close || (is_http10 && !saw_keep_alive);
    if chunked && content_length.is_some() {
        return Err(HttpReadError::BadRequest);
    }
    if let Some(len) = content_length {
        if len > MAX_STDIO_LINE_BYTES {
            return Err(HttpReadError::PayloadTooLarge);
        }
    }
    if expect_continue {
        writer
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(HttpReadError::Io)?;
        writer.flush().map_err(HttpReadError::Io)?;
    }

    let body = if chunked {
        read_chunked_body(reader, MAX_STDIO_LINE_BYTES)?
    } else if let Some(len) = content_length {
        let mut buf = vec![0u8; len];
        reader.read_exact(&mut buf).map_err(HttpReadError::Io)?;
        buf
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method,
        body,
        close,
    })
}

fn read_chunked_body(
    reader: &mut BufReader<UnixStream>,
    max_bytes: usize,
) -> Result<Vec<u8>, HttpReadError> {
    let mut out = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = read_bounded_line(reader, &mut line, 1024).map_err(HttpReadError::Io)?;
        if n == 0 || n > 1024 {
            return Err(HttpReadError::BadRequest);
        }
        let sz_line = std::str::from_utf8(&line)
            .map_err(|_| HttpReadError::BadRequest)?
            .trim_end_matches(['\r', '\n']);
        let hex_part = sz_line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(HttpReadError::BadRequest);
        }
        let chunk_len =
            usize::from_str_radix(hex_part, 16).map_err(|_| HttpReadError::BadRequest)?;
        if chunk_len == 0 {
            // Drain bounded trailer lines until empty line.
            const MAX_TRAILER_LINES: usize = 16;
            const MAX_TRAILER_BYTES: usize = 8 * 1024;
            let mut trailer_lines = 0usize;
            let mut trailer_bytes = 0usize;
            loop {
                line.clear();
                let tn = read_bounded_line(reader, &mut line, 4096).map_err(HttpReadError::Io)?;
                if tn == 0 || tn > 4096 {
                    return Err(HttpReadError::BadRequest);
                }
                if line == b"\r\n" || line == b"\n" {
                    break;
                }
                trailer_lines += 1;
                trailer_bytes = trailer_bytes.saturating_add(tn);
                if trailer_lines > MAX_TRAILER_LINES || trailer_bytes > MAX_TRAILER_BYTES {
                    return Err(HttpReadError::BadRequest);
                }
            }
            return Ok(out);
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return Err(HttpReadError::PayloadTooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(HttpReadError::Io)?;
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).map_err(HttpReadError::Io)?;
        if crlf != *b"\r\n" {
            return Err(HttpReadError::BadRequest);
        }
    }
}

fn write_http_response(
    writer: &mut UnixStream,
    status: &str,
    extra_headers: &str,
    content_type: Option<&str>,
    body: &[u8],
    close: bool,
) -> io::Result<()> {
    let conn = if close { "close" } else { "keep-alive" };
    let mut head = format!("HTTP/1.1 {status}\r\nConnection: {conn}\r\n");
    if !status.starts_with("204 ") {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    if let Some(ct) = content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if !extra_headers.is_empty() {
        head.push_str(extra_headers);
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes())?;
    if !body.is_empty() {
        writer.write_all(body)?;
    }
    writer.flush()
}

fn handle_unix_http_conn<H: McpHandler + Clone>(
    stream: UnixStream,
    mut handler: H,
    call_sem: Arc<Semaphore>,
) -> io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    loop {
        let req = match read_http_request(&mut reader, &mut writer) {
            Ok(req) => req,
            Err(HttpReadError::Eof) => return Ok(()),
            Err(HttpReadError::BadRequest) => {
                let _ = write_http_response(&mut writer, "400 Bad Request", "", None, b"", true);
                return Ok(());
            }
            Err(HttpReadError::PayloadTooLarge) => {
                let _ =
                    write_http_response(&mut writer, "413 Payload Too Large", "", None, b"", true);
                return Ok(());
            }
            Err(HttpReadError::Io(err)) => return Err(err),
        };

        match req.method.as_str() {
            "GET" => {
                write_http_response(
                    &mut writer,
                    "405 Method Not Allowed",
                    "Allow: POST, DELETE\r\n",
                    None,
                    b"",
                    req.close,
                )?;
            }
            "DELETE" => {
                write_http_response(&mut writer, "204 No Content", "", None, b"", req.close)?;
            }
            "POST" => {
                let response = match serde_json::from_slice::<Value>(&req.body) {
                    Err(_) => Some(jsonrpc_error(
                        Value::Null,
                        -32700,
                        "parse error: malformed JSON",
                    )),
                    Ok(msg) if !msg.is_object() => Some(jsonrpc_error(
                        Value::Null,
                        -32600,
                        "invalid request: expected JSON object",
                    )),
                    Ok(msg) => {
                        let is_tool_call = msg.get("method").and_then(Value::as_str)
                            == Some("tools/call")
                            && msg.get("id").is_some();
                        if is_tool_call {
                            if let Some(_permit) = call_sem.try_acquire() {
                                handle_message(&mut handler, &msg)
                            } else {
                                Some(jsonrpc_error(
                                    msg["id"].clone(),
                                    -32001,
                                    "MCP request capacity exhausted; request was not executed",
                                ))
                            }
                        } else {
                            handle_message(&mut handler, &msg)
                        }
                    }
                };
                match response {
                    Some(resp) => {
                        let bytes = serde_json::to_vec(&resp).map_err(|e| {
                            io::Error::other(format!("MCP JSON serialize error: {e}"))
                        })?;
                        write_http_response(
                            &mut writer,
                            "200 OK",
                            "",
                            Some("application/json"),
                            &bytes,
                            req.close,
                        )?;
                    }
                    None => {
                        write_http_response(&mut writer, "202 Accepted", "", None, b"", req.close)?;
                    }
                }
            }
            _ => {
                write_http_response(
                    &mut writer,
                    "405 Method Not Allowed",
                    "Allow: POST, DELETE\r\n",
                    None,
                    b"",
                    req.close,
                )?;
            }
        }

        if req.close {
            return Ok(());
        }
    }
}

fn parse_stdio_line(line: &[u8]) -> Result<Option<Value>, Value> {
    let line = std::str::from_utf8(line)
        .map_err(|_| jsonrpc_error(Value::Null, -32700, "parse error: invalid UTF-8"))?
        .trim();
    if line.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(line)
        .map(Some)
        .map_err(|_| jsonrpc_error(Value::Null, -32700, "parse error: malformed JSON"))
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
        store
            .update_started(&path, "fp-a", |_| {
                Some((json!({"state":"in_progress","lane_id":"lane-1"}), false))
            })
            .unwrap();
        store.prune_settled(0);
        let active = store.inspect("id-1", &["fp-a"]);
        assert_eq!(active["state"], "in_progress");
        assert_eq!(active["lane_id"], "lane-1");
        assert_eq!(store.release_intent(&path), Err("receipt_original_changed"));
        // Commit settled outcome -> replay returns original outcome with replayed_from_receipt=true
        store
            .commit(&path, "fp-a", &json!({"state":"ok","stdout":"hi"}))
            .unwrap();
        store
            .update_started(&path, "fp-a", |_| {
                panic!("a late observer may not change the terminal result")
            })
            .unwrap();
        match store.claim("id-1", "fp-a", &["fp-a"]) {
            ReceiptClaim::Existing(v) => {
                assert_eq!(v["stdout"], "hi");
                assert_eq!(v["replayed_from_receipt"], true);
            }
            other => panic!("expected settled replay, got {other:?}"),
        }
        // Bounded pruning keeps unsettled receipts untouched and prunes oldest settled ones
        let p2 = match store.claim("id-2", "fp-2", &["fp-2"]) {
            ReceiptClaim::Acquired(p) => p,
            other => panic!("expected Acquired, got {other:?}"),
        };
        store.commit(&p2, "fp-2", &json!({"state":"ok"})).unwrap();
        let _unsettled = match store.claim("id-unsettled", "fp-u", &["fp-u"]) {
            ReceiptClaim::Acquired(p) => p,
            other => panic!("expected Acquired, got {other:?}"),
        };
        store.prune_settled(1);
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
        assert_eq!(settled_remaining, 1);

        // Oversized single line ending with newline in the same chunk must still be rejected
        let mut cursor = io::Cursor::new(b"{\"id\":1,\"method\":\"ping\"}     \n".as_slice());
        let mut buf = Vec::new();
        let _ = read_bounded_line(&mut cursor, &mut buf, 20).unwrap();
        assert!(serde_json::from_slice::<Value>(&buf).is_err());

        let _ = fs::remove_dir_all(&dir);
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

    #[derive(Clone)]
    struct SlowFastHandler;
    impl McpHandler for SlowFastHandler {
        fn server_name(&self) -> &str {
            "SlowFastMCP"
        }
        fn server_version(&self) -> &str {
            "0.1.0"
        }
        fn tools(&self) -> Vec<ToolDef> {
            vec![
                ToolDef::new("slow", "Slow", json!({"type":"object"}), true),
                ToolDef::new("fast", "Fast", json!({"type":"object"}), true),
            ]
        }
        fn call_tool(&mut self, name: &str, _arguments: &Value) -> (Value, bool) {
            if name == "slow" {
                std::thread::sleep(Duration::from_millis(350));
            }
            (json!({"tool": name, "ok": true}), false)
        }
    }

    fn raw_unix_http(sock: &Path, request: &[u8]) -> String {
        let mut s = UnixStream::connect(sock).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(request).unwrap();
        s.flush().unwrap();
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn unix_http_handles_streamable_handshake_parallel_calls_and_security() {
        let dir = std::env::temp_dir().join(format!("mcp-kit-uds-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sock = dir.join("mcp.sock");

        // Refuse to replace a non-socket file
        ensure_private_dir(&dir).unwrap();
        fs::write(&sock, b"not a socket").unwrap();
        assert!(bind_unix_http(&sock).is_err());
        fs::remove_file(&sock).unwrap();

        let listener = bind_unix_http(&sock).unwrap();
        let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        std::thread::spawn(move || {
            let _ = serve_unix_listener(listener, SlowFastHandler, 4);
        });

        // 1. server/discover -> -32601 in 200 OK
        let disc = r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}"#;
        let r = raw_unix_http(
            &sock,
            format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                disc.len(),
                disc
            )
            .as_bytes(),
        );
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r.contains("-32601"));

        // 2. GET /mcp -> 405 Method Not Allowed
        let r_get = raw_unix_http(
            &sock,
            b"GET /mcp HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
        );
        assert!(r_get.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));

        // 3. POST notifications/initialized (chunked) -> 202 Accepted
        let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let r_notif = raw_unix_http(
            &sock,
            format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                notif.len(),
                notif
            )
            .as_bytes(),
        );
        assert!(r_notif.starts_with("HTTP/1.1 202 Accepted\r\n"));

        // 4. DELETE /mcp -> 204 No Content (RFC 9110 forbids Content-Length on 204)
        let r_del = raw_unix_http(
            &sock,
            b"DELETE /mcp HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
        );
        assert!(r_del.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(!r_del.to_ascii_lowercase().contains("content-length"));

        // 4b. Strict HTTP/1.1 parser checks: 413 before 100-continue, bad Transfer-Encoding, +Content-Length, keep-alive
        let r_413 = raw_unix_http(
            &sock,
            format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nExpect: 100-continue\r\nContent-Length: {}\r\n\r\n",
                MAX_STDIO_LINE_BYTES + 1
            )
            .as_bytes(),
        );
        assert!(r_413.starts_with("HTTP/1.1 413 Payload Too Large\r\n"));
        assert!(!r_413.contains("100 Continue"));

        let r_bad_te = raw_unix_http(
            &sock,
            b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
        );
        assert!(r_bad_te.starts_with("HTTP/1.1 400 Bad Request\r\n"));

        let r_plus_cl = raw_unix_http(
            &sock,
            b"POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: +2\r\n\r\n{}",
        );
        assert!(r_plus_cl.starts_with("HTTP/1.1 400 Bad Request\r\n"));

        // Keep-alive: two requests over one UDS connection
        {
            let mut s = UnixStream::connect(&sock).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let p1 = r#"{"jsonrpc":"2.0","id":20,"method":"ping"}"#;
            let p2 = r#"{"jsonrpc":"2.0","id":21,"method":"ping"}"#;
            let reqs = format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                p1.len(),
                p1,
                p2.len(),
                p2
            );
            s.write_all(reqs.as_bytes()).unwrap();
            s.flush().unwrap();
            let mut ka_buf = Vec::new();
            s.read_to_end(&mut ka_buf).unwrap();
            let ka_str = String::from_utf8(ka_buf).unwrap();
            assert!(ka_str.contains("\"id\":20") && ka_str.contains("\"id\":21"));
        }

        // 5. Parallel tools/call: fast completes well before 350ms slow finishes
        let sock_slow = sock.clone();
        let start = std::time::Instant::now();
        let slow_handle = std::thread::spawn(move || {
            let body = r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"slow","arguments":{}}}"#;
            let resp = raw_unix_http(
                &sock_slow,
                format!(
                    "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .as_bytes(),
            );
            (resp, start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(40));
        let fast_start = std::time::Instant::now();
        let fast_body = r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"fast","arguments":{}}}"#;
        let fast_resp = raw_unix_http(
            &sock,
            format!(
                "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                fast_body.len(),
                fast_body
            )
            .as_bytes(),
        );
        let fast_elapsed = fast_start.elapsed();
        let (slow_resp, slow_elapsed) = slow_handle.join().unwrap();
        let fast_json: Value =
            serde_json::from_str(fast_resp.split_once("\r\n\r\n").unwrap().1).unwrap();
        let slow_json: Value =
            serde_json::from_str(slow_resp.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(fast_json["id"], 11);
        assert_eq!(fast_json["result"]["isError"], false);
        assert!(
            fast_json["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"fast\""),
            "fast_json={fast_json}"
        );
        assert_eq!(slow_json["id"], 10);
        assert_eq!(slow_json["result"]["isError"], false);
        assert!(
            slow_json["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"slow\""),
            "slow_json={slow_json}"
        );
        assert!(
            fast_elapsed < Duration::from_millis(250),
            "fast call blocked behind slow call: fast={fast_elapsed:?} slow={slow_elapsed:?}"
        );
        assert!(slow_elapsed >= Duration::from_millis(320));

        let _ = fs::remove_dir_all(&dir);
    }
}
