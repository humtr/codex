use serde_json::{json, Value};
use std::fs::{self, DirBuilder};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_termux-codex-mcp"))
}

fn temp_dir(prefix: &str) -> PathBuf {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{ns}", std::process::id()));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    dir
}

#[test]
fn end_to_end_stdio_bridge_one_shot_turn_replay_steer_interrupt_and_extensions() {
    let root = temp_dir("ce");
    let home = root.join("home");
    let tmp = root.join("tmp");
    let rcpt = root.join("rcpt");
    let codex_home = home.join(".codex");
    fs::create_dir_all(codex_home.join("app-server-control")).unwrap();
    fs::create_dir_all(&tmp).unwrap();
    DirBuilder::new().mode(0o700).create(&rcpt).unwrap();

    let sock_path = tmp.join("mock-codex.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    std::os::unix::fs::symlink(
        "/proc/self/fd/35/mock-codex.sock",
        codex_home.join("app-server-control/app-server-control.sock"),
    )
    .unwrap();

    let turn_start_count = Arc::new(AtomicUsize::new(0));
    let turn_count_srv = Arc::clone(&turn_start_count);

    let reported_home = fs::canonicalize(&codex_home).unwrap();
    // Mock official app-server daemon handling multiple sequential connections!
    let server = thread::spawn(move || {
        let mut active_steer_phase = false;
        for conn in listener.incoming().take(11) {
            let stream = conn.unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut key = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                        key = v.trim().to_owned();
                    }
                }
            }
            let accept = ws_accept(&key);
            write!(
                writer,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .unwrap();
            writer.flush().unwrap();

            while let Some(msg) = read_ws_json(&mut reader) {
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);
                let resp = match method {
                    "initialize" => Some(
                        json!({"id": id, "result": {"userAgent": "mock/0.171.0", "codexHome":reported_home}}),
                    ),
                    "initialized" => None,
                    "account/read" => {
                        assert_eq!(msg["params"]["refreshToken"], false);
                        Some(
                            json!({"id":id,"result":{"requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":"fixture-owner"}}),
                        )
                    }
                    "thread/loaded/list" => {
                        Some(json!({"id": id, "result": {"data": ["tid-1"], "nextCursor": null}}))
                    }
                    "modelProvider/list" => {
                        Some(json!({"id": id, "result": {"data": [{"id": "openai"}]}}))
                    }
                    "config/read" => Some(
                        json!({"id": id, "result": {"config": {"model": "gpt-5.4", "model_provider": "openai", "secret_token": "MUST_NOT_LEAK"}}}),
                    ),
                    "thread/start" => {
                        let params = &msg["params"];
                        if params["model"] == "future-fixture-reasoner" {
                            assert_eq!(params["modelProvider"], "fixture-provider");
                            let effort =
                                params["config"]["model_reasoning_effort"].as_str().unwrap();
                            assert!(matches!(
                                effort,
                                "future-power" | "unsupported-power" | "normalized-power"
                            ));
                            Some(
                                json!({"id":id,"result":{"thread":{"id":match effort {"future-power"=>"tid-future","normalized-power"=>"tid-normalized",_=>"tid-rejected"}},
                                "model":"future-fixture-reasoner","modelProvider":"fixture-provider","reasoningEffort":if effort=="normalized-power" {"future-power"} else {effort}}}),
                            )
                        } else {
                            assert!(params.get("config").is_none());
                            Some(json!({"id": id, "result": {"thread": {"id": "tid-new-1"}}}))
                        }
                    }
                    "thread/resume" => {
                        assert_eq!(msg["params"]["threadId"], "tid-1");
                        assert_eq!(msg["params"]["modelProvider"], "other-provider");
                        Some(
                            json!({"id":id,"result":{"thread":{"id":"tid-1"},"model":"future-fixture-reasoner",
                            "modelProvider":"fixture-provider","reasoningEffort":"future-power"}}),
                        )
                    }
                    "model/list" => {
                        assert_eq!(msg["params"]["modelProvider"], "fixture-provider");
                        if msg["params"]["cursor"] == "page-two" {
                            Some(
                                json!({"id":id,"result":{"data":[{"model":"future-fixture-reasoner",
                                "supportedReasoningEfforts":[{"reasoningEffort":"future-power"},{"reasoningEffort":"normalized-power"}],
                                "defaultReasoningEffort":"future-power"}],"nextCursor":null}}),
                            )
                        } else {
                            Some(json!({"id":id,"result":{"data":[],"nextCursor":"page-two"}}))
                        }
                    }
                    "turn/start" => {
                        let params = &msg["params"];
                        match params["threadId"].as_str().unwrap() {
                            "tid-future" => {
                                assert_eq!(params["model"], "future-fixture-reasoner");
                                assert_eq!(params["effort"], "future-power");
                            }
                            "tid-1" => {
                                assert!(params.get("model").is_none());
                                assert_eq!(params["effort"], "future-power");
                            }
                            "tid-new-1" => assert!(params.get("effort").is_none()),
                            _ => panic!(
                                "invalid or unsupported selection reached turn/start: {params}"
                            ),
                        }
                        assert!(params.get("modelProvider").is_none());
                        turn_count_srv.fetch_add(1, Ordering::SeqCst);
                        Some(json!({"id": id, "result": {"turn": {"id": "turn-1"}}}))
                    }
                    "thread/read" => {
                        let tid = msg["params"]["threadId"].as_str().unwrap_or("");
                        if tid == "tid-steer" {
                            let status = if active_steer_phase {
                                "completed"
                            } else {
                                "inProgress"
                            };
                            Some(json!({
                                "id": id,
                                "result": {
                                    "thread": {
                                        "id": "tid-steer",
                                        "status": {"type": if active_steer_phase { "idle" } else { "active" }, "activeFlags": []},
                                        "turns": [{"id": "turn-live-9", "status": status, "items": [{"type": "agentMessage", "text": "steered ok"}]}]
                                    }
                                }
                            }))
                        } else if tid == "tid-interrupt" {
                            Some(
                                json!({"id":id,"result":{"thread":{"id":tid,"status":{"type":"active","activeFlags":[]},"turns":[{"id":"turn-int-live","status":"inProgress","items":[]}]}}}),
                            )
                        } else {
                            Some(json!({
                                "id": id,
                                "result": {
                                    "thread": {
                                        "id": tid,
                                        "status": {"type": "idle", "activeFlags": []},
                                        "cwd": "/tmp",
                                        "name": "Demo",
                                        "modelProvider":if matches!(tid,"tid-1"|"tid-future") {"fixture-provider"} else {"openai"},
                                        "model":if matches!(tid,"tid-1"|"tid-future") {"future-fixture-reasoner"} else {"gpt-5.4"},
                                        "reasoningEffort":if matches!(tid,"tid-1"|"tid-future") {"future-power"} else {"medium"},
                                        "turns": [{"id": "turn-1", "status": "completed", "items": [{"type": "agentMessage", "text": "Hello from Codex 0.171.0"}]}]
                                    }
                                }
                            }))
                        }
                    }
                    "turn/steer" => {
                        assert_eq!(msg["params"]["expectedTurnId"], "turn-live-9");
                        active_steer_phase = true;
                        Some(json!({"id": id, "result": {"turnId":"turn-live-9"}}))
                    }
                    "turn/interrupt" => {
                        assert_eq!(msg["params"]["threadId"], "tid-interrupt");
                        assert_eq!(msg["params"]["turnId"], "turn-int-live");
                        Some(json!({"id": id, "result": {}}))
                    }
                    "thread/name/set" => Some(json!({"id": id, "result": {}})),
                    "account/rateLimits/read" => Some(
                        json!({"id": id, "result": {"rateLimits": {"primary": {"usedPercent": 12}}}}),
                    ),
                    _ => Some(json!({"id": id, "result": {}})),
                };
                if let Some(r) = resp {
                    send_ws_unmasked(&mut writer, r.to_string().as_bytes());
                }
            }
        }
    });

    let mut child = Command::new(bin())
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("TERMUX_CODEX_RECEIPT_DIR", &rcpt)
        .env_remove("CODEX_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let reqs = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codex_status","arguments":{}}}),
        // 1-shot new thread + turn start
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"c-start-1","prompt":"hello","wait_ms":3000}}}),
        // Duplicate retry with same call_id -> replayed from receipt without calling turn/start again!
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"c-start-1","prompt":"hello","wait_ms":3000}}}),
        // Steer with auto-resolved expected_turn_id
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"steer","call_id":"c-steer-1","thread_id":"tid-steer","prompt":"change course","wait_ms":1000}}}),
        // Interrupt with explicit turn_id
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"interrupt","call_id":"c-int-1","thread_id":"tid-interrupt","turn_id":"turn-int-live"}}}),
        // Extension catalog + call (thread_rename + account_usage)
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"thread_rename","arguments":{"thread_id":"tid-new-1","name":"Renamed"}}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"account_usage","arguments":{}}}}),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"future","prompt":"future","model":"future-fixture-reasoner","model_provider":"fixture-provider","reasoning_effort":"future-power"}}}),
        json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"future","prompt":"future","model":"future-fixture-reasoner","model_provider":"fixture-provider","reasoning_effort":"different-power"}}}),
        json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"unsupported","prompt":"reject","model":"future-fixture-reasoner","model_provider":"fixture-provider","reasoning_effort":"unsupported-power"}}}),
        json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"unsupported","prompt":"reject","model":"future-fixture-reasoner","model_provider":"fixture-provider","reasoning_effort":"unsupported-power"}}}),
        json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"loaded-effort","thread_id":"tid-1","prompt":"effort","reasoning_effort":"future-power"}}}),
        json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"provider-mismatch","thread_id":"tid-1","prompt":"reject","model_provider":"other-provider"}}}),
        json!({"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"steer","call_id":"steer-effort","thread_id":"tid-steer","prompt":"reject","reasoning_effort":"future-power"}}}),
        json!({"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"normalized","prompt":"reject","model":"future-fixture-reasoner","model_provider":"fixture-provider","reasoning_effort":"normalized-power"}}}),
    ];
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut output = String::new();
    for r in &reqs[..5] {
        writeln!(stdin, "{r}").unwrap();
        stdin.flush().unwrap();
        assert!(reader.read_line(&mut output).unwrap() > 0);
    }
    let store =
        mcp_kit::ReceiptStore::open(rcpt.clone(), "termux-codex-mcp-receipt", "payload_conflict")
            .unwrap();
    let old = store.receipt_path("c-start-1");
    fs::File::open(&old)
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
        store.commit(&token, &json!({"state":"settled","thread_id":"fixture","turn_id":"fixture","turn_status":"completed","executed":true})).unwrap();
    }
    writeln!(stdin, "{}", reqs[5]).unwrap();
    let mut expired = reqs[4].clone();
    expired["id"] = json!(10);
    writeln!(stdin, "{expired}").unwrap();
    expired["id"] = json!(11);
    expired["params"]["arguments"]["prompt"] = json!("different");
    writeln!(stdin, "{expired}").unwrap();
    for r in &reqs[6..] {
        writeln!(stdin, "{r}").unwrap();
    }
    drop(stdin);
    reader.read_to_string(&mut output).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    server.join().unwrap();

    let mut lines: Vec<Value> = output
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    lines.sort_by_key(|line| line["id"].as_u64().unwrap());
    assert_eq!(lines.len(), 19);
    let expired: Value =
        serde_json::from_str(lines[9]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(expired["error"], "receipt_expired");
    assert_eq!(lines[9]["result"]["isError"], true);
    let conflict: Value =
        serde_json::from_str(lines[10]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(conflict["error"], "codex_call_id_payload_conflict");
    assert_eq!(lines[10]["result"]["isError"], true);
    assert_eq!(turn_start_count.load(Ordering::SeqCst), 3);

    // 5 static tools
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 5);

    // codex_status redacted secrets
    let status_text = lines[2]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!status_text.contains("MUST_NOT_LEAK"));
    let status_val: Value = serde_json::from_str(status_text).unwrap();
    assert_eq!(status_val["daemon_running"], true);
    assert_eq!(status_val["config"]["model"], "gpt-5.4");

    // 1-shot start + idempotent replay
    let t1: Value =
        serde_json::from_str(lines[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(t1["thread_id"], "tid-new-1");
    assert_eq!(t1["assistant_text"], "Hello from Codex 0.171.0");
    assert_eq!(t1["replay_safe"], true);

    let t1_replay: Value =
        serde_json::from_str(lines[4]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(t1_replay["replayed_from_receipt"], true);
    assert_eq!(turn_start_count.load(Ordering::SeqCst), 3);

    // steer + interrupt + extensions
    let steer: Value =
        serde_json::from_str(lines[5]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(steer["state"], "settled");
    let intr: Value =
        serde_json::from_str(lines[6]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(intr["state"], "interrupted");
    assert_eq!(lines[7]["result"]["isError"], false);
    assert_eq!(lines[8]["result"]["isError"], false);
    let get = |id: usize| -> Value {
        serde_json::from_str(
            lines[id - 1]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(
        get(12)["thread_selection"]["reasoning_effort"],
        "future-power"
    );
    assert_eq!(get(13)["error"], "codex_call_id_payload_conflict");
    assert_eq!(get(14)["error"], "codex_selection_unconfirmed");
    assert_eq!(get(14)["thread_id"], "tid-rejected");
    assert_eq!(get(14)["thread_created"], true);
    assert_eq!(get(14)["executed"], false);
    assert_eq!(get(15)["replayed_from_receipt"], true);
    assert_eq!(
        get(16)["thread_selection"]["model"],
        "future-fixture-reasoner"
    );
    assert_eq!(get(17)["error"], "codex_selection_unconfirmed");
    assert_eq!(get(18)["error"], "codex_turn_arguments_invalid");
    assert_eq!(get(19)["error"], "codex_selection_unconfirmed");
    assert_eq!(get(19)["thread_id"], "tid-normalized");
    assert_eq!(get(19)["executed"], false);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_flags_and_negative_validation_and_daemon_down_non_poisoning_retry() {
    // 1) CLI flags: --help, --version, --describe-tools, unknown flag exit 2
    let help = Command::new(bin()).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("termux-codex-mcp"));

    let ver = Command::new(bin()).arg("--version").output().unwrap();
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).starts_with("termux-codex-mcp "));

    let desc = Command::new(bin())
        .arg("--describe-tools")
        .output()
        .unwrap();
    assert!(desc.status.success());
    let desc_val: Value = serde_json::from_slice(&desc.stdout).unwrap();
    assert_eq!(desc_val["tools"].as_array().unwrap().len(), 5);

    let bad_flag = Command::new(bin()).arg("--bogus").output().unwrap();
    assert_eq!(bad_flag.status.code(), Some(2));

    // 2) Stopped daemon returns codex_daemon_not_running WITHOUT poisoning call_id;
    //    starting the daemon afterward allows the SAME call_id to succeed!
    let root = temp_dir("cn");
    let home = root.join("home");
    let tmp = root.join("tmp");
    let rcpt = root.join("rcpt");
    let codex_home = home.join(".codex");
    fs::create_dir_all(codex_home.join("app-server-control")).unwrap();
    fs::create_dir_all(&tmp).unwrap();
    DirBuilder::new().mode(0o700).create(&rcpt).unwrap();

    let run_stdio = |reqs: &[Value]| -> Vec<Value> {
        let mut child = Command::new(bin())
            .env("HOME", &home)
            .env("TMPDIR", &tmp)
            .env("TERMUX_CODEX_RECEIPT_DIR", &rcpt)
            .env_remove("CODEX_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let stdin = child.stdin.as_mut().unwrap();
            for r in reqs {
                writeln!(stdin, "{r}").unwrap();
            }
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };

    // Daemon stopped: test codex_turn(start) + strict rejections
    let down_res = run_stdio(&[
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"retry-after-start","prompt":"hi","wait_ms":1000}}}),
        // Non-string profile rejected
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codex_status","arguments":{"profile":123}}}),
        // Invalid approval_policy rejected
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"bad-ap","prompt":"hi","approval_policy":"yolo"}}}),
        // Unknown key on account_usage returns expected_schema
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"account_usage","arguments":{"extra":true}}}}),
        // Invalid delivery enum on review_start returns expected_schema
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"review_start","arguments":{"thread_id":"t1","target":{"type":"uncommittedChanges"},"delivery":"detached"}}}}),
        // Out-of-range limit on models_list returns expected_schema
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"models_list","arguments":{"limit":0}}}}),
        // Non-empty args on codex_catalog rejected
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"codex_catalog","arguments":{"extra":1}}}),
    ]);

    let d1: Value = serde_json::from_str(
        down_res[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(d1["error"], "codex_daemon_not_running");
    assert_eq!(down_res[1]["result"]["isError"], true);
    for (idx, item) in down_res.iter().enumerate().skip(2).take(6) {
        assert_eq!(item["result"]["isError"], true, "req {idx} should fail");
    }
    let ext_err: Value = serde_json::from_str(
        down_res[5]["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(ext_err["expected_schema"].is_object());

    // Now start mock daemon and retry the EXACT same call_id "retry-after-start" -> MUST succeed!
    // Also test call_id payload conflict AND mid-poll daemon disconnect breaking immediately!
    let sock_path = tmp.join("mock-recover.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    std::os::unix::fs::symlink(
        "/proc/self/fd/35/mock-recover.sock",
        codex_home.join("app-server-control/app-server-control.sock"),
    )
    .unwrap();

    let reported_home = fs::canonicalize(&codex_home).unwrap();
    let srv = thread::spawn(move || {
        for (conn_idx, conn) in listener.incoming().take(2).enumerate() {
            let stream = conn.unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut key = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                        key = v.trim().to_owned();
                    }
                }
            }
            let accept = ws_accept(&key);
            write!(
                writer,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .unwrap();
            writer.flush().unwrap();

            while let Some(msg) = read_ws_json(&mut reader) {
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);
                let resp = match method {
                    "initialize" => Some(
                        json!({"id": id, "result": {"userAgent": "mock/0.171.0", "codexHome":reported_home}}),
                    ),
                    "initialized" => None,
                    "account/read" => {
                        assert_eq!(msg["params"]["refreshToken"], false);
                        Some(
                            json!({"id":id,"result":{"requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":"fixture-owner"}}),
                        )
                    }
                    "thread/start" => {
                        Some(json!({"id": id, "result": {"thread": {"id": "tid-rec"}}}))
                    }
                    "turn/start" => Some(json!({"id": id, "result": {"turn": {"id": "turn-rec"}}})),
                    "thread/read" => {
                        if conn_idx == 1 {
                            // Simulate abrupt daemon disconnect mid-poll!
                            break;
                        }
                        Some(json!({
                            "id": id,
                            "result": {
                                "thread": {
                                    "id": "tid-rec",
                                    "status": {"type": "idle", "activeFlags": []},
                                    "turns": [{"id": "turn-rec", "status": "completed", "items": [{"type": "agentMessage", "text": "recovered!"}]}]
                                }
                            }
                        }))
                    }
                    _ => Some(json!({"id": id, "result": {}})),
                };
                if let Some(r) = resp {
                    send_ws_unmasked(&mut writer, r.to_string().as_bytes());
                }
            }
        }
    });

    let up_res = run_stdio(&[
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        // Same call_id that failed when daemon was down now succeeds!
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"retry-after-start","prompt":"hi","wait_ms":3000}}}),
        // Reusing same call_id with DIFFERENT prompt -> codex_call_id_payload_conflict (without opening daemon)!
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"retry-after-start","prompt":"DIFFERENT","wait_ms":3000}}}),
        // Mid-poll daemon crash with wait_ms=60000 MUST break immediately (<2s) with delivery_unknown + poll_error!
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"start","call_id":"crash-mid-poll","prompt":"crash","wait_ms":60000}}}),
    ]);
    srv.join().unwrap();

    let r_ok: Value =
        serde_json::from_str(up_res[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r_ok["state"], "settled");
    assert_eq!(r_ok["assistant_text"], "recovered!");

    let r_conf: Value =
        serde_json::from_str(up_res[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r_conf["error"], "codex_call_id_payload_conflict");
    assert_eq!(up_res[2]["result"]["isError"], true);

    let r_crash: Value =
        serde_json::from_str(up_res[3]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r_crash["state"], "delivery_unknown");
    assert!(r_crash["poll_error"].is_string());
    assert!(
        r_crash["waited_ms"].as_u64().unwrap() < 5_000,
        "must break immediately on disconnect, got {r_crash}"
    );

    let _ = fs::remove_dir_all(&root);
}

// These fixtures run the actual compiled stdio MCP and the stock WebSocket
// request/response shapes, never a real inference engine or account.
fn fixture_call(
    root: &std::path::Path,
    configured: Option<&std::path::Path>,
    args: Value,
) -> Value {
    fixture_tool_call(root, configured, "codex_turn", args)
}

fn fixture_tool_call(
    root: &std::path::Path,
    configured: Option<&std::path::Path>,
    tool: &str,
    args: Value,
) -> Value {
    let mut command = Command::new(bin());
    command
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("TERMUX_CODEX_RECEIPT_DIR", root.join("rcpt"))
        .env_remove("CODEX_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !root.join("home").is_dir() {
        command.env_remove("HOME");
    }
    if let Some(home) = configured {
        command.env("CODEX_HOME", home);
    }
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}})
    )
    .unwrap();
    writeln!(stdin, "{}", json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":args}})).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reply: Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).lines().last().unwrap()).unwrap();
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

fn fixture_listener(root: &std::path::Path, home: &std::path::Path) -> UnixListener {
    fs::create_dir_all(home.join("app-server-control")).unwrap();
    fs::create_dir_all(root.join("tmp")).unwrap();
    let sock = root.join("tmp/s");
    let listener = UnixListener::bind(&sock).unwrap();
    std::os::unix::fs::symlink(
        "/proc/self/fd/35/s",
        home.join("app-server-control/app-server-control.sock"),
    )
    .unwrap();
    listener
}

fn fixture_record(root: &std::path::Path, call: &str) -> Value {
    let path = root
        .join("rcpt")
        .join(format!("{}.json", mcp_kit::sha256_hex(call.as_bytes())));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn fixture_server(
    listener: UnixListener,
    count: usize,
    home: PathBuf,
    respond: impl FnMut(usize, &Value) -> Option<Value> + Send + 'static,
) -> thread::JoinHandle<()> {
    fixture_server_init(
        listener,
        count,
        json!({"codexHome":home,"userAgent":"stock-protocol-fixture"}),
        respond,
    )
}

fn fixture_server_init(
    listener: UnixListener,
    count: usize,
    init: Value,
    mut respond: impl FnMut(usize, &Value) -> Option<Value> + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        for index in 0..count {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            let stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        thread::sleep(std::time::Duration::from_millis(10))
                    }
                    Err(e) => panic!("missing fixture connection {index}: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(15)))
                .unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let mut key = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                        key = v.trim().to_owned();
                    }
                }
            }
            write!(writer,"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",ws_accept(&key)).unwrap();
            while let Some(msg) = read_ws_json(&mut reader) {
                let reply = match msg["method"].as_str().unwrap() {
                    "initialize" => {
                        json!({"id":msg["id"],"result":init})
                    }
                    "initialized" => continue,
                    _ => match respond(index, &msg) {
                        Some(v) => v,
                        None => break,
                    },
                };
                send_ws_unmasked(&mut writer, reply.to_string().as_bytes());
            }
        }
    })
}

#[test]
fn every_live_standalone_entrypoint_requires_same_connection_owner_evidence() {
    let calls = [
        ("codex_status", json!({})),
        ("codex_threads", json!({"action":"list"})),
        ("codex_threads", json!({"action":"read","thread_id":"t"})),
        (
            "codex_threads",
            json!({"action":"items","thread_id":"t","turn_id":"v"}),
        ),
        (
            "codex_call",
            json!({"action":"thread_rename","arguments":{"thread_id":"t","name":"new"}}),
        ),
        (
            "codex_call",
            json!({"action":"account_usage","arguments":{}}),
        ),
        ("codex_call", json!({"action":"models_list","arguments":{}})),
    ];
    for case in 0..14 {
        let root = temp_dir("cb");
        let home = root.join("home/.codex");
        let listener = fixture_listener(&root, &home);
        let other = root.join("other");
        fs::create_dir(&other).unwrap();
        let init = match case {
            0 => json!({"codexHome":other}),
            1 => json!({"codexHome":12}),
            2 => json!({}),
            _ => json!({"codexHome":fs::canonicalize(&home).unwrap()}),
        };
        let mut checked_index = None;
        let mut account_calls = 0;
        let server = fixture_server_init(listener, calls.len(), init, move |index, msg| {
            assert!(
                case >= 3,
                "wrong/malformed home must reject before account or domain RPC: {msg}"
            );
            let method = msg["method"].as_str().unwrap();
            let result = if method == "account/read" {
                assert_eq!(msg["params"]["refreshToken"], false);
                assert_ne!(checked_index, Some(index));
                account_calls += 1;
                assert_eq!(account_calls, index + 1);
                checked_index = Some(index);
                match case {
                    3 => json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt"}}),
                    4 => {
                        json!({"requiresOpenaiAuth":"true","account":{"type":"chatgpt"},"userId":"fixture"})
                    }
                    5 => json!({"requiresOpenaiAuth":true,"account":null}),
                    6 => {
                        json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":"fixture"})
                    }
                    7 => json!({"requiresOpenaiAuth":false,"account":null}),
                    8 => json!({"requiresOpenaiAuth":true,"account":{"type":"apiKey"}}),
                    9 => json!({"requiresOpenaiAuth":false,"account":{"type":"amazonBedrock"}}),
                    10 => json!({"requiresOpenaiAuth":false,"account":{"type":"gcp"}}),
                    11 => json!({"account":{"type":"apiKey"}}),
                    12 => json!({"requiresOpenaiAuth":true,"account":{"type":42}}),
                    _ => {
                        json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":42})
                    }
                }
            } else {
                assert!(
                    (5..=10).contains(&case),
                    "bad auth must reject before domain RPC: {msg}"
                );
                assert_eq!(
                    checked_index,
                    Some(index),
                    "domain RPC without same connection proof"
                );
                match method {
                    "thread/loaded/list" => json!({"data":["t"]}),
                    "thread/list" => json!({"data":[]}),
                    "thread/read" => {
                        json!({"thread":{"id":"t","status":{"type":"idle"},"turns":[]}})
                    }
                    "thread/items/list" => json!({"data":[]}),
                    "modelProvider/list" => json!({"data":[]}),
                    "config/read" => json!({"config":{}}),
                    "thread/name/set" => {
                        assert_eq!(msg["params"]["name"], "new");
                        json!({"renamed":true})
                    }
                    "account/rateLimits/read" | "model/list" => json!({}),
                    other => panic!("unexpected RPC {other}"),
                }
            };
            Some(json!({"id":msg["id"],"result":result}))
        });
        for (tool, args) in &calls {
            let out = fixture_tool_call(&root, Some(&home), tool, args.clone());
            if !(5..=10).contains(&case) {
                assert_eq!(
                    out["error"], "codex_owner_preflight_failed",
                    "{case} {tool} {out}"
                );
                assert!(
                    out["data"].is_null()
                        && out["loaded_threads"].is_null()
                        && out["config"].is_null(),
                    "{out}"
                );
            } else {
                assert_eq!(out["state"], "ok", "{case} {tool} {out}");
                if args["action"] == "thread_rename" {
                    assert_eq!(out["data"]["renamed"], true);
                }
            }
        }
        server.join().unwrap();
        // Catalog is local and invalid extension arguments are refused with no daemon.
        assert!(
            fixture_tool_call(&root, Some(&home), "codex_catalog", json!({}))["count"]
                .as_u64()
                .unwrap()
                > 0
        );
        let invalid = fixture_tool_call(
            &root,
            Some(&home),
            "codex_call",
            json!({"action":"thread_rename","arguments":{"thread_id":"t"}}),
        );
        assert_eq!(invalid["state"], "rejected", "{invalid}");
        assert!(invalid["expected_schema"].is_object());
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn conflicting_bound_selection_preserves_prepared_thread_without_turn_or_replay() {
    for case in 0..5 {
        let root = temp_dir("cs");
        let home = root.join("home/.codex");
        let listener = fixture_listener(&root, &home);
        let server = fixture_server(
            listener,
            1,
            fs::canonicalize(&home).unwrap(),
            move |_, msg| {
                let result = match msg["method"].as_str().unwrap() {
                    "account/read" => json!({"requiresOpenaiAuth":false}),
                    "thread/start" => {
                        let mut nested = json!({"id":"prepared","modelProvider":"p","model":"m","reasoningEffort":"high"});
                        match case {
                            0 | 4 => nested["modelProvider"] = json!("other"),
                            1 => nested["model"] = json!("other"),
                            2 => nested["reasoningEffort"] = json!("low"),
                            _ => nested["reasoningEffort"] = Value::Null,
                        }
                        json!({"thread":nested,"modelProvider":"p","model":"m","reasoningEffort":"high"})
                    }
                    other => panic!("contradictory selection reached {other}"),
                };
                Some(json!({"id":msg["id"],"result":result}))
            },
        );
        let mut args = json!({"action":"start","call_id":"conflict","prompt":"hello","wait_ms":0});
        if case != 4 {
            args["model_provider"] = json!("p");
            args["model"] = json!("m");
            args["reasoning_effort"] = json!("high");
        }
        let out = fixture_call(&root, Some(&home), args.clone());
        assert_eq!(out["error"], "codex_selection_unconfirmed", "{out}");
        assert_eq!(out["thread_id"], "prepared");
        assert_eq!(out["thread_created"], true);
        assert_eq!(out["executed"], false);
        assert!(out["detail"]
            .as_str()
            .unwrap()
            .contains("contradictory bound selection"));
        let receipt = fixture_record(&root, "conflict");
        assert_eq!(receipt["state"], "settled");
        assert_eq!(receipt["progress"]["thread_id"], "prepared");
        server.join().unwrap();
        let replay = fixture_call(&root, None, args);
        assert_eq!(replay["thread_id"], "prepared");
        assert_eq!(replay["error"], "codex_selection_unconfirmed");
        assert_eq!(replay["replayed_from_receipt"], true);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn coherent_optional_selection_and_loaded_explicit_change_are_supported() {
    for case in 0..4 {
        let root = temp_dir("cc");
        let home = root.join("home/.codex");
        let listener = fixture_listener(&root, &home);
        let server = fixture_server(
            listener,
            1,
            fs::canonicalize(&home).unwrap(),
            move |_, msg| {
                let result = match msg["method"].as_str().unwrap() {
                    "account/read" => json!({"requiresOpenaiAuth":false}),
                    "thread/start" if case < 2 => {
                        json!({"thread":{"id":"t","modelProvider":"p","model":null,"reasoningEffort":null},"modelProvider":"p","model":"m","reasoningEffort":null})
                    }
                    "thread/loaded/list" if case >= 2 => {
                        json!({"data":if case == 2 {vec!["t"]}else{vec![]}})
                    }
                    "thread/resume" if case == 3 => {
                        json!({"thread":{"id":"t","modelProvider":"p","model":"old","reasoningEffort":"low"},"modelProvider":"p","model":"old","reasoningEffort":"low"})
                    }
                    "thread/read" if case == 2 && msg["params"]["includeTurns"] == false => {
                        json!({"thread":{"id":"t","status":{"type":"idle"},"modelProvider":"p","model":"old","reasoningEffort":"low"}})
                    }
                    "model/list" => {
                        assert_eq!(msg["params"]["modelProvider"], "p");
                        json!({"data":[{"model":"m","supportedReasoningEfforts":[{"reasoningEffort":"high"}]}]})
                    }
                    "turn/start" => {
                        if case >= 2 {
                            assert_eq!(msg["params"]["model"], "m");
                            assert_eq!(msg["params"]["effort"], "high");
                        } else {
                            assert!(msg["params"]["effort"].is_null());
                        }
                        json!({"turn":{"id":"v"}})
                    }
                    "thread/read" => {
                        json!({"thread":{"id":"t","status":{"type":"idle"},"turns":[{"id":"v","status":"completed","items":[{"type":"userMessage","content":[]},{"type":"agentMessage","text":""},{"type":"reasoning","text":"private"}]}]}})
                    }
                    other => panic!("unexpected {other}"),
                };
                Some(json!({"id":msg["id"],"result":result}))
            },
        );
        let mut args = json!({"action":"start","call_id":"coherent","prompt":"hello","wait_ms":0});
        if case != 0 {
            args["model"] = json!("m");
        }
        if case >= 2 {
            args["thread_id"] = json!("t");
            args["reasoning_effort"] = json!("high");
        }
        let out = fixture_call(&root, Some(&home), args);
        assert_eq!(out["state"], "settled", "{case} {out}");
        assert_eq!(out["assistant_text"], "");
        assert_eq!(out["assistant_text_unavailable"], false);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn custom_provider_null_owner_start_resume_and_loaded_retry_keep_one_original() {
    for mode in ["new", "resume", "loaded", "loaded-explicit"] {
        let root = temp_dir("cn");
        let home = root.join("home/.codex");
        let listener = fixture_listener(&root, &home);
        let scope = root.clone();
        let starts = Arc::new(AtomicUsize::new(0));
        let resumes = Arc::new(AtomicUsize::new(0));
        let turns = Arc::new(AtomicUsize::new(0));
        let (started, resumed, dispatched) = (starts.clone(), resumes.clone(), turns.clone());
        let mut checked_connection = None;
        let server = fixture_server(
            listener,
            2,
            fs::canonicalize(&home).unwrap(),
            move |index, msg| {
                let method = msg["method"].as_str().unwrap();
                let params = &msg["params"];
                if method == "account/read" {
                    assert_eq!(params["refreshToken"], false);
                    assert_ne!(checked_connection, Some(index));
                    checked_connection = Some(index);
                    return Some(json!({"id":msg["id"],"result":{
                        "requiresOpenaiAuth":true,"account":null}}));
                }
                assert_eq!(checked_connection, Some(index));
                if index == 1 {
                    assert_eq!(method, "thread/read", "retry may only observe its original");
                }
                let result = match method {
                    "thread/loaded/list" => {
                        assert_ne!(mode, "new");
                        json!({"data":if mode.starts_with("loaded") {vec!["custom-thread"]} else {vec![]}})
                    }
                    "thread/start" | "thread/resume" => {
                        let record = fixture_record(&scope, "custom-null");
                        assert_eq!(record["state"], "started");
                        assert_eq!(record["progress"]["phase"], "reserved");
                        let auth = &record["progress"]["binding"]["auth"];
                        assert_eq!(auth["requires_openai_auth"], true);
                        assert!(auth["account_type"].is_null() && auth["user_id"].is_null());
                        assert_eq!(params["modelProvider"], "chatgpt_desktop");
                        if method == "thread/start" {
                            assert_eq!(mode, "new");
                            started.fetch_add(1, Ordering::AcqRel);
                            assert_eq!(params["model"], "fixture-model");
                            assert_eq!(params["config"]["model_reasoning_effort"], "high");
                        } else {
                            assert!(matches!(mode, "resume" | "loaded-explicit"));
                            resumed.fetch_add(1, Ordering::AcqRel);
                            assert_eq!(params["threadId"], "custom-thread");
                            assert!(params.get("model").is_none());
                        }
                        json!({"thread":{"id":"custom-thread"},"model":"fixture-model",
                            "modelProvider":"chatgpt_desktop","reasoningEffort":"high"})
                    }
                    "thread/read" if params["includeTurns"] == false => {
                        assert_eq!(mode, "loaded");
                        json!({"thread":{"id":"custom-thread","status":{"type":"idle"},
                            "model":"old-model","modelProvider":"chatgpt_desktop","reasoningEffort":"low"}})
                    }
                    "model/list" => {
                        assert_eq!(params["modelProvider"], "chatgpt_desktop");
                        json!({"data":[{"model":"fixture-model",
                            "supportedReasoningEfforts":[{"reasoningEffort":"high"}]}],"nextCursor":null})
                    }
                    "turn/start" => {
                        assert_eq!(dispatched.fetch_add(1, Ordering::AcqRel), 0);
                        let record = fixture_record(&scope, "custom-null");
                        assert_eq!(record["progress"]["phase"], "thread_bound");
                        assert_eq!(record["progress"]["thread_id"], "custom-thread");
                        assert_eq!(
                            record["progress"]["binding"]["auth"]["requires_openai_auth"],
                            true
                        );
                        assert!(record["progress"]["binding"]["auth"]["account_type"].is_null());
                        assert_eq!(params["threadId"], "custom-thread");
                        assert_eq!(params["model"], "fixture-model");
                        assert_eq!(params["effort"], "high");
                        json!({"turn":{"id":"original-custom-turn"}})
                    }
                    "thread/read" => {
                        let record = fixture_record(&scope, "custom-null");
                        assert_eq!(record["state"], "pending");
                        assert_eq!(record["outcome"]["turn_id"], "original-custom-turn");
                        assert_eq!(params["threadId"], "custom-thread");
                        json!({"thread":{"id":"custom-thread",
                            "status":{"type":if index==0 {"active"} else {"idle"}},
                            "model":"fixture-model","modelProvider":"chatgpt_desktop",
                            "turns":[{"id":"original-custom-turn",
                            "status":if index==0 {"inProgress"} else {"completed"},
                            "items":[{"type":"agentMessage","text":"custom provider result"}]}]}})
                    }
                    other => panic!("unexpected null-owner RPC {mode}/{index}: {other}"),
                };
                Some(json!({"id":msg["id"],"result":result}))
            },
        );
        let mut args = json!({"action":"start","call_id":"custom-null","prompt":"hello",
            "model":"fixture-model","model_provider":"chatgpt_desktop","reasoning_effort":"high","wait_ms":0});
        if mode != "new" {
            args["thread_id"] = json!("custom-thread");
        }
        if mode == "loaded" {
            // Preserve the loaded thread's Core-bound custom provider. An
            // explicit provider instead requires thread/resume even when
            // already loaded; the loaded-explicit case covers that path.
            args.as_object_mut().unwrap().remove("model_provider");
        }
        let first = fixture_call(&root, Some(&home), args.clone());
        assert_eq!(first["state"], "in_progress", "{mode}: {first}");
        assert_eq!(first["turn_id"], "original-custom-turn");
        let binding = fixture_record(&root, "custom-null")["progress"]["binding"].clone();
        assert_eq!(binding["auth"]["requires_openai_auth"], true);
        assert!(binding["auth"]["account_type"].is_null() && binding["auth"]["user_id"].is_null());
        // A fresh MCP process and changed environment must still observe the
        // original route and exact genuinely-null account evidence.
        let changed = root.join("different-home");
        let done = fixture_call(&root, Some(&changed), args.clone());
        assert_eq!(done["state"], "settled", "{mode}: {done}");
        assert_eq!(done["turn_id"], "original-custom-turn");
        assert_eq!(done["assistant_text"], "custom provider result");
        assert_eq!(
            fixture_record(&root, "custom-null")["progress"]["binding"],
            binding
        );
        server.join().unwrap();
        let replay = fixture_call(&root, Some(&changed), args);
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(replay["turn_id"], "original-custom-turn");
        assert_eq!(starts.load(Ordering::Acquire), usize::from(mode == "new"));
        assert_eq!(
            resumes.load(Ordering::Acquire),
            usize::from(matches!(mode, "resume" | "loaded-explicit"))
        );
        assert_eq!(turns.load(Ordering::Acquire), 1);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn terminal_malformed_assistant_output_stays_pending_until_original_is_repaired() {
    let root = temp_dir("co");
    let home = root.join("home/.codex");
    let listener = fixture_listener(&root, &home);
    let scope = root.clone();
    let server = fixture_server(
        listener,
        3,
        fs::canonicalize(&home).unwrap(),
        move |index, msg| {
            let result = match msg["method"].as_str().unwrap() {
                "account/read" => json!({"requiresOpenaiAuth":false}),
                "thread/start" if index == 0 => json!({"thread":{"id":"t"}}),
                "turn/start" if index == 0 => json!({"turn":{"id":"v"}}),
                "thread/read" => {
                    assert_eq!(fixture_record(&scope, "output")["state"], "pending");
                    let tail = match index {
                        0 => json!({"type":"agentMessage","id":"second"}),
                        1 => json!({"type":"agentMessage","id":"second","text":42}),
                        _ => json!({"type":"agentMessage","id":"second","text":"repaired"}),
                    };
                    json!({"thread":{"id":"t","status":{"type":"idle"},"turns":[
                        {"id":"v","status":"completed","itemsView":"full","items":[{"type":"agentMessage","id":"first","text":"first"},tail]},
                        {"id":"newer","status":"completed","items":[{"type":"agentMessage","text":"WRONG"}]}
                    ]}})
                }
                other => panic!("duplicate/unexpected effect {other}"),
            };
            Some(json!({"id":msg["id"],"result":result}))
        },
    );
    let args = json!({"action":"start","call_id":"output","prompt":"hello","wait_ms":0});
    for _ in 0..2 {
        let out = fixture_call(&root, Some(&home), args.clone());
        assert_eq!(out["state"], "delivery_unknown", "{out}");
        assert_eq!(out["turn_status"], "completed");
        assert_eq!(out["turn_id"], "v");
        assert_eq!(out["assistant_text_unavailable"], true);
        assert!(out["assistant_text"].is_null());
        assert_eq!(fixture_record(&root, "output")["state"], "pending");
    }
    let out = fixture_call(&root, Some(&home), args.clone());
    assert_eq!(out["state"], "settled", "{out}");
    assert_eq!(out["assistant_text"], "first\nrepaired");
    server.join().unwrap();
    let replay = fixture_call(&root, None, args);
    assert_eq!(replay["assistant_text"], out["assistant_text"]);
    assert_eq!(replay["replayed_from_receipt"], true);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn original_pending_route_and_turn_survive_environment_change_and_later_turns() {
    let root = temp_dir("cp");
    let home = root.join("home/.codex");
    let cwd = root.join("cwd");
    fs::create_dir(&cwd).unwrap();
    let listener = fixture_listener(&root, &home);
    let scope = root.clone();
    let server = fixture_server(
        listener,
        8,
        fs::canonicalize(&home).unwrap(),
        move |index, msg| {
            let result = match msg["method"].as_str().unwrap() {
                "account/read" => {
                    assert_eq!(msg["params"]["refreshToken"], false);
                    if index == 2 {
                        json!({"requiresOpenaiAuth":true,"account":null})
                    } else {
                        json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":if index==1 {"wrong-user"} else {"original-user"}})
                    }
                }
                "thread/start" if index == 0 => {
                    let record = fixture_record(&scope, "original");
                    assert_eq!(record["state"], "started");
                    assert_eq!(
                        record["progress"]["binding"]["auth"]["user_id"],
                        "original-user"
                    );
                    assert_eq!(record["progress"]["binding"]["route"]["kind"], "home");
                    json!({"thread":{"id":"t"}})
                }
                "turn/start" if index == 0 => {
                    let record = fixture_record(&scope, "original");
                    assert_eq!(record["state"], "started");
                    assert_eq!(record["progress"]["phase"], "thread_bound");
                    assert_eq!(record["progress"]["thread_id"], "t");
                    assert_eq!(msg["params"]["threadId"], "t");
                    json!({"turn":{"id":"original-turn"}})
                }
                "thread/read" if !matches!(index, 1 | 2) => {
                    let record = fixture_record(&scope, "original");
                    assert_eq!(record["state"], "pending");
                    assert_eq!(record["outcome"]["turn_id"], "original-turn");
                    assert_eq!(msg["params"]["threadId"], "t");
                    let original = json!({"id":"original-turn","status":if index==0 {"inProgress"} else {"completed"},
                    "itemsView":if index==4 {"summary"} else {"full"},
                    "items":[{"type":"agentMessage","text":"original output"}]});
                    let newer = json!({"id":"newer","status":"completed","items":[{"type":"agentMessage","text":"WRONG output"}]});
                    json!({"thread":{"id":if index==5 {"wrong-thread"} else {"t"},"status":{"type":if index==3 {"notLoaded"} else if index==0 {"active"} else {"idle"}},
                    "turns":if index==6 {vec![newer]} else {vec![original,newer]},"model":"current-thread-model"}})
                }
                other => panic!("unexpected original or repeated mutation {index}: {other}"),
            };
            Some(json!({"id":msg["id"],"result":result}))
        },
    );
    let args =
        json!({"action":"start","call_id":"original","prompt":"hello","cwd":cwd,"wait_ms":0});
    let first = fixture_call(&root, Some(&home), args.clone());
    assert_eq!(first["state"], "in_progress", "{first}");
    assert_eq!(first["turn_id"], "original-turn");
    fs::remove_dir(&cwd).unwrap();
    let changed = root.join("different-home");
    let frozen = fixture_record(&root, "original");
    let wrong = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(wrong["state"], "delivery_unknown", "{wrong}");
    assert_eq!(wrong["detail"], "codex_bound_identity_mismatch");
    assert_eq!(fixture_record(&root, "original"), frozen);
    let logged_out = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(logged_out["state"], "delivery_unknown", "{logged_out}");
    assert_eq!(logged_out["detail"], "codex_bound_identity_mismatch");
    assert_eq!(fixture_record(&root, "original"), frozen);
    let notloaded = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(notloaded["poll_error"], "codex_thread_snapshot_unavailable");
    let summary = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(
        summary["poll_error"],
        "codex_original_turn_output_unavailable"
    );
    let mismatch = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(mismatch["state"], "delivery_unknown", "{mismatch}");
    assert_eq!(mismatch["turn_id"], "original-turn");
    let missing = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(missing["poll_error"], "codex_original_turn_unavailable");
    assert_eq!(fixture_record(&root, "original")["state"], "pending");
    let mut changed_wait = args.clone();
    changed_wait["wait_ms"] = json!(1);
    let done = fixture_call(&root, Some(&changed), changed_wait);
    assert_eq!(done["state"], "settled", "{done}");
    assert_eq!(done["turn_id"], "original-turn");
    assert_eq!(done["assistant_text"], "original output");
    assert_eq!(done["thread_selection"]["scope"], "daemon_thread_snapshot");
    server.join().unwrap();
    fs::remove_dir_all(root.join("home")).unwrap();
    let replay = fixture_call(&root, Some(&changed), args.clone());
    assert_eq!(replay["state"], "settled", "{replay}");
    assert_eq!(replay["assistant_text"], "original output");
    assert_eq!(replay["replayed_from_receipt"], true);
    let mut conflict = args;
    conflict["prompt"] = json!("new intent");
    assert_eq!(
        fixture_call(&root, Some(&changed), conflict)["error"],
        "codex_call_id_payload_conflict"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mutating_reply_and_publication_faults_never_grant_another_turn() {
    for mode in [
        "thread-error",
        "thread-auth-error",
        "resume-auth-error",
        "turn-auth-error",
        "thread-mismatch",
        "thread-write",
        "turn-lost",
        "turn-malformed",
        "turn-mismatch",
        "turn-write",
        "steer-mismatch",
    ] {
        let root = temp_dir("cf");
        let home = root.join("home/.codex");
        let listener = fixture_listener(&root, &home);
        let scope = root.clone();
        let server = fixture_server(
            listener,
            1,
            fs::canonicalize(&home).unwrap(),
            move |_, msg| {
                let method = msg["method"].as_str().unwrap();
                let result = match method {
                    "account/read" => {
                        json!({"requiresOpenaiAuth":mode.ends_with("auth-error"),"account":null})
                    }
                    "thread/loaded/list" if mode == "resume-auth-error" => json!({"data":[]}),
                    "thread/resume" if mode == "resume-auth-error" => {
                        let record = fixture_record(&scope, "fault");
                        assert_eq!(record["progress"]["phase"], "reserved");
                        assert_eq!(
                            record["progress"]["binding"]["auth"]["requires_openai_auth"],
                            true
                        );
                        assert!(record["progress"]["binding"]["auth"]["account_type"].is_null());
                        return Some(
                            json!({"id":msg["id"],"error":{"code":-32001,"message":"codex_authentication_required"}}),
                        );
                    }
                    "thread/read" if mode == "steer-mismatch" => {
                        json!({"thread":{"id":"t","status":{"type":"active"},"turns":[{"id":"active","status":"inProgress","items":[]}]}})
                    }
                    "turn/steer" if mode == "steer-mismatch" => {
                        let r = fixture_record(&scope, "fault");
                        assert_eq!(r["progress"]["turn_id"], "active");
                        assert_eq!(msg["params"]["expectedTurnId"], "active");
                        json!({"turnId":"wrong"})
                    }
                    "thread/start" => {
                        let r = fixture_record(&scope, "fault");
                        assert_eq!(r["progress"]["phase"], "reserved");
                        if mode == "thread-auth-error" {
                            assert_eq!(
                                r["progress"]["binding"]["auth"]["requires_openai_auth"],
                                true
                            );
                            assert!(r["progress"]["binding"]["auth"]["account_type"].is_null());
                            return Some(
                                json!({"id":msg["id"],"error":{"code":-32001,"message":"codex_authentication_required"}}),
                            );
                        }
                        if mode == "thread-error" {
                            return Some(
                                json!({"id":msg["id"],"error":{"code":-32603,"message":"fixture response lost"}}),
                            );
                        }
                        if mode == "thread-write" {
                            fs::rename(scope.join("rcpt"), scope.join("saved")).unwrap();
                            fs::write(scope.join("rcpt"), b"fault").unwrap();
                        }
                        if mode == "thread-mismatch" {
                            json!({"thread":{"id":"t"},"threadId":"contradictory"})
                        } else {
                            json!({"thread":{"id":"t"}})
                        }
                    }
                    "turn/start" if mode.starts_with("turn-") => {
                        assert_eq!(
                            fixture_record(&scope, "fault")["progress"]["thread_id"],
                            "t"
                        );
                        match mode {
                            "turn-auth-error" => {
                                let record = fixture_record(&scope, "fault");
                                assert_eq!(
                                    record["progress"]["binding"]["auth"]["requires_openai_auth"],
                                    true
                                );
                                assert!(
                                    record["progress"]["binding"]["auth"]["account_type"].is_null()
                                );
                                return Some(
                                    json!({"id":msg["id"],"error":{"code":-32001,"message":"codex_authentication_required"}}),
                                );
                            }
                            "turn-lost" => return None,
                            "turn-malformed" => json!({"turn":{}}),
                            "turn-mismatch" => json!({"turn":{"id":"u"},"threadId":"wrong"}),
                            "turn-write" => {
                                fs::rename(scope.join("rcpt"), scope.join("saved")).unwrap();
                                fs::write(scope.join("rcpt"), b"fault").unwrap();
                                json!({"turn":{"id":"u"}})
                            }
                            _ => unreachable!(),
                        }
                    }
                    other => panic!("downstream or repeated effect after {mode}: {other}"),
                };
                Some(json!({"id":msg["id"],"result":result}))
            },
        );
        let args = if mode == "steer-mismatch" {
            json!({"action":"steer","call_id":"fault","thread_id":"t","prompt":"one","wait_ms":0})
        } else if mode == "resume-auth-error" {
            json!({"action":"start","call_id":"fault","thread_id":"t","prompt":"one","wait_ms":0})
        } else {
            json!({"action":"start","call_id":"fault","prompt":"one","wait_ms":0})
        };
        let first = fixture_call(&root, None, args.clone());
        assert_eq!(first["state"], "delivery_unknown", "{mode}: {first}");
        if mode == "thread-write" {
            assert_eq!(first["thread_id"], "t");
        }
        if mode == "turn-write" {
            assert_eq!(first["turn_id"], "u");
        }
        server.join().unwrap();
        if mode.ends_with("-write") {
            fs::remove_file(root.join("rcpt")).unwrap();
            fs::rename(root.join("saved"), root.join("rcpt")).unwrap();
        }
        let record = fixture_record(&root, "fault");
        assert_eq!(record["state"], "started");
        let retry = fixture_call(&root, Some(&root.join("missing")), args);
        assert_eq!(retry["state"], "delivery_unknown", "{mode}: {retry}");
        assert_eq!(fixture_record(&root, "fault"), record);
        if mode.starts_with("turn-") {
            assert_eq!(retry["thread_id"], "t");
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn initialize_home_mismatch_is_pre_effect_and_explicit_profile_history_is_local() {
    let root = temp_dir("ch");
    let home = root.join("home/.local/share/codex/manager/profiles/fixture/home");
    let cwd = root.join("cwd");
    fs::create_dir(&cwd).unwrap();
    let wrong_home = root.join("wrong-home");
    fs::create_dir(&wrong_home).unwrap();
    let listener = fixture_listener(&root, &home);
    let server = fixture_server(
        listener,
        1,
        fs::canonicalize(&wrong_home).unwrap(),
        |_, msg| panic!("mismatched initialize must not reach {}", msg["method"]),
    );
    let args = json!({"action":"start","call_id":"profile-local","profile":"fixture","prompt":"hello","cwd":cwd,"wait_ms":0});
    let wrong = fixture_call(&root, Some(&wrong_home), args.clone());
    assert_eq!(wrong["error"], "codex_owner_preflight_failed", "{wrong}");
    assert!(
        wrong["detail"]
            .as_str()
            .unwrap()
            .contains("codex_reported_home_mismatch"),
        "{wrong}"
    );
    assert!(!root
        .join("rcpt")
        .join(format!("{}.json", mcp_kit::sha256_hex(b"profile-local")))
        .exists());
    server.join().unwrap();
    let socket = root.join("tmp/s");
    fs::remove_file(&socket).unwrap();
    let listener = UnixListener::bind(socket).unwrap();
    let server = fixture_server(listener, 1, fs::canonicalize(&home).unwrap(), |_, msg| {
        let result = match msg["method"].as_str().unwrap() {
            "account/read" => {
                json!({"requiresOpenaiAuth":true,"account":{"type":"chatgpt"},"userId":"fixture-owner"})
            }
            "thread/start" => json!({"thread":{"id":"t"}}),
            "turn/start" => json!({"turn":{"id":"u"}}),
            "thread/read" => {
                json!({"thread":{"id":"t","status":{"type":"idle"},"turns":[{"id":"u","status":"completed","items":[{"type":"agentMessage","text":"local proof"}]}]}})
            }
            other => panic!("unexpected RPC: {other}"),
        };
        Some(json!({"id":msg["id"],"result":result}))
    });
    let done = fixture_call(&root, Some(&wrong_home), args.clone());
    assert_eq!(done["state"], "settled", "{done}");
    server.join().unwrap();
    fs::remove_dir_all(&home).unwrap();
    fs::remove_dir(&cwd).unwrap();
    let replay = fixture_call(&root, Some(&wrong_home), args);
    assert_eq!(replay["state"], "settled", "{replay}");
    assert_eq!(replay["assistant_text"], "local proof");
    assert_eq!(replay["replayed_from_receipt"], true);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn exact_legacy_history_replays_without_profile_or_cwd_and_unknown_legacy_stays_fenced() {
    let root = temp_dir("cl");
    fs::create_dir_all(root.join("home")).unwrap();
    let profile = root.join("home/.local/share/codex/manager/profiles/removed/home");
    let cwd = root.join("removed-cwd");
    let store =
        mcp_kit::ReceiptStore::open(root.join("rcpt"), "termux-codex-mcp-receipt", "conflict")
            .unwrap();
    let original = json!([
        "termux-codex-turn",
        profile.display().to_string(),
        "start",
        "removed",
        null,
        "legacy",
        cwd,
        null,
        null,
        null,
        null,
        null
    ]);
    let fp = mcp_kit::sha256_hex(original.to_string().as_bytes());
    let terminal = json!({"state":"settled","executed":true,"thread_id":"t","turn_id":"u","turn_status":"completed","assistant_text":"legacy original"});
    for (id, fingerprint, result) in [
        ("exact", fp.clone(), terminal.clone()),
        (
            "unknown",
            mcp_kit::sha256_hex(b"old environment"),
            terminal.clone(),
        ),
        (
            "false-terminal",
            fp.clone(),
            json!({"state":"error","executed":false,"error":"codex_turn_start_failed","thread_id":"t","replay_safe":true}),
        ),
        (
            "old-pending",
            fp.clone(),
            json!({"state":"in_progress","executed":true,"thread_id":"t","turn_id":"u"}),
        ),
    ] {
        let mcp_kit::ReceiptClaim::Acquired(token) = store.claim(id, &fingerprint, &[&fingerprint])
        else {
            panic!("seed");
        };
        store.commit(&token, &result).unwrap();
    }
    let args = |id| json!({"action":"start","call_id":id,"profile":"removed","cwd":cwd,"prompt":"legacy","wait_ms":0});
    let exact = fixture_call(&root, None, args("exact"));
    assert_eq!(exact["assistant_text"], "legacy original", "{exact}");
    let unknown = fixture_call(&root, None, args("unknown"));
    assert_eq!(unknown["error"], "receipt_legacy_identity_unconfirmed");
    assert!(unknown.get("assistant_text").is_none());
    let mut explicit = args("exact");
    explicit["reasoning_effort"] = json!("high");
    let unknown = fixture_call(&root, None, explicit);
    assert_eq!(unknown["state"], "delivery_unknown");
    assert!(unknown.get("assistant_text").is_none());
    let false_terminal = fixture_call(&root, None, args("false-terminal"));
    assert_eq!(false_terminal["state"], "delivery_unknown");
    assert_eq!(false_terminal["replay_safe"], false);
    let pending = fixture_call(&root, None, args("old-pending"));
    assert_eq!(pending["error"], "codex_original_route_unconfirmed");
    fs::remove_dir_all(root).unwrap();
}

fn read_ws_json(reader: &mut BufReader<UnixStream>) -> Option<Value> {
    let mut hdr = [0u8; 2];
    reader.read_exact(&mut hdr).ok()?;
    let op = hdr[0] & 0x0f;
    if op == 0x8 {
        return None;
    }
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = (hdr[1] & 0x7f) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext).ok()?;
        len = u16::from_be_bytes(ext) as usize;
    }
    let mut mask = [0u8; 4];
    if masked {
        reader.read_exact(&mut mask).ok()?;
    }
    let mut data = vec![0u8; len];
    reader.read_exact(&mut data).ok()?;
    if masked {
        for (i, b) in data.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
    }
    serde_json::from_slice(&data).ok()
}

fn send_ws_unmasked(writer: &mut UnixStream, payload: &[u8]) {
    let mut hdr = vec![0x81u8];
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

fn ws_accept(key: &str) -> String {
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    b64(&sha1(&input))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (
        0x6745_2301u32,
        0xEFCD_AB89u32,
        0x98BA_DCFEu32,
        0x1032_5476u32,
        0xC3D2_E1F0u32,
    );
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
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, h) in [h0, h1, h2, h3, h4].iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&h.to_be_bytes());
    }
    out
}

fn b64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        s.push(T[((n >> 18) & 63) as usize] as char);
        s.push(T[((n >> 12) & 63) as usize] as char);
        s.push(if chunk.len() > 1 {
            T[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        s.push(if chunk.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    s
}
