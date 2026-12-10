//! Compiled-binary stdio JSON-RPC E2E tests for `termux-chatgpt-mcp` (`@TermuxChatGPT`).

use serde_json::{json, Value};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

static SEQ: AtomicU64 = AtomicU64::new(1);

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
    let d = std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    DirBuilder::new().mode(0o700).create(&d).unwrap();
    d
}

fn write_private_token(dir: &Path, token: &str) -> PathBuf {
    let p = dir.join("control.token");
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&p)
        .unwrap();
    writeln!(f, "{token}").unwrap();
    p
}

fn run_mcp_session(
    provider_url: &str,
    token_path: &Path,
    receipt_dir: &Path,
    requests: &[Value],
) -> Vec<Value> {
    let bin = env!("CARGO_BIN_EXE_termux-chatgpt-mcp");
    let child = Command::new(bin)
        .env("HOME", receipt_dir.parent().unwrap())
        .env("CHATGPT_PROVIDER_URL", provider_url)
        .env("CHATGPT_PROVIDER_TOKEN_FILE", token_path)
        .env("TERMUX_CHATGPT_RECEIPT_DIR", receipt_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    ordered_replies(child, requests)
}

fn tool_payload(resp: &Value) -> (Value, bool) {
    let is_err = resp["result"]["isError"].as_bool().unwrap();
    let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
    (serde_json::from_str(txt).unwrap(), is_err)
}

fn start_mock_provider(
    expected_token: String,
    send_counter: Arc<AtomicUsize>,
    lost_send_observation: Option<Arc<AtomicUsize>>,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let handle = thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut req_line = String::new();
            if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                continue;
            }
            let parts: Vec<&str> = req_line.split_whitespace().collect();
            if parts.len() < 2 {
                continue;
            }
            let method = parts[0].to_owned();
            let path = parts[1].to_owned();

            let mut content_len = 0usize;
            let mut auth_header = String::new();
            loop {
                let mut h = String::new();
                if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        content_len = v.trim().parse().unwrap_or(0);
                    } else if k.eq_ignore_ascii_case("authorization") {
                        auth_header = v.trim().to_owned();
                    }
                }
            }
            let mut body_buf = vec![0u8; content_len];
            if content_len > 0 {
                let _ = reader.read_exact(&mut body_buf);
            }
            let body_json: Value = serde_json::from_slice(&body_buf).unwrap_or(Value::Null);

            if path == "/__shutdown" {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
                break;
            }
            if path == "/healthz" {
                let resp = json!({"ok": true, "service": "chatgpt-provider"}).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                continue;
            }

            if auth_header != format!("Bearer {expected_token}") {
                let resp = json!({"state":"error","error":"control_auth_rejected"}).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
                continue;
            }

            if method == "POST" && path == "/control/send" && lost_send_observation.is_some() {
                // Simulate mid-flight transport disconnect right after accepting request.
                eprintln!("fixture send: {body_json}");
                send_counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
                continue;
            }

            if path == "/control/observe" && lost_send_observation.is_some() {
                eprintln!("fixture observe: {body_json}");
            }
            let resp_val = match (method.as_str(), path.as_str()) {
                ("POST", "/control/observe")
                    if lost_send_observation
                        .as_ref()
                        .is_some_and(|mode| [7, 8].contains(&mode.load(Ordering::SeqCst))) =>
                {
                    let m = lost_send_observation
                        .as_ref()
                        .unwrap()
                        .load(Ordering::SeqCst);
                    let exact_origin = body_json["chat_id"] == "o1-chat"
                        && body_json["account_id"] == "o1-account"
                        && body_json["project_id"].is_null()
                        && body_json["user_message_id"] == "o1-user"
                        && body_json["parent_message_id"] == "o1-parent";
                    if (m == 7 && body_json["local_only"] != true) || (m == 8 && !exact_origin) {
                        json!({"state":"not_found","lane_id":body_json["lane_id"]})
                    } else {
                        json!({"state":"settled","lane_id":body_json["lane_id"],
                            "chat_id":"o1-chat","account_id":"o1-account","project_id":null,
                            "user_message_id":"o1-user","parent_message_id":"o1-parent",
                            "generating":false,"message_id":if m==7 {Value::Null}else{json!("o1-final")},
                            "output_unavailable":m==7,"assistant_text":if m==7 {""}else{"LATE_OWNER_FINAL"}})
                    }
                }
                // A remote graph can prove the supplied foreign anchor, but it
                // cannot supply the first admission identity for this receipt.
                ("POST", "/control/observe")
                    if lost_send_observation
                        .as_ref()
                        .is_some_and(|mode| mode.load(Ordering::SeqCst) == 5) =>
                {
                    if body_json["local_only"] != true && body_json["chat_id"] == "other-chat" {
                        json!({"state":"settled","lane_id":body_json["lane_id"],
                            "chat_id":"other-chat","account_id":"fixture-account","project_id":null,
                            "user_message_id":"other-user","parent_message_id":"other-parent",
                            "assistant_text":"FOREIGN_RESULT"})
                    } else {
                        json!({"state":"not_found","lane_id":body_json["lane_id"]})
                    }
                }
                ("POST", "/control/observe")
                    if lost_send_observation
                        .as_ref()
                        .is_some_and(|mode| mode.load(Ordering::SeqCst) == 6) =>
                {
                    if body_json["local_only"] == true {
                        json!({"state":"settled","lane_id":body_json["lane_id"],
                            "chat_id":"expected-chat","account_id":"fixture-account","project_id":null,
                            "user_message_id":"original-user","parent_message_id":"original-parent",
                            "assistant_text":"ORIGINAL_RESULT"})
                    } else {
                        json!({"state":"not_found","lane_id":body_json["lane_id"]})
                    }
                }
                ("GET", "/control/status") => json!({
                    "state": "ok",
                    "host_running": true,
                    "auth_state": "authenticated",
                    "completion_ready": true,
                    "models": [{"slug": "gpt-6-sol-wm"}]
                }),
                ("GET", p) if p.starts_with("/control/chats?") => json!({
                    "state": "ok",
                    "chats": [{"id": "c1", "title": "Main"}],
                    "next_cursor": null
                }),
                ("GET", p) if p.starts_with("/control/chats/c1") => json!({
                    "state": "ok",
                    "chat_id": "c1",
                    "messages": [{"role": "assistant", "text": "hello"}]
                }),
                ("POST", "/control/chats/c1/rename") => json!({
                    "state": "ok",
                    "chat_id": "c1",
                    "title": body_json["title"]
                }),
                ("GET", p) if p.starts_with("/control/projects") && p.contains("cursor=") => {
                    let pinned = p.contains("expected_account_id=fixture-account")
                        && p.contains(&format!("cursor={}", "B".repeat(300)));
                    json!({"state":if pinned {"ok"} else {"error"},"account_id":"fixture-account"})
                }
                ("GET", p) if p.starts_with("/control/projects?") => json!({
                    "state": "ok",
                    "projects": [{"id": "p1", "name": "Work"}],
                    "next_cursor": null
                }),
                ("GET", p) if p.starts_with("/control/projects/p1") => json!({
                    "state": "ok",
                    "project_id": "p1",
                    "chats": [{"id": "c1", "title": "Main"}]
                }),
                ("POST", "/control/projects") => json!({
                    "state": "ok",
                    "project_id": "p-new",
                    "name": body_json["name"]
                }),
                ("POST", "/control/send") => {
                    let count = send_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    if body_json["prompt"] == "pinned fixture" {
                        assert_eq!(body_json["expected_account_id"], "fixture-account");
                    }
                    json!({
                        "state": "settled",
                        "lane_id": body_json["lane_id"],
                        "account_id": "fixture-account",
                        "project_id": body_json["project_id"],
                        "user_message_id": "fixture-user",
                        "parent_message_id": "fixture-parent",
                        "chat_id": body_json["chat_id"].as_str().unwrap_or("c-new"),
                        "assistant_text": format!("REPLY_{count}"),
                        "generating": false
                    })
                }
                ("POST", "/control/observe")
                    if lost_send_observation
                        .as_ref()
                        .is_some_and(|mode| mode.load(Ordering::SeqCst) != 0) =>
                {
                    let mode = lost_send_observation
                        .as_ref()
                        .unwrap()
                        .load(Ordering::SeqCst);
                    json!({
                        "state": if mode == 4 {"settled"} else {"in_progress"},
                        "lane_id": body_json["lane_id"], "account_id":"fixture-account", "project_id":null,
                        "user_message_id":"fixture-user", "parent_message_id":"fixture-parent",
                        "chat_id": match mode { 2 => Value::Null, 3 => json!("wrong-chat"), _ => json!("recovered-chat") },
                        "assistant_text": if mode == 4 {"ORIGINAL_RESULT"} else {""}
                    })
                }
                ("POST", "/control/observe") => json!({
                    "state": if body_json["lane_id"].is_string() {"not_found"} else {"ready"},
                    "lane_id": body_json["lane_id"],
                    "chat_id": body_json["chat_id"],
                    "generating": false
                }),
                ("POST", "/control/stop") => json!({
                    "state": "stopped",
                    "stopped": true
                }),
                ("GET", "/control/viewer") => json!({
                    "state": "ok",
                    "available": true,
                    "url": "http://127.0.0.1:4319/viewer/cap/vnc.html"
                }),
                ("POST", "/control/viewer/open") => json!({
                    "state": "ok",
                    "viewer_open_requested": true
                }),
                ("POST", "/control/host/restart") => json!({
                    "state": "ok",
                    "restarted": true
                }),
                _ => json!({"state": "error", "error": "not_found"}),
            };
            let body = resp_val.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, handle)
}

fn stop_mock_provider(url: &str, handle: thread::JoinHandle<()>) {
    let addr = url.strip_prefix("http://").unwrap();
    if let Ok(mut s) = std::net::TcpStream::connect(addr) {
        let _ = write!(
            s,
            "GET /__shutdown HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        );
    }
    let _ = handle.join();
}

#[test]
fn cli_flags_and_provider_down_non_poisoning_retry_and_transport_lost() {
    let bin = env!("CARGO_BIN_EXE_termux-chatgpt-mcp");
    let ver = Command::new(bin).arg("--version").output().unwrap();
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).contains("termux-chatgpt-mcp"));

    let desc = Command::new(bin).arg("--describe-tools").output().unwrap();
    assert!(desc.status.success());
    let desc_json: Value = serde_json::from_slice(&desc.stdout).unwrap();
    assert_eq!(desc_json["tools"].as_array().unwrap().len(), 6);

    let root = temp_dir("cg-mcp-down");
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let tok_path = write_private_token(&root, token);
    let rcpt = root.join("receipts");

    // Pick an unbound ephemeral loopback port
    let unused_port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let dead_url = format!("http://127.0.0.1:{unused_port}");

    // 1. Provider down: chatgpt_status is graceful; chatgpt_send fails WITHOUT poisoning call_id!
    let resps = run_mcp_session(
        &dead_url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_status","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"hello"}}}),
        ],
    );
    let (st, st_err) = tool_payload(&resps[0]);
    assert!(!st_err);
    assert_eq!(st["provider_reachable"], false);
    assert_eq!(st["auth_state"], "provider_stopped");

    let (send_down, send_err) = tool_payload(&resps[1]);
    assert!(send_err);
    assert_eq!(send_down["executed"], false);
    assert_eq!(send_down["error"], "chatgpt_provider_unavailable");

    // 2. Now start a live mock provider -> the EXACT SAME call_id must succeed cleanly!
    let sends = Arc::new(AtomicUsize::new(0));
    let (live_url, h) = start_mock_provider(token.to_owned(), Arc::clone(&sends), None);
    let resps2 = run_mcp_session(
        &live_url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"hello"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"hello"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"different"}}}),
        ],
    );
    stop_mock_provider(&live_url, h);

    let (first, err1) = tool_payload(&resps2[0]);
    assert!(!err1);
    assert_eq!(first["assistant_text"], "REPLY_1");
    assert_eq!(first["replay_safe"], true);

    let (replay, err2) = tool_payload(&resps2[1]);
    assert!(!err2);
    assert_eq!(replay["replayed_from_receipt"], true);
    assert_eq!(replay["assistant_text"], "REPLY_1");
    assert_eq!(sends.load(Ordering::SeqCst), 1);

    let (conflict, err3) = tool_payload(&resps2[2]);
    assert!(err3);
    assert_eq!(conflict["error"], "chatgpt_call_id_payload_conflict");

    // 3. Mid-flight transport drop -> delivery_unknown, and exact retry NEVER re-executes!
    let drop_sends = Arc::new(AtomicUsize::new(0));
    let observation = Arc::new(AtomicUsize::new(0));
    let (drop_url, h2) = start_mock_provider(
        token.to_owned(),
        Arc::clone(&drop_sends),
        Some(Arc::clone(&observation)),
    );
    let resps3 = run_mcp_session(
        &drop_url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"drop-1","prompt":"uncertain"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"drop-1","prompt":"uncertain"}}}),
        ],
    );
    let (d1, de1) = tool_payload(&resps3[0]);
    assert!(de1);
    assert_eq!(d1["state"], "delivery_unknown");
    let (d2, de2) = tool_payload(&resps3[1]);
    assert!(de2);
    assert_eq!(d2["state"], "delivery_unknown");

    let request = |action| {
        let arguments = if action == "send" {
            json!({"action":"send","call_id":"drop-1","prompt":"uncertain"})
        } else {
            json!({"action":"observe","call_id":"drop-1"})
        };
        let replies = run_mcp_session(
            &drop_url,
            &tok_path,
            &rcpt,
            &[json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":arguments}
            })],
        );
        tool_payload(&replies[0]).0
    };
    let record = || {
        let path = rcpt.join(format!("{}.json", mcp_kit::sha256_hex(b"drop-1")));
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()
    };
    observation.store(1, Ordering::SeqCst);
    assert_eq!(request("observe")["state"], "in_progress");
    let active = record();
    assert_eq!(active["state"], "started");
    assert_eq!(active["outcome"]["chat_id"], "recovered-chat");
    for mode in [2, 3] {
        observation.store(mode, Ordering::SeqCst);
        assert_eq!(request("observe")["state"], "unknown");
        assert_eq!(record(), active);
    }
    observation.store(4, Ordering::SeqCst);
    assert_eq!(request("observe")["state"], "settled");
    assert_eq!(record()["state"], "settled");
    observation.store(0, Ordering::SeqCst);
    assert_eq!(request("send")["assistant_text"], "ORIGINAL_RESULT");
    assert_eq!(request("observe")["assistant_text"], "ORIGINAL_RESULT");
    stop_mock_provider(&drop_url, h2);
    assert_eq!(drop_sends.load(Ordering::SeqCst), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lost_send_first_identity_requires_original_local_evidence() {
    let root = temp_dir("mcp-first-identity");
    let fixture_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let token = write_private_token(&root, fixture_token);
    let receipts = root.join("receipts");
    DirBuilder::new().mode(0o700).create(&receipts).unwrap();
    let sends = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(5));
    let (url, server) = start_mock_provider(
        fixture_token.to_owned(),
        Arc::clone(&sends),
        Some(Arc::clone(&mode)),
    );
    let request = |arguments: Value| {
        let replies = run_mcp_session(
            &url,
            &token,
            &receipts,
            &[json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"chatgpt_send","arguments":arguments}
            })],
        );
        tool_payload(&replies[0]).0
    };
    let record = || {
        let path = receipts.join(format!("{}.json", mcp_kit::sha256_hex(b"lost-origin")));
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()
    };
    let send = json!({"action":"send","call_id":"lost-origin","chat_id":"expected-chat","prompt":"original"});
    let first = request(send.clone());
    let before = record();
    assert_eq!(first["state"], "delivery_unknown");
    assert_eq!(before["state"], "started");
    let foreign = request(json!({"action":"observe","call_id":"lost-origin",
        "chat_id":"other-chat","account_id":"fixture-account","project_id":null,
        "user_message_id":"other-user","parent_message_id":"other-parent"}));
    let retry = request(send.clone());
    let after = record();
    eprintln!(
        "before={before} foreign={foreign} retry={retry} after={after} sends={}",
        sends.load(Ordering::SeqCst)
    );
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert_eq!(
        after, before,
        "foreign observation must not change the started receipt"
    );
    assert_ne!(foreign["assistant_text"], "FOREIGN_RESULT");
    assert_eq!(retry["state"], "delivery_unknown");

    mode.store(6, Ordering::SeqCst);
    let local = request(json!({"action":"observe","call_id":"lost-origin"}));
    assert_eq!(local["state"], "settled");
    assert_eq!(local["assistant_text"], "ORIGINAL_RESULT");
    let settled = record();
    assert_eq!(settled["state"], "settled");
    assert_eq!(settled["outcome"]["chat_id"], "expected-chat");
    mode.store(0, Ordering::SeqCst);
    let replay = request(send);
    eprintln!(
        "local={local} settled={settled} replay={replay} sends={}",
        sends.load(Ordering::SeqCst)
    );
    assert_eq!(replay["assistant_text"], "ORIGINAL_RESULT");
    assert_eq!(replay["replayed_from_receipt"], true);
    assert_eq!(record(), settled);
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    stop_mock_provider(&url, server);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_settlement_requires_original_proof_before_replay_or_pruning() {
    let root = temp_dir("mcp-legacy-settlement");
    let fixture_token = "legacy-fixture-token-".repeat(4);
    let token = write_private_token(&root, &fixture_token);
    let receipts = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(5));
    let (url, server) =
        start_mock_provider(fixture_token, Arc::clone(&sends), Some(Arc::clone(&mode)));
    let store =
        mcp_kit::ReceiptStore::open(receipts.clone(), "termux-chatgpt-mcp-receipt", "conflict")
            .unwrap();
    let fingerprint = mcp_kit::sha256_hex(
        json!([
            "chatgpt-send",
            url,
            "expected-chat",
            null,
            "original",
            null,
            null
        ])
        .to_string()
        .as_bytes(),
    );
    let path = store.receipt_path("legacy-origin");
    let mcp_kit::ReceiptClaim::Acquired(original) =
        store.claim("legacy-origin", &fingerprint, &[&fingerprint])
    else {
        panic!("fixture claim failed");
    };
    store
        .commit(
            &original,
            &fingerprint,
            &json!({"state":"error","http_status":503,"assistant_text":"UNPROVED"}),
        )
        .unwrap();
    for id in ["new-1", "new-2"] {
        let mcp_kit::ReceiptClaim::Acquired(path) =
            store.claim_scoped(id, id, &[id], Some("default:route"))
        else {
            panic!("fresh fixture receipt was not acquired");
        };
        store
            .commit(&path, id, &json!({"state":"settled","lane_id":format!("fixture-{id}"),"account_id":"fixture-account","project_id":null,"chat_id":"fixture-chat","user_message_id":"fixture-user","parent_message_id":"fixture-parent","assistant_text":"fixture","generating":false}))
            .unwrap();
    }
    store.prune_scoped_settled(1);
    assert!(path.is_file(), "legacy uncertainty must survive retention");
    assert_eq!(
        ["new-1", "new-2"]
            .into_iter()
            .filter(|id| store.receipt_path(id).exists())
            .count(),
        1
    );

    let request = |arguments: Value| {
        let replies = run_mcp_session(
            &url,
            &token,
            &receipts,
            &[json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"chatgpt_send","arguments":arguments}
            })],
        );
        tool_payload(&replies[0]).0
    };
    let send = json!({"action":"send","call_id":"legacy-origin","chat_id":"expected-chat","prompt":"original"});
    let observe = json!({"action":"observe","call_id":"legacy-origin"});
    let before = fs::read(&path).unwrap();
    for result in [request(send.clone()), request(observe.clone())] {
        assert_eq!(result["state"], "delivery_unknown", "{result}");
        assert!(result.get("assistant_text").is_none(), "{result}");
    }
    assert_eq!(before, fs::read(&path).unwrap());
    mode.store(6, Ordering::SeqCst);
    let confirmed = request(observe);
    assert_eq!(confirmed["assistant_text"], "ORIGINAL_RESULT");
    assert_ne!(before, fs::read(&path).unwrap());
    mode.store(0, Ordering::SeqCst);
    let replay = request(send);
    assert_eq!(replay["replayed_from_receipt"], true);
    assert_eq!(replay["assistant_text"], "ORIGINAL_RESULT");
    assert_eq!(sends.load(Ordering::SeqCst), 0);
    stop_mock_provider(&url, server);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn end_to_end_stdio_bridge_covers_all_six_tools_and_all_five_extensions() {
    let root = temp_dir("cg-mcp-e2e");
    let token = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let tok_path = write_private_token(&root, token);
    let rcpt = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let (url, h) = start_mock_provider(token.to_owned(), Arc::clone(&sends), None);

    let resps = run_mcp_session(
        &url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_status","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chatgpt_chats","arguments":{"action":"list","limit":10}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"chatgpt_chats","arguments":{"action":"read","chat_id":"c1"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"chatgpt_projects","arguments":{"action":"list"}}}),
            json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"chatgpt_projects","arguments":{"action":"read","project_id":"p1"}}}),
            json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"observe","chat_id":"c1"}}}),
            json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"stop"}}}),
            json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"chatgpt_catalog","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"project_create","arguments":{"name":"ProjX","instructions":"Be sharp"}}}}),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Renamed"}}}}),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"viewer_url","arguments":{}}}}),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"viewer_open","arguments":{}}}}),
            json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"host_restart","arguments":{}}}}),
        ],
    );
    stop_mock_provider(&url, h);

    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "TermuxChatGPT");
    assert_eq!(tool_payload(&resps[1]).0["auth_state"], "authenticated");
    assert_eq!(tool_payload(&resps[2]).0["chats"][0]["id"], "c1");
    assert_eq!(tool_payload(&resps[3]).0["messages"][0]["text"], "hello");
    assert_eq!(tool_payload(&resps[4]).0["projects"][0]["id"], "p1");
    assert_eq!(tool_payload(&resps[5]).0["chats"][0]["id"], "c1");
    assert_eq!(tool_payload(&resps[6]).0["state"], "ready");
    assert_eq!(tool_payload(&resps[7]).0["error"], "invalid_arguments");
    assert_eq!(tool_payload(&resps[8]).0["count"], 5);
    assert_eq!(tool_payload(&resps[9]).0["project_id"], "p-new");
    assert_eq!(tool_payload(&resps[10]).0["title"], "Renamed");
    assert_eq!(tool_payload(&resps[11]).0["available"], true);
    assert_eq!(tool_payload(&resps[12]).0["viewer_open_requested"], true);
    assert_eq!(tool_payload(&resps[13]).0["restarted"], true);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn missing_token_on_running_provider_and_401_do_not_misreport_or_poison_call_id() {
    let root = temp_dir("cg-mcp-neg");
    let valid_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let wrong_token = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    let missing_tok_path = root.join("does-not-exist.token");
    let wrong_tok_path = root.join("wrong.token");
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&wrong_tok_path)
            .unwrap();
        writeln!(f, "{wrong_token}").unwrap();
    }
    let valid_tok_path = write_private_token(&root, valid_token);
    let rcpt = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let (url, h) = start_mock_provider(valid_token.to_owned(), Arc::clone(&sends), None);

    // 1. Running provider + missing control.token -> isError=true, provider_reachable=true (NOT provider_stopped!)
    let r_missing = run_mcp_session(
        &url,
        &missing_tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_status","arguments":{}}}),
        ],
    );
    let (st_missing, st_err) = tool_payload(&r_missing[0]);
    assert!(st_err);
    assert_eq!(st_missing["provider_reachable"], true);
    assert_eq!(st_missing["error"], "chatgpt_control_token_unavailable");

    // 2. HTTP 401 on chatgpt_send MUST NOT poison call_id: retrying with valid token + different wait_ms succeeds!
    let r_401 = run_mcp_session(
        &url,
        &wrong_tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"auth-retry-1","prompt":"hello","wait_ms":5000}}}),
        ],
    );
    let (p401, e401) = tool_payload(&r_401[0]);
    assert!(e401);
    assert_eq!(p401["executed"], false);
    assert_eq!(p401["http_status"], 401);

    let r_ok = run_mcp_session(
        &url,
        &valid_tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"auth-retry-1","prompt":"hello","wait_ms":15000}}}),
            // Same call_id with longer wait_ms replays cleanly instead of conflicting!
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"auth-retry-1","prompt":"hello","wait_ms":60000}}}),
        ],
    );
    stop_mock_provider(&url, h);

    let (ok1, err1) = tool_payload(&r_ok[0]);
    assert!(!err1);
    assert_eq!(ok1["assistant_text"], "REPLY_1");
    let (ok2, err2) = tool_payload(&r_ok[1]);
    assert!(!err2);
    assert_eq!(ok2["replayed_from_receipt"], true);
    assert_eq!(sends.load(Ordering::SeqCst), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn explicit_profile_and_pagination_pin_keep_the_original_receipt_route() {
    let home = temp_dir("chatgpt-profile-e2e");
    let config_dir = home.join(".config/codex");
    fs::create_dir_all(&config_dir).unwrap();
    let token_a = "fixture-a-token-".repeat(5);
    let token_b = "fixture-b-token-".repeat(5);
    let default_token = write_private_token(&home, &token_a);
    let named_dir = home.join("named");
    fs::create_dir(&named_dir).unwrap();
    let named_token = write_private_token(&named_dir, &token_b);
    let count_a = Arc::new(AtomicUsize::new(0));
    let count_b = Arc::new(AtomicUsize::new(0));
    let (a, a_server) = start_mock_provider(token_a, Arc::clone(&count_a), None);
    let (b, b_server) = start_mock_provider(token_b, Arc::clone(&count_b), None);
    let config = config_dir.join("mcp-chatgpt-profiles.json");
    let write_config = |endpoint: &str, token: &Path| {
        let mut out = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&config)
            .unwrap();
        write!(
            out,
            "{}",
            json!({"named":{"url":endpoint,"token_file":token}})
        )
        .unwrap();
    };
    write_config(&b, &named_token);
    let call = |id, name, args| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":args}});
    let cursor = "B".repeat(300);
    let receipts = home.join("receipts");
    let execute = |requests: &[Value]| run_mcp_session(&a, &default_token, &receipts, requests);
    let replies = execute(&[
        call(
            1,
            "chatgpt_projects",
            json!({"action":"list","profile":"named","cursor":cursor}),
        ),
        call(
            2,
            "chatgpt_projects",
            json!({"action":"list","profile":"named","cursor":cursor,"expected_account_id":"fixture-account"}),
        ),
        call(
            3,
            "chatgpt_projects",
            json!({"action":"read","profile":"named","project_id":"p1","cursor":cursor,"expected_account_id":"fixture-account"}),
        ),
        call(
            4,
            "chatgpt_send",
            json!({"action":"send","profile":"named","call_id":"original","prompt":"pinned fixture","expected_account_id":"fixture-account"}),
        ),
        call(
            5,
            "chatgpt_send",
            json!({"action":"observe","profile":"default","call_id":"original"}),
        ),
        call(
            6,
            "chatgpt_send",
            json!({"action":"stop","profile":"default","call_id":"original"}),
        ),
    ]);
    assert_eq!(
        tool_payload(&replies[0]).0["error"],
        "project_account_pin_required"
    );
    for r in &replies[1..3] {
        assert_eq!(tool_payload(r).0["state"], "ok");
    }
    assert_eq!(tool_payload(&replies[3]).0["state"], "settled");
    for r in &replies[4..] {
        assert_eq!(
            tool_payload(r).0["error"],
            "chatgpt_call_id_payload_conflict"
        );
    }
    let replies = execute(&[
        call(
            7,
            "chatgpt_send",
            json!({"action":"observe","call_id":"original"}),
        ),
        call(
            8,
            "chatgpt_send",
            json!({"action":"send","call_id":"original","prompt":"pinned fixture","expected_account_id":"fixture-account"}),
        ),
    ]);
    for r in &replies {
        assert_eq!(tool_payload(r).0["replayed_from_receipt"], true);
    }
    let observe = call(
        20,
        "chatgpt_send",
        json!({"action":"observe","call_id":"original"}),
    );
    let hidden = home.join("hidden-receipts");
    fs::rename(&receipts, &hidden).unwrap();
    fs::write(&receipts, b"unavailable").unwrap();
    let unavailable = tool_payload(&execute(&[observe.clone()])[0]).0;
    assert_eq!(unavailable["state"], "delivery_unknown");
    assert_eq!(unavailable["executed"], "unknown");
    fs::remove_file(&receipts).unwrap();
    fs::rename(&hidden, &receipts).unwrap();
    let hidden_config = config.with_extension("hidden");
    fs::rename(&config, &hidden_config).unwrap();
    let unavailable = tool_payload(&execute(&[observe])[0]).0;
    assert_eq!(unavailable["state"], "delivery_unknown");
    assert_eq!(unavailable["executed"], "unknown");
    fs::rename(&hidden_config, &config).unwrap();
    write_config(&a, &default_token);
    let replies = execute(&[call(
        9,
        "chatgpt_send",
        json!({"action":"observe","call_id":"original"}),
    )]);
    assert_eq!(
        tool_payload(&replies[0]).0["error"],
        "chatgpt_original_provider_changed"
    );
    assert_eq!(count_a.load(Ordering::SeqCst), 0);
    assert_eq!(count_b.load(Ordering::SeqCst), 1);
    stop_mock_provider(&a, a_server);
    stop_mock_provider(&b, b_server);
    fs::remove_dir_all(home).unwrap();
}

// Simulated remote owner upgrades its output evidence after its terminal
// execution receipt has been durably settled. No live service or account.
#[test]
fn settled_outputless_receipt_survives_lost_reply_and_later_owner_output() {
    let root = temp_dir("o1-mcp-output");
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let tok = write_private_token(&root, token);
    let rcpt = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let mode = Arc::new(AtomicUsize::new(7));
    let (url, h) = start_mock_provider(
        token.to_owned(),
        Arc::clone(&sends),
        Some(Arc::clone(&mode)),
    );
    let request = |arguments: Value| {
        let replies = run_mcp_session(
            &url,
            &tok,
            &rcpt,
            &[json!({
                "jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"chatgpt_send","arguments":arguments}
            })],
        );
        tool_payload(&replies[0])
    };
    let send = json!({"action":"send","call_id":"o1-receipt-late-output","prompt":"synthetic"});
    let observe = json!({"action":"observe","call_id":"o1-receipt-late-output"});
    let (first, err) = request(send.clone());
    assert!(err);
    assert_eq!(first["state"], "delivery_unknown");
    let path = rcpt.join(format!(
        "{}.json",
        mcp_kit::sha256_hex(b"o1-receipt-late-output")
    ));
    let started = serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(started["state"], "started");
    let lane = first["lane_id"].as_str().unwrap();
    let (empty, err) = request(observe.clone());
    assert!(!err);
    assert_eq!(empty["state"], "settled");
    assert_eq!(empty["output_unavailable"], true);
    assert_eq!(empty["assistant_text"], "");
    assert_eq!(empty["message_id"], Value::Null);
    assert_eq!(empty["lane_id"], lane);
    let bytes = fs::read(&path).unwrap();
    let receipt = serde_json::from_slice::<Value>(&bytes).unwrap();
    assert_eq!(receipt["state"], "settled");
    assert_eq!(receipt["outcome"]["lane_id"], lane);
    assert_eq!(receipt["outcome"]["assistant_text"], "");
    assert_eq!(receipt["outcome"]["output_unavailable"], true);
    assert_eq!(receipt["outcome"]["user_message_id"], "o1-user");
    assert_eq!(receipt["outcome"]["parent_message_id"], "o1-parent");
    mode.store(8, Ordering::SeqCst);
    let (fresh, err) = request(json!({"action":"observe","lane_id":lane,
        "chat_id":"o1-chat","account_id":"o1-account","project_id":null,
        "user_message_id":"o1-user","parent_message_id":"o1-parent"}));
    assert!(!err);
    assert_eq!(fresh["state"], "settled");
    assert_eq!(fresh["assistant_text"], "LATE_OWNER_FINAL");
    assert_eq!(fresh["message_id"], "o1-final");
    assert_eq!(fresh["lane_id"], lane);
    for args in [observe, send] {
        let (saved, err) = request(args);
        assert!(!err);
        assert_eq!(saved["state"], "settled");
        assert_eq!(saved["assistant_text"], "");
        assert_eq!(saved["output_unavailable"], true);
        assert_eq!(saved["lane_id"], lane);
        assert_eq!(saved["message_id"], Value::Null);
    }
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    println!("RECEIPT_EVIDENCE original_send_count=1 initial=delivery_unknown empty=settled explicit_owner=LATE_OWNER_FINAL receipt_readback=settled_empty receipt_bytes_unchanged=true");
    stop_mock_provider(&url, h);
    let _ = fs::remove_dir_all(&root);
}
