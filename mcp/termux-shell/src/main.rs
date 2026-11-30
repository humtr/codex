//! `@TermuxShell` — standalone independent Termux app-UID MCP host shell worker.
//!
//! Zero dependency on Codex Core, `chatgpt-provider`, or Linux AppHost.
//! Exposes one arbitrary-command shell tool with atomic `call_id`
//! transport deduplication receipts and the common MCP annotation contract.

use mcp_kit::{
    base64_encode, receipt_transition_failure, receipt_uncertain, serve_stdio, sha256_hex,
    validate_call_id, McpHandler, ReceiptClaim, ReceiptStore, ToolDef, MAX_RECEIPT_BYTES,
};
use serde_json::{json, Value};
use std::env;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const RECEIPT_SCHEMA: &str = "termux-mcp-shell-receipt";
const MAX_COMMAND_BYTES: usize = 32 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MAX_TIMEOUT_MS: u64 = 600_000;

fn tool_def() -> ToolDef {
    ToolDef::new(
        "termux_shell",
        "Independent Termux app-UID host shell (zero dependency on Codex, Provider, or Linux AppHost). \
         One MCP tool only: supply a stable call_id and resend the exact same arguments after uncertain \
         delivery to retrieve the original receipt without re-executing.",
        json!({
            "type": "object",
            "properties": {
                "call_id": { "type": "string", "minLength": 1, "maxLength": 160 },
                "command": { "type": "string", "minLength": 1, "maxLength": 32768 },
                "cwd": { "type": "string", "description": "Absolute working directory; defaults to Termux HOME" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 600000 }
            },
            "required": ["call_id", "command"],
            "additionalProperties": false
        }),
        true,
    )
}

fn fail(reason: &'static str) -> Value {
    json!({
        "state": "rejected",
        "executed": false,
        "error": reason
    })
}

const DEFAULT_TERMUX_PREFIX: &str = "/data/data/com.termux/files/usr";

fn default_receipt_root() -> Result<PathBuf, &'static str> {
    if let Some(custom) = env::var_os("TERMUX_SHELL_RECEIPT_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(custom));
    }
    let prefix = env::var_os("PREFIX")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_TERMUX_PREFIX));
    Ok(prefix.join("var/tmp/termux-mcp-shell-receipts"))
}

fn default_shell_path() -> Result<PathBuf, &'static str> {
    if let Some(prefix) = env::var_os("PREFIX").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(prefix).join("bin/sh");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    let fallback = PathBuf::from("/bin/sh");
    if fallback.is_file() {
        return Ok(fallback);
    }
    Err("termux_shell_binary_unavailable")
}

struct ProcessGroupGuard(Option<Child>);

impl ProcessGroupGuard {
    /// Observe without reaping: the owned leader must continue reserving
    /// its PID/PGID until every possible group signal has been issued.
    fn exited(&self) -> io::Result<bool> {
        let child = self
            .0
            .as_ref()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::ECHILD))?;
        loop {
            let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::waitid(
                    libc::P_PID,
                    child.id(),
                    &mut status,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            } == 0
            {
                return Ok(unsafe { status.si_pid() } != 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// One cleanup for normal exit, timeout, observation failure and drop.
    /// An ECHILD refuses signaling a numeric group whose ownership was lost.
    fn finish(&mut self) -> io::Result<ExitStatus> {
        self.exited()?;
        let mut child = self.0.take().expect("verified owned child");
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        // Also cover a leader that moved out of its original group. Its
        // PID is still reserved; no numeric signal is issued after wait.
        let _ = child.kill();
        child.wait()
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if self.0.is_some() {
            let _ = self.finish();
        }
    }
}

struct StreamCapture {
    stop: Arc<OnceLock<Instant>>,
    handle: Option<thread::JoinHandle<(Vec<u8>, bool)>>,
}

impl StreamCapture {
    fn set_nonblocking(stream: &impl AsRawFd) -> io::Result<()> {
        let fd = stream.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn wait_readable(fd: libc::c_int, timeout: Duration) {
        let millis = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe {
            libc::poll(&mut pfd, 1, millis);
        }
    }

    fn spawn<R: Read + AsRawFd + Send + 'static>(
        mut stream: R,
        stop: Arc<OnceLock<Instant>>,
    ) -> Self {
        let stopping = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut output = Vec::new();
            let mut truncated = false;
            loop {
                let remaining = stopping
                    .get()
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()));
                let expired = remaining.is_some_and(|duration| duration.is_zero());
                // Try the nonblocking read once at the deadline to distinguish
                // a closed pipe from one still held by a detached writer.
                match stream.read(&mut buf) {
                    Ok(0) => return (output, truncated),
                    Ok(n) => {
                        let room = MAX_OUTPUT_BYTES - output.len();
                        output.extend_from_slice(&buf[..room.min(n)]);
                        truncated |= n > room;
                        if expired {
                            return (output, true);
                        }
                    }
                    Err(err) if !expired && err.kind() == io::ErrorKind::WouldBlock => {
                        let poll_interval = Duration::from_millis(10);
                        let wait =
                            remaining.map_or(poll_interval, |duration| duration.min(poll_interval));
                        Self::wait_readable(stream.as_raw_fd(), wait);
                    }
                    Err(err) if !expired && err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return (output, true),
                }
            }
        });
        Self {
            handle: Some(handle),
            stop,
        }
    }

    fn request_stop(&self) {
        self.stop
            .get_or_init(|| Instant::now() + Duration::from_millis(100));
    }

    fn collect(&mut self) -> (Vec<u8>, bool) {
        self.request_stop();
        self.handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or((Vec::new(), true))
    }
}

impl Drop for StreamCapture {
    fn drop(&mut self) {
        self.request_stop();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_shell_command(script: &str, cwd: &Path, timeout_ms: u64, shell: &Path) -> Value {
    let mut cmd = Command::new(shell);
    cmd.arg("-c")
        .arg(script)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => {
            return json!({
                "state": "spawn_failed",
                "executed": false,
                "error": "termux_shell_spawn_failed"
            });
        }
    };

    let pid = child.id() as i32;
    let mut group = ProcessGroupGuard(Some(child));
    let child = group.0.as_mut().expect("owned child");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    if StreamCapture::set_nonblocking(&stdout)
        .and_then(|()| StreamCapture::set_nonblocking(&stderr))
        .is_err()
    {
        let _ = group.finish();
        return json!({"state":"delivery_unknown","executed":true,"error":"termux_shell_capture_failed"});
    }
    let stop = Arc::new(OnceLock::new());
    let mut stdout = StreamCapture::spawn(stdout, Arc::clone(&stop));
    let mut stderr = StreamCapture::spawn(stderr, stop);

    let started = Instant::now();
    let deadline = started + Duration::from_millis(timeout_ms);
    let observed = loop {
        match group.exited() {
            Ok(true) => break Ok(false),
            Ok(false) => {
                if Instant::now() >= deadline {
                    break Ok(true);
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(error) => break Err(error),
        }
    };

    // Stop remaining group members before reaping their leader, then let
    // both readers share one bounded drain window. Errors use the same owner.
    let status = group.finish();
    let (timed_out, status) = match (observed, status) {
        (Ok(timed_out), Ok(status)) => (timed_out, status),
        _ => {
            return json!({
                "state": "delivery_unknown",
                "executed": true,
                "error": "termux_shell_wait_failed"
            });
        }
    };
    stdout.request_stop();
    let (out, out_truncated) = stdout.collect();
    let (err, err_truncated) = stderr.collect();

    let mut outcome = json!({
        "state": if timed_out { "timed_out" } else { "exited" },
        "executed": true,
        "pid": pid,
        "exit_code": status.code(),
        "signal": status.signal(),
        "timed_out": timed_out,
        "duration_ms": started.elapsed().as_millis() as u64,
        "stdout": String::from_utf8_lossy(&out),
        "stderr": String::from_utf8_lossy(&err),
        "stdout_truncated": out_truncated,
        "stderr_truncated": err_truncated,
        "cwd": cwd.to_string_lossy()
    });
    if needs_base64(&out) {
        outcome["stdout_base64"] = json!(base64_encode(&out));
    }
    if needs_base64(&err) {
        outcome["stderr_base64"] = json!(base64_encode(&err));
    }
    fit_outcome_for_receipt(&mut outcome, &out, &err);
    outcome
}

fn needs_base64(bytes: &[u8]) -> bool {
    !bytes.is_empty() && (std::str::from_utf8(bytes).is_err() || bytes.contains(&0))
}

fn fit_outcome_for_receipt(outcome: &mut Value, raw_out: &[u8], raw_err: &[u8]) {
    // `MAX_OUTPUT_BYTES` base64 (<= ~175 KiB combined) always fits inside `MAX_RECEIPT_BYTES`
    // (520 KiB). However, binary control bytes in `stdout`/`stderr` JSON strings expand up to 6x
    // (`\u00XX`), which can push both fields past `MAX_RECEIPT_BYTES` and break `call_id` replay.
    // Trim only the UTF-8 display strings if needed while preserving lossless `*_base64`.
    const ENVELOPE_HEADROOM: usize = 1024;
    let limit = (MAX_RECEIPT_BYTES as usize).saturating_sub(ENVELOPE_HEADROOM);
    if outcome.to_string().len() <= limit {
        return;
    }
    if !raw_out.is_empty() && outcome.get("stdout_base64").is_none() {
        outcome["stdout_base64"] = json!(base64_encode(raw_out));
    }
    if !raw_err.is_empty() && outcome.get("stderr_base64").is_none() {
        outcome["stderr_base64"] = json!(base64_encode(raw_err));
    }
    let encoded_len = outcome.to_string().len();
    if encoded_len <= limit {
        return;
    }
    let text_sizes = ["stdout", "stderr"].map(|key| outcome[key].to_string().len() - 2);
    let fixed_size = encoded_len - text_sizes.iter().sum::<usize>();
    let budget = limit.saturating_sub(fixed_size);
    let caps = [
        (budget / 2).max(budget.saturating_sub(text_sizes[1])),
        (budget / 2).max(budget.saturating_sub(text_sizes[0])),
    ];
    for (key, cap) in ["stdout", "stderr"].into_iter().zip(caps) {
        let text = outcome[key].as_str().expect("shell output text");
        let mut remaining = cap;
        let prefix_bytes = text
            .chars()
            .take_while(|c| {
                let size = match c {
                    '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
                    '\u{0}'..='\u{1f}' => 6,
                    _ => c.len_utf8(),
                };
                if let Some(left) = remaining.checked_sub(size) {
                    remaining = left;
                    true
                } else {
                    false
                }
            })
            .map(char::len_utf8)
            .sum();
        if prefix_bytes < text.len() {
            outcome[key] = json!(text[..prefix_bytes]);
            outcome[format!("{key}_text_truncated")] = json!(true);
        }
    }
}

fn execute_with(receipt_root: &Path, shell: Option<&Path>, args: &Value) -> Value {
    if !args.as_object().is_some_and(|v| {
        v.keys()
            .all(|k| matches!(k.as_str(), "call_id" | "command" | "cwd" | "timeout_ms"))
    }) {
        return fail("termux_arguments_invalid");
    }
    let call_id = match validate_call_id(args) {
        Ok(id) => id,
        Err(_) => return fail("termux_call_id_invalid"),
    };
    let script = match args["command"].as_str() {
        Some(v) if !v.trim().is_empty() && v.len() <= MAX_COMMAND_BYTES && !v.contains('\0') => v,
        _ => return fail("termux_command_invalid"),
    };
    // Only request shape participates here. Resolve mutable default HOME,
    // cwd existence and shell availability after the historical claim check.
    let cwd_arg = match args.get("cwd") {
        Some(Value::String(v)) if Path::new(v).is_absolute() && !v.contains('\0') => Some(v),
        None => None,
        _ => return fail("termux_cwd_invalid"),
    };
    let timeout_ms = match args.get("timeout_ms") {
        None => DEFAULT_TIMEOUT_MS,
        Some(v) => match v.as_u64() {
            Some(ms) if (1000..=MAX_TIMEOUT_MS).contains(&ms) => ms,
            _ => return fail("termux_timeout_invalid"),
        },
    };

    let store = match ReceiptStore::open(
        receipt_root.to_path_buf(),
        RECEIPT_SCHEMA,
        "termux_call_id_payload_conflict",
    ) {
        Ok(s) => s,
        Err(err) => return receipt_uncertain(err),
    };

    let primary_fp = sha256_hex(
        json!([
            "termux-shell",
            script,
            args.get("cwd"),
            args.get("timeout_ms")
        ])
        .to_string()
        .as_bytes(),
    );

    let receipt_token = match store.claim(call_id, &primary_fp, &[&primary_fp]) {
        ReceiptClaim::Acquired(p) => p,
        ReceiptClaim::Existing(v) => return v,
        ReceiptClaim::Rejected(err) => return fail(err),
    };

    let no_effect = |reason| {
        let observed = fail(reason);
        match store.release_not_sent(&receipt_token) {
            Ok(()) => observed,
            Err(error) => {
                receipt_transition_failure("termux_receipt_release_failed", error, observed)
            }
        }
    };
    let cwd = match cwd_arg {
        Some(v) => PathBuf::from(v),
        None => match env::var_os("HOME").filter(|v| !v.is_empty()) {
            Some(v) => PathBuf::from(v),
            None => return no_effect("termux_home_unavailable"),
        },
    };
    if !cwd.is_dir() {
        return no_effect("termux_cwd_not_found");
    }
    let shell = match shell
        .map(Path::to_path_buf)
        .map_or_else(default_shell_path, Ok)
    {
        Ok(shell) => shell,
        Err(error) => return no_effect(error),
    };
    let mut outcome = run_shell_command(script, &cwd, timeout_ms, &shell);
    outcome["replay_safe"] = json!(true);
    if let Err(err) = store.commit(&receipt_token, &outcome) {
        return receipt_transition_failure("termux_receipt_commit_failed", err, outcome);
    }
    if let Err(err) = store.compact_settled(512) {
        outcome["receipt_retention_error"] = json!(err);
    }
    outcome
}

struct TermuxShellServer {
    receipt_root: Option<PathBuf>,
    shell_path: Option<PathBuf>,
}

impl McpHandler for TermuxShellServer {
    fn server_name(&self) -> &str {
        "TermuxShell"
    }

    fn server_version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn tools(&self) -> Vec<ToolDef> {
        vec![tool_def()]
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> (Value, bool) {
        let result = if name != "termux_shell" {
            fail("termux_shell_tool_unknown")
        } else {
            let root_res = match &self.receipt_root {
                Some(p) => Ok(p.clone()),
                None => default_receipt_root(),
            };
            match root_res {
                Ok(root) => execute_with(&root, self.shell_path.as_deref(), arguments),
                Err(e) => fail(e),
            }
        };
        let is_error = matches!(
            result["state"].as_str(),
            Some("rejected" | "delivery_unknown" | "spawn_failed" | "timed_out")
        );
        (result, is_error)
    }
}

fn print_help() {
    println!(
        "termux-shell-mcp {} — independent @TermuxShell MCP stdio worker\n\n\
         Usage:\n\
         \x20 termux-shell-mcp                   Run MCP stdio JSON-RPC 2.0 server\n\
         \x20 termux-shell-mcp --describe-tools  Print static tools/list JSON and exit\n\
         \x20 termux-shell-mcp --version         Print version and exit\n\
         \x20 termux-shell-mcp --help            Show this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help") if args.len() == 1 => {
            print_help();
            return;
        }
        Some("-V" | "--version") if args.len() == 1 => {
            println!("termux-shell-mcp {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--describe-tools") if args.len() == 1 => {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "tools": [tool_def().to_mcp_json()] }))
                    .unwrap()
            );
            return;
        }
        None => {}
        Some(other) => {
            eprintln!("termux-shell-mcp: unknown argument '{other}' (try --help)");
            std::process::exit(2);
        }
    }

    let mut server = TermuxShellServer {
        receipt_root: None,
        shell_path: None,
    };
    if let Err(err) = serve_stdio(&mut server) {
        eprintln!("termux-shell-mcp: stdio loop error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_kit::{handle_message, serve_io};
    use std::fs::{self, DirBuilder};
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn fixture() -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "termux-shell-mcp-test-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        dir
    }

    fn sh() -> PathBuf {
        default_shell_path().unwrap()
    }

    fn capture_pipe() -> (fs::File, fs::File) {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        unsafe { (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1])) }
    }

    fn process_group(script: &str) -> ProcessGroupGuard {
        ProcessGroupGuard(Some(
            Command::new(sh())
                .args(["-c", script])
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        ))
    }

    fn wait_observed(group: &ProcessGroupGuard) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !group.exited().unwrap() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn group_owner_retains_leader_until_cleanup_and_refuses_lost_ownership() {
        let mut group = process_group("exit 7");
        wait_observed(&group);
        assert!(
            group.exited().unwrap(),
            "observation must not reap the leader"
        );
        assert_eq!(group.finish().unwrap().code(), Some(7));
        assert!(
            group.0.is_none(),
            "reaping consumes all signaling authority"
        );
        assert_eq!(
            group.finish().unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );

        let mut lost = process_group("exit 9");
        wait_observed(&lost);
        // Simulate a competing parent reaper: even the cleanup/error path
        // must refuse signaling after the kernel says this child is gone.
        assert_eq!(lost.0.as_mut().unwrap().wait().unwrap().code(), Some(9));
        assert_eq!(
            lost.exited().unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert_eq!(
            lost.finish().unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        drop(lost);
    }

    #[test]
    fn dropping_group_owner_after_parent_error_terminates_and_reaps_only_its_child() {
        let mut sibling = process_group("sleep 30");
        let failed = |group: ProcessGroupGuard| -> io::Result<()> {
            let _owned = group;
            Err(io::Error::other("fixture parent observation failed"))
        };
        let child = process_group("sleep 30");
        let pid = child.0.as_ref().unwrap().id() as i32;
        assert!(failed(child).is_err());
        let mut status = 0;
        assert_eq!(
            unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(
            !sibling.exited().unwrap(),
            "another process group stays alive"
        );
        assert_eq!(sibling.finish().unwrap().signal(), Some(libc::SIGKILL));
    }

    // A signal and pipe EOF are not a wait receipt for a non-child process.
    // Observe its terminal state within the caller's existing deadline; never
    // accept an alive descendant or hide a permission/other procfs error.
    fn assert_descendant_terminated(pid: u32, deadline: Instant) {
        loop {
            let observed = fs::read_to_string(format!("/proc/{pid}/stat"));
            let observed_at = Instant::now();
            match observed {
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        || error.raw_os_error() == Some(libc::ESRCH) =>
                {
                    assert!(
                        observed_at < deadline,
                        "owned descendant {pid} was absent, but not observed within the deadline"
                    );
                    return;
                }
                Err(error) => panic!("cannot observe owned descendant {pid}: {error}"),
                Ok(stat) => {
                    let state = stat.rsplit_once(')').unwrap().1.trim_start();
                    if state.starts_with('Z') {
                        assert!(
                            observed_at < deadline,
                            "owned descendant {pid} was terminal, but not observed within the deadline"
                        );
                        return;
                    }
                    let remaining = deadline
                        .checked_duration_since(observed_at)
                        .filter(|remaining| !remaining.is_zero())
                        .unwrap_or_else(|| {
                            panic!("owned descendant {pid} is still nonterminal: {state}")
                        });
                    thread::sleep(remaining.min(Duration::from_millis(5)));
                }
            }
        }
    }

    #[test]
    fn normal_exit_cleans_descendants_without_losing_original_exit_status() {
        let root = fixture();
        let child_pid = root.join("child.pid");
        let script = format!(
            "sleep 30 & echo $! > '{}'; printf completed; exit 7",
            child_pid.display()
        );
        let started = Instant::now();
        let result = run_shell_command(&script, &root, 1000, &sh());
        assert_eq!(result["state"], "exited");
        assert_eq!(result["exit_code"], 7);
        assert_eq!(result["signal"], Value::Null);
        assert_eq!(result["stdout"], "completed");
        assert!(!result["stdout_truncated"].as_bool().unwrap());
        let pid: u32 = fs::read_to_string(&child_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_descendant_terminated(pid, started + Duration::from_secs(2));
        assert!(started.elapsed() < Duration::from_secs(2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn expired_capture_distinguishes_eof_from_a_detached_writer() {
        for closed in [true, false] {
            let (reader, writer) = capture_pipe();
            let mut writer = Some(writer);
            if closed {
                drop(writer.take());
            }
            StreamCapture::set_nonblocking(&reader).unwrap();
            let deadline = Arc::new(OnceLock::from(Instant::now()));
            let mut capture = StreamCapture::spawn(reader, deadline);
            assert_eq!(capture.collect(), (Vec::new(), !closed));
        }
    }

    #[test]
    fn capture_closes_reader_when_a_writer_outlives_the_command() {
        use std::io::Write;

        let (reader, mut writer) = capture_pipe();
        StreamCapture::set_nonblocking(&reader).unwrap();
        let mut capture = StreamCapture::spawn(reader, Arc::new(OnceLock::new()));
        writer.write_all(b"captured before exit").unwrap();
        let (output, truncated) = capture.collect();
        assert_eq!(output, b"captured before exit");
        assert!(truncated);
        assert_eq!(
            writer.write(b"late").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn direct_host_shell_executes_and_exact_retry_never_repeats_effect() {
        let root = fixture();
        let marker = root.join("effect");
        let script = format!(
            "printf 'HOST_MCP_OK\\n'; printf x >> '{}'",
            marker.display()
        );
        let args = json!({"call_id": "same-effect", "command": script, "cwd": root});

        let first = execute_with(&root, Some(&sh()), &args);
        assert_eq!(first["exit_code"], 0);
        assert_eq!(first["stdout"], "HOST_MCP_OK\n");
        assert_eq!(first["replay_safe"], true);

        let replay = execute_with(&root, Some(&sh()), &args);
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(replay["stdout"], "HOST_MCP_OK\n");
        assert_eq!(fs::read(&marker).unwrap(), b"x");

        let mut changed = args;
        changed["command"] = json!("printf unwanted >> effect");
        assert_eq!(
            execute_with(&root, Some(&sh()), &changed)["error"],
            "termux_call_id_payload_conflict"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn original_stdio_result_survives_removed_cwd_and_unavailable_shell() {
        let root = fixture();
        let cwd = root.join("cwd");
        fs::create_dir(&cwd).unwrap();
        let receipts = root.join("receipts");
        let marker = root.join("effect");
        let args = json!({"call_id":"historical", "cwd":cwd,
            "command":format!("printf x >> '{}'; printf original", marker.display())});
        let mut srv = TermuxShellServer {
            receipt_root: Some(receipts.clone()),
            shell_path: Some(sh()),
        };
        let rpc = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"termux_shell","arguments":args}});
        let run = |srv: &mut TermuxShellServer| {
            let mut out = Vec::new();
            serve_io(srv, format!("{rpc}\n").as_bytes(), &mut out).unwrap();
            let response: Value = serde_json::from_slice(&out).unwrap();
            assert_eq!(response["result"]["isError"], false);
            serde_json::from_str::<Value>(
                response["result"]["content"][0]["text"].as_str().unwrap(),
            )
            .unwrap()
        };
        assert_eq!(run(&mut srv)["stdout"], "original");
        fs::remove_dir(&cwd).unwrap();
        let mut reopened = TermuxShellServer {
            receipt_root: Some(receipts.clone()),
            shell_path: Some(root.join("missing-shell")),
        };
        let replay = run(&mut reopened);
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(replay["stdout"], "original");
        let mut conflict = args.clone();
        conflict["command"] = json!("printf wrong");
        assert_eq!(
            execute_with(&receipts, None, &conflict)["error"],
            "termux_call_id_payload_conflict"
        );
        assert_eq!(fs::read(marker).unwrap(), b"x");
        let retry = json!({"call_id":"not-sent", "cwd":cwd, "command":"printf admitted"});
        assert_eq!(
            execute_with(&receipts, Some(&sh()), &retry)["error"],
            "termux_cwd_not_found"
        );
        let mut different = retry.clone();
        different["command"] = json!("printf wrong");
        assert_eq!(
            execute_with(&receipts, Some(&sh()), &different)["error"],
            "termux_call_id_payload_conflict"
        );
        fs::create_dir(&cwd).unwrap();
        assert_eq!(
            execute_with(&receipts, Some(&sh()), &retry)["stdout"],
            "admitted"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn actual_shell_retirement_preserves_original_nonreplay_identity() {
        let root = fixture();
        let receipts = root.join("receipts");
        let marker = root.join("effect");
        let args = json!({"call_id":"expired-shell","cwd":root,
            "command":format!("printf x >> '{}'; printf old", marker.display())});
        let first = execute_with(&receipts, Some(&sh()), &args);
        assert_eq!(first["stdout"], "old");
        let store = ReceiptStore::open(
            receipts.clone(),
            RECEIPT_SCHEMA,
            "termux_call_id_payload_conflict",
        )
        .unwrap();
        let old = store.receipt_path("expired-shell");
        fs::File::open(&old)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1)),
            )
            .unwrap();
        // Seed bounded real receipt transitions, not 512 process launches.
        for i in 0..512 {
            let id = format!("retention-{i}");
            let ReceiptClaim::Acquired(token) = store.claim(&id, &id, &[&id]) else {
                panic!("claim")
            };
            store
                .commit(&token, &json!({"state":"exited","executed":true}))
                .unwrap();
        }
        let next = execute_with(
            &receipts,
            Some(&sh()),
            &json!({"call_id":"next","cwd":root,"command":"printf next"}),
        );
        assert_eq!(next["stdout"], "next");
        assert!(next.get("receipt_retention_error").is_none());
        let expired = execute_with(&receipts, Some(&sh()), &args);
        assert_eq!(expired["error"], "receipt_expired");
        assert_eq!(expired["executed"], "unknown");
        let mut conflict = args.clone();
        conflict["timeout_ms"] = json!(2000);
        assert_eq!(
            execute_with(&receipts, Some(&sh()), &conflict)["error"],
            "termux_call_id_payload_conflict"
        );
        let retained: Value = serde_json::from_slice(&fs::read(old).unwrap()).unwrap();
        assert_eq!(retained["state"], "expired");
        assert_eq!(
            retained["outcome_digest"],
            sha256_hex(first.to_string().as_bytes())
        );
        assert_eq!(fs::read(marker).unwrap(), b"x");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn timeout_terminates_owned_private_process_group_and_preserves_partial_output() {
        let root = fixture();
        let pid_file = root.join("child.pid");
        let script = format!(
            "printf 'BEFORE_TIMEOUT\\n'; (sleep 30) & echo $! > '{}'; wait",
            pid_file.display()
        );
        let res = execute_with(
            &root,
            Some(&sh()),
            &json!({"call_id": "to-1", "command": script, "cwd": root, "timeout_ms": 1000}),
        );
        assert_eq!(res["state"], "timed_out");
        assert_eq!(res["timed_out"], true);
        assert!(res["stdout"].as_str().unwrap().contains("BEFORE_TIMEOUT"));
        let bg_pid: i32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_descendant_terminated(bg_pid as u32, Instant::now() + Duration::from_millis(80));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn output_truncation_and_corrupt_receipt_handled_fail_closed() {
        let root = fixture();
        let res = execute_with(
            &root,
            Some(&sh()),
            &json!({"call_id": "bounded", "command": "head -c 70000 /dev/zero", "cwd": root}),
        );
        assert_eq!(res["exit_code"], 0);
        assert_eq!(res["stdout"].as_str().unwrap().len(), MAX_OUTPUT_BYTES);
        assert_eq!(res["stdout_truncated"], true);

        // Corrupt receipt -> delivery_unknown
        let bad_path = root.join(format!("{}.json", sha256_hex(b"corrupt")));
        fs::write(&bad_path, b"{\"schema\":\"wrong\",\"state\":\"settled\"}").unwrap();
        fs::set_permissions(&bad_path, fs::Permissions::from_mode(0o600)).unwrap();
        let corrupt = execute_with(
            &root,
            Some(&sh()),
            &json!({"call_id": "corrupt", "command": "echo nope", "cwd": root}),
        );
        assert_eq!(corrupt["state"], "delivery_unknown");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mcp_stdio_exposes_exactly_one_tool_with_uniform_annotations() {
        let root = fixture();
        let mut srv = TermuxShellServer {
            receipt_root: Some(root.clone()),
            shell_path: Some(sh()),
        };
        let list_resp = handle_message(
            &mut srv,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
        )
        .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "termux_shell");
        assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
        assert_eq!(tools[0]["annotations"]["destructiveHint"], false);
        assert_eq!(tools[0]["annotations"]["openWorldHint"], false);
        assert_eq!(tools[0]["annotations"]["idempotentHint"], true);

        let input = format!(
            "{}\n{}\n",
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"termux_shell","arguments":{"call_id":"stdio-1","command":"printf ok","cwd":root}}})
        );
        let mut out = Vec::new();
        serve_io(&mut srv, input.as_bytes(), &mut out).unwrap();
        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["result"]["isError"], false);
        let payload: Value =
            serde_json::from_str(lines[1]["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["stdout"], "ok");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn process_group_killed_descendant_and_dual_binary_streams_preserve_flags_and_replay() {
        let root = fixture();

        // Killed process-group child closing its write FD within the grace window must NOT set truncated=true.
        let pg_res = execute_with(
            &root,
            Some(&sh()),
            &json!({
                "call_id": "pg-no-false-trunc",
                "command": "sleep 5 & echo PG_OK",
                "cwd": root
            }),
        );
        assert_eq!(pg_res["exit_code"], 0);
        assert_eq!(pg_res["stdout"], "PG_OK\n");
        assert!(pg_res.get("stdout_base64").is_none());
        assert!(pg_res.get("stderr_base64").is_none());
        assert_eq!(pg_res["stdout_truncated"], false);
        assert_eq!(pg_res["stderr_truncated"], false);
        assert_eq!(pg_res["replay_safe"], true);

        // Non-UTF-8 binary output MUST still attach lossless stdout_base64 while leaving empty stderr clean.
        let non_utf8 = execute_with(
            &root,
            Some(&sh()),
            &json!({
                "call_id": "non-utf8-binary",
                "command": "printf '\\377\\376'",
                "cwd": root
            }),
        );
        assert_eq!(non_utf8["exit_code"], 0);
        assert_eq!(non_utf8["stdout_base64"], "//4=");
        assert!(non_utf8.get("stderr_base64").is_none());

        // Dual 64 KiB NUL bytes expand JSON strings beyond MAX_RECEIPT_BYTES unless trimmed;
        // lossless base64 and call_id replay MUST still commit cleanly.
        let bin_args = json!({
            "call_id": "dual-64k-nul",
            "command": "head -c 65536 /dev/zero; head -c 65536 /dev/zero >&2",
            "cwd": root
        });
        let first = execute_with(&root, Some(&sh()), &bin_args);
        assert_eq!(first["exit_code"], 0);
        assert_eq!(first["replay_safe"], true);
        assert!(first.get("receipt_error").is_none());
        assert_eq!(first["stdout_truncated"], false);
        assert_eq!(first["stderr_truncated"], false);
        assert_eq!(first["stdout_base64"].as_str().unwrap().len(), 87_384);
        assert_eq!(first["stderr_base64"].as_str().unwrap().len(), 87_384);

        let replay = execute_with(&root, Some(&sh()), &bin_args);
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(replay["stdout_base64"], first["stdout_base64"]);
        assert_eq!(replay["stderr_base64"], first["stderr_base64"]);

        let _ = fs::remove_dir_all(&root);
    }
}
