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
            let active = works.iter().filter(|(_, w)| !w.is_terminal()).count();
            let mut schemas = std::collections::BTreeMap::new();
            for (stored_schema, _) in &works {
                *schemas.entry(stored_schema.as_str()).or_insert(0usize) += 1;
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
    fn session_claim_admission_is_atomic_across_work_locks_and_preserves_history() {
        use crate::ledger::LeadBinding;
        use std::sync::Barrier;

        let root = tmp_dir("orch-session-admission");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some("true".to_owned()),
        });
        let mut handler = OrchMcpHandler::new(ledger.clone(), owners, root.join("receipts"));
        let ids: Vec<String> = (0..2)
            .map(|index| {
                let (created, error) = handler.call_tool(
                    "orch_work",
                    &json!({
                        "action":"create","call_id":format!("claim-{index}"),
                        "tier":"direct","title":"Session admission fixture",
                        "goal":"Exercise the atomic claim boundary",
                        "delivery_mode":"notify_only",
                    }),
                );
                assert!(!error, "{created}");
                created["work_id"].as_str().unwrap().to_owned()
            })
            .collect();
        let barrier = Barrier::new(2);
        let outcomes = std::thread::scope(|scope| {
            let handles: Vec<_> = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    let ledger = &ledger;
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let _lock = ledger.lock_work(id).unwrap();
                        let mut work = ledger.load_work(id).unwrap();
                        let lead = LeadBinding {
                            registration_title: None,
                            kind: "codex".to_owned(),
                            ref_id: "shared-thread".to_owned(),
                            profile: Some(format!("profile-{index}")),
                            codex_binding: None,
                            model: None,
                            model_provider: None,
                            reasoning_effort: None,
                            selection: None,
                            generation: 1,
                            history: vec![],
                            rollover_internal_turns: 0,
                            dispatch_id: None,
                            turn_id: None,
                        };
                        assert!(!ledger
                            .session_claimed(&work, "codex", "shared-thread", "L1", None)
                            .unwrap());
                        work.account_id = Some(format!("account-{index}"));
                        work.project_id = Some(format!("project-{index}"));
                        work.bind_lead(lead);
                        // Both callers saw no owner. Only the commit may win.
                        barrier.wait();
                        ledger.save_work(&work).map_err(|e| e.kind())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|r| **r == Err(std::io::ErrorKind::AlreadyExists))
                .count(),
            1
        );
        let winner = outcomes.iter().position(|r| r.is_ok()).unwrap();
        let loser = 1 - winner;
        assert!(ledger.load_work(&ids[loser]).unwrap().lead.is_none());
        {
            let _lock = ledger.lock_work(&ids[winner]).unwrap();
            let mut work = ledger.load_work(&ids[winner]).unwrap();
            let mut replacement = work.lead.clone().unwrap();
            replacement.generation = 2;
            replacement.ref_id = "new-thread".to_owned();
            work.bind_lead(replacement);
            work.state = "completed".to_owned();
            ledger.save_work(&work).unwrap();
        }
        {
            let _lock = ledger.lock_work(&ids[loser]).unwrap();
            let mut work = ledger.load_work(&ids[loser]).unwrap();
            assert!(ledger
                .session_claimed(&work, "codex", "shared-thread", "V1", None)
                .unwrap());
            assert!(ledger
                .session_claimed(&work, "codex", "new-thread", "V1", None)
                .unwrap());
            // Repeated Front routes are deliberately not managed owners.
            work.front.latest_chat_id = Some("front-chat".to_owned());
            ledger.save_work(&work).unwrap();
        }
        {
            let _lock = ledger.lock_work(&ids[winner]).unwrap();
            let mut work = ledger.load_work(&ids[winner]).unwrap();
            work.front.latest_chat_id = Some("front-chat".to_owned());
            ledger.save_work(&work).unwrap();
        }
        let work = ledger.load_work(&ids[loser]).unwrap();
        assert!(ledger
            .session_claimed(&work, "chatgpt", "front-chat", "W1", None)
            .unwrap());
        assert!(!ledger
            .session_claimed(&work, "chatgpt", "front-chat", "front", None)
            .unwrap());
        fs::remove_dir_all(root).unwrap();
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

    #[test]
    fn title_owner_supersedes_chatgpt_and_fences_only_the_standalone_reference() {
        assert!(crate::owners::title_authority_conflict(
            "model_authority_generation_mismatch"
        ));
        assert!(!crate::owners::title_authority_conflict("backend_http_503"));
        assert!(!crate::owners::title_authority_conflict(
            "identity_read_unavailable"
        ));
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Condvar,
        };
        use std::time::Duration;
        let root = tmp_dir("orch-title-owner");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let token = root.join("token");
        ledger::write_atomic_private(&token, b"fixture-token-title-owner-0123456789abcdef\n")
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        #[derive(Default)]
        struct Fixture {
            title_wire: FixtureTitleWire,
            defer: std::collections::HashSet<String>,
            deferred: std::collections::HashMap<String, Value>,
            conflict: bool,
            wrong_read_scope: bool,
            requests: Vec<(String, String)>,
            writes: Vec<(String, String)>,
        }
        let fixture = Arc::new(Mutex::new(Fixture::default()));
        let server_fixture = fixture.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let (entered_tx, entered_rx) = mpsc::channel();
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let server_release = release.clone();
        let server = std::thread::spawn(move || {
            let mut children = vec![];
            while !done.load(Ordering::Acquire) {
                let (mut conn, _) = match listener.accept() {
                    Ok(v) => v,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("{e}"),
                };
                let st = server_fixture.clone();
                let entered = entered_tx.clone();
                let release = server_release.clone();
                children.push(std::thread::spawn(move||{
                    conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    let request=read_mock_http_request(&mut conn).unwrap();let first=request.lines().next().unwrap();let path=first.split_whitespace().nth(1).unwrap();let body:Value=serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap_or(Value::Null);
                    let result=if path.starts_with("/control/status?") {
                        json!({"state":"ok","auth_state":"authenticated","pinned_send":true,"account":{"account_id":"title-account","id":"title-user"}})
                    } else if path=="/control/observe" {
                        json!({"state":"in_progress","chat_id":body["chat_id"],"generating":true,"ready_for_send":false})
                    } else if let Some(chat)=path.strip_prefix("/control/chats/").and_then(|p|p.strip_suffix("/rename")) {
                        assert!(request.contains("Content-Type: application/vnd.codex.title-v2\r\n"));
                        let admission=st.lock().unwrap().title_wire.admission(chat,&body);
                        match admission {
                            Err(reply)=>reply,
                            Ok(body)=>{
                                let name=body["title"].as_str().unwrap().to_owned();
                                if chat=="standalone-chat" || chat=="delayed-standalone" {
                                    assert!(body["expected_account_id"].is_null());assert!(body["expected_user_id"].is_null());
                                    if chat=="standalone-chat" {entered.send(()).unwrap();
                                    let (lock,wake)=&*release;let (guard,timeout)=wake.wait_timeout_while(lock.lock().unwrap(),Duration::from_secs(8),|ready| !*ready).unwrap();assert!(*guard&&!timeout.timed_out(),"unrelated claim held behind remote metadata effect");}
                                } else {
                                    assert_eq!(body["expected_account_id"],"title-account");assert_eq!(body["expected_user_id"],"title-user");assert_eq!(body["expected_project_id"],"title-project");assert_eq!(body["strict_project"],true);
                                }
                                let mut st=st.lock().unwrap();st.requests.push((chat.to_owned(),name.clone()));
                                if st.defer.remove(chat) {assert!(st.deferred.insert(chat.to_owned(),body).is_none());return;}
                                let result=if st.conflict {json!({"state":"error","error":"rename_project_mismatch"})} else {
                                    st.writes.push((chat.to_owned(),name.clone()));
                                    json!({"state":"ok","chat_id":chat,"title":name,"identity_verified":true,"title_verified":true,"account_id":"title-account","user_id":"title-user","gizmo_id":"title-project"})
                                };
                                let reply=st.title_wire.settle(chat,&body,result);
                                if name=="Explicit managed title" {return;} // actual write, lost reply
                                reply
                            }
                        }
                    } else if let Some(chat)=path.strip_prefix("/control/chats/").and_then(|p|p.split_once('?').map(|(chat,_)|chat)) {
                        assert!(first.contains("expected_account_id=title-account"));assert!(first.contains("expected_user_id=title-user"));
                        json!({"state":"ok","chat_id":chat,"identity_verified":true,"account_id":"title-account","user_id":"title-user","gizmo_id":if st.lock().unwrap().wrong_read_scope {"other-project"}else{"title-project"},"messages":[]})
                    } else {panic!("unexpected owner request {first}")};
                    let raw=result.to_string();write!(conn,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                }));
            }
            for child in children {
                child.join().unwrap();
            }
        });
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(token),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("true".to_owned()),
        });
        let mut handler =
            OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
        let ids:Vec<String>=(0..3).map(|index|{
            let (result,error)=handler.call_tool("orch_work",&json!({"action":"create","call_id":format!("title-work-{index}"),"tier":"direct","title":"Title owner","goal":"Verify metadata authority","project_id":"title-project","delivery_mode":"notify_only"}));assert!(!error,"{result}");result["work_id"].as_str().unwrap().to_owned()
        }).collect();
        let attach = |handler: &mut OrchMcpHandler, wid: &str, reference: &str, call: &str| {
            handler.call_tool("orch_dispatch",&json!({"action":"register_worker","call_id":call,"work_id":wid,"backend":"chatgpt","ref_id":reference}))
        };
        let (registered, error) = attach(&mut handler, &ids[0], "managed-chat", "managed-attach");
        assert!(!error, "{registered}");
        let pending = ledger
            .load_work(&ids[0])
            .unwrap()
            .pending_session_titles
            .clone();
        assert_eq!(pending.len(), 1);
        fixture.lock().unwrap().conflict = true;
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        relay.process_work(&ids[0]).unwrap();
        let blocked = ledger.load_work(&ids[0]).unwrap();
        assert_eq!(
            blocked.pending_session_titles[0].next_attempt_unix,
            u64::MAX
        );
        assert_eq!(
            blocked.pending_session_titles[0].last_error.as_deref(),
            Some("rename_project_mismatch")
        );
        fixture.lock().unwrap().conflict = false;
        relay.process_work(&ids[0]).unwrap();
        assert_eq!(fixture.lock().unwrap().requests.len(), 1);
        fixture.lock().unwrap().wrong_read_scope = true;
        let (denied,denied_error)=handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"wrong-project-title","backend":"chatgpt","ref_id":"managed-chat","title":"Wrong scope"}}));
        assert!(denied_error, "{denied}");
        assert_eq!(denied["detail"], "session_project_unconfirmed");
        assert_eq!(
            ledger.load_work(&ids[0]).unwrap().pending_session_titles[0].next_attempt_unix,
            u64::MAX
        );
        assert_eq!(fixture.lock().unwrap().requests.len(), 1);
        fixture.lock().unwrap().wrong_read_scope = false;
        let (manual,error)=handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"managed-explicit","backend":"chatgpt","ref_id":"managed-chat","title":"Explicit managed title"}}));
        assert!(error, "{manual}");
        assert_eq!(manual["error"], "rename_failed");
        let superseded = ledger.load_work(&ids[0]).unwrap();
        assert!(superseded.pending_session_titles.is_empty());
        // Stale cursor and sequence from a crash before supersession projection.
        {
            let _lock = ledger.lock_work(&ids[0]).unwrap();
            let mut stale = ledger.load_work(&ids[0]).unwrap();
            stale.pending_session_titles = pending;
            stale.last_seq = blocked.last_seq;
            ledger.save_work(&stale).unwrap();
        }
        relay.process_work(&ids[0]).unwrap();
        let w = ledger.load_work(&ids[0]).unwrap();
        assert!(w.pending_session_titles.is_empty());
        assert_eq!(
            fixture.lock().unwrap().writes,
            vec![(
                "managed-chat".to_owned(),
                "Explicit managed title".to_owned()
            )]
        );
        let events = ledger.read_events(&ids[0], 0, 100).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "session.title_superseded")
                .count(),
            1
        );
        assert!(!events.iter().any(|e| e.kind == "session.title_verified"));
        // The standalone owner has reached its actual remote rename. A
        // contender uses real register_worker admission, not a fake lock test.
        std::thread::scope(|scope| {
            let mut manual_handler =
                OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
            let task=scope.spawn(move||manual_handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"standalone-name","backend":"chatgpt","ref_id":"standalone-chat","title":"Standalone explicit"}})));
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let (rejected, error) =
                attach(&mut handler, &ids[1], "standalone-chat", "contending-claim");
            let (independent, independent_error) =
                attach(&mut handler, &ids[2], "other-chat", "unrelated-claim");
            let (lock, wake) = &*release;
            *lock.lock().unwrap() = true;
            wake.notify_all();
            let (result, rename_error) = task.join().unwrap();
            assert!(!rename_error, "{result}");
            assert!(error, "{rejected}");
            assert_eq!(rejected["error"], "session_binding_conflict", "{rejected}");
            assert_eq!(rejected["detail"], "session_metadata_busy");
            assert!(ledger.load_work(&ids[1]).unwrap().participants.is_empty());
            assert!(!independent_error, "unrelated claim blocked: {independent}");
        });
        let (after, error) = attach(&mut handler, &ids[1], "standalone-chat", "after-standalone");
        assert!(!error, "{after}");
        assert_eq!(
            ledger.load_work(&ids[1]).unwrap().participants[0].ref_id,
            "standalone-chat"
        );
        // Verified registration is immutable history, not a perpetual
        // desire that can overwrite a later successful explicit rename.
        relay.process_work(&ids[2]).unwrap();
        let history = ledger.load_work(&ids[2]).unwrap();
        assert!(history.pending_session_titles.is_empty());
        let verified = ledger
            .read_committed_event(&history, "title-verified:W1:other-chat")
            .unwrap()
            .unwrap();
        let (newer,error)=handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"after-verified-title","backend":"chatgpt","ref_id":"other-chat","title":"Later explicit title"}}));
        assert!(!error, "{newer}");
        let count = fixture.lock().unwrap().requests.len();
        relay.process_work(&ids[2]).unwrap();
        assert_eq!(fixture.lock().unwrap().requests.len(), count);
        let w = ledger.load_work(&ids[2]).unwrap();
        let still = ledger
            .read_committed_event(&w, &verified.event_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::to_value(still).unwrap(),
            serde_json::to_value(verified).unwrap()
        );
        assert!(ledger
            .read_committed_event(&w, "title-superseded:W1:other-chat")
            .unwrap()
            .is_none());
        // Contradictory terminal evidence cannot authorize another write.
        {
            let _lock = ledger.lock_work(&ids[0]).unwrap();
            let mut bad = ledger.load_work(&ids[0]).unwrap();
            let registration_id = "registered:W1:managed-chat";
            let reg = ledger
                .read_committed_event(&bad, registration_id)
                .unwrap()
                .unwrap();
            ledger
                .append_event_if_absent(
                    &mut bad,
                    "title-verified:W1:managed-chat",
                    "session.title_verified",
                    "W1",
                    "contradictory fixture",
                    json!({"registration_id":registration_id,"registration":reg.data}),
                )
                .unwrap();
            bad.pending_session_titles
                .push(ledger::PendingSessionTitle {
                    registration_id: registration_id.to_owned(),
                    next_attempt_unix: 0,
                    last_error: None,
                });
            ledger.save_work(&bad).unwrap();
        }
        relay.process_work(&ids[0]).unwrap();
        assert_eq!(
            ledger
                .load_work(&ids[0])
                .unwrap()
                .pending_session_titles
                .len(),
            1
        );
        let (conflicting,error)=handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"conflicting-title","backend":"chatgpt","ref_id":"managed-chat","title":"Must not write"}}));
        assert!(error, "{conflicting}");
        assert_eq!(conflicting["detail"], "session_title_disposition_conflict");
        assert_eq!(fixture.lock().unwrap().requests.len(), count);
        // Actual connection loss before the deferred owner effect. The local
        // flock has been released, but its exact pending invocation survives.
        let (new_work,error)=handler.call_tool("orch_work",&json!({"action":"create","call_id":"delayed-title-work","tier":"direct","title":"Delayed title","goal":"Fence deferred metadata","project_id":"title-project","delivery_mode":"notify_only"}));
        assert!(!error, "{new_work}");
        let delayed_work = new_work["work_id"].as_str().unwrap();
        let (registered, error) = attach(
            &mut handler,
            delayed_work,
            "delayed-managed",
            "delayed-managed-attach",
        );
        assert!(!error, "{registered}");
        fixture
            .lock()
            .unwrap()
            .defer
            .insert("delayed-managed".to_owned());
        relay.process_work(delayed_work).unwrap();
        assert!(ledger
            .metadata_receipt_exists("chatgpt", "delayed-managed")
            .unwrap());
        let requests = fixture.lock().unwrap().requests.len();
        let (blocked,error)=handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"delayed-manual-blocked","backend":"chatgpt","ref_id":"delayed-managed","title":"Later manual"}}));
        assert!(error, "{blocked}");
        assert!(
            blocked["detail"]
                .as_str()
                .unwrap()
                .contains("session_metadata_reconciliation_required"),
            "{blocked}"
        );
        assert_eq!(fixture.lock().unwrap().requests.len(), requests);
        assert_eq!(
            ledger
                .load_work(delayed_work)
                .unwrap()
                .pending_session_titles
                .len(),
            1
        );
        assert!(!ledger
            .read_events(delayed_work, 0, 100)
            .unwrap()
            .iter()
            .any(|e| e.kind == "session.title_superseded"));
        // A standalone effect is likewise retained after the caller exits.
        fixture
            .lock()
            .unwrap()
            .defer
            .insert("delayed-standalone".to_owned());
        let (pending,error)=handler.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"delayed-standalone","backend":"chatgpt","ref_id":"delayed-standalone","title":"Standalone delayed"}}));
        assert!(error, "{pending}");
        let reopened = Ledger::open(root.join("ledger")).unwrap();
        let mut restored =
            OrchMcpHandler::new(reopened.clone(), owners.clone(), root.join("receipts"));
        let (denied, error) = attach(
            &mut restored,
            delayed_work,
            "delayed-standalone",
            "attach-while-title-unknown",
        );
        assert!(error, "{denied}");
        assert_eq!(denied["error"], "session_binding_conflict");
        assert!(reopened
            .metadata_receipt_exists("chatgpt", "delayed-standalone")
            .unwrap());
        let (independent, error) = attach(
            &mut restored,
            delayed_work,
            "unrelated-after-loss",
            "attach-unrelated-after-loss",
        );
        assert!(!error, "{independent}");
        // Only an exact terminal observation permits competing effects.
        {
            let mut st = fixture.lock().unwrap();
            for chat in ["delayed-managed", "delayed-standalone"] {
                let original = st.deferred.remove(chat).unwrap();
                let name = original["title"].as_str().unwrap().to_owned();
                st.writes.push((chat.to_owned(), name.clone()));
                st.title_wire.settle(chat,&original,json!({"state":"ok","title":name,"identity_verified":true,"title_verified":true,"account_id":"title-account","user_id":"title-user","gizmo_id":"title-project"}));
            }
        }
        // Crash after exact terminal owner capture but before registration
        // projection, followed by loss of the owner's historical receipt.
        let captured = {
            let _work_lock = reopened.lock_work(delayed_work).unwrap();
            let lease = reopened
                .lock_session_metadata("chatgpt", "delayed-managed")
                .unwrap();
            let captured = owners.reconcile_metadata(&lease).unwrap().unwrap();
            assert_eq!(captured.terminal.as_ref().unwrap().outcome, Ok(()));
            assert_eq!(
                captured.registration.as_ref().unwrap().registration_id,
                "registered:W1:delayed-managed"
            );
            assert_eq!(lease.pending().unwrap().as_ref(), Some(&captured));
            assert!(
                reopened
                    .project_metadata_terminal(&lease, &captured, None)
                    .is_err(),
                "work-less observer consumed registered receipt"
            );
            let w = reopened.load_work(delayed_work).unwrap();
            assert!(reopened
                .read_committed_event(&w, "title-verified:W1:delayed-managed")
                .unwrap()
                .is_none());
            captured
        };
        fixture
            .lock()
            .unwrap()
            .title_wire
            .terminal
            .remove(&captured.attempt_id)
            .unwrap();
        let reopened = Ledger::open(root.join("ledger")).unwrap();
        let mut restored =
            OrchMcpHandler::new(reopened.clone(), owners.clone(), root.join("receipts"));
        let (reconciled,error)=restored.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"delayed-reconcile-only-terminal","backend":"chatgpt","ref_id":"delayed-managed","reconcile_only":true}}));
        assert!(!error, "{reconciled}");
        assert_eq!(reconciled["original_disposition"], "verified");
        let w = reopened.load_work(delayed_work).unwrap();
        assert!(
            reopened
                .read_committed_event(&w, "title-verified:W1:delayed-managed")
                .unwrap()
                .is_some(),
            "terminal reconciliation removed original receipt before registration projection"
        );
        assert!(!w
            .pending_session_titles
            .iter()
            .any(|p| p.registration_id == "registered:W1:delayed-managed"));
        // Exercise the second crash boundary: exact verified event is
        // committed but work.json cursor and local terminal receipt remain.
        // Recreate only that private pre-projection fixture state.
        {
            let _lock = reopened.lock_work(delayed_work).unwrap();
            let mut w = reopened.load_work_for_update(delayed_work).unwrap();
            let verified = reopened
                .read_committed_event(&w, "title-verified:W1:delayed-managed")
                .unwrap()
                .unwrap();
            w.pending_session_titles.push(ledger::PendingSessionTitle {
                registration_id: "registered:W1:delayed-managed".to_owned(),
                next_attempt_unix: u64::MAX,
                last_error: None,
            });
            w.last_seq = w.last_seq.min(verified.seq - 1);
            reopened.save_work(&w).unwrap();
            let lease = reopened
                .lock_session_metadata("chatgpt", "delayed-managed")
                .unwrap();
            let mut unsettled = captured.clone();
            let terminal = unsettled.terminal.take().unwrap();
            lease.begin(&unsettled).unwrap();
            assert_eq!(
                lease.record_terminal(&unsettled, terminal).unwrap(),
                captured
            );
        }
        // A later native UI edit is not permission to re-assert the name.
        fixture.lock().unwrap().writes.push((
            "delayed-managed".to_owned(),
            "External later title".to_owned(),
        ));
        let before = fixture
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(chat, _)| chat == "delayed-managed")
            .count();
        RelayEngine::new(reopened.clone(), owners.clone())
            .process_work(delayed_work)
            .unwrap();
        assert!(!reopened
            .metadata_receipt_exists("chatgpt", "delayed-managed")
            .unwrap());
        let w = reopened.load_work(delayed_work).unwrap();
        assert!(!w
            .pending_session_titles
            .iter()
            .any(|p| p.registration_id == "registered:W1:delayed-managed"));
        assert_eq!(
            reopened
                .read_events(delayed_work, 0, 100)
                .unwrap()
                .iter()
                .filter(|e| e.event_id == "title-verified:W1:delayed-managed")
                .count(),
            1
        );
        assert_eq!(
            fixture
                .lock()
                .unwrap()
                .requests
                .iter()
                .filter(|(chat, _)| chat == "delayed-managed")
                .count(),
            before
        );
        let (manual,error)=restored.call_tool("orch_call",&json!({"action":"rename_session","arguments":{"call_id":"delayed-manual-after-terminal","backend":"chatgpt","ref_id":"delayed-managed","title":"Later manual"}}));
        assert!(!error, "{manual}");
        assert!(!reopened
            .metadata_receipt_exists("chatgpt", "delayed-managed")
            .unwrap());
        let (attached, error) = attach(
            &mut restored,
            delayed_work,
            "delayed-standalone",
            "attach-after-title-terminal",
        );
        assert!(!error, "{attached}");
        assert!(!reopened
            .metadata_receipt_exists("chatgpt", "delayed-standalone")
            .unwrap());
        let st = fixture.lock().unwrap();
        let writes: Vec<_> = st
            .writes
            .iter()
            .filter(|(chat, _)| chat == "delayed-managed")
            .map(|(_, title)| title.as_str())
            .collect();
        assert_eq!(writes.len(), 3);
        assert_eq!(writes[1], "External later title");
        assert_eq!(writes[2], "Later manual");
        assert_eq!(
            st.requests
                .iter()
                .filter(|(chat, _)| chat == "delayed-managed")
                .count(),
            2
        );
        assert_eq!(
            st.requests
                .iter()
                .filter(|(chat, _)| chat == "delayed-standalone")
                .count(),
            1
        );
        drop(st);
        stop.store(true, Ordering::Release);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn session_binding_recovers_both_front_crash_orders_and_failed_creation_lineage() {
        use crate::ledger::{FrontHistoryEntry, LeadBinding, LeadRound, LeadRoundPurpose};
        let root = tmp_dir("orch-binding-crash");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some("true".to_owned()),
        });
        let mut handler = OrchMcpHandler::new(ledger.clone(), owners, root.join("receipts"));
        let ids: Vec<String> =
            (0..2)
                .map(|n| {
                    let (result, error) = handler.call_tool("orch_work", &json!({
                "action":"create","call_id":format!("binding-fixture-{n}"),
                "tier":"direct","title":"Binding crash fixture","goal":"Preserve claims",
                "delivery_mode":"notify_only"
            }));
                    assert!(!error, "{result}");
                    result["work_id"].as_str().unwrap().to_owned()
                })
                .collect();
        let (a, b) = (&ids[0], &ids[1]);
        let lead = |backend: &str, reference: &str| LeadBinding {
            registration_title: None,
            kind: backend.to_owned(),
            ref_id: reference.to_owned(),
            profile: Some("fixture".to_owned()),
            codex_binding: None,
            model: None,
            model_provider: None,
            reasoning_effort: None,
            selection: None,
            generation: 1,
            history: vec![],
            rollover_internal_turns: 0,
            dispatch_id: None,
            turn_id: None,
        };
        let reject_claim = |backend: &str, reference: &str| {
            let _lock = ledger.lock_work(b).unwrap();
            let mut work = ledger.load_work_for_update(b).unwrap();
            assert!(ledger
                .session_claimed(&work, backend, reference, "L1", None)
                .unwrap());
            work.bind_lead(lead(backend, reference));
            assert_eq!(
                ledger.save_work(&work).unwrap_err().kind(),
                std::io::ErrorKind::AlreadyExists
            );
        };
        // The installed event-first format can crash after the event fsync.
        {
            let _lock = ledger.lock_work(a).unwrap();
            let mut w = ledger.load_work_for_update(a).unwrap();
            w.front.projected_generation = None;
            ledger.save_work(&w).unwrap();
            ledger
                .append_event_if_absent(
                    &mut w,
                    "rebind:1:legacy-front",
                    "front.rebound",
                    "F1",
                    "Front rebound to F1 (legacy-front)",
                    json!({"generation":1,"chat_id":"legacy-front"}),
                )
                .unwrap();
            // Deliberately do not save the post-event snapshot.
        }
        reject_claim("chatgpt", "legacy-front");
        {
            let _lock = ledger.lock_work(a).unwrap();
            let mut w = ledger.load_work_for_update(a).unwrap();
            assert_eq!(w.front.latest_chat_id.as_deref(), Some("legacy-front"));
            assert_eq!(w.front.projected_generation, Some(1));
            w.front.latest_chat_id = Some("snapshot-front".to_owned());
            w.front.generation = 2;
            w.front.history.push(FrontHistoryEntry {
                generation: 2,
                chat_id: "snapshot-front".to_owned(),
                bound_at_unix: ledger::now_unix(),
            });
            ledger.save_work(&w).unwrap();
            // New snapshot-first boundary: claim durable, event not yet appended.
        }
        reject_claim("chatgpt", "snapshot-front");
        {
            let _lock = ledger.lock_work(a).unwrap();
            let mut w = ledger.load_work_for_update(a).unwrap();
            assert_eq!(w.front.projected_generation, Some(2));
            assert_eq!(
                ledger
                    .read_events(a, 0, 100)
                    .unwrap()
                    .iter()
                    .filter(|e| e.event_id == "rebind:2:snapshot-front")
                    .count(),
                1
            );
            w.front.latest_chat_id = Some("projected-front".to_owned());
            w.front.generation = 3;
            w.front.history.push(FrontHistoryEntry {
                generation: 3,
                chat_id: "projected-front".to_owned(),
                bound_at_unix: ledger::now_unix(),
            });
            ledger.save_work(&w).unwrap();
            ledger
                .append_event_if_absent(
                    &mut w,
                    "rebind:3:projected-front",
                    "front.rebound",
                    "F3",
                    "Front rebound to F3 (projected-front)",
                    json!({"generation":3,"chat_id":"projected-front"}),
                )
                .unwrap();
            // Crash after event append, before projection cursor save.
        }
        reject_claim("chatgpt", "projected-front");
        reject_claim("chatgpt", "legacy-front");
        {
            let _lock = ledger.lock_work(a).unwrap();
            let w = ledger.load_work_for_update(a).unwrap();
            assert_eq!(w.front.projected_generation, Some(3));
            assert_eq!(
                ledger
                    .read_events(a, 0, 100)
                    .unwrap()
                    .iter()
                    .filter(|e| e.event_id == "rebind:3:projected-front")
                    .count(),
                1
            );
            // An unreadable unrelated Work blocks new claims, but is not
            // reread or scanned for an ordinary unchanged-claim save.
            let bad = ledger.work_dir("work_unreadable_fixture").unwrap();
            crate::ledger::ensure_private_dir(&bad).unwrap();
            crate::ledger::write_atomic_private(&bad.join("work.json"), b"invalid").unwrap();
            let mut w = w;
            w.title = "Ordinary update".to_owned();
            ledger.save_work(&w).unwrap();
            w.front.latest_chat_id = Some("unadmitted-front".to_owned());
            assert!(ledger.save_work(&w).is_err());
            fs::remove_dir_all(bad).unwrap();
        }
        {
            let _lock = ledger.lock_work(a).unwrap();
            let mut w = ledger.load_work_for_update(a).unwrap();
            let mut failed = LeadRound::new(
                "original-failed-lane".to_owned(),
                &lead("codex", "failed-thread"),
                LeadRoundPurpose::Launch,
            );
            failed.turn_id = Some("original-turn".to_owned());
            failed.rejected("codex_selection_rejected_before_turn", None);
            failed.projected = true;
            w.schema = ledger::SCOPED_REVIEW_SCHEMA.to_owned();
            w.lead_round = Some(failed);
            ledger.save_work(&w).unwrap();
            let next = lead("codex", "");
            w.begin_lead_round(LeadRound::new(
                "new-lane".to_owned(),
                &next,
                LeadRoundPurpose::Launch,
            ))
            .unwrap();
            ledger.save_work(&w).unwrap();
        }
        reject_claim("codex", "failed-thread");
        {
            let _lock = ledger.lock_work(a).unwrap();
            let mut w = ledger.load_work_for_update(a).unwrap();
            assert!(w.session_claimed("codex", "failed-thread", "L1", None));
            let old = &w.lead_history[0];
            assert!(!old.bound);
            assert_eq!(old.profile.as_deref(), Some("fixture"));
            assert_eq!(old.dispatch_id.as_deref(), Some("original-failed-lane"));
            assert_eq!(old.turn_id.as_deref(), Some("original-turn"));
            assert!(old.started_at_unix.is_none());
            assert!(w.lead_view().is_none());
            let mut replacement = lead("codex", "replacement-thread");
            replacement.dispatch_id = Some("new-lane".to_owned());
            w.bind_lead(replacement);
            ledger.save_work(&w).unwrap();
            let persisted = ledger.load_work(a).unwrap();
            assert_eq!(persisted.lead_history.len(), 2);
            let view = persisted.lead_view().unwrap();
            assert_eq!(view["history"].as_array().unwrap().len(), 1);
            assert_eq!(view["history"][0]["ref_id"], "replacement-thread");
            let raw: Value = serde_json::from_slice(
                &fs::read(ledger.work_dir(a).unwrap().join("work.json")).unwrap(),
            )
            .unwrap();
            assert!(raw["lead"].get("history").is_none());
            assert_eq!(raw["lead_history"][0]["ref_id"], "failed-thread");
        }
        reject_claim("codex", "failed-thread");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn conflicting_retained_lead_effects_preserve_every_owner_and_fence_cancellation() {
        use crate::ledger::{
            DeliveryDispatch, LeadBinding, LeadRollover, LeadRound, LeadRoundPurpose,
            PendingDelivery, RoundDisposition,
        };
        let root = tmp_dir("orch-legacy-owner-conflicts");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some("/bin/true".to_owned()),
        });
        let mut handler =
            OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        let lead = LeadBinding {
            registration_title: None,
            kind: "codex".to_owned(),
            ref_id: "original-thread".to_owned(),
            profile: None,
            codex_binding: None,
            model: None,
            model_provider: None,
            reasoning_effort: None,
            selection: None,
            generation: 1,
            history: vec![],
            rollover_internal_turns: 0,
            dispatch_id: Some("original-creation".to_owned()),
            turn_id: Some("original-turn".to_owned()),
        };
        let delivery = |id: &str, reference: &str| PendingDelivery {
            delivery_id: id.to_owned(),
            target: "lead".to_owned(),
            kind: "wakeup".to_owned(),
            title: "legacy fixture".to_owned(),
            payload_text: "original payload".to_owned(),
            advance_seq_to: Some(1),
            notification_only_reason: None,
            dispatch: Some(DeliveryDispatch {
                backend: "codex".to_owned(),
                ref_id: reference.to_owned(),
                profile: None,
                codex_binding: None,
                lane_id: format!("lane-{id}"),
            }),
            receipts_tracked: true,
            notified: false,
            attempts: 1,
            next_attempt_unix: 0,
            last_error: None,
            created_at_unix: ledger::now_unix(),
        };
        for mode in [
            "launch-and-delivery",
            "bootstrap-and-delivery",
            "two-deliveries",
            "mismatch",
            "terminal-bootstrap",
            "cancel-unknown",
        ] {
            let (created,err)=handler.call_tool("orch_work",&json!({
                "action":"create","call_id":format!("create-{mode}"),"tier":"direct",
                "title":"legacy owner conflict","goal":"retain attempted effects","delivery_mode":"notify_only"}));
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let prior = {
                let _lock = ledger.lock_work(id).unwrap();
                let mut work = ledger.load_work(id).unwrap();
                work.tier = "orchestrated".to_owned();
                work.lead = Some(lead.clone());
                match mode {
                    "launch-and-delivery" => {
                        let mut pending = lead.clone();
                        pending.dispatch_id = Some("pending-launch".to_owned());
                        pending.generation = 2;
                        work.pending_lead = Some(pending);
                        work.pending_deliveries
                            .push(delivery("wake", "original-thread"));
                    }
                    "bootstrap-and-delivery" | "terminal-bootstrap" => {
                        let mut bootstrap = LeadRollover::new("codex", "legacy attempt");
                        bootstrap.dispatched = true;
                        bootstrap.chat_id = Some("replacement-thread".to_owned());
                        let mut next = lead.clone();
                        next.generation = 2;
                        next.ref_id = "replacement-thread".to_owned();
                        let mut round = LeadRound::new(
                            bootstrap.lane_id.clone(),
                            &next,
                            LeadRoundPurpose::Bootstrap,
                        );
                        round.accepted = true;
                        round.turn_id = Some("replacement-turn".to_owned());
                        round.disposition = Some(RoundDisposition::Completed);
                        work.lead_rollover = Some(bootstrap);
                        if mode == "terminal-bootstrap" {
                            // A terminal Work with no current round and an
                            // undisposed legacy bootstrap cannot early-return.
                            // A second mismatched pending launch makes it
                            // explicitly unreconcilable without owner evidence.
                            work.state = "completed".to_owned();
                            let mut pending = lead.clone();
                            pending.dispatch_id = None;
                            work.pending_lead = Some(pending);
                        } else {
                            // The canonical round is a newer writer record,
                            // not an admissible legacy v1 fixture.
                            work.schema = ledger::SCOPED_REVIEW_SCHEMA.to_owned();
                            work.lead_round = Some(round);
                            work.pending_deliveries
                                .push(delivery("wake", "original-thread"));
                        }
                    }
                    "two-deliveries" => {
                        work.pending_deliveries
                            .push(delivery("one", "original-thread"));
                        work.pending_deliveries
                            .push(delivery("two", "original-thread"));
                    }
                    "mismatch" => work
                        .pending_deliveries
                        .push(delivery("wrong", "unrelated-thread")),
                    "cancel-unknown" => (),
                    _ => unreachable!(),
                }
                crate::ledger::write_atomic_private(
                    &ledger.work_dir(id).unwrap().join("work.json"),
                    &serde_json::to_vec_pretty(&work).unwrap(),
                )
                .unwrap();
                work
            };
            if mode != "terminal-bootstrap" {
                let (cancelled, err) = handler.call_tool(
                    "orch_work",
                    &json!({
                    "action":"cancel","call_id":format!("cancel-{mode}"),"work_id":id}),
                );
                assert!(!err, "{cancelled}");
            }
            for _ in 0..3 {
                relay.process_work(id).unwrap();
            }
            let after = ledger.load_work(id).unwrap();
            assert_eq!(
                after.state,
                if mode == "terminal-bootstrap" {
                    "completed"
                } else {
                    "cancelling"
                }
            );
            assert_eq!(
                json!(after.pending_lead),
                json!(prior.pending_lead),
                "{mode}"
            );
            assert_eq!(
                json!(after.lead_rollover),
                json!(prior.lead_rollover),
                "{mode}"
            );
            assert_eq!(json!(after.lead_round), json!(prior.lead_round), "{mode}");
            assert_eq!(
                json!(after
                    .pending_deliveries
                    .iter()
                    .filter(|d| d.target == "lead")
                    .collect::<Vec<_>>()),
                json!(prior.pending_deliveries),
                "{mode}"
            );
            assert_eq!(after.consumed_seq, prior.consumed_seq);
            let events = ledger.read_events(id, 0, 100).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "lead.round_reconciliation_required")
                    .count(),
                1,
                "{mode}"
            );
            assert!(!events.iter().any(|e| e.kind == "work.cancelled"), "{mode}");
        }
        assert_eq!(owners.remote_chatgpt_calls(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_handoff_recovers_original_cutoff_across_later_events_and_terminal_states() {
        use crate::ledger::{
            LeadBinding, LeadRollover, LeadRound, LeadRoundPurpose, RoundDisposition,
        };
        let root = tmp_dir("orch-committed-handoff-crash");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some("/bin/true".to_owned()),
        });
        let mut handler =
            OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        let rollover = crate::rollover::Rollover::new(&ledger, &owners);
        for mode in [
            "running",
            "waiting_user",
            "cancelling",
            "completed",
            "legacy-replay-fenced",
            "conflict",
        ] {
            let (created,err)=handler.call_tool("orch_work",&json!({
                "action":"create","call_id":format!("handoff-crash-{mode}"),"tier":"direct",
                "title":"Handoff crash fixture","goal":"Recover original commit","delivery_mode":"notify_only"}));
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let old_ref = format!("old-thread-{mode}");
            let new_ref = format!("new-thread-{mode}");
            let (cutoff, later, lane) = {
                let _lock = ledger.lock_work(id).unwrap();
                let mut work = ledger.load_work(id).unwrap();
                let old = LeadBinding {
                    registration_title: None,
                    kind: "codex".to_owned(),
                    ref_id: old_ref.clone(),
                    profile: None,
                    codex_binding: None,
                    model: None,
                    model_provider: None,
                    reasoning_effort: None,
                    selection: None,
                    generation: 1,
                    history: vec![],
                    rollover_internal_turns: 0,
                    dispatch_id: None,
                    turn_id: None,
                };
                work.bind_lead(old.clone());
                let mut intent = LeadRollover::new("codex", "fixture handoff");
                intent.registration_title = Some("[L2] Handoff crash fixture".to_owned());
                intent.dispatched = true;
                intent.chat_id = Some(new_ref.clone());
                let lane = intent.lane_id.clone();
                let mut next = old;
                next.generation = 2;
                next.ref_id = new_ref.clone();
                let mut round = LeadRound::new(lane.clone(), &next, LeadRoundPurpose::Bootstrap);
                round.accepted = true;
                round.turn_id = Some("exact-turn".to_owned());
                round.disposition = Some(RoundDisposition::Completed);
                work.lead_rollover = Some(intent);
                work.lead_round = Some(round);
                work.budget.max_wall_secs = 0;
                work.created_at_unix = ledger::now_unix().saturating_sub(1);
                ledger.save_work(&work).unwrap();
                let event=ledger.append_event_if_absent(&mut work,&format!("rollover:{lane}"),
                    "lead.rolled_over","L2","committed handoff",json!({
                        "generation":2,"previous_ref_id":old_ref,
                        "ref_id":if mode=="conflict" {"different-thread"} else {new_ref.as_str()},
                        "reason":"fixture handoff"
                    })).unwrap().0;
                // Simulate a crash after fsync but before work.json saves
                // the new generation. A later writer appends another event.
                let mut later = ledger.load_work(id).unwrap();
                assert_eq!(later.lead.as_ref().unwrap().generation, 1);
                later.state = match mode {
                    "conflict" => "cancelling",
                    "legacy-replay-fenced" => "running",
                    _ => mode,
                }
                .to_owned();
                if mode == "legacy-replay-fenced" {
                    later.budget.max_wall_secs = 86400;
                }
                let subsequent = ledger
                    .append_event_if_absent(
                        &mut later,
                        "later-event",
                        "user.scope_updated",
                        "front",
                        "later event",
                        json!({}),
                    )
                    .unwrap()
                    .0;
                ledger.save_work(&later).unwrap();
                (event.seq, subsequent.seq, lane)
            };
            if matches!(mode, "running" | "waiting_user") {
                let _lock = ledger.lock_work(id).unwrap();
                let mut work = ledger.load_work(id).unwrap();
                assert!(rollover.recover_committed_handoff(&mut work).unwrap());
                assert_eq!(work.lead_replay.as_ref().unwrap().through_seq, cutoff);
                assert_eq!(work.consumed_seq, 0);
                assert!(work.last_seq >= later);
                assert!(!rollover.recover_committed_handoff(&mut work).unwrap());
            } else if mode == "conflict" {
                assert!(relay.process_work(id).is_err());
                let work = ledger.load_work(id).unwrap();
                assert_eq!(work.lead.as_ref().unwrap().generation, 1);
                assert_eq!(work.lead_rollover.as_ref().unwrap().lane_id, lane);
                assert_eq!(work.state, "cancelling");
                continue;
            } else {
                relay.process_work(id).unwrap();
                relay.process_work(id).unwrap();
            }
            let work = ledger.load_work(id).unwrap();
            assert_eq!(work.lead.as_ref().unwrap().generation, 2);
            assert_eq!(work.lead.as_ref().unwrap().ref_id, new_ref);
            assert!(work.lead.as_ref().unwrap().codex_binding.is_none());
            assert!(work.lead_rollover.is_none());
            assert_eq!(work.consumed_seq, 0);
            assert_eq!(
                work.state,
                match mode {
                    "cancelling" => "cancelled",
                    "legacy-replay-fenced" => "waiting_user",
                    _ => mode,
                }
            );
            let events = ledger.read_events(id, 0, 100).unwrap();
            if mode == "legacy-replay-fenced" {
                let replay = work.lead_replay.as_ref().unwrap();
                assert_eq!(replay.through_seq, cutoff);
                assert!(replay.dispatched_until.is_none());
                assert_eq!(work.lead_round.as_ref().unwrap().lane_id, lane);
                assert_eq!(
                    events
                        .iter()
                        .filter(|e| e.kind == "lead.route_unverified")
                        .count(),
                    1
                );
                assert_eq!(
                    events
                        .iter()
                        .find(|e| e.kind == "lead.route_unverified")
                        .unwrap()
                        .data["reason"],
                    "codex_original_route_unconfirmed"
                );
                // A legacy launch without a stored UUID is not evidence
                // of pre-effect rejection, even without an accepted bit.
                let mut unstarted = LeadRound::new(
                    "legacy-unstarted".to_owned(),
                    work.lead.as_ref().unwrap(),
                    LeadRoundPurpose::Launch,
                );
                unstarted.ref_id.clear();
                let mut contradictory = unstarted.clone();
                contradictory.accepted = true;
                assert_eq!(
                    owners
                        .observe_lead_round(&work, &mut contradictory, None)
                        .unwrap_err(),
                    "lead_round_thread_unconfirmed"
                );
                assert!(contradictory.unresolved());
                assert_eq!(
                    owners
                        .observe_lead_round(&work, &mut unstarted, None)
                        .unwrap_err(),
                    "lead_round_thread_unconfirmed"
                );
                assert!(unstarted.unresolved());
                assert!(unstarted.codex_binding.is_none());
            }
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_id == format!("rollover:{lane}"))
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .find(|e| e.event_id == "later-event")
                    .unwrap()
                    .seq,
                later
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_id == format!("registered:L2:{new_ref}"))
                    .count(),
                1
            );
            if matches!(mode, "cancelling" | "completed") {
                assert!(work.lead_replay.is_none());
                assert!(work.lead_round.as_ref().unwrap().projected);
            }
        }
        assert_eq!(owners.remote_chatgpt_calls(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn common_admission_budget_and_inbox_prefix_preserve_pending_intents() {
        use crate::ledger::{LeadBinding, LeadReplay, LeadRollover, PendingDelivery};
        use std::os::unix::fs::PermissionsExt;
        let root = tmp_dir("orch-budget-prefix");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let notification = root.join("notifications");
        let notifier = root.join("notify.sh");
        // The notifier fixture records actual invocations, not just a
        // reported notification flag.
        fs::write(
            &notifier,
            format!(
                "#!/bin/sh\nprintf '%s\n' \"$2\" >> '{}'\n",
                notification.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&notifier, fs::Permissions::from_mode(0o700)).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some(notifier.to_str().unwrap().to_owned()),
        });
        let mut handler =
            OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        let lead = LeadBinding {
            registration_title: None,
            kind: "codex".to_owned(),
            ref_id: "fixture-thread".to_owned(),
            profile: None,
            codex_binding: None,
            model: None,
            model_provider: None,
            reasoning_effort: None,
            selection: None,
            generation: 1,
            history: vec![],
            rollover_internal_turns: 0,
            dispatch_id: None,
            turn_id: None,
        };
        for mode in [
            "launch",
            "worker",
            "review",
            "deferred-wake",
            "bootstrap",
            "replay",
            "manual",
            "wake-gap",
            "replay-gap",
            "malformed",
            "oversized",
        ] {
            let (created,err)=handler.call_tool("orch_work",&json!({
                "action":"create","call_id":format!("budget-{mode}"),"tier":"direct",
                "title":"Budget and prefix fixture","goal":"preserve current authority","delivery_mode":"notify_only"}));
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let prior = {
                let _lock = ledger.lock_work(id).unwrap();
                let mut w = ledger.load_work(id).unwrap();
                if matches!(
                    mode,
                    "launch" | "worker" | "review" | "deferred-wake" | "bootstrap" | "replay"
                ) {
                    w.created_at_unix = ledger::now_unix().saturating_sub(100);
                    w.budget.max_wall_secs = 60;
                }
                if !matches!(mode, "launch" | "worker" | "review") {
                    w.tier = "orchestrated".to_owned();
                    let mut own = lead.clone();
                    own.ref_id = format!("fixture-thread-{mode}");
                    w.lead = Some(own);
                }
                if mode == "review" {
                    w.verification_policy = ledger::VerificationPolicy::IndependentReview;
                    w.review_cwd = Some(root.clone());
                }
                if mode == "deferred-wake" {
                    w.budget.wakeups_used = 1;
                    w.pending_deliveries.push(PendingDelivery {
                        delivery_id: "wakeup:fixture:1".to_owned(),
                        target: "lead".to_owned(),
                        kind: "wakeup".to_owned(),
                        title: "deferred".to_owned(),
                        payload_text: "original".to_owned(),
                        advance_seq_to: Some(1),
                        notification_only_reason: None,
                        dispatch: None,
                        receipts_tracked: true,
                        notified: false,
                        attempts: 0,
                        next_attempt_unix: 0,
                        last_error: None,
                        created_at_unix: ledger::now_unix(),
                    });
                }
                if mode == "bootstrap" {
                    w.lead_rollover = Some(LeadRollover::new("codex", "authorized intent"));
                }
                if mode == "manual" {
                    w.budget.wakeups_used = w.budget.max_wakeups;
                }
                if mode.ends_with("gap") || mode == "malformed" {
                    ledger
                        .append_event_if_absent(
                            &mut w,
                            "fixture:second",
                            "user.message",
                            "front",
                            "second",
                            json!({}),
                        )
                        .unwrap();
                    ledger
                        .append_event_if_absent(
                            &mut w,
                            "fixture:third",
                            "user.message",
                            "front",
                            "third",
                            json!({}),
                        )
                        .unwrap();
                }
                if mode == "oversized" {
                    ledger
                        .append_event_if_absent(
                            &mut w,
                            "fixture:large",
                            "user.message",
                            "front",
                            "large",
                            json!({"value":"x".repeat(40000)}),
                        )
                        .unwrap();
                    // Acknowledge only the valid first event; replay's first
                    // required event is too large for a single payload.
                    w.consumed_seq = 1;
                }
                if matches!(mode, "replay" | "replay-gap" | "malformed" | "oversized") {
                    w.lead_replay = Some(LeadReplay {
                        through_seq: w.last_seq,
                        dispatched_until: None,
                    });
                }
                ledger.save_work(&w).unwrap();
                w
            };
            if mode == "wake-gap" {
                let (wait,err)=handler.call_tool("orch_dispatch",&json!({
                    "action":"wait_set","call_id":"gap-wake","work_id":id,"deadline_secs":60,"on_user_event":true,"wake_target":"lead"}));
                assert!(!err, "{wait}");
            }
            let events_path = ledger.work_dir(id).unwrap().join("events.jsonl");
            let mut corrupt = None;
            if mode.ends_with("gap") || mode == "malformed" {
                let rows = fs::read_to_string(&events_path).unwrap();
                let mut rows = rows.lines().map(ToOwned::to_owned).collect::<Vec<_>>();
                assert_eq!(rows.len(), 3);
                if mode == "malformed" {
                    rows[1] = "{broken-event".to_owned();
                } else {
                    rows.remove(1);
                }
                let bytes = format!("{}\n", rows.join("\n")).into_bytes();
                fs::write(&events_path, &bytes).unwrap();
                corrupt = Some(bytes);
            }
            match mode {
                "launch" => {
                    let (r,_)=handler.call_tool("orch_work",&json!({
                        "action":"promote","call_id":"expired-promote","work_id":id,
                        "lead_kind":"chatgpt","lead_model":"gpt-6-2-thinking","lead_reasoning_effort":"max"}));
                    assert_eq!(r["error"], "budget_exhausted", "{r}");
                }
                "worker" => {
                    let (r, _) = handler.call_tool(
                        "orch_dispatch",
                        &json!({
                        "action":"register_worker","call_id":"expired-worker","work_id":id,
                        "backend":"shell","command":"exit 99","cwd":root}),
                    );
                    assert_eq!(r["error"], "budget_exhausted", "{r}");
                }
                "manual" => {
                    let (r,_)=handler.call_tool("orch_call",&json!({
                        "action":"lead_rollover","arguments":{"call_id":"expired-rollover","work_id":id}}));
                    assert_eq!(r["error"], "lead_rollover_failed", "{r}");
                    assert_eq!(r["detail"], "budget_exhausted");
                }
                _ => (),
            }
            for _ in 0..3 {
                let outcome = relay.process_work(id);
                if mode == "malformed" {
                    assert!(
                        outcome.is_err(),
                        "corrupt log must not claim notification Inbox projection"
                    );
                } else {
                    outcome.unwrap();
                }
            }
            let after = ledger.load_work(id).unwrap();
            assert_eq!(after.state, "waiting_user", "{mode}");
            assert!(after.lead_round.is_none(), "{mode}");
            assert!(after.participants.is_empty(), "{mode}");
            assert_eq!(after.consumed_seq, prior.consumed_seq, "{mode}");
            assert_eq!(
                json!(after.lead_rollover),
                json!(prior.lead_rollover),
                "{mode}"
            );
            assert_eq!(json!(after.lead_replay), json!(prior.lead_replay), "{mode}");
            assert_eq!(
                after.budget.wakeups_used, prior.budget.wakeups_used,
                "{mode}"
            );
            if mode == "deferred-wake" {
                assert!(after
                    .pending_deliveries
                    .iter()
                    .any(|d| d.delivery_id == "wakeup:fixture:1" && d.dispatch.is_none()));
            }
            if mode == "malformed" {
                assert_eq!(fs::read(&events_path).unwrap(), corrupt.unwrap());
                assert!(after
                    .pending_deliveries
                    .iter()
                    .any(|d| d.delivery_id.starts_with("inbox-prefix:") && d.notified));
            } else {
                let expected = if mode.ends_with("gap") || mode == "oversized" {
                    "inbox.prefix_unconfirmed"
                } else {
                    "budget.exhausted"
                };
                assert_eq!(
                    ledger
                        .read_events(id, 0, 100)
                        .unwrap()
                        .iter()
                        .filter(|e| e.kind == expected)
                        .count(),
                    1,
                    "{mode}"
                );
            }
            let rows = fs::read_to_string(&notification).unwrap();
            assert_eq!(rows.lines().filter(|row| *row == id).count(), 1, "{mode}");
        }
        assert_eq!(owners.remote_chatgpt_calls(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_participant_verdict_projects_once_before_any_later_decision() {
        let root = tmp_dir("orch-participant-commit");
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(repo.join("source.txt"), "original").unwrap();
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
            assert!(std::process::Command::new("git")
                .current_dir(&repo)
                .args(args)
                .output()
                .unwrap()
                .status
                .success());
        }
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".into(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some("/bin/true".into()),
        });
        let mut handler =
            OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        for mode in [
            "running",
            "waiting_user",
            "cancelling",
            "completed",
            "mcp-scope",
            "conflict",
            "legacy",
        ] {
            fs::write(repo.join("source.txt"), "original").unwrap();
            let (created,err)=handler.call_tool("orch_work",&json!({
                "action":"create","call_id":format!("commit-{mode}"),"title":"Outcome fixture",
                "goal":"Preserve committed review","tier":"direct","verification_policy":"independent_review",
                "delivery_mode":"notify_only"}));
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let reference = format!("fixture-review-{mode}");
            let settlement_id = format!("settle:V1:{reference}");
            let expected = {
                let _lock = ledger.lock_work(id).unwrap();
                let mut work = ledger.load_work(id).unwrap();
                work.schema = ledger::SCOPED_REVIEW_SCHEMA.to_owned();
                let scope = ledger::ReviewScope {
                    workspace: repo.clone(),
                    participants: vec![],
                };
                let subject = ledger.scoped_review_subject(&work, &scope);
                let p:ledger::Participant=serde_json::from_value(json!({
                    "participant_id":"V1","index":1,"role":"verifier","backend":"chatgpt",
                    "ref_id":reference,"dispatch_id":"original-lane","profile":null,
                    "slug":"review","task_summary":"Check source","state":"running",
                    "created_at_unix":1,"updated_at_unix":1,
                    "verification":{"scope":scope,"subject":subject,"challenge":"original-challenge",
                        "verdict":null,"evidence":[]}})).unwrap();
                work.participants.push(p);
                ledger.save_work(&work).unwrap();
                let mut interrupted = work.clone();
                let answer = json!({"challenge":"original-challenge","verdict":"pass",
                    "evidence_refs":["source.txt:1"],"blocking_issues":[]})
                .to_string();
                if mode == "legacy" {
                    // An old sparse verdict cannot reconstruct the subject.
                    ledger
                        .append_event_if_absent(
                            &mut interrupted,
                            &settlement_id,
                            "verifier.passed",
                            "V1",
                            "legacy fixture",
                            json!({"participant_id":"V1","role":"verifier","state":"completed",
                            "ref_id":reference}),
                        )
                        .unwrap();
                    ledger.save_work(&interrupted).unwrap();
                    None
                } else {
                    // Use the real adjudicator/commit path. Restore the
                    // pre-projection Work only in this owned crash fixture.
                    crate::relay::settle_participant(
                        &ledger,
                        &mut work,
                        0,
                        "completed",
                        &answer,
                        None,
                    )
                    .unwrap();
                    let expected = work.participants[0].clone();
                    let receipt = ledger
                        .read_committed_event(&work, &settlement_id)
                        .unwrap()
                        .unwrap();
                    if mode == "conflict" {
                        // A second claim for the same participant is not a
                        // new attempt and cannot be resolved by guessing.
                        let mut data = receipt.data.clone();
                        data["ref_id"] = json!("other-ref");
                        ledger
                            .append_event_if_absent(
                                &mut work,
                                "settle:V1:other-ref",
                                "verifier.passed",
                                "V1",
                                "conflicting claim",
                                data,
                            )
                            .unwrap();
                    }
                    ledger
                        .append_event_if_absent(
                            &mut work,
                            "later:fixture",
                            "test.evidence",
                            "test",
                            "Later event",
                            json!({}),
                        )
                        .unwrap();
                    // Even if another old writer advanced the cursor, the
                    // original settlement must be projected by identity.
                    interrupted.last_seq = work.last_seq;
                    interrupted.state = if mode == "mcp-scope" || mode == "conflict" {
                        "running"
                    } else {
                        mode
                    }
                    .into();
                    ledger.save_work(&interrupted).unwrap();
                    Some(expected)
                }
            };
            fs::write(repo.join("source.txt"), "changed after commit").unwrap();
            let before = ledger.load_work(id).unwrap();
            let events_before = ledger.read_events(id, 0, 100).unwrap();
            if matches!(mode, "conflict" | "legacy") {
                assert!(relay.process_work(id).is_err(), "{mode}");
                assert_eq!(
                    serde_json::to_value(ledger.load_work(id).unwrap()).unwrap(),
                    serde_json::to_value(before).unwrap()
                );
                assert_eq!(
                    ledger.read_events(id, 0, 100).unwrap().len(),
                    events_before.len()
                );
                continue;
            }
            if mode == "mcp-scope" {
                let (reply,err)=handler.call_tool("orch_work",&json!({
                    "action":"update_scope","call_id":"after-crash-scope","work_id":id,"goal":"new goal"}));
                assert!(!err, "{reply}");
            } else {
                relay.process_work(id).unwrap();
            }
            let after = ledger.load_work(id).unwrap();
            let original = expected.unwrap();
            assert_eq!(
                serde_json::to_value(&after.participants[0]).unwrap(),
                serde_json::to_value(&original).unwrap(),
                "{mode}"
            );
            let v = after.participants[0].verification.as_ref().unwrap();
            assert_eq!(v.verdict, Some(ledger::Verdict::Pass));
            assert_ne!(ledger.review_subject(&after, v), v.subject);
            assert!(!after.verification_passed_with_shell_pending(false));
            assert_eq!(
                after.state,
                if mode == "cancelling" {
                    "cancelled"
                } else if mode == "mcp-scope" {
                    "running"
                } else {
                    mode
                }
            );
            relay.process_work(id).unwrap();
            let events = ledger.read_events(id, 0, 100).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_id == settlement_id)
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "verifier.settled")
                    .count(),
                1
            );
        }
        assert_eq!(owners.remote_chatgpt_calls(), 0);
        fs::remove_dir_all(root).unwrap();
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

        record["schema"] = json!("termux-orch-work-v3");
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
    fn deployed_round_schema_import_preserves_exact_round_and_stored_inventory() {
        use crate::ledger::{LeadRoundPurpose, ROUND_SCHEMA, SCOPED_REVIEW_SCHEMA};
        let root = tmp_dir("orch-deployed-round-import");
        let ledger = Ledger::open(root.clone()).unwrap();
        let id = "work-round-fixture";
        let dir = ledger.work_dir(id).unwrap();
        crate::ledger::ensure_private_dir(&dir).unwrap();
        let path = dir.join("work.json");
        let original = json!({
            "schema":ROUND_SCHEMA,"work_id":id,"title":"Deployed round fixture",
            "tier":"orchestrated","goal":"Preserve original execution",
            "state":"running","account_id":"legacy-account","project_id":"legacy-project",
            "delivery_mode":"notify_only","front":{"generation":1,"history":[]},
            "lead":{"kind":"chatgpt","ref_id":"retained-lead","profile":null,
                "model":"gpt-6-2-thinking","reasoning_effort":"max","generation":3,
                "history":[{"generation":1,"kind":"chatgpt","ref_id":"old-lead","started_at_unix":1}],
                "rollover_internal_turns":0},
            "lead_round":{"lane_id":"original-accepted-wake","generation":3,
                "backend":"chatgpt","ref_id":"retained-lead","profile":null,"turn_id":null,
                "purpose":{"kind":"wake","delivery_id":"original-delivery"},
                "accepted":true,"disposition":null,"error":null,"projected":false,
                "next_probe_at_unix":5,"next_remote_observe_unix":8,"unconfirmed_reads":1},
            "wait_set":{"wait_id":"round:prior-lane","wake_target":"lead","all_of":[],
                "any_of":[],"on_user_event":false,"deadline_unix":null,"armed":false,
                "created_at_unix":2,"settled_round":"prior-lane"},
            "budget":crate::ledger::WorkBudget::default(),
            "consumed_seq":16,"last_seq":17,"created_at_unix":0,"updated_at_unix":0
        });
        let bytes = serde_json::to_vec(&original).unwrap();
        crate::ledger::write_atomic_private(&path, &bytes).unwrap();
        let read = Ledger::inspect_works(root.clone()).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].0, ROUND_SCHEMA);
        let work = &read[0].1;
        assert_eq!(work.schema, SCOPED_REVIEW_SCHEMA);
        assert_eq!(
            work.account_user_id, None,
            "import must not grant a user pin"
        );
        assert_eq!(work.lead_history.len(), 2);
        assert_eq!(work.lead_history[0].ref_id, "old-lead");
        let round = work.lead_round.as_ref().unwrap();
        assert_eq!(round.lane_id, "original-accepted-wake");
        assert_eq!(
            round.purpose,
            LeadRoundPurpose::Wake {
                delivery_id: "original-delivery".to_owned()
            }
        );
        assert!(round.accepted && round.unresolved() && !round.projected);
        assert!(!work.lead_effect_available());
        assert_eq!(work.consumed_seq, 16);
        assert_eq!(work.last_seq, 17);
        assert_eq!(
            work.wait_set.as_ref().unwrap().settled_round.as_deref(),
            Some("prior-lane")
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            bytes,
            "status must not persist import"
        );
        {
            let _lock = ledger.lock_work(id).unwrap();
            ledger.save_work(&ledger.load_work(id).unwrap()).unwrap();
        }
        let migrated: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(migrated["schema"], SCOPED_REVIEW_SCHEMA);
        for field in [
            "lead_round",
            "consumed_seq",
            "last_seq",
            "account_id",
            "project_id",
        ] {
            assert_eq!(migrated[field], original[field], "{field}");
        }
        assert!(migrated.get("account_user_id").is_none());
        // An old v1 reader must never be represented as supporting a
        // canonical round; the round-only writer also cannot own v2 scope.
        let mut invalid = original.clone();
        invalid["schema"] = json!(crate::ledger::WORK_SCHEMA);
        crate::ledger::write_atomic_private(&path, &serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(Ledger::inspect_works(root.clone()).is_err());
        invalid["schema"] = json!(ROUND_SCHEMA);
        invalid["account_user_id"] = json!("unadmitted-user");
        crate::ledger::write_atomic_private(&path, &serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(Ledger::inspect_works(root.clone()).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deployed_rejected_round_event_survives_interrupted_projection_and_import() {
        use crate::ledger::{PendingDelivery, ROUND_SCHEMA, SCOPED_REVIEW_SCHEMA};
        use std::os::unix::fs::PermissionsExt;
        let root = tmp_dir("orch-deployed-rejected-projection");
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let notifications = root.join("notifications");
        fs::write(&notifications, "").unwrap();
        let notifier = root.join("notify.sh");
        fs::write(
            &notifier,
            format!(
                "#!/bin/sh\nprintf '%s\n' \"$2\" >> '{}'\n",
                notifications.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&notifier, fs::Permissions::from_mode(0o700)).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("unused.sock")),
            notify_cmd: Some(notifier.to_str().unwrap().to_owned()),
        });
        let mut handler =
            OrchMcpHandler::new(ledger.clone(), owners.clone(), root.join("receipts"));
        let relay = RelayEngine::new(ledger.clone(), owners.clone());
        let due = ledger::now_unix() + 600;
        for (mode, compatible) in [
            ("legacy", true),
            ("legacy-notice-pending", true),
            ("legacy-notice-event-only", true),
            ("legacy-notice-notified", true),
            ("legacy-notice-delivered", true),
            ("legacy-notice-receipt-with-pending", true),
            ("legacy-notice-earlier-reason", true),
            ("legacy-notice-invalid-event", false),
            ("legacy-notice-invalid-receipt", false),
            ("legacy-notice-conflicting-pending", false),
            ("already-imported", true),
            ("current", true),
            ("new-event", true),
            ("wrong-deadline", false),
            ("null-deadline", false),
            ("wrong-owner", false),
            ("wrong-kind", false),
            ("wrong-actor", false),
            ("extra-field", false),
        ] {
            let (created, err) = handler.call_tool(
                "orch_work",
                &json!({
                    "action":"create","call_id":format!("create-{mode}"),
                    "tier":"direct","title":"Rejected launch projection",
                    "goal":"Recover the exact terminal receipt","delivery_mode":"notify_only"
                }),
            );
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let dir = ledger.work_dir(id).unwrap();
            let snapshot = dir.join("work.json");
            let events_path = dir.join("events.jsonl");
            let event_id = format!("lead-round:lane-{mode}");
            let lane = format!("lane-{mode}");
            let notice_id = format!("lead-reconcile:{lane}");
            let legacy_notice = mode.starts_with("legacy-notice-");
            let reason = if mode == "legacy-notice-earlier-reason" {
                "historical original lane unconfirmed"
            } else {
                "Lead launch did not establish a usable binding"
            };
            let (prefix, original_seq, original_consumed, original_budget) = {
                let _lock = ledger.lock_work(id).unwrap();
                let work = ledger.load_work(id).unwrap();
                let mut raw = serde_json::to_value(&work).unwrap();
                raw["schema"] = json!(ROUND_SCHEMA);
                raw["tier"] = json!("orchestrated");
                raw["state"] = json!("running");
                raw["lead_round"] = json!({
                    "lane_id":lane,"generation":1,"backend":"chatgpt",
                    "ref_id":"","profile":null,"turn_id":null,"purpose":{"kind":"launch"},
                    "accepted":false,"disposition":"rejected_before_dispatch",
                    "error":"local_rate_limit","retry_not_before_unix":due,
                    "projected":false,"next_probe_at_unix":0,
                    "next_remote_observe_unix":0,"unconfirmed_reads":0
                });
                crate::ledger::write_atomic_private(&snapshot, &serde_json::to_vec(&raw).unwrap())
                    .unwrap();
                let mut imported = ledger.load_work(id).unwrap();
                assert_eq!(imported.schema, SCOPED_REVIEW_SCHEMA);
                assert_eq!(
                    imported.lead_round.as_ref().unwrap().retry_not_before_unix,
                    Some(due)
                );
                // C48 fsyncs this exact event representation separately
                // from projected=true and the updated last_seq snapshot.
                let mut data = json!({"lane_id":lane,"generation":1,"backend":"chatgpt",
                    "ref_id":"","turn_id":null,"purpose":{"kind":"launch"},
                    "disposition":"rejected_before_dispatch","error":"local_rate_limit"});
                match mode {
                    "current" => data["retry_not_before_unix"] = json!(due),
                    "wrong-deadline" => data["retry_not_before_unix"] = json!(due + 1),
                    "null-deadline" => data["retry_not_before_unix"] = Value::Null,
                    "wrong-owner" => data["ref_id"] = json!("other-chat"),
                    "extra-field" => data["unrelated"] = json!(true),
                    _ => (),
                }
                let seq = imported.last_seq;
                let consumed = imported.consumed_seq;
                let budget = imported.budget.wakeups_used;
                if mode != "new-event" {
                    let (event, appended) = ledger
                        .append_event_if_absent(
                            &mut imported,
                            &event_id,
                            if mode == "wrong-kind" {
                                "lead.round_settled"
                            } else {
                                "lead.dispatch_failed"
                            },
                            if mode == "wrong-actor" {
                                "other"
                            } else {
                                "runtime"
                            },
                            "L1 original round settled: RejectedBeforeDispatch",
                            data,
                        )
                        .unwrap();
                    assert!(appended && event.seq == seq + 1);
                }
                if legacy_notice {
                    let notice_data = if mode == "legacy-notice-invalid-event" {
                        json!({"lane_id":"different-lane","reason":reason})
                    } else {
                        json!({"lane_id":lane,"reason":reason})
                    };
                    ledger
                        .append_event_if_absent(
                            &mut imported,
                            &notice_id,
                            "lead.reconciliation_required",
                            "runtime",
                            &format!("Original Lead round requires reconciliation: {reason}"),
                            notice_data,
                        )
                        .unwrap();
                    if !matches!(
                        mode,
                        "legacy-notice-event-only" | "legacy-notice-invalid-event"
                    ) {
                        imported.state = "waiting_user".to_owned();
                        if mode != "legacy-notice-delivered"
                            && mode != "legacy-notice-invalid-receipt"
                        {
                            imported.pending_deliveries.push(PendingDelivery {
                                delivery_id: notice_id.clone(),
                                target: if mode == "legacy-notice-conflicting-pending" {
                                    "lead"
                                } else {
                                    "front"
                                }
                                .to_owned(),
                                kind: "waiting_user".to_owned(),
                                title: format!("{} - Lead reconciliation", imported.title),
                                payload_text: format!(
                                    "Original Lead round {lane}: {reason}. Retained; no replay."
                                ),
                                advance_seq_to: None,
                                notification_only_reason: None,
                                dispatch: None,
                                receipts_tracked: true,
                                notified: mode == "legacy-notice-notified",
                                attempts: 0,
                                next_attempt_unix: 0,
                                last_error: None,
                                created_at_unix: ledger::now_unix(),
                            });
                        }
                        // Actual C48 persisted notice before setting projected.
                        let mut stored = serde_json::to_value(&imported).unwrap();
                        stored["schema"] = json!(ROUND_SCHEMA);
                        crate::ledger::write_atomic_private(
                            &snapshot,
                            &serde_json::to_vec(&stored).unwrap(),
                        )
                        .unwrap();
                        if matches!(
                            mode,
                            "legacy-notice-delivered"
                                | "legacy-notice-receipt-with-pending"
                                | "legacy-notice-invalid-receipt"
                        ) {
                            ledger.append_event_if_absent(&mut imported,&format!("delivered:{notice_id}"),
                                "delivery.front_sent","runtime","waiting_user delivered (front)",
                                json!({"delivery_id":notice_id,"target":if mode=="legacy-notice-invalid-receipt" {"lead"} else {"front"},"kind":"waiting_user"})).unwrap();
                            // Crash before stale pending row removal/snapshot save.
                        }
                    }
                }
                // Simulate an unrelated snapshot save/import before
                // recovery, not only the first round-v1 decoder read.
                if mode == "already-imported" {
                    let mut retained = ledger.load_work_for_update(id).unwrap();
                    retained.title = "Imported before projection".to_owned();
                    ledger.save_work(&retained).unwrap();
                    assert_eq!(ledger.load_work(id).unwrap().last_seq, seq);
                }
                (fs::read(&events_path).unwrap(), seq, consumed, budget)
            };
            let before = fs::read(&snapshot).unwrap();
            let before_remote = owners.remote_chatgpt_calls();
            let notice_count = fs::read_to_string(&notifications).unwrap().lines().count();
            let result = relay.process_work(id);
            if compatible {
                assert!(result.is_ok(), "{mode}: {result:?}");
                let after = ledger.load_work(id).unwrap();
                let round = after.lead_round.as_ref().unwrap();
                assert!(round.projected && after.lead_effect_available(), "{mode}");
                assert_eq!(round.retry_not_before_unix, Some(due), "{mode}");
                assert_eq!(after.state, "waiting_user");
                assert_eq!(after.consumed_seq, original_consumed);
                assert_eq!(after.budget.wakeups_used, original_budget);
                assert!(after.last_seq > original_seq);
                relay.process_work(id).unwrap();
                let events = ledger.read_events(id, 0, 100).unwrap();
                let matching = events
                    .iter()
                    .filter(|e| e.event_id == event_id)
                    .collect::<Vec<_>>();
                assert_eq!(matching.len(), 1, "{mode}");
                assert_eq!(matching[0].seq, original_seq + 1);
                if legacy_notice || matches!(mode, "legacy" | "already-imported") {
                    assert!(matching[0].data.get("retry_not_before_unix").is_none());
                } else {
                    assert_eq!(matching[0].data["retry_not_before_unix"], due);
                }
                let expected_notice = if legacy_notice { &notice_id } else { &event_id };
                let delivered = events
                    .iter()
                    .filter(|e| e.event_id == format!("delivered:{expected_notice}"))
                    .count();
                assert_eq!(delivered, 1, "{mode}");
                if legacy_notice {
                    assert!(
                        !events
                            .iter()
                            .any(|e| e.event_id == format!("delivered:{event_id}")),
                        "duplicate notice {mode}"
                    );
                    assert!(!after
                        .pending_deliveries
                        .iter()
                        .any(|d| d.delivery_id == notice_id || d.delivery_id == event_id));
                }
                let expected_count = if matches!(
                    mode,
                    "legacy-notice-notified"
                        | "legacy-notice-delivered"
                        | "legacy-notice-receipt-with-pending"
                ) {
                    0
                } else {
                    1
                };
                assert_eq!(
                    fs::read_to_string(&notifications).unwrap().lines().count() - notice_count,
                    expected_count,
                    "{mode}"
                );
            } else {
                assert!(
                    matches!(result,Err(ref e) if e=="lead_round_disposition_event_conflict" || e=="lead_launch_notice_conflict"),
                    "{mode}: {result:?}"
                );
                assert!(!ledger.load_work(id).unwrap().lead_effect_available());
                assert_eq!(fs::read(&snapshot).unwrap(), before, "{mode}");
                assert_eq!(fs::read(&events_path).unwrap(), prefix, "{mode}");
                assert_eq!(
                    fs::read_to_string(&notifications).unwrap().lines().count(),
                    notice_count,
                    "{mode}"
                );
            }
            assert!(
                fs::read(&events_path).unwrap().starts_with(&prefix),
                "{mode}"
            );
            assert_eq!(owners.remote_chatgpt_calls(), before_remote, "{mode}");
        }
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
    fn explicit_legacy_account_migration_preserves_paused_work_and_project_without_remote_effect() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let root = tmp_dir("orch-account-migration");
        let token_path = root.join("control.token");
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&token_path)
            .unwrap()
            .write_all(b"fixture-control-token-0123456789abcdef")
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let native = Arc::new(AtomicBool::new(false));
        let busy = Arc::new(AtomicBool::new(false));
        let invalid_scope = Arc::new(AtomicBool::new(false));
        let effects = Arc::new(AtomicUsize::new(0));
        let server = {
            let (stop, native, busy, invalid_scope, effects) = (
                stop.clone(),
                native.clone(),
                busy.clone(),
                invalid_scope.clone(),
                effects.clone(),
            );
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let (mut socket, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            continue;
                        }
                        Err(e) => panic!("{e}"),
                    };
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .unwrap();
                    let request = read_mock_http_request(&mut socket).unwrap();
                    let first = request.lines().next().unwrap_or("");
                    let account = if native.load(Ordering::Acquire) {
                        "native-account"
                    } else {
                        "user-fixture"
                    };
                    let scoped = first.contains(&format!("expected_account_id={account}"))
                        && first.contains("expected_user_id=user-fixture");
                    let mut reply = if first.starts_with("GET /control/status") {
                        json!({"state":"ok","auth_state":"authenticated","pinned_send":true,
                            "account":{"id":"user-fixture","account_id":account}})
                    } else if first.starts_with("GET /control/projects/g-p-existing?") {
                        json!({"state":"ok","project_id":"g-p-existing","name":"Existing"})
                    } else if first.starts_with("GET /control/chats/chat-front?") {
                        json!({"state":"ok","chat_id":"chat-front","gizmo_id":null,
                            "messages":[{"role":"user","text":"APPROVE_FIXTURE_MIGRATION"}]})
                    } else if first.starts_with("GET /control/chats/chat-lead?") {
                        json!({"state":"ok","chat_id":"chat-lead","gizmo_id":"g-p-existing","messages":[]})
                    } else if first.starts_with("POST /control/observe") {
                        let body: Value =
                            serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap())
                                .unwrap();
                        if busy.load(Ordering::Acquire) {
                            json!({"state":"in_progress","chat_id":body["chat_id"],"generating":true})
                        } else {
                            json!({"state":"settled","chat_id":body["chat_id"],"generating":false,"ready_for_send":true,"remote_stream_status":"COMPLETE"})
                        }
                    } else if first.starts_with("POST ") {
                        effects.fetch_add(1, Ordering::AcqRel);
                        json!({"state":"ok"})
                    } else {
                        json!({"state":"error","error":"unexpected_fixture_request"})
                    };
                    if scoped {
                        reply["identity_verified"] = json!(!invalid_scope.load(Ordering::Acquire));
                        reply["account_id"] = json!(account);
                        reply["user_id"] = json!("user-fixture");
                    }
                    let raw = reply.to_string();
                    write!(
                        socket,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
                        raw.len()
                    )
                    .unwrap();
                }
            })
        };
        let ledger = Ledger::open(root.join("orch")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(token_path),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("/bin/true".into()),
        });
        let mut handler = OrchMcpHandler::new(ledger.clone(), owners, root.join("receipts"));
        let (created, err) = handler.call_tool(
            "orch_work",
            &json!({"action":"create","call_id":"legacy-create",
            "title":"Legacy fixture","goal":"Preserve original Work","project_scope":"fixture/repo",
            "project_name":"Existing","project_id":"g-p-existing","front_chat_id":"chat-front",
            "tier":"direct","delivery_mode":"notify_only"}),
        );
        assert!(!err, "{created}");
        let wid = created["work_id"].as_str().unwrap();
        {
            let _lock = ledger.lock_work(wid).unwrap();
            let mut fixture = ledger.load_work(wid).unwrap();
            assert_eq!(fixture.account_id.as_deref(), Some("user-fixture"));
            fixture.bind_lead(
                serde_json::from_value(json!({
                    "kind":"chatgpt","ref_id":"chat-lead","generation":1,
                    "model":"requested-not-attested","reasoning_effort":"max"
                }))
                .unwrap(),
            );
            fixture.state = "waiting_user".into();
            ledger.save_work(&fixture).unwrap();
        }
        let before = ledger.load_work(wid).unwrap();
        let effect_count = effects.load(Ordering::Acquire);
        let request = json!({"action":"migrate_account","call_id":"migration-original","work_id":wid,
            "legacy_user_id":"user-fixture","native_account_id":"native-account",
            "front_chat_id":"chat-front","front_marker":"APPROVE_FIXTURE_MIGRATION",
            "project_id":"g-p-existing","expected_lead_generation":1,"lead_ref_id":"chat-lead",
            "reason":"User explicitly approves exact legacy pin recovery"});
        let mut n = 0;
        let mut rejected =
            |handler: &mut OrchMcpHandler, overrides: &[(&str, Value)], expected: &str| {
                n += 1;
                let mut args = request.clone();
                args["call_id"] = json!(format!("reject-{n}"));
                for (k, v) in overrides {
                    args[*k] = v.clone();
                }
                let (r, err) = handler.call_tool("orch_work", &args);
                assert!(err && r["error"] == expected, "expected {expected}: {r}");
                let same = ledger.load_work(wid).unwrap();
                assert_eq!(
                    serde_json::to_value(&same).unwrap(),
                    serde_json::to_value(&before).unwrap()
                );
            };
        rejected(&mut handler, &[], "legacy_account_authority_unconfirmed");
        native.store(true, Ordering::Release);
        rejected(
            &mut handler,
            &[("expected_lead_generation", json!(2))],
            "stale_lead_generation",
        );
        rejected(
            &mut handler,
            &[("project_id", json!("wrong-project"))],
            "legacy_account_authority_mismatch",
        );
        rejected(
            &mut handler,
            &[("front_marker", json!("wrong-marker"))],
            "legacy_front_marker_unconfirmed",
        );
        invalid_scope.store(true, Ordering::Release);
        rejected(&mut handler, &[], "legacy_front_identity_unconfirmed");
        invalid_scope.store(false, Ordering::Release);
        busy.store(true, Ordering::Release);
        rejected(&mut handler, &[], "legacy_lead_identity_unconfirmed");
        busy.store(false, Ordering::Release);
        let (r, err) = handler.call_tool("orch_work", &request);
        assert!(!err, "{r}");
        assert_eq!(r["state"], "ok");
        assert_eq!(r["selection_recovery_required"], true);
        let after = ledger.load_work(wid).unwrap();
        let mut expected = serde_json::to_value(&before).unwrap();
        expected["account_id"] = json!("native-account");
        expected["last_seq"] = json!(before.last_seq + 1);
        expected["updated_at_unix"] = json!(after.updated_at_unix);
        assert_eq!(serde_json::to_value(&after).unwrap(), expected);
        let events = ledger.read_events(wid, before.last_seq, 10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "user.account_authority_migrated");
        assert!(
            !ledger.has_user_event_after(wid, before.last_seq).unwrap(),
            "migration must not wake the legacy Lead"
        );
        for account in ["user-fixture", "native-account"] {
            let key = mcp_kit::sha256_hex(json!([account, "fixture/repo"]).to_string().as_bytes());
            let (_lock, path) = ledger
                .lock_project_scope(&mcp_kit::sha256_hex(account.as_bytes()), &key)
                .unwrap();
            let binding: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(binding["id"], "g-p-existing");
        }
        let (mut replay, err) = handler.call_tool("orch_work", &request);
        assert!(!err);
        assert_eq!(
            replay
                .as_object_mut()
                .unwrap()
                .remove("replayed_from_receipt"),
            Some(json!(true))
        );
        assert_eq!(replay, r);
        let mut conflict = request.clone();
        conflict["native_account_id"] = json!("different-account");
        let (conflict, err) = handler.call_tool("orch_work", &conflict);
        assert!(err);
        assert_eq!(conflict["error"], "orch_call_id_payload_conflict");
        assert_eq!(
            effects.load(Ordering::Acquire),
            effect_count,
            "no remote create, rename or send during migration"
        );
        stop.store(true, Ordering::Release);
        server.join().unwrap();
        fs::remove_dir_all(root).unwrap();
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
            title_wire: FixtureTitleWire,
            front_streaming: bool,
            worker_settled: bool,
            lose_delivery_reply: bool,
            renames: Vec<(String, String)>,
            rename_requests: u32,
            lose_title_reply: bool,
            sends: Vec<(Option<String>, String)>,
            projects: Vec<String>,
            pending_participant: Option<(String, String, Value)>,
            pending_participant_sends: u32,
            pending_participant_settled: bool,
            pending_participant_observes: u32,
            account_available: bool,
            front_updated_at_unix: u64,
            structured_review: Option<String>,
            lead_lanes: std::collections::HashMap<String, Value>,
            stop_lanes: Vec<String>,
        }
        let mstate = Arc::new(Mutex::new(MockState {
            title_wire: Default::default(),
            front_streaming: true,
            worker_settled: false,
            lose_delivery_reply: false,
            renames: Vec::new(),
            rename_requests: 0,
            lose_title_reply: false,
            sends: Vec::new(),
            projects: Vec::new(),
            pending_participant: None,
            pending_participant_sends: 0,
            pending_participant_settled: false,
            pending_participant_observes: 0,
            account_available: true,
            front_updated_at_unix: ledger::now_unix(),
            structured_review: None,
            lead_lanes: Default::default(),
            stop_lanes: vec![],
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
                        let mut resp_val = if first.starts_with("GET /control/status") {
                            if st.account_available {
                                json!({"state":"ok","pinned_send":true,"auth_state":"authenticated","account":{"account_id":"acc-1","id":"u1"}})
                            } else {
                                json!({"state":"ok","pinned_send":true,"auth_state":"unknown"})
                            }
                        } else if first.starts_with("POST /control/projects") {
                            assert!(req
                                .to_ascii_lowercase()
                                .contains("content-type: application/vnd.codex.project-v1"));
                            assert_eq!(body["expected_account_id"], "acc-1");
                            assert_eq!(body["expected_user_id"], "u1");
                            assert!(body["operation_id"]
                                .as_str()
                                .unwrap()
                                .starts_with("orch-project-"));
                            st.projects.push(body["name"].as_str().unwrap().to_owned());
                            json!({"state":"ok","project_id":"g-p-orch1","name":body["name"],
                                "operation_id":body["operation_id"],"account_id":"acc-1","user_id":"u1",
                                "project_receipt_durable":true,"project_effect_settled":true})
                        } else if first
                            .starts_with("GET /control/projects/g-p-orch1?metadata_only=true")
                        {
                            assert!(
                                first.contains("expected_account_id=acc-1")
                                    && first.contains("expected_user_id=u1")
                            );
                            json!({"state":"ok","project_id":"g-p-orch1","name":st.projects[0],"identity_verified":true,"account_id":"acc-1","user_id":"u1"})
                        } else if first.starts_with("GET /control/projects/g-p-orch1?") {
                            json!({"state":"ok","chats":[]})
                        } else if first.starts_with("GET /control/projects?") {
                            let projects: Vec<_> = st
                                .projects
                                .iter()
                                .map(|name| json!({"id":"g-p-orch1","name":name}))
                                .collect();
                            assert!(
                                first.contains("expected_account_id=acc-1")
                                    && first.contains("expected_user_id=u1")
                            );
                            json!({"state":"ok","projects":projects,"next_cursor":null,"identity_verified":true,"account_id":"acc-1","user_id":"u1"})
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
                            let pending = st.pending_participant.as_ref().unwrap();
                            let chat = if pending.1.contains("Lost Lead Fixture") {
                                "chat-uncertain-lead"
                            } else {
                                "chat-uncertain"
                            };
                            json!({"state":"ok","chat_id":chat,"gizmo_id":"g-p-orch1",
                                "messages":[{"role":"user","text":pending.1}]})
                        } else if first.starts_with("GET /control/chats/chat-verifier")
                            || first.starts_with("GET /control/chats/chat-w1")
                        {
                            let cid = first
                                .split_whitespace()
                                .nth(1)
                                .unwrap()
                                .split('?')
                                .next()
                                .unwrap()
                                .strip_prefix("/control/chats/")
                                .unwrap();
                            json!({"state":"ok","chat_id":cid,
                                "gizmo_id":if cid.starts_with("chat-verifier-round-") || cid.starts_with("chat-w1") || cid=="chat-verifier-project" {Some("g-p-orch1")} else {None::<&str>},
                                "messages":[]})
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
                            assert!(
                                req.contains("Content-Type: application/vnd.codex.title-v2\r\n")
                            );
                            if body["phase"] != "prepare" {
                                st.rename_requests += 1;
                            }
                            match st.title_wire.admission(&cid, &body) {
                                Err(reply) => reply,
                                Ok(body) => {
                                    let desired = body["title"].as_str().unwrap();
                                    let changed = st
                                        .renames
                                        .iter()
                                        .rev()
                                        .find(|(id, _)| id == &cid)
                                        .is_none_or(|(_, title)| title != desired);
                                    if changed {
                                        st.renames.push((cid.clone(), desired.to_owned()));
                                    }
                                    let reply=st.title_wire.settle(&cid,&body,json!({"state":"ok","title":body["title"],"changed":changed,"identity_verified":true,"title_verified":true,"account_id":"acc-1","user_id":"u1","gizmo_id":body["expected_project_id"]}));
                                    if st.lose_title_reply && cid == "chat-uncertain" {
                                        st.lose_title_reply = false;
                                        continue;
                                    }
                                    reply
                                }
                            }
                        } else if first.starts_with("POST /control/send") {
                            let cid = body["chat_id"].as_str().map(ToOwned::to_owned);
                            let prompt = body["prompt"].as_str().unwrap_or("").to_owned();
                            assert!(first.starts_with("POST /control/send "));
                            assert!(req
                                .contains("Content-Type: application/vnd.codex.selection-v2\r\n"));
                            assert_eq!(body["strict_project"], true);
                            assert_eq!(body["preserve_selection"], cid.is_some());
                            assert!(!matches!(cid.as_deref(), Some("chat-f1" | "chat-f2")));
                            if prompt.ends_with("OLD_PROVIDER_ROUTE") {
                                stream.write_all(b"HTTP/1.1 415 Unsupported Media Type\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                                continue;
                            }
                            if prompt.ends_with("UNSUPPORTED_SELECTION") {
                                assert_eq!(body["model"], "gpt-unknown-thinking");
                                assert_eq!(body["reasoning_effort"], "max");
                                let raw = json!({"state":"error","error":"model_selection_unconfirmed","pre_dispatch":true}).to_string();
                                write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len()).unwrap();
                                continue;
                            }
                            let (model, effort) = if cid.as_deref() == Some("chat-l1")
                                || prompt.contains("Lead [L1]")
                            {
                                assert_eq!(body["model"], "gpt-6-2-thinking");
                                assert_eq!(body["reasoning_effort"], "max");
                                ("gpt-6-2-thinking", Some("max"))
                            } else if prompt.ends_with("OMITTED_SELECTION") {
                                assert!(
                                    body["model"].is_null() && body["reasoning_effort"].is_null()
                                );
                                ("future-fixture-reasoner", Some("future-power"))
                            } else {
                                assert_eq!(body["model"], "auto");
                                assert!(body["reasoning_effort"].is_null());
                                ("auto", None)
                            };
                            let selection = json!({"scope":"wire_only","picker_verified":false,
                                "account_id":"acc-1","user_id":"u1","project_id":body["project_id"],
                                "catalog_scope":if body["project_id"].is_null() {"chat"} else {"gizmo"},
                                "model":model,"thinking_effort":effort});
                            let drop_response =
                                st.lose_delivery_reply && prompt.starts_with("[ORCH_DELIVERY ");
                            if prompt.ends_with("UNCERTAIN_PARTICIPANT")
                                || prompt.contains("Lost Lead Fixture")
                            {
                                st.pending_participant_sends += 1;
                                st.pending_participant_settled = false;
                                st.pending_participant = Some((
                                    body["lane_id"].as_str().unwrap().to_owned(),
                                    prompt,
                                    selection,
                                ));
                                continue;
                            }
                            st.sends.push((cid.clone(), prompt));
                            let assigned = cid.unwrap_or_else(|| {
                                if body["prompt"].as_str().unwrap_or("").contains("Lead [L1]") {
                                    "chat-l1".to_owned()
                                } else if body["prompt"]
                                    .as_str()
                                    .unwrap_or("")
                                    .ends_with("OMITTED_SELECTION")
                                {
                                    "chat-w1-omitted".to_owned()
                                } else {
                                    "chat-w1".to_owned()
                                }
                            });
                            let mut receipt = json!({"state":"in_progress","chat_id":assigned,"lane_id":body["lane_id"],"generating":true,"selection":selection});
                            if assigned == "chat-l1" {
                                if body["chat_id"].is_null() {
                                    receipt["state"] = json!("settled");
                                    receipt["generating"] = json!(false);
                                    receipt["selection_durable"] = json!(true);
                                    receipt["native_disposition_durable"] = json!(true);
                                }
                                st.lead_lanes.insert(
                                    body["lane_id"].as_str().unwrap().to_owned(),
                                    receipt.clone(),
                                );
                            }
                            if drop_response {
                                continue;
                            }
                            receipt
                        } else if first.starts_with("POST /control/stop") {
                            let lane = body["lane_id"].as_str().unwrap_or_default().to_owned();
                            st.stop_lanes.push(lane.clone());
                            if let Some(receipt) = st.lead_lanes.get_mut(&lane) {
                                assert_eq!(receipt["chat_id"], body["chat_id"]);
                                receipt["state"] = json!("stopped");
                                receipt["generating"] = json!(false);
                                receipt["terminal_turn"] = json!(true);
                                receipt["native_disposition_durable"] = json!(true);
                                receipt.clone()
                            } else {
                                json!({"state":"error","error":"unknown_lane"})
                            }
                        } else if first.starts_with("POST /control/observe") {
                            let cid = body["chat_id"].as_str().unwrap_or("");
                            if let Some(receipt) = body["lane_id"]
                                .as_str()
                                .and_then(|lane| st.lead_lanes.get(lane))
                            {
                                receipt.clone()
                            } else if let Some((lane, prompt, selection)) = st
                                .pending_participant
                                .clone()
                                .filter(|(lane, _, _)| body["lane_id"] == *lane)
                            {
                                let chat = if prompt.contains("Lost Lead Fixture") {
                                    "chat-uncertain-lead"
                                } else {
                                    "chat-uncertain"
                                };
                                assert!(cid.is_empty() || cid == chat);
                                st.pending_participant_observes += 1;
                                if st.pending_participant_settled {
                                    json!({"state":"settled","chat_id":chat,"lane_id":lane,
                                        "generating":false,"native_disposition_durable":true,"selection_durable":true,
                                        "selection":selection,"assistant_text":"ORIGINAL_RESULT"})
                                } else {
                                    json!({"state":"in_progress","lane_id":lane,"chat_id":chat,"generating":true,"selection":selection})
                                }
                            } else if cid == "chat-f1" || cid == "chat-f2" {
                                if st.front_streaming {
                                    json!({"state":"in_progress","chat_id":cid,"generating":true,"remote_stream_status":"IS_STREAMING"})
                                } else {
                                    json!({"state":"settled","chat_id":cid,"generating":false,"remote_stream_status":"COMPLETE","ready_for_send":true})
                                }
                            } else if cid.starts_with("chat-verifier") {
                                json!({"state":"settled","chat_id":cid,"generating":false,
                                    "ready_for_send":body["local_only"] != true && body["lane_id"].is_null(),
                                    "remote_stream_status":if body["local_only"] != true && body["lane_id"].is_null() {Some("COMPLETE")} else {None},
                                    "assistant_text":st.structured_review.as_deref().unwrap_or("REJECTED: fixture found a regression")})
                            } else if cid.starts_with("chat-w1") {
                                if st.worker_settled {
                                    json!({"state":"settled","chat_id":cid,"lane_id":body["lane_id"],"generating":false,
                                        "native_disposition_durable":body["lane_id"].is_string(),
                                        "selection_durable":body["lane_id"].is_string(),
                                        "selection":st.lead_lanes.get(body["lane_id"].as_str().unwrap_or("")).map(|r|&r["selection"])
                                            .cloned().unwrap_or_else(||json!({"scope":"wire_only","picker_verified":false,
                                                "account_id":"acc-1","user_id":"u1","project_id":"g-p-orch1","catalog_scope":"gizmo",
                                                "model":"auto","thinking_effort":null})),
                                        "ready_for_send":body["local_only"] != true && body["lane_id"].is_null(),
                                        "remote_stream_status":if body["local_only"] != true && body["lane_id"].is_null() {Some("COMPLETE")} else {None},
                                        "assistant_text":"WORKER_1_DONE_OK"})
                                } else {
                                    json!({"state":"in_progress","chat_id":cid,"generating":true})
                                }
                            } else {
                                json!({"state":"settled","chat_id":cid,"generating":false,
                                    "ready_for_send":body["local_only"] != true && body["lane_id"].is_null(),
                                    "remote_stream_status":if body["local_only"] != true && body["lane_id"].is_null() {Some("COMPLETE")} else {None}})
                            }
                        } else {
                            json!({"state":"ok"})
                        };
                        if first.contains("expected_account_id=acc-1")
                            && first.contains("expected_user_id=u1")
                        {
                            resp_val["identity_verified"] = json!(true);
                            resp_val["account_id"] = json!("acc-1");
                            resp_val["user_id"] = json!("u1");
                        }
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
                "model": "auto",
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
                "lead_kind": "chatgpt",
                "lead_model":"gpt-6-2-thinking",
                "lead_reasoning_effort":"max"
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
            assert!(work.pending_deliveries[0].dispatch.is_none());
            let round = work.lead_round.as_ref().unwrap();
            assert!(matches!(
                round.purpose,
                ledger::LeadRoundPurpose::Wake { .. }
            ));
            assert!(!round.accepted && round.unresolved());
            assert_eq!(round.ref_id, "chat-l1");
            work.pending_deliveries[0].next_attempt_unix = 0;
            ledger.save_work(&work).unwrap();
        }
        let restarted = RelayEngine::new(ledger.clone(), owners.clone());
        assert_eq!(restarted.tick_once().deliveries_sent, 1);
        let work_after_wake = ledger.load_work(&wid).unwrap();
        assert_eq!(work_after_wake.budget.wakeups_used, 1);
        assert_eq!(work_after_wake.consumed_seq, 20);
        let events = ledger.read_events(&wid, 0, 100).unwrap();
        assert_eq!(work_after_wake.last_seq, 84);
        for (registration, verified) in [
            ("registered:L1:chat-l1", "title-verified:L1:chat-l1"),
            ("registered:W1:chat-w1", "title-verified:W1:chat-w1"),
        ] {
            assert_eq!(
                events.iter().filter(|e| e.event_id == registration).count(),
                1
            );
            assert_eq!(events.iter().filter(|e| e.event_id == verified).count(), 1);
        }
        assert!(work_after_wake.pending_session_titles.is_empty());
        let wake_round = work_after_wake.lead_round.as_ref().unwrap();
        assert!(wake_round.accepted && wake_round.unresolved());
        assert!(work_after_wake.pending_deliveries.is_empty());
        assert_eq!(mstate.lock().unwrap().lead_lanes.len(), 2);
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
            "work_id":review_id, "backend":"chatgpt", "model":"auto", "prompt":"UNCERTAIN_PARTICIPANT"});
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
        mstate.lock().unwrap().lose_title_reply = true;
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        // A recovered in-progress receipt is reused within the tick,
        // not replaced by a second observation which could change its state.
        {
            let recovered = ledger.load_work(review_id).unwrap();
            assert_eq!(recovered.participants[0].state, "running");
            assert_eq!(recovered.participants[0].ref_id, "chat-uncertain");
            assert!(recovered.participants[0].result_summary.is_none());
            let mut st = mstate.lock().unwrap();
            assert_eq!(st.pending_participant_observes, 1);
            st.pending_participant_settled = true;
        }
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        assert_eq!(mstate.lock().unwrap().pending_participant_observes, 2);
        let original = &ledger.load_work(review_id).unwrap().participants[0];
        assert_eq!(original.ref_id, "chat-uncertain");
        assert_eq!(original.selection.as_ref().unwrap().model, "auto");
        assert!(original
            .selection
            .as_ref()
            .unwrap()
            .thinking_effort
            .is_none());
        assert_eq!(original.result_summary.as_deref(), Some("ORIGINAL_RESULT"));
        assert_eq!(mstate.lock().unwrap().pending_participant_sends, 1);
        let (writes, requests) = {
            let st = mstate.lock().unwrap();
            (st.renames.len(), st.rename_requests)
        };
        let registration_id = "registered:W1:chat-uncertain";
        let verified_id = "title-verified:W1:chat-uncertain";
        {
            let _lock = ledger.lock_work(review_id).unwrap();
            let work = ledger.load_work(review_id).unwrap();
            let p = work
                .pending_session_titles
                .iter()
                .find(|p| p.registration_id == registration_id)
                .unwrap();
            assert!(p.last_error.is_some());
            assert!(p.next_attempt_unix > ledger::now_unix());
            assert!(ledger
                .read_committed_event(&work, verified_id)
                .unwrap()
                .is_none());
        }
        // Restart before retry deadline: no effect; then advance the fixture's
        // durable cursor to its due time, not the production pacing policy.
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        assert_eq!(mstate.lock().unwrap().rename_requests, requests);
        {
            let _lock = ledger.lock_work(review_id).unwrap();
            let mut work = ledger.load_work(review_id).unwrap();
            work.pending_session_titles
                .iter_mut()
                .find(|p| p.registration_id == registration_id)
                .unwrap()
                .next_attempt_unix = 0;
            ledger.save_work(&work).unwrap();
        }
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        {
            let st = mstate.lock().unwrap();
            assert_eq!(st.renames.len(), writes);
            assert_eq!(st.rename_requests, requests + 1);
            assert_eq!(st.pending_participant_sends, 1);
        }
        {
            // A recovered admission projects the same registered event. Simulate
            // a crash after the verified event fsync but before cursor removal.
            let registration_id = "registered:W1:chat-uncertain";
            let verified_id = "title-verified:W1:chat-uncertain";
            let _lock = ledger.lock_work(review_id).unwrap();
            let mut work = ledger.load_work(review_id).unwrap();
            let events = ledger.read_events(review_id, 0, 100).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_id == registration_id)
                    .count(),
                1
            );
            let verified = events
                .iter()
                .find(|e| e.event_id == verified_id)
                .expect("recovered title verified");
            assert_eq!(verified.data["registration"]["ref_id"], "chat-uncertain");
            assert!(work.pending_session_titles.is_empty());
            work.pending_session_titles
                .push(ledger::PendingSessionTitle {
                    registration_id: registration_id.to_owned(),
                    next_attempt_unix: u64::MAX,
                    last_error: None,
                });
            ledger.save_work(&work).unwrap();
        }
        let before = mstate.lock().unwrap().renames.len();
        RelayEngine::new(ledger.clone(), owners.clone())
            .process_work(review_id)
            .unwrap();
        assert!(ledger
            .load_work(review_id)
            .unwrap()
            .pending_session_titles
            .is_empty());
        assert_eq!(mstate.lock().unwrap().renames.len(), before);
        assert_eq!(
            ledger
                .read_events(review_id, 0, 100)
                .unwrap()
                .iter()
                .filter(|e| e.event_id == "title-verified:W1:chat-uncertain")
                .count(),
            1
        );
        let (verifier, error) = handler.call_tool(
            "orch_dispatch",
            &json!({"action":"register_verifier", "call_id":"rejected-review",
                "work_id":review_id, "backend":"chatgpt", "ref_id":"chat-verifier-project"}),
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
                        "work_id":id, "backend":"chatgpt", "ref_id":format!("chat-verifier-{case}"), "slug":"audit"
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
        // A distinct ledger keeps repair wakes and disposition notifications
        // independent of the previous fixture's delivery counts.
        {
            let ledger = Ledger::open(root.join("round-recovery-ledger")).unwrap();
            let mut handler = OrchMcpHandler::new(
                ledger.clone(),
                owners.clone(),
                root.join("round-recovery-receipts"),
            );
            let (created, err) = handler.call_tool(
                "orch_work",
                &json!({
                    "action":"create","call_id":"round-work","title":"Round recovery",
                    "goal":"Original subject","verification_policy":"independent_review",
                    "delivery_mode":"notify_only","front_chat_id":"chat-f1","project_id":"g-p-orch1"
                }),
            );
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let tick = || {
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(id)
                    .unwrap()
            };
            let register = |handler: &mut OrchMcpHandler, round: u32, verdict: &str| {
                let (registered, err) = handler.call_tool(
                        "orch_dispatch",
                        &json!({
                            "action":"register_verifier","call_id":format!("round-v-{round}"),
                            "work_id":id,"backend":"chatgpt","ref_id":format!("chat-verifier-round-{round}"),"slug":"audit"
                        }),
                    );
                assert!(!err, "{registered}");
                let record = ledger.load_work(id).unwrap();
                let challenge = record
                    .participants
                    .last()
                    .unwrap()
                    .verification
                    .as_ref()
                    .unwrap()
                    .challenge
                    .clone();
                mstate.lock().unwrap().structured_review = Some(
                    json!({
                        "challenge":challenge,"verdict":verdict,"evidence_refs":["review.log:1"],
                        "blocking_issues":if verdict == "fail" {vec!["regression"]} else {vec![]}
                    })
                    .to_string(),
                );
                challenge
            };
            let resume = |handler: &mut OrchMcpHandler, challenge: Option<&str>| {
                let mut args = json!({"work_id":id});
                if let Some(challenge) = challenge {
                    args["failed_verification_challenge"] = json!(challenge);
                }
                handler
                    .call_tool(
                        "orch_call",
                        &json!({"action":"budget_extend","arguments":args}),
                    )
                    .0
            };
            let first = register(&mut handler, 1, "inconclusive");
            // Let the real relay persist the verdict without disposing it yet.
            let (paused, err) = handler.call_tool(
                "orch_report",
                &json!({
                    "action":"need_user","call_id":"round-pause","work_id":id,
                    "summary":"Pause before disposition","flush_now":false
                }),
            );
            assert!(!err, "{paused}");
            tick();
            let before = ledger.load_work(id).unwrap();
            assert_eq!(
                before.participants[0]
                    .verification
                    .as_ref()
                    .unwrap()
                    .verdict,
                Some(ledger::Verdict::Inconclusive)
            );
            assert!(before.verification_dispositions.is_empty());
            assert_eq!(resume(&mut handler, None)["work_state"], "running");
            // Simulate a relay crash after durable append but before saving the
            // Work's disposition and delivery. The real tick must reuse the row.
            {
                let _lock = ledger.lock_work(id).unwrap();
                let mut record = ledger.load_work(id).unwrap();
                ledger
                    .append_event_if_absent(
                        &mut record,
                        &format!("plan:verification:{first}"),
                        "plan.finished",
                        "runtime",
                        "interrupted disposition",
                        json!({"state":"waiting_user","verification_challenge":first}),
                    )
                    .unwrap();
            }
            tick();
            assert_eq!(ledger.load_work(id).unwrap().state, "waiting_user");
            assert_eq!(resume(&mut handler, None)["work_state"], "running");
            tick();
            assert_eq!(ledger.load_work(id).unwrap().state, "running");
            assert_eq!(resume(&mut handler, None)["work_state"], "running");
            tick();
            let (promoted, err) = handler.call_tool(
                "orch_work",
                &json!({
                    "action":"promote","call_id":"round-promote","work_id":id,
                    "lead_kind":"chatgpt","lead_model":"gpt-6-2-thinking","lead_reasoning_effort":"max"
                }),
            );
            assert!(!err, "{promoted}");
            let (scope, err) = handler.call_tool("orch_work", &json!({
                "action":"update_scope","call_id":"round-scope","work_id":id,"goal":"Repair subject"
            }));
            assert!(!err, "{scope}");
            let (worker, err) = handler.call_tool(
                "orch_dispatch",
                &json!({
                    "action":"register_worker","call_id":"round-repair","work_id":id,
                    "backend":"chatgpt","ref_id":"chat-w1","slug":"repair"
                }),
            );
            assert!(!err, "{worker}");
            let (wait, err) = handler.call_tool(
                "orch_dispatch",
                &json!({
                    "action":"wait_set","call_id":"round-repair-wait","work_id":id,
                    "wake_target":"lead","all_of":[worker["participant"]["participant_id"]]
                }),
            );
            assert!(!err, "{wait}");
            assert_eq!(tick().wait_sets_fired, 1);
            assert_eq!(tick().wait_sets_fired, 0);
            let record = ledger.load_work(id).unwrap();
            assert_eq!(record.state, "running");
            assert_eq!(record.budget.wakeups_used, 1);
            assert!(!record.wait_set.as_ref().unwrap().armed);
            let events = ledger.read_events(id, 0, 1000).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.event_id == format!("plan:verification:{first}"))
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "wakeup.lead_sent")
                    .count(),
                1
            );
            // A later repair barrier cannot replace the first accepted
            // wake while it is still generating. The fixture now supplies
            // the original lane's actual durable terminal disposition.
            {
                let lane = record.lead_round.as_ref().unwrap().lane_id.clone();
                let mut mock = mstate.lock().unwrap();
                let receipt = mock.lead_lanes.get_mut(&lane).unwrap();
                receipt["state"] = json!("settled");
                receipt["generating"] = json!(false);
                receipt["native_disposition_durable"] = json!(true);
                receipt["selection_durable"] = json!(true);
                drop(mock);
                let _lock = ledger.lock_work(id).unwrap();
                let mut due = ledger.load_work(id).unwrap();
                due.lead_round.as_mut().unwrap().next_probe_at_unix = 0;
                ledger.save_work(&due).unwrap();
            }
            let second = register(&mut handler, 2, "fail");
            tick();
            assert_eq!(ledger.load_work(id).unwrap().state, "failed_verification");
            assert_eq!(
                resume(&mut handler, None)["work_state"],
                "failed_verification"
            );
            assert_eq!(
                resume(&mut handler, Some(&first))["error"],
                "verification_recovery_not_current"
            );
            assert_eq!(resume(&mut handler, Some(&second))["work_state"], "running");
            // Persisted review workspace is provenance, not a pending
            // independent review. Keep it across the exact authorized resume.
            {
                let _lock = ledger.lock_work(id).unwrap();
                let mut record = ledger.load_work(id).unwrap();
                record.review_cwd = Some(root.clone());
                ledger.save_work(&record).unwrap();
            }
            // The disposed failed review no longer owns admission. A
            // settled substantive Lead round derives its normal continuation
            // after explicit resume, without reopening the reviewed subject.
            // Pin the fixture to an unexpired cooldown, independently of
            // test execution speed.
            {
                let _lock = ledger.lock_work(id).unwrap();
                let mut record = ledger.load_work(id).unwrap();
                record.budget.last_wakeup_unix = ledger::now_unix();
                ledger.save_work(&record).unwrap();
            }
            assert_eq!(tick().wait_sets_fired, 0);
            let recovered = ledger.load_work(id).unwrap();
            assert_eq!(recovered.state, "waiting");
            assert_eq!(recovered.review_cwd.as_ref(), Some(&root));
            assert_eq!(recovered.budget.wakeups_used, 1);
            assert_eq!(
                recovered.lead_round.as_ref().unwrap().disposition,
                Some(ledger::RoundDisposition::Completed)
            );
            let recovered_wait = recovered.wait_set.as_ref().unwrap();
            assert!(recovered_wait.armed);
            assert_eq!(
                recovered_wait.settled_round.as_deref(),
                Some(recovered.lead_round.as_ref().unwrap().lane_id.as_str())
            );
            assert_eq!(
                resume(&mut handler, Some(&second))["error"],
                "verification_recovery_not_current"
            );
            // A recovered failure can repair and arm a new Lead barrier.
            // Model an elapsed cooldown without sleeping or changing policy.
            {
                let _lock = ledger.lock_work(id).unwrap();
                let mut record = ledger.load_work(id).unwrap();
                record.budget.last_wakeup_unix = 0;
                ledger.save_work(&record).unwrap();
            }
            let (repair, err) = handler.call_tool(
                "orch_dispatch",
                &json!({
                    "action":"register_worker","call_id":"round-fail-repair","work_id":id,
                    "backend":"chatgpt","ref_id":"chat-w1-repair","slug":"fail-repair"
                }),
            );
            assert!(!err, "{repair}");
            let (wait, err) = handler.call_tool(
                "orch_dispatch",
                &json!({
                    "action":"wait_set","call_id":"round-fail-repair-wait","work_id":id,
                    "wake_target":"lead","all_of":[repair["participant"]["participant_id"]]
                }),
            );
            assert!(!err, "{wait}");
            assert_eq!(tick().wait_sets_fired, 1);
            assert_eq!(tick().wait_sets_fired, 0);
            let repaired = ledger.load_work(id).unwrap();
            assert_eq!(repaired.state, "running");
            assert_eq!(repaired.budget.wakeups_used, 2);
            assert!(!repaired.wait_set.unwrap().armed);
            let third = register(&mut handler, 3, "fail");
            tick();
            assert_eq!(ledger.load_work(id).unwrap().state, "failed_verification");
            assert_eq!(
                resume(&mut handler, Some(&second))["error"],
                "verification_recovery_not_current"
            );
            assert_eq!(ledger.load_work(id).unwrap().state, "failed_verification");
            assert_eq!(resume(&mut handler, Some(&third))["work_state"], "running");
            tick();
            assert_eq!(ledger.load_work(id).unwrap().state, "running");
            let fourth = register(&mut handler, 4, "pass");
            tick();
            assert!(ledger
                .load_work(id)
                .unwrap()
                .verification_passed_with_shell_pending(false));
            let fifth = register(&mut handler, 5, "inconclusive");
            tick();
            assert_eq!(ledger.load_work(id).unwrap().state, "waiting_user");
            assert_eq!(resume(&mut handler, None)["work_state"], "running");
            let (blocked, err) = handler.call_tool(
                "orch_report",
                &json!({
                    "action":"complete","call_id":"round-stale-pass","work_id":id,
                    "summary":"Old pass cannot complete","flush_now":false
                }),
            );
            assert!(err, "{blocked}");
            assert_eq!(blocked["error"], "verification_required");
            let sixth = register(&mut handler, 6, "pass");
            tick();
            let (completed, err) = handler.call_tool(
                "orch_report",
                &json!({
                    "action":"complete","call_id":"round-current-pass","work_id":id,
                    "summary":"Fresh pass","flush_now":false
                }),
            );
            assert!(!err, "{completed}");
            assert_eq!(completed["work_state"], "completed");
            assert_eq!(
                resume(&mut handler, Some(&third))["error"],
                "verification_recovery_not_current"
            );
            let record = ledger.load_work(id).unwrap();
            assert_eq!(
                record.verification_dispositions,
                [first, second, third, fifth]
            );
            assert!(!record.verification_dispositions.contains(&fourth));
            assert!(!record.verification_dispositions.contains(&sixth));
            let rounds = ledger
                .read_events(id, 0, 1000)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == "plan.finished")
                .map(|e| e.event_id)
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(rounds.len(), 4);
            let events = ledger.read_events(id, 0, 1000).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "wakeup.lead_sent")
                    .count(),
                2
            );
            for challenge in &record.verification_dispositions {
                assert!(ledger
                    .delivery_recorded(id, &format!("plan:verification:{challenge}"))
                    .unwrap());
            }
            // Neither the exact-challenge path nor ordinary budget extension
            // can reopen a non-verification terminal Work.
            for (action, terminal) in [("fail", "failed"), ("cancel", "cancelled")] {
                let (created, err) = handler.call_tool(
                    "orch_work",
                    &json!({
                        "action":"create","call_id":format!("terminal-{action}"),
                        "title":"Terminal fixture","goal":"Do not reopen","tier":"direct"
                    }),
                );
                assert!(!err, "{created}");
                let wid = created["work_id"].as_str().unwrap();
                let tool = if action == "fail" {
                    "orch_report"
                } else {
                    "orch_work"
                };
                let args = if action == "fail" {
                    json!({"action":action,"call_id":"terminal-fail-report","work_id":wid,
                        "summary":"Failed","flush_now":false})
                } else {
                    json!({"action":action,"call_id":"terminal-cancel-request","work_id":wid})
                };
                let (terminal_result, err) = handler.call_tool(tool, &args);
                assert!(!err, "{terminal_result}");
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(wid)
                    .unwrap();
                assert_eq!(ledger.load_work(wid).unwrap().state, terminal);
                let (rejected, err) = handler.call_tool("orch_call", &json!({
                    "action":"budget_extend","arguments":{"work_id":wid,"failed_verification_challenge":record.verification_dispositions[2]}
                }));
                assert!(err, "{rejected}");
                assert_eq!(rejected["error"], "verification_recovery_not_current");
                let (extended, err) = handler.call_tool(
                    "orch_call",
                    &json!({
                        "action":"budget_extend","arguments":{"work_id":wid}
                    }),
                );
                assert!(!err, "{extended}");
                assert_eq!(ledger.load_work(wid).unwrap().state, terminal);
            }
            // Terminal legacy Fail is recoverable only from exactly one
            // durable, covered, unsuperseded old-format settlement and plan.
            // Exercise the actual fenced extension and a fresh relay instance.
            for case in [
                "exact",
                "ambiguous",
                "wrong-kind",
                "wrong-identity",
                "uncovered",
                "superseded",
                "later-plan",
                "uncovered-later-plan",
            ] {
                let mut legacy = ledger.load_work(id).unwrap();
                legacy.work_id = format!("work_legacy_terminal_{case}");
                legacy.state = "failed_verification".to_owned();
                legacy.last_seq = 0;
                legacy.consumed_seq = 0;
                legacy.pending_deliveries.clear();
                legacy.wait_set = None;
                legacy.verification_dispositions.clear();
                legacy.participants.retain(|p| {
                    p.role == "worker"
                        || p.verification
                            .as_ref()
                            .is_some_and(|v| v.challenge == record.verification_dispositions[2])
                });
                let idx = legacy
                    .participants
                    .iter()
                    .position(|p| p.role == "verifier")
                    .unwrap();
                let mut failed = legacy.participants[idx].clone();
                failed.verification.as_mut().unwrap().settled_subject = None;
                let detail = failed.result_summary.clone().unwrap();
                legacy.participants[idx] = failed.clone();
                let challenge = failed.verification.as_ref().unwrap().challenge.clone();
                assert_eq!(
                    failed.verification.as_ref().unwrap().verdict,
                    Some(ledger::Verdict::Fail)
                );
                if case == "ambiguous" || case == "superseded" {
                    let mut other = failed.clone();
                    other.participant_id = "V99".to_owned();
                    other.index = 99;
                    other.ref_id = format!("chat-verifier-legacy-{case}");
                    let v = other.verification.as_mut().unwrap();
                    v.challenge = "verify_other_legacy".to_owned();
                    if case == "ambiguous" {
                        other.slug = "another-audit".to_owned();
                    } else {
                        v.verdict = Some(ledger::Verdict::Pass);
                    }
                    legacy.participants.push(other);
                }
                let legacy_id = legacy.work_id.clone();
                let ledger = Ledger::open(root.join(format!("legacy-terminal-{case}"))).unwrap();
                let mut handler = OrchMcpHandler::new(
                    ledger.clone(),
                    owners.clone(),
                    root.join(format!("legacy-receipts-{case}")),
                );
                let lead = legacy.lead.as_ref().unwrap();
                let generation = lead.generation;
                let lead_ref = lead.ref_id.clone();
                let lock = ledger.lock_work(&legacy_id).unwrap();
                ledger.save_work(&legacy).unwrap();
                let data = json!({"participant_id":failed.participant_id,"role":"verifier",
                    "state":failed.state,"ref_id":if case == "wrong-identity" {"wrong-chat"} else {failed.ref_id.as_str()}});
                let settle_id = format!("settle:{}:{}", failed.participant_id, failed.ref_id);
                let (settlement, _) = ledger
                    .append_event_if_absent(
                        &mut legacy,
                        &settle_id,
                        if case == "wrong-kind" {
                            "verifier.inconclusive"
                        } else {
                            "verifier.rejected"
                        },
                        &failed.participant_id,
                        &detail,
                        data,
                    )
                    .unwrap();
                if case == "ambiguous" {
                    let other = legacy.participants.last().unwrap().clone();
                    ledger.append_event_if_absent(&mut legacy, &format!("settle:{}:{}",other.participant_id,other.ref_id),
                        "verifier.rejected", &other.participant_id, &detail,
                        json!({"participant_id":other.participant_id,"ref_id":other.ref_id,"role":"verifier","state":other.state})).unwrap();
                }
                ledger
                    .append_event_if_absent(
                        &mut legacy,
                        "plan:finished",
                        "plan.finished",
                        "runtime",
                        &detail,
                        json!({"state":"failed_verification"}),
                    )
                    .unwrap();
                if case == "uncovered" {
                    legacy.last_seq = settlement.seq;
                } else if matches!(case, "later-plan" | "uncovered-later-plan") {
                    let covered_seq = legacy.last_seq;
                    ledger.append_event_if_absent(&mut legacy,"plan:verification:newer","plan.finished","runtime","newer terminal round",
                        json!({"state":"failed_verification","verification_challenge":"verify_other_legacy"})).unwrap();
                    if case == "uncovered-later-plan" {
                        legacy.last_seq = covered_seq;
                    }
                }
                ledger.save_work(&legacy).unwrap();
                drop(lock);
                let budget = json!(legacy.budget);
                let reopen = |handler: &mut OrchMcpHandler, challenge: &str, gen: u32| {
                    handler.call_tool("orch_call", &json!({
                    "action":"budget_extend","arguments":{"work_id":legacy_id,"expected_lead_generation":gen,
                        "lead_ref_id":lead_ref,"failed_verification_challenge":challenge,"add_wakeups":7}
                }))
                };
                let (fenced, error) = reopen(&mut handler, &challenge, generation + 1);
                assert!(error, "{case}: {fenced}");
                assert_eq!(fenced["error"], "stale_lead_generation");
                let (wrong, error) = reopen(&mut handler, "verify_wrong_legacy", generation);
                assert!(error, "{case}: {wrong}");
                assert_eq!(wrong["error"], "verification_recovery_not_current");
                let unchanged = ledger.load_work(&legacy_id).unwrap();
                assert_eq!(unchanged.state, "failed_verification");
                assert!(unchanged.verification_dispositions.is_empty());
                assert_eq!(json!(unchanged.budget), budget);
                let (result, error) = reopen(&mut handler, &challenge, generation);
                if case == "exact" {
                    assert!(!error, "{result}");
                    assert_eq!(result["work_state"], "running");
                    RelayEngine::new(ledger.clone(), owners.clone())
                        .process_work(&legacy_id)
                        .unwrap();
                    let resumed = ledger.load_work(&legacy_id).unwrap();
                    assert_eq!(resumed.state, "running");
                    assert_eq!(
                        resumed.verification_dispositions.as_slice(),
                        std::slice::from_ref(&challenge)
                    );
                    assert_eq!(resumed.budget.max_wakeups, legacy.budget.max_wakeups + 7);
                    let (again, error) = reopen(&mut handler, &challenge, generation);
                    assert!(error, "{again}");
                    assert_eq!(again["error"], "verification_recovery_not_current");
                    assert_eq!(
                        json!(ledger.load_work(&legacy_id).unwrap().budget),
                        json!(resumed.budget)
                    );
                    assert_eq!(
                        ledger
                            .read_events(&legacy_id, 0, 1000)
                            .unwrap()
                            .iter()
                            .filter(|event| event.kind == "plan.finished")
                            .count(),
                        1
                    );
                } else {
                    assert!(error, "{case}: {result}");
                    assert_eq!(
                        result["error"], "verification_recovery_not_current",
                        "{case}"
                    );
                    let unchanged = ledger.load_work(&legacy_id).unwrap();
                    assert_eq!(unchanged.state, "failed_verification");
                    assert!(unchanged.verification_dispositions.is_empty());
                    assert_eq!(json!(unchanged.budget), budget);
                }
            }
            // Recreate the pre-upgrade persisted representation in this owned
            // fixture: a single legacy disposition followed by a newer verdict.
            // The actual MCP resume and relay must not replay the old round,
            // even after the verification subject has changed.
            {
                let _lock = ledger.lock_work(id).unwrap();
                let mut legacy = ledger.load_work(id).unwrap();
                // Use a separate work identity to avoid importing modern
                // round events into a simulated older ledger.
                legacy.work_id = "work_legacy_review_recovery".to_owned();
                legacy.state = "waiting_user".to_owned();
                legacy.pending_deliveries.clear();
                legacy.wait_set = None;
                legacy.last_seq = 0;
                legacy.consumed_seq = 0;
                legacy.verification_dispositions.clear();
                legacy.participants.truncate(1);
                let p = &mut legacy.participants[0];
                let v = p.verification.as_mut().unwrap();
                v.settled_subject = None;
                let challenge = v.challenge.clone();
                let detail = p.result_summary.clone().unwrap();
                let settle_id = format!("settle:{}:{}", p.participant_id, p.ref_id);
                let legacy_id = legacy.work_id.clone();
                let ledger = Ledger::open(root.join("legacy-review-recovery")).unwrap();
                let mut handler = OrchMcpHandler::new(
                    ledger.clone(),
                    owners.clone(),
                    root.join("legacy-review-receipts"),
                );
                let _legacy_lock = ledger.lock_work(&legacy_id).unwrap();
                ledger.save_work(&legacy).unwrap();
                ledger
                    .append_event_if_absent(
                        &mut legacy,
                        &settle_id,
                        "verifier.inconclusive",
                        "runtime",
                        &detail,
                        json!({}),
                    )
                    .unwrap();
                ledger
                    .append_event_if_absent(
                        &mut legacy,
                        "plan:finished",
                        "plan.finished",
                        "runtime",
                        &detail,
                        json!({"state":"waiting_user"}),
                    )
                    .unwrap();
                ledger.save_work(&legacy).unwrap();
                drop(_legacy_lock);
                drop(_lock);
                let (resumed, err) = handler.call_tool(
                    "orch_call",
                    &json!({
                        "action":"budget_extend","arguments":{"work_id":legacy_id}
                    }),
                );
                assert!(!err, "{resumed}");
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(&legacy_id)
                    .unwrap();
                let resumed = ledger.load_work(&legacy_id).unwrap();
                assert_eq!(resumed.state, "running");
                assert_eq!(resumed.verification_dispositions, [challenge]);
                assert!(resumed.pending_deliveries.is_empty());
                let (registered, err) = handler.call_tool("orch_dispatch", &json!({
                    "action":"register_verifier","call_id":"legacy-new-review","work_id":legacy_id,
                    "backend":"chatgpt","ref_id":"chat-verifier-round-legacy-new","slug":"audit"
                }));
                assert!(!err, "{registered}");
                let new_challenge = ledger
                    .load_work(&legacy_id)
                    .unwrap()
                    .participants
                    .last()
                    .unwrap()
                    .verification
                    .as_ref()
                    .unwrap()
                    .challenge
                    .clone();
                mstate.lock().unwrap().structured_review = Some(
                    json!({
                        "challenge":new_challenge,"verdict":"fail","evidence_refs":["review.log:2"],
                        "blocking_issues":["new failure"]
                    })
                    .to_string(),
                );
                let (paused, err) = handler.call_tool("orch_report", &json!({
                    "action":"need_user","call_id":"legacy-new-review-pause","work_id":legacy_id,
                    "summary":"Persist a second old-format verdict","flush_now":false
                }));
                assert!(!err, "{paused}");
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(&legacy_id)
                    .unwrap();
                {
                    let _lock = ledger.lock_work(&legacy_id).unwrap();
                    let mut old_format = ledger.load_work(&legacy_id).unwrap();
                    let v = old_format
                        .participants
                        .last_mut()
                        .unwrap()
                        .verification
                        .as_mut()
                        .unwrap();
                    assert_eq!(v.verdict, Some(ledger::Verdict::Fail));
                    v.settled_subject = None;
                    ledger.save_work(&old_format).unwrap();
                }
                let (resumed, err) = handler.call_tool(
                    "orch_call",
                    &json!({
                        "action":"budget_extend","arguments":{"work_id":legacy_id}
                    }),
                );
                assert!(!err, "{resumed}");
                RelayEngine::new(ledger.clone(), owners.clone())
                    .process_work(&legacy_id)
                    .unwrap();
                let failed = ledger.load_work(&legacy_id).unwrap();
                assert_eq!(failed.state, "failed_verification");
                assert_eq!(failed.verification_dispositions.len(), 2);
                assert_eq!(
                    failed.verification_dispositions.last().unwrap(),
                    &new_challenge
                );
            }
        }
        let (lost_lead, error) = handler.call_tool(
            "orch_work",
            &json!({"action":"create",
            "call_id":"lost-lead", "tier":"orchestrated", "title":"Lost Lead Fixture",
            "goal":"Reconcile the original launch", "project_scope":"humtr/codex",
            "lead_model":"gpt-6-2-thinking","lead_reasoning_effort":"max"}),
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
        let recovered_lead = recovered.lead.unwrap();
        assert_eq!(recovered_lead.ref_id, "chat-uncertain-lead");
        assert_eq!(
            recovered_lead.selection.unwrap().thinking_effort.as_deref(),
            Some("max")
        );
        assert_eq!(mstate.lock().unwrap().pending_participant_sends, 2);

        // 8. Lead completes while F2 is streaming; notify without injecting.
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
        assert_eq!(rep["delivered_immediately"], true);
        assert_eq!(rep["pending_deliveries"], 0);
        let events = ledger.read_events(&wid, 0, 1000).unwrap();
        assert!(events.iter().any(|e| e.kind == "delivery.notification_only"
            && e.data["reason"] == "chatgpt_picker_selection_unverified"));

        // Flushing a Front report must not report or flush another Work.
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

        // Finishing the mobile turn does not establish picker authority.
        mstate.lock().unwrap().front_streaming = false;
        relay.process_work(&wid).unwrap();
        let final_w = ledger.load_work(&wid).unwrap();
        assert!(final_w.pending_deliveries.is_empty());
        assert_eq!(final_w.state, "completed");
        let sends = mstate.lock().unwrap().sends.clone();
        assert!(sends
            .iter()
            .any(|(cid, p)| cid.as_deref() == Some("chat-l1") && p.contains("[ORCH_WAKEUP]")));
        assert!(!sends
            .iter()
            .any(|(cid, _)| matches!(cid.as_deref(), Some("chat-f1" | "chat-f2"))));

        let (result, error) = handler.call_tool("orch_work", &json!({
            "action":"create","call_id":"front-in-flight-create","title":"In-flight Front",
            "goal":"Transfer future notices","front_chat_id":"chat-f1","project_scope":"humtr/codex"
        }));
        assert!(!error, "{result}");
        let in_flight = result["work_id"].as_str().unwrap();
        let (queued, error) = handler.call_tool(
            "orch_report",
            &json!({
                "action":"milestone","call_id":"front-in-flight-message","work_id":in_flight,
                "summary":"ORIGINAL_FRONT_MESSAGE","flush_now":false
            }),
        );
        assert!(!error, "{queued}");
        // Historical accepted send with lost receipt, before the P0 upgrade.
        // A marker alone cannot prove the historical Front project/user.
        // Retain the original attempt until its exact durable lane is proven.
        {
            let _lock = ledger.lock_work(in_flight).unwrap();
            let mut work = ledger.load_work(in_flight).unwrap();
            let pending = &mut work.pending_deliveries[0];
            pending.dispatch = Some(ledger::DeliveryDispatch {
                backend: "chatgpt".to_owned(),
                ref_id: "chat-f1".to_owned(),
                profile: None,
                codex_binding: None,
                lane_id: "legacy-front-lane".to_owned(),
            });
            pending.attempts = 1;
            pending.receipts_tracked = true;
            mstate.lock().unwrap().sends.push((
                Some("chat-f1".to_owned()),
                "[ORCH_DELIVERY legacy-front-lane]\nORIGINAL_FRONT_MESSAGE".to_owned(),
            ));
            ledger.save_work(&work).unwrap();
        }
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
        assert_eq!(relay.process_work(in_flight).unwrap().deliveries_sent, 0);
        {
            let _lock = ledger.lock_work(in_flight).unwrap();
            let mut work = ledger.load_work(in_flight).unwrap();
            assert_eq!(
                work.pending_deliveries[0]
                    .dispatch
                    .as_ref()
                    .unwrap()
                    .lane_id,
                "legacy-front-lane"
            );
            work.pending_deliveries[0].next_attempt_unix = 0;
            ledger.save_work(&work).unwrap();
        }
        mstate.lock().unwrap().lead_lanes.insert(
            "legacy-front-lane".to_owned(),
            json!({
                "state":"settled","chat_id":"chat-f1","lane_id":"legacy-front-lane",
                "generating":false,"native_disposition_durable":true,"selection_durable":true,
                "selection":{"scope":"wire_only","picker_verified":false,"account_id":"acc-1",
                    "user_id":"u1","project_id":"another-project","catalog_scope":"gizmo",
                    "model":"gpt-6-2-thinking","thinking_effort":"max"}
            }),
        );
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

        // New launches pass omission to the owner, not an invented Auto,
        // and never fall back to legacy JSON on a mixed-generation 415.
        let (neg, err) = handler.call_tool(
            "orch_work",
            &json!({
                "action":"create","call_id":"selection-negative","title":"Selection negative",
                "goal":"Reject unsafe selection","tier":"direct","project_scope":"humtr/codex",
                "delivery_mode":"notify_only"
            }),
        );
        assert!(!err, "{neg}");
        let neg_id = neg["work_id"].as_str().unwrap();
        for (case, model, reason) in [
            (
                "UNSUPPORTED_SELECTION",
                Some("gpt-unknown-thinking"),
                "model_selection_unconfirmed",
            ),
            (
                "OLD_PROVIDER_ROUTE",
                Some("gpt-6-2-thinking"),
                "model_authority_generation_mismatch",
            ),
        ] {
            let mut request = json!({"action":"register_worker","call_id":case,"work_id":neg_id,"backend":"chatgpt","prompt":case});
            if let Some(model) = model {
                request["model"] = json!(model);
                request["reasoning_effort"] = json!("max");
            }
            let (failed, _) = handler.call_tool("orch_dispatch", &request);
            assert_eq!(failed["state"], "error", "{failed}");
            assert_eq!(failed["participant"]["state"], "failed");
            assert_eq!(failed["participant"]["result_summary"], reason);
            let calls = owners.remote_chatgpt_calls();
            let mut replay = handler.call_tool("orch_dispatch", &request).0;
            assert_eq!(
                replay
                    .as_object_mut()
                    .unwrap()
                    .remove("replayed_from_receipt"),
                Some(json!(true))
            );
            assert_eq!(replay, failed);
            assert_eq!(owners.remote_chatgpt_calls(), calls);
        }
        let rejected = ledger.load_work(neg_id).unwrap();
        assert_eq!(rejected.participants.len(), 2);
        assert_eq!(rejected.active_worker_count(), 0);
        let (omitted, err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action":"register_worker","call_id":"omitted-selection","work_id":neg_id,
                "backend":"chatgpt","prompt":"OMITTED_SELECTION"
            }),
        );
        assert!(!err, "{omitted}");
        assert_eq!(omitted["participant"]["state"], "running");
        assert!(omitted["participant"]["model"].is_null());
        assert!(omitted["participant"]["reasoning_effort"].is_null());
        assert_eq!(
            omitted["participant"]["selection"]["model"],
            "future-fixture-reasoner"
        );
        assert_eq!(
            omitted["participant"]["selection"]["thinking_effort"],
            "future-power"
        );
        assert!(!crate::owners::rejected_before_send(
            &json!({"state":"error","error":"model_selection_unconfirmed"})
        ));
        assert!(crate::owners::rejected_before_send(
            &json!({"state":"error","error":"model_selection_unconfirmed","pre_dispatch":true})
        ));
        assert!(!crate::owners::rejected_before_send(
            &json!({"state":"error","error":"backend_http_429","pre_dispatch":false})
        ));
        assert!(crate::owners::rejected_before_send(
            &json!({"state":"error","error":"backend_http_429","pre_dispatch":true})
        ));

        // An unarmed substantive round must recover through the ordinary
        // Wait-Set budget, then cancel the latest accepted wake, never its
        // already-settled creation lane.
        {
            let round_ledger = Ledger::open(root.join("round-lifecycle-ledger")).unwrap();
            let mut h = OrchMcpHandler::new(
                round_ledger.clone(),
                owners.clone(),
                root.join("round-lifecycle-receipts"),
            );
            let (created,err)=h.call_tool("orch_work",&json!({
                "action":"create","call_id":"round-auto-create","tier":"orchestrated","title":"Round lifecycle",
                "goal":"Recover without an armed wait","lead_model":"gpt-6-2-thinking","lead_reasoning_effort":"max",
                "delivery_mode":"notify_only"
            }));
            assert!(!err, "{created}");
            let id = created["work_id"].as_str().unwrap();
            let initial = round_ledger.load_work(id).unwrap().lead_round.unwrap();
            assert_eq!(
                initial.disposition,
                Some(ledger::RoundDisposition::Completed)
            );
            let rr = RelayEngine::new(round_ledger.clone(), owners.clone());
            assert_eq!(rr.process_work(id).unwrap().wait_sets_fired, 1);
            let first = round_ledger.load_work(id).unwrap();
            let active = first.lead_round.as_ref().unwrap();
            assert_ne!(initial.lane_id, active.lane_id);
            assert!(active.accepted && active.unresolved());
            assert_eq!(first.budget.wakeups_used, 1);
            assert_eq!(rr.process_work(id).unwrap().wait_sets_fired, 0);
            let (cancelled, err) = h.call_tool(
                "orch_work",
                &json!({
                    "action":"cancel","call_id":"round-auto-cancel","work_id":id
                }),
            );
            assert!(!err, "{cancelled}");
            rr.process_work(id).unwrap();
            {
                let _lock = round_ledger.lock_work(id).unwrap();
                let mut due = round_ledger.load_work(id).unwrap();
                due.lead_round.as_mut().unwrap().next_probe_at_unix = 0;
                round_ledger.save_work(&due).unwrap();
            }
            rr.process_work(id).unwrap();
            let final_work = round_ledger.load_work(id).unwrap();
            assert_eq!(final_work.state, "cancelled");
            assert_eq!(
                final_work.lead_round.unwrap().disposition,
                Some(ledger::RoundDisposition::Stopped)
            );
            let stops = &mstate.lock().unwrap().stop_lanes;
            assert!(stops.contains(&active.lane_id));
            assert!(!stops.contains(&initial.lane_id));
        }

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
        let legacy_lane_reads = Arc::new(AtomicUsize::new(0));
        let legacy_lane_reads_bg = Arc::clone(&legacy_lane_reads);
        let send_calls = Arc::new(AtomicUsize::new(0));
        let send_calls_bg = Arc::clone(&send_calls);
        let send_429 = Arc::new(AtomicBool::new(false));
        let send_429_bg = Arc::clone(&send_429);
        let observe_429 = Arc::new(AtomicBool::new(false));
        let observe_429_bg = Arc::clone(&observe_429);
        let terminal_mode = Arc::new(AtomicUsize::new(0));
        let terminal_mode_bg = Arc::clone(&terminal_mode);
        let attached_local_calls = Arc::new(AtomicUsize::new(0));
        let attached_local_calls_bg = Arc::clone(&attached_local_calls);
        let attached_remote_calls = Arc::new(AtomicUsize::new(0));
        let attached_remote_calls_bg = Arc::clone(&attached_remote_calls);
        let exact_local_calls = Arc::new(AtomicUsize::new(0));
        let exact_local_calls_bg = Arc::clone(&exact_local_calls);
        let exact_remote_calls = Arc::new(AtomicUsize::new(0));
        let exact_remote_calls_bg = Arc::clone(&exact_remote_calls);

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
                            "user_turn_count":2,"messages":[]
                        })
                    }
                    ("POST", "/control/observe") => {
                        assert!(req.lines().any(|line| line.eq_ignore_ascii_case(
                            "content-type: application/vnd.codex.observation-v1"
                        )));
                        let args: Value =
                            serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
                        let lane = args["lane_id"].as_str().unwrap_or_default();
                        let mode = terminal_mode_bg.load(Ordering::Acquire);
                        let chat = args["chat_id"].as_str().unwrap_or_default();
                        if lane.starts_with("legacy-uncertain-") {
                            assert_eq!(args["local_only"], true);
                            legacy_lane_reads_bg.fetch_add(1, Ordering::AcqRel);
                            json!({"state":"not_found","lane_id":lane,"chat_id":chat,
                                "local_identity_missing":true,"generating":false})
                        } else if matches!(lane, "lane-recover-1" | "lane-output-1") {
                            let target = if lane == "lane-recover-1" {
                                "recover-chat"
                            } else {
                                "output-chat"
                            };
                            let local = args["local_only"] == true;
                            if local {
                                exact_local_calls_bg.fetch_add(1, Ordering::AcqRel);
                            } else {
                                exact_remote_calls_bg.fetch_add(1, Ordering::AcqRel);
                            }
                            assert!(
                                chat.is_empty() && local || chat == target,
                                "exact destination {chat} {lane}"
                            );
                            let selection = json!({"scope":"wire_only","picker_verified":false,
                                "account_id":"acc-rl","user_id":"u1","project_id":"proj-1","catalog_scope":"gizmo",
                                "model":"gpt-6-2-thinking","thinking_effort":"max"});
                            if lane == "lane-recover-1" && (local || mode == 23) {
                                json!({"state":"error","error":if local{"native_reconciliation_required"}else{"backend_http_503"},
                                    "lane_id":lane,"chat_id":target,"generating":false,"remote_recovery_required":local,
                                    "selection":selection})
                            } else {
                                let mut receipt = json!({"state":"settled","lane_id":lane,"chat_id":target,
                                    "generating":false,"native_disposition_durable":true,"selection_durable":true,
                                    "selection":selection,"message_id":"original-answer","remote_head":"original-head",
                                    "historical_disposition":lane=="lane-output-1","output_unavailable":false});
                                if lane == "lane-output-1" && (local || mode == 23) {
                                    receipt["output_unavailable"] = json!(true);
                                    if !local {
                                        receipt["output_error"] = json!("backend_http_503");
                                    }
                                } else {
                                    receipt["assistant_text"] =
                                        json!(format!("original result {lane}"));
                                }
                                receipt
                            }
                        } else if matches!(lane, "lane-rejected-1" | "lane-rejected-2") {
                            assert_eq!(args["local_only"], true);
                            json!({"state":if lane=="lane-rejected-1" {"error"} else {"stopped"},
                                "error":if lane=="lane-rejected-1" {"backend_http_429"} else {"native_stopped_before_dispatch"},
                                "retry_after":"45","lane_id":lane,"chat_id":null,
                                "expected_account_id":"acc-rl","expected_user_id":"u1","project_id":if mode==21 && lane=="lane-rejected-2" {"wrong-project"}else{"proj-1"},
                                "strict_project":true,"pre_dispatch":true,"generating":false,"native_pre_dispatch_durable":true})
                        } else if chat == "chat-readiness-test" {
                            assert!(lane.is_empty() && args["local_only"] != true);
                            match mode {
                                13 => {
                                    json!({"state":"settled","chat_id":chat,"generating":false,"remote_stream_status":"COMPLETE"})
                                }
                                14 => {
                                    json!({"state":"settled","chat_id":"wrong-chat","generating":false,"remote_stream_status":"COMPLETE","ready_for_send":true})
                                }
                                15 => {
                                    json!({"state":"settled","chat_id":chat,"generating":false,"remote_stream_status":"UNKNOWN_FUTURE","ready_for_send":true})
                                }
                                16 => {
                                    json!({"state":"settled","chat_id":chat,"generating":true,"remote_stream_status":"COMPLETE","ready_for_send":true})
                                }
                                17 => json!({"state":"unknown","chat_id":chat,"generating":false}),
                                18 => {
                                    json!({"state":"settled","chat_id":chat,"generating":false,"remote_stream_status":"COMPLETE","ready_for_send":true})
                                }
                                19 => {
                                    json!({"state":"error","chat_id":chat,"generating":false,"remote_stream_status":"FAILURE","ready_for_send":true,"error":"remote_stream_failed"})
                                }
                                20 => {
                                    json!({"state":"error","chat_id":chat,"generating":false,"remote_stream_status":"FAILURE","ready_for_send":true,"error":"remote_stream_failed","terminal_turn":true})
                                }
                                _ => panic!("unrecognized readiness test mode {mode}"),
                            }
                        } else if matches!(mode, 7..=12)
                            && matches!(lane, "lane-terminal-1" | "lane-terminal-2")
                        {
                            match mode {
                                7 | 12 => {
                                    json!({"state":"not_found","generating":false,"local_identity_missing":true,
                                    "lane_id":lane,"chat_id":args["chat_id"]})
                                }
                                8 => {
                                    json!({"state":"not_found","generating":false,"local_identity_missing":true,
                                    "lane_id":"unrelated-lane","chat_id":args["chat_id"]})
                                }
                                10 if lane == "lane-terminal-1" => {
                                    json!({"state":"not_found","generating":false,"local_identity_missing":true,
                                    "lane_id":lane,"chat_id":"unrelated-chat"})
                                }
                                10 => {
                                    json!({"state":"not_found","generating":false,"local_identity_missing":true,
                                    "lane_id":lane,"chat_id":args["chat_id"],"remote_stream_status":"IS_STREAMING"})
                                }
                                11 if lane == "lane-terminal-2" => {
                                    json!({"state":"settled","generating":false,"lane_id":lane,"chat_id":"chat-w2","native_disposition_durable":true})
                                }
                                _ if lane == "lane-terminal-1" => {
                                    json!({"state":"in_progress","generating":true,
                                    "lane_id":lane,"chat_id":args["chat_id"]})
                                }
                                _ => {
                                    json!({"state":"error","generating":false,"error":"backend_http_503"})
                                }
                            }
                        } else if lane == "managed-lead-dispatch" {
                            // The managed Lead's original lane is already settled.
                            json!({"state":"settled","generating":false,"chat_id":"chat-lead-1","lane_id":lane,"native_disposition_durable":true})
                        } else if mode == 12 && chat == "chat-lead-1" {
                            json!({"state":"settled","generating":false,"chat_id":chat,
                                "ready_for_send":args["local_only"] != true && lane.is_empty(),
                                "remote_stream_status":if args["local_only"] != true && lane.is_empty() {Some("COMPLETE")} else {None}})
                        } else if matches!(mode, 4..=6) && matches!(chat, "chat-w1" | "chat-w2") {
                            if args["local_only"] == true {
                                attached_local_calls_bg.fetch_add(1, Ordering::AcqRel);
                            } else {
                                attached_remote_calls_bg.fetch_add(1, Ordering::AcqRel);
                            }
                            if args["local_only"] != true {
                                if mode == 6 {
                                    json!({"state":"error","generating":false,"chat_id":chat,
                                        "error":if chat == "chat-w1" {"backend_http_503"} else {"backend_http_404"}})
                                } else {
                                    json!({"state":"settled","generating":false,"chat_id":chat,
                                        "remote_stream_status":"COMPLETE","ready_for_send":true,
                                        "assistant_text":"Earlier assistant reply"})
                                }
                            } else if matches!(mode, 5 | 6) || !lane.is_empty() {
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
                            let selection = json!({"scope":"wire_only","picker_verified":false,
                                "account_id":"acc-rl","user_id":"u1","project_id":"proj-1","catalog_scope":"gizmo",
                                "model":"gpt-6-2-thinking","thinking_effort":"max"});
                            match (mode, lane) {
                                (1, "lane-terminal-1") => json!({"state":"error",
                                    "terminal_turn":true,"error":"backend_http_429",
                                    "retry_after":"45","lane_id":lane,"chat_id":chat,"generating":false,"native_disposition_durable":true,"selection":selection}),
                                (2, "lane-terminal-1") => json!({"state":"in_progress",
                                    "lane_id":lane,"chat_id":chat,"generating":true,"selection":selection}),
                                (2, _) => json!({"state":"stopped","lane_id":lane,
                                    "chat_id":"wrong-chat","generating":false}),
                                _ => json!({"state":"stopped","lane_id":lane,
                                    "chat_id":chat,"generating":false,"terminal_turn":true,"native_disposition_durable":true,"selection":selection}),
                            }
                        } else if observe_429_bg.load(Ordering::Acquire) {
                            json!({
                                "state":"error","error":"backend_http_429",
                                "detail":"Too many requests","retry_after":"45"
                            })
                        } else if send_429_bg.load(Ordering::Acquire) {
                            json!({"state":"settled","generating":false,"chat_id":"chat-lead-1",
                                "ready_for_send":args["local_only"] != true && lane.is_empty(),
                                "remote_stream_status":if args["local_only"] != true && lane.is_empty() {Some("COMPLETE")} else {None}})
                        } else {
                            json!({"state":"in_progress","generating":true,"chat_id":"chat-w1"})
                        }
                    }
                    ("POST", "/control/stop") => {
                        json!({"state":"error","error":"stop_unconfirmed"})
                    }
                    ("POST", "/control/send") => {
                        send_calls_bg.fetch_add(1, Ordering::AcqRel);
                        if terminal_mode_bg.load(Ordering::Acquire) == 12 {
                            json!({"state":"error","error":"send_receipt_unconfirmed"})
                        } else if send_429_bg.load(Ordering::Acquire) {
                            json!({
                                "state":"error","error":"backend_http_429","pre_dispatch":true,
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
            admitted_claims: Default::default(),
            schema: ledger::SCOPED_REVIEW_SCHEMA.to_owned(),
            work_id: "work_rl_test_0001".to_owned(),
            title: "RL test".to_owned(),
            tier: "orchestrated".to_owned(),
            goal: "Test".to_owned(),
            completion_criteria: vec![],
            state: "running".to_owned(),
            account_id: Some("acc-rl".to_owned()),
            account_user_id: Some("u1".to_owned()),
            project_id: Some("proj-1".to_owned()),
            project_name: None,
            project_scope: None,
            session_prefixes: Default::default(),
            delivery_mode: "inject_and_notify".to_owned(),
            front: ledger::FrontBinding {
                latest_chat_id: Some("chat-front-1".to_owned()),
                generation: 1,
                projected_generation: Some(1),
                history: vec![],
            },
            lead: Some(ledger::LeadBinding {
                registration_title: None,
                kind: "chatgpt".to_owned(),
                ref_id: "chat-lead-1".to_owned(),
                turn_id: None,
                profile: None,
                codex_binding: None,
                model: Some("gpt-6-2-thinking".to_owned()),
                model_provider: None,
                reasoning_effort: Some("max".to_owned()),
                selection: Some(ledger::NativeSelection {
                    model: "gpt-6-2-thinking".to_owned(),
                    thinking_effort: Some("max".to_owned()),
                }),
                generation: 1,
                history: vec![],
                rollover_internal_turns: 0,
                dispatch_id: Some("managed-lead-dispatch".to_owned()),
            }),
            lead_history: vec![],
            pending_lead: None,
            lead_round: None,
            lead_rollover: None,
            lead_replay: None,
            participants: vec![
                ledger::Participant {
                    original_codex_completion: None,
                    next_remote_observe_unix: 0,
                    session_origin: None,
                    registration_title: None,
                    extra: Default::default(),
                    participant_id: "W1".to_owned(),
                    index: 1,
                    role: "worker".to_owned(),
                    backend: "chatgpt".to_owned(),
                    ref_id: "chat-w1".to_owned(),
                    turn_id: None,
                    profile: None,
                    codex_binding: None,
                    model: None,
                    model_provider: None,
                    reasoning_effort: None,
                    selection: None,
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
                    original_codex_completion: None,
                    next_remote_observe_unix: 0,
                    session_origin: None,
                    registration_title: None,
                    extra: Default::default(),
                    participant_id: "W2".to_owned(),
                    index: 2,
                    role: "worker".to_owned(),
                    backend: "chatgpt".to_owned(),
                    ref_id: "chat-w2".to_owned(),
                    turn_id: None,
                    profile: None,
                    codex_binding: None,
                    model: None,
                    model_provider: None,
                    reasoning_effort: None,
                    selection: None,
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
            verification_dispositions: vec![],
            review_cwd: None,
            wait_set: None,
            pending_deliveries: vec![],
            pending_session_titles: vec![],
            consumed_seq: 0,
            last_seq: 0,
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

        // Exercise the actual HTTP owner parser: no stale, mismatched, unknown
        // or contradictory receipt may establish readiness or attached settlement.
        for mode in [13, 14, 15, 16, 17, 20] {
            terminal_mode.store(mode, Ordering::Release);
            assert_eq!(
                owners.chatgpt_observe("chat-readiness-test").unwrap_err(),
                "chat_readiness_unconfirmed"
            );
        }
        terminal_mode.store(18, Ordering::Release);
        let complete = owners.chatgpt_observe("chat-readiness-test").unwrap();
        assert!(complete.ready_for_send && !complete.generating);
        assert_eq!(complete.state, "settled");
        terminal_mode.store(19, Ordering::Release);
        let failed = owners.chatgpt_observe("chat-readiness-test").unwrap();
        assert!(failed.ready_for_send && !failed.generating && !failed.terminal_turn);
        assert_eq!(failed.state, "error");
        terminal_mode.store(0, Ordering::Release);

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

        // 3. Local historical errors cannot renew upstream cooldown;
        // a genuinely admitted remote observation still does so.
        observe_429.store(true, Ordering::Release);
        let _ = relay.tick_once();
        let after_obs = ledger.load_work("work_rl_test_0001").unwrap();
        assert_eq!(after_obs.participants[0].state, "running");
        assert_eq!(owners.chatgpt_cooldown_remaining_secs(), 0);
        assert_eq!(owners.rate_limit_hits(), 0);
        let remote = owners.chatgpt_observe_chat("chat-w1", false).unwrap();
        assert_eq!(remote.error.as_deref(), Some("backend_http_429"));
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
        ledger
            .append_event_if_absent(
                &mut work,
                "fixture:initial",
                "work.created",
                "front",
                "Initial fixture event",
                json!({}),
            )
            .unwrap();
        assert_eq!(work.last_seq, 1);
        work.participants.clear();
        work.pending_deliveries.push(ledger::PendingDelivery {
            delivery_id: "wakeup:test:1".to_owned(),
            target: "lead".to_owned(),
            kind: "wakeup".to_owned(),
            title: "wake".to_owned(),
            payload_text: "hello".to_owned(),
            advance_seq_to: Some(1),
            notification_only_reason: None,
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

        // A supplied hint on an attached Lead is not a picker selection, and
        // neither a different destination nor a changed choice may reuse the
        // managed binding. Refuse before the owner transport is called.
        let mut user_lead = work.clone();
        user_lead.work_id = "work_rl_attached_selection".to_owned();
        user_lead.last_seq = 0;
        ledger
            .append_event_if_absent(
                &mut user_lead,
                "fixture:initial",
                "work.created",
                "front",
                "Initial fixture event",
                json!({}),
            )
            .unwrap();
        user_lead.pending_deliveries[0].next_attempt_unix = 0;
        user_lead.pending_deliveries[0].attempts = 0;
        user_lead.pending_deliveries[0].last_error = None;
        user_lead.lead.as_mut().unwrap().selection = None;
        user_lead.lead.as_mut().unwrap().ref_id = "chat-attached-lead".into();
        // A legacy record can carry a dispatch ID and requested pair but
        // must still be refused without an owner-correlated receipt.
        ledger.save_work(&user_lead).unwrap();
        let before = clean_owners.remote_chatgpt_calls();
        let sends_before = send_calls.load(Ordering::Acquire);
        for (binding, chat, model, effort) in [
            (
                &user_lead,
                "chat-attached-lead",
                "gpt-6-2-thinking",
                Some("max"),
            ),
            (&work, "wrong-chat", "gpt-6-2-thinking", Some("max")),
            (&work, "chat-lead-1", "auto", None),
            (&work, "chat-lead-1", "gpt-6-2-thinking", Some("high")),
        ] {
            let rejection = clean_owners
                .chatgpt_send(
                    binding,
                    Some(chat),
                    "test-guard",
                    "not sent",
                    Some(model),
                    effort,
                )
                .unwrap();
            assert_eq!(rejection["error"], "model_selection_unconfirmed");
            assert_eq!(rejection["pre_dispatch"], true);
        }
        assert_eq!(clean_owners.remote_chatgpt_calls(), before);
        assert_eq!(
            clean_relay
                .process_work(&user_lead.work_id)
                .unwrap()
                .deliveries_sent,
            1
        );
        let paused = ledger.load_work(&user_lead.work_id).unwrap();
        assert_eq!(paused.state, "waiting_user");
        assert_eq!(paused.consumed_seq, user_lead.consumed_seq);
        assert!(paused.pending_deliveries.is_empty());
        assert_eq!(send_calls.load(Ordering::Acquire), sends_before);

        // A lost reply to a newly admitted send is recoverable only through
        // its original scope-pinned no-effect receipt, without remote reads,
        // a resend, or historical 429 extending the current cooldown.
        let mut rejected_work = tracked_work.clone();
        rejected_work.work_id = "work_rl_durable_rejection".to_owned();
        rejected_work.lead = None;
        rejected_work.front.latest_chat_id = None;
        rejected_work.delivery_mode = "notify_only".to_owned();
        for (idx, p) in rejected_work.participants.iter_mut().enumerate() {
            p.state = "dispatching".to_owned();
            p.dispatch_id = Some(format!("lane-rejected-{}", idx + 1));
            p.ref_id.clear();
        }
        ledger.save_work(&rejected_work).unwrap();
        let before_remote = clean_owners.remote_chatgpt_calls();
        let before_sends = send_calls.load(Ordering::Acquire);
        terminal_mode.store(21, Ordering::Release);
        assert_eq!(
            clean_relay
                .process_work(&rejected_work.work_id)
                .unwrap()
                .participants_settled,
            1
        );
        let first = ledger.load_work(&rejected_work.work_id).unwrap();
        assert_eq!(first.participants[0].state, "failed");
        assert_eq!(
            first.participants[0].result_summary.as_deref(),
            Some("backend_http_429")
        );
        assert_eq!(first.participants[1].state, "dispatching");
        terminal_mode.store(22, Ordering::Release);
        let restarted = RelayEngine::new(ledger.clone(), clean_owners.clone());
        assert_eq!(
            restarted
                .process_work(&rejected_work.work_id)
                .unwrap()
                .participants_settled,
            1
        );
        assert_eq!(
            restarted
                .process_work(&rejected_work.work_id)
                .unwrap()
                .participants_settled,
            0
        );
        let settled = ledger.load_work(&rejected_work.work_id).unwrap();
        assert_eq!(
            settled.participants[1].result_summary.as_deref(),
            Some("native_stopped_before_dispatch")
        );
        assert!(settled
            .participants
            .iter()
            .all(|p| p.state == "failed" && p.ref_id.is_empty()));
        assert_eq!(
            ledger
                .read_events(&rejected_work.work_id, 0, 100)
                .unwrap()
                .iter()
                .filter(|e| e.kind == "worker.failed")
                .count(),
            2
        );
        assert_eq!(clean_owners.remote_chatgpt_calls(), before_remote);
        assert_eq!(send_calls.load(Ordering::Acquire), before_sends);
        assert_eq!(clean_owners.chatgpt_cooldown_remaining_secs(), 0);
        assert_eq!(clean_owners.rate_limit_hits(), 0);

        // Both pending-dispatch reconciliation and fetching a historical
        // public result use the same durable remote admission. A restart
        // cannot reset it; neither an unavailable result nor a transient
        // remote failure is settlement. The completed recovery receipt is
        // reused instead of reading the lane/history twice.
        {
            let mut exact_work = tracked_work.clone();
            exact_work.work_id = "work_rl_exact_remote_recovery".into();
            exact_work.lead = None;
            exact_work.front.latest_chat_id = None;
            exact_work.delivery_mode = "notify_only".into();
            exact_work.participants[0].state = "dispatching".into();
            exact_work.participants[0].ref_id.clear();
            exact_work.participants[0].dispatch_id = Some("lane-recover-1".into());
            exact_work.participants[1].ref_id = "output-chat".into();
            exact_work.participants[1].dispatch_id = Some("lane-output-1".into());
            exact_work.participants[1].selection = Some(ledger::NativeSelection {
                model: "gpt-6-2-thinking".into(),
                thinking_effort: Some("max".into()),
            });
            ledger.save_work(&exact_work).unwrap();
            let sends_before = send_calls.load(Ordering::Acquire);
            terminal_mode.store(23, Ordering::Release);
            let before = clean_relay.process_work(&exact_work.work_id).unwrap();
            assert_eq!(before.participants_settled, 0);
            assert_eq!(exact_local_calls.load(Ordering::Acquire), 2);
            assert_eq!(exact_remote_calls.load(Ordering::Acquire), 2);
            let saved = ledger.load_work(&exact_work.work_id).unwrap();
            assert_eq!(saved.participants[0].state, "dispatching");
            assert_eq!(saved.participants[1].state, "running");
            assert!(saved
                .participants
                .iter()
                .all(|p| p.next_remote_observe_unix > ledger::now_unix()
                    && p.result_summary.is_none()));
            terminal_mode.store(24, Ordering::Release);
            let restarted = RelayEngine::new(ledger.clone(), clean_owners.clone());
            assert_eq!(
                restarted
                    .process_work(&exact_work.work_id)
                    .unwrap()
                    .participants_settled,
                0
            );
            assert_eq!(exact_local_calls.load(Ordering::Acquire), 4);
            assert_eq!(exact_remote_calls.load(Ordering::Acquire), 2);
            {
                let _lock = ledger.lock_work(&exact_work.work_id).unwrap();
                let mut due = ledger.load_work(&exact_work.work_id).unwrap();
                // Advance only this disposable fixture's deadline.
                for p in &mut due.participants {
                    p.next_remote_observe_unix = 0;
                }
                ledger.save_work(&due).unwrap();
            }
            assert_eq!(
                restarted
                    .process_work(&exact_work.work_id)
                    .unwrap()
                    .participants_settled,
                2
            );
            assert_eq!(exact_local_calls.load(Ordering::Acquire), 6);
            assert_eq!(exact_remote_calls.load(Ordering::Acquire), 4);
            let saved = ledger.load_work(&exact_work.work_id).unwrap();
            assert_eq!(saved.participants[0].ref_id, "recover-chat");
            assert_eq!(
                saved.participants[0].result_summary.as_deref(),
                Some("original result lane-recover-1")
            );
            assert_eq!(
                saved.participants[1].result_summary.as_deref(),
                Some("original result lane-output-1")
            );
            assert!(saved.participants.iter().all(|p| p.state == "completed"));
            assert_eq!(send_calls.load(Ordering::Acquire), sends_before);
            assert_eq!(
                restarted
                    .process_work(&exact_work.work_id)
                    .unwrap()
                    .participants_settled,
                0
            );
            assert_eq!(exact_local_calls.load(Ordering::Acquire), 6);
            assert_eq!(exact_remote_calls.load(Ordering::Acquire), 4);
        }

        // Attached ref_id registrations have no dispatch lane. A prior remote
        // reply is not evidence of success when the local tracked turn failed
        // or stopped. Only a missing local turn permits remote fallback.
        let primary_ledger = ledger.clone();
        let primary_relay = clean_relay;
        let scenario = |name: &str| {
            let ledger = Ledger::open(root.join(name)).unwrap();
            let relay = RelayEngine::new(ledger.clone(), clean_owners.clone());
            let handler = OrchMcpHandler::new(
                ledger.clone(),
                clean_owners.clone(),
                root.join(format!("{name}-receipts")),
            );
            (ledger, relay, handler)
        };
        let (ledger, clean_relay, _) = scenario("attached-terminal");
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

        let (ledger, clean_relay, _) = scenario("attached-fallback");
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

        let (ledger, clean_relay, mut handler) = scenario("attached-read-error");
        attached.work_id = "work_rl_attached_read_error".to_owned();
        ledger.save_work(&attached).unwrap();
        let (wait, err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action":"wait_set","call_id":"read-error-wait","work_id":attached.work_id,
                "all_of":["W1","W2"],"wake_target":"lead"
            }),
        );
        assert!(!err, "{wait}");
        terminal_mode.store(6, Ordering::Release);
        let errored = clean_relay.process_work(&attached.work_id).unwrap();
        assert_eq!(errored.participants_settled, 0);
        assert_eq!(errored.wait_sets_fired, 0);
        assert!(
            ledger
                .load_work(&attached.work_id)
                .unwrap()
                .wait_set
                .unwrap()
                .armed
        );
        assert!(ledger
            .read_events(&attached.work_id, 0, 1000)
            .unwrap()
            .iter()
            .all(|e| e.kind != "worker.completed"));
        terminal_mode.store(5, Ordering::Release);
        assert_eq!(
            clean_relay
                .process_work(&attached.work_id)
                .unwrap()
                .participants_settled,
            0,
            "existing remote polling interval remains bounded"
        );
        let restarted = RelayEngine::new(ledger.clone(), clean_owners.clone());
        let remote_count = attached_remote_calls.load(Ordering::Acquire);
        assert_eq!(
            restarted
                .process_work(&attached.work_id)
                .unwrap()
                .participants_settled,
            0,
            "relay restart cannot reset the persisted remote deadline"
        );
        assert_eq!(attached_remote_calls.load(Ordering::Acquire), remote_count);
        let mut due = ledger.load_work(&attached.work_id).unwrap();
        assert!(due
            .participants
            .iter()
            .all(|p| p.next_remote_observe_unix > ledger::now_unix()));
        // Advance the clock boundary in this owned fixture, not a live Work.
        for p in &mut due.participants {
            p.next_remote_observe_unix = ledger::now_unix();
        }
        ledger.save_work(&due).unwrap();
        let recovered = restarted.process_work(&attached.work_id).unwrap();
        assert_eq!(recovered.participants_settled, 2);
        assert_eq!(recovered.wait_sets_fired, 1);
        let remote_before = attached_remote_calls.load(Ordering::Acquire);
        let (ledger, clean_relay, _) = scenario("missing-dispatch");
        attached.work_id = "work_rl_missing_dispatch_lane".to_owned();
        for (idx, p) in attached.participants.iter_mut().enumerate() {
            p.dispatch_id = Some(format!("lane-terminal-{}", idx + 1));
        }
        ledger.save_work(&attached).unwrap();
        assert_eq!(
            clean_relay
                .process_work(&attached.work_id)
                .unwrap()
                .participants_settled,
            0
        );
        assert_eq!(attached_remote_calls.load(Ordering::Acquire), remote_before);
        assert!(ledger
            .load_work(&attached.work_id)
            .unwrap()
            .participants
            .iter()
            .all(|p| !p.is_terminal()));

        let (ledger, clean_relay, mut handler) = scenario("confirmed-absence");
        let mut missing = attached.clone();
        missing.work_id = "work_rl_confirmed_lane_absence".to_owned();
        missing.delivery_mode = "notify_only".to_owned();
        missing.participants[0].write_workspace = Some(root.join("reserved-workspace"));
        missing.participants[1].state = "dispatching".to_owned();
        missing.participants[1].ref_id.clear();
        ledger.save_work(&missing).unwrap();
        let (wait, err) = handler.call_tool(
            "orch_dispatch",
            &json!({
                "action":"wait_set","call_id":"missing-lane-wait","work_id":missing.work_id,
                "all_of":["W1","W2"],"wake_target":"lead"
            }),
        );
        assert!(!err, "{wait}");
        let before_reads = read_calls.load(Ordering::Acquire);
        let before_sends = send_calls.load(Ordering::Acquire);
        for mode in [8, 9, 10, 11, 11, 7] {
            terminal_mode.store(mode, Ordering::Release);
            let tick = clean_relay.process_work(&missing.work_id).unwrap();
            assert_eq!(tick.participants_settled, 0);
            assert_eq!(tick.wait_sets_fired, 0);
            let persisted = ledger.load_work(&missing.work_id).unwrap();
            assert!(persisted.wait_set.as_ref().unwrap().armed);
            if mode != 7 {
                assert_eq!(persisted.participants[0].state, "running");
                assert_eq!(persisted.participants[1].state, "dispatching");
            } else {
                assert_eq!(persisted.state, "waiting_user");
                assert!(persisted
                    .participants
                    .iter()
                    .all(|p| p.state == "reconciliation_required"));
                assert_eq!(persisted.active_worker_count(), 2);
                assert_eq!(persisted.participants[0].ref_id, "chat-w1");
                assert!(persisted.participants[1].ref_id.is_empty());
                assert_eq!(persisted.account_id, missing.account_id);
                assert_eq!(persisted.project_id, missing.project_id);
                for (p, original) in persisted.participants.iter().zip(&missing.participants) {
                    assert_eq!(p.dispatch_id, original.dispatch_id);
                    assert_eq!(p.write_workspace, original.write_workspace);
                }
            }
        }
        assert!(ledger
            .writer_busy(&root.join("reserved-workspace"))
            .unwrap());
        for _ in 0..3 {
            let tick = RelayEngine::new(ledger.clone(), clean_owners.clone())
                .process_work(&missing.work_id)
                .unwrap();
            assert_eq!(tick.participants_settled, 0);
            assert_eq!(tick.wait_sets_fired, 0);
        }
        let events = ledger.read_events(&missing.work_id, 0, 1000).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "participant.reconciliation_required")
                .count(),
            2
        );
        assert!(!events
            .iter()
            .any(|e| e.kind == "worker.completed" || e.kind == "worker.failed"));
        assert_eq!(
            read_calls.load(Ordering::Acquire),
            before_reads,
            "a malformed or unrelated lane receipt cannot admit a history read"
        );
        assert_eq!(send_calls.load(Ordering::Acquire), before_sends);
        assert_eq!(attached_remote_calls.load(Ordering::Acquire), remote_before);
        let (cancel, err) = handler.call_tool(
            "orch_work",
            &json!({"action":"cancel","call_id":"missing-lane-cancel","work_id":missing.work_id}),
        );
        assert!(!err, "{cancel}");
        clean_relay.process_work(&missing.work_id).unwrap();
        let cancelled = ledger.load_work(&missing.work_id).unwrap();
        assert_eq!(cancelled.state, "cancelling");
        assert!(cancelled.participants.iter().all(|p| !p.is_terminal()));

        // Exercise the actual lost-lane notice producer and failed notification.
        // A pre-upgrade uncertain dispatch fixture then checks cancellation
        // retention and absent-marker escalation without new Front injection.
        let failing_owners = OwnerClient::new(OwnerConfig {
            provider_url: format!("http://{addr}"),
            token_path: Some(root.join("control.token")),
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: None,
            notify_cmd: Some("/bin/false".into()),
        });
        for expected in [
            "cancelling",
            "cancelled",
            "completed",
            "failed",
            "failed_verification",
            "waiting_user",
        ] {
            let (ledger, clean_relay, mut handler) = scenario(&format!("escalation-{expected}"));
            let failing_relay = RelayEngine::new(ledger.clone(), failing_owners.clone());
            let mut notice = missing.clone();
            notice.work_id = format!("work_rl_escalation_{expected}");
            notice.tier = "direct".to_owned();
            notice.lead = None;
            notice.wait_set = None;
            notice.delivery_mode = "inject_and_notify".to_owned();
            notice.participants.truncate(1);
            ledger.save_work(&notice).unwrap();
            terminal_mode.store(12, Ordering::Release);
            let sends_before = send_calls.load(Ordering::Acquire);
            let first = failing_relay.process_work(&notice.work_id).unwrap();
            assert_eq!(first.deliveries_deferred, 1);
            let mut queued = ledger.load_work(&notice.work_id).unwrap();
            assert_eq!(queued.state, "waiting_user");
            assert_eq!(queued.participants[0].state, "reconciliation_required");
            assert_eq!(queued.pending_deliveries.len(), 1);
            let delivery = &mut queued.pending_deliveries[0];
            assert_eq!(
                delivery.delivery_id,
                "dispatch-reconciliation:lane-terminal-1"
            );
            assert_eq!(delivery.target, "front");
            assert_eq!(delivery.attempts, 1);
            assert!(!delivery.notified);
            assert!(delivery.dispatch.is_none());
            assert_eq!(
                delivery.last_error.as_deref(),
                Some("front_notification_failed")
            );
            assert_eq!(send_calls.load(Ordering::Acquire), sends_before);
            if expected == "waiting_user" {
                let mut fresh = queued.clone();
                fresh.work_id = "work_rl_fresh_fallback".to_owned();
                fresh.pending_deliveries[0].next_attempt_unix = 0;
                // This cloned fixture claims an already committed Inbox
                // prefix. Preserve its actual bytes, not a fabricated cursor.
                let (fresh_ledger, fresh_relay, _) = scenario("fresh-fallback");
                let fresh_dir = fresh_ledger.work_dir(&fresh.work_id).unwrap();
                crate::ledger::ensure_private_dir(&fresh_dir).unwrap();
                fs::copy(
                    ledger
                        .work_dir(&queued.work_id)
                        .unwrap()
                        .join("events.jsonl"),
                    fresh_dir.join("events.jsonl"),
                )
                .unwrap();
                fresh_ledger.save_work(&fresh).unwrap();
                assert_eq!(
                    fresh_relay
                        .process_work(&fresh.work_id)
                        .unwrap()
                        .deliveries_sent,
                    1
                );
                let settled = fresh_ledger.load_work(&fresh.work_id).unwrap();
                assert!(settled.pending_deliveries.is_empty());
                assert_eq!(settled.state, "waiting_user");
                assert_eq!(settled.consumed_seq, fresh.consumed_seq);
                assert_eq!(send_calls.load(Ordering::Acquire), sends_before);
            }
            let delivery = &mut queued.pending_deliveries[0];
            let lane = format!("legacy-uncertain-{expected}");
            delivery.notified = true;
            delivery.dispatch = Some(ledger::DeliveryDispatch {
                backend: "chatgpt".to_owned(),
                ref_id: "chat-lead-1".to_owned(),
                profile: None,
                codex_binding: None,
                lane_id: lane.clone(),
            });
            delivery.last_error = Some("delivery_receipt_unconfirmed".to_owned());
            ledger.save_work(&queued).unwrap();
            let cursor = queued.consumed_seq;
            match expected {
                "cancelling" | "cancelled" => {
                    let (cancel, err) = handler.call_tool("orch_work", &json!({
                        "action":"cancel","call_id":format!("escalation-cancel-{expected}"),"work_id":notice.work_id
                    }));
                    assert!(!err, "{cancel}");
                    let pending = ledger.load_work(&notice.work_id).unwrap();
                    assert_eq!(pending.state, "cancelling");
                    assert_eq!(
                        pending.pending_deliveries[0]
                            .dispatch
                            .as_ref()
                            .unwrap()
                            .lane_id,
                        lane
                    );
                    if expected == "cancelled" {
                        terminal_mode.store(3, Ordering::Release);
                    }
                }
                "waiting_user" => {
                    let (resumed, err) = handler.call_tool(
                        "orch_call",
                        &json!({
                            "action":"budget_extend","arguments":{"work_id":notice.work_id}
                        }),
                    );
                    assert!(!err, "{resumed}");
                    assert_eq!(resumed["work_state"], "running");
                }
                // Terminal snapshot with a retained uncertain receipt, as
                // could exist on reentry after a final state was persisted.
                _ => {
                    let mut historical = queued.clone();
                    historical.state = expected.to_owned();
                    historical.participants[0].state = "failed".to_owned();
                    ledger.save_work(&historical).unwrap();
                }
            }
            let reads_before = read_calls.load(Ordering::Acquire);
            let lanes_before = legacy_lane_reads.load(Ordering::Acquire);
            for attempt in 1..=5 {
                let mut due = ledger.load_work(&notice.work_id).unwrap();
                assert_eq!(due.pending_deliveries.len(), 1);
                assert_eq!(
                    due.pending_deliveries[0].dispatch.as_ref().unwrap().lane_id,
                    lane
                );
                assert_eq!(due.pending_deliveries[0].attempts, attempt);
                due.pending_deliveries[0].next_attempt_unix = 0;
                ledger.save_work(&due).unwrap();
                let tick = clean_relay.process_work(&notice.work_id).unwrap();
                assert_eq!(tick.deliveries_deferred, 1);
                let persisted = ledger.load_work(&notice.work_id).unwrap();
                assert_eq!(persisted.consumed_seq, cursor);
                if expected == "waiting_user" && attempt < 5 {
                    assert_eq!(persisted.state, "running");
                } else {
                    assert_eq!(persisted.state, expected);
                }
            }
            let escalated = ledger.load_work(&notice.work_id).unwrap();
            assert!(escalated.pending_deliveries.is_empty());
            assert_eq!(read_calls.load(Ordering::Acquire), reads_before);
            assert_eq!(legacy_lane_reads.load(Ordering::Acquire), lanes_before + 5);
            assert_eq!(send_calls.load(Ordering::Acquire), sends_before);
            clean_relay.process_work(&notice.work_id).unwrap();
            let events = ledger.read_events(&notice.work_id, 0, 1000).unwrap();
            let notices: Vec<_> = events
                .iter()
                .filter(|e| e.kind == "delivery.escalated")
                .collect();
            assert_eq!(notices.len(), 1);
            assert_eq!(
                notices[0].data["delivery_id"],
                "dispatch-reconciliation:lane-terminal-1"
            );
            assert!(notices[0].data["reason"]
                .as_str()
                .unwrap()
                .contains("delivery_receipt_unconfirmed"));
            assert!(!events.iter().any(|e| e.kind == "delivery.front_sent"));
            assert_eq!(send_calls.load(Ordering::Acquire), sends_before);
            if expected != "waiting_user" {
                let (rejected, err) = handler.call_tool(
                    "orch_dispatch",
                    &json!({
                        "action":"wait_set","call_id":format!("escalation-wait-{expected}"),
                        "work_id":notice.work_id,"all_of":["W1"]
                    }),
                );
                assert!(err, "{rejected}");
                assert_eq!(rejected["error"], "work_already_terminal", "{rejected}");
                let (rejected, err) = handler.call_tool("orch_dispatch", &json!({
                    "action":"register_worker","call_id":format!("escalation-worker-{expected}"),
                    "work_id":notice.work_id,"backend":"shell","command":"true"
                }));
                assert!(err, "{rejected}");
                assert_eq!(rejected["error"], "work_already_terminal", "{rejected}");
            }
            let final_work = ledger.load_work(&notice.work_id).unwrap();
            assert_eq!(final_work.state, expected);
            assert_eq!(final_work.participants.len(), 1);
        }

        let ledger = primary_ledger;
        let clean_relay = primary_relay;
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

        // This fixture tests participant cancellation independently of an
        // unrecorded legacy Lead. It has no owned Lead execution.
        // A distinct owned fixture, not a rollback of the terminal
        // participant record while its original settlement still exists.
        let (ledger, clean_relay, _) = scenario("tracked-cancellation");
        tracked_work.work_id = "work_rl_tracked_cancellation".to_owned();
        tracked_work.last_seq = 0;
        tracked_work.consumed_seq = 0;
        tracked_work.lead = None;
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
                            assert!(
                                first.contains("expected_account_id=acc-m")
                                    && first.contains("expected_user_id=u1")
                            );
                            json!({"state":"ok","project_id":"proj-codex","name":"Codex","identity_verified":true,"account_id":"acc-m","user_id":"u1"})
                        } else if first.starts_with("GET /control/projects/proj-codex") {
                            json!({"state":"ok","chats": proj_chats, "next_cursor": "more-p"})
                        } else if first.starts_with("GET /control/projects") {
                            assert!(
                                first.contains("expected_account_id=acc-m")
                                    && first.contains("expected_user_id=u1")
                            );
                            json!({"state":"ok","projects":[{"id":"proj-codex","name":"Codex"}],"next_cursor":null,"identity_verified":true,"account_id":"acc-m","user_id":"u1"})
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
