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

fn ordered_replies(mut child: std::process::Child, requests: &[Value]) -> Vec<Value> {
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut replies = Vec::new();
    for request in requests {
        writeln!(stdin, "{request}").unwrap();
        if let Some(id) = request.get("id") {
            let mut line = String::new();
            assert_ne!(stdout.read_line(&mut line).unwrap(), 0);
            let response: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(&response["id"], id);
            replies.push(response);
        }
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    replies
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
    let root = temp_dir("cx");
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
    let receipts_srv = rcpt.clone();
    let checkpoint = move |call: &str, thread: &str, turn: Option<&str>, executed: Value| {
        let path = receipts_srv.join(format!("{}.json", mcp_kit::sha256_hex(call.as_bytes())));
        let record: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(record["state"], "started");
        let outcome = &record["outcome"];
        assert_eq!(outcome["state"], "delivery_unknown");
        assert_eq!(outcome["thread_id"], thread);
        assert_eq!(outcome["turn_id"].as_str(), turn);
        assert_eq!(outcome["executed"], executed);
    };

    // Mock official app-server daemon handling multiple sequential connections!
    let server = thread::spawn(move || {
        let mut active_steer_phase = false;
        for conn in listener.incoming().take(9) {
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

            let mut started = false;
            while let Some(msg) = read_ws_json(&mut reader) {
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);
                let resp = match method {
                    "initialize" => {
                        Some(json!({"id": id, "result": {"userAgent": "mock/0.171.0"}}))
                    }
                    "initialized" => None,
                    "thread/loaded/list" => {
                        Some(json!({"id": id, "result": {"data": ["tid-1"], "nextCursor": null}}))
                    }
                    "thread/list" => {
                        let params = &msg["params"];
                        if params.get("cursor").is_some() {
                            assert_eq!(
                                params,
                                &json!({"limit": 7, "cursor": "next", "sourceKinds": ["exec"], "modelProviders": []})
                            );
                        } else {
                            assert_eq!(params, &json!({"limit": 20}));
                        }
                        Some(json!({"id": id, "result": {"data": [], "nextCursor": null}}))
                    }
                    "modelProvider/list" => {
                        Some(json!({"id": id, "result": {"data": [{"id": "openai"}]}}))
                    }
                    "config/read" => Some(
                        json!({"id": id, "result": {"config": {"model": "gpt-5.4", "model_provider": "openai", "secret_token": "MUST_NOT_LEAK"}}}),
                    ),
                    "thread/start" => {
                        Some(json!({"id": id, "result": {"thread": {"id": "tid-new-1"}}}))
                    }
                    "turn/start" => {
                        checkpoint("c-start-1", "tid-new-1", None, json!("unknown"));
                        turn_count_srv.fetch_add(1, Ordering::SeqCst);
                        started = true;
                        Some(json!({"id": id, "result": {"turn": {"id": "turn-1"}}}))
                    }
                    "thread/read" => {
                        let tid = msg["params"]["threadId"].as_str().unwrap_or("");
                        if started {
                            assert_eq!(
                                msg["params"],
                                json!({"threadId":"tid-new-1","includeTurns":false})
                            );
                            checkpoint("c-start-1", tid, Some("turn-1"), json!(true));
                        }
                        if tid == "tid-steer" {
                            if active_steer_phase {
                                assert_eq!(msg["params"]["includeTurns"], false);
                                checkpoint("c-steer-1", tid, Some("turn-live-9"), json!(true));
                            }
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
                        } else {
                            Some(json!({
                                "id": id,
                                "result": {
                                    "thread": {
                                        "id": tid,
                                        "status": {"type": "idle", "activeFlags": []},
                                        "cwd": "/tmp",
                                        "name": "Demo",
                                        "modelProvider": "openai",
                                        "turns": []
                                    }
                                }
                            }))
                        }
                    }
                    "thread/turns/list" => {
                        let p = &msg["params"];
                        let turn = match p["threadId"].as_str() {
                            Some("tid-new-1") => "turn-1",
                            Some("tid-steer") if active_steer_phase => "turn-live-9",
                            _ => panic!("not the requested thread"),
                        };
                        assert_eq!(p["itemsView"], "notLoaded");
                        Some(json!({"id":id,"result":{"data":[{"id":turn,"status":"completed"}]}}))
                    }
                    "thread/items/list" => {
                        let p = &msg["params"];
                        if started || p["threadId"] == "tid-steer" {
                            let (tid, turn, text) = if started {
                                ("tid-new-1", "turn-1", "Hello from Codex 0.177.3")
                            } else {
                                assert!(active_steer_phase);
                                ("tid-steer", "turn-live-9", "steered ok")
                            };
                            assert_eq!(
                                p,
                                &json!({"threadId":tid,"turnId":turn,"sortDirection":"asc","limit":100,"cursor":null})
                            );
                            Some(
                                json!({"id":id,"result":{"data":[{"turnId":turn,"item":{"id":"a1","type":"agentMessage","text":text}}]}}),
                            )
                        } else {
                            assert_eq!(p["threadId"], "tid-new-1");
                            assert_eq!(p["turnId"], "turn-1");
                            assert_eq!(p["sortDirection"], "desc");
                            Some(json!({"id":id,"result":{"data":[
                                {"turnId":"turn-1","item":{"type":"agentMessage","phase":"commentary","text":"progress"}},
                                {"turnId":"turn-1","item":{"type":"agentMessage","phase":"final_answer","text":"original final"}}
                            ]}}))
                        }
                    }
                    "turn/steer" => {
                        checkpoint(
                            "c-steer-1",
                            "tid-steer",
                            Some("turn-live-9"),
                            json!("unknown"),
                        );
                        assert_eq!(msg["params"]["expectedTurnId"], "turn-live-9");
                        active_steer_phase = true;
                        Some(json!({"id": id, "result": {"turnId":"turn-live-9"}}))
                    }
                    "turn/interrupt" => {
                        checkpoint(
                            "c-int-1",
                            "tid-steer",
                            Some("turn-live-9"),
                            json!("unknown"),
                        );
                        assert_eq!(msg["params"]["turnId"], "turn-live-9");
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

    let child = Command::new(bin())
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
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"c-start-1","prompt":"hello","wait_ms":3000}}}),
        // Duplicate retry with same call_id -> replayed from receipt without calling turn/start again!
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"recovery","action":"start","call_id":"c-start-1","prompt":"hello","wait_ms":3000}}}),
        // Steer with auto-resolved expected_turn_id
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"steer","call_id":"c-steer-1","thread_id":"tid-steer","prompt":"change course","wait_ms":1000}}}),
        // Interrupt with explicit turn_id
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"interrupt","call_id":"c-int-1","thread_id":"tid-steer","turn_id":"turn-live-9"}}}),
        // Extension catalog + call (thread_rename + account_usage)
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"thread_rename","intent":"fresh","call_id":"rename-1","arguments":{"thread_id":"tid-new-1","name":"Renamed"}}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"account_usage","arguments":{}}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"codex_threads","arguments":{"action":"list"}}}),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"codex_threads","arguments":{"action":"list","limit":7,"cursor":"next","source_kinds":["exec"],"all_model_providers":true}}}),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"codex_call","arguments":{"action":"thread_rename","intent":"recovery","call_id":"rename-1","arguments":{"thread_id":"tid-new-1","name":"Renamed"}}}}),
        json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"wait","thread_id":"tid-new-1","turn_id":"turn-1"}}}),
    ];
    let lines = ordered_replies(child, &reqs);
    server.join().unwrap();
    assert_eq!(lines.len(), 13);
    let waited: Value =
        serde_json::from_str(lines[12]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(waited["final_answer"], "original final");
    assert_eq!(waited["latest_message"], "progress");
    assert_eq!(waited["executed"], false);
    assert_eq!(
        fs::read_dir(&rcpt)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .count(),
        4
    );

    // 5 static tools + codex_mutate (all uniform readOnlyHint=true)
    let tools = lines[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    assert!(tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));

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
    assert_eq!(t1["assistant_text"], "Hello from Codex 0.177.3");
    assert_eq!(t1["turn_id"], "turn-1");
    assert_eq!(t1["replay_safe"], true);

    let t1_replay: Value =
        serde_json::from_str(lines[4]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(t1_replay["replayed_from_receipt"], true);
    assert_eq!(turn_start_count.load(Ordering::SeqCst), 1);
    let hidden = root.join("hidden");
    fs::rename(&rcpt, &hidden).unwrap();
    fs::write(&rcpt, b"unavailable").unwrap();
    let child = Command::new(bin())
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("TERMUX_CODEX_RECEIPT_DIR", &rcpt)
        .env_remove("CODEX_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for line in ordered_replies(child, &[reqs[4].clone(), reqs[11].clone()]) {
        let outcome: Value =
            serde_json::from_str(line["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(outcome["state"], "delivery_unknown");
        assert_eq!(outcome["executed"], "unknown");
    }
    fs::remove_file(&rcpt).unwrap();
    fs::rename(&hidden, &rcpt).unwrap();

    // steer + interrupt + extensions
    let steer: Value =
        serde_json::from_str(lines[5]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(steer["state"], "settled");
    assert_eq!(steer["turn_id"], "turn-live-9");
    assert_eq!(steer["assistant_text"], "steered ok");
    let intr: Value =
        serde_json::from_str(lines[6]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(intr["state"], "interrupted");
    assert_eq!(lines[7]["result"]["isError"], false);
    assert_eq!(lines[8]["result"]["isError"], false);
    assert_eq!(lines[9]["result"]["isError"], false);
    assert_eq!(lines[10]["result"]["isError"], false);
    let recovered: Value =
        serde_json::from_str(lines[11]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(recovered["replayed_from_receipt"], true);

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
        .env_remove("TERMUX_CODEX_NATIVE_MODE")
        .env_remove("TERMUX_CODEX_SCOPED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_NAME")
        .env_remove("TERMUX_CODEX_PINNED_READ_REFERENCE")
        .output()
        .unwrap();
    assert!(desc.status.success());
    let desc_val: Value = serde_json::from_slice(&desc.stdout).unwrap();
    let desc_tools = desc_val["tools"].as_array().unwrap();
    assert_eq!(desc_tools.len(), 6);
    assert!(desc_tools
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));

    let desc_curated = Command::new(bin())
        .arg("--describe-tools")
        .env("TERMUX_CODEX_NATIVE_MODE", "prod-curated")
        .env_remove("TERMUX_CODEX_SCOPED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_NAME")
        .env_remove("TERMUX_CODEX_PINNED_READ_REFERENCE")
        .output()
        .unwrap();
    assert!(desc_curated.status.success());
    let desc_curated_val: Value = serde_json::from_slice(&desc_curated.stdout).unwrap();
    assert_eq!(desc_curated_val["tools"].as_array().unwrap().len(), 5);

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
        let child = Command::new(bin())
            .env("HOME", &home)
            .env("TMPDIR", &tmp)
            .env("TERMUX_CODEX_RECEIPT_DIR", &rcpt)
            .env_remove("CODEX_HOME")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        ordered_replies(child, reqs)
    };

    // Daemon stopped: test codex_turn(start) + strict rejections
    let down_res = run_stdio(&[
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"retry-after-start","prompt":"hi","wait_ms":1000}}}),
        // Non-string profile rejected
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codex_status","arguments":{"profile":123}}}),
        // Invalid approval_policy rejected
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"bad-ap","prompt":"hi","approval_policy":"yolo"}}}),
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
    // Also exercise polling recovery, rollout absence and mid-poll disconnect.
    let sock_path = tmp.join("mock-recover.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    std::os::unix::fs::symlink(
        "/proc/self/fd/35/mock-recover.sock",
        codex_home.join("app-server-control/app-server-control.sock"),
    )
    .unwrap();

    let srv = thread::spawn(move || {
        for (conn_idx, conn) in listener.incoming().take(17).enumerate() {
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

            let mut polls = 0;
            while let Some(msg) = read_ws_json(&mut reader) {
                let method = msg["method"].as_str().unwrap_or("");
                let id = msg.get("id").and_then(Value::as_u64);
                let resp = match method {
                    "initialize" => {
                        Some(json!({"id": id, "result": {"userAgent": "mock/0.171.0"}}))
                    }
                    "initialized" => None,
                    "thread/start" => {
                        Some(json!({"id": id, "result": {"thread": {"id": "tid-rec"}}}))
                    }
                    "turn/start" => Some(json!({"id": id, "result": {"turn": {"id": "turn-rec"}}})),
                    "thread/read" => {
                        if conn_idx >= 5 {
                            thread::sleep(std::time::Duration::from_millis(8));
                        }
                        assert_eq!(
                            msg["params"],
                            json!({"threadId":"tid-rec","includeTurns":false})
                        );
                        Some(
                            json!({"id":id,"result":{"thread":{"id":"tid-rec","status":{"type":"idle","activeFlags":[]}}}}),
                        )
                    }
                    "thread/turns/list" => {
                        assert_eq!(
                            msg["params"],
                            json!({"threadId":"tid-rec","itemsView":"notLoaded","limit":16,"sortDirection":"desc","cursor":null})
                        );
                        if conn_idx == 4 {
                            // Abrupt daemon disconnect after turn admission.
                            break;
                        }
                        polls += 1;
                        if polls == 1 && conn_idx < 5 {
                            send_ws_unmasked(
                                &mut writer,
                                json!({
                                    "id": id, "error": {"code": -32603, "message": "empty rollout"}
                                })
                                .to_string()
                                .as_bytes(),
                            );
                            continue;
                        }
                        let turns = match conn_idx {
                            12 if polls >= 2 => json!([{"id":"turn-rec","status":"completed"}]),
                            13 => {
                                json!([{"id":"turn-rec","status":"interrupted","startedAt":100,"completedAt":101}])
                            }
                            14 if polls >= 2 => break,
                            9..=16 => {
                                json!([{"id":"next","status":"completed","completedAt":115},{"id":"turn-rec","status":"interrupted","completedAt":null}])
                            }
                            0 => {
                                json!([{"id":"turn-rec","status":"completed"}])
                            }
                            1 | 5..=7 => json!([{"id":"turn-rec","status":"inProgress"}]),
                            8 => json!([{"id":"turn-rec","status":"completed"}]),
                            2 => json!([{"id":"turn-rec","status":"failed"}]),
                            _ => json!([{"id":"different-turn","status":"completed"}]),
                        };
                        Some(json!({"id":id,"result":{"data":turns}}))
                    }
                    "thread/items/list" => {
                        let p = &msg["params"];
                        assert_eq!(p["threadId"], "tid-rec");
                        assert_eq!(p["turnId"], "turn-rec");
                        assert_eq!(p["limit"], 100);
                        assert_eq!(p["sortDirection"], "asc");
                        if conn_idx == 8 {
                            let n = p["cursor"]
                                .as_str()
                                .unwrap_or("0")
                                .parse::<usize>()
                                .unwrap();
                            assert!(n < 5);
                            let entries:Vec<_>=(0..100).map(|j|json!({"turnId":"turn-rec","item":{"type":"agentMessage","id":format!("{n}-{j}"),"text":"not complete"}})).collect();
                            send_ws_unmasked(&mut writer,json!({"id":id,"result":{"data":entries,"nextCursor":(n+1).to_string()}}).to_string().as_bytes());
                            continue;
                        }
                        assert!(matches!(conn_idx,0..=2|5..=7|12|13));
                        assert_eq!(p["cursor"], Value::Null);
                        let items = if conn_idx == 0 {
                            json!([{"turnId":"turn-rec","item":{"id":"r1","type":"agentMessage","text":"recovered!"}}])
                        } else {
                            json!([])
                        };
                        Some(json!({"id":id,"result":{"data":items}}))
                    }
                    _ => Some(json!({"id": id, "result": {}})),
                };
                if let Some(r) = resp {
                    send_ws_unmasked(&mut writer, r.to_string().as_bytes());
                }
            }
        }
    });

    let interrupted_start = |id: u64, call: &str, wait: u64, intent: &str| {
        json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"codex_turn",
            "arguments":{"intent":intent,"action":"start","call_id":call,"prompt":"local fixture","wait_ms":wait}}
        })
    };
    let up_res = run_stdio(&[
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        // Same call_id that failed when daemon was down now succeeds!
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"retry-after-start","prompt":"hi","wait_ms":3000}}}),
        // Reusing same call_id with DIFFERENT prompt -> codex_call_id_payload_conflict (without opening daemon)!
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"retry-after-start","prompt":"DIFFERENT","wait_ms":3000}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"active-after-error","prompt":"active","wait_ms":500}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"failed-after-error","prompt":"fail","wait_ms":500}}}),
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"different-after-error","prompt":"different","wait_ms":500}}}),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"crash-mid-poll","prompt":"crash","wait_ms":60000}}}),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"wait0","prompt":"short","wait_ms":0}}}),
        json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"wait1","prompt":"short","wait_ms":1}}}),
        json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"wait40","prompt":"short","wait_ms":40}}}),
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"fresh","action":"start","call_id":"exhausted","prompt":"long","wait_ms":3000}}}),
        json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"codex_turn","arguments":{"intent":"recovery","action":"start","call_id":"exhausted","prompt":"long","wait_ms":3000}}}),
        interrupted_start(13, "uncertain-0", 0, "fresh"),
        interrupted_start(14, "uncertain-1", 1, "fresh"),
        interrupted_start(15, "uncertain-repeat", 310, "fresh"),
        interrupted_start(16, "verified-later", 2000, "fresh"),
        interrupted_start(17, "verified-stop", 0, "fresh"),
        interrupted_start(18, "drop-after-uncertain", 2000, "fresh"),
        json!({"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"wait","thread_id":"tid-rec","turn_id":"turn-rec","wait_ms":0}}}),
        json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"codex_turn","arguments":{"action":"wait","thread_id":"tid-rec","turn_id":"turn-rec","wait_ms":1000,"status_only":true}}}),
        interrupted_start(21, "uncertain-0", 0, "recovery"),
    ]);
    srv.join().unwrap();

    let r_ok: Value =
        serde_json::from_str(up_res[1]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r_ok["state"], "settled");
    assert_eq!(r_ok["assistant_text"], "recovered!");
    assert!(r_ok.get("poll_error").is_none());

    let r_conf: Value =
        serde_json::from_str(up_res[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(r_conf["error"], "codex_call_id_payload_conflict");
    assert_eq!(up_res[2]["result"]["isError"], true);

    let read_reply = |idx: usize| -> Value {
        serde_json::from_str(
            up_res[idx]["result"]["content"][0]["text"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    let active = read_reply(3);
    assert_eq!(active["state"], "in_progress");
    assert_eq!(active["turn_status"], "inProgress");
    assert!(active.get("poll_error").is_none());
    let failed = read_reply(4);
    assert_eq!(failed["state"], "settled");
    assert_eq!(failed["turn_status"], "failed");
    assert!(failed.get("poll_error").is_none());
    let unconfirmed = read_reply(5);
    assert_eq!(unconfirmed["state"], "delivery_unknown");
    assert_eq!(unconfirmed["turn_status"], "unknown");
    assert!(unconfirmed["poll_error"]
        .as_str()
        .unwrap()
        .contains("empty rollout"));

    let r_crash = read_reply(6);
    assert_eq!(r_crash["state"], "delivery_unknown");
    assert!(r_crash["poll_error"].is_string());
    assert!(
        r_crash["waited_ms"].as_u64().unwrap() < 5_000,
        "must break immediately on disconnect, got {r_crash}"
    );

    for index in 7..=9 {
        let r = read_reply(index);
        assert_eq!(r["state"], "in_progress");
        assert_eq!(r["turn_status"], "inProgress");
        assert!(r.get("poll_error").is_none());
    }
    for index in 10..=11 {
        let r = read_reply(index);
        assert_eq!(r["state"], "delivery_unknown");
        assert_eq!(r["executed"], true);
        assert_eq!(r["thread_id"], "tid-rec");
        assert_eq!(r["turn_id"], "turn-rec");
        assert_eq!(r["assistant_text"], "");
        assert!(r["poll_error"]
            .as_str()
            .unwrap()
            .contains("RPC budget exhausted"));
    }
    assert_eq!(read_reply(11)["replayed_from_receipt"], true);

    for i in [12, 13, 14, 17, 20] {
        let r = read_reply(i);
        assert_eq!(r["state"], "delivery_unknown");
        assert_eq!(r["turn_status"], "unknown");
        assert_eq!(r["thread_id"], "tid-rec");
        assert_eq!(r["turn_id"], "turn-rec");
        assert_eq!(r["executed"], true);
        assert!(r["poll_error"].as_str().is_some_and(|v| if i == 17 {
            !v.contains("interruption unconfirmed")
        } else {
            v.contains("interruption unconfirmed")
        }));
    }
    assert_eq!(read_reply(20)["replayed_from_receipt"], true);
    let ledger = |name: &str| -> Value {
        let file = rcpt.join(format!("{}.json", mcp_kit::sha256_hex(name.as_bytes())));
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    };
    for key in [
        "uncertain-0",
        "uncertain-1",
        "uncertain-repeat",
        "drop-after-uncertain",
    ] {
        assert_eq!(ledger(key)["state"], "started");
    }
    for (index, call, status) in [
        (15, "verified-later", "completed"),
        (16, "verified-stop", "interrupted"),
    ] {
        assert_eq!(read_reply(index)["turn_status"], status);
        assert_eq!(ledger(call)["state"], "settled");
    }
    for i in [18, 19] {
        let r = read_reply(i);
        assert_eq!(r["state"], "delivery_unknown");
        assert_eq!(r["executed"], false);
        assert_eq!(r["error"], "codex_turn_observation_incomplete");
        assert_eq!(r["turn_id"], "turn-rec");
        assert!(r["detail"]
            .as_str()
            .unwrap()
            .contains("interruption unconfirmed"));
    }
    let _ = fs::remove_dir_all(&root);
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

#[test]
fn native_mode_selection_keeps_curated_closed_and_daemon_native_non_poisoning_when_stopped() {
    let root = temp_dir("c1773");
    let home = root.join("home");
    let tmp = root.join("tmp");
    let receipt = root.join("receipt");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&tmp).unwrap();

    // 1) Explicit prod-curated without pinned/scoped env stays closed (5 tools, 10 actions).
    let child = Command::new(bin())
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("TERMUX_CODEX_RECEIPT_DIR", &receipt)
        .env("TERMUX_CODEX_NATIVE_MODE", "prod-curated")
        .env_remove("CODEX_HOME")
        .env_remove("TERMUX_CODEX_SCOPED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_NAME")
        .env_remove("TERMUX_CODEX_PINNED_READ_REFERENCE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"codex_catalog","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"codex_mutate","arguments":{
            "action":"fs/writeFile","call_id":"x","intent":"fresh","arguments":{"path":"/fixture/x","dataBase64":"eA=="}}}}),
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"codex_call","arguments":{
            "action":"fs/readFile","arguments":{"path":"/fixture/x"}}}}),
    ];
    let replies = ordered_replies(child, &requests);
    let tool_defs = replies[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tool_defs.len(), 5);
    assert!(tool_defs
        .iter()
        .all(|t| t["annotations"]["readOnlyHint"] == true));
    let parse = |replies: &[Value], n: usize| -> Value {
        serde_json::from_str(replies[n]["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(parse(&replies, 2)["count"], 10);
    assert_eq!(parse(&replies, 3)["error"], "codex_native_not_qualified");
    assert_eq!(parse(&replies, 4)["error"], "codex_native_not_qualified");
    assert!(!receipt.exists());

    // 2) Default (unset) and candidate-full expose 6 uniform readOnlyHint=true tools and all 9 native RPCs,
    //    and fail closed without poisoning receipts when the Codex daemon is stopped.
    for mode in [None, Some("candidate-full")] {
        let mut cmd = Command::new(bin());
        cmd.env("HOME", &home)
            .env("TMPDIR", &tmp)
            .env("TERMUX_CODEX_RECEIPT_DIR", &receipt)
            .env_remove("CODEX_HOME")
            .env_remove("TERMUX_CODEX_SCOPED_READ_ROOT")
            .env_remove("TERMUX_CODEX_PINNED_READ_ROOT")
            .env_remove("TERMUX_CODEX_PINNED_READ_NAME")
            .env_remove("TERMUX_CODEX_PINNED_READ_REFERENCE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match mode {
            Some(m) => {
                cmd.env("TERMUX_CODEX_NATIVE_MODE", m);
            }
            None => {
                cmd.env_remove("TERMUX_CODEX_NATIVE_MODE");
            }
        }
        let replies = ordered_replies(cmd.spawn().unwrap(), &requests);
        let tool_defs = replies[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(tool_defs.len(), 6);
        assert!(tool_defs
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true));
        assert!(tool_defs.iter().any(|t| t["name"] == "codex_mutate"));
        let catalog = parse(&replies, 2);
        assert_eq!(catalog["count"], 19);
        assert_eq!(
            catalog["actions"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|a| a["kind"] == "native")
                .count(),
            9
        );
        assert_eq!(parse(&replies, 3)["error"], "codex_native_authority_denied");
        assert_eq!(parse(&replies, 4)["error"], "codex_native_authority_denied");
        assert!(!receipt.exists());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn daemon_native_nine_rpcs_end_to_end_over_mock_daemon() {
    let root = temp_dir("cn9");
    let home = root.join("home");
    let tmp = root.join("tmp");
    let rcpt = root.join("rcpt");
    let codex_home = home.join(".codex");
    fs::create_dir_all(codex_home.join("app-server-control")).unwrap();
    fs::create_dir_all(&tmp).unwrap();
    DirBuilder::new().mode(0o700).create(&rcpt).unwrap();

    let sock_path = tmp.join("mock-native.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    std::os::unix::fs::symlink(
        "/proc/self/fd/35/mock-native.sock",
        codex_home.join("app-server-control/app-server-control.sock"),
    )
    .unwrap();

    let exec_started = Arc::new(AtomicUsize::new(0));
    let exec_started_srv = Arc::clone(&exec_started);
    let server = thread::spawn(move || {
        // 8 fs/* connections (7 distinct + 1 format=text read) + 1 shared command/exec+terminate connection = 9
        for conn in listener.incoming().take(9) {
            let stream = conn.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut key = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(rest) = line.strip_prefix("Sec-WebSocket-Key:") {
                    key = rest.trim().to_owned();
                }
            }
            let accept = ws_accept(&key);
            write!(
                writer,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .unwrap();
            writer.flush().unwrap();

            let mut pending_exec_id: Option<Value> = None;
            while let Some(msg) = read_ws_json(&mut reader) {
                let Some(method) = msg.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let Some(id) = msg.get("id").cloned() else {
                    continue;
                };
                match method {
                    "initialize" => {
                        let resp =
                            json!({"jsonrpc":"2.0","id":id,"result":{"userAgent":"mock-0.177.3"}});
                        send_ws_unmasked(&mut writer, resp.to_string().as_bytes());
                    }
                    "fs/createDirectory" | "fs/writeFile" | "fs/copy" | "fs/remove" => {
                        let resp = json!({"jsonrpc":"2.0","id":id,"result":{}});
                        send_ws_unmasked(&mut writer, resp.to_string().as_bytes());
                    }
                    "fs/getMetadata" => {
                        let resp = json!({"jsonrpc":"2.0","id":id,"result":{"isFile":true,"isDirectory":false,"sizeBytes":5}});
                        send_ws_unmasked(&mut writer, resp.to_string().as_bytes());
                    }
                    "fs/readDirectory" => {
                        let resp = json!({"jsonrpc":"2.0","id":id,"result":{"entries":[{"fileName":"a.txt","isFile":true,"isDirectory":false}]}});
                        send_ws_unmasked(&mut writer, resp.to_string().as_bytes());
                    }
                    "fs/readFile" => {
                        let resp =
                            json!({"jsonrpc":"2.0","id":id,"result":{"dataBase64":"aGVsbG8="}});
                        send_ws_unmasked(&mut writer, resp.to_string().as_bytes());
                    }
                    "command/exec" => {
                        exec_started_srv.fetch_add(1, Ordering::SeqCst);
                        pending_exec_id = Some(id);
                    }
                    "command/exec/terminate" => {
                        let resp = json!({"jsonrpc":"2.0","id":id,"result":{}});
                        send_ws_unmasked(&mut writer, resp.to_string().as_bytes());
                        if let Some(eid) = pending_exec_id.take() {
                            let exec_resp = json!({"jsonrpc":"2.0","id":eid,"result":{"exitCode":137,"stdout":"","stderr":"killed"}});
                            send_ws_unmasked(&mut writer, exec_resp.to_string().as_bytes());
                        }
                    }
                    other => panic!("unexpected mock daemon RPC: {other}"),
                }
            }
        }
    });

    let mcp_sock = tmp.join("mcp.sock");
    let mut child = Command::new(bin())
        .arg("--unix-socket")
        .arg(&mcp_sock)
        .env("HOME", &home)
        .env("TMPDIR", &tmp)
        .env("TERMUX_CODEX_RECEIPT_DIR", &rcpt)
        .env_remove("CODEX_HOME")
        .env_remove("TERMUX_CODEX_NATIVE_MODE")
        .env_remove("TERMUX_CODEX_SCOPED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_ROOT")
        .env_remove("TERMUX_CODEX_PINNED_READ_NAME")
        .env_remove("TERMUX_CODEX_PINNED_READ_REFERENCE")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    for _ in 0..100 {
        if mcp_sock.exists() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(mcp_sock.exists());

    let http_call = |req: &Value| -> Value {
        let body = req.to_string();
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let mut s = UnixStream::connect(&mcp_sock).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let (_, json_body) = resp.split_once("\r\n\r\n").unwrap();
        let rpc: Value = serde_json::from_str(json_body).unwrap();
        serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };

    // Exercise all 7 fs/* RPCs + format=text + recovery replay (no re-dispatch)
    for (id, tool, args) in [
        (
            1,
            "codex_mutate",
            json!({"action":"fs/createDirectory","call_id":"m1","intent":"fresh","arguments":{"path":"/work/dir"}}),
        ),
        (
            2,
            "codex_mutate",
            json!({"action":"fs/writeFile","call_id":"m2","intent":"fresh","arguments":{"path":"/work/dir/a.txt","dataBase64":"aGVsbG8="}}),
        ),
        (
            3,
            "codex_call",
            json!({"action":"fs/getMetadata","arguments":{"path":"/work/dir/a.txt"}}),
        ),
        (
            4,
            "codex_call",
            json!({"action":"fs/readDirectory","arguments":{"path":"/work/dir"}}),
        ),
        (
            5,
            "codex_call",
            json!({"action":"fs/readFile","arguments":{"path":"/work/dir/a.txt"}}),
        ),
        (
            6,
            "codex_call",
            json!({"action":"fs/readFile","format":"text","arguments":{"path":"/work/dir/a.txt"}}),
        ),
        (
            7,
            "codex_mutate",
            json!({"action":"fs/copy","call_id":"m3","intent":"fresh","arguments":{"sourcePath":"/work/dir/a.txt","destinationPath":"/work/dir/b.txt"}}),
        ),
        (
            8,
            "codex_mutate",
            json!({"action":"fs/remove","call_id":"m4","intent":"fresh","arguments":{"path":"/work/dir/b.txt"}}),
        ),
    ] {
        let out = http_call(
            &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}}),
        );
        assert_eq!(out["state"], "ok", "{out}");
        if id == 6 {
            assert_eq!(out["data"]["text"], "hello");
        }
    }
    let replay = http_call(
        &json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"codex_mutate","arguments":{
        "action":"fs/writeFile","call_id":"m2","intent":"recovery","arguments":{"path":"/work/dir/a.txt","dataBase64":"aGVsbG8="}}}}),
    );
    assert_eq!(replay["replayed_from_receipt"], true);

    // Exercise command/exec concurrently with command/exec/terminate on the exact owning connection
    let exec_sock = mcp_sock.clone();
    let exec_thread = thread::spawn(move || {
        let body = json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"codex_mutate","arguments":{
            "action":"command/exec","call_id":"exec-1","intent":"fresh",
            "arguments":{"command":["sleep","30"],"processId":"proc-1","cwd":"/work","timeoutMs":15000,"outputBytesCap":1024}}}}).to_string();
        let raw = format!(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let mut s = UnixStream::connect(&exec_sock).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let (_, json_body) = resp.split_once("\r\n\r\n").unwrap();
        let rpc: Value = serde_json::from_str(json_body).unwrap();
        serde_json::from_str::<Value>(rpc["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    });

    for _ in 0..100 {
        if exec_started.load(Ordering::SeqCst) > 0 {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(exec_started.load(Ordering::SeqCst), 1);

    // Wrong original_call_id must be denied before dispatch
    let wrong_orig = http_call(
        &json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"codex_mutate","arguments":{
        "action":"command/exec/terminate","call_id":"term-bad","original_call_id":"wrong-exec","intent":"fresh",
        "arguments":{"processId":"proc-1"}}}}),
    );
    assert_eq!(wrong_orig["error"], "codex_native_authority_denied");

    // Matching original_call_id terminates on the same WebSocket connection
    let term_ok = http_call(
        &json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"codex_mutate","arguments":{
        "action":"command/exec/terminate","call_id":"term-1","original_call_id":"exec-1","intent":"fresh",
        "arguments":{"processId":"proc-1"}}}}),
    );
    assert_eq!(term_ok["state"], "ok", "{term_ok}");
    assert_eq!(term_ok["quiescence"], "unverified");

    let exec_out = exec_thread.join().unwrap();
    assert_eq!(exec_out["state"], "ok", "{exec_out}");
    assert_eq!(exec_out["data"]["exitCode"], 137);

    let _ = child.kill();
    let _ = child.wait();
    server.join().unwrap();
    let _ = fs::remove_dir_all(root);
}
