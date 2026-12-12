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
use std::os::unix::{ffi::OsStrExt, net::UnixStream};
use std::path::{Path, PathBuf};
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
            .filter_map(|part| part["text"].as_str())
            .filter(|text| accept_part(text))
            .collect::<Vec<_>>()
            .join("\n")
    })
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
            updated_at,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadListPage {
    pub threads: Vec<ThreadSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadSourceKind {
    Cli,
    Vscode,
    Exec,
    AppServer,
    SubAgent,
    SubAgentReview,
    SubAgentCompact,
    SubAgentThreadSpawn,
    SubAgentOther,
    Unknown,
}

impl ThreadSourceKind {
    pub const ALL: [Self; 10] = [
        Self::Cli,
        Self::Vscode,
        Self::Exec,
        Self::AppServer,
        Self::SubAgent,
        Self::SubAgentReview,
        Self::SubAgentCompact,
        Self::SubAgentThreadSpawn,
        Self::SubAgentOther,
        Self::Unknown,
    ];
}

#[derive(Debug, Clone)]
pub struct DispatchTurnRequest<'a> {
    pub thread_id: Option<&'a str>,
    pub default_cwd: &'a str,
    pub cwd: Option<&'a str>,
    pub prompt: &'a str,
    pub model: Option<&'a str>,
    pub model_provider: Option<&'a str>,
    pub reasoning_effort: Option<&'a str>,
    pub approval_policy: Option<&'a str>,
    pub config: Option<&'a Value>,
}

#[derive(Debug, Clone)]
pub struct DispatchTurnOutcome {
    pub thread_id: String,
    pub turn_id: String,
}

#[derive(Debug, Clone)]
pub enum DispatchTurnError {
    PreDispatch {
        code: &'static str,
        detail: String,
    },
    ThreadStartRpcFailed(String),
    BeforeTurnFailed {
        thread_id: String,
        detail: String,
    },
    TurnStartRpcFailed {
        thread_id: String,
        detail: String,
    },
    Uncertain {
        thread_id: Option<String>,
        code: &'static str,
        detail: String,
    },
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

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    line: &mut String,
    remaining: usize,
) -> Result<usize> {
    let mut bytes = Vec::with_capacity(remaining.min(256));
    loop {
        if bytes.len() >= remaining {
            return Err(DaemonError::Handshake(
                "HTTP upgrade headers exceed limit".into(),
            ));
        }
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

mod command_owner;
pub use command_owner::OwnedCommandChannel;

fn remaining_before(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "observer connection deadline expired",
        ))
    } else {
        Ok(remaining)
    }
}

fn connect_unix_before(path: &Path, deadline: Instant) -> io::Result<UnixStream> {
    let path = path.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path.is_empty() || path.contains(&0) || path.len() >= addr.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Unix socket path",
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (&from, to) in path.iter().zip(addr.sun_path.iter_mut()) {
        *to = from as libc::c_char;
    }
    let len =
        (std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1) as libc::socklen_t;
    #[cfg(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        addr.sun_len = len as u8;
    }

    remaining_before(deadline)?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let kind = libc::SOCK_STREAM;
    let fd = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // From here on all paths own and close the newly opened descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        stream.set_nonblocking(true)?;
    }
    let mut pending = false;
    loop {
        let remaining = remaining_before(deadline)?;
        if pending {
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let ms = remaining
                .as_millis()
                .saturating_add(1)
                .min(i32::MAX as u128) as i32;
            match unsafe { libc::poll(&mut poll, 1, ms) } {
                -1 => {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                0 => continue,
                _ => {
                    if let Some(err) = stream.take_error()? {
                        return Err(err);
                    }
                    break;
                }
            }
        }
        if unsafe { libc::connect(fd, (&addr as *const libc::sockaddr_un).cast(), len) } == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINPROGRESS | libc::EALREADY | libc::EINTR) => pending = true,
            Some(libc::EAGAIN) => {
                // Linux/Android return EAGAIN for a full Unix listen queue,
                // not EINPROGRESS. POLLOUT alone does not observe that queue.
                std::thread::sleep(remaining.min(Duration::from_millis(2)));
            }
            Some(libc::EISCONN) => break,
            _ => return Err(err),
        }
    }
    remaining_before(deadline)?;
    stream.set_nonblocking(false)?;
    Ok(stream)
}

pub struct DaemonClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
    notifications: Vec<Value>,
    poisoned: bool,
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
        let stream = Self::map_connect_error(sock_path, UnixStream::connect(sock_path))?;
        Self::initialize_stream(stream, timeout, None, client_name, client_version)
    }

    /// POSIX connection, upgrade and initialize all spend the same original
    /// budget. This endpoint is for an independent, read-only observer.
    pub fn connect_observer_until(
        codex_home: &Path,
        tmpdir: &Path,
        deadline: Instant,
        timeout: Duration,
        client_name: &str,
        client_version: &str,
    ) -> Result<Self> {
        let resolved = discover_control_socket(codex_home, tmpdir)?;
        let path = &resolved.connect_path;
        let stream = Self::map_connect_error(path, connect_unix_before(path, deadline))?;
        Self::initialize_stream(stream, timeout, Some(deadline), client_name, client_version)
    }

    fn map_connect_error(path: &Path, stream: io::Result<UnixStream>) -> Result<UnixStream> {
        stream.map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound
                || err.kind() == io::ErrorKind::ConnectionRefused
            {
                DaemonError::SocketNotFound(path.to_path_buf())
            } else {
                DaemonError::Io(err)
            }
        })
    }

    fn initialize_stream(
        stream: UnixStream,
        timeout: Duration,
        deadline: Option<Instant>,
        client_name: &str,
        client_version: &str,
    ) -> Result<Self> {
        let startup_timeout = match deadline {
            Some(deadline) => timeout.min(remaining_before(deadline)?),
            None => timeout,
        }
        .min(HANDSHAKE_TIMEOUT);
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;

        let writer = stream.try_clone()?;
        let reader = BufReader::new(stream);
        let mut client = Self {
            reader,
            writer,
            next_id: 1,
            notifications: Vec::new(),
            poisoned: false,
        };
        client
            .reader
            .get_ref()
            .set_read_timeout(Some(startup_timeout))?;
        client.writer.set_write_timeout(Some(startup_timeout))?;
        let initialize = |client: &mut Self| -> Result<()> {
            client.ws_handshake()?;
            client.initialize(client_name, client_version)
        };
        if let Some(deadline) = deadline {
            client.with_observation_deadline(deadline, initialize)??;
            remaining_before(deadline)?;
        } else {
            initialize(&mut client)?;
        }
        client.reader.get_ref().set_read_timeout(Some(timeout))?;
        client.writer.set_write_timeout(Some(timeout))?;
        Ok(client)
    }

    fn ws_handshake(&mut self) -> Result<()> {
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
        self.writer.write_all(req.as_bytes())?;
        self.writer.flush()?;

        let mut total = 0usize;
        let mut status_line = String::new();
        let n = read_bounded_line(&mut self.reader, &mut status_line, MAX_HTTP_HEADER_BYTES)?;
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
        let _ = self.call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": client_name,
                    "version": client_version
                }
            }),
        )?;
        self.notify("initialized", json!({}))?;
        Ok(())
    }

    pub fn notify(&mut self, method: &str, params: Value) -> Result<()> {
        self.ensure_usable()?;
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
        .map_err(|err| DaemonError::Protocol(err.to_string()))?;
        let result = self.write_ws_frame(0x1, payload.as_bytes());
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
        let id = self.next_id;
        self.next_id += 1;
        let payload = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .map_err(|err| DaemonError::Protocol(err.to_string()))?;
        if let Err(err) = self.write_ws_frame(0x1, payload.as_bytes()) {
            self.poisoned = true;
            return Err(err);
        }

        loop {
            let text = match self.read_ws_text() {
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

    /// The budget is for a dedicated read-only observer connection, never a
    /// socket owning effects. If a read hangs, close that observer socket at
    /// the shared deadline. No reconnect, request replay, or turn interrupt.
    pub fn with_observation_deadline<R>(
        &mut self,
        deadline: Instant,
        observe: impl FnOnce(&mut Self) -> R,
    ) -> Result<R> {
        let observer_socket = self.reader.get_ref().try_clone()?;
        Ok(std::thread::scope(move |scope| {
            let (finished, wait) = std::sync::mpsc::sync_channel(1);
            scope.spawn(move || {
                if matches!(
                    wait.recv_timeout(deadline.saturating_duration_since(Instant::now())),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    let _ = observer_socket.shutdown(std::net::Shutdown::Both);
                }
            });
            let outcome = observe(self);
            let _ = finished.try_send(());
            outcome
        }))
    }

    pub fn drain_notifications(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.notifications)
    }

    /// Read the next application event on a subscribed connection.
    pub fn next_notification(&mut self, timeout: Duration) -> Result<Value> {
        self.ensure_usable()?;
        if !self.notifications.is_empty() {
            return Ok(self.notifications.remove(0));
        }
        let previous = self.reader.get_ref().read_timeout()?;
        self.reader.get_ref().set_read_timeout(Some(timeout))?;
        let frame = self.read_ws_text();
        self.reader.get_ref().set_read_timeout(previous)?;
        let event = frame.and_then(|text| {
            serde_json::from_str(&text).map_err(|err| DaemonError::Protocol(err.to_string()))
        });
        self.poisoned = event.is_err();
        event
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

    pub fn list_threads(
        &mut self,
        limit: u32,
        cursor: Option<&str>,
        source_kinds: &[ThreadSourceKind],
        all_model_providers: bool,
    ) -> Result<ThreadListPage> {
        let mut params = json!({ "limit": limit });
        if let Some(c) = cursor {
            params["cursor"] = Value::String(c.to_owned());
        }
        if !source_kinds.is_empty() {
            params["sourceKinds"] = json!(source_kinds);
        }
        if all_model_providers {
            params["modelProviders"] = json!([]);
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

    /// Unified thread start/resume -> `before_turn(thread_id)` -> `turn/start` sequence
    /// used by daemon transport clients.
    pub fn dispatch_turn<F>(
        &mut self,
        req: &DispatchTurnRequest<'_>,
        before_turn: F,
    ) -> std::result::Result<DispatchTurnOutcome, DispatchTurnError>
    where
        F: FnOnce(&str) -> std::result::Result<(), String>,
    {
        let thread_id = if let Some(tid) = req.thread_id {
            if let Some(wanted_mp) = req.model_provider {
                let raw = self.read_thread_raw(tid, false).map_err(|err| {
                    DispatchTurnError::PreDispatch {
                        code: "codex_thread_read_failed",
                        detail: err.to_string(),
                    }
                })?;
                let actual_mp = raw
                    .get("thread")
                    .unwrap_or(&raw)
                    .get("modelProvider")
                    .or_else(|| raw.get("thread").unwrap_or(&raw).get("model_provider"))
                    .and_then(Value::as_str);
                if let Some(actual) = actual_mp {
                    if actual != wanted_mp {
                        return Err(DispatchTurnError::PreDispatch {
                            code: "codex_model_provider_conflict",
                            detail: format!(
                                "thread {tid} uses model_provider '{actual}', not '{wanted_mp}'"
                            ),
                        });
                    }
                }
            }
            let loaded = self.loaded_threads().unwrap_or_default();
            if !loaded.iter().any(|x| x == tid) {
                if let Err(err) = self.call("thread/resume", json!({ "threadId": tid })) {
                    return Err(DispatchTurnError::PreDispatch {
                        code: "codex_thread_resume_failed",
                        detail: err.to_string(),
                    });
                }
            }
            tid.to_owned()
        } else {
            let mut sp = json!({ "cwd": req.default_cwd });
            if let Some(c) = req.cwd {
                sp["cwd"] = json!(c);
            }
            if let Some(m) = req.model {
                sp["model"] = json!(m);
            }
            if let Some(mp) = req.model_provider {
                sp["modelProvider"] = json!(mp);
            }
            if let Some(ap) = req.approval_policy {
                sp["approvalPolicy"] = json!(ap);
            }
            if let Some(cfg) = req.config {
                sp["config"] = cfg.clone();
            }
            match self.call("thread/start", sp) {
                Ok(res) => match res
                    .get("thread")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    Some(id) => id.to_owned(),
                    None => {
                        return Err(DispatchTurnError::Uncertain {
                            thread_id: None,
                            code: "codex_thread_start_malformed",
                            detail: "thread/start response missing thread.id".to_owned(),
                        });
                    }
                },
                Err(err @ DaemonError::Rpc { .. }) => {
                    return Err(DispatchTurnError::ThreadStartRpcFailed(err.to_string()));
                }
                Err(err) => {
                    return Err(DispatchTurnError::Uncertain {
                        thread_id: None,
                        code: "codex_daemon_transport_lost",
                        detail: err.to_string(),
                    });
                }
            }
        };

        if let Err(detail) = before_turn(&thread_id) {
            return Err(DispatchTurnError::BeforeTurnFailed { thread_id, detail });
        }

        let mut tp = json!({
            "threadId": thread_id,
            "input": [{ "type": "text", "text": req.prompt }]
        });
        if let Some(c) = req.cwd {
            tp["cwd"] = json!(c);
        }
        if let Some(m) = req.model {
            tp["model"] = json!(m);
        }
        if let Some(eff) = req.reasoning_effort {
            tp["effort"] = json!(eff);
        }
        if let Some(ap) = req.approval_policy {
            tp["approvalPolicy"] = json!(ap);
        }
        match self.call("turn/start", tp) {
            Ok(res) => match res
                .get("turn")
                .and_then(|t| t.get("id"))
                .or_else(|| res.get("turnId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                Some(turn_id) => Ok(DispatchTurnOutcome {
                    thread_id,
                    turn_id: turn_id.to_owned(),
                }),
                None => Err(DispatchTurnError::Uncertain {
                    thread_id: Some(thread_id),
                    code: "codex_turn_start_malformed",
                    detail: "turn/start response missing turn id".to_owned(),
                }),
            },
            Err(err @ DaemonError::Rpc { .. }) => Err(DispatchTurnError::TurnStartRpcFailed {
                thread_id,
                detail: err.to_string(),
            }),
            Err(err) => Err(DispatchTurnError::Uncertain {
                thread_id: Some(thread_id),
                code: "codex_daemon_transport_lost",
                detail: err.to_string(),
            }),
        }
    }

    pub fn close(&mut self) {
        let _ = self.write_ws_frame(0x8, &[]);
    }

    fn write_ws_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<()> {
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
        self.writer.write_all(&hdr)?;
        self.writer.write_all(&masked)?;
        self.writer.flush()?;
        Ok(())
    }

    fn read_ws_text(&mut self) -> Result<String> {
        let mut message = Vec::new();
        let mut in_continuation = false;
        loop {
            let mut hdr = [0u8; 2];
            self.reader.read_exact(&mut hdr)?;
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7f) as u64;
            if len == 126 {
                let mut ext = [0u8; 2];
                self.reader.read_exact(&mut ext)?;
                len = u16::from_be_bytes(ext) as u64;
            } else if len == 127 {
                let mut ext = [0u8; 8];
                self.reader.read_exact(&mut ext)?;
                len = u64::from_be_bytes(ext);
            }
            if len as usize > MAX_WS_FRAME_BYTES {
                return Err(DaemonError::Protocol(format!(
                    "incoming WebSocket frame exceeds limit ({len} bytes)"
                )));
            }
            let mask_key = if masked {
                let mut m = [0u8; 4];
                self.reader.read_exact(&mut m)?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len as usize];
            self.reader.read_exact(&mut payload)?;
            if let Some(m) = mask_key {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }

            match opcode {
                0x9 => {
                    // Ping -> reply Pong
                    self.write_ws_frame(0xA, &payload)?;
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
    run_daemon_lifecycle_cli(codex_bin, codex_home, shared_home, "stop")
}

/// Start the managed daemon for a specific `$CODEX_HOME` via official upstream CLI.
pub fn daemon_start_via_cli(
    codex_bin: &Path,
    codex_home: &Path,
    shared_home: Option<&Path>,
) -> Result<()> {
    run_daemon_lifecycle_cli(codex_bin, codex_home, shared_home, "start")
}

/// Restart the managed daemon for a specific `$CODEX_HOME` via official upstream CLI.
pub fn daemon_restart_via_cli(
    codex_bin: &Path,
    codex_home: &Path,
    shared_home: Option<&Path>,
) -> Result<()> {
    run_daemon_lifecycle_cli(codex_bin, codex_home, shared_home, "restart")
}

fn run_daemon_lifecycle_cli(
    codex_bin: &Path,
    codex_home: &Path,
    shared_home: Option<&Path>,
    action: &str,
) -> Result<()> {
    let mut cmd = Command::new(codex_bin);
    cmd.args(["app-server", "daemon", action]);
    configure_daemon_cli_env(&mut cmd, codex_home, shared_home);
    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(DaemonError::Cli(format!(
            "codex app-server daemon {action} exited {}: {}",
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

    fn command_owner_pair() -> (OwnedCommandChannel, BufReader<UnixStream>) {
        let (client, fixture) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        client
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        fixture
            .set_read_timeout(Some(Duration::from_secs(17)))
            .unwrap();
        let wire = DaemonClient {
            reader: BufReader::new(client.try_clone().unwrap()),
            writer: client,
            next_id: 1,
            notifications: Vec::new(),
            poisoned: false,
        };
        (
            OwnedCommandChannel::start(wire).unwrap(),
            BufReader::new(fixture),
        )
    }

    fn next_command(reader: &mut BufReader<UnixStream>) -> Value {
        let (opcode, bytes) = server_read_ws_text(reader);
        assert_eq!(opcode, 1);
        serde_json::from_slice(&bytes).unwrap()
    }

    fn mock_command_reply(reader: &mut BufReader<UnixStream>, value: Value) {
        server_write_ws(reader.get_mut(), true, 1, value.to_string().as_bytes());
    }

    #[test]
    fn command_owner_quiet_past_old_transport_timeout_and_unsolicited_ids_do_not_settle() {
        let (owner, mut fixture) = command_owner_pair();
        let remote = std::thread::spawn(move || {
            let sent = next_command(&mut fixture);
            assert_eq!(sent["method"], "command/exec");
            assert_eq!(sent["params"]["processId"], "quiet");
            // A reverse request can use a numerically identical ID.
            mock_command_reply(
                &mut fixture,
                json!({"jsonrpc":"2.0","method":"test/reverse","id":sent["id"]}),
            );
            mock_command_reply(
                &mut fixture,
                json!({"jsonrpc":"2.0","method":"test/notice"}),
            );
            std::thread::sleep(Duration::from_millis(10_250));
            mock_command_reply(
                &mut fixture,
                json!({"jsonrpc":"2.0","id":sent["id"],"result":{"exitCode":0,"stdout":"","stderr":""}}),
            );
        });
        let timer = Instant::now();
        let result = owner
            .exec(json!({"processId":"quiet"}), Duration::from_secs(14))
            .unwrap();
        println!(
            "mock quiet completion {} ms, no extra turn or approval response",
            timer.elapsed().as_millis()
        );
        assert!(timer.elapsed() >= Duration::from_secs(10));
        assert_eq!(owner.unsolicited_counts(), (1, 1));
        assert_eq!(result["exitCode"], 0);
        remote.join().unwrap();
    }

    #[test]
    fn command_owner_prioritizes_control_and_keeps_foreign_denial_and_exit_separate() {
        let (owner, mut fixture) = command_owner_pair();
        let (foreign, mut foreign_fixture) = command_owner_pair();
        let (started_rx_tx, started_rx) = std::sync::mpsc::channel();
        let (permit_tx, permit_rx) = std::sync::mpsc::channel();
        let io = std::thread::spawn(move || {
            let start = next_command(&mut fixture);
            assert_eq!(start["method"], "command/exec");
            started_rx_tx.send(()).unwrap();
            let control = next_command(&mut fixture);
            assert_eq!(control["method"], "command/exec/terminate");
            assert_eq!(control["params"]["processId"], start["params"]["processId"]);
            mock_command_reply(&mut fixture, json!({"id":control["id"],"result":{}}));
            permit_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            mock_command_reply(
                &mut fixture,
                json!({"id":start["id"],"result":{"exitCode":137,"stdout":"","stderr":""}}),
            );
            // A queued request that already expired must not be sent.
            let (op, _) = server_read_ws_text(&mut fixture);
            assert_eq!(op, 8);
        });
        let other = std::thread::spawn(move || {
            let call = next_command(&mut foreign_fixture);
            assert_eq!(call["params"]["processId"], "one");
            mock_command_reply(
                &mut foreign_fixture,
                json!({"id":call["id"],"error":{"code":-32600,"message":"no active command/exec for process id one"}}),
            );
        });
        std::thread::scope(|scope| {
            let (exit_tx, exit_rx) = std::sync::mpsc::channel();
            let ctl = &owner;
            let initial = scope.spawn(move || {
                let exit = ctl
                    .exec(json!({"processId":"one"}), Duration::from_secs(5))
                    .unwrap();
                exit_tx.send(exit).unwrap();
            });
            started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let queued = scope
                .spawn(|| owner.exec(json!({"processId":"queued-1"}), Duration::from_millis(100)));
            let queued2 = scope
                .spawn(|| owner.exec(json!({"processId":"queued-2"}), Duration::from_millis(100)));
            std::thread::sleep(Duration::from_millis(15));
            assert!(matches!(
                foreign.terminate(json!({"processId":"one"}), Duration::from_secs(2)),
                Err(DaemonError::Rpc { code: -32600, .. })
            ));
            assert_eq!(
                owner
                    .terminate(json!({"processId":"one"}), Duration::from_secs(2))
                    .unwrap(),
                json!({})
            );
            assert!(exit_rx.try_recv().is_err());
            assert!(queued.join().unwrap().is_err());
            assert!(queued2.join().unwrap().is_err());
            permit_tx.send(()).unwrap();
            assert_eq!(
                exit_rx.recv_timeout(Duration::from_secs(2)).unwrap()["exitCode"],
                137
            );
            initial.join().unwrap();
        });
        drop(owner);
        io.join().unwrap();
        other.join().unwrap();
    }

    #[test]
    fn observation_deadline_unblocks_quiet_rpc_without_sending_cancellation_or_effect() {
        let (client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut wire = DaemonClient {
            reader: BufReader::new(client.try_clone().unwrap()),
            writer: client,
            next_id: 1,
            notifications: Vec::new(),
            poisoned: false,
        };
        let reader = std::thread::spawn(move || {
            let mut fixture = BufReader::new(server);
            let request = next_command(&mut fixture);
            assert_eq!(request["method"], "thread/read");
            // Leave the designated observer response pending until its own socket closes.
            let mut next = [0];
            assert_eq!(fixture.read(&mut next).unwrap(), 0);
        });
        let now = Instant::now();
        let outcome = wire
            .with_observation_deadline(now + Duration::from_millis(70), |c| {
                c.call("thread/read", json!({"threadId":"t","includeTurns":false}))
            })
            .unwrap();
        assert!(outcome.is_err());
        assert!(now.elapsed() < Duration::from_secs(2));
        println!(
            "observer quiet RPC interrupted at {} ms without effect",
            now.elapsed().as_millis()
        );
        reader.join().unwrap();
    }

    #[test]
    fn command_owner_delivery_loss_does_not_retry() {
        let (owner, mut fixture) = command_owner_pair();
        let io = std::thread::spawn(move || {
            let first = next_command(&mut fixture);
            assert_eq!(first["method"], "command/exec");
            fixture
                .get_mut()
                .shutdown(std::net::Shutdown::Both)
                .unwrap();
        });
        let failed = owner
            .exec(json!({"processId":"drop"}), Duration::from_secs(2))
            .unwrap_err();
        assert!(failed.to_string().contains("result unknown"));
        io.join().unwrap();
        let retry = owner
            .terminate(json!({"processId":"drop"}), Duration::from_secs(1))
            .unwrap_err();
        assert!(
            retry.to_string().contains("not dispatched")
                || retry.to_string().contains("result unknown")
        );
    }

    #[test]
    fn mock_ws_daemon_rpc_notifications_ping_fragmentation_and_busy_detection() {
        let root = temp_dir("codex-dc-ws");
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
                            json!({"id": id, "result": {"userAgent": "mock/0.171.0"}}).to_string();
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
            poisoned: false,
        };
        assert!(client.call("mutating/request", json!({})).is_err());
        assert!(client.poisoned);
        let second = client.call("mutating/request", json!({})).unwrap_err();
        assert!(matches!(second, DaemonError::Protocol(message) if message.contains("unusable")));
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
#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
mod observer_first_connect_tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener};

    // Saturated private listener, not a model daemon.
    #[test]
    fn native_wait_deadline_covers_saturated_first_unix_connect() {
        let tmp = std::env::temp_dir().join(format!("obs-q-{}", std::process::id()));
        let control = tmp.join("app-server-control");
        fs::create_dir_all(&control).unwrap();
        let path = tmp.join("q");
        let listener = UnixListener::bind(&path).unwrap();
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let occupied = UnixStream::connect(&path).unwrap();
        symlink(
            "/proc/self/fd/35/q",
            control.join("app-server-control.sock"),
        )
        .unwrap();

        let started = Instant::now();
        let budget = Duration::from_millis(55);
        let connected = DaemonClient::connect_observer_until(
            &tmp,
            &tmp,
            started + budget,
            Duration::from_secs(10),
            "fixture-deadline",
            "0.1",
        );
        let elapsed = started.elapsed();
        drop(occupied);
        drop(listener);
        fs::remove_dir_all(&tmp).unwrap();
        let Err(DaemonError::Io(e)) = connected else {
            panic!("saturated private listener did not return an I/O timeout");
        };
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        println!(
            "actual_wait_first_unix_connect budget_ms=55 elapsed_ms={} upstream_handshakes=0",
            elapsed.as_millis()
        );
        assert!(elapsed >= budget && elapsed < Duration::from_millis(190));
    }
}
