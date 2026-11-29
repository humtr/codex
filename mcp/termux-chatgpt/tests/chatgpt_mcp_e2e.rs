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
    let mut child = Command::new(bin)
        .env("CHATGPT_PROVIDER_URL", provider_url)
        .env("CHATGPT_PROVIDER_TOKEN_FILE", token_path)
        .env("TERMUX_CHATGPT_RECEIPT_DIR", receipt_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let mut stdin = child.stdin.take().unwrap();
        for req in requests {
            writeln!(stdin, "{req}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "termux-chatgpt-mcp failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .collect()
}

fn tool_payload(resp: &Value) -> (Value, bool) {
    let is_err = resp["result"]["isError"].as_bool().unwrap();
    let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
    (serde_json::from_str(txt).unwrap(), is_err)
}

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

fn start_mock_provider(
    expected_token: String,
    send_counter: Arc<AtomicUsize>,
    drop_send: bool,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");

    let handle = thread::spawn(move || {
        let mut title_wire = FixtureTitleWire::default();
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
            let mut media_type = String::new();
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
                    } else if k.eq_ignore_ascii_case("content-type") {
                        media_type = v.trim().to_owned();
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

            if method == "POST" && path == "/control/send" {
                assert_eq!(media_type, "application/vnd.codex.selection-v1");
                assert!(body_json["lane_id"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("mcp-") && s.len() == 68));
            }
            if method == "POST" && path == "/control/observe" {
                assert_eq!(media_type, "application/vnd.codex.observation-v1");
            }
            if method == "POST" && path == "/control/send" && drop_send {
                // Simulate mid-flight transport disconnect right after accepting request.
                send_counter.fetch_add(1, Ordering::SeqCst);
                drop(stream);
                continue;
            }

            let resp_val = match (method.as_str(), path.as_str()) {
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
                ("POST", "/control/chats/c1/rename") => {
                    assert_eq!(media_type, "application/vnd.codex.title-v2");
                    if body_json["phase"] == "execute" {
                        assert!(
                            !title_wire
                                .started
                                .contains(body_json["title_attempt_id"].as_str().unwrap()),
                            "connector replayed the original execute"
                        );
                    }
                    if body_json["phase"] == "prepare" && body_json["title"] == "Lost prepare reply"
                    {
                        let id = body_json["title_attempt_id"].as_str().unwrap();
                        assert!(
                            !title_wire.prepared.contains_key(id),
                            "connector repeated prepare"
                        );
                        assert_eq!(
                            title_wire.admission("c1", &body_json).unwrap_err()["state"],
                            "prepared"
                        );
                        drop(stream);
                        continue;
                    }
                    match title_wire.admission("c1", &body_json) {
                        Err(reply) => reply,
                        Ok(body) => {
                            let reply=title_wire.settle("c1",&body,json!({"state":"ok","title":body["title"],"identity_verified":true,"title_verified":body["title"]!="echo only","account_id":"a1","user_id":"u1"}));
                            if body["title"]
                                .as_str()
                                .is_some_and(|s| s.starts_with("Lost title reply"))
                            {
                                drop(stream);
                                continue;
                            }
                            reply
                        }
                    }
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
                    "operation_id":body_json["operation_id"],
                    "project_effect_settled":true,"project_receipt_durable":true,
                    "name": body_json["name"]
                }),
                ("POST", "/control/send") => {
                    let count = send_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    if body_json["prompt"] == "ambiguous-reject-fixture" {
                        let resp =
                            json!({"state":"error","error":"host_profile_busy","pre_dispatch":true,
                            "lane_id":body_json["lane_id"]})
                            .to_string();
                        let _ = write!(stream, "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}", resp.len());
                        continue;
                    }
                    if body_json["prompt"] == "bare-415-fixture" {
                        let _ = write!(stream, "HTTP/1.1 415 Unsupported Media Type\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        continue;
                    }
                    if body_json["prompt"] == "reject-fixture" {
                        let resp =
                            json!({"state":"stopped","error":"native_stopped_before_dispatch",
                            "lane_id":body_json["lane_id"],"chat_id":body_json["chat_id"],
                            "project_id":body_json["project_id"],"pre_dispatch":true,
                            "generating":false,"native_pre_dispatch_durable":true})
                            .to_string();
                        let _=write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",resp.len());
                        continue;
                    }
                    let fixture = match body_json["prompt"].as_str().unwrap_or("") {
                        "native-reconciliation-fixture" => Some(
                            json!({"state":"error","error":"native_reconciliation_required","pre_dispatch":false}),
                        ),
                        "admission-persistence-fixture" => Some(
                            json!({"state":"error","error":"native_selection_owner","pre_dispatch":false,"admission_persistence_error":"native_reconciliation_required"}),
                        ),
                        "stop-persistence-fixture" => Some(
                            json!({"state":"stopped","error":"native_reconciliation_required","native_stop_persistence_error":"native_reconciliation_required"}),
                        ),
                        "selection-persistence-fixture" => Some(
                            json!({"state":"settled","native_completed":true,"generating":false,"native_disposition_durable":false,"selection_persistence_error":"native_selection_owner"}),
                        ),
                        "durable-failure-fixture" => Some(
                            json!({"state":"error","error":"remote_stream_failed","native_disposition_durable":true,"terminal_turn":true,"generating":false}),
                        ),
                        "durable-success-fixture" => Some(
                            json!({"state":"settled","native_disposition_durable":true,"native_completed":true,"generating":false,"assistant_text":"original"}),
                        ),
                        _ => None,
                    };
                    if let Some(mut reply) = fixture {
                        reply["lane_id"] = body_json["lane_id"].clone();
                        reply["chat_id"] = json!(body_json["chat_id"].as_str().unwrap_or("c-new"));
                        let resp = reply.to_string();
                        let _ = write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",resp.len());
                        continue;
                    }
                    json!({
                        "state": "settled",
                        "chat_id": body_json["chat_id"].as_str().unwrap_or("c-new"),
                        "assistant_text": format!("REPLY_{count}"),
                        "lane_id": body_json["lane_id"],
                        "model_intent":body_json["model"],
                        "effort_intent":body_json["reasoning_effort"],
                        "generating": false
                    })
                }
                ("POST", "/control/observe") => json!({
                    "state": "settled",
                    "chat_id": body_json["chat_id"],
                    "lane_id":body_json["lane_id"],
                    "local_only":body_json["local_only"],
                    "generating": false
                }),
                ("POST", "/control/stop") => {
                    if body_json["chat_id"] == "stop-uncertain" {
                        json!({"state":"stopped","stopped":true,"chat_id":body_json["chat_id"],
                            "lane_id":body_json["lane_id"],"native_stop_persistence_error":"native_reconciliation_required"})
                    } else {
                        json!({"state":"stopped","stopped":true})
                    }
                }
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
    let (live_url, h) = start_mock_provider(token.to_owned(), Arc::clone(&sends), false);
    let resps2 = run_mcp_session(
        &live_url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"hello"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"hello"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"retry-ok-1","prompt":"different"}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"future-effort-1","prompt":"future","model":"future-reasoner","reasoning_effort":"future-power"}}}),
            json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"future-effort-1","prompt":"future","model":"future-reasoner","reasoning_effort":"different-power"}}}),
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
    assert_eq!(sends.load(Ordering::SeqCst), 2);

    let (conflict, err3) = tool_payload(&resps2[2]);
    assert!(err3);
    assert_eq!(conflict["error"], "chatgpt_call_id_payload_conflict");
    let (future, err) = tool_payload(&resps2[3]);
    assert!(!err, "{future}");
    assert_eq!(future["model_intent"], "future-reasoner");
    assert_eq!(future["effort_intent"], "future-power");
    let (effort_conflict, err) = tool_payload(&resps2[4]);
    assert!(err);
    assert_eq!(effort_conflict["error"], "chatgpt_call_id_payload_conflict");

    let rejected_sends = Arc::new(AtomicUsize::new(0));
    let (reject_url, reject_handle) =
        start_mock_provider(token.to_owned(), Arc::clone(&rejected_sends), false);
    let reject_args = json!({"action":"send","call_id":"durable-reject-1","prompt":"reject-fixture","chat_id":"c1"});
    let req = |id, args| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"chatgpt_send","arguments":args}});
    let rejected_resps = run_mcp_session(
        &reject_url,
        &tok_path,
        &rcpt,
        &[
            req(1, reject_args.clone()),
            req(2, reject_args),
            req(
                3,
                json!({"action":"send","call_id":"durable-reject-2","prompt":"reject-fixture","chat_id":"c1"}),
            ),
        ],
    );
    stop_mock_provider(&reject_url, reject_handle);
    let (first_rejection, _) = tool_payload(&rejected_resps[0]);
    let (replayed_rejection, _) = tool_payload(&rejected_resps[1]);
    let (next_rejection, _) = tool_payload(&rejected_resps[2]);
    assert_eq!(first_rejection["executed"], false);
    assert_eq!(first_rejection["retry_requires_new_call_id"], true);
    assert_eq!(first_rejection["state"], "stopped");
    assert_eq!(replayed_rejection["replayed_from_receipt"], true);
    assert_eq!(replayed_rejection["lane_id"], first_rejection["lane_id"]);
    assert_ne!(next_rejection["lane_id"], first_rejection["lane_id"]);
    assert_eq!(rejected_sends.load(Ordering::SeqCst), 2);

    // 3. Mid-flight transport drop -> delivery_unknown, and exact retry NEVER re-executes!
    let drop_sends = Arc::new(AtomicUsize::new(0));
    let (drop_url, h2) = start_mock_provider(token.to_owned(), Arc::clone(&drop_sends), true);
    let resps3 = run_mcp_session(
        &drop_url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"drop-1","prompt":"uncertain"}}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":"drop-1","prompt":"uncertain"}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"observe","call_id":"drop-1","local_only":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"chatgpt_send","arguments":{"action":"observe","call_id":"drop-1"}}}),
        ],
    );
    stop_mock_provider(&drop_url, h2);

    let (d1, de1) = tool_payload(&resps3[0]);
    assert!(de1);
    assert_eq!(d1["state"], "delivery_unknown");
    let (d2, de2) = tool_payload(&resps3[1]);
    assert!(de2);
    assert_eq!(d2["state"], "delivery_unknown");
    let (observed, err) = tool_payload(&resps3[2]);
    assert!(!err, "{observed}");
    assert_eq!(observed["lane_id"], d1["lane_id"]);
    assert_eq!(observed["local_only"], true);
    let (remote, err) = tool_payload(&resps3[3]);
    assert!(!err, "{remote}");
    assert_eq!(remote["lane_id"], d1["lane_id"]);
    assert_eq!(remote["local_only"], false);
    assert_eq!(drop_sends.load(Ordering::SeqCst), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn end_to_end_stdio_bridge_covers_all_six_tools_and_all_five_extensions() {
    let root = temp_dir("cg-mcp-e2e");
    let token = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let tok_path = write_private_token(&root, token);
    let rcpt = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let (url, h) = start_mock_provider(token.to_owned(), Arc::clone(&sends), false);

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
            json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"project_create","arguments":{"name":"ProjX","instructions":"Be sharp","call_id":"fixture-project-create"}}}}),
            json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Renamed"}}}}),
            json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"viewer_url","arguments":{}}}}),
            json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"viewer_open","arguments":{}}}}),
            json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"host_restart","arguments":{}}}}),
            json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"echo only"}}}}),
            json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Lost title reply","call_id":"title-original"}}}}),
            json!({"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Lost title reply","call_id":"title-original"}}}}),
            json!({"jsonrpc":"2.0","id":18,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Changed payload","call_id":"title-original"}}}}),
            json!({"jsonrpc":"2.0","id":19,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Lost title reply token-only"}}}}),
        ],
    );
    let token_pending = tool_payload(&resps[18]).0;
    assert_eq!(token_pending["state"], "pending");
    let observation = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title_attempt_id":token_pending["title_attempt_id"],"title_nonce":token_pending["title_nonce"]}}}});
    let token_recovered = run_mcp_session(
        &url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            observation.clone(),
        ],
    );
    let recovered_token = tool_payload(&token_recovered[1]).0;
    assert_eq!(recovered_token["state"], "ok");
    assert_eq!(recovered_token["title"], "Lost title reply token-only");
    stop_mock_provider(&url, h);

    assert_eq!(resps[0]["result"]["serverInfo"]["name"], "TermuxChatGPT");
    assert_eq!(tool_payload(&resps[1]).0["auth_state"], "authenticated");
    assert_eq!(tool_payload(&resps[2]).0["chats"][0]["id"], "c1");
    assert_eq!(tool_payload(&resps[3]).0["messages"][0]["text"], "hello");
    assert_eq!(tool_payload(&resps[4]).0["projects"][0]["id"], "p1");
    assert_eq!(tool_payload(&resps[5]).0["chats"][0]["id"], "c1");
    assert_eq!(tool_payload(&resps[6]).0["state"], "settled");
    assert_eq!(tool_payload(&resps[7]).0["stopped"], true);
    assert_eq!(tool_payload(&resps[8]).0["count"], 5);
    assert_eq!(tool_payload(&resps[9]).0["project_id"], "p-new");
    assert_eq!(tool_payload(&resps[10]).0["title"], "Renamed");
    assert_eq!(tool_payload(&resps[11]).0["available"], true);
    assert_eq!(tool_payload(&resps[12]).0["viewer_open_requested"], true);
    assert_eq!(tool_payload(&resps[13]).0["restarted"], true);
    assert_eq!(tool_payload(&resps[10]).0["title_verified"], true);
    assert_eq!(
        tool_payload(&resps[14]).0["error"],
        "rename_title_unconfirmed"
    );
    let pending = tool_payload(&resps[15]).0;
    let recovered = tool_payload(&resps[16]).0;
    assert_eq!(pending["state"], "pending");
    assert_eq!(pending["title_attempt_id"], recovered["title_attempt_id"]);
    assert_eq!(pending["title_nonce"], recovered["title_nonce"]);
    assert_eq!(recovered["title_receipt_durable"], true);
    assert_eq!(recovered["title"], "Lost title reply");
    // Owner process is now gone (equivalent to evicted terminal evidence).
    // The already recovered terminal receipt must be local and immutable.
    let offline = run_mcp_session(
        &url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"chatgpt_call","arguments":{"action":"chat_rename","arguments":{"chat_id":"c1","title":"Lost title reply","call_id":"title-original"}}}}),
        ],
    );
    let replay = tool_payload(&offline[1]).0;
    assert_eq!(
        replay["state"], "ok",
        "recovered terminal result was not durable: {replay}"
    );
    assert_eq!(replay["title_attempt_id"], recovered["title_attempt_id"]);
    assert_eq!(replay["title_nonce"], recovered["title_nonce"]);
    assert_eq!(replay["replayed_from_receipt"], true);
    let token_offline = run_mcp_session(
        &url,
        &tok_path,
        &rcpt,
        &[
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            observation,
        ],
    );
    let replay_token = tool_payload(&token_offline[1]).0;
    assert_eq!(replay_token["state"], "ok");
    assert_eq!(replay_token["title"], "Lost title reply token-only");
    assert_eq!(
        replay_token["title_attempt_id"],
        recovered_token["title_attempt_id"]
    );
    assert_eq!(replay_token["replayed_from_receipt"], true);

    assert_eq!(
        tool_payload(&resps[17]).0["error"],
        "chatgpt_call_id_payload_conflict"
    );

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
    let (url, h) = start_mock_provider(valid_token.to_owned(), Arc::clone(&sends), false);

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
    let receipt = rcpt.join(format!("{}.json", mcp_kit::sha256_hex(b"auth-retry-1")));
    let released: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(released["state"], "released");
    assert_eq!(released["claim_generation"], 1);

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
    let settled: Value = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
    assert_eq!(settled["fingerprint"], released["fingerprint"]);
    assert_eq!(settled["claim_generation"], 2);
    assert_ne!(settled["claim_token"], released["claim_token"]);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ambiguous_owner_refusal_and_lost_title_prepare_are_not_reissued() {
    let root = temp_dir("ambiguous-receipts");
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let token_path = write_private_token(&root, token);
    let rcpt = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let (url, h) = start_mock_provider(token.to_owned(), Arc::clone(&sends), false);
    for prompt in ["ambiguous-reject-fixture", "bare-415-fixture"] {
        let args = json!({"action":"send","call_id":prompt,"prompt":prompt});
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"chatgpt_send","arguments":args}});
        let first = run_mcp_session(&url, &token_path, &rcpt, std::slice::from_ref(&request));
        let (first, error) = tool_payload(&first[0]);
        assert!(error);
        assert_eq!(first["state"], "delivery_unknown");
        assert_eq!(first["error"], "chatgpt_owner_disposition_unconfirmed");
        let second = run_mcp_session(&url, &token_path, &rcpt, &[request]);
        let (second, _) = tool_payload(&second[0]);
        assert_eq!(second["state"], "delivery_unknown");
        assert_eq!(
            second["error"],
            "original_effect_unsettled_check_before_new_call"
        );
    }
    assert_eq!(sends.load(Ordering::SeqCst), 2);
    let title = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"chatgpt_call","arguments":{"action":"chat_rename",
            "arguments":{"chat_id":"c1","title":"Lost prepare reply","call_id":"lost-prepare"}}}});
    let first = run_mcp_session(&url, &token_path, &rcpt, std::slice::from_ref(&title));
    assert_eq!(tool_payload(&first[0]).0["state"], "delivery_unknown");
    let second = run_mcp_session(&url, &token_path, &rcpt, &[title]);
    assert_eq!(tool_payload(&second[0]).0["state"], "delivery_unknown");
    assert_eq!(
        tool_payload(&second[0]).0["error"],
        "original_effect_unsettled_check_before_new_call"
    );
    stop_mock_provider(&url, h);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn native_http_200_unresolved_dispositions_survive_restart_and_retention() {
    use mcp_kit::{sha256_hex, ReceiptClaim, ReceiptStore};
    let root = temp_dir("cg-native-uncertain");
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let token_path = write_private_token(&root, token);
    let rcpt = root.join("receipts");
    let sends = Arc::new(AtomicUsize::new(0));
    let (url, handle) = start_mock_provider(token.to_owned(), Arc::clone(&sends), false);
    let call = |id: &str, prompt: &str| {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"chatgpt_send","arguments":{"action":"send","call_id":id,"prompt":prompt}}});
        tool_payload(&run_mcp_session(&url, &token_path, &rcpt, &[request])[0]).0
    };
    let lane = |id: &str| format!("mcp-{}", sha256_hex(id.as_bytes()));
    let cases = [
        ("native-reconciliation-fixture", "error"),
        ("admission-persistence-fixture", "error"),
        ("stop-persistence-fixture", "stopped"),
        ("selection-persistence-fixture", "settled"),
    ];
    let mut original = Vec::new();
    for (prompt, state) in cases {
        let first = call(prompt, prompt);
        assert_eq!(first["state"], "delivery_unknown", "{first}");
        assert_eq!(first["observed_state"], state);
        assert_eq!(first["lane_id"], lane(prompt));
        assert_eq!(first["chat_id"], "c-new");
        assert_eq!(first["replay_safe"], false);
        assert_eq!(first["executed"], "unknown");
        let path = rcpt.join(format!("{}.json", sha256_hex(prompt.as_bytes())));
        let bytes = fs::read(&path).unwrap();
        let record: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(record["state"], "pending", "{record}");
        assert_eq!(record["outcome"], first);
        original.push((prompt.to_owned(), prompt.to_owned(), path, bytes));
    }
    for (prompt, state) in [
        ("durable-success-fixture", "settled"),
        ("durable-failure-fixture", "error"),
        ("reject-fixture", "stopped"),
    ] {
        let first = call(prompt, prompt);
        assert_eq!(first["state"], state, "{first}");
        let replay = call(prompt, prompt);
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(replay["state"], state);
        assert_eq!(replay["replay_safe"], true);
    }
    // Construct exact old schema envelopes in this private fixture; v2 was
    // written by the pre-repair generic store, including the authentic digest.
    let store = ReceiptStore::open(
        rcpt.clone(),
        "termux-chatgpt-mcp-receipt",
        "chatgpt_call_id_payload_conflict",
    )
    .unwrap();
    for (id, legacy) in [("legacy-native-error", true), ("v2-native-error", false)] {
        let prompt = "native-reconciliation-fixture";
        let fp = sha256_hex(
            json!(["chatgpt-send", url, null, null, prompt, null, null])
                .to_string()
                .as_bytes(),
        );
        let outcome = json!({"state":"error","error":"native_reconciliation_required","pre_dispatch":false,"lane_id":lane(id),"replay_safe":true});
        let path = store.receipt_path(id);
        if legacy {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .unwrap();
            write!(file,"{}",json!({"schema":"termux-chatgpt-mcp-receipt","state":"settled","fingerprint":fp,"outcome":outcome})).unwrap();
            file.sync_all().unwrap();
        } else {
            let ReceiptClaim::Acquired(t) = store.claim(id, &fp, &[&fp]) else {
                panic!("fixture claim");
            };
            store.commit(&t, &outcome).unwrap();
        }
        original.push((
            id.to_owned(),
            prompt.to_owned(),
            path.clone(),
            fs::read(path).unwrap(),
        ));
    }
    // Age both ambiguous and genuine terminal records, then force actual
    // compiled connector retention with more than 512 terminal envelopes.
    for (id, _, path, _) in &original {
        fs::File::open(path)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            )
            .unwrap();
        assert_eq!(
            call(id, "changed payload")["error"],
            "chatgpt_call_id_payload_conflict"
        );
    }
    let terminal_path = store.receipt_path("durable-success-fixture");
    fs::File::open(&terminal_path)
        .unwrap()
        .set_times(
            fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
        )
        .unwrap();
    for n in 0..512 {
        let id = format!("fixture-{n}");
        let ReceiptClaim::Acquired(t) = store.claim(&id, "fp", &["fp"]) else {
            panic!("fixture claim");
        };
        store.commit(&t, &json!({"state":"settled"})).unwrap();
    }
    assert_eq!(
        call("retention-trigger", "durable-success-fixture")["state"],
        "settled"
    );
    for (id, prompt, path, bytes) in original {
        let replay = call(&id, &prompt);
        assert_eq!(replay["state"], "delivery_unknown", "{replay}");
        assert_eq!(replay["lane_id"], lane(&id));
        assert_eq!(replay["replay_safe"], false);
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(
        call("durable-success-fixture", "durable-success-fixture")["error"],
        "receipt_expired"
    );
    let stop = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"chatgpt_send","arguments":{"action":"stop","call_id":"native-reconciliation-fixture","chat_id":"stop-uncertain"}}});
    let result = tool_payload(&run_mcp_session(&url, &token_path, &rcpt, &[stop])[0]).0;
    assert_eq!(result["state"], "delivery_unknown");
    assert_eq!(
        result["native_stop_persistence_error"],
        "native_reconciliation_required"
    );
    assert_eq!(result["lane_id"], lane("native-reconciliation-fixture"));
    assert_eq!(sends.load(Ordering::SeqCst), 8);
    stop_mock_provider(&url, handle);
    fs::remove_dir_all(root).unwrap();
}
