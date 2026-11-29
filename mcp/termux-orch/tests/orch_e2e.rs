use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn tmp_dir(prefix: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = env::temp_dir().join(format!("{prefix}-{}-{ns}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    d
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_termux-orch"))
}

#[test]
fn cli_flags_describe_tools_and_compiled_stdio_circuit_breaker_and_replay() {
    let root = tmp_dir("termux-orch-bin");
    let state_dir = root.join("orch");
    let rcpt_dir = root.join("rcpts");

    // 1. --version and --describe-tools
    let ver = Command::new(bin_path()).arg("--version").output().unwrap();
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).starts_with("termux-orch "));

    let desc = Command::new(bin_path())
        .arg("--describe-tools")
        .output()
        .unwrap();
    assert!(desc.status.success());
    let desc_json: Value = serde_json::from_slice(&desc.stdout).unwrap();
    assert_eq!(desc_json["tools"].as_array().unwrap().len(), 6);

    // 2. Compiled stdio MCP server: initialize -> tools/list -> create -> replay -> conflict -> cancel
    let mut child = Command::new(bin_path())
        .arg("mcp")
        .env("ORCH_STATE_DIR", &state_dir)
        .env("ORCH_RECEIPT_DIR", &rcpt_dir)
        .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
        .env("ORCH_NOTIFY_CMD", "/bin/true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send = |stdin: &mut std::process::ChildStdin, reader: &mut BufReader<_>, req: Value| {
        let call =
            |stdin: &mut std::process::ChildStdin, reader: &mut BufReader<_>, req: &Value| {
                writeln!(stdin, "{req}").unwrap();
                stdin.flush().unwrap();
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                serde_json::from_str::<Value>(&line).unwrap()
            };
        let reply = call(stdin, reader, &req);
        let queued = rpc_payload(&reply);
        if queued["state"] == "queued" {
            assert!(Command::new(bin_path())
                .args(["tick", "--requests-only"])
                .env("ORCH_STATE_DIR", &state_dir)
                .env("ORCH_RECEIPT_DIR", &rcpt_dir)
                .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
                .status()
                .unwrap()
                .success());
            return call(stdin, reader, &operation_status_rpc(&queued));
        }
        reply
    };

    let init = send(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "TermuxOrch");

    let list = send(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    );
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 6);

    // Create Tier 1 direct Work (provider down -> graceful warning, still succeeds!)
    let create_req = json!({
        "jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{
            "name":"orch_work",
            "arguments":{
                "action":"create",
                "call_id":"stdio-create-1",
                "title":"Offline Direct Work",
                "goal":"Test durable ledger without provider",
                "tier":"direct",
                "project_id":"g-p-offline",
                "max_wakeups":1
            }
        }
    });
    let r3 = send(&mut stdin, &mut reader, create_req.clone());
    assert_eq!(r3["result"]["isError"], false);
    let payload3: Value =
        serde_json::from_str(r3["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    let wid = payload3["work_id"].as_str().unwrap().to_owned();

    // Identical call_id replay -> replayed_from_receipt=true with exact same work_id!
    let r4 = send(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":create_req["params"]}),
    );
    let payload4: Value =
        serde_json::from_str(r4["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload4["replayed_from_receipt"], true);
    assert_eq!(payload4["work_id"], wid);

    // Same call_id with different payload -> orch_call_id_payload_conflict
    let r5 = send(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":5,"method":"tools/call",
            "params":{
                "name":"orch_work",
                "arguments":{
                    "action":"create",
                    "call_id":"stdio-create-1",
                    "title":"Different Title",
                    "goal":"Conflict test",
                    "tier":"direct"
                }
            }
        }),
    );
    let payload5: Value =
        serde_json::from_str(r5["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload5["error"], "orch_call_id_payload_conflict");

    // Extension catalog + unknown extension self-correction
    let r6 = send(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"orch_call","arguments":{"action":"does_not_exist"}}}),
    );
    let payload6: Value =
        serde_json::from_str(r6["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(payload6["available_actions"].as_array().unwrap().len() >= 5);

    // Register Verifier V1 + arm deadline Wait-Set + verify restart-durable tick
    let r7 = send(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc":"2.0","id":7,"method":"tools/call",
            "params":{
                "name":"orch_dispatch",
                "arguments":{
                    "action":"register_verifier",
                    "call_id":"stdio-v1",
                    "work_id":wid,
                    "backend":"codex",
                    "ref_id":"tid-v1",
                    "slug":"audit",
                    "task_summary":"Verify diff"
                }
            }
        }),
    );
    let payload7: Value =
        serde_json::from_str(r7["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload7["participant"]["participant_id"], "V1");
    assert_eq!(payload7["session_title"], "[V1-audit] Verify diff");

    // Read works list
    let r8 = send(
        &mut stdin,
        &mut reader,
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"orch_works","arguments":{"action":"list"}}}),
    );
    let payload8: Value =
        serde_json::from_str(r8["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload8["count"], 1);

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success());

    // 3. Separate `termux-orch status` process reads the persisted durable ledger after MCP exited!
    let st = Command::new(bin_path())
        .arg("status")
        .env("ORCH_STATE_DIR", &state_dir)
        .output()
        .unwrap();
    assert!(st.status.success());
    let st_json: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_json["total_works"], 1);
    assert_eq!(st_json["active_works"], 1);

    let _ = fs::remove_dir_all(&root);
}

struct Mcp {
    child: std::process::Child,
    reader: BufReader<std::process::ChildStdout>,
    queue_drain: Command,
}

impl Mcp {
    fn start(command: &mut Command) -> Self {
        let mut queue_drain = Command::new(bin_path());
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                queue_drain.env(key, value);
            } else {
                queue_drain.env_remove(key);
            }
        }
        queue_drain.args(["tick", "--requests-only"]);
        let mut child = command
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            reader,
            queue_drain,
        }
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let queued = rpc_payload(&self.rpc(&req));
        if queued["state"] != "queued" {
            return queued;
        }
        let drain = self.queue_drain.output().unwrap();
        assert!(
            drain.status.success(),
            "{}",
            String::from_utf8_lossy(&drain.stderr)
        );
        rpc_payload(&self.rpc(&operation_status_rpc(&queued)))
    }

    fn rpc(&mut self, req: &Value) -> Value {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

fn rpc_payload(rpc: &Value) -> Value {
    rpc["result"]["content"][0]["text"]
        .as_str()
        .map_or(Value::Null, |text| serde_json::from_str(text).unwrap())
}

fn operation_status_rpc(queued: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"orch_call","arguments":{"action":"operation_status","arguments":{"operation_id":queued["operation_id"]}}
    }})
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

fn wait_for<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if let Some(value) = f() {
            return value;
        }
        assert!(
            std::time::Instant::now() < until,
            "timed out awaiting receipt"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn json_file(path: &std::path::Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn http(addr: &str, method: &str, path: &str, token: Option<&str>) -> (String, String) {
    use std::io::Read;
    use std::net::TcpStream;
    use std::time::Duration;

    let mut conn = TcpStream::connect(addr).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    write!(conn, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\n").unwrap();
    if let Some(token) = token {
        write!(conn, "Authorization: Bearer {token}\r\n").unwrap();
    }
    write!(conn, "Content-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    conn.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    (headers.lines().next().unwrap().to_owned(), body.to_owned())
}

struct Relay(std::process::Child);

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn codex_dispatch_without_a_thread_releases_the_worker_on_tick() {
    let root = tmp_dir("orch-unstarted");
    let sock = root.join("daemon.sock");
    let daemon = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let mock = std::thread::spawn(move || {
        // Each admission establishes one account/read connection. The next connection
        // rejects thread/start before a thread ID exists.
        for index in 0..6 {
            mock_codex_daemon(daemon.accept().unwrap().0, index % 2 == 0);
        }
    });
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", root.join("state"))
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_CODEX_SOCKET", &sock)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call(
        "orch_work",
        json!({"action":"create", "call_id":"create", "title":"Unstarted",
        "goal":"Verify a rejected launch releases the workspace", "tier":"orchestrated",
        "lead_kind":"codex", "lead_cwd":root}),
    );
    assert_eq!(created["state"], "pending", "{created}");
    let id = created["work_id"].as_str().unwrap();
    let dispatch = |mcp: &mut Mcp, call_id: &str| {
        mcp.call(
            "orch_dispatch",
            json!({"action":"register_worker", "call_id":call_id, "work_id":id,
            "backend":"codex", "prompt":"Run the check", "cwd":root}),
        )
    };
    let first = dispatch(&mut mcp, "first");
    assert_eq!(first["state"], "pending", "{first}");
    assert_eq!(first["participant"]["state"], "dispatching");
    assert_eq!(first["participant"]["ref_id"], "");

    assert!(command().arg("tick").output().unwrap().status.success());
    let read = mcp.call("orch_works", json!({"action":"read", "work_id":id}));
    assert_eq!(read["work"]["participants"][0]["state"], "failed", "{read}");
    assert!(read["work"]["pending_lead"].is_null());
    let inbox = mcp.call("orch_works", json!({"action":"inbox", "work_id":id}));
    for kind in ["lead.dispatch_failed", "worker.failed"] {
        assert!(inbox["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == kind));
    }
    let second = dispatch(&mut mcp, "second");
    assert_eq!(second["state"], "pending", "{second}");
    assert_eq!(second["participant"]["participant_id"], "W2");
    drop(mcp);
    mock.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn completion_requires_verification_of_the_current_work() {
    let root = tmp_dir("termux-orch-review");
    let state = root.join("state");
    let command = || {
        let mut command = Command::new(bin_path());
        command
            .env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
        command
    };
    let mut mcp = Mcp::start(&mut command());
    let work = mcp.call(
        "orch_work",
        json!({"action":"create", "call_id":"create-review-work",
        "title":"Review", "goal":"Initial goal", "tier":"direct"}),
    );
    let id = work["work_id"].as_str().unwrap();
    let complete = |mcp: &mut Mcp| {
        mcp.call(
            "orch_report",
            json!({"action":"complete", "call_id":"complete-review-work",
            "work_id":id, "summary":"Verified", "flush_now":false}),
        )
    };
    for (call, verifier, script) in [
        ("verify-first", "V1", "test 2 -eq 2"),
        ("verify-again", "V2", "test 3 -eq 3"),
    ] {
        let registered = mcp.call(
            "orch_dispatch",
            json!({"action":"register_verifier", "call_id":call,
            "work_id":id, "backend":"shell", "slug":"tests", "command":script}),
        );
        assert_eq!(registered["state"], "ok", "{registered}");
        assert_eq!(complete(&mut mcp)["error"], "participants_active");
        let exit = state
            .join("jobs")
            .join(id)
            .join("shell")
            .join(format!("{verifier}.exit.json"));
        assert_eq!(wait_for(|| json_file(&exit))["exit_code"], 0);
        assert!(command().arg("tick").output().unwrap().status.success());
        if verifier == "V1" {
            let changed = mcp.call(
                "orch_work",
                json!({"action":"update_scope", "call_id":"new-scope",
                "work_id":id, "goal":"Changed goal"}),
            );
            assert_eq!(changed["state"], "ok", "{changed}");
            assert_eq!(complete(&mut mcp)["error"], "verification_required");
        }
    }
    assert_eq!(complete(&mut mcp)["work_state"], "completed");
    drop(mcp);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn fixed_shell_continuation_survives_relay_reentry_without_double_execution() {
    let root = tmp_dir("termux-orch-build-check-report");
    let state = root.join("state");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    for (case, script, expected) in [
        ("pass", "printf 'build-ok' > artifact", "completed"),
        ("fail", "exit 7", "failed"),
    ] {
        let cwd = root.join(case);
        fs::create_dir(&cwd).unwrap();
        let mut mcp = Mcp::start(&mut command());
        let work = mcp.call("orch_work", json!({"action":"create","call_id":format!("work-{case}"),
            "tier":"direct","title":"Build and check","goal":"Verify the build","delivery_mode":"notify_only"}));
        let id = work["work_id"].as_str().unwrap();
        let build = mcp.call(
            "orch_dispatch",
            json!({"action":"register_worker","call_id":format!("build-{case}"),
            "work_id":id,"backend":"shell","cwd":cwd,
            "command":format!("while [ ! -f release ]; do sleep 0.05; done; {script}")}),
        );
        assert_eq!(build["state"], "ok", "{build}");
        let wait = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_set","call_id":format!("wait-{case}"),
            "work_id":id,"all_of":["W1"],"then_verify_shell":{"cwd":cwd,
            "command":"test \"$(cat artifact)\" = build-ok && printf 'check\\n' >> runs"}}),
        );
        assert_eq!(wait["state"], "ok", "{wait}");
        let rollover = mcp.call(
            "orch_call",
            json!({"action":"lead_rollover","arguments":{
            "call_id":format!("rollover-{case}"),"work_id":id,"lead_kind":"codex"}}),
        );
        assert_eq!(rollover["error"], "work_unavailable", "{rollover}");
        drop(mcp);
        assert!(command().arg("tick").output().unwrap().status.success());
        assert!(!cwd.join("runs").exists());
        fs::write(cwd.join("release"), "").unwrap();
        let path = state.join("jobs").join(id);
        let final_work = wait_for(|| {
            assert!(command().arg("tick").output().unwrap().status.success());
            json_file(&path.join("work.json")).filter(|w| w["state"] == expected)
        });
        assert!(final_work["lead"].is_null());
        assert_eq!(final_work["budget"]["wakeups_used"], 0);
        assert!(command().arg("tick").output().unwrap().status.success());
        let events = fs::read_to_string(path.join("events.jsonl")).unwrap();
        assert_eq!(
            events.matches("\"kind\":\"continuation.finished\"").count(),
            1
        );
        if case == "pass" {
            assert_eq!(fs::read_to_string(cwd.join("runs")).unwrap(), "check\n");
            assert_eq!(
                final_work["participants"][1]["verification"]["verdict"],
                "pass"
            );
        } else {
            assert!(!cwd.join("runs").exists());
            assert_eq!(final_work["participants"].as_array().unwrap().len(), 1);
        }
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn detached_writer_can_start_when_the_running_mcp_path_was_removed() {
    let root = tmp_dir("termux-orch-executable-replacement");
    let state = root.join("state");
    let launcher = root.join("orch-fixture");
    fs::copy(bin_path(), &launcher).unwrap();
    let mut cmd = Command::new(&launcher);
    cmd.env("ORCH_STATE_DIR", &state)
        .env("ORCH_RECEIPT_DIR", root.join("receipts"))
        .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
    let mut mcp = Mcp::start(&mut cmd);
    let work = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"detached-fixture",
        "title":"Detached writer","goal":"Verify running image"}),
    );
    let id = work["work_id"].as_str().unwrap();
    fs::remove_file(&launcher).unwrap();
    let result = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"exec-running-image",
        "work_id":id,"backend":"shell","command":"exit 0"}),
    );
    assert_eq!(result["state"], "ok", "{result}");
    let receipt = state.join("jobs").join(id).join("shell/W1.exit.json");
    assert_eq!(wait_for(|| json_file(&receipt))["exit_code"], 0);
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn detached_shell_restart_barrier_kill_and_authenticated_immediate_wake() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let root = tmp_dir("termux-orch-resilience");
    let state = root.join("state");
    let url_path = root.join("relay/health.url");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let start_relay = || {
        Relay(
            command()
                .args(["relay", "--poll-ms", "60000", "--health-url-file"])
                .arg(&url_path)
                .spawn()
                .unwrap(),
        )
    };
    let ledger = |id: &str| state.join("jobs").join(id);
    let mut mcp = Mcp::start(&mut command());
    let work = mcp.call(
        "orch_work",
        json!({
            "action":"create","call_id":"new-shell","title":"Shell","goal":"test","tier":"direct",
            "project_id":"offline","delivery_mode":"notify_only",
        }),
    );
    let id = work["work_id"].as_str().unwrap();
    let r = mcp.call("orch_dispatch", json!({
        "action":"register_worker","call_id":"launch","work_id":id,"backend":"shell",
        "command":"while [ ! -e release ]; do sleep 0.05; done; printf 'TAIL_OK'; printf ' STDERR_OK' >&2",
        "cwd":root,
    }));
    assert_eq!(r["state"], "ok", "{r}");
    let marker_dir = ledger(id).join("shell");
    let overlapping = mcp.call(
        "orch_dispatch",
        json!({
            "action":"register_worker","call_id":"overlap","work_id":id,"backend":"shell",
            "command":"printf 'must not overlap' > overlap", "cwd":root.join("."),
        }),
    );
    assert_eq!(overlapping["error"], "worker_workspace_busy");
    assert!(!root.join("overlap").exists());
    let meta_path = marker_dir.join("W1.meta.json");
    let exit_path = marker_dir.join("W1.exit.json");
    let meta = wait_for(|| json_file(&meta_path));
    let pid = meta["pid"].as_i64().unwrap() as i32;
    let proc_stat = || fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let start_ticks = |stat: String| {
        stat.rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(19)
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    assert_eq!(meta["start_ticks"], start_ticks(proc_stat()));
    assert_eq!(
        fs::metadata(&marker_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&meta_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let barrier = mcp.call("orch_dispatch", json!({
        "action":"wait_set","call_id":"barrier","work_id":id,"all_of":["W1"],"on_user_event":false,
    }));
    assert_eq!(barrier["state"], "ok", "{barrier}");
    drop(mcp);

    let relay = start_relay();
    wait_for(|| fs::read_to_string(&url_path).ok());
    drop(relay);
    fs::remove_file(&url_path).unwrap();
    let relay = start_relay();
    let url = wait_for(|| fs::read_to_string(&url_path).ok());
    let addr = url.trim().strip_prefix("http://").unwrap();
    let token_path = url_path.with_file_name("wake.token");
    let token = fs::read_to_string(&token_path).unwrap();
    assert_eq!(
        fs::metadata(token_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(meta["start_ticks"], start_ticks(proc_stat()));
    fs::write(root.join("release"), "").unwrap();
    let exit = wait_for(|| json_file(&exit_path));
    assert_eq!(exit["pid"], pid);
    assert_eq!(exit["start_ticks"], meta["start_ticks"]);
    assert_eq!(exit["exit_code"], 0);

    let health = || serde_json::from_str::<Value>(&http(addr, "GET", "/healthz", None).1).unwrap();
    let before = health()["ticks"].as_u64().unwrap();
    assert!(http(addr, "POST", "/wake", None).0.contains("401"));
    assert_eq!(health()["wake_pushes"], 0);
    let start = Instant::now();
    assert!(http(addr, "POST", "/wake", Some(&token)).0.contains("202"));
    let h = wait_for(|| {
        let h = health();
        (h["ticks"].as_u64().unwrap() > before).then_some(h)
    });
    assert!(start.elapsed() < Duration::from_millis(1000));
    assert_eq!(h["wake_pushes"], 1);
    assert!(h["local_observe_calls"].is_u64());
    assert!(h["remote_chatgpt_calls"].is_u64());
    let mut mcp = Mcp::start(&mut command());
    let w = mcp.call("orch_works", json!({"action":"read","work_id":id}));
    assert_eq!(w["work"]["participants"][0]["state"], "completed");
    assert!(w["work"]["participants"][0]["result_summary"]
        .as_str()
        .unwrap()
        .contains("TAIL_OK STDERR_OK"));
    assert_eq!(w["work"]["wait_set"]["armed"], false);
    assert_eq!(w["work"]["budget"]["wakeups_used"], 1);

    for (index, shell, expected) in [
        (2, "sleep 30", "without an exit receipt"),
        (3, "printf BAD >&2; exit 9", "exit_code=9"),
    ] {
        let alias = format!("W{index}");
        let r = mcp.call(
            "orch_dispatch",
            json!({
                "action":"register_worker","call_id":format!("launch-{index}"),"work_id":id,
                "backend":"shell","prompt":shell,"cwd":root,
            }),
        );
        assert_eq!(r["participant"]["participant_id"], alias);
        let meta = wait_for(|| json_file(&marker_dir.join(format!("{alias}.meta.json"))));
        let pid = meta["pid"].as_i64().unwrap() as i32;
        if index == 2 {
            assert_eq!(unsafe { libc::kill(-pid, libc::SIGKILL) }, 0);
        } else {
            wait_for(|| json_file(&marker_dir.join(format!("{alias}.exit.json"))));
        }
        assert!(http(addr, "POST", "/wake", Some(&token)).0.contains("202"));
        let finished = wait_for(|| {
            let w = json_file(&ledger(id).join("work.json"))?;
            let p = &w["participants"][index - 1];
            (p["state"] == "failed").then_some(p.clone())
        });
        assert!(
            finished["result_summary"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{finished}"
        );
    }
    let events = fs::read_to_string(ledger(id).join("events.jsonl")).unwrap();
    assert_eq!(events.matches("\"kind\":\"worker.completed\"").count(), 1);
    assert_eq!(events.matches("\"kind\":\"worker.failed\"").count(), 2);
    let live = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"cancellable-worker",
        "work_id":id,"backend":"shell","command":"echo $$ > child.pid; exec sleep 30","cwd":root}),
    );
    assert_eq!(live["state"], "ok", "{live}");
    let child_pid: i32 = wait_for(|| {
        fs::read_to_string(root.join("child.pid"))
            .ok()
            .and_then(|text| text.trim().parse().ok())
    });
    let requested = mcp.call(
        "orch_work",
        json!({"action":"cancel","call_id":"cancel-live","work_id":id}),
    );
    assert_eq!(requested["work_state"], "cancelling");
    let exit = wait_for(|| json_file(&marker_dir.join("W4.exit.json")));
    assert_eq!(exit["exit_code"], 128 + libc::SIGTERM);
    assert!(!std::path::Path::new(&format!("/proc/{child_pid}")).exists());
    assert!(http(addr, "POST", "/wake", Some(&token)).0.contains("202"));
    wait_for(|| json_file(&ledger(id).join("work.json")).filter(|w| w["state"] == "cancelled"));
    drop(mcp);
    drop(relay);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn compiled_rollover_preserves_pinned_project_and_replays_every_event_once() {
    exercise_compiled_rollover(false, false, None, false);
}

#[test]
fn compiled_context_limit_rolls_over_with_turn_threshold_disabled() {
    exercise_compiled_rollover(true, false, None, false);
}

#[test]
fn compiled_unscoped_rollover_recovers_the_original_lane_without_listing_chats() {
    exercise_compiled_rollover(true, true, None, false);
}

#[test]
fn input_size_recovery_reuses_bounded_checkpoint_in_one_fresh_chat() {
    exercise_compiled_rollover(true, true, Some(false), false);
}

#[test]
fn input_size_recovery_stops_after_fresh_chat_rejects() {
    exercise_compiled_rollover(true, true, Some(true), false);
}

#[test]
fn settled_wake_continuation_survives_automatic_rollover_and_replay() {
    exercise_compiled_rollover(false, false, None, true);
}

fn exercise_compiled_rollover(
    context_limit: bool,
    unscoped: bool,
    reject_fresh_size: Option<bool>,
    rollover_on_settlement: bool,
) {
    use std::collections::HashMap;
    use std::io::Read;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Provider {
        wrong_account: bool,
        reject_create_receipt: bool,
        host_stopped: bool,
        create_calls: usize,
        turns: u64,
        local_turn_error: Option<&'static str>,
        lanes: HashMap<String, String>,
        active_lanes: std::collections::HashSet<String>,
        titles: HashMap<String, String>,
        messages: Vec<String>,
        listing_pages: usize,
    }
    let root = tmp_dir("termux-orch-rollover");
    let state = root.join("state");
    let token_path = root.join("control.token");
    fs::write(&token_path, "a".repeat(64)).unwrap();
    fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let provider = Arc::new(Mutex::new(Provider::default()));
    let server = provider.clone();
    let project = (!unscoped).then_some("pinned-project");
    let mock = std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut conn = conn.unwrap();
            let mut reader = BufReader::new(&conn);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let second_page = line.contains("cursor=second-page");
            let path = line
                .split_ascii_whitespace()
                .nth(1)
                .unwrap()
                .split('?')
                .next()
                .unwrap()
                .to_owned();
            if path == "/shutdown" {
                break;
            }
            let mut size = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(s) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = s.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let mut p = server.lock().unwrap();
            let result = match path.as_str() {
                "/control/status" => {
                    json!({"auth_state":"authenticated","pinned_send":true,"account":{"account_id":if p.wrong_account {"other-account"} else {"pinned-account"}}})
                }
                "/control/observe" => {
                    let lane = body["lane_id"].as_str().unwrap_or_default();
                    if body["local_only"] == true && body["chat_id"] == "lead-1" {
                        json!({"state":if p.local_turn_error.is_some() {"error"} else {"settled"},
                            "generating":false,"chat_id":"lead-1","error":p.local_turn_error})
                    } else if let Some(chat) = p.lanes.get(lane) {
                        let active = p.active_lanes.contains(lane);
                        json!({"state":if active {"in_progress"} else {"settled"},"generating":active,
                            "lane_id":lane,"chat_id":chat,"message_id":format!("answer-{lane}")})
                    } else {
                        json!({"state":"settled","generating":false,"chat_id":body["chat_id"]})
                    }
                }
                "/control/send" => {
                    assert_eq!(body["expected_account_id"], "pinned-account");
                    assert_eq!(body["project_id"].as_str(), project);
                    let prompt = body["prompt"].as_str().unwrap().to_owned();
                    let lane = body["lane_id"].as_str().unwrap().to_owned();
                    if body["chat_id"].is_null() {
                        p.create_calls += 1;
                        assert!(prompt.contains("CHECKPOINT_LEAD"));
                        if let Some(reject) = reject_fresh_size {
                            assert!(prompt.len() <= 32 * 1024);
                            if reject {
                                let result = json!({"state":"error","error":"input_too_large","lane_id":lane,"pre_dispatch":true});
                                let raw = result.to_string();
                                write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}", raw.len()).unwrap();
                                continue;
                            }
                        }
                        if p.create_calls == 2 {
                            p.messages.clear();
                        }
                    }
                    let next = format!("lead-{}", p.create_calls + 1);
                    p.lanes.insert(lane.clone(), next.clone());
                    if prompt.contains("[ORCH_WAKEUP]") {
                        p.active_lanes.insert(lane.clone());
                    }
                    p.messages.push(prompt);
                    if body["chat_id"].is_null() && p.reject_create_receipt {
                        p.reject_create_receipt = false;

                        continue;
                    }
                    json!({"state":if p.active_lanes.contains(&lane) {"in_progress"} else {"settled"},"generating":p.active_lanes.contains(&lane),"chat_id":next,"lane_id":lane,"message_id":format!("answer-{lane}")})
                }
                "/control/chats" if unscoped => {
                    p.listing_pages += 1;
                    if second_page {
                        json!({"state":"ok","chats":[{"id":"lead-2"}],"next_cursor":null})
                    } else {
                        json!({"state":"ok","chats":[{"id":"lead-1"}],"next_cursor":"second-page"})
                    }
                }
                "/control/chats/lead-1" => {
                    json!({
                        "state":"ok","chat_id":"lead-1","gizmo_id":project,"user_turn_count":p.turns,
                        "local_turn_error":p.local_turn_error,
                    })
                }
                "/control/chats/lead-2/rename"
                | "/control/chats/lead-3/rename"
                | "/control/chats/lead-1/rename" => {
                    p.host_stopped = false;
                    p.titles
                        .insert(path, body["title"].as_str().unwrap().to_owned());
                    json!({"state":"ok"})
                }
                "/control/chats/lead-2" | "/control/chats/lead-3" => {
                    let turns = p
                        .messages
                        .iter()
                        .map(|text| json!({"role":"user","text":text}))
                        .collect::<Vec<_>>();
                    json!({"state":"ok","chat_id":path.rsplit('/').next(),"gizmo_id":project,"user_turn_count":turns.len(),"messages":turns})
                }
                other => panic!("unexpected provider route {other}"),
            };
            let response = result.to_string();
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                response.len()
            )
            .unwrap();
        }
    });
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", format!("http://{addr}"))
            .env("CHATGPT_PROVIDER_TOKEN_FILE", &token_path)
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let tick = || {
        assert!(command()
            .arg("tick")
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success())
    };
    let mut mcp = Mcp::start(&mut command());
    provider.lock().unwrap().host_stopped = true;
    let created = mcp.call(
        "orch_work",
        json!({
            "action":"create","call_id":"lead1","title":"Pinned Lead","goal":"test",
            "project_id":project,"lead_ref_id":"lead-1",
            "lead_rollover_turns":if context_limit {0} else if rollover_on_settlement {1} else {2},
            "delivery_mode":"notify_only",
        }),
    );
    let wid = created["work_id"].as_str().unwrap();
    assert_eq!(created["lead"]["generation"], 1);
    if context_limit {
        provider.lock().unwrap().turns = 2;
        tick();
        assert_eq!(provider.lock().unwrap().create_calls, 0);
    }
    for seq in 0..18 {
        let reported = mcp.call("orch_report", json!({
            "action":"milestone","call_id":format!("event-{seq}"),"work_id":wid,
            "summary":format!("REPLAY_EVENT_{seq:02}"),"checkpoint_md":"CHECKPOINT_LEAD","flush_now":false
        }));
        assert_eq!(reported["state"], "ok", "{reported}");
    }
    provider.lock().unwrap().wrong_account = true;
    let rejected = mcp.call(
        "orch_call",
        json!({"action":"lead_rollover","arguments":{"work_id":wid,"call_id":"wrong-account"}}),
    );
    assert_eq!(rejected["error"], "pinned_account_mismatch", "{rejected}");
    assert_eq!(provider.lock().unwrap().create_calls, 0);

    {
        let mut p = provider.lock().unwrap();
        p.wrong_account = false;
        p.reject_create_receipt = true;
        p.turns = 2;
        if context_limit {
            p.local_turn_error = Some(if reject_fresh_size.is_some() {
                "input_too_large"
            } else {
                "context_length_exceeded"
            });
        }
    }
    if reject_fresh_size == Some(true) {
        for _ in 0..4 {
            tick();
        }
        let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        assert_eq!(w["work"]["state"], "waiting_user", "{w}");
        assert_eq!(w["work"]["lead"]["generation"], 1);
        assert_eq!(provider.lock().unwrap().create_calls, 1);
        let inbox = mcp.call(
            "orch_works",
            json!({"action":"inbox","work_id":wid,"limit":100}),
        );
        assert!(inbox["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["data"]["reason"] == "payload_too_large"));
        use std::net::TcpStream;
        let mut stop = TcpStream::connect(addr).unwrap();
        write!(stop, "GET /shutdown HTTP/1.1\r\n\r\n").unwrap();
        mock.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    // A lost HTTP receipt must recover the original lane from a separate Relay process.
    tick();
    provider.lock().unwrap().host_stopped = true;
    let w = wait_for(|| {
        tick();
        let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        (w["work"]["lead"]["generation"] == 2).then_some(w)
    });
    if unscoped {
        assert_eq!(provider.lock().unwrap().listing_pages, 0);
    }
    assert_eq!(w["work"]["lead"]["generation"], 2, "{w}");
    assert_eq!(w["work"]["lead"]["history"][0]["ref_id"], "lead-1");
    assert_eq!(w["work"]["lead"]["ref_id"], "lead-2");
    let rejected = mcp.call(
        "orch_dispatch",
        json!({
            "action":"wait_clear","work_id":wid,"call_id":"stale1","expected_lead_generation":1,
        }),
    );
    assert_eq!(rejected["error"], "stale_lead_generation");
    let rejected = mcp.call("orch_report", json!({
        "action":"complete","work_id":wid,"call_id":"stale2","summary":"stale","lead_ref_id":"lead-1",
    }));
    assert_eq!(rejected["error"], "stale_lead_generation");

    let w = wait_for(|| {
        tick();
        let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        (w["work"]["lead_replay"].is_null()).then_some(w)
    });
    // The final replay was a substantive round. Its exact terminal
    // observation must derive continuation even without a model tool call.
    assert_eq!(w["work"]["wait_set"]["armed"], false);
    assert_eq!(w["work"]["lead_round"]["purpose"]["kind"], "wake");
    assert_eq!(w["work"]["lead_round"]["accepted"], true);
    assert!(w["work"]["lead_round"]["disposition"].is_null());
    assert_eq!(w["work"]["budget"]["wakeups_used"], 1);
    let wake_lane = w["work"]["lead_round"]["lane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(provider.lock().unwrap().active_lanes.contains(&wake_lane));
    // A new relay process must not deliver another wake while this
    // exact round is still in progress.
    tick();
    let active = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    assert_eq!(active["work"]["lead_round"]["lane_id"], wake_lane);
    assert_eq!(active["work"]["budget"]["wakeups_used"], 1);
    assert_eq!(w["work"]["lead"]["generation"], 2);
    assert!(w["work"]["lead_replay"].is_null());
    let events = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":wid,"after_seq":0,"limit":50}),
    );
    let rollover = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "lead.rolled_over")
        .unwrap();
    assert_eq!(
        rollover["data"]["reason"],
        if context_limit {
            if reject_fresh_size.is_some() {
                "context limit (input_too_large)"
            } else {
                "context limit (context_length_exceeded)"
            }
        } else {
            if rollover_on_settlement {
                "turn threshold (2/1)"
            } else {
                "turn threshold (2/2)"
            }
        }
    );
    {
        let p = provider.lock().unwrap();
        assert_eq!(p.create_calls, 1);
        assert_eq!(p.titles["/control/chats/lead-2/rename"], "[L2] Pinned Lead");
        assert_eq!(
            p.messages
                .iter()
                .filter(|text| text.starts_with("[ORCH_INBOX_REPLAY"))
                .count(),
            3
        );
        let messages = p
            .messages
            .iter()
            .filter(|text| text.starts_with("[ORCH_INBOX_REPLAY"))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        for seq in 0..18 {
            assert_eq!(
                messages.matches(&format!("REPLAY_EVENT_{seq:02}")).count(),
                1
            );
        }
        assert_eq!(messages.matches("lead.rolled_over").count(), 1);
    }
    // Reproduce the deployed stall itself: a delivered ordinary wake
    // settles without any Wait-Set or participant being registered by Lead.
    // Restarted relay must derive exactly one fresh wake, not repeat the
    // old lane or merely report that the first delivery succeeded.
    provider.lock().unwrap().active_lanes.remove(&wake_lane);
    if rollover_on_settlement {
        let during = wait_for(|| {
            tick();
            let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
            (w["work"]["lead_rollover"]["dispatched"] == true).then_some(w)
        });
        assert_eq!(during["work"]["wait_set"]["settled_round"], wake_lane);
        assert_eq!(during["work"]["wait_set"]["armed"], true);
        assert_eq!(during["work"]["budget"]["wakeups_used"], 1);
        assert_eq!(during["work"]["lead_round"]["purpose"]["kind"], "bootstrap");
        let original_wait = during["work"]["wait_set"]["wait_id"].clone();
        // Each tick executes a fresh compiled relay process. Do not mutate
        // the Work, arm another Wait-Set, or synthesize a wake. The normal
        // minimum wake cooldown still applies even after final replay.
        let w = wait_for(|| {
            let before_tick = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            tick();
            let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
            let record = &w["work"];
            if record["lead"]["generation"] == 3 && record["lead_replay"].is_null() {
                if record["lead_round"]["purpose"]["kind"] == "wake" {
                    return Some(w);
                }
                let budget = &record["budget"];
                let due = budget["last_wakeup_unix"].as_u64().unwrap()
                    + budget["min_cooldown_secs"].as_u64().unwrap();
                if before_tick >= due
                    && record["lead_round"]["projected"] == true
                    && record["wait_set"]["armed"] == true
                {
                    panic!("settled continuation stranded after rollover and cooldown: original wait={}, current round={}, wait={}",original_wait,record["lead_round"],record["wait_set"]);
                }
            }
            assert_eq!(record["budget"]["wakeups_used"], 1);
            None
        });
        assert_eq!(w["work"]["lead"]["ref_id"], "lead-3");
        assert_eq!(w["work"]["budget"]["wakeups_used"], 2);
        assert_eq!(w["work"]["wait_set"]["wait_id"], original_wait);
        assert_eq!(w["work"]["wait_set"]["armed"], false);
        assert_eq!(w["work"]["lead_round"]["accepted"], true);
        let next_lane = w["work"]["lead_round"]["lane_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(next_lane, wake_lane);
        assert_eq!(provider.lock().unwrap().create_calls, 2);
        tick();
        let active = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        assert_eq!(active["work"]["lead_round"]["lane_id"], next_lane);
        assert_eq!(active["work"]["budget"]["wakeups_used"], 2);
        let events = mcp.call(
            "orch_works",
            json!({"action":"inbox","work_id":wid,"after_seq":0,"limit":100}),
        );
        assert_eq!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == "lead.round_settled" && e["data"]["lane_id"] == wake_lane)
                .count(),
            1
        );
        drop(mcp);
        let mut stop = std::net::TcpStream::connect(addr).unwrap();
        stop.write_all(b"GET /shutdown HTTP/1.1\r\n\r\n").unwrap();
        mock.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let follow_on = wait_for(|| {
        tick();
        let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        let round = &w["work"]["lead_round"];
        (round["purpose"]["kind"] == "wake"
            && round["lane_id"] != wake_lane
            && round["accepted"] == true)
            .then_some(w)
    });
    assert_eq!(follow_on["work"]["budget"]["wakeups_used"], 2);
    let next_lane = follow_on["work"]["lead_round"]["lane_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(next_lane, wake_lane);
    assert!(provider.lock().unwrap().active_lanes.contains(&next_lane));
    let events = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":wid,"after_seq":0,"limit":100}),
    );
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "lead.round_settled" && e["data"]["lane_id"] == wake_lane)
            .count(),
        1
    );
    let manual = mcp.call(
        "orch_call",
        json!({
            "action":"lead_rollover","arguments":{"work_id":wid,"call_id":"manual-rollover","reason":"manual_test",
            "checkpoint_md":"CHECKPOINT_LEAD updated","expected_lead_generation":2}
        }),
    );
    assert_eq!(manual["state"], "pending", "{manual}");
    assert_eq!(provider.lock().unwrap().create_calls, 1);
    provider.lock().unwrap().active_lanes.remove(&next_lane);
    let w = wait_for(|| {
        tick();
        let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        (w["work"]["lead"]["generation"] == 3 && w["work"]["lead_replay"].is_null()).then_some(w)
    });
    assert_eq!(w["work"]["lead"]["generation"], 3);
    assert_eq!(provider.lock().unwrap().create_calls, 2);
    drop(mcp);
    let mut stop = std::net::TcpStream::connect(addr).unwrap();
    stop.write_all(b"GET /shutdown HTTP/1.1\r\n\r\n").unwrap();
    mock.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn durable_step_plan_orders_shared_writers_and_requires_exit_receipt() {
    let root = tmp_dir("termux-orch-steps");
    let state = root.join("state");
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_NOTIFY_CMD", "/bin/true")
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
        cmd
    };
    let tick = || assert!(command().arg("tick").output().unwrap().status.success());
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call("orch_work", json!({
        "action":"create","call_id":"create-step-plan","title":"Fixed plan","goal":"Build and test",
        "delivery_mode":"notify_only",
        "steps":[
            {"step_id":"build","cwd":workspace,"command":"printf first > order; while [ ! -f release ]; do sleep .05; done","write_paths":["order"]},
            {"step_id":"append","cwd":workspace,"command":"printf second >> order","write_paths":["order"]},
            {"step_id":"verify","cwd":workspace,"command":"test \"$(cat order)\" = firstsecond","depends_on":["build","append"],"auto_verify":true,"isolation":"readonly"}
        ]
    }));
    assert_eq!(created["state"], "ok", "{created}");
    let wid = created["work_id"].as_str().unwrap();
    let get = |mcp: &mut Mcp| {
        mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone()
    };
    tick();
    wait_for(|| fs::read_to_string(workspace.join("order")).ok());
    tick();
    assert_eq!(get(&mut mcp)["participants"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(workspace.join("order")).unwrap(),
        "first"
    );
    // Re-enter through a different compiled process while W1's writer still owns the job.
    fs::write(workspace.join("release"), "").unwrap();
    let result = wait_for(|| {
        tick();
        let work = get(&mut mcp);
        (work["state"] == "completed").then_some(work)
    });
    assert!(result["lead"].is_null());
    assert_eq!(result["budget"]["wakeups_used"], 0);
    assert_eq!(result["participants"][2]["verification"]["verdict"], "pass");
    assert_eq!(
        fs::read_to_string(workspace.join("order")).unwrap(),
        "firstsecond"
    );
    assert_eq!(result["participants"].as_array().unwrap().len(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn worktree_plan_detects_undeclared_edit_without_touching_source() {
    let root = tmp_dir("termux-orch-worktrees");
    let state = root.join("state");
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap()
            .status
            .success())
    };
    git(&["init", "-q"]);
    fs::write(repo.join("owned"), "base").unwrap();
    fs::write(repo.join("outside"), "base").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "fixture",
    ]);
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call("orch_work", json!({
        "action":"create","call_id":"create-worktree-plan","title":"Worktree plan","goal":"Test scope",
        "delivery_mode":"notify_only","steps":[
            {"step_id":"isolated","cwd":repo,"isolation":"worktree","write_paths":["owned"],
             "on_failure":"wake_lead","command":"printf changed > outside"}
        ]
    }));
    assert_eq!(created["state"], "ok", "{created}");
    let wid = created["work_id"].as_str().unwrap();
    let result = wait_for(|| {
        assert!(command().arg("tick").output().unwrap().status.success());
        let work = mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
        (work["state"] == "waiting_user").then_some(work)
    });
    let p = &result["participants"][0];
    assert_eq!(p["state"], "failed");
    assert!(p["result_summary"]
        .as_str()
        .unwrap()
        .contains("Undeclared changes"));
    assert_eq!(fs::read_to_string(repo.join("outside")).unwrap(), "base");
    let tree = PathBuf::from(p["worktree"]["path"].as_str().unwrap());
    assert_eq!(fs::read_to_string(tree.join("outside")).unwrap(), "changed");

    let created = mcp.call(
        "orch_work",
        json!({"action":"create", "call_id":"create-interactive-worktree", "title":"Interactive",
            "goal":"Do not offer completion while an undeclared change remains"}),
    );
    let wid = created["work_id"].as_str().unwrap();
    let registered = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker", "call_id":"interactive-worktree", "work_id":wid,
            "backend":"shell", "cwd":repo, "isolation":"worktree", "write_paths":["owned"],
            "command":"printf changed > outside"}),
    );
    assert_eq!(registered["state"], "ok", "{registered}");
    let failed = wait_for(|| {
        assert!(command().arg("tick").output().unwrap().status.success());
        let read = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        let worker = &read["work"]["participants"][0];
        (worker["state"] == "failed").then(|| worker.clone())
    });
    let complete = |mcp: &mut Mcp| {
        mcp.call(
            "orch_report",
            json!({"action":"complete", "work_id":wid,"call_id":"finish-interactive",
                "summary":"Completion check", "review_cwd":repo, "flush_now":false}),
        )
    };
    assert_eq!(
        complete(&mut mcp)["error"],
        "worker_workspace_scope_unconfirmed"
    );
    let tree = PathBuf::from(failed["worktree"]["path"].as_str().unwrap());
    fs::write(tree.join("outside"), "base").unwrap();
    assert_eq!(complete(&mut mcp)["error"], "verification_required");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn periodic_log_failure_stops_shell_before_failure_receipt() {
    let root = tmp_dir("termux-orch-log-failure");
    let state = root.join("state");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call("orch_work", json!({
        "action":"create","call_id":"create-log-failure","title":"Shell job","goal":"Stop on failed log",
        "steps":[{"step_id":"log-failure","cwd":root,"command":"echo $$ > shell-pid; sleep 5; echo survived > leaked"}]
    }));
    let wid = created["work_id"].as_str().unwrap();
    assert!(command().arg("tick").output().unwrap().status.success());
    let pid: u32 = wait_for(|| {
        fs::read_to_string(root.join("shell-pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    });
    let job = state.join("jobs").join(wid).join("shell");
    fs::create_dir(job.join("W1.output.log")).unwrap();
    let receipt = wait_for(|| json_file(&job.join("W1.exit.json")));
    assert_eq!(receipt["exit_code"], 125);
    assert!(
        !PathBuf::from(format!("/proc/{pid}")).exists(),
        "shell must be reaped before receipt"
    );
    assert!(!root.join("leaked").exists());
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn cancelling_shell_plan_escalates_when_worker_ignores_term() {
    let root = tmp_dir("termux-orch-kill");
    let state = root.join("state");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call("orch_work", json!({
        "action":"create","call_id":"create-stubborn","title":"Shell job","goal":"Cancel stubborn shell",
        "steps":[{"step_id":"stubborn","cwd":root,"command":"trap '' TERM; echo ready > marker; while :; do sleep .2; done"}]
    }));
    let wid = created["work_id"].as_str().unwrap();
    assert!(command().arg("tick").output().unwrap().status.success());
    wait_for(|| fs::read_to_string(root.join("marker")).ok());
    let cancelled = mcp.call(
        "orch_work",
        json!({"action":"cancel","call_id":"cancel-stubborn","work_id":wid}),
    );
    assert_eq!(cancelled["state"], "ok", "{cancelled}");
    wait_for(|| {
        assert!(command().arg("tick").output().unwrap().status.success());
        let work = mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
        (work["state"] == "cancelled").then_some(work)
    });
    assert_eq!(
        json_file(&state.join("jobs").join(wid).join("shell/W1.exit.json")).unwrap()["exit_code"],
        137
    );
    fs::remove_dir_all(root).unwrap();
}

fn mock_codex_daemon(stream: std::os::unix::net::UnixStream, preflight: bool) {
    mock_codex_rpc(stream, |request| {
        let id = &request["id"];
        match request["method"].as_str().unwrap() {
            "account/read" => {
                assert_eq!(request["params"]["refreshToken"], false);
                json!({"id":id,"result":{"requiresOpenaiAuth":true,"account":{"type":"chatgpt"}}})
            }
            "thread/start" if !preflight => {
                json!({"id":id,"error":{"code":-32000,"message":"fixture rejected thread/start"}})
            }
            method => panic!("unexpected daemon method {method}"),
        }
    });
}

fn mock_codex_rpc(
    mut stream: std::os::unix::net::UnixStream,
    mut reply_to: impl FnMut(&Value) -> Value,
) {
    use std::io::Read;
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut key = String::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("sec-websocket-key") {
                key = value.trim().to_owned();
            }
        }
    }
    fn openssl(args: &[&str], input: &[u8]) -> Vec<u8> {
        let mut child = Command::new("openssl")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        out.stdout
    }
    let hash = openssl(
        &["dgst", "-sha1", "-binary"],
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    );
    let accept = openssl(&["base64", "-A"], &hash);
    write!(stream, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        String::from_utf8(accept).unwrap()).unwrap();
    loop {
        let mut head = [0; 2];
        if reader.read_exact(&mut head).is_err() || head[0] & 15 == 8 {
            break;
        }
        assert_ne!(head[1] & 128, 0);
        let size = if head[1] & 127 == 126 {
            let mut bytes = [0; 2];
            reader.read_exact(&mut bytes).unwrap();
            usize::from(u16::from_be_bytes(bytes))
        } else {
            usize::from(head[1] & 127)
        };
        let mut mask = [0; 4];
        reader.read_exact(&mut mask).unwrap();
        let mut data = vec![0; size];
        reader.read_exact(&mut data).unwrap();
        for (index, byte) in data.iter_mut().enumerate() {
            *byte ^= mask[index % 4];
        }
        let request: Value = serde_json::from_slice(&data).unwrap();
        let id = &request["id"];
        let reply = match request["method"].as_str().unwrap() {
            "initialize" => json!({"id":id,"result":{"userAgent":"fixture"}}),
            "initialized" => continue,
            _ => reply_to(&request),
        };
        let data = reply.to_string();
        if data.len() < 126 {
            stream.write_all(&[0x81, data.len() as u8]).unwrap();
        } else {
            stream.write_all(&[0x81, 126]).unwrap();
            stream
                .write_all(&u16::try_from(data.len()).unwrap().to_be_bytes())
                .unwrap();
        }
        stream.write_all(data.as_bytes()).unwrap();
    }
}

#[test]
fn status_is_a_read_only_compatibility_probe_for_the_actual_work_inventory() {
    use std::os::unix::fs::PermissionsExt;
    let root = tmp_dir("orch-readonly-status");
    let state = root.join("state");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "true");
        cmd
    };
    let empty = command().arg("status").output().unwrap();
    assert!(empty.status.success());
    let status: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(status["total_works"], 0);
    assert_eq!(status["work_schemas"], json!({}));
    assert!(!state.exists());
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!command().arg("status").output().unwrap().status.success());
    assert_eq!(
        fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert!(!state.join("jobs").exists());
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!command().arg("status").output().unwrap().status.success());
    assert!(!state.join("jobs").exists());
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call("orch_work", json!({
        "action":"create","call_id":"status-inventory-create","title":"Status fixture",
        "goal":"Read-only inspection","tier":"direct","delivery_mode":"notify_only","project_id":"offline"
    }));
    assert_eq!(created["state"], "ok", "{created}");
    let work = state
        .join("jobs")
        .join(created["work_id"].as_str().unwrap())
        .join("work.json");
    let original = fs::read(&work).unwrap();
    let schema = serde_json::from_slice::<Value>(&original).unwrap()["schema"]
        .as_str()
        .unwrap()
        .to_owned();
    let status = command().arg("status").output().unwrap();
    assert!(status.status.success());
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["total_works"], 1);
    assert_eq!(status["work_schemas"][schema], 1);
    assert_eq!(fs::read(&work).unwrap(), original);
    drop(mcp);
    // A real private root may be spelled with trailing separators, but
    // that spelling must never bypass the final component's nofollow check.
    use std::os::unix::fs::symlink;
    let inspect = |path: &std::path::Path| {
        command()
            .env("ORCH_STATE_DIR", path)
            .arg("status")
            .output()
            .unwrap()
    };
    let alias = root.join("alias");
    symlink(&state, &alias).unwrap();
    for spelling in [alias.clone(), alias.join(""), alias.join(".")] {
        assert!(
            !inspect(&spelling).status.success(),
            "accepted alias {spelling:?}"
        );
    }
    let dangling = root.join("dangling");
    symlink(root.join("missing"), &dangling).unwrap();
    assert!(!inspect(&dangling.join(".")).status.success());
    assert!(!inspect(&state.join("../state")).status.success());
    assert!(inspect(&state.join(".")).status.success());

    let jobs = state.join("jobs");
    let incomplete = jobs.join("work-incomplete");
    fs::create_dir(&incomplete).unwrap();
    fs::set_permissions(&incomplete, fs::Permissions::from_mode(0o700)).unwrap();
    let probe = inspect(&state);
    assert!(probe.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&probe.stdout).unwrap()["total_works"],
        1
    );
    let bad = jobs.join("work-invalid");
    symlink(&incomplete, &bad).unwrap();
    assert!(
        !inspect(&state).status.success(),
        "symlink Work directory was omitted"
    );
    fs::remove_file(&bad).unwrap();
    fs::write(&bad, b"not a directory").unwrap();
    assert!(
        !inspect(&state).status.success(),
        "non-directory Work entry was omitted"
    );
    fs::remove_file(&bad).unwrap();
    let bad_snapshot = incomplete.join("work.json");
    fs::create_dir(&bad_snapshot).unwrap();
    assert!(
        !inspect(&state).status.success(),
        "nonregular Work snapshot was omitted"
    );
    assert!(bad_snapshot.is_dir());
    fs::remove_dir(&bad_snapshot).unwrap();
    symlink(root.join("missing-snapshot"), &bad_snapshot).unwrap();
    assert!(
        !inspect(&state).status.success(),
        "dangling snapshot was omitted"
    );
    fs::remove_file(&bad_snapshot).unwrap();
    fs::set_permissions(&incomplete, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        !inspect(&state).status.success(),
        "non-private incomplete Work was omitted"
    );
    assert_eq!(
        fs::metadata(&incomplete).unwrap().permissions().mode() & 0o777,
        0o755
    );
    fs::set_permissions(&incomplete, fs::Permissions::from_mode(0o700)).unwrap();
    let before = fs::read(&work).unwrap();
    let real_jobs = state.join("jobs-real");
    fs::rename(&jobs, &real_jobs).unwrap();
    symlink(&real_jobs, &jobs).unwrap();
    assert!(!inspect(&state).status.success(), "symlink jobs directory");
    fs::remove_file(&jobs).unwrap();
    fs::rename(&real_jobs, &jobs).unwrap();
    assert_eq!(fs::read(&work).unwrap(), before);
    assert!(inspect(&state).status.success());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn incompatible_ledger_never_publishes_ready_or_executes_requests() {
    let root = tmp_dir("orch-schema-readiness");
    let state = root.join("state");
    let health = root.join("relay/health.url");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_RELAY_HEALTH_URL_FILE", &health)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "true");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"schema-ready-create",
        "title":"Schema check","goal":"Preserve incompatible fixture","project_id":"offline",
        "tier":"direct","delivery_mode":"notify_only"}),
    );
    assert_eq!(created["state"], "ok", "{created}");
    let work = state
        .join("jobs")
        .join(created["work_id"].as_str().unwrap())
        .join("work.json");
    let original = fs::read(&work).unwrap();
    let mut incompatible: Value = serde_json::from_slice(&original).unwrap();
    incompatible["schema"] = json!("future-incompatible-work-schema");
    let bytes = serde_json::to_vec(&incompatible).unwrap();
    drop(mcp);
    fs::write(&work, &bytes).unwrap();
    for args in [
        &["status"][..],
        &["tick", "--requests-only"][..],
        &["relay", "--poll-ms", "60000"][..],
    ] {
        let result = command().args(args).output().unwrap();
        assert!(!result.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("unsupported Work schema"));
        assert!(!health.exists());
        assert_eq!(fs::read(&work).unwrap(), bytes);
    }
    fs::write(&work, &original).unwrap();
    let relay = Relay(
        command()
            .args(["relay", "--poll-ms", "60000"])
            .spawn()
            .unwrap(),
    );
    let url = wait_for(|| fs::read_to_string(&health).ok());
    let addr = url.trim().strip_prefix("http://").unwrap();
    let token = fs::read_to_string(health.with_file_name("wake.token")).unwrap();
    wait_for(|| {
        http(addr, "GET", "/readyz", None)
            .0
            .contains("200")
            .then_some(())
    });
    fs::write(&work, &bytes).unwrap();
    assert!(http(addr, "POST", "/wake", Some(&token)).0.contains("202"));
    wait_for(|| {
        http(addr, "GET", "/readyz", None)
            .0
            .contains("503")
            .then_some(())
    });
    assert_eq!(fs::read(&work).unwrap(), bytes);
    fs::write(&work, &original).unwrap();
    assert!(http(addr, "POST", "/wake", Some(&token)).0.contains("202"));
    wait_for(|| {
        http(addr, "GET", "/readyz", None)
            .0
            .contains("200")
            .then_some(())
    });
    drop(relay);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn owner_queue_returns_while_owner_is_blocked_and_restart_never_replays_started_call() {
    use std::io::Read;
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let root = tmp_dir("orch-owner-queue");
    let state = root.join("state");
    let token = root.join("control.token");
    fs::write(&token, "a".repeat(64)).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let health = root.join("relay/health.url");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_RELAY_HEALTH_URL_FILE", &health)
            .env("CHATGPT_PROVIDER_URL", format!("http://{addr}"))
            .env("CHATGPT_PROVIDER_TOKEN_FILE", &token);
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"orch_work","arguments":{"action":"create","call_id":"slow-owner",
            "title":"Slow owner","goal":"Exercise interrupted execution","project_scope":"fixture"}
    }});
    let start = Instant::now();
    let queued = rpc_payload(&mcp.rpc(&request));
    assert_eq!(queued["state"], "queued");
    assert!(start.elapsed() < Duration::from_secs(2));
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        rpc_payload(&mcp.rpc(&request))["operation_id"],
        queued["operation_id"]
    );
    let mut conflicting = request.clone();
    conflicting["params"]["arguments"]["goal"] = json!("Other payload");
    assert_eq!(
        rpc_payload(&mcp.rpc(&conflicting))["error"],
        "orch_call_id_payload_conflict"
    );

    let mut relay = command()
        .args(["relay", "--poll-ms", "60000"])
        .spawn()
        .unwrap();
    let mut owner = wait_for(|| listener.accept().ok().map(|(stream, _)| stream));
    owner
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut request_head = [0; 4096];
    let size = owner.read(&mut request_head).unwrap();
    assert!(String::from_utf8_lossy(&request_head[..size])
        .starts_with("GET /control/status?account_only=true "));
    assert_eq!(
        rpc_payload(&mcp.rpc(&operation_status_rpc(&queued)))["state"],
        "processing"
    );
    assert_eq!(
        rpc_payload(
            &mcp.rpc(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"orch_works","arguments":{"action":"list"}}}))
        )["count"],
        0
    );

    relay.kill().unwrap();
    relay.wait().unwrap();
    drop(owner);
    assert!(command()
        .args(["tick", "--requests-only"])
        .status()
        .unwrap()
        .success());
    let recovered = rpc_payload(&mcp.rpc(&operation_status_rpc(&queued)));
    assert_eq!(recovered["state"], "delivery_unknown");
    assert_eq!(recovered["executed"], "unknown");
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        rpc_payload(&mcp.rpc(&request))["operation_id"],
        recovered["operation_id"]
    );
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mcp_short_wait_returns_settled_result_with_live_relay_and_prevalidates_bad_args() {
    use std::os::unix::fs::PermissionsExt;

    let root = tmp_dir("orch-short-wait-prevalidate");
    let state = root.join("state");
    let token = root.join("control.token");
    fs::write(&token, "b".repeat(64)).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    let health = root.join("relay/health.url");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_RELAY_HEALTH_URL_FILE", &health)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("CHATGPT_PROVIDER_TOKEN_FILE", &token)
            .env("ORCH_NOTIFY_CMD", "true")
            .env("ORCH_MCP_SHORT_WAIT_MS", "3000");
        cmd
    };

    let mut relay = command()
        .args([
            "relay",
            "--bind",
            "127.0.0.1:0",
            "--health-url-file",
            health.to_str().unwrap(),
            "--poll-ms",
            "60000",
        ])
        .spawn()
        .unwrap();
    wait_for(|| health.exists().then_some(()));

    let mut mcp = Mcp::start(&mut command());

    // 1. Obvious invalid arguments fail locally in MCP without writing to requests/pending/.
    let bad_req = json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/call",
        "params": {
            "name": "orch_work",
            "arguments": {
                "action": "create",
                "call_id": "preval-bad-1",
                "title": "Missing goal",
                "bogus_key": 1
            }
        }
    });
    let bad_res = rpc_payload(&mcp.rpc(&bad_req));
    assert_eq!(bad_res["state"], "rejected", "{bad_res}");
    assert_eq!(bad_res["error"], "invalid_arguments", "{bad_res}");
    let pending_dir = state.join("requests").join("pending");
    let pending_count = fs::read_dir(&pending_dir).map(|it| it.count()).unwrap_or(0);
    assert_eq!(
        pending_count, 0,
        "pre-validated invalid request must not enqueue to pending/"
    );

    // 2. Valid create with live relay short-waits and returns settled work_id in ONE call.
    let ok_req = json!({
        "jsonrpc": "2.0",
        "id": 11,
        "method": "tools/call",
        "params": {
            "name": "orch_work",
            "arguments": {
                "action": "create",
                "call_id": "short-wait-ok-1",
                "title": "Short wait work",
                "goal": "Return settled work_id directly",
                "tier": "direct"
            }
        }
    });
    let ok_res = rpc_payload(&mcp.rpc(&ok_req));
    assert_eq!(
        ok_res["state"], "ok",
        "expected direct settled response from short-wait, got: {ok_res}"
    );
    assert!(
        ok_res["work_id"]
            .as_str()
            .is_some_and(|w| w.starts_with("work_")),
        "expected work_id in settled short-wait response: {ok_res}"
    );
    assert!(ok_res["operation_id"].as_str().is_some(), "{ok_res}");

    let wid = ok_res["work_id"].as_str().unwrap();
    let wait = |id: &str| {
        json!({"action":"wait_set","call_id":id,"work_id":wid,
        "on_user_event":true,"wake_target":"front","deadline_secs":60})
    };
    let rename = |id: &str| {
        json!({"action":"rename_session","arguments":{
        "call_id":id,"backend":"chatgpt","ref_id":"chat-fixture","title":"No replay"}})
    };
    let local = mcp.call("orch_dispatch", wait("local-first"));
    assert_eq!(local["state"], "ok", "{local}");
    for request in [
        rename("local-first"),
        json!({"action":"lead_rollover","arguments":{
        "work_id":wid,"call_id":"local-first","lead_kind":"codex"}}),
    ] {
        let conflict = mcp.call("orch_call", request);
        assert_eq!(
            conflict["error"], "orch_call_id_payload_conflict",
            "{conflict}"
        );
        assert_eq!(conflict["executed"], false);
    }
    let operation = mcp.call("orch_call", rename("owner-first"));
    assert!(operation["operation_id"].is_string(), "{operation}");
    let reverse = mcp.call("orch_dispatch", wait("owner-first"));
    assert_eq!(
        reverse["error"], "orch_call_id_payload_conflict",
        "{reverse}"
    );

    drop(mcp);
    let _ = relay.kill();
    let _ = relay.wait();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn codex_launches_preflight_and_rollover_fence_creates_a_fresh_thread() {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    let root = tmp_dir("orch-auth-fence");
    let state = root.join("state");
    let sock = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let authenticated = Arc::new(AtomicBool::new(false));
    let one_admission = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let starts = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(AtomicUsize::new(0));
    let (auth_bg, one_bg, stop_bg, starts_bg, resumes_bg, turns_bg) = (
        authenticated.clone(),
        one_admission.clone(),
        stop.clone(),
        starts.clone(),
        resumes.clone(),
        turns.clone(),
    );
    let daemon = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            let (stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            let mut checked = false;
            mock_codex_rpc(stream, |request| {
                let id = &request["id"];
                let params = &request["params"];
                let result = match request["method"].as_str().unwrap() {
                    "account/read" => {
                        assert_eq!(params["refreshToken"], false);
                        checked =
                            auth_bg.load(Ordering::Acquire) || one_bg.swap(false, Ordering::AcqRel);
                        json!({"requiresOpenaiAuth":true,"account":if checked {json!({"type":"chatgpt"})} else {Value::Null}})
                    }
                    "thread/start" => {
                        assert!(
                            checked,
                            "thread/start must follow account/read on the same connection"
                        );
                        let n = starts_bg.fetch_add(1, Ordering::AcqRel) + 1;
                        json!({"thread":{"id":format!("fresh-thread-{n}")}})
                    }
                    "thread/resume" => {
                        assert!(
                            checked,
                            "thread/resume must follow account/read on the same connection"
                        );
                        resumes_bg.fetch_add(1, Ordering::AcqRel);
                        json!({"thread":{"id":params["threadId"]}})
                    }
                    "turn/start" => {
                        assert!(
                            checked,
                            "turn/start must follow account/read on the same connection"
                        );
                        let n = turns_bg.fetch_add(1, Ordering::AcqRel) + 1;
                        json!({"turn":{"id":format!("fresh-turn-{n}")}})
                    }
                    "thread/name/set" => json!({}),
                    "thread/read" => {
                        json!({"thread":{"id":params["threadId"],"status":{"type":"idle"},"turns":[]}})
                    }
                    method => panic!("unexpected daemon method {method}"),
                };
                json!({"id":id,"result":result})
            });
        }
    });
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_CODEX_SOCKET", &sock)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "true")
            .env("ORCH_MCP_SHORT_WAIT_MS", "0");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let direct = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"direct",
        "tier":"direct","title":"Promote","goal":"Reject unauthenticated promotion"}),
    );
    let direct_id = direct["work_id"].as_str().unwrap();
    let rejected = mcp.call(
        "orch_work",
        json!({"action":"promote","call_id":"promote",
        "work_id":direct_id,"lead_kind":"codex"}),
    );
    assert_eq!(rejected["error"], "codex_preflight_failed", "{rejected}");
    let direct_read = mcp.call("orch_works", json!({"action":"read","work_id":direct_id}));
    assert!(direct_read["work"]["lead"].is_null());
    assert!(direct_read["work"]["pending_lead"].is_null());

    let old = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"old",
        "tier":"orchestrated","title":"Rollover","goal":"Fresh lead",
        "lead_kind":"codex","lead_ref_id":"old-thread"}),
    );
    let old_id = old["work_id"].as_str().unwrap();
    let rollover = |mcp: &mut Mcp, call_id: &str, wid: &str, fence: &str| {
        mcp.call(
            "orch_call",
            json!({"action":"lead_rollover","arguments":{
            "call_id":call_id,"work_id":wid,"expected_lead_generation":1,
            "lead_kind":"codex","lead_ref_id":fence}}),
        )
    };
    let rejected = rollover(&mut mcp, "rollover-denied", old_id, "old-thread");
    assert_eq!(rejected["error"], "codex_preflight_failed", "{rejected}");
    // Admission was authenticated but the actual dispatch connection was not.
    one_admission.store(true, Ordering::Release);
    let race = rollover(&mut mcp, "rollover-race", old_id, "old-thread");
    assert_eq!(race["error"], "codex_preflight_failed", "{race}");
    let unchanged = mcp.call("orch_works", json!({"action":"read","work_id":old_id}));
    assert_eq!(unchanged["work"]["lead"]["ref_id"], "old-thread");
    assert_eq!(unchanged["work"]["lead"]["generation"], 1);
    assert!(unchanged["work"]["pending_lead"].is_null());

    // Automatic verifier admission must not create a phantom dispatching V.
    let review = mcp.call("orch_work", json!({"action":"create","call_id":"review",
        "tier":"direct","title":"Auto review","goal":"Verify","verification_policy":"independent_review",
        "delivery_mode":"notify_only"}));
    let review_id = review["work_id"].as_str().unwrap();
    let requested = mcp.call(
        "orch_report",
        json!({"action":"complete","call_id":"review-request",
        "work_id":review_id,"summary":"Done","review_cwd":root,"flush_now":false}),
    );
    assert_eq!(requested["error"], "verification_required", "{requested}");
    assert!(command().arg("tick").output().unwrap().status.success());
    let reviewed = mcp.call("orch_works", json!({"action":"read","work_id":review_id}));
    assert_eq!(reviewed["work"]["state"], "waiting_user", "{reviewed}");
    assert_eq!(
        reviewed["work"]["participants"].as_array().unwrap().len(),
        0
    );

    // A real shell receipt triggers a pending Lead wake. Its known auth
    // rejection must not leave a delivery dispatch to reconcile.
    let wake = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"wake",
        "tier":"orchestrated","title":"Wake","goal":"Resume an existing lead",
        "lead_kind":"codex","lead_ref_id":"wake-thread"}),
    );
    let wake_id = wake["work_id"].as_str().unwrap();
    let worker = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"wake-worker",
        "work_id":wake_id,"backend":"shell","command":"true","cwd":root}),
    );
    assert_eq!(worker["state"], "ok", "{worker}");
    let exit = state.join("jobs").join(wake_id).join("shell/W1.exit.json");
    assert_eq!(wait_for(|| json_file(&exit))["exit_code"], 0);
    let wait = mcp.call(
        "orch_dispatch",
        json!({"action":"wait_set","call_id":"wake-wait",
        "work_id":wake_id,"all_of":["W1"],"wake_target":"lead","on_user_event":false}),
    );
    assert_eq!(wait["state"], "ok", "{wait}");
    assert!(command().arg("tick").output().unwrap().status.success());
    let waiting = mcp.call("orch_works", json!({"action":"read","work_id":wake_id}));
    let delivery = &waiting["work"]["pending_deliveries"][0];
    assert!(delivery["dispatch"].is_null(), "{waiting}");
    assert!(
        delivery["last_error"]
            .as_str()
            .unwrap()
            .contains("codex_authentication_required"),
        "{delivery}"
    );
    assert_eq!(starts.load(Ordering::Acquire), 0);
    assert_eq!(resumes.load(Ordering::Acquire), 0);
    assert_eq!(turns.load(Ordering::Acquire), 0);

    // A valid fence is not a binding request: same-kind and cross-kind
    // rollovers must create distinct new owner threads and turns.
    authenticated.store(true, Ordering::Release);
    let stale = rollover(&mut mcp, "stale-fence", old_id, "wrong-thread");
    assert_eq!(stale["error"], "stale_lead_generation", "{stale}");
    let fresh = rollover(&mut mcp, "fresh-fence", old_id, "old-thread");
    assert_eq!(fresh["state"], "ok", "{fresh}");
    assert_eq!(fresh["lead"]["generation"], 2);
    assert_eq!(fresh["lead"]["ref_id"], "fresh-thread-1");
    assert_eq!(fresh["lead"]["turn_id"], "fresh-turn-1");
    let cross = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"cross",
        "tier":"orchestrated","title":"Cross-kind","goal":"Fresh codex lead",
        "lead_kind":"chatgpt","lead_ref_id":"old-chat"}),
    );
    let cross_id = cross["work_id"].as_str().unwrap();
    let fresh = rollover(&mut mcp, "fresh-cross", cross_id, "old-chat");
    assert_eq!(fresh["state"], "ok", "{fresh}");
    assert_eq!(fresh["lead"]["generation"], 2);
    assert_eq!(fresh["lead"]["kind"], "codex");
    assert_eq!(fresh["lead"]["ref_id"], "fresh-thread-2");
    assert_eq!(fresh["lead"]["turn_id"], "fresh-turn-2");
    assert_eq!(starts.load(Ordering::Acquire), 2);
    assert_eq!(resumes.load(Ordering::Acquire), 0);
    assert_eq!(turns.load(Ordering::Acquire), 2);
    drop(mcp);
    stop.store(true, Ordering::Release);
    daemon.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}
