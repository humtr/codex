use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct FixtureTitleWire {
    prepared: std::collections::HashMap<String, (String, Value)>,
    started: std::collections::HashSet<String>,
    terminal: std::collections::HashMap<String, Value>,
}
impl FixtureTitleWire {
    // Ok carries the original prepared intent only on the first execute.
    // Err carries a response that must not invoke a title effect.
    fn admission(&mut self, chat: &str, body: &Value) -> Result<Value, Value> {
        let id = body["title_attempt_id"].as_str().unwrap();
        assert_eq!(id.len(), 64);
        let nonce = &id[..32];
        let pending = || json!({"state":"pending","error":"title_reconciliation_required","chat_id":chat,"title_attempt_id":id,"title_nonce":nonce});
        if body["phase"] == "prepare" {
            assert!(body["title"].is_string());
            assert!(body.get("title_nonce").is_none());
            if let Some((other, original)) = self.prepared.get(id) {
                assert_eq!(other, chat);
                assert_eq!(original, body);
            } else {
                self.prepared
                    .insert(id.to_owned(), (chat.to_owned(), body.clone()));
            }
            if let Some(result) = self.terminal.get(id) {
                return Err(result.clone());
            }
            if self.started.contains(id) {
                return Err(pending());
            }
            return Err(
                json!({"state":"prepared","title_prepare_durable":true,"chat_id":chat,"title_attempt_id":id,"title_nonce":nonce}),
            );
        }
        assert_eq!(body["title_nonce"], nonce);
        assert!(body.get("title").is_none());
        let (original_chat, original) = self.prepared.get(id).unwrap();
        assert_eq!(original_chat, chat);
        if let Some(result) = self.terminal.get(id) {
            return Err(result.clone());
        }
        if body["phase"] == "observe" || !self.started.insert(id.to_owned()) {
            return Err(pending());
        }
        assert_eq!(body["phase"], "execute");
        Ok(original.clone())
    }
    fn settle(&mut self, chat: &str, body: &Value, mut result: Value) -> Value {
        let id = body["title_attempt_id"].as_str().unwrap();
        assert!(self.started.contains(id));
        result["chat_id"] = json!(chat);
        result["title_attempt_id"] = json!(id);
        result["title_nonce"] = json!(&id[..32]);
        result["title_effect_settled"] = json!(true);
        result["title_receipt_durable"] = json!(true);
        assert!(self
            .terminal
            .insert(id.to_owned(), result.clone())
            .is_none());
        result
    }
}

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
    // An attached model reference needs an actual owner read; an offline
    // ChatGPT Provider must not prevent independently owned Codex reads.
    let sock = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let daemon = std::thread::spawn(move || {
        mock_codex_rpc(
            listener.accept().unwrap().0,
            "/fixture/codex-home",
            |request| {
                if request["method"] == "account/read" {
                    assert_eq!(request["params"]["refreshToken"], false);
                    return json!({"id":request["id"],"result":{"requiresOpenaiAuth":true,"account":{"type":"chatgpt","email":null,"planType":"plus"},"userId":"fixture-user"}});
                }
                assert_eq!(request["method"], "thread/read");
                assert_eq!(request["params"]["threadId"], "tid-v1");
                json!({"id":request["id"],"result":{"thread":{"id":"tid-v1","status":{"type":"idle"},"turns":[]}}})
            },
        );
    });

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
        .env("ORCH_CODEX_SOCKET", &sock)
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
                .env("ORCH_CODEX_SOCKET", &sock)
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

    daemon.join().unwrap();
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
fn codex_dispatch_without_assigned_thread_retains_original_reservations() {
    let root = tmp_dir("cu");
    let sock = root.join("daemon.sock");
    let daemon = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let mock = std::thread::spawn(move || {
        // Each admission establishes an account/read connection. The next
        // connection returns an unclassified mutation RPC error without a
        // thread ID. No further daemon connection is authorized.
        for index in 0..4 {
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
        "goal":"Verify unresolved thread creation retains original authority", "tier":"orchestrated",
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
    assert_eq!(
        read["work"]["participants"][0]["state"], "reconciliation_required",
        "{read}"
    );
    assert_eq!(
        read["work"]["participants"][0]["dispatch_id"],
        first["participant"]["dispatch_id"]
    );
    assert_eq!(read["work"]["participants"][0]["ref_id"], "");
    assert!(read["work"]["participants"][0]["turn_id"].is_null());
    assert!(!read["work"]["pending_lead"].is_null());
    assert!(read["work"]["lead_round"]["disposition"].is_null());
    assert_eq!(read["work"]["lead_round"]["accepted"], false);
    assert_eq!(read["work"]["state"], "waiting_user");
    let inbox = mcp.call("orch_works", json!({"action":"inbox", "work_id":id}));
    for kind in ["lead.dispatch_failed", "worker.failed"] {
        assert_eq!(
            inbox["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == kind)
                .count(),
            0,
            "{inbox}"
        );
    }
    for kind in [
        "lead.round_reconciliation_required",
        "participant.reconciliation_required",
    ] {
        assert_eq!(
            inbox["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == kind)
                .count(),
            1,
            "{inbox}"
        );
    }
    let same = dispatch(&mut mcp, "first");
    assert_eq!(
        same["participant"]["dispatch_id"],
        first["participant"]["dispatch_id"]
    );
    let second = dispatch(&mut mcp, "second");
    assert_ne!(second["state"], "ok", "{second}");
    assert_ne!(second["state"], "pending", "{second}");
    assert_eq!(
        mcp.call("orch_works", json!({"action":"read","work_id":id}))["work"]["participants"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(mcp);
    mock.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn expired_local_scope_receipt_cannot_repeat_mutation() {
    let root = tmp_dir("termux-orch-expired-local");
    let rcpt = root.join("receipts");
    let mut cmd = Command::new(bin_path());
    cmd.env("ORCH_STATE_DIR", root.join("state"))
        .env("ORCH_RECEIPT_DIR", &rcpt)
        .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
    let mut mcp = Mcp::start(&mut cmd);
    let work = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"create-expired",
        "title":"Retention", "goal":"Initial"}),
    );
    let id = work["work_id"].as_str().unwrap();
    let first = json!({"action":"update_scope","call_id":"old-scope","work_id":id,"goal":"First"});
    assert_eq!(mcp.call("orch_work", first.clone())["state"], "ok");
    let store = mcp_kit::ReceiptStore::open(
        rcpt,
        "termux-orch-mcp-receipt",
        "orch_call_id_payload_conflict",
    )
    .unwrap();
    let path = store.receipt_path("old-scope");
    fs::File::open(&path)
        .unwrap()
        .set_times(
            fs::FileTimes::new().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1)),
        )
        .unwrap();
    for index in 0..512 {
        let id = format!("retention-fixture-{index}");
        let mcp_kit::ReceiptClaim::Acquired(token) = store.claim(&id, "fixture", &["fixture"])
        else {
            panic!("fixture claim failed");
        };
        store.commit(&token, &json!({"state":"ok"})).unwrap();
    }
    assert_eq!(
        mcp.call(
            "orch_work",
            json!({"action":"update_scope","call_id":"new-scope",
        "work_id":id,"goal":"Second"})
        )["state"],
        "ok"
    );
    assert_eq!(
        mcp.call("orch_work", first.clone())["error"],
        "receipt_expired"
    );
    let mut different = first;
    different["goal"] = json!("Third");
    assert_eq!(
        mcp.call("orch_work", different)["error"],
        "orch_call_id_payload_conflict"
    );
    assert_eq!(
        mcp.call("orch_works", json!({"action":"read","work_id":id}))["work"]["goal"],
        "Second"
    );
    let events = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":id,"after_seq":0,"limit":100}),
    );
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "user.scope_updated")
            .count(),
        2
    );
    drop(mcp);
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
fn completion_refusal_releases_but_accepted_review_request_does_not() {
    let root = tmp_dir("termux-orch-review-receipt");
    let state = root.join("state");
    let receipts = root.join("receipts");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", &receipts)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let work = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"review-work",
        "title":"Review","goal":"Verify","tier":"direct","verification_policy":"independent_review",
        "delivery_mode":"notify_only"}),
    );
    let id = work["work_id"].as_str().unwrap();
    let pure = json!({"action":"complete","call_id":"pure-refusal","work_id":id,
        "summary":"Done","flush_now":false});
    let result = mcp.call("orch_report", pure.clone());
    assert_eq!(result["state"], "rejected", "{result}");
    assert_eq!(result["error"], "verification_required");
    let read_receipt = |id: &str| -> Value {
        serde_json::from_slice(
            &fs::read(receipts.join(format!("{}.json", mcp_kit::sha256_hex(id.as_bytes()))))
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(read_receipt("pure-refusal")["state"], "released");
    let mut accepted = pure.clone();
    accepted["review_cwd"] = json!(root);
    assert_eq!(
        mcp.call("orch_report", accepted.clone())["error"],
        "orch_call_id_payload_conflict"
    );
    accepted["call_id"] = json!("accepted-review");
    let result = mcp.call("orch_report", accepted.clone());
    assert_eq!(result["state"], "pending", "{result}");
    assert_eq!(result["error"], "verification_required");
    assert_eq!(result["work_state"], "waiting");
    let original = read_receipt("accepted-review");
    assert_eq!(original["state"], "pending");
    drop(mcp);
    let mut mcp = Mcp::start(&mut command());
    let replay = mcp.call("orch_report", accepted.clone());
    assert_eq!(replay["state"], "pending", "{replay}");
    assert_eq!(replay["replayed_from_receipt"], true);
    assert_eq!(read_receipt("accepted-review"), original);
    accepted["summary"] = json!("Changed");
    assert_eq!(
        mcp.call("orch_report", accepted)["error"],
        "orch_call_id_payload_conflict"
    );
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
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
        ("auto-pass", "printf 'build-ok' > artifact", "completed"),
        ("auto-check-fail", "printf 'build-ok' > artifact", "failed"),
    ] {
        let cwd = root.join(case);
        fs::create_dir(&cwd).unwrap();
        let mut mcp = Mcp::start(&mut command());
        let work = mcp.call("orch_work", json!({"action":"create","call_id":format!("work-{case}"),
            "tier":"direct","title":"Build and check","goal":"Verify the build","delivery_mode":"notify_only",
            "verification_policy":if case.starts_with("auto-") {"automated"} else {"none"}}));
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
            "command":if case == "auto-check-fail" {"printf 'check\\n' >> runs; exit 7"} else {"test \"$(cat artifact)\" = build-ok && printf 'check\\n' >> runs"}}}),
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
        if case == "pass" || case == "auto-pass" || case == "auto-check-fail" {
            assert_eq!(fs::read_to_string(cwd.join("runs")).unwrap(), "check\n");
            assert_eq!(
                final_work["participants"][1]["verification"]["verdict"],
                if case == "auto-check-fail" {
                    "fail"
                } else {
                    "pass"
                }
            );
        } else {
            assert!(!cwd.join("runs").exists());
            assert_eq!(final_work["participants"].as_array().unwrap().len(), 1);
        }
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn completed_fixed_plan_allows_shell_continuation() {
    let root = tmp_dir("termux-orch-plan-continuation");
    let state = root.join("state");
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let tick = || assert!(command().arg("tick").output().unwrap().status.success());
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call(
        "orch_work",
        json!({
            "action":"create","call_id":"plan-continuation","title":"Plan and check",
            "goal":"Complete fixed build and registered worker","delivery_mode":"notify_only",
            "steps":[{"step_id":"build","cwd":workspace,"isolation":"readonly",
                "command":"while [ ! -f release-build ]; do sleep 0.05; done; true"}]
        }),
    );
    assert_eq!(created["state"], "ok", "{created}");
    let id = created["work_id"].as_str().unwrap();
    let get = |mcp: &mut Mcp| {
        mcp.call("orch_works", json!({"action":"read","work_id":id}))["work"].clone()
    };
    tick();
    assert_eq!(get(&mut mcp)["participants"][0]["step_id"], "build");
    let worker = mcp.call(
        "orch_dispatch",
        json!({
            "action":"register_worker","call_id":"plan-continuation-worker","work_id":id,
            "backend":"shell","cwd":workspace,"isolation":"readonly",
            "command":"while [ ! -f release-worker ]; do sleep 0.05; done; true"
        }),
    );
    assert_eq!(worker["state"], "ok", "{worker}");
    let arm = |mcp: &mut Mcp, call: &str| {
        mcp.call(
            "orch_dispatch",
            json!({
                "action":"wait_set","call_id":call,"work_id":id,"all_of":["W1","W2"],
                "then_verify_shell":{"cwd":workspace,"command":"printf check >> runs"}
            }),
        )
    };
    let rejected = arm(&mut mcp, "plan-continuation-premature");
    assert_eq!(rejected["error"], "steps_pending", "{rejected}");
    fs::write(workspace.join("release-build"), "").unwrap();
    wait_for(|| {
        tick();
        let work = get(&mut mcp);
        (work["participants"][0]["state"] == "completed").then_some(())
    });
    let accepted = arm(&mut mcp, "plan-continuation-ready");
    assert_eq!(accepted["state"], "ok", "{accepted}");
    fs::write(workspace.join("release-worker"), "").unwrap();
    let completed = wait_for(|| {
        tick();
        let work = get(&mut mcp);
        (work["state"] == "completed").then_some(work)
    });
    assert_eq!(completed["participants"].as_array().unwrap().len(), 3);
    assert_eq!(
        completed["participants"][2]["verification"]["verdict"],
        "pass"
    );
    tick();
    assert_eq!(fs::read_to_string(workspace.join("runs")).unwrap(), "check");
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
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
    exercise_compiled_rollover(false, false, None, false, false, false);
}

#[test]
fn compiled_context_limit_rolls_over_with_turn_threshold_disabled() {
    exercise_compiled_rollover(true, false, None, false, false, false);
}

#[test]
fn compiled_unscoped_rollover_recovers_the_original_lane_without_listing_chats() {
    exercise_compiled_rollover(true, true, None, false, false, false);
}

#[test]
fn input_size_recovery_reuses_bounded_checkpoint_in_one_fresh_chat() {
    exercise_compiled_rollover(true, true, Some(false), false, false, false);
}

#[test]
fn input_size_recovery_stops_after_fresh_chat_rejects() {
    exercise_compiled_rollover(true, true, Some(true), false, false, false);
}

#[test]
fn compiled_unarmed_lead_recovers_after_pause_and_retains_uncertain_context_effect() {
    exercise_compiled_rollover(true, false, None, true, false, false);
}

#[test]
fn compiled_transient_lead_rejections_preserve_logical_intent_and_original_attempt() {
    exercise_compiled_rollover(false, false, None, false, true, false);
}

#[test]
fn compiled_derived_settlement_survives_automatic_rollover_and_replay() {
    exercise_compiled_rollover(false, false, None, false, false, true);
}

fn exercise_compiled_rollover(
    context_limit: bool,
    unscoped: bool,
    reject_fresh_size: Option<bool>,
    lifecycle_probe: bool,
    retry_probe: bool,
    auto_rollover_probe: bool,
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
        bootstrap_rejection: Option<&'static str>,
        retry_rejections: std::collections::VecDeque<(&'static str, bool)>,
        retry_attempts: Vec<(String, String, String)>,
        rejected_lanes: HashMap<String, Value>,
        host_stopped: bool,
        create_calls: usize,
        turns: u64,
        local_turn_error: Option<&'static str>,
        wake_rejection: Option<&'static str>,
        wake_rejections: usize,
        ambiguous_wake: bool,
        active_lane: Option<String>,
        hold_active: bool,
        wake_lanes: Vec<String>,
        lanes: HashMap<String, String>,
        selections: HashMap<String, Value>,
        title_wire: FixtureTitleWire,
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
            let mut media_type = String::new();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(s) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = s.trim().parse().unwrap();
                }
                if let Some(s) = line.to_ascii_lowercase().strip_prefix("content-type:") {
                    media_type = s.trim().to_owned();
                }
            }
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let mut p = server.lock().unwrap();
            let result = match path.as_str() {
                "/control/status" => {
                    json!({"auth_state":"authenticated","pinned_send":true,"account":{"id":"fixture-user","account_id":if p.wrong_account {"other-account"} else {"pinned-account"}}})
                }
                "/control/observe" => {
                    let lane = body["lane_id"].as_str().unwrap_or_default();
                    assert_eq!(media_type, "application/vnd.codex.observation-v1");
                    if let Some(receipt) = p.rejected_lanes.get(lane) {
                        assert_eq!(body["local_only"], true, "historical rejection is local");
                        assert_eq!(body["chat_id"], receipt["chat_id"]);
                        receipt.clone()
                    } else if body["local_only"] == true
                        && lane.is_empty()
                        && body["chat_id"] == "lead-1"
                    {
                        json!({"state":if p.local_turn_error.is_some() {"error"} else {"settled"},
                            "generating":false,"chat_id":"lead-1","error":p.local_turn_error})
                    } else if body["local_only"] != true && lane.is_empty() {
                        let chat = body["chat_id"].as_str().unwrap_or_default();
                        assert!(
                            p.lanes.values().any(|value| value == chat),
                            "unknown chat {chat}"
                        );
                        json!({"state":"settled","generating":false,"chat_id":chat,
                            "remote_stream_status":"COMPLETE","ready_for_send":true})
                    } else if p.hold_active && p.active_lane.as_deref() == Some(lane) {
                        json!({"state":"in_progress","generating":true,"lane_id":lane,
                            "chat_id":p.lanes.get(lane),"selection":p.selections.get(lane)})
                    } else {
                        json!({"state":"settled","generating":false,"lane_id":lane,"chat_id":p.lanes.get(lane),"selection_durable":true,"native_disposition_durable":true,"selection":p.selections.get(lane)})
                    }
                }
                "/control/send" => {
                    assert_eq!(media_type, "application/vnd.codex.selection-v2");
                    assert_eq!(body["strict_project"], true);
                    assert_eq!(body["preserve_selection"], !body["chat_id"].is_null());
                    assert_eq!(body["expected_account_id"], "pinned-account");
                    assert_eq!(body["project_id"].as_str(), project);
                    let prompt = body["prompt"].as_str().unwrap().to_owned();
                    if !retry_probe
                        && !auto_rollover_probe
                        && (p.create_calls == 2
                            || (p.create_calls == 1 && body["chat_id"].is_null()))
                    {
                        assert_eq!(body["model"], "gpt-6-2-instant");
                        if body["chat_id"].is_null() && p.create_calls == 1 {
                            // The deliberate switch to Instant omits effort.
                            assert!(body["reasoning_effort"].is_null());
                        } else {
                            // Continuation and a same-pair later bootstrap
                            // preserve the admitted explicit no-effort pair.
                            assert_eq!(body["reasoning_effort"], "chatgpt-no-effort");
                        }
                    } else {
                        assert_eq!(body["model"], "gpt-6-2-thinking");
                        assert_eq!(body["reasoning_effort"], "max");
                    }
                    let lane = body["lane_id"].as_str().unwrap().to_owned();
                    let selection = json!({"scope":"wire_only","picker_verified":false,
                        "account_id":"pinned-account","user_id":"fixture-user","project_id":project,
                        "catalog_scope":if project.is_some() {"gizmo"} else {"chat"},
                        "model":body["model"],"thinking_effort":if body["model"]=="gpt-6-2-instant" {None} else {Some("max")}});
                    if retry_probe {
                        let purpose = if prompt.starts_with("[ORCH_DELIVERY ") {
                            "wake"
                        } else if prompt.starts_with("[ORCH_ROLLOVER ") {
                            "bootstrap"
                        } else if prompt.starts_with("[ORCH_INBOX_REPLAY ") {
                            "replay"
                        } else {
                            "launch"
                        };
                        if purpose != "launch" {
                            p.retry_attempts.push((
                                purpose.into(),
                                lane.clone(),
                                prompt.split_once('\n').expect("marker").1.to_owned(),
                            ));
                            if p.retry_rejections
                                .front()
                                .is_some_and(|(kind, _)| *kind == purpose)
                            {
                                let (_, lost) = p.retry_rejections.pop_front().unwrap();
                                let receipt = json!({"state":"error","error":"backend_http_429",
                                    "retry_after":"5","lane_id":lane,"chat_id":body["chat_id"],
                                    "pre_dispatch":true,"generating":false,"native_pre_dispatch_durable":true,
                                    "expected_account_id":"pinned-account","expected_user_id":"fixture-user","project_id":project,"strict_project":true});
                                p.rejected_lanes.insert(lane.clone(), receipt.clone());
                                if lost {
                                    continue;
                                }
                                let raw = receipt.to_string();
                                write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                                continue;
                            }
                        }
                    }
                    if body["chat_id"] == "lead-1" && prompt.starts_with("[ORCH_DELIVERY ") {
                        p.wake_lanes.push(lane.clone());
                        if p.ambiguous_wake {
                            p.ambiguous_wake = false;
                            p.active_lane = Some(lane.clone());
                            p.lanes.insert(lane.clone(), "lead-1".to_owned());
                            p.selections.insert(lane.clone(), selection.clone());
                            // A possibly executed original effect with no
                            // positive pre-dispatch or terminal disposition.
                            let raw = json!({"state":"error","error":"context_length_exceeded",
                                "lane_id":lane,"chat_id":"lead-1","selection":selection})
                            .to_string();
                            write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                            continue;
                        }
                        if let Some(error) = p.wake_rejection.take() {
                            p.wake_rejections += 1;
                            let raw=json!({"state":"error","error":error,"lane_id":lane,"pre_dispatch":true}).to_string();
                            write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                            continue;
                        }
                    }
                    p.selections.insert(lane.clone(), selection.clone());
                    if body["chat_id"].is_null() && prompt.contains("Lead [L1]") {
                        p.lanes.insert(lane.clone(), "lead-1".to_owned());
                        let raw = json!({"state":"settled","generating":false,"chat_id":"lead-1","lane_id":lane,"selection_durable":true,"native_disposition_durable":true,"selection":selection}).to_string();
                        write!(conn, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}", raw.len()).unwrap();
                        continue;
                    }
                    if body["chat_id"].is_null() {
                        p.create_calls += 1;
                        assert!(prompt.contains("CHECKPOINT_LEAD"));
                        if let Some(error) = p.bootstrap_rejection.take() {
                            let raw=json!({"state":"error","error":error,"lane_id":lane,"pre_dispatch":true}).to_string();
                            write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                            continue;
                        }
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
                    let ordinary_wake =
                        auto_rollover_probe && prompt.starts_with("[ORCH_DELIVERY ");
                    p.messages.push(prompt);
                    if ordinary_wake {
                        p.active_lane = Some(lane.clone());
                        p.hold_active = true;
                        p.wake_lanes.push(lane.clone());
                        let raw = json!({"state":"in_progress","generating":true,"chat_id":next,
                            "lane_id":lane,"selection":selection})
                        .to_string();
                        write!(
                            conn,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                            raw.len()
                        )
                        .unwrap();
                        continue;
                    }
                    if body["chat_id"].is_null() && p.reject_create_receipt {
                        p.reject_create_receipt = false;

                        continue;
                    }
                    json!({"state":"settled","generating":false,"chat_id":next,"lane_id":lane,"selection_durable":true,"native_disposition_durable":true,"selection":selection})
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
                    assert_eq!(media_type, "application/vnd.codex.title-v2");
                    let chat_id = path.split('/').nth(3).unwrap().to_owned();
                    match p.title_wire.admission(&chat_id, &body) {
                        Err(reply) => reply,
                        Ok(body) => {
                            assert_eq!(body["expected_account_id"], "pinned-account");
                            assert_eq!(body["expected_user_id"], "fixture-user");
                            assert_eq!(body["strict_project"], true);
                            assert_eq!(body["expected_project_id"].as_str(), project);
                            p.host_stopped = false;
                            p.titles
                                .insert(path, body["title"].as_str().unwrap().to_owned());
                            p.title_wire.settle(&chat_id,&body,json!({"state":"ok","title":body["title"],"identity_verified":true,"title_verified":true,"account_id":"pinned-account","user_id":"fixture-user","gizmo_id":project}))
                        }
                    }
                }
                "/control/chats/lead-2" | "/control/chats/lead-3" => {
                    let turns = p
                        .messages
                        .iter()
                        .map(|text| json!({"role":"user","text":text}))
                        .collect::<Vec<_>>();
                    json!({"state":"ok","chat_id":path.rsplit('/').next().unwrap(),"gizmo_id":project,"user_turn_count":turns.len(),"messages":turns})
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
            "project_id":project,"lead_kind":"chatgpt",
            "lead_model":"gpt-6-2-thinking","lead_reasoning_effort":"max",
            "lead_rollover_turns":if context_limit {0} else if auto_rollover_probe {1} else {2},
            "max_wakeups":if lifecycle_probe || context_limit && !unscoped && reject_fresh_size.is_none() {1} else {20},
            "delivery_mode":"notify_only",
        }),
    );
    let wid = created["work_id"].as_str().unwrap();
    assert_eq!(created["lead"]["generation"], 1);
    if retry_probe {
        let read = |mcp: &mut Mcp| {
            mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone()
        };
        let count = |purpose: &str| {
            provider
                .lock()
                .unwrap()
                .retry_attempts
                .iter()
                .filter(|(p, _, _)| p == purpose)
                .count()
        };
        let verify_rejected = |w: &Value, purpose: &str, count_expected: usize| {
            let round = &w["lead_round"];
            assert_eq!(round["disposition"], "rejected_before_dispatch", "{w}");
            assert_eq!(round["accepted"], false);
            assert_eq!(round["error"], "backend_http_429");
            assert_eq!(count(purpose), count_expected);
            let due = round["retry_not_before_unix"]
                .as_u64()
                .expect("durable retry deadline");
            let now = || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
            };
            assert!(due > now() && due <= now() + 5, "deadline {due}");
            // Every tick runs a new compiled relay process. No effect before
            // the saved deadline even though the old in-memory gate is gone.
            tick();
            assert_eq!(count(purpose), count_expected);
            while now() < due {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        };
        {
            let mut p = provider.lock().unwrap();
            p.retry_rejections.extend([
                ("wake", false),
                ("wake", true),
                ("bootstrap", false),
                ("bootstrap", true),
                ("replay", false),
                ("replay", true),
            ]);
        }
        let wait = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_set","call_id":"retry-wake",
            "work_id":wid,"deadline_secs":86400,"on_user_event":true,"wake_target":"lead"}),
        );
        assert_eq!(wait["state"], "ok", "{wait}");
        let changed = mcp.call(
            "orch_work",
            json!({"action":"update_scope","call_id":"retry-trigger",
            "work_id":wid,"goal":"Retry a positively rejected owner attempt"}),
        );
        assert_eq!(changed["state"], "ok", "{changed}");
        let cursor = read(&mut mcp)["consumed_seq"].clone();
        tick();
        let first = read(&mut mcp);
        let first_lane = first["lead_round"]["lane_id"].clone();
        assert_eq!(first["consumed_seq"], cursor);
        assert_eq!(first["budget"]["wakeups_used"], 1);
        verify_rejected(&first, "wake", 1);
        tick();
        let lost = read(&mut mcp);
        assert_ne!(lost["lead_round"]["lane_id"], first_lane);
        assert!(lost["lead_round"]["disposition"].is_null());
        assert_eq!(count("wake"), 2);
        assert_eq!(lost["consumed_seq"], cursor);
        tick();
        let recovered = read(&mut mcp);
        assert_eq!(
            recovered["lead_round"]["lane_id"],
            lost["lead_round"]["lane_id"]
        );
        assert_eq!(recovered["consumed_seq"], cursor);
        verify_rejected(&recovered, "wake", 2);
        tick();
        let woke = read(&mut mcp);
        assert_eq!(woke["lead_round"]["disposition"], "completed", "{woke}");
        assert_eq!(count("wake"), 3);
        assert_eq!(woke["budget"]["wakeups_used"], 1);
        assert!(woke["consumed_seq"].as_u64().unwrap() > cursor.as_u64().unwrap());
        let wait = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_set","call_id":"retry-handoff-wait",
            "work_id":wid,"deadline_secs":86400,"on_user_event":false,"wake_target":"lead"}),
        );
        assert_eq!(wait["state"], "ok", "{wait}");
        let old = read(&mut mcp);
        let result = mcp.call(
            "orch_call",
            json!({"action":"lead_rollover","arguments":{
            "work_id":wid,"call_id":"retry-bootstrap","expected_lead_generation":1,
            "checkpoint_md":"CHECKPOINT_LEAD same logical handoff"}}),
        );
        assert_eq!(result["state"], "pending", "{result}");
        let first = read(&mut mcp);
        assert_eq!(first["lead"], old["lead"]);
        assert_eq!(first["consumed_seq"], old["consumed_seq"]);
        assert_eq!(first["lead_rollover"]["dispatched"], false);
        assert_eq!(
            first["lead_rollover"]["lane_id"],
            first["lead_round"]["lane_id"]
        );
        assert_eq!(
            first["lead_rollover"]["next_probe_at_unix"], 0,
            "no second retry deadline on the handoff intent"
        );
        verify_rejected(&first, "bootstrap", 1);
        tick();
        let lost = read(&mut mcp);
        assert_eq!(lost["lead_rollover"]["dispatched"], true);
        assert!(lost["lead_round"]["disposition"].is_null());
        assert_ne!(
            lost["lead_round"]["lane_id"],
            first["lead_round"]["lane_id"]
        );
        assert_eq!(count("bootstrap"), 2);
        tick();
        let recovered = read(&mut mcp);
        assert_eq!(
            recovered["lead_round"]["lane_id"],
            lost["lead_round"]["lane_id"]
        );
        assert_eq!(recovered["lead"], old["lead"]);
        assert_eq!(recovered["consumed_seq"], old["consumed_seq"]);
        verify_rejected(&recovered, "bootstrap", 2);
        tick();
        let replay = read(&mut mcp);
        assert_eq!(count("bootstrap"), 3);
        assert_eq!(
            provider.lock().unwrap().create_calls,
            1,
            "one real replacement"
        );
        assert_eq!(replay["lead"]["generation"], 2, "{replay}");
        assert_eq!(replay["consumed_seq"], old["consumed_seq"]);
        let prefix = replay["lead_replay"]["through_seq"].clone();
        let purpose = replay["lead_round"]["purpose"].clone();
        verify_rejected(&replay, "replay", 1);
        tick();
        let lost = read(&mut mcp);
        assert_eq!(lost["lead_round"]["purpose"], purpose);
        assert!(lost["lead_round"]["disposition"].is_null());
        assert_eq!(lost["lead_replay"]["through_seq"], prefix);
        assert_eq!(lost["consumed_seq"], old["consumed_seq"]);
        tick();
        let recovered = read(&mut mcp);
        assert_eq!(
            recovered["lead_round"]["lane_id"],
            lost["lead_round"]["lane_id"]
        );
        assert_eq!(recovered["lead_round"]["purpose"], purpose);
        assert_eq!(recovered["consumed_seq"], old["consumed_seq"]);
        verify_rejected(&recovered, "replay", 2);
        tick();
        let accepted = read(&mut mcp);
        assert_eq!(accepted["lead_round"]["disposition"], "completed");
        assert_eq!(accepted["lead_round"]["purpose"], purpose);
        assert_eq!(count("replay"), 3);
        let done = wait_for(|| {
            tick();
            let w = read(&mut mcp);
            w["lead_replay"].is_null().then_some(w)
        });
        assert_eq!(done["consumed_seq"], prefix);
        assert_eq!(done["budget"]["wakeups_used"], 1);
        let p = provider.lock().unwrap();
        for kind in ["wake", "bootstrap", "replay"] {
            let attempts = p
                .retry_attempts
                .iter()
                .filter(|(k, _, _)| k == kind)
                .take(3)
                .collect::<Vec<_>>();
            assert_eq!(attempts.len(), 3);
            assert!(
                attempts
                    .windows(2)
                    .all(|a| a[0].1 != a[1].1 && a[0].2 == a[1].2),
                "{kind}: distinct attempt IDs, unchanged logical payload"
            );
        }
        assert_eq!(p.rejected_lanes.len(), 6);
        assert_eq!(p.create_calls, 1);
        assert!(p.retry_rejections.is_empty());
        drop(p);
        let events = mcp.call(
            "orch_works",
            json!({"action":"inbox","work_id":wid,"limit":100}),
        );
        assert_eq!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == "lead.round_settled"
                    && e["data"]["disposition"] == "rejected_before_dispatch"
                    && e["data"]["retry_not_before_unix"].is_u64())
                .count(),
            6
        );
        drop(mcp);
        let mut stop = std::net::TcpStream::connect(addr).unwrap();
        stop.write_all(b"GET /shutdown HTTP/1.1\r\n\r\n").unwrap();
        mock.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    if lifecycle_probe {
        let read = |mcp: &mut Mcp| {
            mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone()
        };
        let initial = read(&mut mcp);
        assert_eq!(initial["lead_round"]["disposition"], "completed");
        assert!(initial["wait_set"].is_null());
        // The model deliberately ends without a continuation, but an
        // explicit user pause is authoritative even after settlement.
        let pause = mcp.call(
            "orch_report",
            json!({"action":"need_user","call_id":"pause-unarmed",
            "work_id":wid,"summary":"Explicit pause before continuation","flush_now":false}),
        );
        assert_eq!(pause["state"], "ok", "{pause}");
        tick();
        tick();
        let paused = read(&mut mcp);
        assert_eq!(paused["state"], "waiting_user");
        assert_eq!(paused["lead_round"]["projected"], true);
        assert!(paused["wait_set"].is_null());
        assert_eq!(paused["budget"]["wakeups_used"], 0);
        assert!(provider.lock().unwrap().wake_lanes.is_empty());
        // A delayed model Wait-Set registration after an explicit pause
        // must not reopen admission. Clear it again while remaining paused
        // so the rest of this fixture tests unarmed recovery on resume.
        let delayed = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_set","call_id":"delayed-paused-wait",
            "work_id":wid,"deadline_secs":1,"on_user_event":false,"wake_target":"lead"}),
        );
        assert_eq!(delayed["state"], "ok", "{delayed}");
        assert_eq!(delayed["work_state"], "waiting_user");
        tick();
        assert_eq!(read(&mut mcp)["state"], "waiting_user");
        assert!(provider.lock().unwrap().wake_lanes.is_empty());
        let cleared = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_clear","call_id":"clear-paused-wait","work_id":wid}),
        );
        assert_eq!(cleared["state"], "ok", "{cleared}");
        assert_eq!(read(&mut mcp)["state"], "waiting_user");
        {
            let mut p = provider.lock().unwrap();
            p.ambiguous_wake = true;
            p.hold_active = true;
        }
        let resumed=mcp.call("orch_call",json!({"action":"budget_extend","arguments":{"work_id":wid,"call_id":"resume-unarmed"}}));
        assert_eq!(resumed["state"], "ok", "{resumed}");
        tick();
        let uncertain = read(&mut mcp);
        let lane = uncertain["lead_round"]["lane_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(
            uncertain["lead_round"]["lane_id"],
            initial["lead_round"]["lane_id"]
        );
        assert_eq!(uncertain["lead_round"]["accepted"], false);
        assert!(uncertain["lead_round"]["disposition"].is_null());
        assert_eq!(uncertain["budget"]["wakeups_used"], 1);
        assert_eq!(provider.lock().unwrap().wake_lanes, vec![lane.clone()]);
        // A new compiled Relay process recovers the exact original lane
        // rather than interpreting the bare context error as safe replay.
        tick();
        let active = read(&mut mcp);
        assert_eq!(active["lead_round"]["lane_id"], lane);
        assert_eq!(active["lead_round"]["accepted"], true);
        assert!(active["lead_round"]["disposition"].is_null());
        for _ in 0..3 {
            tick();
        }
        let still_active = read(&mut mcp);
        assert_eq!(still_active["lead_round"]["lane_id"], lane);
        assert_eq!(still_active["lead"]["generation"], 1);
        assert!(still_active["lead_rollover"].is_null());
        assert_eq!(provider.lock().unwrap().wake_lanes, vec![lane.clone()]);
        assert_eq!(provider.lock().unwrap().create_calls, 0);
        provider.lock().unwrap().hold_active = false;
        let exhausted = wait_for(|| {
            tick();
            let w = read(&mut mcp);
            (w["state"] == "waiting_user" && w["lead_round"]["disposition"] == "completed")
                .then_some(w)
        });
        assert_eq!(exhausted["lead_round"]["lane_id"], lane);
        assert_eq!(exhausted["lead_round"]["projected"], true);
        assert_eq!(exhausted["wait_set"]["armed"], true);
        assert_eq!(exhausted["budget"]["wakeups_used"], 1);
        tick();
        assert_eq!(provider.lock().unwrap().wake_lanes, vec![lane.clone()]);
        let resumed = mcp.call(
            "orch_call",
            json!({"action":"budget_extend","arguments":{
            "work_id":wid,"call_id":"extend-exhausted","add_wakeups":1}}),
        );
        assert_eq!(resumed["state"], "ok", "{resumed}");
        let second = wait_for(|| {
            tick();
            let w = read(&mut mcp);
            (w["budget"]["wakeups_used"] == 2
                && w["lead_round"]["disposition"] == "completed"
                && w["lead_round"]["lane_id"] != lane)
                .then_some(w)
        });
        assert_eq!(second["lead"]["generation"], 1);
        for _ in 0..3 {
            tick();
        }
        let p = provider.lock().unwrap();
        assert_eq!(p.wake_lanes.len(), 2);
        assert_ne!(p.wake_lanes[0], p.wake_lanes[1]);
        assert_eq!(p.create_calls, 0);
        drop(p);
        drop(mcp);
        let mut stop = std::net::TcpStream::connect(addr).unwrap();
        stop.write_all(b"GET /shutdown HTTP/1.1\r\n\r\n").unwrap();
        mock.join().unwrap();
        fs::remove_dir_all(root).unwrap();
        return;
    }
    let wait = mcp.call(
        "orch_dispatch",
        json!({"action":"wait_set","call_id":"rollover-wait",
        "work_id":wid,"deadline_secs":86400,"on_user_event":context_limit,"wake_target":"lead"}),
    );
    assert_eq!(wait["state"], "ok", "{wait}");
    if context_limit {
        {
            let mut p = provider.lock().unwrap();
            p.turns = 2;
            // A historical error is not evidence of a new rejected effect.
            p.local_turn_error = Some("context_length_exceeded");
        }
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
            p.wake_rejection = Some(if reject_fresh_size.is_some() {
                "input_too_large"
            } else {
                "context_length_exceeded"
            });
        }
    }
    if context_limit {
        let update = mcp.call(
            "orch_work",
            json!({"action":"update_scope","call_id":"wake-context",
            "work_id":wid,"goal":"Exercise actual context admission rejection"}),
        );
        assert_eq!(update["state"], "ok", "{update}");
        tick();
        assert_eq!(provider.lock().unwrap().wake_rejections, 1);
        assert_eq!(provider.lock().unwrap().create_calls, 0);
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
    tick();
    if unscoped {
        tick();
        assert_eq!(provider.lock().unwrap().listing_pages, 0);
    }
    let w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    assert_eq!(w["work"]["lead"]["generation"], 2, "{w}");
    assert_eq!(w["work"]["lead"]["history"][0]["ref_id"], "lead-1");
    assert_eq!(w["work"]["lead"]["ref_id"], "lead-2");
    assert_eq!(w["work"]["lead"]["model"], "gpt-6-2-thinking");
    assert_eq!(w["work"]["lead"]["reasoning_effort"], "max");
    assert_eq!(w["work"]["lead"]["selection"]["model"], "gpt-6-2-thinking");
    assert_eq!(w["work"]["lead"]["selection"]["thinking_effort"], "max");
    let wait=mcp.call("orch_dispatch",json!({"action":"wait_set","call_id":"replacement-wait",
        "work_id":wid,"expected_lead_generation":2,"deadline_secs":86400,"on_user_event":false,"wake_target":"lead"}));
    assert_eq!(wait["state"], "ok", "{wait}");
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

    // Each accepted batch requires a separate terminal cursor projection.
    // Bound progress by the actual replay prefix (including notification
    // and settlement events), not the earlier three-batch fixture count.
    let before = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    let through = before["work"]["lead_replay"]["through_seq"]
        .as_u64()
        .unwrap_or(0);
    let remaining = through.saturating_sub(before["work"]["consumed_seq"].as_u64().unwrap());
    let mut w = before;
    for _ in 0..=remaining.saturating_mul(2) + 2 {
        if w["work"]["lead_replay"].is_null() {
            break;
        }
        tick();
        w = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    }
    assert_eq!(w["work"]["lead"]["generation"], 2);
    assert!(w["work"]["lead_replay"].is_null(), "{w}");
    let events = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":wid,"after_seq":0,"limit":50}),
    );
    for (id, kind) in [
        ("registered:L2:lead-2", "lead.registered"),
        ("title-verified:L2:lead-2", "session.title_verified"),
    ] {
        assert_eq!(
            events["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["event_id"] == id && e["kind"] == kind)
                .count(),
            1,
            "replacement registration and title receipts: {events}"
        );
    }
    let rollover = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["kind"] == "lead.rolled_over")
        .unwrap();
    // Keep the original exact-prefix/no-duplicates assertion below.
    // The new registration/title receipts must exist after that frozen
    // boundary and remain available in the ordinary unconsumed Inbox.
    let handoff_seq = rollover["seq"].as_u64().unwrap();
    assert_eq!(through, handoff_seq);
    assert_eq!(w["work"]["consumed_seq"], handoff_seq);
    for id in ["registered:L2:lead-2", "title-verified:L2:lead-2"] {
        let event = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["event_id"] == id)
            .unwrap();
        assert!(event["seq"].as_u64().unwrap() > handoff_seq);
    }
    assert_eq!(
        rollover["data"]["reason"],
        if context_limit {
            if reject_fresh_size.is_some() {
                "context limit (input_too_large)"
            } else {
                "context limit (context_length_exceeded)"
            }
        } else if auto_rollover_probe {
            "turn threshold (2/1)"
        } else {
            "turn threshold (2/2)"
        }
    );
    {
        let p = provider.lock().unwrap();
        assert_eq!(p.create_calls, 1);
        assert_eq!(p.titles["/control/chats/lead-2/rename"], "[L2] Pinned Lead");
        let batches: Vec<_> = p
            .messages
            .iter()
            .filter(|text| text.starts_with("[ORCH_INBOX_REPLAY"))
            .collect();
        let replayed: Vec<u64> = batches
            .iter()
            .flat_map(|text| {
                let payload = text.split("Typed Inbox events:\n").nth(1).unwrap();
                serde_json::from_str::<Vec<Value>>(payload)
                    .unwrap()
                    .into_iter()
                    .map(|event| event["seq"].as_u64().unwrap())
            })
            .collect();
        assert_eq!(
            replayed,
            (1..=rollover["seq"].as_u64().unwrap()).collect::<Vec<_>>()
        );
        assert_eq!(batches.len(), replayed.len().div_ceil(8));
        let messages = p.messages.join("\n");
        for seq in 0..18 {
            assert_eq!(
                messages.matches(&format!("REPLAY_EVENT_{seq:02}")).count(),
                1
            );
        }
        assert_eq!(messages.matches("lead.rolled_over").count(), 1);
    }
    if !context_limit && !unscoped {
        // A normal user event wakes the replacement after the frozen replay.
        // Both naming receipts must arrive through that ordinary delivery,
        // once each, not disappear behind the already consumed prefix.
        let rows = events["events"].as_array().unwrap();
        let naming: Vec<u64> = ["registered:L2:lead-2", "title-verified:L2:lead-2"]
            .iter()
            .map(|id| {
                rows.iter().find(|e| e["event_id"] == *id).unwrap()["seq"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        let armed = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_set",
            "call_id":"post-handoff-ordinary-wake","work_id":wid,"expected_lead_generation":2,
            "deadline_secs":86400,"on_user_event":true,"wake_target":"lead"}),
        );
        assert_eq!(armed["state"], "ok", "{armed}");
        let updated = mcp.call(
            "orch_work",
            json!({"action":"update_scope",
            "call_id":"post-handoff-scope","work_id":wid,"expected_lead_generation":2,
            "reason":"POST_HANDOFF_ORDINARY_SCOPE"}),
        );
        assert_eq!(updated["state"], "ok", "{updated}");
        let target = updated["last_seq"].as_u64().unwrap();
        if auto_rollover_probe {
            let active = wait_for(|| {
                tick();
                let w =
                    mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
                (w["lead"]["generation"] == 2
                    && w["consumed_seq"].as_u64().unwrap() >= target
                    && w["lead_round"]["purpose"]["kind"] == "wake"
                    && w["lead_round"]["accepted"] == true
                    && w["lead_round"]["disposition"].is_null())
                .then_some(w)
            });
            let original_lane = active["lead_round"]["lane_id"].as_str().unwrap().to_owned();
            let original_budget = active["budget"]["wakeups_used"].as_u64().unwrap();
            assert_eq!(provider.lock().unwrap().create_calls, 1);
            provider.lock().unwrap().hold_active = false;
            // The existing threshold policy must replace this settled round
            // automatically. No new manual wait or owner send is allowed.
            let next = wait_for(|| {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                tick();
                let w =
                    mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
                if w["lead"]["generation"] == 3 && w["lead_replay"].is_null() {
                    if w["lead_round"]["purpose"]["kind"] == "wake"
                        && w["lead_round"]["accepted"] == true
                    {
                        return Some(w);
                    }
                    let due = w["budget"]["last_wakeup_unix"].as_u64().unwrap()
                        + w["budget"]["min_cooldown_secs"].as_u64().unwrap();
                    if now >= due && w["lead_round"]["projected"] == true {
                        panic!("derived continuation lost after automatic handoff: {w}");
                    }
                }
                assert_eq!(w["budget"]["wakeups_used"], original_budget);
                None
            });
            assert_eq!(next["lead"]["ref_id"], "lead-3");
            assert_eq!(next["wait_set"]["settled_round"], original_lane);
            assert_eq!(
                next["wait_set"]["wait_id"],
                format!("round:{original_lane}")
            );
            assert_eq!(next["wait_set"]["armed"], false);
            assert_eq!(next["budget"]["wakeups_used"], original_budget + 1);
            let next_lane = next["lead_round"]["lane_id"].as_str().unwrap().to_owned();
            assert_ne!(next_lane, original_lane);
            assert!(next["lead_round"]["disposition"].is_null());
            tick();
            let same =
                mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
            assert_eq!(same["lead_round"]["lane_id"], next_lane);
            assert_eq!(same["budget"]["wakeups_used"], original_budget + 1);
            let inbox = mcp.call(
                "orch_works",
                json!({"action":"inbox","work_id":wid,"after_seq":0,"limit":200}),
            );
            assert_eq!(
                inbox["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["kind"] == "lead.round_settled"
                        && e["data"]["lane_id"] == original_lane)
                    .count(),
                1
            );
            let p = provider.lock().unwrap();
            assert_eq!(p.create_calls, 2);
            assert_eq!(p.wake_lanes, vec![original_lane, next_lane]);
            drop(p);
            drop(mcp);
            let mut stop = std::net::TcpStream::connect(addr).unwrap();
            stop.write_all(b"GET /shutdown HTTP/1.1\r\n\r\n").unwrap();
            mock.join().unwrap();
            fs::remove_dir_all(root).unwrap();
            return;
        }
        let settled = wait_for(|| {
            tick();
            let work =
                mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
            (work["consumed_seq"].as_u64().unwrap() >= target
                && work["lead_round"]["projected"] == true)
                .then_some(work)
        });
        assert_eq!(settled["lead"]["generation"], 2);
        assert!(settled["lead_replay"].is_null());
        let keep = mcp.call(
            "orch_dispatch",
            json!({"action":"wait_set",
            "call_id":"post-handoff-ordinary-hold","work_id":wid,"expected_lead_generation":2,
            "deadline_secs":86400,"on_user_event":false,"wake_target":"lead"}),
        );
        assert_eq!(keep["state"], "ok", "{keep}");
        tick();
        let p = provider.lock().unwrap();
        let ordinary: Vec<_> = p
            .messages
            .iter()
            .filter(|s| s.contains("[ORCH_WAKEUP]"))
            .collect();
        assert_eq!(ordinary.len(), 1, "ordinary naming wake count");
        assert!(ordinary[0].contains("POST_HANDOFF_ORDINARY_SCOPE"));
        for seq in naming {
            assert_eq!(ordinary[0].matches(&format!("- #{seq} [")).count(), 1);
        }
        assert_eq!(p.create_calls, 1);
    }
    if context_limit && !unscoped && reject_fresh_size.is_none() {
        // A context-rejected final authorized wake can finish its internal
        // bootstrap/replay without charging another logical wake. A new
        // independent manual replacement, however, requires more budget.
        assert_eq!(w["work"]["budget"]["wakeups_used"], 1);
        assert_eq!(w["work"]["budget"]["max_wakeups"], 1);
        let denied = mcp.call(
            "orch_call",
            json!({"action":"lead_rollover","arguments":{
            "work_id":wid,"call_id":"exhausted-manual-rollover","expected_lead_generation":2}}),
        );
        assert_eq!(denied["error"], "lead_rollover_failed", "{denied}");
        assert_eq!(denied["detail"], "budget_exhausted");
        let paused = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
        assert_eq!(paused["work"]["state"], "waiting_user");
        assert_eq!(paused["work"]["lead"]["generation"], 2);
        assert_eq!(provider.lock().unwrap().create_calls, 1);
        let resumed = mcp.call(
            "orch_call",
            json!({"action":"budget_extend","arguments":{
            "work_id":wid,"call_id":"authorize-new-handoff","add_wakeups":1}}),
        );
        assert_eq!(resumed["state"], "ok", "{resumed}");
    }
    let manual = mcp.call(
        "orch_call",
        json!({
            "action":"lead_rollover","arguments":{"work_id":wid,"call_id":"manual-rollover","reason":"manual_test",
            "checkpoint_md":"CHECKPOINT_LEAD updated","expected_lead_generation":2,
            "lead_model":"gpt-6-2-instant"}
        }),
    );
    assert_eq!(manual["state"], "ok", "{manual}");
    assert_eq!(manual["lead"]["generation"], 3);
    assert_eq!(manual["lead"]["model"], "gpt-6-2-instant");
    assert!(manual["lead"]["reasoning_effort"].is_null());
    assert_eq!(manual["lead"]["selection"]["model"], "gpt-6-2-instant");
    assert!(manual["lead"]["selection"]["thinking_effort"].is_null());
    for _ in 0..8 {
        tick();
    }
    assert_eq!(provider.lock().unwrap().create_calls, 2);
    if !context_limit {
        let read = |mcp: &mut Mcp| {
            mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone()
        };
        let before = wait_for(|| {
            tick();
            let w = read(&mut mcp);
            (w["lead_replay"].is_null() && w["lead_round"]["projected"] == true).then_some(w)
        });
        assert_eq!(before["lead"]["generation"], 3);
        provider.lock().unwrap().bootstrap_rejection = Some("app_target_unavailable");
        let rejected = mcp.call(
            "orch_call",
            json!({"action":"lead_rollover","arguments":{
            "work_id":wid,"call_id":"rejected-bootstrap","expected_lead_generation":3,
            "checkpoint_md":"CHECKPOINT_LEAD rejected bootstrap"}}),
        );
        assert_eq!(rejected["state"], "rejected", "{rejected}");
        assert_eq!(rejected["error"], "lead_rollover_failed");
        assert_eq!(rejected["detail"], "app_target_unavailable");
        let after = read(&mut mcp);
        assert_eq!(after["state"], "waiting_user");
        assert_eq!(after["lead"], before["lead"]);
        assert_eq!(after["consumed_seq"], before["consumed_seq"]);
        assert_eq!(
            after["lead_round"]["disposition"],
            "rejected_before_dispatch"
        );
        assert_eq!(after["lead_round"]["error"], "app_target_unavailable");
        assert!(after["lead_rollover"].is_null());
        for _ in 0..3 {
            tick();
        }
        let settled = read(&mut mcp);
        assert_eq!(settled["state"], "waiting_user");
        assert_eq!(settled["lead_round"]["projected"], true);
        assert_eq!(settled["lead"], before["lead"]);
        assert_eq!(settled["consumed_seq"], before["consumed_seq"]);
        let inbox = mcp.call(
            "orch_works",
            json!({"action":"inbox","work_id":wid,"after_seq":before["last_seq"],"limit":100}),
        );
        assert_eq!(
            inbox["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["kind"] == "lead.handoff_failed")
                .count(),
            1
        );
        assert_eq!(provider.lock().unwrap().create_calls, 3);
    }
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
fn fixed_plan_recovers_disposed_negative_and_uses_latest_check() {
    let root = tmp_dir("termux-orch-fixed-review");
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
        "action":"create","call_id":"fixed-review-create","title":"Fixed review",
        "goal":"Check plan recovery","delivery_mode":"notify_only",
        "steps":[
            {"step_id":"build","cwd":workspace,"command":"printf build >> runs","write_paths":["runs"]},
            {"step_id":"verify","cwd":workspace,"command":"while [ ! -f release ]; do sleep .05; done; test -f runs",
                "depends_on":["build"],"auto_verify":true,"isolation":"readonly"}
        ]
    }));
    assert_eq!(created["state"], "ok", "{created}");
    let id = created["work_id"].as_str().unwrap();
    let get = |mcp: &mut Mcp| {
        mcp.call("orch_works", json!({"action":"read","work_id":id}))["work"].clone()
    };
    wait_for(|| {
        tick();
        let w = get(&mut mcp);
        w["participants"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["participant_id"] == "V1")
            .then_some(())
    });
    let register = |mcp: &mut Mcp, call: &str, script: &str| {
        let r = mcp.call(
            "orch_dispatch",
            json!({
                "action":"register_verifier","call_id":call,"work_id":id,"backend":"shell",
                "slug":"audit","cwd":workspace,"isolation":"readonly","command":script
            }),
        );
        assert_eq!(r["state"], "ok", "{r}");
    };
    register(&mut mcp, "fixed-review-fail", "exit 7");
    fs::write(workspace.join("release"), "").unwrap();
    let failed = wait_for(|| {
        tick();
        let w = get(&mut mcp);
        (w["state"] == "failed_verification").then_some(w)
    });
    let challenge = failed["participants"][2]["verification"]["challenge"]
        .as_str()
        .unwrap();
    assert_eq!(failed["participants"][2]["verification"]["verdict"], "fail");
    let resume = mcp.call(
        "orch_call",
        json!({"action":"budget_extend","arguments":{
            "work_id":id,"failed_verification_challenge":challenge
        }}),
    );
    assert_eq!(resume["work_state"], "running", "{resume}");
    tick();
    assert_eq!(get(&mut mcp)["state"], "running");
    register(&mut mcp, "fixed-review-pass", "true");
    let completed = wait_for(|| {
        tick();
        let w = get(&mut mcp);
        (w["state"] == "completed").then_some(w)
    });
    assert_eq!(completed["participants"].as_array().unwrap().len(), 4);
    assert_eq!(
        completed["participants"][2]["verification"]["verdict"],
        "fail"
    );
    assert_eq!(
        completed["participants"][3]["verification"]["verdict"],
        "pass"
    );
    assert_eq!(fs::read_to_string(workspace.join("runs")).unwrap(), "build");
    assert_eq!(completed["verification_dispositions"], json!([challenge]));
    let pass = completed["participants"][3]["verification"]["challenge"]
        .as_str()
        .unwrap();
    let inbox = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":id,"limit":100}),
    );
    for round in [challenge, pass] {
        assert_eq!(
            inbox["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["event_id"] == format!("plan:verification:{round}"))
                .count(),
            1
        );
    }
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

// Fixed verifier exit failure is not an independently replaceable review.
// Both negative dispositions are exercised through the actual shell owner,
// relay, budget extension and report interfaces.
#[test]
fn failed_fixed_auto_verifier_cannot_reopen_or_be_replaced() {
    let root = tmp_dir("termux-orch-fixed-verifier-reject");
    let state = root.join("state");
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
    for (case, verdict, terminal, script) in [
        (
            "fail",
            "fail",
            "failed_verification",
            "printf verify >> runs; exit 7",
        ),
        (
            "inconclusive",
            "inconclusive",
            "waiting_user",
            "printf changed >> tracked; exit 7",
        ),
        (
            "inconclusive-reserved",
            "inconclusive",
            "waiting_user",
            "printf changed >> tracked; exit 7",
        ),
    ] {
        let workspace = root.join(case);
        fs::create_dir(&workspace).unwrap();
        if verdict == "inconclusive" {
            let git = |args: &[&str]| {
                assert!(Command::new("git")
                    .current_dir(&workspace)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success());
            };
            git(&["init", "-q"]);
            fs::write(workspace.join("tracked"), "base").unwrap();
            git(&["add", "tracked"]);
            git(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "fixture",
            ]);
        }
        let created = mcp.call("orch_work", json!({
            "action":"create","call_id":format!("fixed-reject-{case}"),"title":"Failed fixed check","goal":"Check unrecoverable step",
            "delivery_mode":"notify_only","steps":[
                {"step_id":"build","cwd":workspace,"command":"printf build >> runs","write_paths":["runs"]},
                {"step_id":"verify","cwd":workspace,"command":script,"auto_verify":true,"depends_on":["build"],"isolation":"readonly"}
            ]
        }));
        assert_eq!(created["state"], "ok", "{created}");
        let id = created["work_id"].as_str().unwrap();
        let get = |mcp: &mut Mcp| {
            mcp.call("orch_works", json!({"action":"read","work_id":id}))["work"].clone()
        };
        let failed = wait_for(|| {
            tick();
            let work = get(&mut mcp);
            (work["state"] == terminal).then_some(work)
        });
        assert_eq!(failed["participants"][1]["state"], "failed");
        assert_eq!(
            failed["participants"][1]["verification"]["verdict"],
            verdict
        );
        let challenge = failed["participants"][1]["verification"]["challenge"]
            .as_str()
            .unwrap();
        let mut args = json!({"work_id":id,"add_wakeups":9,"add_wall_secs":120});
        if case == "fail" {
            args["failed_verification_challenge"] = json!(challenge);
        }
        for _ in 0..2 {
            let rejected = mcp.call(
                "orch_call",
                json!({"action":"budget_extend","arguments":args}),
            );
            assert_eq!(
                rejected["error"], "fixed_verification_step_failed",
                "{rejected}"
            );
            let unchanged = get(&mut mcp);
            assert_eq!(unchanged["state"], terminal);
            assert_eq!(unchanged["budget"], failed["budget"]);
            assert_eq!(
                unchanged["verification_dispositions"],
                failed["verification_dispositions"]
            );
        }
        let fresh = mcp.call("orch_dispatch", json!({"action":"register_verifier","call_id":format!("fixed-replacement-{case}"),
            "work_id":id,"backend":"shell","slug":"verify","cwd":workspace,"isolation":"readonly","command":"true"}));
        if case == "fail" {
            assert_eq!(fresh["error"], "work_already_terminal", "{fresh}");
        } else {
            // waiting_user permits investigative review, but not substitution
            // for an actual required failed fixed step.
            assert_eq!(fresh["state"], "ok", "{fresh}");
            let reviewed = wait_for(|| {
                tick();
                let w = get(&mut mcp);
                (w["participants"][2]["state"] == "completed").then_some(w)
            });
            assert_eq!(
                reviewed["participants"][2]["verification"]["verdict"],
                "pass"
            );
        }
        let complete = mcp.call("orch_report", json!({"action":"complete","call_id":format!("fixed-complete-{case}"),"work_id":id,"summary":"Cannot replace fixed check","flush_now":false}));
        assert_eq!(
            complete["error"],
            if case == "fail" {
                "work_already_terminal"
            } else {
                "steps_pending"
            },
            "{complete}"
        );
        tick();
        assert_eq!(get(&mut mcp)["state"], terminal);
        assert_eq!(
            fs::read_to_string(workspace.join("runs")).unwrap(),
            if case == "fail" {
                "buildverify"
            } else {
                "build"
            }
        );
        if verdict == "inconclusive" {
            let before = get(&mut mcp);
            // Keep the execution marker outside the verification workspace.
            let marker = root.join(format!("continuation-{case}"));
            let command = format!("printf check >> ../continuation-{case}");
            let check = json!({"cwd":workspace,"command":command});
            let rejected = mcp.call(
                "orch_dispatch",
                json!({
                    "action":"wait_set","call_id":format!("fixed-continuation-{case}"),
                    "work_id":id,"all_of":["W1"],"then_verify_shell":check,
                    "checkpoint_md":"must not replace checkpoint"
                }),
            );
            assert_eq!(rejected["error"], "steps_pending", "{rejected}");
            assert_eq!(get(&mut mcp), before);
            assert!(!marker.exists());

            // Simulate a persisted pre-upgrade Wait-Set on this disposable
            // Work. For the reserved case the real shell owner has already
            // accepted the check; settlement must not turn its PASS into a
            // successful Work. The unreserved case must not launch at all.
            let wait_id = "wait_legacy_fixed_continuation";
            let reserved = case == "inconclusive-reserved";
            if reserved {
                let v = mcp.call(
                    "orch_dispatch",
                    json!({
                        "action":"register_verifier","call_id":"legacy-reserved-check",
                        "work_id":id,"backend":"shell","slug":wait_id,
                        "cwd":workspace,"isolation":"readonly","command":command
                    }),
                );
                assert_eq!(v["state"], "ok", "{v}");
                assert_eq!(v["participant"]["participant_id"], "V3");
                let owner = state.join("jobs").join(id).join("shell/V3.meta.json");
                let meta = wait_for(|| json_file(&owner));
                assert!(meta["pid"].as_u64().is_some_and(|pid| pid > 0));
                assert!(meta["start_ticks"].as_u64().is_some_and(|ticks| ticks > 0));
            }
            use std::os::fd::AsRawFd;
            use std::os::unix::fs::OpenOptionsExt;
            let dir = state.join("jobs").join(id);
            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join(".lock"))
                .unwrap();
            assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
            let path = dir.join("work.json");
            let mut persisted = json_file(&path).unwrap();
            if reserved {
                assert_eq!(persisted["participants"][3]["participant_id"], "V3");
                assert_eq!(persisted["participants"][3]["state"], "running");
            }
            persisted["state"] = json!("waiting");
            persisted["wait_set"] = json!({
                "wait_id":wait_id,"wake_target":"front","all_of":["W1"],
                "any_of":[],"on_user_event":false,"deadline_unix":null,
                "armed":true,"created_at_unix":persisted["created_at_unix"],
                "then_verify_shell":check,
                "continuation_id":if reserved {json!("V3")} else {Value::Null}
            });
            let temp = dir.join(".legacy-wait-fixture.tmp");
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&temp)
                .unwrap();
            file.write_all(&serde_json::to_vec(&persisted).unwrap())
                .unwrap();
            file.sync_all().unwrap();
            drop(file);
            fs::rename(&temp, &path).unwrap();
            fs::File::open(&dir).unwrap().sync_all().unwrap();
            assert_eq!(json_file(&path).unwrap(), persisted);
            drop(lock);
            let final_work = wait_for(|| {
                tick();
                let work = get(&mut mcp);
                (work["wait_set"]["armed"] == false).then_some(work)
            });
            assert_eq!(final_work["state"], "failed");
            assert_eq!(final_work["participants"][1]["state"], "failed");
            assert_eq!(
                final_work["participants"][2]["verification"]["verdict"],
                "pass"
            );
            assert_eq!(
                final_work["participants"].as_array().unwrap().len(),
                if reserved { 4 } else { 3 }
            );
            if reserved {
                assert_eq!(
                    final_work["participants"][3]["verification"]["verdict"],
                    "pass"
                );
            }
            tick();
            assert_eq!(get(&mut mcp)["state"], "failed");
            if reserved {
                assert_eq!(fs::read_to_string(&marker).unwrap(), "check");
            } else {
                assert!(!marker.exists());
            }
            let inbox = mcp.call(
                "orch_works",
                json!({"action":"inbox","work_id":id,"limit":100}),
            );
            let finished: Vec<_> = inbox["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["kind"] == "continuation.finished")
                .collect();
            assert_eq!(finished.len(), 1);
            assert_eq!(finished[0]["data"]["state"], "failed");
        }
    }
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn unavailable_workspace_subject_disposes_once_and_never_passes() {
    let root = tmp_dir("termux-orch-unavailable-evidence");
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
            .success());
    };
    git(&["init", "-q"]);
    fs::write(repo.join("tracked"), "base").unwrap();
    git(&["add", "tracked"]);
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
            .env("ORCH_NOTIFY_CMD", "/bin/true")
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1");
        cmd
    };
    let tick = || assert!(command().arg("tick").output().unwrap().status.success());
    let mut mcp = Mcp::start(&mut command());
    let created = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"unavailable-create","title":"Unavailable evidence",
        "goal":"Original subject","verification_policy":"automated","delivery_mode":"notify_only"}),
    );
    assert_eq!(created["state"], "ok", "{created}");
    let id = created["work_id"].as_str().unwrap();
    let get = |mcp: &mut Mcp| {
        mcp.call("orch_works", json!({"action":"read","work_id":id}))["work"].clone()
    };
    let worker = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"unavailable-worker","work_id":id,
        "backend":"shell","cwd":repo,"command":"true","isolation":"shared_serial"}),
    );
    assert_eq!(worker["state"], "ok", "{worker}");
    wait_for(|| {
        tick();
        (get(&mut mcp)["participants"][0]["state"] == "completed").then_some(())
    });
    let oversized = repo.join("oversized");
    fs::File::create(&oversized)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    let register = |mcp: &mut Mcp, round: usize| {
        let registered = mcp.call("orch_dispatch", json!({"action":"register_verifier","call_id":format!("unavailable-v-{round}"),"work_id":id,
            "backend":"shell","cwd":repo,"command":"true","isolation":"readonly","slug":"audit"}));
        assert_eq!(registered["state"], "ok", "{registered}");
        get(mcp)["participants"][round]["verification"]["subject"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let resume = |mcp: &mut Mcp| {
        let r = mcp.call(
            "orch_call",
            json!({"action":"budget_extend","arguments":{"work_id":id}}),
        );
        assert_eq!(r["work_state"], "running", "{r}");
    };
    let complete = |mcp: &mut Mcp, round: usize| {
        mcp.call(
            "orch_report",
            json!({"action":"complete","call_id":format!("unavailable-complete-{round}"),
        "work_id":id,"summary":"Check evidence","flush_now":false}),
        )
    };
    let initial_subject = register(&mut mcp, 1);
    assert!(initial_subject.starts_with("unavailable:"));
    let failed = wait_for(|| {
        tick();
        let w = get(&mut mcp);
        (w["state"] == "waiting_user").then_some(w)
    });
    let first = &failed["participants"][1]["verification"];
    assert_eq!(first["verdict"], "inconclusive");
    assert_eq!(first["settled_subject"], initial_subject);
    assert_eq!(
        failed["verification_dispositions"],
        json!([first["challenge"]])
    );
    assert_eq!(complete(&mut mcp, 1)["error"], "verification_required");
    resume(&mut mcp);
    for _ in 0..3 {
        tick();
    }
    assert_eq!(get(&mut mcp)["state"], "running");
    assert_eq!(
        get(&mut mcp)["verification_dispositions"],
        failed["verification_dispositions"]
    );
    assert_eq!(register(&mut mcp, 2), initial_subject);
    let pause = mcp.call("orch_report", json!({"action":"need_user","call_id":"unavailable-pause","work_id":id,"summary":"Pause before disposition","flush_now":false}));
    assert_eq!(pause["work_state"], "waiting_user", "{pause}");
    let paused = wait_for(|| {
        tick();
        let w = get(&mut mcp);
        (w["participants"][2]["state"] == "completed").then_some(w)
    });
    assert_eq!(
        paused["participants"][2]["verification"]["verdict"],
        "inconclusive"
    );
    assert_eq!(
        paused["verification_dispositions"],
        failed["verification_dispositions"]
    );
    let updated = mcp.call("orch_work", json!({"action":"update_scope","call_id":"unavailable-scope","work_id":id,"goal":"Changed subject"}));
    assert_eq!(updated["state"], "ok", "{updated}");
    resume(&mut mcp);
    tick();
    assert_eq!(get(&mut mcp)["state"], "running");
    assert_eq!(
        get(&mut mcp)["verification_dispositions"],
        failed["verification_dispositions"]
    );
    let changed_subject = register(&mut mcp, 3);
    assert!(changed_subject.starts_with("unavailable:"));
    assert_ne!(changed_subject, initial_subject);
    let third = wait_for(|| {
        tick();
        let w = get(&mut mcp);
        (w["state"] == "waiting_user").then_some(w)
    });
    assert_eq!(
        third["participants"][3]["verification"]["settled_subject"],
        changed_subject
    );
    assert_eq!(
        third["verification_dispositions"].as_array().unwrap().len(),
        2
    );
    assert_eq!(complete(&mut mcp, 3)["error"], "verification_required");
    // Even a persisted PASS carrying the matching unavailable subject cannot
    // authorize completion. Modify only this isolated fixture, with no relay
    // running, then restore the actual negative receipt before recovery.
    let record_path = state.join("jobs").join(id).join("work.json");
    let actual_record = fs::read(&record_path).unwrap();
    let mut invalid_record: serde_json::Value = serde_json::from_slice(&actual_record).unwrap();
    invalid_record["participants"][3]["verification"]["verdict"] = json!("pass");
    fs::write(&record_path, serde_json::to_vec(&invalid_record).unwrap()).unwrap();
    let blocked = complete(&mut mcp, 33);
    fs::write(&record_path, actual_record).unwrap();
    assert_eq!(blocked["error"], "verification_required");
    fs::remove_file(oversized).unwrap();
    resume(&mut mcp);
    tick();
    assert_eq!(get(&mut mcp)["state"], "running");
    assert_eq!(
        get(&mut mcp)["verification_dispositions"],
        third["verification_dispositions"]
    );
    assert_eq!(complete(&mut mcp, 4)["error"], "verification_required");
    assert!(!register(&mut mcp, 4).starts_with("unavailable:"));
    let passed = wait_for(|| {
        tick();
        let w = get(&mut mcp);
        (w["participants"][4]["state"] == "completed").then_some(w)
    });
    assert_eq!(passed["participants"][4]["verification"]["verdict"], "pass");
    assert_eq!(complete(&mut mcp, 5)["work_state"], "completed");
    let inbox = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":id,"limit":100}),
    );
    assert_eq!(
        inbox["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "plan.finished")
            .count(),
        2
    );
    drop(mcp);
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
fn prepared_worktree_deadline_blocks_effect_and_resumes_fixed_original() {
    use std::os::unix::fs::PermissionsExt;
    let root = tmp_dir("termux-orch-prepared-budget");
    let state = root.join("state");
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output);
    };
    git(&["init", "-q"]);
    fs::write(repo.join("owned"), "base").unwrap();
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
    let hooks = root.join("hooks");
    fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("post-checkout");
    fs::write(&hook, "#!/bin/sh\nsleep 5\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
    git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_CODEX_SOCKET", root.join("unused.sock"))
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "/bin/true");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    for fixed in [false, true] {
        let mut args = json!({"action":"create","call_id":format!("prepared-{fixed}"),
            "tier":"direct","title":"Prepared deadline","goal":"Do not start past wall deadline",
            "delivery_mode":"notify_only","max_wall_secs":60});
        if fixed {
            args["steps"] = json!([{"step_id":"prepared","cwd":repo,"isolation":"worktree",
                "write_paths":["owned"],"command":"printf executed > owned"}]);
        }
        let created = mcp.call("orch_work", args);
        assert_eq!(created["state"], "ok", "{created}");
        let wid = created["work_id"].as_str().unwrap();
        let path = state.join("jobs").join(wid).join("work.json");
        let mut fixture: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        fixture["created_at_unix"] = json!(now - 57);
        fs::write(&path, serde_json::to_vec(&fixture).unwrap()).unwrap();
        if fixed {
            assert!(command().arg("tick").output().unwrap().status.success());
        } else {
            let rejected=mcp.call("orch_dispatch",json!({"action":"register_worker",
                "call_id":"prepared-explicit-launch","work_id":wid,"backend":"shell",
                "cwd":repo,"isolation":"worktree","write_paths":["owned"],"command":"printf executed > owned"}));
            assert_eq!(rejected["error"], "budget_exhausted", "{rejected}");
        }
        let work = mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
        assert_eq!(work["state"], "waiting_user", "{work}");
        let participants = work["participants"].as_array().unwrap();
        assert_eq!(participants.len(), 1);
        let p = &participants[0];
        assert_eq!(p["state"], if fixed { "starting" } else { "failed" });
        let tree = PathBuf::from(p["worktree"]["path"].as_str().unwrap());
        assert_eq!(fs::read_to_string(tree.join("owned")).unwrap(), "base");
        assert!(!state
            .join("jobs")
            .join(wid)
            .join("shell/W1.meta.json")
            .exists());
        if fixed {
            let extended = mcp.call(
                "orch_call",
                json!({"action":"budget_extend",
                "arguments":{"work_id":wid,"add_wall_secs":60}}),
            );
            assert_eq!(extended["state"], "ok", "{extended}");
            let done = wait_for(|| {
                assert!(command().arg("tick").output().unwrap().status.success());
                let w =
                    mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone();
                (w["participants"][0]["state"] == "completed").then_some(w)
            });
            assert_eq!(done["participants"].as_array().unwrap().len(), 1);
            assert_eq!(
                done["participants"][0]["participant_id"],
                p["participant_id"]
            );
            assert_eq!(
                done["participants"][0]["worktree"]["path"],
                p["worktree"]["path"]
            );
            assert_eq!(fs::read_to_string(tree.join("owned")).unwrap(), "executed");
        }
    }
    assert_eq!(fs::read_to_string(repo.join("owned")).unwrap(), "base");
    drop(mcp);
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
    mock_codex_rpc(stream, "/fixture/codex-home", |request| {
        let id = &request["id"];
        match request["method"].as_str().unwrap() {
            "account/read" => {
                assert_eq!(request["params"]["refreshToken"], false);
                json!({"id":id,"result":{"requiresOpenaiAuth":true,"account":{"type":"chatgpt","email":null,"planType":"plus"},"userId":"fixture-user"}})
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
    reported_home: &str,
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
            "initialize" => {
                json!({"id":id,"result":{"userAgent":"fixture","codexHome":reported_home}})
            }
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
fn codex_bound_route_survives_environment_changes_and_refuses_wrong_identity() {
    use std::os::unix::{fs::symlink, net::UnixListener};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    };
    let root = tmp_dir("cr").canonicalize().unwrap();
    let state = root.join("state");
    let a = root.join("a");
    let b = root.join("b");
    let sock_a = root.join("a.sock");
    let sock_b = root.join("b.sock");
    let entry = |home: &std::path::Path| home.join("app-server-control/app-server-control.sock");
    for (home, socket) in [(&a, &sock_a), (&b, &sock_b)] {
        fs::create_dir_all(entry(home).parent().unwrap()).unwrap();
        symlink(socket, entry(home)).unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let spawn = |home: &std::path::Path, socket: &std::path::Path| {
        let listener = UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let home = home.to_str().unwrap().to_owned();
        let identity = Arc::new(Mutex::new(json!({"requiresOpenaiAuth":true,
            "account":{"type":"chatgpt","email":null,"planType":"plus"},"userId":"fixture-user"})));
        let auth = identity.clone();
        let accounts = Arc::new(AtomicUsize::new(0));
        let reads = Arc::new(AtomicUsize::new(0));
        let writes = Arc::new(AtomicUsize::new(0));
        let (acc, rd, wr, done) = (
            accounts.clone(),
            reads.clone(),
            writes.clone(),
            stop.clone(),
        );
        let daemon = std::thread::spawn(move || {
            let mut name = "original".to_owned();
            while !done.load(Ordering::Acquire) {
                let (stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                let mut checked = false;
                mock_codex_rpc(stream, &home, |request| {
                    let result = match request["method"].as_str().unwrap() {
                        "account/read" => {
                            assert_eq!(request["params"]["refreshToken"], false);
                            checked = true;
                            acc.fetch_add(1, Ordering::AcqRel);
                            auth.lock().unwrap().clone()
                        }
                        "thread/read" => {
                            assert!(checked);
                            rd.fetch_add(1, Ordering::AcqRel);
                            json!({"thread":{"id":request["params"]["threadId"],
                                "name":name,"status":{"type":"idle"},"turns":[]}})
                        }
                        "thread/name/set" => {
                            assert!(checked);
                            wr.fetch_add(1, Ordering::AcqRel);
                            name = request["params"]["name"].as_str().unwrap().to_owned();
                            json!({})
                        }
                        method => panic!("unexpected method {method}"),
                    };
                    json!({"id":request["id"],"result":result})
                });
            }
        });
        (daemon, identity, accounts, reads, writes)
    };
    let (daemon_a, auth_a, accounts_a, reads_a, writes_a) = spawn(&a, &sock_a);
    let (daemon_b, _, accounts_b, reads_b, writes_b) = spawn(&b, &sock_b);
    let command = |home: &std::path::Path| {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CODEX_HOME", home)
            .env("TMPDIR", &root)
            .env_remove("ORCH_CODEX_SOCKET")
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "true")
            .env("ORCH_MCP_SHORT_WAIT_MS", "0");
        cmd
    };
    let mut mcp = Mcp::start(&mut command(&a));
    let work = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"route-work",
        "tier":"orchestrated","title":"Route","goal":"Preserve bound owner",
        "lead_kind":"codex","lead_ref_id":"shared-uuid","delivery_mode":"notify_only"}),
    );
    assert_eq!(work["state"], "ok", "{work}");
    let wid = work["work_id"].as_str().unwrap();
    let observed = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    let binding = &observed["work"]["lead"]["codex_binding"];
    assert_eq!(
        binding["route"],
        json!({"kind":"home","home":a,"tmpdir":root}),
        "{binding}"
    );
    assert_eq!(binding["reported_home"], json!(a));
    assert_eq!(binding["auth"]["user_id"], "fixture-user");
    drop(mcp);
    let mut mcp = Mcp::start(&mut command(&b));
    let rename = |mcp: &mut Mcp, id: &str, title: &str| {
        mcp.call(
            "orch_call",
            json!({
        "action":"rename_session","arguments":{"call_id":id,"backend":"codex",
        "ref_id":"shared-uuid","title":title}}),
        )
    };
    let renamed = rename(&mut mcp, "route-rename", "original-owner");
    assert_eq!(renamed["state"], "ok", "{renamed}");
    assert_eq!(writes_a.load(Ordering::Acquire), 1);
    assert_eq!(accounts_b.load(Ordering::Acquire), 0);
    let reads = reads_a.load(Ordering::Acquire);
    auth_a.lock().unwrap()["userId"] = json!("other-user");
    let wrong_user = rename(&mut mcp, "route-wrong-user", "wrong-user");
    assert_eq!(wrong_user["error"], "rename_failed", "{wrong_user}");
    assert!(
        wrong_user
            .to_string()
            .contains("codex_bound_identity_mismatch"),
        "{wrong_user}"
    );
    auth_a.lock().unwrap()["userId"] = Value::Null;
    let missing_user = rename(&mut mcp, "route-missing-user", "missing-user");
    assert!(
        missing_user
            .to_string()
            .contains("codex_chatgpt_user_identity_unavailable"),
        "{missing_user}"
    );
    assert_eq!(reads_a.load(Ordering::Acquire), reads);
    assert_eq!(writes_a.load(Ordering::Acquire), 1);
    auth_a.lock().unwrap()["userId"] = json!("fixture-user");
    // Both daemons deliberately recognize the same thread ID and user. A
    // socket alias substitution must still fail before touching that thread.
    fs::remove_file(entry(&a)).unwrap();
    symlink(&sock_b, entry(&a)).unwrap();
    let wrong_home = rename(&mut mcp, "route-wrong-home", "wrong-home");
    assert!(
        wrong_home
            .to_string()
            .contains("codex_reported_home_mismatch"),
        "{wrong_home}"
    );
    assert_eq!(accounts_b.load(Ordering::Acquire), 0);
    assert_eq!(reads_b.load(Ordering::Acquire), 0);
    assert_eq!(writes_b.load(Ordering::Acquire), 0);
    fs::remove_file(entry(&a)).unwrap();
    symlink(&sock_a, entry(&a)).unwrap();
    let restored = rename(&mut mcp, "route-restored", "restored-owner");
    assert_eq!(restored["state"], "ok", "{restored}");
    assert_eq!(writes_a.load(Ordering::Acquire), 2);
    // A profile argument must not be silently ignored by a socket override.
    drop(mcp);
    let mut socket_cmd = command(&b);
    socket_cmd.env("ORCH_CODEX_SOCKET", &sock_b);
    let mut mcp = Mcp::start(&mut socket_cmd);
    let conflict = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"route-conflict",
        "tier":"orchestrated","title":"Conflict","goal":"Do not choose implicitly",
        "lead_kind":"codex","lead_profile":"other-profile"}),
    );
    assert_eq!(conflict["error"], "codex_preflight_failed", "{conflict}");
    assert!(
        conflict
            .to_string()
            .contains("codex_profile_socket_conflict"),
        "{conflict}"
    );
    assert_eq!(accounts_b.load(Ordering::Acquire), 0);
    // Unknown historical routes are not re-admitted using today's default.
    drop(mcp);
    let record = state.join("jobs").join(wid).join("work.json");
    let mut legacy = json_file(&record).unwrap();
    fn strip_route(value: &mut Value) {
        match value {
            Value::Object(obj) => {
                obj.remove("codex_binding");
                for v in obj.values_mut() {
                    strip_route(v);
                }
            }
            Value::Array(arr) => {
                for v in arr {
                    strip_route(v);
                }
            }
            _ => (),
        }
    }
    strip_route(&mut legacy);
    fs::write(&record, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let mut mcp = Mcp::start(&mut command(&b));
    let prior = accounts_a.load(Ordering::Acquire);
    let unknown = rename(&mut mcp, "route-unknown", "unknown-route");
    assert!(
        unknown
            .to_string()
            .contains("codex_original_route_unconfirmed"),
        "{unknown}"
    );
    assert_eq!(accounts_a.load(Ordering::Acquire), prior);
    assert_eq!(accounts_b.load(Ordering::Acquire), 0);
    drop(mcp);
    stop.store(true, Ordering::Release);
    daemon_a.join().unwrap();
    daemon_b.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn codex_rejected_wake_keeps_notification_only_after_identity_restoration() {
    exercise_codex_authority_recovery("wake");
}

#[test]
fn codex_logged_out_replay_pauses_with_original_cursor_and_intent() {
    exercise_codex_authority_recovery("replay");
}

#[test]
fn codex_uncertain_dispatch_never_substitutes_marker_for_assigned_identity() {
    exercise_codex_authority_recovery("dispatch");
}

#[test]
fn codex_custom_provider_preserves_null_owner_through_dispatch_restart_and_replay() {
    exercise_codex_authority_recovery("null-owner");
}

#[test]
fn codex_core_auth_rpc_error_preserves_original_without_replay() {
    exercise_codex_authority_recovery("null-rpc-auth-error");
}

#[test]
fn codex_cancellation_preserves_original_turn_when_authentication_is_lost() {
    exercise_codex_authority_recovery("cancel");
}

#[test]
fn codex_replay_repeated_authority_pause_preserves_original_prefix() {
    exercise_codex_authority_recovery("replay-repeat");
}

#[test]
fn codex_replay_late_logout_preserves_original_prefix() {
    exercise_codex_authority_recovery("replay-race");
}

#[test]
fn codex_wake_late_transport_rejection_retries_original_prefix() {
    exercise_codex_authority_recovery("wake-race");
}

#[test]
fn codex_replay_late_transport_rejection_retries_original_prefix() {
    exercise_codex_authority_recovery("replay-retry");
}

#[test]
fn codex_bootstrap_late_transport_rejection_retains_original_handoff() {
    exercise_codex_authority_recovery("bootstrap-race");
}

#[test]
fn codex_bootstrap_late_logout_retains_original_lead() {
    exercise_codex_authority_recovery("bootstrap-logout");
}

#[test]
fn codex_wake_late_logout_notifies_without_advancing_cursor() {
    exercise_codex_authority_recovery("wake-logout");
}

#[test]
fn manual_codex_title_supersedes_pending_registration_even_with_lost_reply() {
    exercise_codex_authority_recovery("manual-title");
}

#[test]
fn codex_worker_terminal_output_unavailable_recovers_exact_original() {
    exercise_codex_authority_recovery("output");
}

#[test]
fn codex_lead_terminal_output_unavailable_never_completes_or_interrupts() {
    exercise_codex_authority_recovery("lead-output");
    exercise_codex_authority_recovery("lead-cancel-output");
}

#[test]
fn codex_conflicting_bound_selection_never_starts_managed_turn() {
    exercise_codex_authority_recovery("selection");
}

#[test]
fn codex_malformed_output_does_not_block_exact_cancellation() {
    exercise_codex_authority_recovery("cancel-output");
}

#[test]
fn codex_completed_worker_cancels_after_prior_notice_logout_and_restart() {
    exercise_codex_authority_recovery("cancel-output-logout");
}

#[test]
fn codex_completed_worker_cancels_when_original_daemon_is_unreachable() {
    exercise_codex_authority_recovery("cancel-output-offline");
}

#[test]
fn codex_attached_latest_completion_is_not_a_managed_fact() {
    exercise_codex_authority_recovery("attached-output");
}

#[test]
fn codex_completed_verifier_cancels_after_logout_without_verdict() {
    exercise_codex_authority_recovery("verifier-cancel-output");
}

#[test]
fn codex_original_completion_fences_invalid_and_legacy_snapshots() {
    exercise_codex_authority_recovery("invalid-completion");
}

#[test]
fn codex_completion_write_failure_cannot_authorize_cancellation() {
    exercise_codex_authority_recovery("completion-write-fault");
}

fn exercise_codex_authority_recovery(mode: &str) {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    let root = tmp_dir("ca");
    let state = root.join("state");
    let socket = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    let auth = Arc::new(AtomicUsize::new(0)); // original observation, different user, logged out
    let null_owner = matches!(mode, "null-owner" | "null-rpc-auth-error");
    let auth_rpc_error = mode == "null-rpc-auth-error";
    let late_auth = Arc::new(AtomicUsize::new(0)); // change identity after successful readiness read
    let late = late_auth.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let show_original = Arc::new(AtomicBool::new(true));
    let repaired = Arc::new(AtomicBool::new(false));
    let repaired_in_daemon = repaired.clone();
    let participant_output = matches!(
        mode,
        "output"
            | "cancel-output"
            | "cancel-output-logout"
            | "cancel-output-offline"
            | "verifier-cancel-output"
            | "invalid-completion"
            | "completion-write-fault"
    );
    let malformed_output =
        participant_output || matches!(mode, "lead-output" | "lead-cancel-output");
    let observed_status = Arc::new(AtomicUsize::new(0));
    let status_in_daemon = observed_status.clone();
    let fault_completion = Arc::new(AtomicBool::new(false));
    let fault_in_daemon = fault_completion.clone();
    let auth_reads = Arc::new(AtomicUsize::new(0));
    let auth_reads_in_daemon = auth_reads.clone();
    let conflicting_selection = mode == "selection";
    let starts = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(AtomicUsize::new(0));
    let reads = Arc::new(AtomicUsize::new(0));
    let (a, done, show, st, tu, rd) = (
        auth.clone(),
        stop.clone(),
        show_original.clone(),
        starts.clone(),
        turns.clone(),
        reads.clone(),
    );
    let title_writes = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let writes = title_writes.clone();
    let lose_manual_title = mode == "manual-title";
    let lose_reply = mode == "dispatch" || auth_rpc_error;
    let fixture_state = state.clone();
    let mode_trace = mode == "replay";
    let daemon = std::thread::spawn(move || {
        let mut original = None;
        let mut original_thread: Option<String> = None;
        let mut name = "fixture-title".to_owned();
        while !done.load(Ordering::Acquire) {
            let stream = match listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            let mut checked = false;
            mock_codex_rpc(stream, "/fixture/codex-home", |request| {
                let id = &request["id"];
                let params = &request["params"];
                let result = match request["method"].as_str().unwrap() {
                    "account/read" => {
                        assert_eq!(params["refreshToken"], false);
                        let identity = a.load(Ordering::Acquire);
                        auth_reads_in_daemon.fetch_add(1, Ordering::AcqRel);
                        if mode_trace {
                            eprintln!("replay fixture account/read identity={identity}");
                        }
                        checked = identity == 0;
                        if identity == 3 {
                            return json!({"id":id,"error":{"code":-32000,"message":"fixture account RPC unavailable"}});
                        }
                        json!({"requiresOpenaiAuth":true,
                            "account":if identity==2 || (identity==0 && null_owner){Value::Null}else{json!({"type":"chatgpt","email":null,"planType":"plus"})},
                            "userId":match identity{0 if !null_owner=>json!("fixture-user"),1=>json!("other-user"),_=>Value::Null}})
                    }
                    "thread/read" => {
                        assert!(checked, "no thread read under a different identity");
                        rd.fetch_add(1, Ordering::AcqRel);
                        let mut history = vec![];
                        if original_thread.as_deref() == params["threadId"].as_str()
                            && original.is_some()
                            && !lose_reply
                            && params["includeTurns"] == true
                        {
                            let jobs = fs::read_dir(fixture_state.join("jobs")).unwrap();
                            let mut exact = false;
                            for job in jobs {
                                let path = job.unwrap().path().join("work.json");
                                if let Some(saved) = json_file(&path) {
                                    exact |= saved["lead_round"]["ref_id"] == params["threadId"]
                                        && saved["lead_round"]["turn_id"] == "exact-original-turn";
                                    exact |= saved["participants"].as_array().is_some_and(|ps| {
                                        ps.iter().any(|p| {
                                            p["ref_id"] == params["threadId"]
                                                && p["turn_id"] == "exact-original-turn"
                                        })
                                    });
                                }
                            }
                            assert!(
                                exact,
                                "assigned turn must be durable before original observation"
                            );
                        }
                        if params["threadId"] == "uncertain-thread" {
                            if show.load(Ordering::Acquire) {
                                history.extend(original.clone());
                            }
                            history.push(json!({"id":"unrelated-turn","status":"completed","items":[{"type":"agentMessage","text":"unrelated result"}]}));
                        }
                        if params["threadId"] == "lead-thread" && params["includeTurns"] == true {
                            let next = late.swap(0, Ordering::AcqRel);
                            if next != 0 {
                                a.store(next, Ordering::Release);
                            }
                            history.extend(original.clone());
                        }
                        if malformed_output && !repaired_in_daemon.load(Ordering::Acquire) {
                            for turn in &mut history {
                                if turn["id"] == "exact-original-turn" {
                                    turn["items"]
                                        .as_array_mut()
                                        .unwrap()
                                        .push(json!({"type":"agentMessage","id":"missing-text"}));
                                }
                            }
                        }
                        for turn in &mut history {
                            if turn["id"] == "exact-original-turn" {
                                match status_in_daemon.load(Ordering::Acquire) {
                                    1 => turn["status"] = json!("inProgress"),
                                    2 => turn["status"] = json!("failed"),
                                    _ => (),
                                }
                            }
                        }
                        // Actual Work publication failure after the exact owner
                        // observation, before the relay can publish the fact.
                        if params["includeTurns"] == true
                            && params["threadId"] == "uncertain-thread"
                            && fault_in_daemon.swap(false, Ordering::AcqRel)
                        {
                            let job = fs::read_dir(fixture_state.join("jobs"))
                                .unwrap()
                                .next()
                                .unwrap()
                                .unwrap();
                            let work = job.path().join("work.json");
                            fs::rename(&work, work.with_extension("saved")).unwrap();
                            fs::create_dir(&work).unwrap();
                        }
                        json!({"thread":{"id":params["threadId"],"name":name,"status":{"type":"idle"},"turns":history}})
                    }
                    "thread/name/set" => {
                        assert!(checked);
                        name = params["name"].as_str().unwrap().to_owned();
                        writes.lock().unwrap().push(name.clone());
                        if lose_manual_title && name == "Explicit user title" {
                            return json!({"id":id,"error":{"code":-32000,"message":"fixture lost manual title reply"}});
                        }
                        json!({})
                    }
                    "thread/start" => {
                        assert!(checked);
                        st.fetch_add(1, Ordering::AcqRel);
                        if conflicting_selection {
                            json!({"thread":{"id":"uncertain-thread","modelProvider":"other-provider"},"model":"fixture-model","modelProvider":"fixture-provider","reasoningEffort":"fixture-effort"})
                        } else {
                            json!({"thread":{"id":"uncertain-thread"},"model":"fixture-model","modelProvider":"fixture-provider","reasoningEffort":"fixture-effort"})
                        }
                    }
                    "model/list" => {
                        assert!(checked);
                        assert_eq!(params["modelProvider"], "fixture-provider");
                        json!({"data":[{"model":"fixture-model","supportedReasoningEfforts":[{"reasoningEffort":"fixture-effort"}]}],"nextCursor":null})
                    }
                    "thread/resume" => {
                        assert!(checked);
                        assert_eq!(params["threadId"], "lead-thread");
                        json!({"thread":{"id":"lead-thread"}})
                    }
                    "turn/start" => {
                        assert!(checked);
                        tu.fetch_add(1, Ordering::AcqRel);
                        let mut exact = false;
                        for job in fs::read_dir(fixture_state.join("jobs")).unwrap() {
                            let path = job.unwrap().path().join("work.json");
                            if let Some(saved) = json_file(&path) {
                                exact |= saved["lead_round"]["ref_id"] == params["threadId"]
                                    && saved["lead_round"]["turn_id"].is_null()
                                    && saved["lead_round"]["accepted"] == false;
                                exact |= saved["participants"].as_array().is_some_and(|ps| {
                                    ps.iter().any(|p| {
                                        p["state"] == "dispatching"
                                            && p["ref_id"] == params["threadId"]
                                            && p["turn_id"].is_null()
                                    })
                                });
                            }
                        }
                        assert!(exact, "assigned thread must be durable before turn/start");
                        assert!(matches!(
                            params["threadId"].as_str(),
                            Some("uncertain-thread" | "lead-thread")
                        ));
                        original_thread = params["threadId"].as_str().map(ToOwned::to_owned);
                        original = Some(
                            json!({"id":"exact-original-turn","status":"completed","items":[
                            {"type":"userMessage","content":params["input"]},
                            {"type":"agentMessage","text":"original result"}]}),
                        );
                        // The owner accepted the turn, but its reply cannot prove it.
                        if lose_reply {
                            return json!({"id":id,"error":{"code":-32000,"message":if auth_rpc_error {
                                "codex_authentication_required"
                            } else {"fixture lost original turn reply"}}});
                        }
                        json!({"turn":original})
                    }
                    method => panic!("unexpected owner effect {method}"),
                };
                json!({"id":id,"result":result})
            });
        }
    });
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("ORCH_CODEX_SOCKET", &socket)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_NOTIFY_CMD", "true")
            .env("ORCH_MCP_SHORT_WAIT_MS", "0");
        cmd
    };
    let tick = |notifier: &str| {
        let out = command()
            .env("ORCH_NOTIFY_CMD", notifier)
            .arg("tick")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if mode == "replay" {
            eprintln!(
                "replay tick stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let wait_until_due = |deadline: u64| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::thread::sleep(std::time::Duration::from_secs(
            deadline.saturating_sub(now) + 1,
        ));
    };
    let mut mcp = Mcp::start(&mut command());
    let args = if matches!(mode, "lead-output" | "lead-cancel-output") {
        json!({"action":"create","call_id":"create","tier":"orchestrated","title":"Authority","goal":"Recover one original effect","lead_kind":"codex","lead_cwd":root,"delivery_mode":"notify_only"})
    } else if participant_output
        || matches!(
            mode,
            "dispatch"
                | "null-owner"
                | "null-rpc-auth-error"
                | "cancel"
                | "selection"
                | "attached-output"
        )
    {
        json!({"action":"create","call_id":"create","tier":"direct","title":"Authority","goal":"Recover one original effect","delivery_mode":"notify_only"})
    } else {
        json!({"action":"create","call_id":"create","tier":"orchestrated","title":"Authority","goal":"Recover one original effect","lead_kind":"codex","lead_ref_id":"lead-thread","delivery_mode":"notify_only"})
    };
    let created = mcp.call("orch_work", args);
    assert_eq!(created["state"], "ok", "{created}");
    let wid = created["work_id"].as_str().unwrap();
    let file = state.join("jobs").join(wid).join("work.json");
    let read = |mcp: &mut Mcp| {
        mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone()
    };
    match mode {
        "null-owner" => {
            let request = json!({"action":"register_worker","call_id":"null-worker","work_id":wid,
                "backend":"codex","prompt":"Original custom-provider effect","cwd":root,"read_only":true,
                "model":"fixture-model","model_provider":"fixture-provider","reasoning_effort":"fixture-effort"});
            let launched = mcp.call("orch_dispatch", request.clone());
            assert_eq!(launched["state"], "ok", "{launched}");
            let original = launched["participant"].clone();
            assert_eq!(original["ref_id"], "uncertain-thread");
            assert_eq!(original["turn_id"], "exact-original-turn");
            let binding = &original["codex_binding"];
            assert_eq!(binding["auth"]["requires_openai_auth"], true);
            assert!(
                binding["auth"]["account_type"].is_null() && binding["auth"]["user_id"].is_null()
            );
            assert_eq!(starts.load(Ordering::Acquire), 1);
            assert_eq!(turns.load(Ordering::Acquire), 1);
            drop(mcp);
            mcp = Mcp::start(&mut command());
            let replay = mcp.call("orch_dispatch", request);
            assert_eq!(replay["replayed_from_receipt"], true, "{replay}");
            for field in [
                "participant_id",
                "dispatch_id",
                "ref_id",
                "turn_id",
                "codex_binding",
            ] {
                assert_eq!(replay["participant"][field], original[field]);
            }
            tick("true");
            let observed = read(&mut mcp);
            let completed = &observed["participants"][0];
            assert_eq!(completed["state"], "completed", "{observed}");
            assert_eq!(completed["result_summary"], "original result");
            for field in ["dispatch_id", "ref_id", "turn_id", "codex_binding"] {
                assert_eq!(completed[field], original[field]);
                assert_eq!(
                    completed["original_codex_completion"][field],
                    original[field]
                );
            }
            assert_eq!(starts.load(Ordering::Acquire), 1);
            assert_eq!(turns.load(Ordering::Acquire), 1);
        }
        "attached-output" => {
            let attached = mcp.call("orch_dispatch", json!({"action":"register_worker","call_id":"attach","work_id":wid,"backend":"codex","ref_id":"uncertain-thread","read_only":true}));
            assert_eq!(attached["state"], "ok", "{attached}");
            tick("true");
            let settled = read(&mut mcp);
            let p = &settled["participants"][0];
            assert_eq!(p["state"], "completed", "{settled}");
            assert_eq!(p["result_summary"], "unrelated result");
            assert!(p["dispatch_id"].is_null());
            assert!(p["original_codex_completion"].is_null());
        }
        _ if participant_output => {
            let verifier = mode == "verifier-cancel-output";
            let review = root.join("review-subject");
            fs::create_dir(&review).unwrap();
            fs::write(review.join("subject.txt"), "review fixture").unwrap();
            let request = json!({"action":if verifier {"register_verifier"} else {"register_worker"},"call_id":"output-worker","work_id":wid,"backend":"codex","prompt":"Original effect","cwd":review,"read_only":true});
            let launched = mcp.call("orch_dispatch", request.clone());
            assert_eq!(launched["state"], "ok", "{launched}");
            let original = &launched["participant"];
            assert_eq!(original["turn_id"], "exact-original-turn");
            let prior_reason = if mode == "cancel-output-logout" || verifier {
                show_original.store(false, Ordering::Release);
                tick("true");
                let prior = read(&mut mcp);
                let p = &prior["participants"][0];
                assert_eq!(p["state"], "reconciliation_required", "{prior}");
                assert!(p["result_summary"]
                    .as_str()
                    .unwrap()
                    .contains("codex_original_turn_unavailable"));
                assert!(p["original_codex_completion"].is_null());
                show_original.store(true, Ordering::Release);
                Some(p["result_summary"].clone())
            } else {
                None
            };
            if mode == "completion-write-fault" {
                fault_completion.store(true, Ordering::Release);
                assert_eq!(tick("true")["errors"], 1);
                assert!(!fault_completion.load(Ordering::Acquire));
                fs::remove_dir(&file).unwrap();
                fs::rename(file.with_extension("saved"), &file).unwrap();
                let retained = read(&mut mcp);
                assert!(retained["participants"][0]["original_codex_completion"].is_null());
                assert_eq!(retained["participants"][0]["state"], "running");
                auth.store(2, Ordering::Release);
                let cancel = mcp.call(
                    "orch_work",
                    json!({"action":"cancel","call_id":"cancel","work_id":wid}),
                );
                assert_eq!(cancel["state"], "ok", "{cancel}");
                tick("true");
                let blocked = read(&mut mcp);
                assert_eq!(blocked["state"], "cancelling", "{blocked}");
                assert!(blocked["participants"][0]["original_codex_completion"].is_null());
                auth.store(0, Ordering::Release);
                tick("true");
                let settled = read(&mut mcp);
                assert_eq!(settled["state"], "cancelled", "{settled}");
                assert_eq!(settled["participants"][0]["state"], "cancelled");
                assert!(!settled["participants"][0]["original_codex_completion"].is_null());
                assert_eq!(turns.load(Ordering::Acquire), 1);
                drop(mcp);
                stop.store(true, Ordering::Release);
                daemon.join().unwrap();
                fs::remove_dir_all(root).unwrap();
                return;
            }
            tick("true");
            let pending = read(&mut mcp);
            let p = &pending["participants"][0];
            assert_eq!(p["state"], "reconciliation_required", "{pending}");
            if let Some(reason) = prior_reason {
                assert_eq!(p["result_summary"], reason);
            } else {
                assert!(p["result_summary"]
                    .as_str()
                    .unwrap()
                    .contains("codex_original_turn_output_unavailable: completed"));
            }
            let fact = p["original_codex_completion"].clone();
            for field in [
                "participant_id",
                "dispatch_id",
                "ref_id",
                "turn_id",
                "codex_binding",
            ] {
                assert_eq!(fact[field], p[field], "fact must bind exact {field}");
            }
            assert!(p["verification"]["verdict"].is_null());
            tick("true");
            let repeat = read(&mut mcp);
            assert_eq!(repeat["participants"][0]["original_codex_completion"], fact);
            assert_eq!(
                repeat["participants"][0]["result_summary"],
                p["result_summary"]
            );
            assert_eq!(
                repeat["last_seq"], pending["last_seq"],
                "re-observation is not an Inbox event"
            );
            for field in ["ref_id", "turn_id", "dispatch_id", "codex_binding"] {
                assert_eq!(p[field], original[field]);
            }
            let inbox = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
            assert!(
                !inbox["events"].as_array().unwrap().iter().any(|e| e["kind"]
                    == "worker.completed"
                    || e["kind"] == "participant.completed"),
                "{inbox}"
            );
            if mode == "invalid-completion" {
                let saved = fs::read(&file).unwrap();
                drop(mcp);
                for (field, value) in [
                    ("turn_id", json!("another-turn")),
                    ("dispatch_id", json!("")),
                    ("codex_binding", json!({})),
                    ("participant_id", json!("another-participant")),
                ] {
                    let mut corrupt: Value = serde_json::from_slice(&saved).unwrap();
                    corrupt["participants"][0]["original_codex_completion"][field] = value;
                    fs::write(&file, serde_json::to_vec(&corrupt).unwrap()).unwrap();
                    let mut restarted = Mcp::start(&mut command());
                    let before = auth_reads.load(Ordering::Acquire);
                    let refused=restarted.call("orch_work",json!({"action":"cancel","call_id":format!("invalid-{field}"),"work_id":wid}));
                    assert_ne!(refused["state"], "ok", "{refused}");
                    // The CLI validates the ledger before entering the relay;
                    // corrupt facts are rejected at that stronger boundary.
                    let rejected = command().arg("tick").output().unwrap();
                    assert!(!rejected.status.success());
                    assert!(String::from_utf8_lossy(&rejected.stderr)
                        .contains("incompatible or unreadable ledger"));
                    assert_eq!(auth_reads.load(Ordering::Acquire), before);
                }
                // Legacy absence is readable, but an old notice does not
                // convey authority to settle cancellation without the owner.
                let mut legacy: Value = serde_json::from_slice(&saved).unwrap();
                legacy["participants"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("original_codex_completion");
                fs::write(&file, serde_json::to_vec(&legacy).unwrap()).unwrap();
                mcp = Mcp::start(&mut command());
                assert_eq!(
                    read(&mut mcp)["participants"][0]["result_summary"],
                    p["result_summary"]
                );
                auth.store(2, Ordering::Release);
                let cancel = mcp.call(
                    "orch_work",
                    json!({"action":"cancel","call_id":"cancel","work_id":wid}),
                );
                assert_eq!(cancel["state"], "ok", "{cancel}");
                tick("true");
                assert_eq!(read(&mut mcp)["state"], "cancelling");
                drop(mcp);
                let mut missing: Value = json_file(&file).unwrap();
                missing["participants"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("turn_id");
                fs::write(&file, serde_json::to_vec(&missing).unwrap()).unwrap();
                mcp = Mcp::start(&mut command());
                auth.store(0, Ordering::Release);
                let before = auth_reads.load(Ordering::Acquire);
                tick("true");
                let blocked = read(&mut mcp);
                assert_eq!(blocked["state"], "cancelling");
                assert!(blocked["participants"][0]["original_codex_completion"].is_null());
                assert_eq!(auth_reads.load(Ordering::Acquire), before);
            } else if matches!(
                mode,
                "cancel-output" | "cancel-output-logout" | "cancel-output-offline"
            ) || verifier
            {
                // A contradictory active snapshot must not permit interrupt.
                observed_status.store(1, Ordering::Release);
                tick("true");
                assert_eq!(
                    read(&mut mcp)["participants"][0]["original_codex_completion"],
                    fact
                );
                if mode != "cancel-output" {
                    if mode == "cancel-output-offline" {
                        fs::rename(&socket, socket.with_extension("offline")).unwrap();
                        assert!(!socket.exists());
                    } else {
                        auth.store(2, Ordering::Release);
                    }
                    drop(mcp);
                    mcp = Mcp::start(&mut command());
                }
                let before = auth_reads.load(Ordering::Acquire);
                let cancel = mcp.call(
                    "orch_work",
                    json!({"action":"cancel","call_id":"cancel","work_id":wid}),
                );
                assert_eq!(cancel["state"], "ok", "{cancel}");
                tick("true");
                let cancelled = read(&mut mcp);
                assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
                assert_eq!(cancelled["participants"][0]["state"], "cancelled");
                assert_eq!(
                    cancelled["participants"][0]["original_codex_completion"],
                    fact
                );
                assert!(cancelled["participants"][0]["verification"]["verdict"].is_null());
                tick("true");
                assert_eq!(
                    auth_reads.load(Ordering::Acquire),
                    before,
                    "cancellation needs no owner RPC"
                );
                let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
                let events = events["events"].as_array().unwrap();
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e["kind"]
                            == if verifier {
                                "verifier.cancelled"
                            } else {
                                "worker.cancelled"
                            })
                        .count(),
                    1
                );
                assert!(!events.iter().any(|e| matches!(
                    e["kind"].as_str(),
                    Some(
                        "worker.completed"
                            | "worker.failed"
                            | "verifier.settled"
                            | "verifier.passed"
                            | "verifier.rejected"
                            | "verifier.inconclusive"
                    )
                )));
            } else {
                // Contradictory active/failed and missing exact turn cannot
                // replace the fact or turn the pending output into a result.
                for status in [1, 2] {
                    observed_status.store(status, Ordering::Release);
                    tick("true");
                    let conflict = read(&mut mcp);
                    assert_eq!(
                        conflict["participants"][0]["state"],
                        "reconciliation_required"
                    );
                    assert_eq!(
                        conflict["participants"][0]["original_codex_completion"],
                        fact
                    );
                    assert_eq!(conflict["last_seq"], pending["last_seq"]);
                }
                show_original.store(false, Ordering::Release);
                tick("true");
                assert_eq!(
                    read(&mut mcp)["participants"][0]["original_codex_completion"],
                    fact
                );
                show_original.store(true, Ordering::Release);
                observed_status.store(0, Ordering::Release);
                repaired.store(true, Ordering::Release);
                tick("true");
                let result = read(&mut mcp);
                assert_eq!(result["participants"][0]["state"], "completed", "{result}");
                assert_eq!(
                    result["participants"][0]["result_summary"],
                    "original result"
                );
                assert_eq!(result["participants"][0]["turn_id"], original["turn_id"]);
            }
        }
        "selection" => {
            let request = json!({"action":"register_worker","call_id":"selection-worker","work_id":wid,"backend":"codex","prompt":"Original effect","cwd":root,"read_only":true});
            let rejected = mcp.call("orch_dispatch", request.clone());
            assert_ne!(rejected["state"], "ok", "{rejected}");
            let work = read(&mut mcp);
            assert_eq!(
                work["participants"][0]["ref_id"], "uncertain-thread",
                "{work}"
            );
            assert!(work["participants"][0]["turn_id"].is_null());
            let repeat = mcp.call("orch_dispatch", request);
            assert_ne!(repeat["state"], "ok", "{repeat}");
            assert_eq!(starts.load(Ordering::Acquire), 1);
            assert_eq!(turns.load(Ordering::Acquire), 0);
        }
        "lead-output" | "lead-cancel-output" => {
            let initial = read(&mut mcp);
            assert_eq!(
                initial["lead_round"]["turn_id"], "exact-original-turn",
                "{initial}"
            );
            tick("true");
            let pending = read(&mut mcp);
            let round = &pending["lead_round"];
            assert_eq!(
                round["error"], "codex_original_turn_output_unavailable",
                "{pending}"
            );
            assert!(round["disposition"].is_null());
            assert_eq!(round["accepted"], true);
            assert_eq!(round["turn_id"], "exact-original-turn");
            if mode == "lead-cancel-output" {
                auth.store(2, Ordering::Release);
                drop(mcp);
                mcp = Mcp::start(&mut command());
                let cancel = mcp.call(
                    "orch_work",
                    json!({"action":"cancel","call_id":"cancel","work_id":wid}),
                );
                assert_eq!(cancel["state"], "ok", "{cancel}");
                tick("true");
                let cancelled = read(&mut mcp);
                assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
                assert!(cancelled["lead_round"]["disposition"].is_null());
            } else {
                // Arm an explicit distant wait so a normal new substantive
                // round cannot replace the original immediately on projection.
                let wait=mcp.call("orch_dispatch",json!({"action":"wait_set","work_id":wid,"call_id":"hold-continuation","deadline_secs":3600,"on_user_event":false,"wake_target":"front"}));
                assert_eq!(wait["state"], "ok", "{wait}");
                assert_eq!(turns.load(Ordering::Acquire), 1);
                repaired.store(true, Ordering::Release);
                wait_until_due(round["next_probe_at_unix"].as_u64().unwrap());
                tick("true");
                let settled = read(&mut mcp);
                assert_eq!(
                    settled["lead_round"]["disposition"], "completed",
                    "{settled}"
                );
                assert_eq!(settled["lead_round"]["turn_id"], "exact-original-turn");
                assert!(settled["lead_round"]["error"].is_null());
            }
        }
        "manual-title" => {
            let before = read(&mut mcp);
            let original = before["pending_session_titles"].clone();
            assert_eq!(original.as_array().unwrap().len(), 1, "{before}");
            auth.store(1, Ordering::Release);
            let denied=mcp.call("orch_call",json!({"action":"rename_session","arguments":{"call_id":"wrong-authority-name","backend":"codex","ref_id":"lead-thread","title":"Wrong authority"}}));
            assert_eq!(denied["error"], "rename_failed", "{denied}");
            assert!(denied["detail"]
                .as_str()
                .unwrap()
                .contains("codex_bound_identity_mismatch"));
            assert_eq!(read(&mut mcp)["pending_session_titles"], original);
            assert!(title_writes.lock().unwrap().is_empty());
            auth.store(0, Ordering::Release);
            let request = json!({"action":"rename_session","arguments":{"call_id":"explicit-name","backend":"codex","ref_id":"lead-thread","title":"Explicit user title"}});
            let rename = mcp.call("orch_call", request.clone());
            assert_eq!(rename["error"], "rename_failed", "{rename}");
            assert_eq!(*title_writes.lock().unwrap(), vec!["Explicit user title"]);
            let replay = mcp.call("orch_call", request);
            assert_eq!(replay["error"], "rename_failed", "{replay}");
            assert_eq!(*title_writes.lock().unwrap(), vec!["Explicit user title"]);
            // Restart after the ambiguous manual response; the old canonical
            // intent must never write again. Also simulate a crash after the
            // supersession event fsync and before removing the old cursor.
            let after = read(&mut mcp);
            drop(mcp);
            let mut stale = json_file(&file).unwrap();
            stale["pending_session_titles"] = original;
            stale["last_seq"] = before["last_seq"].clone();
            fs::write(&file, serde_json::to_vec(&stale).unwrap()).unwrap();
            tick("true");
            tick("true");
            let mut mcp = Mcp::start(&mut command());
            let recovered = read(&mut mcp);
            assert_eq!(
                *title_writes.lock().unwrap(),
                vec!["Explicit user title"],
                "canonical title overwrote explicit title"
            );
            for w in [&after, &recovered] {
                assert!(
                    w["pending_session_titles"].is_null()
                        || w["pending_session_titles"]
                            .as_array()
                            .is_some_and(Vec::is_empty),
                    "{w}"
                );
            }
            let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
            let events = events["events"].as_array().unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e["kind"] == "session.title_superseded"
                        && e["data"]["requested_title"] == "Explicit user title")
                    .count(),
                1
            );
            assert!(!events.iter().any(|e| e["kind"] == "session.title_verified"));
            let newer=mcp.call("orch_call",json!({"action":"rename_session","arguments":{"call_id":"new-name","backend":"codex","ref_id":"lead-thread","title":"New explicit title"}}));
            assert_eq!(newer["state"], "ok", "{newer}");
            tick("true");
            assert_eq!(
                *title_writes.lock().unwrap(),
                vec!["Explicit user title", "New explicit title"]
            );
        }
        "wake" => {
            let registered=mcp.call("orch_dispatch",json!({"action":"register_worker","call_id":"shell","work_id":wid,"backend":"shell","command":"true","cwd":root}));
            assert_eq!(registered["state"], "ok", "{registered}");
            let _ =
                wait_for(|| json_file(&state.join("jobs").join(wid).join("shell/W1.exit.json")));
            let armed=mcp.call("orch_dispatch",json!({"action":"wait_set","call_id":"wait","work_id":wid,"all_of":["W1"],"wake_target":"lead","on_user_event":false}));
            assert_eq!(armed["state"], "ok", "{armed}");
            let cursor = read(&mut mcp)["consumed_seq"].clone();
            auth.store(1, Ordering::Release);
            // The notifier itself observes the committed decision, then
            // fails. This proves the boundary BEFORE external invocation.
            use std::os::unix::fs::PermissionsExt;
            let notifier = root.join("notify-fixture.sh");
            let notification_log = root.join("notify-fixture.log");
            fs::write(&notifier, format!("#!/bin/sh\ngrep -q '\"notification_only_reason\": \"codex_bound_identity_mismatch\"' '{}' || exit 2\nprintf 'persisted\n' >> '{}'\nexit 1\n", file.display(), notification_log.display())).unwrap();
            fs::set_permissions(&notifier, fs::Permissions::from_mode(0o700)).unwrap();
            tick(notifier.to_str().unwrap());
            assert_eq!(
                fs::read_to_string(&notification_log).unwrap(),
                "persisted\n"
            );
            let mut work = read(&mut mcp);
            assert_eq!(work["state"], "waiting_user", "{work}");
            let del = &work["pending_deliveries"][0];
            let delivery_id = del["delivery_id"].clone();
            assert_eq!(
                del["notification_only_reason"], "codex_bound_identity_mismatch",
                "{del}"
            );
            assert!(del["advance_seq_to"].is_null() && del["dispatch"].is_null());
            assert_eq!(del["notified"], false);
            assert_eq!(work["consumed_seq"], cursor);
            assert!(work["lead_round"].is_null());
            // Restart from the persisted outbox after the retry deadline.
            drop(mcp);
            work = json_file(&file).unwrap();
            work["pending_deliveries"][0]["next_attempt_unix"] = json!(0);
            fs::write(&file, serde_json::to_vec(&work).unwrap()).unwrap();
            auth.store(0, Ordering::Release);
            // Explicit user resumption does not re-admit the old outbox item.
            let mut mcp = Mcp::start(&mut command());
            let resumed = mcp.call("orch_call", json!({"action":"budget_extend","arguments":{"work_id":wid,"call_id":"resume","expected_lead_generation":1,"add_wall_secs":60}}));
            assert_eq!(resumed["work_state"], "running", "{resumed}");
            let before = reads.load(Ordering::Acquire);
            fs::write(
                &notifier,
                format!(
                    "#!/bin/sh\nprintf 'success\n' >> '{}'\n",
                    notification_log.display()
                ),
            )
            .unwrap();
            tick(notifier.to_str().unwrap());
            tick(notifier.to_str().unwrap());
            assert_eq!(
                fs::read_to_string(&notification_log).unwrap(),
                "persisted\nsuccess\n"
            );
            let settled = read(&mut mcp);
            assert_eq!(settled["state"], "running", "{settled}");
            assert_eq!(settled["consumed_seq"], cursor);
            assert!(settled["pending_deliveries"].as_array().unwrap().is_empty());
            assert!(settled["lead_round"].is_null());
            assert_eq!(reads.load(Ordering::Acquire), before);
            let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
            assert_eq!(
                events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["kind"] == "delivery.notification_only"
                        && e["data"]["delivery_id"] == delivery_id
                        && e["data"]["reason"] == "codex_bound_identity_mismatch")
                    .count(),
                1
            );
        }
        "replay" | "replay-repeat" | "replay-race" | "replay-retry" => {
            // Fixture of an unstarted replay after a local committed handoff;
            // all its prefix bytes and the original route are real admissions.
            if mode == "replay-retry" {
                let wait=mcp.call("orch_dispatch",json!({"action":"wait_set","work_id":wid,"call_id":"retained-wait","deadline_secs":3600,"on_user_event":false,"wake_target":"lead"}));
                assert_eq!(wait["state"], "ok", "{wait}");
            }
            let mut work = json_file(&file).unwrap();
            let cutoff = work["last_seq"].clone();
            let cursor = work["consumed_seq"].clone();
            assert!(cutoff.as_u64().unwrap() > cursor.as_u64().unwrap());
            let replay = json!({"through_seq":cutoff,"dispatched_until":null});
            work["lead_replay"] = replay.clone();
            fs::write(&file, serde_json::to_vec(&work).unwrap()).unwrap();
            if matches!(mode, "replay-race" | "replay-retry") {
                late_auth.store(if mode == "replay-race" { 2 } else { 3 }, Ordering::Release);
                tick("true");
                assert_eq!(
                    late_auth.load(Ordering::Acquire),
                    0,
                    "readiness was not reached"
                );
                let rejected = read(&mut mcp);
                assert_eq!(
                    rejected["lead_round"]["disposition"], "rejected_before_dispatch",
                    "{rejected}"
                );
                assert_eq!(rejected["lead_round"]["accepted"], false);
                tick("true");
                let paused = read(&mut mcp);
                assert_eq!(
                    paused["lead_replay"], replay,
                    "must retain original replay after late refusal"
                );
                assert_eq!(paused["consumed_seq"], cursor);
                assert_eq!(paused["lead_round"]["projected"], true);
                if mode == "replay-retry" {
                    assert_ne!(paused["state"], "waiting_user");
                    let deadline = rejected["lead_round"]["retry_not_before_unix"]
                        .as_u64()
                        .expect("retry deadline");
                    let original_lane = rejected["lead_round"]["lane_id"].clone();
                    auth.store(0, Ordering::Release);
                    tick("true");
                    let deferred = read(&mut mcp);
                    assert_eq!(deferred["lead_round"]["lane_id"], original_lane);
                    assert_eq!(deferred["lead_round"]["retry_not_before_unix"], deadline);
                    assert_eq!(turns.load(Ordering::Acquire), 0);
                    wait_until_due(deadline);
                    tick("true");
                    let accepted = read(&mut mcp);
                    assert_eq!(accepted["lead_round"]["accepted"], true);
                    assert_ne!(accepted["lead_round"]["lane_id"], original_lane);
                    assert_eq!(accepted["lead_replay"]["dispatched_until"], cutoff);
                    tick("true");
                    let completed = read(&mut mcp);
                    assert!(completed["lead_replay"].is_null(), "{completed}");
                    assert_eq!(completed["consumed_seq"], cutoff);
                    assert_eq!(turns.load(Ordering::Acquire), 1);
                    assert_eq!(completed["wait_set"]["armed"], true);
                } else {
                    assert_eq!(paused["state"], "waiting_user", "{paused}");
                    // Explicit retry encounters the same refusal at readiness
                    // rather than dispatch. It is the same logical prefix.
                    let resumed=mcp.call("orch_call",json!({"action":"budget_extend","arguments":{"work_id":wid,"expected_lead_generation":1,"add_wall_secs":60}}));
                    assert_eq!(resumed["work_state"], "running", "{resumed}");
                    tick("true");
                    let paused_again = read(&mut mcp);
                    assert_eq!(paused_again["state"], "waiting_user");
                    assert_eq!(paused_again["lead_replay"], replay);
                    assert_eq!(paused_again["consumed_seq"], cursor);
                    assert_eq!(paused_again["lead_round"], paused["lead_round"]);
                    let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
                    assert_eq!(
                        events["events"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|e| e["kind"] == "lead.route_unverified"
                                && e["data"]["reason"] == "codex_bound_identity_mismatch")
                            .count(),
                        1
                    );
                }
            } else if mode == "replay-repeat" {
                for identity in [1, 2, 2] {
                    if identity == 2 {
                        let resumed=mcp.call("orch_call",json!({"action":"budget_extend","arguments":{"work_id":wid,"expected_lead_generation":1,"add_wall_secs":60}}));
                        assert_eq!(resumed["work_state"], "running", "{resumed}");
                    }
                    auth.store(identity, Ordering::Release);
                    tick("true");
                    let paused = read(&mut mcp);
                    assert_eq!(paused["state"], "waiting_user", "{paused}");
                    assert_eq!(paused["lead_replay"], replay);
                    assert_eq!(paused["consumed_seq"], cursor);
                }
                let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
                let notices: Vec<_> = events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["kind"] == "lead.route_unverified")
                    .collect();
                // A different user and a genuine signed-out observation
                // contradict the same frozen owner. Coalesce that one cause
                // while preserving the original replay prefix above.
                assert_eq!(notices.len(), 1, "{notices:?}");
                assert_eq!(
                    notices[0]["data"]["reason"],
                    "codex_bound_identity_mismatch"
                );
            } else {
                // An unavailable RPC is not proof of contradictory identity.
                auth.store(3, Ordering::Release);
                tick("true");
                let deferred = read(&mut mcp);
                assert_eq!(deferred["state"], "running", "{deferred}");
                assert_eq!(deferred["lead_replay"], replay);
                assert_eq!(deferred["consumed_seq"], cursor);
                auth.store(2, Ordering::Release);
                tick("true");
                let paused = read(&mut mcp);
                assert_eq!(paused["state"], "waiting_user", "{paused}");
                assert_eq!(paused["lead_replay"], replay);
                assert_eq!(paused["consumed_seq"], cursor);
                assert!(paused["lead_round"].is_null());
                tick("true");
                let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
                assert_eq!(
                    events["events"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|e| e["kind"] == "lead.route_unverified"
                            && e["data"]["reason"] == "codex_bound_identity_mismatch")
                        .count(),
                    1
                );
            }
        }
        "wake-race" | "wake-logout" => {
            let registered=mcp.call("orch_dispatch",json!({"action":"register_worker","call_id":"shell","work_id":wid,"backend":"shell","command":"true","cwd":root}));
            assert_eq!(registered["state"], "ok", "{registered}");
            let _ =
                wait_for(|| json_file(&state.join("jobs").join(wid).join("shell/W1.exit.json")));
            let armed=mcp.call("orch_dispatch",json!({"action":"wait_set","call_id":"wait","work_id":wid,"all_of":["W1"],"wake_target":"lead","on_user_event":false}));
            assert_eq!(armed["state"], "ok", "{armed}");
            let cursor = read(&mut mcp)["consumed_seq"].clone();
            late_auth.store(if mode == "wake-race" { 3 } else { 2 }, Ordering::Release);
            tick("true");
            assert_eq!(
                late_auth.load(Ordering::Acquire),
                0,
                "readiness was not reached"
            );
            let refused = read(&mut mcp);
            let round = &refused["lead_round"];
            assert_eq!(
                round["disposition"], "rejected_before_dispatch",
                "{refused}"
            );
            assert_eq!(round["accepted"], false);
            if mode == "wake-logout" {
                assert_eq!(refused["state"], "waiting_user", "{refused}");
                assert!(refused["pending_deliveries"].as_array().unwrap().is_empty());
                assert!(round["retry_not_before_unix"].is_null());
                assert_eq!(refused["consumed_seq"], cursor);
                let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
                assert_eq!(
                    events["events"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|e| e["kind"] == "delivery.notification_only"
                            && e["data"]["reason"] == "codex_bound_identity_mismatch")
                        .count(),
                    1
                );
            } else {
                assert_eq!(refused["state"], "running", "{refused}");
                let deadline = round["retry_not_before_unix"]
                    .as_u64()
                    .expect("transient rejection must have durable deadline");
                let old_lane = round["lane_id"].clone();
                let delivery = &refused["pending_deliveries"][0];
                let cutoff = delivery["advance_seq_to"]
                    .as_u64()
                    .expect("original prefix retained");
                let delivery_id = delivery["delivery_id"].clone();
                assert!(delivery["notification_only_reason"].is_null());
                assert_eq!(refused["consumed_seq"], cursor);
                auth.store(0, Ordering::Release);
                tick("true");
                let deferred = read(&mut mcp);
                assert_eq!(deferred["lead_round"]["lane_id"], old_lane);
                assert_eq!(deferred["lead_round"]["retry_not_before_unix"], deadline);
                assert_eq!(turns.load(Ordering::Acquire), 0);
                wait_until_due(deadline);
                tick("true");
                let resumed = read(&mut mcp);
                assert_eq!(resumed["consumed_seq"], cutoff, "{resumed}");
                assert_ne!(resumed["lead_round"]["lane_id"], old_lane);
                assert_eq!(resumed["lead_round"]["accepted"], true);
                assert_eq!(resumed["lead_round"]["purpose"]["delivery_id"], delivery_id);
                assert_eq!(turns.load(Ordering::Acquire), 1);
                assert!(resumed["pending_deliveries"].as_array().unwrap().is_empty());
            }
        }
        "bootstrap-race" | "bootstrap-logout" => {
            let before = read(&mut mcp);
            let lead = before["lead"].clone();
            let cursor = before["consumed_seq"].clone();
            late_auth.store(
                if mode == "bootstrap-race" { 3 } else { 2 },
                Ordering::Release,
            );
            let result=mcp.call("orch_call",json!({"action":"lead_rollover","arguments":{"work_id":wid,"call_id":"handoff","expected_lead_generation":1,"lead_kind":"codex","lead_ref_id":"lead-thread","lead_model":"fixture-model","lead_model_provider":"fixture-provider","lead_reasoning_effort":"fixture-effort","checkpoint_md":"original checkpoint"}}));
            assert_eq!(
                late_auth.load(Ordering::Acquire),
                0,
                "readiness not reached"
            );
            let refused = read(&mut mcp);
            let round = &refused["lead_round"];
            assert_eq!(
                round["disposition"], "rejected_before_dispatch",
                "{refused}"
            );
            assert_eq!(round["accepted"], false);
            assert_eq!(refused["lead"], lead);
            assert_eq!(refused["consumed_seq"], cursor);
            if mode == "bootstrap-race" {
                assert_eq!(result["state"], "pending", "{result}");
                let intent = refused["lead_rollover"].clone();
                assert_eq!(intent["dispatched"], false);
                let deadline = round["retry_not_before_unix"]
                    .as_u64()
                    .expect("retry deadline");
                let lane = round["lane_id"].clone();
                assert_eq!(intent["lane_id"], lane);
                assert!(round["ref_id"].as_str().unwrap().is_empty());
                auth.store(0, Ordering::Release);
                tick("true");
                let deferred = read(&mut mcp);
                assert_eq!(deferred["lead_round"]["retry_not_before_unix"], deadline);
                assert_eq!(deferred["lead_rollover"], intent);
                assert_eq!(deferred["lead_round"]["projected"], true);
                assert_eq!(starts.load(Ordering::Acquire), 0);
                wait_until_due(deadline);
                tick("true");
                let accepted = read(&mut mcp);
                assert_eq!(accepted["lead_round"]["accepted"], true, "{accepted}");
                assert_ne!(accepted["lead_round"]["lane_id"], lane);
                assert_eq!(accepted["lead_rollover"]["dispatched"], true);
                for field in [
                    "model",
                    "model_provider",
                    "reasoning_effort",
                    "codex_binding",
                    "registration_title",
                ] {
                    assert_eq!(accepted["lead_rollover"][field], intent[field]);
                }
                assert_eq!(accepted["lead"]["generation"], 1);
                assert_eq!(accepted["consumed_seq"], cursor);
                assert_eq!(starts.load(Ordering::Acquire), 1);
            } else {
                assert_eq!(result["error"], "codex_preflight_failed", "{result}");
                assert_eq!(refused["state"], "waiting_user");
                assert!(refused["lead_rollover"].is_null());
                assert!(round["retry_not_before_unix"].is_null());
                tick("true");
                let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
                assert_eq!(
                    events["events"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|e| e["kind"] == "lead.route_unverified"
                            && e["data"]["reason"] == "codex_bound_identity_mismatch")
                        .count(),
                    1
                );
            }
        }
        "dispatch" | "null-rpc-auth-error" => {
            let mut request = json!({"action":"register_worker","call_id":"uncertain","work_id":wid,
                "backend":"codex","prompt":"Original effect","cwd":root,"read_only":true});
            if null_owner {
                request["model"] = json!("fixture-model");
                request["model_provider"] = json!("fixture-provider");
                request["reasoning_effort"] = json!("fixture-effort");
            }
            let launched = mcp.call("orch_dispatch", request.clone());
            assert_eq!(launched["state"], "pending", "{launched}");
            let p = launched["participant"].clone();
            assert_eq!(p["ref_id"], "uncertain-thread");
            assert_eq!(p["state"], "dispatching");
            assert!(p["turn_id"].is_null());
            if null_owner {
                assert_eq!(p["codex_binding"]["auth"]["requires_openai_auth"], true);
                assert!(p["codex_binding"]["auth"]["account_type"].is_null());
                assert!(p["codex_binding"]["auth"]["user_id"].is_null());
                assert_eq!(starts.load(Ordering::Acquire), 1);
                assert_eq!(turns.load(Ordering::Acquire), 1);
                // Even an authentication-looking RPC error after turn/start
                // cannot release the original dispatch or invite a new turn.
                drop(mcp);
                mcp = Mcp::start(&mut command());
                let replay = mcp.call("orch_dispatch", request);
                assert_eq!(replay["replayed_from_receipt"], true, "{replay}");
                for field in [
                    "participant_id",
                    "dispatch_id",
                    "ref_id",
                    "turn_id",
                    "codex_binding",
                ] {
                    assert_eq!(replay["participant"][field], p[field]);
                }
                assert_eq!(starts.load(Ordering::Acquire), 1);
                assert_eq!(turns.load(Ordering::Acquire), 1);
            }
            auth.store(1, Ordering::Release);
            tick("true");
            let blocked = read(&mut mcp);
            assert_eq!(blocked["state"], "waiting_user", "{blocked}");
            let b = &blocked["participants"][0];
            assert_eq!(b["state"], "reconciliation_required", "{b}");
            assert_eq!(b["dispatch_id"], p["dispatch_id"]);
            assert_eq!(b["ref_id"], p["ref_id"]);
            assert_eq!(b["codex_binding"], p["codex_binding"]);
            assert!(b["turn_id"].is_null());
            assert!(b["result_summary"]
                .as_str()
                .unwrap()
                .contains("codex_original_turn_identity_unconfirmed"));
            let original_reads = reads.load(Ordering::Acquire);
            auth.store(0, Ordering::Release);
            show_original.store(false, Ordering::Release);
            tick("true");
            let absent = read(&mut mcp);
            assert_eq!(
                absent["participants"][0]["state"], "reconciliation_required",
                "{absent}"
            );
            assert!(absent["participants"][0]["turn_id"].is_null());
            show_original.store(true, Ordering::Release);
            tick("true");
            let retained = read(&mut mcp);
            let original = &retained["participants"][0];
            assert_eq!(original["state"], "reconciliation_required", "{original}");
            assert!(original["turn_id"].is_null());
            assert_eq!(original["ref_id"], p["ref_id"]);
            assert_eq!(original["dispatch_id"], p["dispatch_id"]);
            assert_eq!(original["codex_binding"], p["codex_binding"]);
            assert_eq!(
                reads.load(Ordering::Acquire),
                original_reads,
                "no history search without assigned turn identity"
            );
            let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wid}));
            assert_eq!(
                events["events"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["kind"] == "participant.reconciliation_required")
                    .count(),
                1
            );
        }
        "cancel" => {
            let launched=mcp.call("orch_dispatch",json!({"action":"register_worker","call_id":"accepted","work_id":wid,"backend":"codex","prompt":"Original effect","cwd":root,"read_only":true}));
            assert_eq!(launched["state"], "ok", "{launched}");
            let original = &launched["participant"];
            assert_eq!(original["turn_id"], "exact-original-turn");
            auth.store(2, Ordering::Release);
            let cancel = mcp.call(
                "orch_work",
                json!({"action":"cancel","call_id":"cancel","work_id":wid}),
            );
            assert_eq!(cancel["state"], "ok", "{cancel}");
            tick("true");
            let blocked = read(&mut mcp);
            assert_eq!(blocked["state"], "cancelling", "{blocked}");
            let p = &blocked["participants"][0];
            assert_eq!(p["state"], "reconciliation_required", "{p}");
            for field in ["ref_id", "turn_id", "dispatch_id", "codex_binding"] {
                assert_eq!(p[field], original[field]);
            }
            assert!(p["result_summary"]
                .as_str()
                .unwrap()
                .contains("codex_bound_identity_mismatch"));
            auth.store(0, Ordering::Release);
            show_original.store(false, Ordering::Release);
            tick("true");
            assert_eq!(read(&mut mcp)["state"], "cancelling");
            show_original.store(true, Ordering::Release);
            tick("true");
            let settled = read(&mut mcp);
            assert_eq!(settled["state"], "cancelled", "{settled}");
            assert_eq!(settled["participants"][0]["state"], "cancelled");
        }
        _ => unreachable!(),
    }
    let expected = usize::from(
        participant_output
            || matches!(
                mode,
                "dispatch"
                    | "null-owner"
                    | "null-rpc-auth-error"
                    | "cancel"
                    | "bootstrap-race"
                    | "selection"
                    | "lead-output"
                    | "lead-cancel-output"
            ),
    );
    assert_eq!(starts.load(Ordering::Acquire), expected);
    assert_eq!(
        turns.load(Ordering::Acquire),
        expected - usize::from(mode == "selection")
            + usize::from(matches!(mode, "wake-race" | "replay-retry"))
    );
    stop.store(true, Ordering::Release);
    daemon.join().unwrap();
    fs::remove_dir_all(root).unwrap();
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
fn codex_launches_verify_owner_evidence_and_rollover_fence_creates_a_fresh_thread() {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    let root = tmp_dir("orch-auth-fence");
    let token = root.join("control.token");
    use std::os::unix::fs::PermissionsExt;
    fs::write(&token, "b".repeat(64)).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    let provider = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let provider_addr = provider.local_addr().unwrap();
    provider.set_nonblocking(true).unwrap();
    let provider_stop = Arc::new(AtomicBool::new(false));
    let provider_bg = provider_stop.clone();
    let provider_thread = std::thread::spawn(move || {
        while !provider_bg.load(Ordering::Acquire) {
            let (mut conn, _) = match provider.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let result = if first.starts_with("GET /control/status") {
                json!({"state":"ok","auth_state":"authenticated","pinned_send":true,
                    "account":{"account_id":"fixture-account","id":"fixture-user"}})
            } else if first.starts_with("GET /control/chats/old-chat?") {
                assert!(first.contains("expected_account_id=fixture-account"));
                assert!(first.contains("expected_user_id=fixture-user"));
                json!({"state":"ok","chat_id":"old-chat","gizmo_id":null,"messages":[],
                    "identity_verified":true,"account_id":"fixture-account","user_id":"fixture-user"})
            } else {
                json!({"state":"error","error":"no_remote_effect_in_this_fixture"})
            };
            let raw = result.to_string();
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                raw.len()
            )
            .unwrap();
        }
    });
    let state = root.join("state");
    let sock = root.join("daemon.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let owner_confirmed = Arc::new(AtomicBool::new(false));
    let one_admission = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let starts = Arc::new(AtomicUsize::new(0));
    let resumes = Arc::new(AtomicUsize::new(0));
    let turns = Arc::new(AtomicUsize::new(0));
    let bootstrap_complete = Arc::new(AtomicBool::new(false));
    let complete_bg = bootstrap_complete.clone();
    let review_output_malformed = Arc::new(AtomicBool::new(false));
    let malformed_bg = review_output_malformed.clone();
    let (owner_bg, one_bg, stop_bg, starts_bg, resumes_bg, turns_bg) = (
        owner_confirmed.clone(),
        one_admission.clone(),
        stop.clone(),
        starts.clone(),
        resumes.clone(),
        turns.clone(),
    );
    let daemon = std::thread::spawn(move || {
        let mut thread_turns = std::collections::HashMap::<String, Vec<Value>>::new();
        let mut thread_names = std::collections::HashMap::<String, String>::new();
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
            mock_codex_rpc(stream, "/fixture/codex-home", |request| {
                let id = &request["id"];
                let params = &request["params"];
                let result = match request["method"].as_str().unwrap() {
                    "account/read" => {
                        assert_eq!(params["refreshToken"], false);
                        checked = owner_bg.load(Ordering::Acquire)
                            || one_bg.swap(false, Ordering::AcqRel);
                        if checked {
                            json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt","email":null,"planType":"plus"},"userId":"fixture-user"})
                        } else {
                            // A malformed owner response cannot establish a
                            // binding. A genuine null account is valid and is
                            // covered separately by the custom-provider cases.
                            json!({"requiresOpenaiAuth":"unconfirmed","account":null})
                        }
                    }
                    "thread/start" => {
                        assert!(
                            checked,
                            "thread/start must follow account/read on the same connection"
                        );
                        let n = starts_bg.fetch_add(1, Ordering::AcqRel) + 1;
                        if n == 1 {
                            assert_eq!(params["model"], "current-fixture-model");
                            assert_eq!(params["modelProvider"], "current-fixture-provider");
                            assert_eq!(
                                params["config"]["model_reasoning_effort"],
                                "current-fixture-effort"
                            );
                            json!({"thread":{"id":format!("fresh-thread-{n}")},
                                "model":"current-fixture-model","modelProvider":"current-fixture-provider",
                                "reasoningEffort":"current-fixture-effort"})
                        } else {
                            assert!(params.get("model").is_none());
                            assert!(params.get("modelProvider").is_none());
                            assert!(params.get("config").is_none());
                            json!({"thread":{"id":format!("fresh-thread-{n}")}})
                        }
                    }
                    "thread/resume" => {
                        assert!(
                            checked,
                            "thread/resume must follow account/read on the same connection"
                        );
                        resumes_bg.fetch_add(1, Ordering::AcqRel);
                        json!({"thread":{"id":params["threadId"]}})
                    }
                    "model/list" => {
                        assert!(checked);
                        assert_eq!(params["modelProvider"], "current-fixture-provider");
                        json!({"data":[{"model":"current-fixture-model","supportedReasoningEfforts":[
                            {"reasoningEffort":"current-fixture-effort"}],"defaultReasoningEffort":"current-fixture-effort"}],"nextCursor":null})
                    }
                    "turn/start" => {
                        assert!(
                            checked,
                            "turn/start must follow account/read on the same connection"
                        );
                        let n = turns_bg.fetch_add(1, Ordering::AcqRel) + 1;
                        if n == 1 {
                            assert_eq!(params["model"], "current-fixture-model");
                            assert_eq!(params["effort"], "current-fixture-effort");
                        } else {
                            assert!(params.get("model").is_none());
                            assert!(params.get("effort").is_none());
                        }
                        let mut turn = json!({"id":format!("fresh-turn-{n}"),"status":"inProgress",
                            "items":[{"type":"userMessage","content":params["input"]}]});
                        if let Some(challenge) = params["input"].as_array().and_then(|items| {
                            items
                                .iter()
                                .filter_map(|item| item["text"].as_str())
                                .find_map(|prompt| {
                                    prompt
                                        .rsplit_once("\"challenge\":\"")
                                        .map(|(_, tail)| tail.split('"').next().unwrap())
                                })
                        }) {
                            turn["items"].as_array_mut().unwrap().push(json!({"type":"agentMessage",
                                "text":json!({"challenge":challenge,"verdict":"pass",
                                    "evidence_refs":["source.txt:1"],"blocking_issues":[]}).to_string()}));
                        }
                        thread_turns
                            .entry(params["threadId"].as_str().unwrap().to_owned())
                            .or_default()
                            .push(turn.clone());
                        json!({"turn":turn})
                    }
                    "thread/name/set" => {
                        thread_names.insert(
                            params["threadId"].as_str().unwrap().to_owned(),
                            params["name"].as_str().unwrap().to_owned(),
                        );
                        json!({})
                    }
                    "thread/read" => {
                        let mut turns = thread_turns
                            .get(params["threadId"].as_str().unwrap())
                            .cloned()
                            .unwrap_or_default();
                        if complete_bg.load(Ordering::Acquire) {
                            for turn in &mut turns {
                                turn["status"] = json!("completed");
                            }
                        }
                        if malformed_bg.load(Ordering::Acquire)
                            && params["threadId"] == "fresh-thread-3"
                        {
                            for turn in &mut turns {
                                if turn["status"] == "completed" {
                                    turn["items"].as_array_mut().unwrap().push(
                                        json!({"type":"agentMessage","id":"malformed-final"}),
                                    );
                                }
                            }
                        }
                        let active = turns.iter().any(|turn| turn["status"] == "inProgress");
                        json!({"thread":{"id":params["threadId"],"name":thread_names.get(params["threadId"].as_str().unwrap()),"status":{"type":if active {"active"}else{"idle"}},"turns":turns,
                            "model":"current-fixture-model","modelProvider":"current-fixture-provider",
                            "reasoningEffort":"current-fixture-effort"}})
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
            .env("CHATGPT_PROVIDER_URL", format!("http://{provider_addr}"))
            .env("CHATGPT_PROVIDER_TOKEN_FILE", &token)
            .env("ORCH_NOTIFY_CMD", "true")
            .env("ORCH_MCP_SHORT_WAIT_MS", "0");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let direct = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"direct",
        "tier":"direct","title":"Promote","goal":"Reject malformed owner promotion"}),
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

    owner_confirmed.store(true, Ordering::Release);
    let old = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"old",
        "tier":"orchestrated","title":"Rollover","goal":"Fresh lead",
        "lead_kind":"codex","lead_ref_id":"old-thread",
        "lead_model":"stale-launch-hint","lead_reasoning_effort":"stale-effort"}),
    );
    assert_eq!(old["state"], "ok", "{old}");
    owner_confirmed.store(false, Ordering::Release);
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
    // Admission had valid owner evidence; the actual dispatch connection did not.
    one_admission.store(true, Ordering::Release);
    let race = rollover(&mut mcp, "rollover-race", old_id, "old-thread");
    assert_eq!(race["error"], "codex_preflight_failed", "{race}");
    let unchanged = mcp.call("orch_works", json!({"action":"read","work_id":old_id}));
    assert_eq!(unchanged["work"]["lead"]["ref_id"], "old-thread");
    assert_eq!(unchanged["work"]["lead"]["generation"], 1);
    assert!(unchanged["work"]["pending_lead"].is_null());
    assert!(unchanged["work"]["lead_rollover"].is_null());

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

    // A real shell receipt triggers a pending Lead wake. Malformed owner
    // evidence must not leave a delivery dispatch to reconcile.
    owner_confirmed.store(true, Ordering::Release);
    let wake = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"wake",
        "tier":"orchestrated","title":"Wake","goal":"Resume an existing lead",
        "lead_kind":"codex","lead_ref_id":"wake-thread"}),
    );
    assert_eq!(wake["state"], "ok", "{wake}");
    owner_confirmed.store(false, Ordering::Release);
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
    assert_eq!(waiting["work"]["state"], "waiting_user", "{waiting}");
    assert!(waiting["work"]["pending_deliveries"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(waiting["work"]["lead_round"].is_null());
    let events = mcp.call("orch_works", json!({"action":"inbox","work_id":wake_id}));
    assert_eq!(
        events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "delivery.notification_only"
                && e["data"]["reason"] == "codex_authentication_evidence_unconfirmed")
            .count(),
        1
    );
    assert_eq!(starts.load(Ordering::Acquire), 0);
    assert_eq!(resumes.load(Ordering::Acquire), 0);
    assert_eq!(turns.load(Ordering::Acquire), 0);

    let cancelled = mcp.call(
        "orch_work",
        json!({"action":"cancel","call_id":"cancel-denied-wake","work_id":wake_id}),
    );
    assert_eq!(cancelled["state"], "ok", "{cancelled}");
    assert!(command().arg("tick").output().unwrap().status.success());
    // A valid fence is not a binding request: same-kind and cross-kind
    // rollovers must create distinct new owner threads and turns.
    owner_confirmed.store(true, Ordering::Release);
    let stale = rollover(&mut mcp, "stale-fence", old_id, "wrong-thread");
    assert_eq!(stale["error"], "stale_lead_generation", "{stale}");
    let wait = mcp.call(
        "orch_dispatch",
        json!({"action":"wait_set","call_id":"old-wait",
        "work_id":old_id,"deadline_secs":86400,"on_user_event":false,"wake_target":"lead"}),
    );
    assert_eq!(wait["state"], "ok", "{wait}");
    let fresh = rollover(&mut mcp, "fresh-fence", old_id, "old-thread");
    assert_eq!(fresh["state"], "pending", "{fresh}");
    let pending = mcp.call("orch_works", json!({"action":"read","work_id":old_id}));
    assert_eq!(fresh["rollover"], pending["work"]["lead_rollover"]);
    assert_eq!(pending["work"]["lead"]["generation"], 1);
    assert_eq!(pending["work"]["lead_round"]["turn_id"], "fresh-turn-1");
    assert!(pending["work"]["lead_round"]["disposition"].is_null());
    assert_eq!(starts.load(Ordering::Acquire), 1);
    assert_eq!(turns.load(Ordering::Acquire), 1);
    assert!(command().arg("tick").output().unwrap().status.success());
    assert_eq!(
        turns.load(Ordering::Acquire),
        1,
        "must not replay a live bootstrap"
    );
    bootstrap_complete.store(true, Ordering::Release);
    // Wait for the actual paced terminal readback and cursor projection.
    // A count of rapid ticks is not an elapsed observation interval.
    let fresh = wait_for(|| {
        assert!(command().arg("tick").output().unwrap().status.success());
        let observed = mcp.call("orch_works", json!({"action":"read","work_id":old_id}));
        (observed["work"]["lead"]["generation"] == 2
            && observed["work"]["lead_replay"].is_null()
            && observed["work"]["lead_round"]["disposition"] == "completed"
            && observed["work"]["lead_round"]["projected"] == true)
            .then_some(observed)
    });
    assert_eq!(fresh["work"]["lead"]["generation"], 2, "{fresh}");
    assert_eq!(fresh["work"]["lead"]["ref_id"], "fresh-thread-1");
    assert_eq!(fresh["work"]["lead"]["turn_id"], "fresh-turn-1");
    assert_eq!(fresh["work"]["lead"]["model"], "current-fixture-model");
    assert_eq!(
        fresh["work"]["lead"]["model_provider"],
        "current-fixture-provider"
    );
    assert_eq!(
        fresh["work"]["lead"]["reasoning_effort"],
        "current-fixture-effort"
    );
    assert!(fresh["work"]["lead_replay"].is_null(), "{fresh}");
    let retired = mcp.call(
        "orch_dispatch",
        json!({"action":"register_verifier","call_id":"retired-lead-conflict",
        "work_id":old_id,"expected_lead_generation":2,"backend":"codex","ref_id":"old-thread"}),
    );
    assert_eq!(retired["error"], "session_binding_conflict", "{retired}");
    let cross_retired = mcp.call(
        "orch_dispatch",
        json!({
            "action":"register_worker","call_id":"cross-retired-lead-conflict",
            "work_id":direct_id,"backend":"codex","ref_id":"old-thread",
            "profile":"different-profile"
        }),
    );
    assert_eq!(
        cross_retired["error"], "session_binding_conflict",
        "{cross_retired}"
    );
    let previous_turns = turns.load(Ordering::Acquire);
    let previous_resumes = resumes.load(Ordering::Acquire);
    assert!(previous_turns > 1 && previous_resumes == previous_turns - 1);

    let cross = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"cross",
        "tier":"orchestrated","title":"Cross-kind","goal":"Fresh codex lead",
        "lead_kind":"chatgpt","lead_ref_id":"old-chat"}),
    );
    let cross_id = cross["work_id"].as_str().unwrap();
    let wait = mcp.call(
        "orch_dispatch",
        json!({"action":"wait_set","call_id":"cross-wait",
        "work_id":cross_id,"deadline_secs":86400,"on_user_event":false,"wake_target":"lead"}),
    );
    assert_eq!(wait["state"], "ok", "{wait}");
    let fresh = rollover(&mut mcp, "fresh-cross", cross_id, "old-chat");
    assert_eq!(fresh["state"], "pending", "{fresh}");
    let pending = mcp.call("orch_works", json!({"action":"read","work_id":cross_id}));
    assert_eq!(fresh["rollover"], pending["work"]["lead_rollover"]);
    assert_eq!(pending["work"]["lead"]["generation"], 1);
    assert_eq!(
        pending["work"]["lead_round"]["turn_id"],
        format!("fresh-turn-{}", previous_turns + 1)
    );
    assert_eq!(turns.load(Ordering::Acquire), previous_turns + 1);
    // Wait for the actual paced terminal readback and cursor projection.
    // A count of rapid ticks is not an elapsed observation interval.
    let fresh = wait_for(|| {
        assert!(command().arg("tick").output().unwrap().status.success());
        let observed = mcp.call("orch_works", json!({"action":"read","work_id":cross_id}));
        (observed["work"]["lead"]["generation"] == 2
            && observed["work"]["lead_replay"].is_null()
            && observed["work"]["lead_round"]["disposition"] == "completed"
            && observed["work"]["lead_round"]["projected"] == true)
            .then_some(observed)
    });
    assert_eq!(fresh["work"]["lead"]["generation"], 2, "{fresh}");
    assert_eq!(fresh["work"]["lead"]["kind"], "codex");
    assert_eq!(fresh["work"]["lead"]["ref_id"], "fresh-thread-2");
    assert_eq!(
        fresh["work"]["lead"]["turn_id"],
        format!("fresh-turn-{}", previous_turns + 1)
    );
    assert!(fresh["work"]["lead_replay"].is_null(), "{fresh}");
    assert_eq!(starts.load(Ordering::Acquire), 2);
    assert!(resumes.load(Ordering::Acquire) > previous_resumes);
    assert_eq!(
        turns.load(Ordering::Acquire),
        starts.load(Ordering::Acquire) + resumes.load(Ordering::Acquire)
    );
    // The same explicit assignment contract applies to the real daemon
    // client path. No second thread, no guessed latest turn or new title.
    let repo = root.join("review-repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("source.txt"), "fixture").unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    for args in [
        vec!["add", "source.txt"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
    let review = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"codex-review-scope",
        "tier":"direct","title":"Codex review","goal":"Verify one assignment",
        "verification_policy":"independent_review","delivery_mode":"notify_only"}),
    );
    let rid = review["work_id"].as_str().unwrap();
    let before = turns.load(Ordering::Acquire);
    let scope = json!({"workspace":repo,"participants":[]});
    let v1 = mcp.call(
        "orch_dispatch",
        json!({"action":"register_verifier","call_id":"codex-v1",
        "work_id":rid,"backend":"codex","prompt":"Review fixture source","read_only":true,
        "cwd":repo,"review_scope":scope}),
    );
    assert_eq!(v1["state"], "ok", "{v1}");
    assert_eq!(v1["participant"]["ref_id"], "fresh-thread-3");
    review_output_malformed.store(true, Ordering::Release);
    assert!(command().arg("tick").output().unwrap().status.success());
    let pending = mcp.call("orch_works", json!({"action":"read","work_id":rid}));
    let verifier = &pending["work"]["participants"][0];
    assert_eq!(verifier["state"], "reconciliation_required", "{pending}");
    assert!(verifier["verification"]["verdict"].is_null(), "{pending}");
    assert_eq!(verifier["turn_id"], v1["participant"]["turn_id"]);
    assert_eq!(turns.load(Ordering::Acquire), before + 1);
    review_output_malformed.store(false, Ordering::Release);
    assert!(command().arg("tick").output().unwrap().status.success());
    let settled = mcp.call("orch_works", json!({"action":"read","work_id":rid}));
    assert_eq!(
        settled["work"]["participants"][0]["verification"]["verdict"], "pass",
        "{settled}"
    );
    let v2=mcp.call("orch_dispatch",json!({"action":"register_verifier","call_id":"codex-v2",
        "work_id":rid,"backend":"codex","reuse_verifier":"V1","prompt":"Review again","read_only":true,
        "cwd":repo,"review_scope":scope}));
    assert_eq!(v2["state"], "ok", "{v2}");
    assert_eq!(v2["participant"]["ref_id"], v1["participant"]["ref_id"]);
    assert_ne!(v2["participant"]["turn_id"], v1["participant"]["turn_id"]);
    assert_eq!(v2["session_title"], v1["session_title"]);
    assert!(command().arg("tick").output().unwrap().status.success());
    let result = mcp.call("orch_works", json!({"action":"read","work_id":rid}));
    assert_eq!(
        result["work"]["participants"][1]["verification"]["verdict"], "pass",
        "{result}"
    );
    assert_ne!(
        result["work"]["participants"][0]["verification"]["challenge"],
        result["work"]["participants"][1]["verification"]["challenge"]
    );
    assert_eq!(starts.load(Ordering::Acquire), 3);
    assert_eq!(turns.load(Ordering::Acquire), before + 2);
    drop(mcp);
    stop.store(true, Ordering::Release);
    daemon.join().unwrap();
    provider_stop.store(true, Ordering::Release);
    provider_thread.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn scoped_verifier_assignments_reuse_one_session_without_reusing_verdicts_or_titles() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };
    let root = tmp_dir("orch-scoped-review");
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("source.txt"), "original\n").unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["add", "source.txt"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        assert!(Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap()
            .status
            .success());
    }
    let token = root.join("control.token");
    fs::write(&token, "a".repeat(64)).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    #[derive(Default)]
    struct Owner {
        sends: Vec<(String, String, String)>, // lane, chat, prompt
        receipts: std::collections::HashMap<String, Value>,
        title_wire: FixtureTitleWire,
        titles: std::collections::HashMap<String, String>,
        title_writes: usize,
        complete: bool,
        lose_reply: bool,
        stale_challenge: bool,
        wrong_user: bool,
        rejected_title_attempts: usize,
    }
    let owner = Arc::new(Mutex::new(Owner::default()));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let (owner_bg, stop_bg) = (owner.clone(), stop.clone());
    let server = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            let (mut conn, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            conn.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let path = first.split_whitespace().nth(1).unwrap_or("");
            let mut size = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = n.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let mut st = owner_bg.lock().unwrap();
            let result = match path.split('?').next().unwrap_or("") {
                "/control/status" => {
                    json!({"state":"ok","auth_state":"authenticated","pinned_send":true,
                    "account":{"account_id":"review-account","id":if st.wrong_user{"other-user"}else{"review-user"}}})
                }
                "/control/send" => {
                    assert_eq!(body["expected_account_id"], "review-account");
                    assert_eq!(body["expected_user_id"], "review-user");
                    assert!(!st.wrong_user, "wrong user must not reach send");
                    assert_eq!(body["project_id"], "review-project");
                    assert_eq!(body["model"], "fixture-reasoner");
                    assert_eq!(body["reasoning_effort"], "max");
                    assert_eq!(body["strict_project"], true);
                    let lane = body["lane_id"].as_str().unwrap().to_owned();
                    assert!(!st.receipts.contains_key(&lane), "duplicate model effect");
                    let prompt = body["prompt"].as_str().unwrap().to_owned();
                    let n = st.sends.len() + 1;
                    let chat = body["chat_id"]
                        .as_str()
                        .unwrap_or("review-session")
                        .to_owned();
                    assert_eq!(body["preserve_selection"], n > 1);
                    assert_eq!(
                        body["chat_id"].as_str(),
                        (n > 1).then_some("review-session")
                    );
                    let challenge = |prompt: &str| {
                        prompt
                            .rsplit_once("\"challenge\":\"")
                            .unwrap()
                            .1
                            .split('"')
                            .next()
                            .unwrap()
                            .to_owned()
                    };
                    let challenge = if st.stale_challenge {
                        challenge(&st.sends[0].2)
                    } else {
                        challenge(&prompt)
                    };
                    let verdict = if n == 1 { "fail" } else { "pass" };
                    let answer = json!({"challenge":challenge,"verdict":verdict,
                        "evidence_refs":["source.txt:1","shell/W1.exit.json"],
                        "blocking_issues":if n==1 {vec!["fixture regression"]} else {vec![]}})
                    .to_string();
                    let receipt = json!({"state":"settled","lane_id":lane,"chat_id":chat,"generating":false,
                        "selection_durable":true,"native_disposition_durable":true,"assistant_text":answer,
                        "selection":{"scope":"wire_only","picker_verified":false,"account_id":"review-account",
                            "user_id":"review-user","project_id":"review-project","catalog_scope":"gizmo",
                            "model":"fixture-reasoner","thinking_effort":"max"}});
                    st.sends.push((lane.clone(), chat, prompt));
                    st.receipts.insert(lane, receipt.clone());
                    if st.lose_reply {
                        st.lose_reply = false;
                        continue;
                    }
                    let mut running = receipt;
                    running["state"] = json!("in_progress");
                    running["generating"] = json!(true);
                    running
                }
                "/control/observe" => {
                    if let Some(lane) = body["lane_id"].as_str() {
                        let mut receipt = st
                            .receipts
                            .get(lane)
                            .cloned()
                            .unwrap_or(json!({"state":"not_found","lane_id":lane}));
                        if !st.complete && receipt["state"] == "settled" {
                            receipt["state"] = json!("in_progress");
                            receipt["generating"] = json!(true);
                        }
                        receipt
                    } else {
                        json!({"state":"settled","chat_id":body["chat_id"],"generating":false,
                            "ready_for_send":true,"remote_stream_status":"COMPLETE"})
                    }
                }
                path if path.ends_with("/rename") => {
                    let chat = path
                        .strip_prefix("/control/chats/")
                        .unwrap()
                        .strip_suffix("/rename")
                        .unwrap();
                    match st.title_wire.admission(chat, &body) {
                        Err(reply) => reply,
                        Ok(body) => {
                            assert_eq!(body["expected_account_id"], "review-account");
                            assert_eq!(body["expected_user_id"], "review-user");
                            assert_eq!(body["expected_project_id"], "review-project");
                            let reply = if st.wrong_user {
                                st.rejected_title_attempts += 1;
                                json!({"state":"error","error":"rename_identity_unconfirmed"})
                            } else {
                                let desired = body["title"].as_str().unwrap().to_owned();
                                let changed = st.titles.get(chat) != Some(&desired);
                                if changed {
                                    st.title_writes += 1;
                                    st.titles.insert(chat.to_owned(), desired.clone());
                                }
                                json!({"state":"ok","title":desired,"changed":changed,"title_verified":true,"identity_verified":true,"account_id":"review-account","user_id":"review-user","gizmo_id":"review-project"})
                            };
                            st.title_wire.settle(chat, &body, reply)
                        }
                    }
                }
                path if path.starts_with("/control/chats/") => {
                    let chat = path.strip_prefix("/control/chats/").unwrap();
                    assert!(first.contains("expected_account_id=review-account"));
                    assert!(first.contains("expected_user_id=review-user"));
                    if st.wrong_user {
                        let raw =
                            json!({"state":"error","error":"pinned_read_identity_unconfirmed"})
                                .to_string();
                        write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                        continue;
                    }
                    let messages: Vec<_> = st
                        .sends
                        .iter()
                        .filter(|(_, cid, _)| cid == chat)
                        .map(|(_, _, prompt)| json!({"role":"user","text":prompt}))
                        .collect();
                    json!({"state":"ok","chat_id":chat,
                        "gizmo_id":if chat=="wrong-project" {"other-project"} else {"review-project"},
                        "messages":messages,"identity_verified":true,
                        "account_id":"review-account","user_id":"review-user"})
                }
                _ => json!({"state":"error","error":"unexpected_fixture_request"}),
            };
            let raw = result.to_string();
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                raw.len()
            )
            .unwrap();
        }
    });
    let state = root.join("state");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", root.join("receipts"))
            .env("CHATGPT_PROVIDER_URL", format!("http://{addr}"))
            .env("CHATGPT_PROVIDER_TOKEN_FILE", &token)
            .env("ORCH_NOTIFY_CMD", "true")
            .env("ORCH_MCP_SHORT_WAIT_MS", "0");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let tick = || {
        let result = command().arg("tick").output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    let created=mcp.call("orch_work",json!({"action":"create","call_id":"review-work","tier":"direct",
        "title":"Review scope","goal":"Inspect real receipts","verification_policy":"independent_review",
        "project_id":"review-project","delivery_mode":"notify_only"}));
    let wid = created["work_id"].as_str().unwrap();
    let read = |mcp: &mut Mcp| {
        mcp.call("orch_works", json!({"action":"read","work_id":wid}))["work"].clone()
    };
    let worker=mcp.call("orch_dispatch",json!({"action":"register_worker","call_id":"worker",
        "work_id":wid,"backend":"shell","command":"printf 'receipt-fixture\\n'","cwd":repo,"read_only":true}));
    assert_eq!(worker["state"], "ok", "{worker}");
    wait_for(|| {
        tick();
        (read(&mut mcp)["participants"][0]["state"] == "completed").then_some(())
    });
    let wrong = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"wrong-project",
        "work_id":wid,"backend":"chatgpt","ref_id":"wrong-project"}),
    );
    assert_eq!(wrong["error"], "session_binding_unconfirmed", "{wrong}");
    let scope = json!({"workspace":repo,"participants":["W1"]});
    let first = mcp.call(
        "orch_dispatch",
        json!({"action":"register_verifier","call_id":"review1","work_id":wid,
        "backend":"chatgpt","prompt":"Inspect receipt and source","read_only":true,
        "model":"fixture-reasoner","reasoning_effort":"max","review_scope":scope}),
    );
    assert_eq!(first["state"], "ok", "{first}");
    assert_eq!(first["participant"]["participant_id"], "V1");
    let title = first["session_title"].clone();
    let premature=mcp.call("orch_call",json!({"action":"rename_session","arguments":{"call_id":"active-verifier-title","backend":"chatgpt","ref_id":"review-session","title":"Must not race original turn"}}));
    assert_eq!(premature["error"], "rename_failed", "{premature}");
    assert_eq!(premature["detail"], "session_title_owner_unconfirmed");
    assert_eq!(owner.lock().unwrap().title_writes, 0);
    let reuse = |id: &str, call: &str| {
        json!({"action":"register_verifier","call_id":call,
        "work_id":wid,"backend":"chatgpt","reuse_verifier":id,
        "prompt":"Inspect current source and receipts again","read_only":true,"review_scope":scope})
    };
    let busy = mcp.call("orch_dispatch", reuse("V1", "busy"));
    assert_eq!(busy["error"], "invalid_verifier_reuse", "{busy}");
    let duplicate = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"duplicate",
        "work_id":wid,"backend":"chatgpt","ref_id":"review-session"}),
    );
    assert_eq!(
        duplicate["error"], "session_binding_conflict",
        "{duplicate}"
    );
    // A separate compiled MCP process cannot appropriate the same
    // managed session, even as a user notification route.
    let mut other = Mcp::start(&mut command());
    let other_work = other.call(
        "orch_work",
        json!({
            "action":"create","call_id":"cross-claim-work","tier":"direct",
            "title":"Competing binding","goal":"Reject duplicate ownership",
            "project_id":"review-project","delivery_mode":"notify_only"
        }),
    );
    assert_eq!(other_work["state"], "ok", "{other_work}");
    let other_id = other_work["work_id"].as_str().unwrap();
    for action in ["register_worker", "register_verifier"] {
        let rejected = other.call(
            "orch_dispatch",
            json!({
                "action":action,"call_id":format!("cross-claim-{action}"),
                "work_id":other_id,"backend":"chatgpt","ref_id":"review-session"
            }),
        );
        assert_eq!(rejected["error"], "session_binding_conflict", "{rejected}");
    }
    let promoted = other.call(
        "orch_work",
        json!({
            "action":"promote","call_id":"cross-claim-lead","work_id":other_id,
            "lead_kind":"chatgpt","lead_ref_id":"review-session"
        }),
    );
    assert_eq!(promoted["error"], "session_binding_conflict", "{promoted}");
    let rebound = other.call(
        "orch_work",
        json!({
            "action":"rebind_front","call_id":"cross-claim-front","work_id":other_id,
            "front_chat_id":"review-session"
        }),
    );
    assert_eq!(rebound["error"], "session_binding_conflict", "{rebound}");
    let front = other.call(
        "orch_work",
        json!({
            "action":"create","call_id":"cross-claim-create-front","tier":"direct",
            "title":"Conflicting front","goal":"Reject before naming",
            "project_id":"review-project","front_chat_id":"review-session",
            "delivery_mode":"notify_only"
        }),
    );
    assert_eq!(front["error"], "session_binding_conflict", "{front}");
    let other_read = other.call("orch_works", json!({"action":"read","work_id":other_id}));
    assert!(other_read["work"]["participants"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(other_read["work"]["lead"].is_null());
    assert!(other_read["work"]["pending_lead"].is_null());
    assert!(other_read["work"]["front"]["latest_chat_id"].is_null());
    assert_eq!(owner.lock().unwrap().sends.len(), 1);
    assert_eq!(owner.lock().unwrap().title_writes, 0);
    // An unrelated worker settlement does not invalidate this scoped
    // review's subject (it does not change the actual Git workspace).
    let unrelated = mcp.call(
        "orch_dispatch",
        json!({"action":"register_worker","call_id":"unrelated",
        "work_id":wid,"backend":"shell","command":"true","cwd":repo,"read_only":true}),
    );
    assert_eq!(unrelated["state"], "ok", "{unrelated}");
    wait_for(|| {
        tick();
        (read(&mut mcp)["participants"][2]["state"] == "completed").then_some(())
    });
    {
        let mut st = owner.lock().unwrap();
        st.complete = true;
        st.wrong_user = true;
    }
    tick();
    let settled = read(&mut mcp);
    assert_eq!(settled["account_user_id"], "review-user");
    assert_eq!(owner.lock().unwrap().title_writes, 0);
    assert_eq!(owner.lock().unwrap().rejected_title_attempts, 1);
    let wrong_user = mcp.call("orch_dispatch", reuse("V1", "wrong-user-reuse"));
    assert_eq!(
        wrong_user["error"], "verifier_reuse_unconfirmed",
        "{wrong_user}"
    );
    assert_eq!(owner.lock().unwrap().sends.len(), 1);
    // The original registration is immutable while its pending title is
    // blocked. Restore only the disposable fixture's account and deadline.
    owner.lock().unwrap().wrong_user = false;
    {
        let path = state.join("jobs").join(wid).join("work.json");
        let mut persisted: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        persisted["pending_session_titles"][0]["next_attempt_unix"] = json!(0);
        fs::write(&path, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();
    }
    tick();
    assert_eq!(owner.lock().unwrap().title_writes, 1);
    assert_eq!(settled["schema"], "termux-orch-work-v2");
    assert_eq!(settled["state"], "running", "{settled}");
    assert_eq!(
        settled["participants"][1]["verification"]["verdict"],
        "fail"
    );
    assert_eq!(
        settled["participants"][1]["verification"]["subject"],
        settled["participants"][1]["verification"]["settled_subject"]
    );
    assert!(
        settled["verification_dispositions"].is_null()
            || settled["verification_dispositions"]
                .as_array()
                .is_some_and(Vec::is_empty)
    );
    let blocked = mcp.call(
        "orch_report",
        json!({"action":"complete","call_id":"not-final",
        "work_id":wid,"summary":"Advisory result is not final approval","flush_now":false}),
    );
    assert_eq!(blocked["error"], "verification_required", "{blocked}");
    // A lost HTTP response after the new effect is reconciled by exact lane
    // and pinned original marker, never by resending the prompt.
    owner.lock().unwrap().lose_reply = true;
    let req = reuse("V1", "review2");
    let pending = mcp.call("orch_dispatch", req.clone());
    assert_eq!(pending["state"], "pending", "{pending}");
    assert_eq!(pending["participant"]["session_origin"], "V1");
    assert_eq!(
        mcp.call("orch_dispatch", req)["participant"],
        pending["participant"]
    );
    tick();
    let second = read(&mut mcp);
    assert_eq!(second["participants"][3]["participant_id"], "V2");
    assert_eq!(second["participants"][3]["ref_id"], "review-session");
    assert_eq!(
        second["participants"][3]["verification"]["verdict"], "pass",
        "{second}"
    );
    assert_ne!(
        second["participants"][3]["verification"]["challenge"],
        settled["participants"][1]["verification"]["challenge"]
    );
    let old = mcp.call("orch_dispatch", reuse("V1", "old-review"));
    assert_eq!(old["error"], "invalid_verifier_reuse", "{old}");
    // Stale challenge must not pass even if the workspace is unchanged.
    owner.lock().unwrap().stale_challenge = true;
    let third = mcp.call("orch_dispatch", reuse("V2", "review3"));
    assert_eq!(third["state"], "ok", "{third}");
    assert_eq!(third["session_title"], title);
    tick();
    assert_eq!(
        read(&mut mcp)["participants"][4]["verification"]["verdict"],
        "inconclusive"
    );
    owner.lock().unwrap().stale_challenge = false;
    // A valid new challenge is also insufficient after the reviewed source changes.
    let fourth = mcp.call("orch_dispatch", reuse("V3", "review4"));
    assert_eq!(fourth["state"], "ok", "{fourth}");
    fs::write(repo.join("source.txt"), "changed\n").unwrap();
    tick();
    let final_state = read(&mut mcp);
    assert_eq!(final_state["state"], "running");
    assert_eq!(
        final_state["participants"][5]["verification"]["verdict"],
        "inconclusive"
    );
    assert_ne!(
        final_state["participants"][5]["verification"]["subject"],
        final_state["participants"][5]["verification"]["settled_subject"]
    );
    // The actual bounded owner output, not only the display summary,
    // participates in the scoped subject.
    let fifth = mcp.call("orch_dispatch", reuse("V4", "review5"));
    assert_eq!(fifth["state"], "ok", "{fifth}");
    let output = state.join("jobs").join(wid).join("shell/W1.output.log");
    let original = fs::read(&output).unwrap();
    fs::write(&output, b"changed receipt bytes").unwrap();
    tick();
    let stale = read(&mut mcp);
    assert_eq!(
        stale["participants"][6]["verification"]["verdict"],
        "inconclusive"
    );
    assert_ne!(
        stale["participants"][6]["verification"]["subject"],
        stale["participants"][6]["verification"]["settled_subject"]
    );
    fs::write(&output, original).unwrap();
    let inbox = mcp.call(
        "orch_works",
        json!({"action":"inbox","work_id":wid,"after_seq":0,"limit":100}),
    );
    let events = inbox["events"].as_array().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "verifier.registered")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "verifier.assigned")
            .count(),
        4
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "session.title_verified")
            .count(),
        1
    );
    assert!(!events.iter().any(|e| e["kind"] == "plan.finished"));
    assert_eq!(owner.lock().unwrap().sends.len(), 5);
    assert_eq!(owner.lock().unwrap().title_writes, 1);
    let blocked = mcp.call(
        "orch_report",
        json!({"action":"complete","call_id":"still-not-final",
        "work_id":wid,"summary":"Scoped PASS cannot complete Work","flush_now":false}),
    );
    assert_eq!(blocked["error"], "verification_required", "{blocked}");
    // A separate current final subject and challenge on the independent
    // session can satisfy the ordinary Work gate; advisory PASS alone cannot.
    let mut final_req = reuse("V5", "review-final");
    final_req.as_object_mut().unwrap().remove("review_scope");
    final_req["cwd"] = json!(repo);
    let final_review = mcp.call("orch_dispatch", final_req);
    assert_eq!(final_review["state"], "ok", "{final_review}");
    assert!(final_review["participant"]["verification"]["scope"].is_null());
    tick();
    let final_state = read(&mut mcp);
    assert_eq!(
        final_state["participants"][7]["verification"]["verdict"],
        "pass"
    );
    assert_eq!(final_state["review_cwd"], json!(repo));
    let done = mcp.call(
        "orch_report",
        json!({"action":"complete","call_id":"final-pass",
        "work_id":wid,"summary":"Independent final check","flush_now":false}),
    );
    assert_eq!(done["state"], "ok", "{done}");
    assert_eq!(done["work_state"], "completed", "{done}");
    let retired = other.call(
        "orch_dispatch",
        json!({
            "action":"register_verifier","call_id":"cross-claim-settled",
            "work_id":other_id,"backend":"chatgpt","ref_id":"review-session"
        }),
    );
    assert_eq!(retired["error"], "session_binding_conflict", "{retired}");
    drop(other);
    assert_eq!(owner.lock().unwrap().sends.len(), 6);
    assert_eq!(owner.lock().unwrap().title_writes, 1);
    drop(mcp);
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn exact_capacity_refusal_can_retry_after_original_worker_settles() {
    use mcp_kit::sha256_hex;
    let root = tmp_dir("orch-capacity");
    let state = root.join("state");
    let receipts = root.join("receipts");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", &receipts)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_CODEX_SOCKET", root.join("unused.sock"));
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let work = mcp.call(
        "orch_work",
        json!({"action":"create","call_id":"capacity-create",
        "title":"Capacity fixture","goal":"Only one admission","max_concurrent_workers":1,
        "delivery_mode":"notify_only"}),
    );
    let wid = work["work_id"].as_str().unwrap();
    let request = |id: &str, script: &str| {
        json!({"action":"register_worker","call_id":id,
        "work_id":wid,"backend":"shell","cwd":root,"command":script})
    };
    let first = mcp.call("orch_dispatch", request("first", "printf first"));
    assert_eq!(first["state"], "ok", "{first}");
    let args = request("capacity-retry", "printf x >> runs");
    let blocked = mcp.call("orch_dispatch", args.clone());
    assert_eq!(blocked["state"], "rejected", "{blocked}");
    assert_eq!(blocked["error"], "max_concurrent_workers_reached");
    assert_eq!(blocked["executed"], false);
    let path = receipts.join(format!("{}.json", sha256_hex(b"capacity-retry")));
    let released = json_file(&path).unwrap();
    assert_eq!(released["state"], "released");
    assert_eq!(released["claim_generation"], 1);
    let conflict = request("capacity-retry", "printf wrong >> runs");
    assert_eq!(
        mcp.call("orch_dispatch", conflict.clone())["error"],
        "orch_call_id_payload_conflict"
    );
    assert_eq!(
        wait_for(|| json_file(&state.join("jobs").join(wid).join("shell/W1.exit.json")))
            ["exit_code"],
        0
    );
    assert!(command().arg("tick").output().unwrap().status.success());
    let before = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    assert_eq!(before["work"]["participants"].as_array().unwrap().len(), 1);
    assert_eq!(before["work"]["participants"][0]["state"], "completed");
    drop(mcp);
    let mut mcp = Mcp::start(&mut command());
    let admitted = mcp.call("orch_dispatch", args.clone());
    assert_eq!(admitted["state"], "ok", "{admitted}");
    assert_eq!(admitted["participant"]["participant_id"], "W2");
    let settled = json_file(&path).unwrap();
    assert_eq!(settled["state"], "settled");
    assert_eq!(settled["fingerprint"], released["fingerprint"]);
    assert_eq!(settled["claim_generation"], 2);
    assert_ne!(settled["claim_token"], released["claim_token"]);
    assert_eq!(
        mcp.call("orch_dispatch", conflict)["error"],
        "orch_call_id_payload_conflict"
    );
    assert_eq!(
        wait_for(|| json_file(&state.join("jobs").join(wid).join("shell/W2.exit.json")))
            ["exit_code"],
        0
    );
    assert!(command().arg("tick").output().unwrap().status.success());
    let replay = mcp.call("orch_dispatch", args);
    assert_eq!(replay["replayed_from_receipt"], true);
    assert_eq!(replay["participant"]["participant_id"], "W2");
    let after = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    assert_eq!(after["work"]["participants"].as_array().unwrap().len(), 2);
    assert_eq!(after["work"]["participants"][1]["state"], "completed");
    assert_eq!(fs::read_to_string(root.join("runs")).unwrap(), "x");
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn ambiguous_orch_mutations_and_legacy_dispositions_are_not_terminal() {
    use mcp_kit::{sha256_hex, ReceiptClaim, ReceiptStore};
    use std::os::unix::fs::OpenOptionsExt;
    let root = tmp_dir("orch-uncertain");
    let state = root.join("state");
    let rcpt = root.join("receipts");
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", &rcpt)
            .env("CHATGPT_PROVIDER_URL", "http://127.0.0.1:1")
            .env("ORCH_CODEX_SOCKET", root.join("unused.sock"));
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let create = |mcp: &mut Mcp, id: &str| {
        mcp.call(
            "orch_work",
            json!({"action":"create","call_id":id,
            "title":"Uncertainty fixture","goal":"Original","delivery_mode":"notify_only"}),
        )["work_id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let wid = create(&mut mcp, "fixture-create");
    let worker = |id: &str| {
        json!({"action":"register_worker","call_id":id,
        "work_id":wid,"backend":"shell","cwd":root,"command":"printf wrong >> runs"})
    };
    let store = ReceiptStore::open(
        rcpt.clone(),
        "termux-orch-mcp-receipt",
        "orch_call_id_payload_conflict",
    )
    .unwrap();
    let mut original: Vec<(&str, Value, PathBuf, Vec<u8>, &str)> = Vec::new();
    // A real post-reservation Shell failure, before the detached writer
    // can start. Only the original participant may be reconciled.
    let shell = state.join("jobs").join(&wid).join("shell");
    if shell.is_dir() {
        fs::remove_dir(&shell).unwrap();
    }
    fs::write(&shell, b"not a directory").unwrap();
    let args = worker("spawn-fault");
    let fault = mcp.call("orch_dispatch", args.clone());
    assert_eq!(fault["state"], "delivery_unknown", "{fault}");
    assert_eq!(fault["error"], "shell_spawn_failed");
    assert_eq!(fault["participant"]["participant_id"], "W1");
    assert_eq!(fault["work_id"], wid);
    let path = store.receipt_path("spawn-fault");
    let record = json_file(&path).unwrap();
    assert_eq!(record["state"], "pending");
    original.push((
        "orch_dispatch",
        args,
        path.clone(),
        fs::read(&path).unwrap(),
        "shell_spawn_failed",
    ));
    fs::remove_file(shell).unwrap();
    assert!(!root.join("runs").exists());

    // Real event write failures after new mutation intent, using an
    // isolated Work with no previous participant settlement to recover.
    let event_wid = create(&mut mcp, "event-create");
    let events = state.join("jobs").join(&event_wid).join("events.jsonl");
    let saved = events.with_extension("saved");
    fs::rename(&events, &saved).unwrap();
    fs::create_dir(&events).unwrap();
    for (tool, args) in [
        (
            "orch_work",
            json!({"action":"update_scope","call_id":"scope-fault","work_id":event_wid,"goal":"Must not be applied"}),
        ),
        (
            "orch_report",
            json!({"action":"milestone","call_id":"report-fault","work_id":event_wid,"summary":"Must not be delivered","flush_now":false}),
        ),
    ] {
        let outcome = mcp.call(tool, args.clone());
        assert_eq!(outcome["state"], "delivery_unknown", "{outcome}");
        assert_eq!(outcome["error"], "ledger_event_write_failed");
        let path = store.receipt_path(args["call_id"].as_str().unwrap());
        assert_eq!(json_file(&path).unwrap()["state"], "pending");
        original.push((
            tool,
            args,
            path.clone(),
            fs::read(&path).unwrap(),
            "ledger_event_write_failed",
        ));
    }
    fs::remove_dir(&events).unwrap();
    fs::rename(saved, events).unwrap();

    // Original legacy envelope and exact pre-repair v2 envelope, including
    // a migration failure that originally carried no Work/action identity.
    for (id, tool, args, error, legacy) in [
        (
            "legacy-dispatch",
            "orch_dispatch",
            worker("legacy-dispatch"),
            "dispatch_confirmation_pending",
            true,
        ),
        (
            "legacy-settlement",
            "orch_dispatch",
            worker("legacy-settlement"),
            "participant_settlement_pending",
            true,
        ),
        (
            "v2-dispatch",
            "orch_dispatch",
            worker("v2-dispatch"),
            "dispatch_confirmation_pending",
            false,
        ),
        (
            "legacy-migrate",
            "orch_work",
            json!({"action":"migrate_account","call_id":"legacy-migrate",
            "work_id":wid,"legacy_user_id":"user-old","native_account_id":"account-new",
            "front_chat_id":"fixture-front","front_marker":"fixture-marker","reason":"fixture"}),
            "legacy_project_binding_failed",
            true,
        ),
        (
            "v2-migrate",
            "orch_work",
            json!({"action":"migrate_account","call_id":"v2-migrate",
            "work_id":wid,"legacy_user_id":"user-old","native_account_id":"account-new",
            "front_chat_id":"fixture-front","front_marker":"fixture-marker","reason":"fixture"}),
            "ledger_write_failed",
            false,
        ),
    ] {
        let op = format!("{tool}:{}", args["action"].as_str().unwrap());
        let fp = sha256_hex(json!([op, args]).to_string().as_bytes());
        let outcome =
            json!({"state":"rejected","error":error,"detail":"original fixture uncertainty"});
        let path = store.receipt_path(id);
        if legacy {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            write!(file,"{}",json!({"schema":"termux-orch-mcp-receipt","fingerprint":fp,"state":"settled","outcome":outcome})).unwrap();
            file.sync_all().unwrap();
        } else {
            let ReceiptClaim::Acquired(t) = store.claim(id, &fp, &[&fp]) else {
                panic!("fixture claim");
            };
            store.commit(&t, &outcome).unwrap();
        }
        original.push((tool, args, path.clone(), fs::read(&path).unwrap(), error));
    }
    // Preserve existing explicit-pending semantics while forcing 512
    // terminal records out through the actual configured store adapter.
    let pending_args = json!({"action":"complete","call_id":"legacy-review","work_id":event_wid,
        "summary":"fixture","flush_now":false});
    let pending_path = store.receipt_path("legacy-review");
    let fp = sha256_hex(
        json!(["orch_report:complete", pending_args])
            .to_string()
            .as_bytes(),
    );
    let pending = json!({"state":"pending","error":"verification_required","work_id":event_wid});
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&pending_path)
        .unwrap();
    write!(f,"{}",json!({"schema":"termux-orch-mcp-receipt","fingerprint":fp,"state":"settled","outcome":pending})).unwrap();
    f.sync_all().unwrap();
    drop(f);
    let pending_bytes = fs::read(&pending_path).unwrap();
    let terminal_args = json!({"action":"update_scope","call_id":"old-terminal","work_id":event_wid,"goal":"Original"});
    assert_eq!(mcp.call("orch_work", terminal_args.clone())["state"], "ok");
    let age = |path: &std::path::Path| {
        fs::File::open(path)
            .unwrap()
            .set_times(
                fs::FileTimes::new().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap()
    };
    age(&store.receipt_path("old-terminal"));
    age(&pending_path);
    for (_, _, path, _, _) in &original {
        age(path);
    }
    for n in 0..512 {
        let id = format!("fixture-terminal-{n}");
        let ReceiptClaim::Acquired(t) = store.claim(&id, "fp", &["fp"]) else {
            panic!("fixture claim");
        };
        store.commit(&t, &json!({"state":"ok"})).unwrap();
    }
    assert_eq!(
        mcp.call(
            "orch_work",
            json!({"action":"update_scope","call_id":"retention-trigger",
        "work_id":event_wid,"goal":"Original"})
        )["state"],
        "ok"
    );
    drop(mcp);
    let mut mcp = Mcp::start(&mut command());
    for (tool, args, path, bytes, error) in original {
        let outcome = mcp.call(tool, args.clone());
        assert_eq!(outcome["state"], "delivery_unknown", "{outcome}");
        assert_eq!(outcome["error"], error);
        assert_eq!(outcome["replayed_from_receipt"], true);
        assert_eq!(outcome["replay_safe"], false);
        let mut changed = args.clone();
        changed["work_id"] = json!(event_wid);
        if args["work_id"] == event_wid {
            changed["work_id"] = json!(wid);
        }
        assert_eq!(
            mcp.call(tool, changed)["error"],
            "orch_call_id_payload_conflict"
        );
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    let replay = mcp.call("orch_report", pending_args);
    assert_eq!(replay["state"], "pending");
    assert_eq!(replay["replayed_from_receipt"], true);
    assert_eq!(fs::read(pending_path).unwrap(), pending_bytes);
    assert_eq!(
        mcp.call("orch_work", terminal_args)["error"],
        "receipt_expired"
    );
    let work = mcp.call("orch_works", json!({"action":"read","work_id":wid}));
    assert_eq!(work["work"]["participants"].as_array().unwrap().len(), 1);
    let work = mcp.call("orch_works", json!({"action":"read","work_id":event_wid}));
    assert_eq!(work["work"]["goal"], "Original");
    assert!(!root.join("runs").exists());
    drop(mcp);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn actual_model_dispatch_and_settlement_write_faults_retain_original_identity() {
    fn confirmed_claim_fault(state: &std::path::Path) -> std::path::PathBuf {
        state.join("session-metadata-locks").join(format!(
            "{}.pending.json",
            sha256_hex(json!(["chatgpt", "confirmed-chat"]).to_string().as_bytes())
        ))
    }

    use mcp_kit::sha256_hex;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };
    let root = tmp_dir("orch-owner-fault");
    let state = root.join("state");
    let rcpt = root.join("receipts");
    let token = root.join("control.token");
    fs::write(&token, "f".repeat(64)).unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let sends = Arc::new(AtomicUsize::new(0));
    let (stop_bg, sends_bg, state_bg) = (stop.clone(), sends.clone(), state.clone());
    let server = std::thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            let (mut conn, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            conn.set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut size = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = n.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let result = match first
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .split('?')
                .next()
                .unwrap_or("")
            {
                "/control/status" => {
                    json!({"state":"ok","auth_state":"authenticated","pinned_send":true,
                    "account":{"account_id":"fault-account","id":"fault-user"}})
                }
                "/control/send" => {
                    assert_eq!(body["expected_account_id"], "fault-account");
                    assert_eq!(body["expected_user_id"], "fault-user");
                    let prompt = body["prompt"].as_str().unwrap();
                    let confirmed = prompt.contains("confirmation-fault");
                    assert!(confirmed || prompt.contains("settlement-fault"), "{prompt}");
                    sends_bg.fetch_add(1, Ordering::AcqRel);
                    let create_id = if confirmed {
                        "confirmation-create"
                    } else {
                        "settlement-create"
                    };
                    let wid = format!("work_{}", &sha256_hex(create_id.as_bytes())[..32]);
                    let work = state_bg.join("jobs").join(wid).join("work.json");
                    let persisted = json_file(&work).unwrap();
                    let participant = &persisted["participants"][0];
                    assert_eq!(participant["dispatch_id"], body["lane_id"]);
                    assert_eq!(participant["state"], "dispatching");
                    // The confirmation must pass the read-only inventory
                    // check, then fail the new session claim at durable save.
                    // The settlement instead fails its final snapshot save.
                    if confirmed {
                        let fault = confirmed_claim_fault(&state_bg);
                        fs::create_dir_all(fault.parent().unwrap()).unwrap();
                        fs::set_permissions(
                            fault.parent().unwrap(),
                            fs::Permissions::from_mode(0o700),
                        )
                        .unwrap();
                        fs::create_dir(&fault).unwrap();
                        fs::set_permissions(&fault, fs::Permissions::from_mode(0o700)).unwrap();
                        json!({"state":"settled","lane_id":body["lane_id"],"chat_id":"confirmed-chat",
                            "generating":false,"native_disposition_durable":true,"selection_durable":true,
                            "selection":{"scope":"wire_only","picker_verified":false,"account_id":"fault-account",
                                "user_id":"fault-user","project_id":null,"catalog_scope":"chat",
                                "model":"fixture-reasoner","thinking_effort":null}})
                    } else {
                        fs::rename(&work, work.with_extension("saved")).unwrap();
                        fs::create_dir(&work).unwrap();
                        json!({"state":"error","error":"generation_already_active","pre_dispatch":true,
                            "native_pre_dispatch_durable":true,"generating":false,"lane_id":body["lane_id"],
                            "chat_id":null,"project_id":null,"strict_project":true,
                            "expected_account_id":"fault-account","expected_user_id":"fault-user"})
                    }
                }
                _ => json!({"state":"error","error":"fixture_no_other_effect"}),
            };
            let raw = result.to_string();
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                raw.len()
            )
            .unwrap();
        }
    });
    let command = || {
        let mut cmd = Command::new(bin_path());
        cmd.env("ORCH_STATE_DIR", &state)
            .env("ORCH_RECEIPT_DIR", &rcpt)
            .env("CHATGPT_PROVIDER_URL", format!("http://{addr}"))
            .env("CHATGPT_PROVIDER_TOKEN_FILE", &token)
            .env("ORCH_CODEX_SOCKET", root.join("unused.sock"))
            .env("ORCH_MAX_CONCURRENT_CHATGPT", "5");
        cmd
    };
    let mut mcp = Mcp::start(&mut command());
    let mut originals = Vec::new();
    for (create_id, call_id, prompt, expected) in [
        (
            "confirmation-create",
            "confirmation-dispatch",
            "confirmation-fault",
            "dispatch_confirmation_pending",
        ),
        (
            "settlement-create",
            "settlement-dispatch",
            "settlement-fault",
            "participant_settlement_pending",
        ),
    ] {
        let created=mcp.call("orch_work",json!({"action":"create","call_id":create_id,
            "title":"Owner write fault fixture","goal":"Preserve the original owner","delivery_mode":"notify_only"}));
        let wid = created["work_id"].as_str().unwrap();
        let args = json!({"action":"register_worker","call_id":call_id,"work_id":wid,
            "backend":"chatgpt","prompt":prompt,"model":"fixture-reasoner"});
        let result = mcp.call("orch_dispatch", args.clone());
        if expected == "dispatch_confirmation_pending" {
            fs::remove_dir(confirmed_claim_fault(&state)).unwrap();
        } else {
            let work = state.join("jobs").join(wid).join("work.json");
            fs::remove_dir(&work).unwrap();
            fs::rename(work.with_extension("saved"), work).unwrap();
        }
        assert_eq!(result["state"], "delivery_unknown", "{result}");
        assert_eq!(result["error"], expected, "{result}");
        assert_eq!(result["participant"]["participant_id"], "W1");
        assert_eq!(result["work_id"], wid);
        assert_eq!(result["replay_safe"], false);
        if expected == "dispatch_confirmation_pending" {
            assert_eq!(result["participant"]["ref_id"], "confirmed-chat");
        } else {
            assert_eq!(
                result["owner_observation"]["error"],
                "generation_already_active"
            );
            assert_eq!(
                result["owner_observation"]["lane_id"],
                result["participant"]["dispatch_id"]
            );
        }
        let path = rcpt.join(format!("{}.json", sha256_hex(call_id.as_bytes())));
        let record = json_file(&path).unwrap();
        assert_eq!(record["state"], "pending");
        assert_eq!(
            record["outcome"]["participant"]["dispatch_id"],
            result["participant"]["dispatch_id"]
        );
        originals.push((args, path.clone(), fs::read(&path).unwrap(), expected));
    }
    drop(mcp);
    let mut mcp = Mcp::start(&mut command());
    for (args, path, bytes, expected) in originals {
        let result = mcp.call("orch_dispatch", args.clone());
        assert_eq!(result["state"], "delivery_unknown", "{result}");
        assert_eq!(result["error"], expected);
        assert_eq!(result["replayed_from_receipt"], true);
        assert_eq!(fs::read(path).unwrap(), bytes);
        let work = mcp.call(
            "orch_works",
            json!({"action":"read","work_id":args["work_id"]}),
        );
        assert_eq!(work["work"]["participants"].as_array().unwrap().len(), 1);
    }
    assert_eq!(sends.load(Ordering::Acquire), 2);
    drop(mcp);
    stop.store(true, Ordering::Release);
    server.join().unwrap();
    fs::remove_dir_all(root).unwrap();
}
