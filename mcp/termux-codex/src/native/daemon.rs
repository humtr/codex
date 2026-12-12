//! Codex 0.177.3 daemon-backed authority for the nine agreed native RPCs
//! (`command/exec`, `command/exec/terminate`, and `fs/*` 7종).
use super::{Action, Authority, Caller, MAX_NATIVE_BYTES};
use codex_daemon_client::{DaemonClient, DaemonError, OwnedCommandChannel};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DAEMON_RPC_TIMEOUT: Duration = Duration::from_secs(10);
const TERMINATE_TIMEOUT: Duration = Duration::from_secs(5);
const EXEC_GRACE: Duration = Duration::from_secs(5);
const MAX_ACTIVE_EXECS: usize = 8;

type ExecKey = (PathBuf, String, String);

pub(super) struct DaemonNative {
    tmpdir: PathBuf,
    active_execs: Mutex<HashMap<ExecKey, Arc<OwnedCommandChannel>>>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DaemonNative>();
};

struct ExecGuard<'a> {
    map: &'a Mutex<HashMap<ExecKey, Arc<OwnedCommandChannel>>>,
    key: ExecKey,
}

impl Drop for ExecGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.map.lock() {
            guard.remove(&self.key);
        }
    }
}

impl DaemonNative {
    pub(super) fn new(tmpdir: PathBuf) -> Self {
        Self {
            tmpdir,
            active_execs: Mutex::new(HashMap::new()),
        }
    }

    fn connect(&self, scope: &Path) -> Result<DaemonClient, &'static str> {
        DaemonClient::connect(
            scope,
            &self.tmpdir,
            DAEMON_RPC_TIMEOUT,
            "termux-codex-mcp",
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(map_daemon_error)
    }

    fn check_socket(&self, scope: &Path) -> Result<(), &'static str> {
        codex_daemon_client::discover_control_socket(scope, &self.tmpdir)
            .map(|_| ())
            .map_err(map_daemon_error)
    }
}

fn map_daemon_error(err: DaemonError) -> &'static str {
    match err {
        DaemonError::SocketNotFound(_) => "codex app-server daemon is not running",
        DaemonError::Io(_) => "codex app-server daemon I/O error",
        DaemonError::Handshake(_) => "codex app-server daemon handshake failed",
        DaemonError::Protocol(_) => "codex app-server daemon protocol error",
        DaemonError::Rpc { .. } => "codex app-server daemon rejected native RPC",
        DaemonError::Cli(_) => "codex app-server daemon CLI error",
    }
}

fn base64_decode_bounded(encoded: &str, max_bytes: usize) -> Result<Vec<u8>, &'static str> {
    if !encoded.len().is_multiple_of(4) {
        return Err("daemon returned invalid base64");
    }
    let bytes = encoded.as_bytes();
    let pad = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let raw_len = (bytes.len() / 4) * 3 - pad;
    if raw_len > max_bytes {
        return Err("native file exceeds 256 KiB text budget");
    }
    let val = |b: u8| -> Result<u8, &'static str> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("daemon returned invalid base64"),
        }
    };
    let mut out = Vec::with_capacity(raw_len);
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let last = idx + 1 == bytes.len() / 4;
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if !last || chunk[3] != b'=' {
                return Err("daemon returned invalid base64");
            }
            break;
        }
        let c = val(chunk[2])?;
        out.push((b << 4) | (c >> 2));
        if chunk[3] == b'=' {
            if !last {
                return Err("daemon returned invalid base64");
            }
            break;
        }
        let d = val(chunk[3])?;
        out.push((c << 6) | d);
    }
    Ok(out)
}

impl Authority for DaemonNative {
    fn covers(&self, _action: Action) -> bool {
        true
    }

    fn backend(&self) -> Option<(&'static str, u64)> {
        Some(("codex_daemon_native", MAX_NATIVE_BYTES as u64))
    }

    fn admit(
        &self,
        action: Action,
        params: &Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<(), &'static str> {
        if !caller.scope.is_absolute() {
            return Err("invalid profile scope");
        }
        if action.mutates() {
            if caller.call_id.is_none() {
                return Err("native mutation requires call_id");
            }
            if (action == Action::Terminate) != caller.original_call_id.is_some() {
                return Err("terminate alone requires original_call_id");
            }
        } else if caller.call_id.is_some() || caller.original_call_id.is_some() {
            return Err("native read does not accept call_id or original_call_id");
        }
        match action {
            Action::ReadFile => {
                if let Some(path) = params.get("path").and_then(Value::as_str) {
                    if let Ok(meta) = fs::symlink_metadata(path) {
                        if meta.file_type().is_file() && meta.len() > MAX_NATIVE_BYTES as u64 {
                            return Err("file exceeds pre-upstream native read budget");
                        }
                    }
                }
                self.check_socket(caller.scope)?;
            }
            Action::Terminate => {
                let original = caller
                    .original_call_id
                    .ok_or("terminate requires original_call_id")?;
                let pid = params
                    .get("processId")
                    .and_then(Value::as_str)
                    .ok_or("terminate requires processId")?;
                let key = (
                    caller.scope.to_path_buf(),
                    original.to_owned(),
                    pid.to_owned(),
                );
                let active = self
                    .active_execs
                    .lock()
                    .map_err(|_| "native command owner state unavailable")?;
                if !active.contains_key(&key) {
                    return Err(
                        "not an active worker-owned command for original_call_id and processId",
                    );
                }
            }
            Action::Exec => {
                let call_id = caller.call_id.ok_or("exec requires call_id")?;
                let pid = params
                    .get("processId")
                    .and_then(Value::as_str)
                    .ok_or("exec requires processId")?;
                let key = (
                    caller.scope.to_path_buf(),
                    call_id.to_owned(),
                    pid.to_owned(),
                );
                let active = self
                    .active_execs
                    .lock()
                    .map_err(|_| "native command owner state unavailable")?;
                if active.len() >= MAX_ACTIVE_EXECS {
                    return Err("too many concurrent native commands active");
                }
                if active.contains_key(&key) {
                    return Err("native command already active for call_id and processId");
                }
                drop(active);
                self.check_socket(caller.scope)?;
            }
            _ => {
                self.check_socket(caller.scope)?;
            }
        }
        Ok(())
    }

    fn invoke(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        self.admit(action, &params, caller)?;
        match action {
            Action::Exec => {
                let call_id = caller.call_id.ok_or("exec requires call_id")?;
                let pid = params
                    .get("processId")
                    .and_then(Value::as_str)
                    .ok_or("exec requires processId")?
                    .to_owned();
                let timeout_ms = params
                    .get("timeoutMs")
                    .and_then(Value::as_u64)
                    .ok_or("exec requires timeoutMs")?;
                let client = self.connect(caller.scope)?;
                let channel = Arc::new(
                    OwnedCommandChannel::start(client)
                        .map_err(|_| "could not start native command owner")?,
                );
                let key = (caller.scope.to_path_buf(), call_id.to_owned(), pid);
                {
                    let mut active = self
                        .active_execs
                        .lock()
                        .map_err(|_| "native command owner state unavailable")?;
                    if active.len() >= MAX_ACTIVE_EXECS {
                        return Err("too many concurrent native commands active");
                    }
                    if active.contains_key(&key) {
                        return Err("native command already active for call_id and processId");
                    }
                    active.insert(key.clone(), Arc::clone(&channel));
                }
                let _guard = ExecGuard {
                    map: &self.active_execs,
                    key,
                };
                let patience = Duration::from_millis(timeout_ms).saturating_add(EXEC_GRACE);
                channel
                    .exec(Value::Object(params), patience)
                    .map_err(map_daemon_error)
            }
            Action::Terminate => {
                let original = caller
                    .original_call_id
                    .ok_or("terminate requires original_call_id")?;
                let pid = params
                    .get("processId")
                    .and_then(Value::as_str)
                    .ok_or("terminate requires processId")?;
                let key = (
                    caller.scope.to_path_buf(),
                    original.to_owned(),
                    pid.to_owned(),
                );
                let channel = {
                    let active = self
                        .active_execs
                        .lock()
                        .map_err(|_| "native command owner state unavailable")?;
                    active.get(&key).cloned().ok_or(
                        "not an active worker-owned command for original_call_id and processId",
                    )?
                };
                channel
                    .terminate(Value::Object(params), TERMINATE_TIMEOUT)
                    .map_err(map_daemon_error)
            }
            _ => {
                let mut client = self.connect(caller.scope)?;
                let res = client.call(action.name(), Value::Object(params));
                client.close();
                res.map_err(map_daemon_error)
            }
        }
    }

    fn invoke_text(
        &self,
        action: Action,
        params: Map<String, Value>,
        caller: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        if action != Action::ReadFile {
            return Err("UTF-8 presentation is only supported for fs/readFile");
        }
        let data = self.invoke(action, params, caller)?;
        let encoded = data
            .get("dataBase64")
            .and_then(Value::as_str)
            .ok_or("daemon fs/readFile response missing dataBase64")?;
        let raw = base64_decode_bounded(encoded, MAX_NATIVE_BYTES)?;
        let text = std::str::from_utf8(&raw).map_err(|_| "file is not UTF-8; use base64")?;
        Ok(json!({ "text": text }))
    }
}
