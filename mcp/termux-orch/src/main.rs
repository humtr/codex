//! `termux-orch` — Durable Multi-Role Orchestration (`@TermuxOrch` + `termux-orch relay`).
//!
//! Subcommands:
//! - `termux-orch mcp`                                           — stdio MCP server (`@TermuxOrch`, 6 static tools)
//! - `termux-orch relay [--bind 127.0.0.1:0] [--health-url-file <path>] [--poll-ms 3000]`
//! - `termux-orch tick`                                          — run a single Runtime (R) tick
//! - `termux-orch status`                                        — inspect state root & works summary
//! - `termux-orch --describe-tools | --version | --help`

mod http_client;
mod ledger;
mod mcp;
mod owners;
mod relay;
mod requests;
mod rollover;
mod shell_job;
mod wake;
mod workspace;

use crate::ledger::Ledger;
use crate::mcp::{build_static_tools, OrchMcpHandler};
use crate::owners::{OwnerClient, OwnerConfig};
use crate::relay::{run_relay_daemon, RelayEngine};
use mcp_kit::serve_stdio;
use serde_json::json;
use std::env;
use std::path::PathBuf;

fn default_state_root() -> PathBuf {
    if let Some(custom) = env::var_os("ORCH_STATE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/home"));
    home.join(".local/state/codex/orchestration")
}

fn default_receipt_dir() -> PathBuf {
    if let Some(custom) = env::var_os("ORCH_RECEIPT_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    let prefix = env::var_os("PREFIX")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/usr"));
    prefix.join("var/tmp/termux-orch-mcp-receipts")
}

fn print_help() {
    println!(
        "termux-orch {} — Durable Multi-Role Orchestration (@TermuxOrch + Runtime R)\n\n\
         Usage:\n\
         \x20 termux-orch mcp\n\
         \x20 termux-orch relay [--bind 127.0.0.1:0] [--health-url-file <path>] [--poll-ms 3000]\n\
         \x20 termux-orch tick\n\
         \x20 termux-orch status\n\
         \x20 termux-orch --describe-tools | --version | --help",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => {
            print_help();
        }
        Some("-V" | "--version") => {
            println!("termux-orch {}", env!("CARGO_PKG_VERSION"));
        }
        Some("--describe-tools") => {
            let tools: Vec<_> = build_static_tools()
                .iter()
                .map(|t| t.to_mcp_json())
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "tools": tools })).unwrap()
            );
        }
        None | Some("mcp") => {
            let ledger = match Ledger::open(default_state_root()) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("termux-orch: failed to open orchestration ledger: {e}");
                    std::process::exit(1);
                }
            };
            let owners = OwnerClient::new(OwnerConfig::from_env());
            let mut handler = OrchMcpHandler::admission(ledger, owners, default_receipt_dir());
            if let Err(e) = serve_stdio(&mut handler) {
                eprintln!("termux-orch mcp error: {e}");
                std::process::exit(1);
            }
        }
        Some("relay") => {
            let mut bind = "127.0.0.1:0".to_owned();
            let mut health_url_file = wake::health_url_file();
            let mut poll_ms: u64 = 3000;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--bind" if i + 1 < args.len() => {
                        bind = args[i + 1].clone();
                        i += 2;
                    }
                    "--health-url-file" if i + 1 < args.len() => {
                        health_url_file = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--poll-ms" if i + 1 < args.len() => {
                        poll_ms = args[i + 1].parse().unwrap_or(3000);
                        i += 2;
                    }
                    other => {
                        eprintln!("termux-orch relay: unknown flag '{other}'");
                        std::process::exit(2);
                    }
                }
            }
            let ledger = match Ledger::open(default_state_root()) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("termux-orch relay: failed to open ledger: {e}");
                    std::process::exit(1);
                }
            };
            let owners = OwnerClient::new(OwnerConfig::from_env());
            if let Err(e) = run_relay_daemon(
                ledger,
                owners,
                default_receipt_dir(),
                &bind,
                health_url_file.as_deref(),
                poll_ms,
            ) {
                eprintln!("termux-orch relay error: {e}");
                std::process::exit(1);
            }
        }
        Some("shell-job") if args.len() == 5 => {
            let result = Ledger::open(PathBuf::from(&args[1])).and_then(|ledger| {
                shell_job::ShellJob::new(&ledger, &args[2], &args[3])?
                    .run(&ledger, &args[2], &args[4])
            });
            if result.is_err() {
                std::process::exit(1);
            }
        }
        Some("tick")
            if args.len() == 1 || args.get(1).is_some_and(|arg| arg == "--requests-only") =>
        {
            let ledger = match Ledger::open(default_state_root()) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("termux-orch tick: failed to open ledger: {e}");
                    std::process::exit(1);
                }
            };
            let owners = OwnerClient::new(OwnerConfig::from_env());
            let _executor = ledger.lock_relay().unwrap_or_else(|error| {
                eprintln!("termux-orch tick: relay execution unavailable: {error}");
                std::process::exit(1);
            });
            if let Err(error) = ledger.list_works() {
                eprintln!("termux-orch tick: incompatible or unreadable ledger: {error}");
                std::process::exit(1);
            }
            if let Err(error) = relay::run_requests(&ledger, &owners, default_receipt_dir()) {
                eprintln!("termux-orch tick: request processing failed: {error}");
                std::process::exit(1);
            }
            if args.len() > 1 {
                return;
            }
            let engine = RelayEngine::new(ledger, owners);
            let tick = engine.tick_once();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "works_scanned": tick.works_scanned,
                    "participants_settled": tick.participants_settled,
                    "wait_sets_fired": tick.wait_sets_fired,
                    "deliveries_sent": tick.deliveries_sent,
                    "deliveries_deferred": tick.deliveries_deferred,
                    "budget_trips": tick.budget_trips,
                    "errors": tick.errors
                }))
                .unwrap()
            );
        }
        Some("status") => {
            let root = default_state_root();
            let works = match Ledger::inspect_works(root.clone()) {
                Ok(works) => works,
                Err(err) => {
                    eprintln!("termux-orch status: {err}");
                    std::process::exit(1);
                }
            };
            let active = works.iter().filter(|w| !w.is_terminal()).count();
            let mut schemas = std::collections::BTreeMap::new();
            for work in &works {
                *schemas.entry(work.schema.as_str()).or_insert(0usize) += 1;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "state_root": root.display().to_string(),
                    "total_works": works.len(),
                    "active_works": active,
                    "work_schemas": schemas
                }))
                .unwrap()
            );
        }
        Some(other) => {
            eprintln!("termux-orch: unknown command '{other}'");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{build_extension_registry, STATIC_TOOL_NAMES};
    use mcp_kit::McpHandler;
    use serde_json::Value;
    use std::collections::HashSet;
    use std::fs::{self, OpenOptions};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::{Arc, Mutex};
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

    #[test]
    fn ledger_preserves_additive_fields_and_surfaces_unreadable_work() {
        let root = tmp_dir("termux-orch-work-schema");
        let ledger = Ledger::open(root.clone()).unwrap();
        let dir = ledger.work_dir("work-fixture").unwrap();
        fs::create_dir(&dir).unwrap();
        let path = dir.join("work.json");
        let current = crate::ledger::WORK_SCHEMA;
        let mut record = json!({
            "schema": current, "work_id": "work-fixture", "title": "fixture",
            "tier": "direct", "goal": "fixture", "state": "running",
            "delivery_mode": "notify_only",
            "front": {"generation": 1, "history": []},
            "budget": crate::ledger::WorkBudget::default(),
            "consumed_seq": 0, "last_seq": 0, "created_at_unix": 0, "updated_at_unix": 0,
            "future_work": {"seen": true},
            "participants": [{
                "role": "worker", "backend": "codex", "participant_id": "worker-fixture",
                "index": 1, "ref_id": "", "slug": "fixture", "task_summary": "fixture",
                "state": "pending", "created_at_unix": 0, "updated_at_unix": 0,
                "future_worker": 19
            }],
            "wait_set": {"wait_id": "wait-fixture", "wake_target": "front",
                         "armed": true, "created_at_unix": 0, "future_wait": [1, 2]}
        });
        let write = |v: &Value| {
            fs::write(&path, serde_json::to_vec(v).unwrap()).unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(&record);
        let mut work = ledger.load_work("work-fixture").unwrap();
        work.title = "updated".to_owned();
        ledger.save_work(&work).unwrap();
        let updated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(updated["title"], "updated");
        assert_eq!(updated["future_work"], record["future_work"]);
        assert_eq!(updated["participants"][0]["future_worker"], 19);
        assert_eq!(updated["wait_set"]["future_wait"], json!([1, 2]));

        record["schema"] = json!("termux-orch-work-v2");
        write(&record);
        let err = ledger.list_works().unwrap_err().to_string();
        assert!(err.contains("work-fixture") && err.contains("unsupported Work schema"));
        record["schema"] = json!(current);
        record["session_prefixes"] = json!({"unknown_field": "requires a newer reader"});
        write(&record);
        let err = ledger.list_works().unwrap_err().to_string();
        assert!(err.contains("work-fixture") && err.contains("unknown_field"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ledger_open_allows_concurrent_mcp_and_relay_initialization() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = tmp_dir("termux-orch-concurrent-ledger");
        for index in 0..8 {
            let state = root.join(format!("state-{index}"));
            let barrier = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        barrier.wait();
                        Ledger::open(state.clone()).unwrap();
                    });
                }
            });
            assert_eq!(
                fs::metadata(state.join("jobs"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        symlink(root.join("state-0"), root.join("unsafe")).unwrap();
        assert!(Ledger::open(root.join("unsafe")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exposes_exactly_six_static_tools_with_uniform_annotations_and_disjoint_extensions() {
        let tools = build_static_tools();
        assert_eq!(tools.len(), 6);
        let names: HashSet<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        for expected in STATIC_TOOL_NAMES {
            assert!(names.contains(expected), "missing static tool {expected}");
        }
        for t in &tools {
            let j = t.to_mcp_json();
            assert_eq!(j["annotations"]["readOnlyHint"], true);
            assert_eq!(j["annotations"]["destructiveHint"], false);
            assert_eq!(j["annotations"]["openWorldHint"], false);
        }
        let reg = build_extension_registry();
        let cat = reg.catalog_json();
        for spec in cat["actions"].as_array().unwrap() {
            let act = spec["action"].as_str().unwrap();
            assert!(!names.contains(act), "extension overlaps static tool {act}");
        }
    }

    #[test]
    fn ledger_and_relay_full_tier1_promote_barrier_front_busy_backoff_and_rebind() {
        let root = tmp_dir("termux-orch-e2e");
        let state_dir = root.join("orch");
        let rcpt_dir = root.join("rcpts");
        let token_path = root.join("control.token");
        {
            let mut f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&token_path)
                .unwrap();
            f.write_all(b"0123456789abcdef0123456789abcdef0123456789abcdef\n")
                .unwrap();
        }

        #[derive(Default)]
        struct MockState {
            front_streaming: bool,
            worker_settled: bool,
            lose_delivery_reply: bool,
            renames: Vec<(String, String)>,
            sends: Vec<(Option<String>, String)>,
            projects: Vec<String>,
            pending_participant: Option<(String, String)>,
            pending_participant_sends: u32,
            lead_lanes: std::collections::HashMap<String, Value>,
            account_available: bool,
            front_updated_at_unix: u64,
            structured_review: Option<String>,
        }
        let mstate = Arc::new(Mutex::new(MockState {
            front_streaming: true,
            worker_settled: false,
            lose_delivery_reply: false,
            renames: Vec::new(),
            sends: Vec::new(),
            projects: Vec::new(),
            pending_participant: None,
            pending_participant_sends: 0,
            lead_lanes: Default::default(),
            account_available: true,
            front_updated_at_unix: ledger::now_unix(),
            structured_review: None,
        }));
        let mstate_srv = Arc::clone(&mstate);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop_srv = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv_clone = Arc::clone(&stop_srv);
        let srv = std::thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            while !stop_srv_clone.load(std::sync::atomic::Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                            .unwrap();
                        let req = read_mock_http_request(&mut stream).unwrap();
                        let first = req.lines().next().unwrap_or("");
                        let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("");
                        let body: Value = serde_json::from_str(body_str).unwrap_or(json!({}));
                        let mut st = mstate_srv.lock().unwrap();
                        let resp_val = if first.starts_with("GET /control/status") {
                            if st.account_available {
                                json!({"state":"ok","pinned_send":true,"auth_state":"authenticated","account":{"account_id":"acc-1","id":"u1"}})
                            } else {
                                json!({"state":"ok","pinned_send":true,"auth_state":"unknown"})
                            }
                        } else if first.starts_with("POST /control/projects") {
                            st.projects.push(body["name"].as_str().unwrap().to_owned());
                            json!({"state":"ok","project_id":"g-p-orch1","name":body["name"]})
                        } else if first
                            .starts_with("GET /control/projects/g-p-orch1?metadata_only=true")
                        {
                            json!({"state":"ok","project_id":"g-p-orch1","name":st.projects[0]})
                        } else if first.starts_with("GET /control/projects/g-p-orch1?") {
                            json!({"state":"ok","chats":[]})
                        } else if first.starts_with("GET /control/projects?") {
                            let projects: Vec<_> = st
                                .projects
                                .iter()
                                .map(|name| json!({"id":"g-p-orch1","name":name}))
                                .collect();
                            json!({"state":"ok","projects":projects,"next_cursor":null})
                        } else if first.starts_with("GET /control/chats?") {
                            json!({"state":"ok","chats":[{"id":"chat-f2","title":"New Mobile Chat","update_time_unix":st.front_updated_at_unix}]})
                        } else if first.starts_with("GET /control/chats/chat-f1") {
                            let messages: Vec<_> = st
                                .sends
                                .iter()
                                .filter(|(id, _)| id.as_deref() == Some("chat-f1"))
                                .map(|(_, text)| json!({"role":"user","text":text}))
                                .collect();
                            json!({"state":"ok","chat_id":"chat-f1","gizmo_id":"another-project","messages":messages})
                        } else if first.starts_with("GET /control/chats/chat-f2") {
                            json!({"state":"ok","chat_id":"chat-f2","messages":[{"role":"user","text":"MARKER_F2_CONTINUE please continue"}]})
                        } else if first.starts_with("GET /control/chats/chat-uncertain") {
                            json!({"state":"ok","chat_id":"chat-uncertain","gizmo_id":"g-p-orch1",
                                "messages":[{"role":"user","text":st.pending_participant.as_ref().unwrap().1}]})
                        } else if first.starts_with("GET /control/chats/chat-l1") {
                            let messages: Vec<_> = st
                                .sends
                                .iter()
                                .filter(|(id, _)| id.as_deref() == Some("chat-l1"))
                                .map(|(_, prompt)| json!({"role":"user","text":prompt}))
                                .collect();
                            json!({"state":"ok","chat_id":"chat-l1","gizmo_id":"g-p-orch1","messages":messages})
                        } else if first.contains("/rename") {
                            let cid = first
                                .split("/control/chats/")
                                .nth(1)
                                .and_then(|s| s.split("/rename").next())
                                .unwrap_or("")
                                .to_owned();
                            st.renames
                                .push((cid, body["title"].as_str().unwrap_or("").to_owned()));
                            json!({"state":"ok"})
                        } else if first.starts_with("POST /control/send") {
                            let cid = body["chat_id"].as_str().map(ToOwned::to_owned);
                            let prompt = body["prompt"].as_str().unwrap_or("").to_owned();
                            if matches!(cid.as_deref(), Some("chat-f1" | "chat-f2")) {
                                assert!(
                                    body["project_id"].is_null(),
                                    "Front delivery uses the target chat's project"
                                );
                            }
                            let drop_response =
                                st.lose_delivery_reply && prompt.starts_with("[ORCH_DELIVERY ");
                            if prompt.ends_with("UNCERTAIN_PARTICIPANT")
                                || prompt.contains("Lost Lead Fixture")
                            {
                                st.pending_participant_sends += 1;
                                st.pending_participant =
                                    Some((body["lane_id"].as_str().unwrap().to_owned(), prompt));
                                continue;
                            }
                            let assigned = cid.clone().unwrap_or_else(|| {
                                if body["prompt"].as_str().unwrap_or("").contains("Lead [L1]") {
                                    "chat-l1".to_owned()
                                } else {
                                    "chat-w1".to_owned()
                                }
                            });
                            let lane = body["lane_id"].as_str().unwrap().to_owned();
                            let receipt = json!({"state":"in_progress","chat_id":assigned,"lane_id":lane,"generating":true});
                            if assigned == "chat-l1" {
                                let observed = if cid.is_none() {
                                    json!({"state":"settled","chat_id":assigned,"lane_id":lane,"generating":false,"message_id":"launch-answer"})
                                } else {
                                    receipt.clone()
                                };
                                st.lead_lanes.insert(lane, observed);
                                st.sends.push((Some(assigned), prompt));
                            } else {
                                st.sends.push((cid, prompt));
                            }
                            if drop_response {
                                continue;
                            }
                            receipt
                        } else if first.starts_with("POST /control/observe") {
                            let cid = body["chat_id"].as_str().unwrap_or("");
                            if let Some(observed) = body["lane_id"]
                                .as_str()
                                .and_then(|lane| st.lead_lanes.get(lane))
                            {
                                observed.clone()
                            } else if let Some((lane, _)) = st
                                .pending_participant
                                .as_ref()
                                .filter(|(lane, _)| cid.is_empty() && body["lane_id"] == *lane)
                            {
                                json!({"state":"in_progress","lane_id":lane,"chat_id":"chat-uncertain","generating":true})
                            } else if cid == "chat-uncertain" {
                                json!({"state":"settled","chat_id":cid,"generating":false,"assistant_text":"ORIGINAL_RESULT"})
                            } else if cid == "chat-f1" || cid == "chat-f2" {
                                if st.front_streaming {
                                    json!({"state":"in_progress","chat_id":cid,"generating":true,"remote_stream_status":"IS_STREAMING"})
                                } else {
                                    json!({"state":"settled","chat_id":cid,"generating":false,"remote_stream_status":"COMPLETE"})
                                }
                            } else if cid == "chat-verifier" {
                                json!({"state":"settled","chat_id":cid,"generating":false,
                                    "assistant_text":st.structured_review.as_deref().unwrap_or("REJECTED: fixture found a regression")})
                            } else if cid == "chat-w1" {
                                if st.worker_settled {
                                    json!({"state":"settled","chat_id":cid,"generating":false,"assistant_text":"WORKER_1_DONE_OK"})
                                } else {
                                    json!({"state":"in_progress","chat_id":cid,"generating":true})
                                }
                            } else {
                                json!({"state":"settled","chat_id":cid,"generating":false})
                            }
                        } else {
                            json!({"state":"ok"})
                        };
                        let resp_body = resp_val.to_string();
                        let http = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                            resp_body.len()
                        );
                        let _ = stream.write_all(http.as_bytes());
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let ledger = Ledger::open(state_dir).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(token_path),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("/bin/true".to_owned()),
        });
        let mut handler = OrchMcpHandler::new(ledger.clone(), owners.clone(), rcpt_dir.clone());

        // 1. Tier 1 direct Work creation with a repository project and [F1] rename
        let (created, is_err) = handler.call_tool(
            "orch_work",
            &json!({
                "action": "create",
                "call_id": "c-create-1",
                "title": "Build Pipeline",
                "goal": "Run long build and verify",
                "tier": "direct",
                "project_scope": "humtr/codex",
                "project_name": "Wrapper",
                "front_chat_id": "chat-f1"
            }),
        );
        assert!(!is_err, "create failed: {created}");
        let wid = created["work_id"].as_str().unwrap().to_owned();
        assert_eq!(created["project_id"], "g-p-orch1");
        assert_eq!(created["project_name"], "Wrapper");

        // 2. Register Worker W1 (spawns chat-w1, renames [W1-build] ...) & arm Wait-Set
        let (w1, is_err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action": "register_worker",
                "call_id": "c-w1",
                "work_id": wid,
                "backend": "chatgpt",
                "slug": "build",
                "task_summary": "Run release build",
                "prompt": "Build it"
            }),
        );
        assert!(!is_err, "register_worker failed: {w1}");
        assert_eq!(w1["participant"]["participant_id"], "W1");
        assert_eq!(w1["session_title"], "[W1-build] Run release build");

        // 3. Promote Tier 1 -> Tier 2/3 orchestrated in place (attaches Lead L1, keeps W1!)
        let (prom, is_err) = handler.call_tool(
            "orch_work",
            &json!({
                "action": "promote",
                "call_id": "c-prom-1",
                "work_id": wid,
                "lead_kind": "chatgpt"
            }),
        );
        assert!(!is_err, "promote failed: {prom}");
        assert_eq!(prom["tier"], "orchestrated");
        assert_eq!(prom["lead"]["ref_id"], "chat-l1");
        assert_eq!(prom["preserved_participants"], 1);

        // 4. Arm Fan-in Barrier Wait-Set for W1 -> wake Lead L1
        let (ws, is_err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action": "wait_set",
                "call_id": "c-ws-1",
                "work_id": wid,
                "wake_target": "lead",
                "all_of": ["W1"]
            }),
        );
        assert!(!is_err, "wait_set failed: {ws}");

        // 5. While W1 is running, relay tick settles nothing
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        let t0 = relay.tick_once();
        assert_eq!(t0.participants_settled, 0);
        assert_eq!(t0.wait_sets_fired, 0);

        let seq_before_audit = ledger.load_work(&wid).unwrap().last_seq;
        // The first wake includes only the oldest twenty rows. The owner
        // accepts the message and closes the connection without a receipt.
        {
            let _lock = ledger.lock_work(&wid).unwrap();
            let mut work = ledger.load_work(&wid).unwrap();
            for i in 0..75 {
                ledger
                    .append_event_if_absent(
                        &mut work,
                        &format!("audit:{i}"),
                        "test.evidence",
                        "test",
                        &format!("evidence {i}"),
                        json!({}),
                    )
                    .unwrap();
            }
            ledger.save_work(&work).unwrap();
        }
        {
            let mut state = mstate.lock().unwrap();
            state.worker_settled = true;
            state.lose_delivery_reply = true;
        }
        let first_attempt = relay.tick_once();
        assert_eq!(first_attempt.participants_settled, 1);
        assert_eq!(first_attempt.wait_sets_fired, 1);
        assert_eq!(first_attempt.deliveries_sent, 0);
        {
            let _lock = ledger.lock_work(&wid).unwrap();
            let mut work = ledger.load_work(&wid).unwrap();
            assert_eq!(work.consumed_seq, 0);
            assert_eq!(work.pending_deliveries[0].advance_seq_to, Some(20));
            assert!(work.pending_deliveries[0].dispatch.is_some());
            work.pending_deliveries[0].next_attempt_unix = 0;
            ledger.save_work(&work).unwrap();
        }
        let restarted = RelayEngine::new(ledger.clone(), owners.clone());
        assert_eq!(restarted.tick_once().deliveries_sent, 1);
        let work_after_wake = ledger.load_work(&wid).unwrap();
        assert_eq!(work_after_wake.budget.wakeups_used, 1);
        assert_eq!(work_after_wake.consumed_seq, 20);
        assert_eq!(work_after_wake.last_seq, seq_before_audit + 75 + 2);
        let (page, is_err) = handler.call_tool(
            "orch_works",
            &json!({"action":"inbox","work_id":wid,"after_seq":20,"limit":2}),
        );
        assert!(!is_err, "{page}");
        assert_eq!(page["events"][0]["seq"], 21);
        assert_eq!(page["events"][1]["seq"], 22);
        let mut state = mstate.lock().unwrap();
        state.lose_delivery_reply = false;
        let wakes: Vec<_> = state
            .sends
            .iter()
            .filter(|(_, prompt)| prompt.contains("[ORCH_WAKEUP]"))
            .collect();
        assert_eq!(wakes.len(), 1);
        assert!(wakes[0].1.contains("- #1 "));
        assert!(wakes[0].1.contains("- #20 "));
        assert!(!wakes[0].1.contains("- #21 "));
        drop(state);

        // 7. New mobile chat F2 rebinds via marker -> [F2] Build Pipeline!
        mstate.lock().unwrap().account_available = false;
        let (unverified, error) = handler.call_tool("orch_work", &json!({
            "action":"rebind_front", "call_id":"unverified-front", "work_id":wid, "front_chat_id":"chat-f2"
        }));
        assert!(error, "{unverified}");
        assert_eq!(unverified["error"], "account_unavailable");
        assert_eq!(
            ledger
                .load_work(&wid)
                .unwrap()
                .front
                .latest_chat_id
                .as_deref(),
            Some("chat-f1")
        );
        {
            let mut state = mstate.lock().unwrap();
            state.account_available = true;
            // A timestamp ahead of the scan snapshot must not be accepted.
            // Simulate the response-time clock race without relying on a second boundary.
            state.front_updated_at_unix = ledger::now_unix().saturating_add(60);
        }
        let (future, error) = handler.call_tool(
            "orch_works",
            &json!({
                "action": "read", "call_id": "future-front", "work_id": wid,
                "rebind_front_marker": "MARKER_F2_CONTINUE"
            }),
        );
        assert!(error, "{future}");
        assert_eq!(future["error"], "front_resolve_failed");
        assert!(future["detail"]
            .as_str()
            .unwrap()
            .starts_with("front_marker_not_found:"));
        let unchanged = ledger.load_work(&wid).unwrap();
        assert_eq!(unchanged.front.latest_chat_id.as_deref(), Some("chat-f1"));
        assert_eq!(unchanged.front.generation, 1);
        // F2 already exists before the scan; do not generate its timestamp when
        // the HTTP response is sent after the scan has captured its clock.
        mstate.lock().unwrap().front_updated_at_unix = ledger::now_unix();
        let (reb, is_err) = handler.call_tool(
            "orch_works",
            &json!({
                "action": "read",
                "call_id": "c-rebind-2",
                "work_id": wid,
                "rebind_front_marker": "MARKER_F2_CONTINUE"
            }),
        );
        assert!(!is_err, "rebind_front failed: {reb}");
        assert_eq!(reb["work"]["front"]["latest_chat_id"], "chat-f2");
        assert_eq!(reb["work"]["front"]["generation"], 2);
        let (unreadable, error) = handler.call_tool("orch_work", &json!({
            "action":"rebind_front","call_id":"invalid-front","work_id":wid,"front_chat_id":"missing"
        }));
        assert!(error, "{unreadable}");
        assert_eq!(unreadable["error"], "front_chat_unverified");
        let rebound = ledger.load_work(&wid).unwrap();
        assert_eq!(rebound.front.latest_chat_id.as_deref(), Some("chat-f2"));
        assert!(!ledger
            .has_user_event_after(&wid, rebound.last_seq - 1)
            .unwrap());

        // Simulate termination after the inner rebind receipt was committed,
        // before Requests::run can settle the outer read. Recovery must not
        // replay the mutation or expose the inner payload as a read success.
        let (crash_work, error) = handler.call_tool(
            "orch_work",
            &json!({
                "action":"create","call_id":"read-crash-work","title":"Read recovery",
                "goal":"Preserve the original binding","tier":"direct","front_chat_id":"chat-f1"
            }),
        );
        assert!(!error, "{crash_work}");
        let crash_id = crash_work["work_id"].as_str().unwrap();
        let read = json!({"action":"read","call_id":"read-crash","work_id":crash_id,
            "rebind_front_chat_id":"chat-f2"});
        let requests = crate::requests::Requests::open(&ledger).unwrap();
        let queued = requests.submit("orch_works", &read, || None).unwrap();
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            requests
                .run(|tool, args, started| {
                    assert_eq!(tool, "orch_works");
                    assert_eq!(args, &read);
                    assert!(!started);
                    let (inner, error) = handler.call_tool(
                        "orch_work",
                        &json!({
                            "action":"rebind_front","call_id":"read-crash","work_id":crash_id,
                            "front_chat_id":"chat-f2"
                        }),
                    );
                    assert!(!error, "{inner}");
                    assert_eq!(inner["front_generation"], 2);
                    panic!("fixture interruption after inner receipt");
                })
                .unwrap();
        }));
        assert!(interrupted.is_err());
        let rename_count = mstate.lock().unwrap().renames.len();
        relay::run_requests(&ledger, &owners, rcpt_dir.clone()).unwrap();
        let recovered = requests
            .status(queued["operation_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(recovered["state"], "delivery_unknown", "{recovered}");
        assert_eq!(recovered["error"], "read_after_rebind_result_unconfirmed");
        let (readback, error) =
            handler.call_tool("orch_works", &json!({"action":"read","work_id":crash_id}));
        assert!(!error, "{readback}");
        assert_eq!(readback["work"]["front"]["generation"], 2);
        assert_eq!(readback["work"]["front"]["latest_chat_id"], "chat-f2");
        assert_eq!(mstate.lock().unwrap().renames.len(), rename_count);

        let (second, error) = handler.call_tool("orch_work", &json!({
            "action":"create", "call_id":"same-scope", "title":"Second Work", "goal":"Reuse project",
            "tier":"direct", "project_scope":"humtr/codex", "session_prefixes":{"front":""},
            "front_chat_id":"chat-other"
        }));
        assert!(!error, "{second}");
        assert_eq!(second["project_id"], created["project_id"]);
        assert_eq!(second["project_name"], "Wrapper");
        let state = mstate.lock().unwrap();
        assert_eq!(state.projects, ["Wrapper"]);
        assert!(state
            .renames
            .contains(&("chat-other".to_owned(), "Second Work".to_owned())));
        drop(state);

        let (notify_work, error) = handler.call_tool("orch_work", &json!({
            "action":"create","call_id":"notification-audit","title":"Notification audit",
            "goal":"test notification failure","tier":"direct","project_id":"offline","delivery_mode":"notify_only"
        }));
        assert!(!error, "{notify_work}");
        let other_id = notify_work["work_id"].as_str().unwrap();
        let (queued, error) = handler.call_tool(
            "orch_report",
            &json!({
                "action":"milestone","call_id":"notification-queued","work_id":other_id,
                "summary":"notification pending","flush_now":false
            }),
        );
        assert!(!error, "{queued}");

        let review_id = second["work_id"].as_str().unwrap();
        let launch = json!({"action":"register_worker", "call_id":"lost-worker-reply",
            "work_id":review_id, "backend":"chatgpt", "prompt":"UNCERTAIN_PARTICIPANT"});
        let (pending, error) = handler.call_tool("orch_dispatch", &launch);
        assert!(!error, "{pending}");
        assert_eq!(pending["state"], "pending");
        assert_eq!(
            ledger.load_work(review_id).unwrap().participants[0].state,
            "dispatching"
        );
        let (replayed, error) = handler.call_tool("orch_dispatch", &launch);
        assert!(!error, "{replayed}");
        assert_eq!(pending["participant"], replayed["participant"]);
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        let original = &ledger.load_work(review_id).unwrap().participants[0];
        assert_eq!(original.ref_id, "chat-uncertain");
        assert_eq!(original.result_summary.as_deref(), Some("ORIGINAL_RESULT"));
        assert_eq!(mstate.lock().unwrap().pending_participant_sends, 1);
        let (verifier, error) = handler.call_tool(
            "orch_dispatch",
            &json!({"action":"register_verifier", "call_id":"rejected-review",
                "work_id":review_id, "backend":"chatgpt", "ref_id":"chat-verifier"}),
        );
        assert!(!error, "{verifier}");
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        let (report, error) = handler.call_tool(
            "orch_report",
            &json!({"action":"complete", "call_id":"rejected-completion",
                "work_id":review_id, "summary":"All verified", "flush_now":false}),
        );
        assert!(error, "an unverified Work must not complete: {report}");
        assert_eq!(report["error"], "verification_required");
        assert!(ledger
            .read_events(review_id, 0, 100)
            .unwrap()
            .iter()
            .all(|event| event.kind != "verifier.passed"));
        // Isolate verification fixtures from the front-delivery test ledger.
        // A verdict notification can become due after the tick's sampled time;
        // it must not change another fixture's global delivery count.
        {
            let ledger = Ledger::open(root.join("verdict-ledger")).unwrap();
            let mut handler = OrchMcpHandler::new(
                ledger.clone(),
                owners.clone(),
                root.join("verdict-receipts"),
            );
            let (structured, error) = handler.call_tool("orch_work", &json!({
                "action":"create", "call_id":"structured-review-work", "title":"Structured review",
                "goal":"Record an independent rejection", "verification_policy":"independent_review",
                "delivery_mode":"notify_only"
            }));
            assert!(!error, "{structured}");
            let structured_id = structured["work_id"].as_str().unwrap();
            let (bound, error) = handler.call_tool(
                "orch_dispatch",
                &json!({
                    "action":"register_verifier", "call_id":"attach-structured-verifier",
                    "work_id":structured_id, "backend":"chatgpt", "ref_id":"chat-verifier"
                }),
            );
            assert!(!error, "{bound}");
            let challenge = ledger.load_work(structured_id).unwrap().participants[0]
                .verification
                .as_ref()
                .unwrap()
                .challenge
                .clone();
            mstate.lock().unwrap().structured_review = Some(
                json!({
                    "challenge":challenge,"verdict":"fail","evidence_refs":["test.log:5"],
                    "blocking_issues":["regression"]
                })
                .to_string(),
            );
            RelayEngine::new(ledger.clone(), owners.clone())
                .process_work(structured_id)
                .unwrap();
            let failure = ledger.load_work(structured_id).unwrap();
            assert_eq!(failure.state, "failed_verification");
            assert_eq!(
                failure.participants[0]
                    .verification
                    .as_ref()
                    .unwrap()
                    .blocking_issues,
                ["regression"]
            );
            // Exercise the actual provider observation -> relay verdict -> ledger
            // -> completion path, not just a JSON parser or a fabricated ledger.
            for (case, expected) in [
                ("wrapped-pass", "pass"),
                ("wrapped-fail", "fail"),
                ("wrong-challenge", "inconclusive"),
                ("stale-subject", "inconclusive"),
                ("empty-evidence", "inconclusive"),
                ("pass-with-blocker", "inconclusive"),
                ("prefix-prose", "inconclusive"),
                ("suffix-prose", "inconclusive"),
                ("nested-wrapper", "inconclusive"),
                ("unknown-field", "inconclusive"),
                ("duplicate-verdict", "inconclusive"),
                ("oversize-evidence", "inconclusive"),
                ("raw-pass", "pass"),
            ] {
                let (created, error) = handler.call_tool(
                    "orch_work",
                    &json!({
                        "action":"create", "call_id":format!("verdict-case-{case}"),
                        "title":"Verdict envelope fixture", "goal":"Check owner receipt",
                        "verification_policy":"independent_review", "delivery_mode":"notify_only"
                    }),
                );
                assert!(!error, "{created}");
                let id = created["work_id"].as_str().unwrap();
                let (bound, error) = handler.call_tool(
                    "orch_dispatch",
                    &json!({
                        "action":"register_verifier", "call_id":format!("verdict-bind-{case}"),
                        "work_id":id, "backend":"chatgpt", "ref_id":"chat-verifier", "slug":"audit"
                    }),
                );
                assert!(!error, "{bound}");
                let record = ledger.load_work(id).unwrap();
                let verification = record.participants[0].verification.as_ref().unwrap();
                let mut payload = json!({
                    "challenge":verification.challenge, "verdict":"pass",
                    "evidence_refs":["fixture.log:1"], "blocking_issues":[]
                });
                match case {
                    "wrapped-fail" => {
                        payload["verdict"] = json!("fail");
                        payload["blocking_issues"] = json!(["fixture regression"]);
                    }
                    "wrong-challenge" => payload["challenge"] = json!("wrong"),
                    "empty-evidence" => payload["evidence_refs"] = json!([]),
                    "pass-with-blocker" => payload["blocking_issues"] = json!(["regression"]),
                    "unknown-field" => payload["unexpected"] = json!(true),
                    "oversize-evidence" => payload["evidence_refs"] = json!(["x".repeat(401)]),
                    "stale-subject" => {
                        let (changed, error) = handler.call_tool(
                            "orch_work",
                            &json!({
                                "action":"update_scope", "call_id":"verdict-stale-scope",
                                "work_id":id, "goal":"Changed after registration"
                            }),
                        );
                        assert!(!error, "{changed}");
                    }
                    _ => {}
                }
                let wrapped = format!("<escape>\n{payload}\n</escape>");
                let wire = match case {
                    "prefix-prose" => format!("Note: {wrapped}"),
                    "suffix-prose" => format!("{wrapped} Note"),
                    "nested-wrapper" => format!("<escape>{wrapped}</escape>"),
                    "duplicate-verdict" => wrapped.replacen(
                        "\"verdict\":\"pass\"",
                        "\"verdict\":\"fail\",\"verdict\":\"pass\"",
                        1,
                    ),
                    "raw-pass" => payload.to_string(),
                    _ => wrapped,
                };
                mstate.lock().unwrap().structured_review = Some(wire);
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(id)
                    .unwrap();
                let saved = ledger.load_work(id).unwrap();
                let verdict = saved.participants[0].verification.as_ref().unwrap();
                assert_eq!(json!(verdict.verdict), json!(expected), "{case}");
                assert_eq!(saved.participants[0].state, "completed", "{case}");
                let event_kind = match expected {
                    "pass" => "verifier.passed",
                    "fail" => "verifier.rejected",
                    _ => "verifier.inconclusive",
                };
                let events = ledger.read_events(id, 0, 100).unwrap();
                assert_eq!(
                    events.iter().filter(|e| e.kind == event_kind).count(),
                    1,
                    "{case}"
                );
                // Restart/re-entry must not re-observe or reclassify a settled turn.
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(id)
                    .unwrap();
                let events = ledger.read_events(id, 0, 100).unwrap();
                assert_eq!(
                    events.iter().filter(|e| e.kind == event_kind).count(),
                    1,
                    "{case}"
                );
                if expected == "pass" {
                    assert_eq!(verdict.evidence, ["fixture.log:1"]);
                    assert!(verdict.blocking_issues.is_empty());
                    let (completed, error) = handler.call_tool(
                        "orch_report",
                        &json!({
                            "action":"complete", "call_id":format!("verdict-complete-{case}"),
                            "work_id":id, "summary":"Verified", "flush_now":false
                        }),
                    );
                    assert!(!error, "{case}: {completed}");
                    assert_eq!(completed["work_state"], "completed", "{case}");
                    // Settle this fixture's own completion delivery before the
                    // enclosing test measures another Work's delivery count.
                    let delivered = RelayEngine::new(ledger.clone(), owners.clone())
                        .process_work(id)
                        .unwrap();
                    assert_eq!(delivered.deliveries_sent, 1, "{case}");
                    assert!(ledger.load_work(id).unwrap().pending_deliveries.is_empty());
                } else if expected == "fail" {
                    assert_eq!(saved.state, "failed_verification", "{case}");
                    assert_eq!(verdict.blocking_issues, ["fixture regression"]);
                } else {
                    assert_eq!(saved.state, "waiting_user", "{case}");
                    assert!(verdict.evidence.is_empty(), "{case}");
                    let (blocked, error) = handler.call_tool(
                        "orch_report",
                        &json!({
                            "action":"complete", "call_id":format!("verdict-blocked-{case}"),
                            "work_id":id, "summary":"Must not complete", "flush_now":false
                        }),
                    );
                    assert!(error, "{case}: {blocked}");
                    assert_eq!(blocked["error"], "verification_required", "{case}");
                }
            }
        }
        let (lost_lead, error) = handler.call_tool(
            "orch_work",
            &json!({"action":"create",
            "call_id":"lost-lead", "tier":"orchestrated", "title":"Lost Lead Fixture",
            "goal":"Reconcile the original launch", "project_scope":"humtr/codex"}),
        );
        assert!(!error, "{lost_lead}");
        assert_eq!(lost_lead["state"], "pending");
        let lost_id = lost_lead["work_id"].as_str().unwrap();
        assert!(ledger.load_work(lost_id).unwrap().pending_lead.is_some());
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(lost_id)
            .unwrap();
        let recovered = ledger.load_work(lost_id).unwrap();
        assert!(recovered.pending_lead.is_none());
        assert_eq!(recovered.lead.unwrap().ref_id, "chat-uncertain");
        assert_eq!(mstate.lock().unwrap().pending_participant_sends, 2);

        // 8. Lead submits complete report while F2 is streaming on mobile -> deferred (PENDING_DELIVERY)!
        let (rep, is_err) = handler.call_tool(
            "orch_report",
            &json!({
                "action": "complete",
                "call_id": "c-rep-final",
                "work_id": wid,
                "summary": "All verified!",
                "flush_now": true
            }),
        );
        assert!(!is_err, "report failed: {rep}");
        assert_eq!(rep["delivered_immediately"], false);
        assert_eq!(rep["pending_deliveries"], 1);

        // Flushing a busy report must not report or flush another Work.
        assert_eq!(
            ledger.load_work(other_id).unwrap().pending_deliveries.len(),
            1
        );
        let failing_notifications = RelayEngine::new(
            ledger.clone(),
            OwnerClient::new(OwnerConfig {
                provider_url: format!("http://{addr}"),
                token_path: None,
                home: root.clone(),
                tmpdir: root.clone(),
                codex_socket_override: None,
                notify_cmd: Some("/bin/false".to_owned()),
            }),
        );
        let failed = failing_notifications.process_work(other_id).unwrap();
        assert_eq!(failed.deliveries_sent, 0);
        let other = ledger.load_work(other_id).unwrap();
        assert_eq!(
            other.pending_deliveries[0].last_error.as_deref(),
            Some("front_notification_failed")
        );
        assert!(!other.pending_deliveries[0].notified);

        {
            let _lock = ledger.lock_work(other_id).unwrap();
            let mut work = ledger.load_work(other_id).unwrap();
            let pending = &mut work.pending_deliveries[0];
            pending.receipts_tracked = false;
            pending.last_error = Some("chatgpt_provider_transport_lost".to_owned());
            pending.next_attempt_unix = 0;
            ledger.save_work(&work).unwrap();
        }
        assert_eq!(relay.process_work(other_id).unwrap().deliveries_sent, 0);
        assert_eq!(
            ledger.load_work(other_id).unwrap().pending_deliveries[0]
                .last_error
                .as_deref(),
            Some("legacy_delivery_receipt_unconfirmed"),
        );

        // 9. Mobile finishes streaming (stream_status=COMPLETE), force next_attempt_unix=0 -> delivered to F2!
        mstate.lock().unwrap().front_streaming = false;
        {
            let _lk = ledger.lock_work(&wid).unwrap();
            let mut w = ledger.load_work(&wid).unwrap();
            w.pending_deliveries[0].next_attempt_unix = 0;
            ledger.save_work(&w).unwrap();
        }
        let t2 = relay.tick_once();
        assert_eq!(t2.deliveries_sent, 1);
        let final_w = ledger.load_work(&wid).unwrap();
        assert!(final_w.pending_deliveries.is_empty());
        assert_eq!(final_w.state, "completed");

        let sends = mstate.lock().unwrap().sends.clone();
        assert!(sends
            .iter()
            .any(|(cid, p)| cid.as_deref() == Some("chat-l1") && p.contains("[ORCH_WAKEUP]")));
        assert!(sends
            .iter()
            .any(|(cid, p)| cid.as_deref() == Some("chat-f2")
                && p.contains("[ORCH_REPORT:complete]")));

        let (result, error) = handler.call_tool("orch_work", &json!({
            "action":"create","call_id":"front-in-flight-create","title":"In-flight Front",
            "goal":"Transfer future notices","front_chat_id":"chat-f1","project_scope":"humtr/codex"
        }));
        assert!(!error, "{result}");
        let in_flight = result["work_id"].as_str().unwrap();
        mstate.lock().unwrap().lose_delivery_reply = true;
        let (queued, error) = handler.call_tool(
            "orch_report",
            &json!({
                "action":"milestone","call_id":"front-in-flight-message","work_id":in_flight,
                "summary":"ORIGINAL_FRONT_MESSAGE","flush_now":true
            }),
        );
        assert!(!error, "{queued}");
        let work = ledger.load_work(in_flight).unwrap();
        assert_eq!(
            work.pending_deliveries[0].dispatch.as_ref().unwrap().ref_id,
            "chat-f1"
        );
        let (moved, error) = handler.call_tool(
            "orch_works",
            &json!({
                "action":"read","call_id":"front-in-flight-move","work_id":in_flight,
                "rebind_front_chat_id":"chat-f2"
            }),
        );
        assert!(!error, "{moved}");
        {
            let _lock = ledger.lock_work(in_flight).unwrap();
            let mut work = ledger.load_work(in_flight).unwrap();
            work.pending_deliveries[0].next_attempt_unix = 0;
            ledger.save_work(&work).unwrap();
        }
        assert_eq!(relay.process_work(in_flight).unwrap().deliveries_sent, 1);
        assert_eq!(
            ledger
                .load_work(in_flight)
                .unwrap()
                .front
                .latest_chat_id
                .as_deref(),
            Some("chat-f2")
        );
        let sends = mstate.lock().unwrap().sends.clone();
        let matching: Vec<_> = sends
            .iter()
            .filter(|(_, prompt)| prompt.contains("ORIGINAL_FRONT_MESSAGE"))
            .collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].0.as_deref(), Some("chat-f1"));

        stop_srv.store(true, std::sync::atomic::Ordering::Release);
        let _ = srv.join();
        let _ = fs::remove_dir_all(&root);
    }

    // The control client writes headers and body separately. TCP can split either.
    // Bound the fixture read to its original 16 KiB capacity and require the
    // complete declared body before letting the mock classify the request.
    fn read_mock_http_request(stream: impl Read) -> std::io::Result<String> {
        use std::io::{BufRead, BufReader, Error, ErrorKind};
        const MAX_REQUEST: usize = 16384;
        let mut reader = BufReader::new(stream.take(MAX_REQUEST as u64));
        let mut request = String::new();
        loop {
            let start = request.len();
            if reader.read_line(&mut request)? == 0 {
                return Err(Error::new(
                    ErrorKind::UnexpectedEof,
                    "incomplete mock HTTP header",
                ));
            }
            if &request[start..] == "\r\n" {
                break;
            }
        }
        let content_len = request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map(|(_, value)| value.trim().parse::<usize>())
            .transpose()
            .map_err(|error| Error::new(ErrorKind::InvalidData, error))?
            .unwrap_or(0);
        if content_len > MAX_REQUEST - request.len() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "mock HTTP request too large",
            ));
        }
        let mut body = vec![0; content_len];
        reader.read_exact(&mut body)?;
        request.push_str(
            std::str::from_utf8(&body)
                .map_err(|error| Error::new(ErrorKind::InvalidData, error))?,
        );
        Ok(request)
    }

    #[test]
    fn mock_http_request_reads_split_headers_and_body() {
        let body = r#"{"chat_id":"chat-w2","local_only":false}"#;
        let request = format!(
            "POST /control/observe HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let bytes = request.as_bytes();
        // A chained reader returns the first fragment before the second, even
        // when both fit in a single buffer. Exercise every possible split.
        for split in 1..bytes.len() {
            let read = read_mock_http_request(bytes[..split].chain(&bytes[split..])).unwrap();
            assert_eq!(read, request, "split at {split}");
            let args: Value = serde_json::from_str(read.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(args["chat_id"], "chat-w2");
            assert_eq!(args["local_only"], false);
        }
        assert!(read_mock_http_request(&bytes[..bytes.len() - 1]).is_err());
        assert!(read_mock_http_request(&bytes[..10]).is_err());
        assert!(read_mock_http_request(
            b"POST / HTTP/1.1\r\nContent-Length: 16384\r\n\r\n".as_slice()
        )
        .is_err());
        let get = "GET /control/status HTTP/1.1\r\n\r\n";
        assert_eq!(read_mock_http_request(get.as_bytes()).unwrap(), get);
    }

    #[test]
    fn relay_throttles_rollover_handles_429_cleanly_and_enforces_chatgpt_concurrency_cap() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        let root = std::env::temp_dir().join(format!("orch-rl-{}", ledger::generate_id("test")));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let tok_path = root.join("control.token");
        ledger::write_atomic_private(&tok_path, b"tok-rl-test-1234567890abcdef1234567890\n")
            .unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let read_calls = Arc::new(AtomicUsize::new(0));
        let read_calls_bg = Arc::clone(&read_calls);
        let send_429 = Arc::new(AtomicBool::new(false));
        let send_429_bg = Arc::clone(&send_429);
        let observe_429 = Arc::new(AtomicBool::new(false));
        let observe_429_bg = Arc::clone(&observe_429);
        let terminal_mode = Arc::new(AtomicUsize::new(0));
        let terminal_mode_bg = Arc::clone(&terminal_mode);
        let legacy_stop_calls = Arc::new(AtomicUsize::new(0));
        let legacy_stop_calls_bg = Arc::clone(&legacy_stop_calls);
        let attached_local_calls = Arc::new(AtomicUsize::new(0));
        let attached_local_calls_bg = Arc::clone(&attached_local_calls);
        let attached_remote_calls = Arc::new(AtomicUsize::new(0));
        let attached_remote_calls_bg = Arc::clone(&attached_remote_calls);

        let srv = std::thread::spawn(move || {
            use std::io::Write;
            while !stop_bg.load(Ordering::Acquire) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let req = read_mock_http_request(&mut stream).unwrap();
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let body = match (method, path) {
                    ("GET", "/control/status?account_only=true") => json!({
                        "state":"ok","pinned_send":true,"auth_state":"authenticated",
                        "account":{"account_id":"acc-rl","id":"u1"}
                    }),
                    ("GET", p) if p.starts_with("/control/chats/") => {
                        read_calls_bg.fetch_add(1, Ordering::AcqRel);
                        json!({
                            "state":"ok","chat_id":"chat-lead-1","gizmo_id":"proj-1",
                            "user_turn_count":2,"messages":[{"role":"user","text":"[ORCH_DISPATCH dispatch_legacy_lead]\noriginal launch"}]
                        })
                    }
                    ("POST", "/control/observe") => {
                        let args: Value =
                            serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                        let lane = args["lane_id"].as_str().unwrap_or_default();
                        let mode = terminal_mode_bg.load(Ordering::Acquire);
                        let chat = args["chat_id"].as_str().unwrap_or_default();
                        if lane == "dispatch_legacy_lead" {
                            match mode {
                                6 => {
                                    json!({"state":"in_progress","lane_id":lane,"chat_id":"chat-lead-1","generating":true})
                                }
                                7 => {
                                    json!({"state":"stopped","lane_id":lane,"chat_id":"chat-lead-1","generating":false})
                                }
                                _ => json!({"state":"not_found","generating":false}),
                            }
                        } else if matches!(mode, 4 | 5) && matches!(chat, "chat-w1" | "chat-w2") {
                            if args["local_only"] == true {
                                attached_local_calls_bg.fetch_add(1, Ordering::AcqRel);
                            } else {
                                attached_remote_calls_bg.fetch_add(1, Ordering::AcqRel);
                            }
                            if args["local_only"] != true {
                                json!({"state":"settled","generating":false,"chat_id":chat,
                                    "assistant_text":"Earlier assistant reply"})
                            } else if mode == 5 || !lane.is_empty() {
                                json!({"state":"not_found","generating":false})
                            } else if chat == "chat-w1" {
                                json!({"state":"error","terminal_turn":true,"error":"backend_http_429",
                                    "retry_after":"45","lane_id":"attached-failed","chat_id":chat,"generating":false})
                            } else {
                                json!({"state":"stopped","lane_id":"attached-stopped","chat_id":chat,"generating":false})
                            }
                        } else if mode > 0 && matches!(lane, "lane-terminal-1" | "lane-terminal-2")
                        {
                            let chat = if lane == "lane-terminal-1" {
                                "chat-w1"
                            } else {
                                "chat-w2"
                            };
                            match (mode, lane) {
                                (1, "lane-terminal-1") => json!({"state":"error",
                                    "terminal_turn":true,"error":"backend_http_429",
                                    "retry_after":"45","lane_id":lane,"chat_id":chat,"generating":false}),
                                (2, "lane-terminal-1") => json!({"state":"in_progress",
                                    "lane_id":lane,"chat_id":chat,"generating":true}),
                                (2, _) => json!({"state":"stopped","lane_id":lane,
                                    "chat_id":"wrong-chat","generating":false}),
                                _ => json!({"state":"stopped","lane_id":lane,
                                    "chat_id":chat,"generating":false}),
                            }
                        } else if observe_429_bg.load(Ordering::Acquire) {
                            json!({
                                "state":"error","error":"backend_http_429",
                                "detail":"Too many requests","retry_after":"45"
                            })
                        } else if send_429_bg.load(Ordering::Acquire) {
                            json!({"state":"settled","generating":false,"chat_id":"chat-lead-1"})
                        } else {
                            json!({"state":"in_progress","generating":true,"chat_id":"chat-w1"})
                        }
                    }
                    ("POST", "/control/stop") => {
                        let args: Value =
                            serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                        if args["lane_id"] == "dispatch_legacy_lead" {
                            assert_eq!(args["chat_id"], "chat-lead-1");
                            legacy_stop_calls_bg.fetch_add(1, Ordering::AcqRel);
                        }
                        json!({"state":"error","error":"stop_unconfirmed"})
                    }
                    ("POST", "/control/send") => {
                        if send_429_bg.load(Ordering::Acquire) {
                            json!({
                                "state":"error","error":"backend_http_429",
                                "detail":"Too many requests","retry_after":"45"
                            })
                        } else {
                            json!({"state":"in_progress","chat_id":"chat-w-new"})
                        }
                    }
                    _ => json!({"state":"ok"}),
                };
                let payload = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let ledger = ledger::Ledger::open(root.join("orch")).unwrap();
        let owners = owners::OwnerClient::new(owners::OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(tok_path),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("true".to_owned()),
        });
        let mut handler =
            mcp::OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));

        // Create Work with ChatGPT Lead + 2 active ChatGPT workers (hitting default cap 2)
        let mut work = ledger::WorkRecord {
            schema: ledger::WORK_SCHEMA.to_owned(),
            work_id: "work_rl_test_0001".to_owned(),
            title: "RL test".to_owned(),
            tier: "orchestrated".to_owned(),
            goal: "Test".to_owned(),
            completion_criteria: vec![],
            state: "running".to_owned(),
            account_id: Some("acc-rl".to_owned()),
            project_id: Some("proj-1".to_owned()),
            project_name: None,
            project_scope: None,
            session_prefixes: Default::default(),
            delivery_mode: "inject_and_notify".to_owned(),
            front: ledger::FrontBinding {
                latest_chat_id: Some("chat-lead-1".to_owned()),
                generation: 1,
                history: vec![],
            },
            lead: Some(ledger::LeadBinding {
                kind: "chatgpt".to_owned(),
                ref_id: "chat-lead-1".to_owned(),
                turn_id: None,
                profile: None,
                model: None,
                reasoning_effort: None,
                generation: 1,
                history: vec![],
                rollover_internal_turns: 0,
                dispatch_id: None,
            }),
            pending_lead: None,
            lead_round: None,
            lead_rollover: None,
            lead_replay: None,
            participants: vec![
                ledger::Participant {
                    extra: Default::default(),
                    participant_id: "W1".to_owned(),
                    index: 1,
                    role: "worker".to_owned(),
                    backend: "chatgpt".to_owned(),
                    ref_id: "chat-w1".to_owned(),
                    turn_id: None,
                    profile: None,
                    slug: "w1".to_owned(),
                    task_summary: "w1".to_owned(),
                    owner_scope: None,
                    write_workspace: None,
                    step_id: None,
                    worktree: None,
                    changed_paths: vec![],
                    write_paths: vec![],
                    call_id: None,
                    dispatch_id: None,
                    state: "running".to_owned(),
                    result_summary: None,
                    verification: None,
                    created_at_unix: ledger::now_unix(),
                    updated_at_unix: ledger::now_unix(),
                },
                ledger::Participant {
                    extra: Default::default(),
                    participant_id: "W2".to_owned(),
                    index: 2,
                    role: "worker".to_owned(),
                    backend: "chatgpt".to_owned(),
                    ref_id: "chat-w2".to_owned(),
                    turn_id: None,
                    profile: None,
                    slug: "w2".to_owned(),
                    task_summary: "w2".to_owned(),
                    owner_scope: None,
                    write_workspace: None,
                    step_id: None,
                    worktree: None,
                    changed_paths: vec![],
                    write_paths: vec![],
                    call_id: None,
                    dispatch_id: None,
                    state: "running".to_owned(),
                    result_summary: None,
                    verification: None,
                    created_at_unix: ledger::now_unix(),
                    updated_at_unix: ledger::now_unix(),
                },
            ],
            steps: vec![],
            verification_policy: ledger::VerificationPolicy::None,
            review_cwd: None,
            wait_set: None,
            pending_deliveries: vec![],
            consumed_seq: 0,
            last_seq: 1,
            budget: ledger::WorkBudget::default(),
            created_at_unix: ledger::now_unix(),
            updated_at_unix: ledger::now_unix(),
            extra: Default::default(),
        };
        ledger.save_work(&work).unwrap();

        // Unknown IDs in either barrier list must not change the durable Wait-Set.
        for key in ["all_of", "any_of"] {
            let mut args = json!({
                "action": "wait_set",
                "work_id": "work_rl_test_0001",
                "call_id": format!("unknown-{key}")
            });
            args[key] = json!(["w1"]);
            let (result, is_error) = handler.call_tool("orch_dispatch", &args);
            assert!(is_error, "{result}");
            assert_eq!(result["error"], "unknown_participant_id", "{result}");
            let detail = result["detail"].as_str().unwrap();
            for participant in &work.participants {
                assert!(detail.contains(&participant.participant_id), "{detail}");
            }
            let unchanged = ledger.load_work("work_rl_test_0001").unwrap();
            assert!(unchanged.wait_set.is_none());
            assert_eq!(unchanged.state, work.state);
        }

        // Count attempts at the actual owner boundary, not at relay tick level.
        let local_before = owners.local_observe_calls();
        let remote_before = owners.remote_chatgpt_calls();
        owners.chatgpt_observe_chat("chat-w1", true).unwrap();
        owners.chatgpt_observe_lane("lane-test").unwrap();
        owners.chatgpt_observe_chat("chat-w1", false).unwrap();
        assert_eq!(owners.local_observe_calls(), local_before + 2);
        assert_eq!(owners.remote_chatgpt_calls(), remote_before + 1);

        // 1. Per-account ChatGPT concurrency cap rejects 3rd ChatGPT worker before touching provider.
        let (cap_res, cap_err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action": "register_worker",
                "work_id": "work_rl_test_0001",
                "backend": "chatgpt",
                "slug": "w3",
                "task_summary": "w3",
                "prompt": "run third worker",
                "call_id": "cap-check-3"
            }),
        );
        assert!(cap_err, "{cap_res}");
        assert_eq!(cap_res["error"], "chatgpt_concurrency_limit", "{cap_res}");

        // A malformed unrelated Work must not erase this account's two
        // active participants. The same launch admission owner must fail
        // before any new participant or remote owner call is created.
        let corrupt = ledger.jobs_dir().join("work-invalid-inventory");
        ledger::ensure_private_dir(&corrupt).unwrap();
        fs::create_dir(corrupt.join("work.json")).unwrap();
        assert!(ledger.list_works().is_err());
        let before = ledger.load_work("work_rl_test_0001").unwrap();
        let remote_before = owners.remote_chatgpt_calls();
        let (bad_inventory, bad_inventory_err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action": "register_worker",
                "work_id": "work_rl_test_0001",
                "backend": "chatgpt",
                "slug": "w3",
                "task_summary": "w3",
                "prompt": "run third worker",
                "call_id": "cap-check-invalid-inventory"
            }),
        );
        assert!(bad_inventory_err, "{bad_inventory}");
        assert_eq!(
            bad_inventory["error"], "ledger_read_failed",
            "{bad_inventory}"
        );
        let after = ledger.load_work("work_rl_test_0001").unwrap();
        assert_eq!(after.participants.len(), before.participants.len());
        assert_eq!(after.last_seq, before.last_seq);
        assert_eq!(owners.remote_chatgpt_calls(), remote_before);
        fs::remove_dir_all(corrupt).unwrap();

        // 2. Five consecutive ticks must NOT hammer GET /control/chats/chat-lead-1 (at most 1 read).
        let relay = relay::RelayEngine::new(ledger.clone(), owners.clone());
        for _ in 0..5 {
            let _ = relay.tick_once();
        }
        assert_eq!(
            read_calls.load(Ordering::Acquire),
            0,
            "a disabled threshold must not read remote conversation history"
        );

        // 3. Transient 429 on observe must NOT mark running ChatGPT worker as failed,
        // and must engage OwnerGate cooldown so subsequent ticks make 0 HTTP calls.
        observe_429.store(true, Ordering::Release);
        let _ = relay.tick_once();
        let after_obs = ledger.load_work("work_rl_test_0001").unwrap();
        assert_eq!(after_obs.participants[0].state, "running");
        assert!(owners.chatgpt_cooldown_remaining_secs() > 0);
        assert!(owners.rate_limit_hits() >= 1);
        let calls_at_cooldown = owners.remote_chatgpt_calls();
        for _ in 0..3 {
            let _ = relay.tick_once();
        }
        assert_eq!(
            owners.remote_chatgpt_calls(),
            calls_at_cooldown,
            "OwnerGate cooldown must suppress remote ChatGPT calls"
        );

        // 4. Fresh OwnerClient: 429 on delivery send clears dispatch (no stuck delivery_receipt_unconfirmed)
        // and applies Retry-After backoff >= 45s.
        observe_429.store(false, Ordering::Release);
        send_429.store(true, Ordering::Release);
        let mut tracked_work = work.clone();
        work.participants.clear();
        work.pending_deliveries.push(ledger::PendingDelivery {
            delivery_id: "wakeup:test:1".to_owned(),
            target: "lead".to_owned(),
            kind: "wakeup".to_owned(),
            title: "wake".to_owned(),
            payload_text: "hello".to_owned(),
            advance_seq_to: Some(1),
            dispatch: None,
            receipts_tracked: true,
            notified: false,
            attempts: 0,
            next_attempt_unix: 0,
            last_error: None,
            created_at_unix: ledger::now_unix(),
        });
        ledger.save_work(&work).unwrap();
        let fresh_owners = owners::OwnerClient::new(owners::OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(root.join("control.token")),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("true".to_owned()),
        });
        let fresh_relay = relay::RelayEngine::new(ledger.clone(), fresh_owners.clone());
        let now_before = ledger::now_unix();
        let summary = fresh_relay.tick_once();
        assert_eq!(summary.deliveries_deferred, 1);
        let after_429 = ledger.load_work("work_rl_test_0001").unwrap();
        assert_eq!(after_429.pending_deliveries.len(), 1);
        let del = &after_429.pending_deliveries[0];
        assert!(
            del.dispatch.is_none(),
            "backend_http_429 must clear delivery.dispatch instead of sticking in delivery_receipt_unconfirmed"
        );
        assert_eq!(del.last_error.as_deref(), Some("backend_http_429"));
        assert!(
            del.next_attempt_unix >= now_before + 45,
            "delivery backoff must honor retry_after=45s (got {} vs {})",
            del.next_attempt_unix,
            now_before + 45
        );
        assert!(fresh_owners.chatgpt_cooldown_remaining_secs() > 0);
        let rejected = after_429
            .lead_round
            .as_ref()
            .expect("rejected attempt retained");
        assert_eq!(
            rejected.disposition,
            Some(ledger::RoundDisposition::RejectedBeforeDispatch)
        );
        assert!(rejected.projected);
        assert!(rejected.retry_not_before_unix.unwrap() >= now_before + 45);
        assert!(!after_429.lead_effect_available());

        // A settled 429 is lane evidence, not a second admission failure.
        // Confirm both normal stopped-worker failure and cancellation behavior
        // against the same lane/chat identifiers, not a local stop flag.
        send_429.store(false, Ordering::Release);
        let clean_owners = owners::OwnerClient::new(owners::OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(root.join("control.token")),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("true".to_owned()),
        });
        let clean_relay = relay::RelayEngine::new(ledger.clone(), clean_owners.clone());

        // Attached ref_id registrations have no dispatch lane. A prior remote
        // reply is not evidence of success when the local tracked turn failed
        // or stopped. Only a missing local turn permits remote fallback.
        let mut attached = tracked_work.clone();
        attached.work_id = "work_rl_attached_terminal".to_owned();
        assert!(attached
            .participants
            .iter()
            .all(|p| p.dispatch_id.is_none()));
        ledger.save_work(&attached).unwrap();
        terminal_mode.store(4, Ordering::Release);
        assert_eq!(
            clean_relay
                .process_work(&attached.work_id)
                .unwrap()
                .participants_settled,
            2
        );
        let settled = ledger.load_work(&attached.work_id).unwrap();
        for (p, detail) in settled
            .participants
            .iter()
            .zip(["backend_http_429", "ChatGPT turn stopped"])
        {
            assert_eq!(p.state, "failed");
            assert_eq!(p.result_summary.as_deref(), Some(detail));
        }
        assert_eq!(attached_local_calls.load(Ordering::Acquire), 2);
        assert_eq!(attached_remote_calls.load(Ordering::Acquire), 0);
        assert_eq!(clean_owners.chatgpt_cooldown_remaining_secs(), 0);
        assert_eq!(clean_owners.rate_limit_hits(), 0);

        attached.work_id = "work_rl_attached_fallback".to_owned();
        ledger.save_work(&attached).unwrap();
        terminal_mode.store(5, Ordering::Release);
        assert_eq!(
            clean_relay
                .process_work(&attached.work_id)
                .unwrap()
                .participants_settled,
            2
        );
        let settled = ledger.load_work(&attached.work_id).unwrap();
        for p in &settled.participants {
            assert_eq!(p.state, "completed");
            assert_eq!(p.result_summary.as_deref(), Some("Earlier assistant reply"));
        }
        assert_eq!(attached_local_calls.load(Ordering::Acquire), 4);
        assert_eq!(attached_remote_calls.load(Ordering::Acquire), 2);

        terminal_mode.store(1, Ordering::Release);
        for (idx, p) in tracked_work.participants.iter_mut().enumerate() {
            p.dispatch_id = Some(format!("lane-terminal-{}", idx + 1));
        }
        ledger.save_work(&tracked_work).unwrap();
        assert_eq!(
            clean_relay
                .process_work(&tracked_work.work_id)
                .unwrap()
                .participants_settled,
            2
        );
        let settled = ledger.load_work(&tracked_work.work_id).unwrap();
        assert_eq!(settled.participants[0].state, "failed");
        assert_eq!(
            settled.participants[0].result_summary.as_deref(),
            Some("backend_http_429")
        );
        assert_eq!(settled.participants[1].state, "failed");
        assert_eq!(
            settled.participants[1].result_summary.as_deref(),
            Some("ChatGPT turn stopped")
        );
        for _ in 0..3 {
            clean_relay.process_work(&tracked_work.work_id).unwrap();
        }
        assert_eq!(clean_owners.chatgpt_cooldown_remaining_secs(), 0);
        assert_eq!(clean_owners.rate_limit_hits(), 0);

        tracked_work.state = "cancelling".to_owned();
        ledger.save_work(&tracked_work).unwrap();
        terminal_mode.store(2, Ordering::Release);
        clean_relay.process_work(&tracked_work.work_id).unwrap();
        let pending = ledger.load_work(&tracked_work.work_id).unwrap();
        assert_eq!(pending.state, "cancelling");
        assert!(pending.participants.iter().all(|p| p.state == "running"));
        terminal_mode.store(3, Ordering::Release);
        clean_relay.process_work(&tracked_work.work_id).unwrap();
        let cancelled = ledger.load_work(&tracked_work.work_id).unwrap();
        assert_eq!(cancelled.state, "cancelled");
        assert!(cancelled
            .participants
            .iter()
            .all(|p| p.state == "cancelled"));

        // Legacy bound initial launch had no retained pending_lead after
        // its acceptance. Import its original owned lane on cancellation,
        // wait for exact stop evidence and never mark an unknown wake settled.
        let mut legacy = tracked_work.clone();
        legacy.work_id = "work_legacy_cancel_0001".into();
        legacy.schema = ledger::WORK_SCHEMA.into();
        legacy.state = "cancelling".into();
        legacy.participants.clear();
        legacy.pending_deliveries.clear();
        legacy.wait_set = None;
        legacy.lead_round = None;
        legacy.budget = Default::default();
        legacy.lead.as_mut().unwrap().dispatch_id = Some("dispatch_legacy_lead".into());
        legacy.front.latest_chat_id = None;
        legacy.delivery_mode = "notify_only".into();
        legacy.last_seq = 0;
        legacy.consumed_seq = 0;
        ledger.save_work(&legacy).unwrap();
        terminal_mode.store(6, Ordering::Release);
        clean_relay.process_work(&legacy.work_id).unwrap();
        let mut active = ledger.load_work(&legacy.work_id).unwrap();
        assert_eq!(active.state, "cancelling");
        assert_eq!(active.schema, ledger::ROUND_SCHEMA);
        let round = active.lead_round.as_mut().unwrap();
        assert_eq!(round.lane_id, "dispatch_legacy_lead");
        assert!(round.unresolved());
        assert_eq!(legacy_stop_calls.load(Ordering::Acquire), 1);
        terminal_mode.store(7, Ordering::Release);
        round.next_probe_at_unix = 0;
        ledger.save_work(&active).unwrap();
        clean_relay.process_work(&legacy.work_id).unwrap();
        let settled = ledger.load_work(&legacy.work_id).unwrap();
        assert_eq!(settled.state, "cancelled");
        assert_eq!(
            settled.lead_round.as_ref().unwrap().disposition,
            Some(ledger::RoundDisposition::Stopped)
        );
        assert!(settled.lead_round.as_ref().unwrap().projected);
        assert_eq!(legacy_stop_calls.load(Ordering::Acquire), 1);

        legacy.work_id = "work_legacy_cancel_0002".into();
        legacy.budget.wakeups_used = 1;
        ledger.save_work(&legacy).unwrap();
        for _ in 0..2 {
            clean_relay.process_work(&legacy.work_id).unwrap();
        }
        let unknown = ledger.load_work(&legacy.work_id).unwrap();
        assert_eq!(unknown.state, "cancelling");
        assert!(unknown.lead_round.is_none());
        assert_eq!(legacy_stop_calls.load(Ordering::Acquire), 1);
        let events = ledger.read_events(&legacy.work_id, 0, 100).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "lead.reconciliation_required")
                .count(),
            1
        );
        assert!(!events.iter().any(|e| e.kind == "work.cancelled"));

        stop.store(true, Ordering::Release);
        let _ = srv.join();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn front_marker_scan_checks_project_caps_reads_and_aborts_on_429() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::thread;
        use std::time::Duration;
        let root = std::env::temp_dir().join(format!(
            "termux-orch-marker-test-{}-{}",
            std::process::id(),
            ledger::now_unix()
        ));
        fs::create_dir_all(&root).unwrap();
        let token_path = root.join("control.token");
        fs::write(
            &token_path,
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&token_path, fs::Permissions::from_mode(0o600)).unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = stop.clone();
        let read_calls = Arc::new(AtomicUsize::new(0));
        let read_calls_c = read_calls.clone();
        let return_429 = Arc::new(AtomicBool::new(false));
        let return_429_c = return_429.clone();
        let chat_timestamp = ledger::now_unix();

        let srv = thread::spawn(move || {
            let proj_chats: Vec<Value> = (0..15)
                .map(|i| json!({"id": format!("pchat-{i}"), "title": format!("P{i}"), "update_time_unix": chat_timestamp - if i == 1 {1} else {601}}))
                .collect();
            let top_chats: Vec<Value> = (0..15)
                .map(|i| json!({"id": format!("tchat-{i}"), "title": format!("T{i}"), "update_time_unix": chat_timestamp - if i == 0 {2} else {601}}))
                .collect();
            while !stop_c.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let req = read_mock_http_request(&mut stream).unwrap();
                        let first = req.lines().next().unwrap_or("");
                        let body = if first.starts_with("GET /control/status") {
                            json!({"state":"ok","pinned_send":true,"auth_state":"authenticated","account":{"account_id":"acc-m","id":"u1"}})
                        } else if first
                            .starts_with("GET /control/projects/proj-codex?metadata_only=true")
                        {
                            json!({"state":"ok","project_id":"proj-codex","name":"Codex"})
                        } else if first.starts_with("GET /control/projects/proj-codex") {
                            json!({"state":"ok","chats": proj_chats, "next_cursor": "more-p"})
                        } else if first.starts_with("GET /control/projects") {
                            json!({"state":"ok","projects":[{"id":"proj-codex","name":"Codex"}]})
                        } else if first.starts_with("GET /control/chats?") {
                            json!({"state":"ok","chats": top_chats, "next_cursor": "more-t"})
                        } else if first.starts_with("GET /control/chats/") {
                            read_calls_c.fetch_add(1, Ordering::AcqRel);
                            let path_part = first.split_whitespace().nth(1).unwrap_or("");
                            let cid = path_part
                                .trim_start_matches("/control/chats/")
                                .split('?')
                                .next()
                                .unwrap_or("");
                            if return_429_c.load(Ordering::Acquire) {
                                json!({"state":"error","error":"backend_http_429","retry_after":"60"})
                            } else if cid == "pchat-1" {
                                json!({"state":"ok","messages":[{"role":"user","text":"hello MARKER_IN_PROJECT"}]})
                            } else if cid == "tchat-0" {
                                json!({"state":"ok","messages":[{"role":"user","text":"hello MARKER_IN_TOP"}]})
                            } else {
                                json!({"state":"ok","messages":[{"role":"user","text":"other"}]})
                            }
                        } else {
                            json!({"state":"ok"})
                        };
                        let payload = body.to_string();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            payload.len(),
                            payload
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let ledger = ledger::Ledger::open(root.join("state")).unwrap();
        let owners = owners::OwnerClient::new(owners::OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(root.join("control.token")),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("true".to_owned()),
        });
        let mut handler = mcp::OrchMcpHandler::new(ledger, owners, root.join("receipts"));

        // 1. Marker inside bound project (pchat-1) is resolved and bounded to <= 2 reads.
        let (res_proj, err_proj) = handler.call_tool(
            "orch_work",
            &json!({
                "action": "create",
                "title": "Project front test",
                "goal": "Find project front",
                "tier": "direct",
                "project_scope": "humtr/codex",
                "project_name": "Codex",
                "front_marker": "MARKER_IN_PROJECT",
                "call_id": "m-1"
            }),
        );
        assert!(!err_proj, "{res_proj}");
        assert_eq!(res_proj["front_chat_id"], "pchat-1", "{res_proj}");
        assert!(
            read_calls.load(Ordering::Acquire) <= 2,
            "expected <= 2 reads, got {}",
            read_calls.load(Ordering::Acquire)
        );

        let (conflict, is_error) = handler.call_tool("orch_work", &json!({
            "action":"create", "call_id":"m-conflict", "title":"Conflict", "goal":"Reject misrouting",
            "project_scope":"humtr/codex", "project_name":"A different project"
        }));
        assert!(is_error, "{conflict}");
        assert_eq!(conflict["error"], "project_binding_failed");
        assert!(conflict["detail"]
            .as_str()
            .unwrap()
            .contains("different project_name"));
        assert!(conflict["work_id"].is_null());

        // 2. Marker in top-level chat (tchat-0) is STILL found even when bound project has 15 chats.
        read_calls.store(0, Ordering::Release);
        let (res_top, err_top) = handler.call_tool(
            "orch_work",
            &json!({
                "action": "create",
                "title": "Top-level front test",
                "goal": "Find top front",
                "tier": "direct",
                "project_scope": "humtr/codex",
                "front_marker": "MARKER_IN_TOP",
                "call_id": "m-2"
            }),
        );
        assert!(!err_top, "{res_top}");
        assert_eq!(res_top["front_chat_id"], "tchat-0", "{res_top}");
        assert!(
            read_calls.load(Ordering::Acquire) <= 2,
            "expected <= 2 reads, got {}",
            read_calls.load(Ordering::Acquire)
        );

        // 3. Missing marker across 30 chats probes at most 2 chats total (never 120).
        read_calls.store(0, Ordering::Release);
        let (res_miss, err_miss) = handler.call_tool(
            "orch_work",
            &json!({
                "action": "create",
                "title": "Missing marker test",
                "goal": "No marker anywhere",
                "tier": "direct",
                "project_scope": "humtr/codex",
                "front_marker": "MARKER_ABSENT",
                "call_id": "m-3"
            }),
        );
        assert!(!err_miss, "{res_miss}");
        assert!(res_miss["front_chat_id"].is_null(), "{res_miss}");
        assert_eq!(
            read_calls.load(Ordering::Acquire),
            2,
            "missing marker must cap probes at exactly 2"
        );

        // 4. HTTP 429 during marker probe aborts immediately on the 1st read (no cascading storm).
        read_calls.store(0, Ordering::Release);
        return_429.store(true, Ordering::Release);
        let (res_429, err_429) = handler.call_tool(
            "orch_work",
            &json!({
                "action": "create",
                "title": "429 abort test",
                "goal": "Stop on 429",
                "tier": "direct",
                "project_scope": "humtr/codex",
                "front_marker": "MARKER_429",
                "call_id": "m-4"
            }),
        );
        assert!(!err_429, "{res_429}");
        assert_eq!(
            read_calls.load(Ordering::Acquire),
            1,
            "429 during front_marker scan must abort immediately after 1 read"
        );
        assert!(
            res_429["warnings"].as_array().is_some_and(|w| w
                .iter()
                .any(|v| v.as_str().unwrap_or("").contains("backend_http_429"))),
            "warnings should surface backend_http_429: {res_429}"
        );

        stop.store(true, Ordering::Release);
        let _ = srv.join();
        let _ = fs::remove_dir_all(&root);
    }
}
