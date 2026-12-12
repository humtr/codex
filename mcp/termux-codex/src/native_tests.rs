use super::*;
use crate::{CodexMcpServer, McpHandler};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
struct Fixture {
    effects: AtomicUsize,
    files: Mutex<BTreeMap<String, Option<String>>>,
    active: Mutex<BTreeMap<String, String>>,
}

impl Fixture {
    fn path(params: &Map<String, Value>, key: &str) -> String {
        params[key].as_str().unwrap().to_owned()
    }
}

impl Authority for Fixture {
    fn covers(&self, _: Action) -> bool {
        true
    }
    fn admit(
        &self,
        _: Action,
        p: &Map<String, Value>,
        req: &Caller<'_>,
    ) -> Result<(), &'static str> {
        if !req.scope.ends_with(".codex") {
            return Err("wrong synthetic caller scope");
        }
        for k in ["path", "sourcePath", "destinationPath", "cwd"] {
            if let Some(s) = p.get(k).and_then(Value::as_str) {
                if !Path::new(s).starts_with("/fixture")
                    || Path::new(s).starts_with("/fixture/link")
                {
                    return Err("synthetic path outside authorized fixture");
                }
            }
        }
        Ok(())
    }
    fn invoke(
        &self,
        action: Action,
        p: Map<String, Value>,
        req: &Caller<'_>,
    ) -> Result<Value, &'static str> {
        // Synthetic backend only: no filesystem or process syscalls.
        self.admit(action, &p, req)?;
        let mut fs = self.files.lock().unwrap();
        let mut active = self.active.lock().unwrap();
        let record = || self.effects.fetch_add(1, Ordering::Relaxed);
        let path = || Self::path(&p, "path");
        match action {
            Action::CreateDirectory => {
                assert_eq!(p["recursive"], false);
                fs.insert(path(), None);
                record();
            }
            Action::WriteFile => {
                fs.insert(path(), Some(p["dataBase64"].as_str().unwrap().into()));
                record();
            }
            Action::ReadFile => {
                return Ok(
                    json!({"dataBase64":fs.get(&path()).and_then(|d| d.as_ref()).ok_or("synthetic file absent")?}),
                )
            }
            Action::GetMetadata => {
                return Ok(json!({"isFile":fs.get(&path()).is_some_and(Option::is_some)}))
            }
            Action::ReadDirectory => {
                let root = PathBuf::from(path());
                return Ok(json!({"entries":fs.keys().filter_map(|s| {
                    let p=Path::new(s); (p.parent()==Some(root.as_path())).then(|| p.file_name().unwrap().to_string_lossy())
                }).take(65).collect::<Vec<_>>()}));
            }
            Action::Copy => {
                assert_eq!(p["recursive"], false);
                let data = fs
                    .get(&Self::path(&p, "sourcePath"))
                    .cloned()
                    .ok_or("synthetic source absent")?;
                fs.insert(Self::path(&p, "destinationPath"), data);
                record();
            }
            Action::Remove => {
                assert_eq!(p["recursive"], false);
                assert_eq!(p["force"], false);
                fs.remove(&path());
                record();
            }
            Action::Exec => {
                active.insert(
                    p["processId"].as_str().unwrap().into(),
                    req.call_id.unwrap().into(),
                );
                record();
                return Ok(json!({"exitCode":0,"stdout":"fixture","stderr":""}));
            }
            Action::Terminate => {
                let pid = p["processId"].as_str().unwrap();
                if active.get(pid).map(String::as_str) != req.original_call_id {
                    return Err("not an original owned fixture process");
                }
                active.remove(pid);
                record();
            }
        }
        Ok(json!({}))
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("nat-{}-{now}", std::process::id()));
        std::fs::create_dir_all(root.join(".codex")).unwrap();
        Self(root)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn call(s: &mut CodexMcpServer, a: Action, args: Value, id: &str, intent: &str) -> (Value, bool) {
    let payload = if a.mutates() {
        json!({"action":a.name(),"arguments":args,"call_id":id,"intent":intent})
    } else {
        json!({"action":a.name(),"arguments":args})
    };
    s.call_tool(a.route(), &payload)
}

#[test]
fn native_candidate_routes_all_nine_only_with_injected_fixture_authority() {
    let d = Scratch::new();
    let f = Arc::new(Fixture::default());
    let mut s = CodexMcpServer::for_test(d.0.clone(), d.0.clone(), d.0.join("receipts"));
    assert_eq!(s.tools().len(), 5);
    assert_eq!(s.call_tool("codex_catalog", &json!({})).0["count"], 10);
    let denied = call(
        &mut s,
        Action::WriteFile,
        json!({"path":"/fixture/a","dataBase64":"eA=="}),
        "w",
        "fresh",
    );
    assert_eq!(denied.0["error"], "codex_native_not_qualified");
    assert!(!d.0.join("receipts").exists());
    s.native = Candidate::fixture(Arc::clone(&f) as Arc<dyn Authority>);
    let tools = s.tools();
    assert_eq!(tools.len(), 6);
    assert!(tools[..5]
        .iter()
        .all(|t| t.to_mcp_json()["annotations"]["readOnlyHint"] == true));
    let meta = tools[5].to_mcp_json();
    assert_eq!(meta["name"], "codex_mutate");
    assert_eq!(meta["annotations"]["readOnlyHint"], true);
    assert_eq!(meta["annotations"]["destructiveHint"], false);
    assert_eq!(meta["annotations"]["openWorldHint"], false);
    assert_eq!(meta["annotations"]["idempotentHint"], false);
    let catalog = s.call_tool("codex_catalog", &json!({})).0;
    let actions = catalog["actions"].as_array().unwrap();
    assert_eq!(catalog["count"], 19);
    assert_eq!(actions.iter().filter(|x| x["kind"] == "native").count(), 9);
    for action in ACTIONS {
        assert!(actions
            .iter()
            .any(|d| d["action"] == action.name() && d["tool"] == action.route()));
    }
    for (a, p, id) in [
        (Action::CreateDirectory, json!({"path":"/fixture"}), "mkdir"),
        (
            Action::WriteFile,
            json!({"path":"/fixture/a","dataBase64":"eA=="}),
            "write",
        ),
        (Action::ReadFile, json!({"path":"/fixture/a"}), ""),
        (Action::GetMetadata, json!({"path":"/fixture/a"}), ""),
        (Action::ReadDirectory, json!({"path":"/fixture"}), ""),
        (
            Action::Copy,
            json!({"sourcePath":"/fixture/a","destinationPath":"/fixture/b"}),
            "copy",
        ),
        (Action::Remove, json!({"path":"/fixture/b"}), "remove"),
    ] {
        let (result, is_err) = call(&mut s, a, p, id, "fresh");
        assert!(!is_err, "{result}");
        assert_eq!(result["state"], "ok");
    }
    let exe = json!({"command":["fixture-fixed-output"],"processId":"p","cwd":"/fixture","timeoutMs":12000,"outputBytesCap":64});
    let wire = call(&mut s, Action::Exec, exe.clone(), "exec", "fresh").0;
    assert_eq!(wire["data"]["stdout"], "fixture");
    let replay = call(&mut s, Action::Exec, exe, "exec", "recovery").0;
    assert_eq!(replay["data"]["stdout"], "fixture");
    let cancel=s.call_tool(TOOL,&json!({"action":Action::Terminate.name(),"arguments":{"processId":"p"},"original_call_id":"exec","call_id":"cancel","intent":"fresh"})).0;
    assert_eq!(cancel["quiescence"], "unverified");
    assert_eq!(f.effects.load(Ordering::Relaxed), 6);
}

#[test]
fn synthetic_admission_fails_before_effect_and_recovery_miss_never_executes() {
    let d = Scratch::new();
    let f = Arc::new(Fixture::default());
    let mut s = CodexMcpServer::for_test(d.0.clone(), d.0.clone(), d.0.join("receipts"));
    s.native = Candidate::fixture(Arc::clone(&f) as Arc<dyn Authority>);
    for dst in ["/outside/a", "/fixture/../outside/a", "/fixture/link/a"] {
        assert!(
            call(
                &mut s,
                Action::Copy,
                json!({"sourcePath":"/fixture/a","destinationPath":dst}),
                "deny",
                "fresh"
            )
            .1
        );
    }
    assert!(
        call(
            &mut s,
            Action::Copy,
            json!({"sourcePath":"/outside/a","destinationPath":"/fixture/a"}),
            "deny",
            "fresh"
        )
        .1
    );
    assert!(
        call(
            &mut s,
            Action::Remove,
            json!({"path":"/fixture/a","force":true}),
            "deny",
            "fresh"
        )
        .1
    );
    let big = "AAAA".repeat(MAX_NATIVE_BYTES.div_ceil(3));
    assert!(
        call(
            &mut s,
            Action::WriteFile,
            json!({"path":"/fixture/a","dataBase64":big}),
            "deny",
            "fresh"
        )
        .1
    );
    let wrong = s.call_tool(
        "codex_call",
        &json!({"action":"fs/writeFile","arguments":{"path":"/fixture/a","dataBase64":"eA=="}}),
    );
    assert_eq!(wrong.0["error"], "codex_native_route_denied");
    assert!(!d.0.join("receipts").exists());
    let v = call(
        &mut s,
        Action::WriteFile,
        json!({"path":"/fixture/a","dataBase64":"eA=="}),
        "missing",
        "recovery",
    )
    .0;
    assert_eq!(v["error"], "recovery_receipt_missing");
    assert_eq!(f.effects.load(Ordering::Relaxed), 0);
    assert!(f.files.lock().unwrap().is_empty());
}

#[test]
fn default_operator_env_enables_daemon_native_and_curated_closes_without_receipts() {
    let d = Scratch::new();
    let scope = d.0.join(".codex");
    let default_cand = Candidate::from_operator_env(None, scope.clone(), d.0.clone()).unwrap();
    assert!(default_cand.has_effects());
    assert_eq!(default_cand.catalog_entries().count(), 9);
    for action in ACTIONS {
        assert!(
            default_cand.authority(action).is_some(),
            "{}",
            action.name()
        );
    }

    let curated =
        Candidate::from_operator_env(Some(Mode::ProdCurated), scope.clone(), d.0.clone()).unwrap();
    assert!(!curated.has_effects());
    assert_eq!(curated.catalog_entries().count(), 0);

    let full = Candidate::from_operator_env(Some(Mode::CandidateFull), scope, d.0.clone()).unwrap();
    assert!(full.has_effects());
    assert_eq!(full.catalog_entries().count(), 9);

    let mut s = CodexMcpServer::for_test(d.0.clone(), d.0.clone(), d.0.join("receipts"));
    s.native = default_cand;
    let tools = s.tools();
    assert_eq!(tools.len(), 6);
    assert!(tools
        .iter()
        .all(|t| t.to_mcp_json()["annotations"]["readOnlyHint"] == true));
    // Daemon not running: denied before acquiring any receipt.
    let (denied, is_err) = call(
        &mut s,
        Action::WriteFile,
        json!({"path":"/tmp/test","dataBase64":"eA=="}),
        "no-daemon",
        "fresh",
    );
    assert!(is_err);
    assert_eq!(denied["error"], "codex_native_authority_denied");
    assert!(!d.0.join("receipts").exists());
    // Terminate without active owned exec is denied before acquiring any receipt.
    let (term_denied, is_err) = s.call_tool(
        TOOL,
        &json!({
            "action": "command/exec/terminate",
            "arguments": {"processId": "p-missing"},
            "call_id": "term-no-owner",
            "original_call_id": "exec-missing",
            "intent": "fresh"
        }),
    );
    assert!(is_err);
    assert_eq!(term_denied["error"], "codex_native_authority_denied");
    assert!(!d.0.join("receipts").exists());
}

#[test]
#[ignore = "needs the verified private 0.177.3 FD35 daemon and exact benign fixture"]
fn native_mcp_fixture_to_real_01773_fd35_daemon() {
    use codex_daemon_client::{DaemonClient, OwnedCommandChannel};
    use std::fs;
    use std::os::unix::fs::DirBuilderExt;
    use std::time::{Duration, Instant};

    const EXEC: &str = "fixed-group-01773";
    const PROCESS: &str = "termuxcodex-fixed-group-01773";
    const CANCEL: &str = "fixed-cancel-01773";
    const B64: &str = "QVNUUkExNzUARlP/Cg==";

    struct RealFixture {
        scope: PathBuf,
        tmp: PathBuf,
        allowed: Vec<(Action, Option<&'static str>, Map<String, Value>)>,
        large: PathBuf,
        owner: OwnedCommandChannel,
        calls: Mutex<Vec<(Action, Map<String, Value>)>>,
    }
    impl Authority for RealFixture {
        fn covers(&self, _: Action) -> bool {
            true
        }
        fn admit(
            &self,
            a: Action,
            p: &Map<String, Value>,
            caller: &Caller<'_>,
        ) -> Result<(), &'static str> {
            if caller.scope != self.scope
                || caller.original_call_id != (a == Action::Terminate).then_some(EXEC)
            {
                return Err("not the isolated fixture identity or original command");
            }
            if !self
                .allowed
                .iter()
                .any(|(op, id, params)| *op == a && *id == caller.call_id && params == p)
            {
                return Err("not an exact authorized scratch operation");
            }
            if a == Action::ReadFile
                && p["path"].as_str().map(Path::new) == Some(&self.large)
                && fs::symlink_metadata(&self.large)
                    .is_ok_and(|m| m.file_type().is_file() && m.len() > MAX_NATIVE_BYTES as u64)
            {
                return Err("owned synthetic file exceeds pre-upstream read budget");
            }
            Ok(())
        }
        fn invoke(
            &self,
            a: Action,
            p: Map<String, Value>,
            caller: &Caller<'_>,
        ) -> Result<Value, &'static str> {
            self.admit(a, &p, caller)?;
            self.calls.lock().unwrap().push((a, p.clone()));
            let params = Value::Object(p);
            match a {
                Action::Exec => self
                    .owner
                    .exec(params, Duration::from_secs(14))
                    .map_err(|_| "fixture exec failed"),
                Action::Terminate => self
                    .owner
                    .terminate(params, Duration::from_secs(5))
                    .map_err(|_| "fixture terminate failed"),
                _ => {
                    let mut c = DaemonClient::connect(
                        &self.scope,
                        &self.tmp,
                        Duration::from_secs(5),
                        "isolated-native-fs",
                        "0.1",
                    )
                    .map_err(|_| "fixture connect failed")?;
                    let result = c.call(a.name(), params);
                    c.close();
                    result.map_err(|e| {
                        eprintln!("actual_01773_daemon_fixture_fs_rejected {}: {e}", a.name());
                        "fixture filesystem action failed"
                    })
                }
            }
        }
    }

    fn response(action: Action, began: Instant, result: (Value, bool)) -> Value {
        let (value, err) = result;
        assert!(!err, "{}: {value}", action.name());
        assert_eq!(value["state"], "ok");
        println!(
            "actual_01773_mcp {} {}ms {}",
            action.name(),
            began.elapsed().as_millis(),
            value
        );
        value
    }

    fn task_stat(pid: u32) -> Option<(String, u32, u32)> {
        let content = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields: Vec<_> = content
            .rsplit_once(") ")?
            .1
            .split_ascii_whitespace()
            .collect();
        Some((
            fields.first()?.to_string(),
            fields.get(1)?.parse().ok()?,
            fields.get(2)?.parse().ok()?,
        ))
    }

    let path_env = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let fixture = path_env("TERMUX_CODEX_TEST_FIXTURE_ROOT")
        .canonicalize()
        .unwrap();
    let scoped = path_env("TERMUX_CODEX_TEST_DAEMON_HOME")
        .canonicalize()
        .unwrap();
    let tmp = path_env("TERMUX_CODEX_TEST_DAEMON_TMP")
        .canonicalize()
        .unwrap();
    let shell = path_env("TERMUX_CODEX_TEST_SHELL");
    let helper = path_env("TERMUX_CODEX_TEST_SLEEP_GROUP");
    let fixed_sleep = fixture.join("work/mcp-integrated/sleep");
    assert_eq!(scoped, fixture.join("ch"));
    assert_eq!(tmp, fixture.join("tmp"));
    // Bind the fixture to a real 0.177.3 process, not to a version in a directory name.
    // Connect only after the fixture owner, runtime and socket directory are verified.
    let process: u32 = std::env::var("TERMUX_CODEX_TEST_DAEMON_PID")
        .expect("TERMUX_CODEX_TEST_DAEMON_PID")
        .parse()
        .expect("positive daemon PID");
    assert!(process > 1);
    let proc = PathBuf::from(format!("/proc/{process}"));
    let runtime = path_env("TERMUX_CODEX_TEST_DAEMON_EXE")
        .canonicalize()
        .unwrap();
    assert!(runtime.starts_with(&fixture));
    assert_eq!(fs::read_link(proc.join("exe")).unwrap(), runtime);
    assert_eq!(fs::read_link(proc.join("fd/35")).unwrap(), tmp);
    assert_eq!(fs::read_link(proc.join("cwd")).unwrap(), fixture);
    let exe = proc.join("exe");
    let sum = std::process::Command::new("sha256sum")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        sum.status.success(),
        "failed to fingerprint daemon executable"
    );
    let expected =
        std::env::var("TERMUX_CODEX_TEST_DAEMON_SHA256").expect("TERMUX_CODEX_TEST_DAEMON_SHA256");
    assert_eq!(
        expected,
        "22aad68fd7702ab9da14f33d0f816bdab223794a744e8fab1a06637a660bbb6b"
    );
    assert!(expected.bytes().all(|c| c.is_ascii_hexdigit()));
    let sha256 = String::from_utf8(sum.stdout).unwrap();
    assert_eq!(sha256.split_whitespace().next(), Some(expected.as_str()));
    let rendezvous = codex_daemon_client::discover_control_socket(&scoped, &tmp)
        .expect("the private FD35 control socket");
    assert!(rendezvous.connect_path.starts_with("/proc/self/fd/"));
    println!(
        "actual_01773_binding pid={process} runtime_sha256={expected} FD35={}",
        tmp.display()
    );
    assert_eq!(shell, fixture.join("prefix/bin/sh"));
    assert!(shell.canonicalize().unwrap().starts_with(&fixture));
    assert_eq!(helper, fixture.join("work/mcp-integrated/sleep-group.sh"));
    assert_eq!(helper.canonicalize().unwrap(), helper);
    assert_eq!(fixed_sleep.canonicalize().unwrap(), fixed_sleep);
    // Pin the complete helper, including its owner-local fixed sleeper.
    let fixed_sleep_str = fixed_sleep.to_str().unwrap();
    assert!(fixed_sleep_str
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'.' | b'_' | b'-')));
    let expected_helper = format!(
        r#"set -eu
test "$#" -eq 0
set -C
"{fixed_sleep_str}" 30 &
child=$!
printf '%s %s\n' "$$" "$child" > ./sleep-group.ready
wait "$child"
"#
    );
    assert_eq!(fs::read(&helper).unwrap(), expected_helper.into_bytes());
    assert_eq!(
        mcp_kit::sha256_hex(&fs::read(&fixed_sleep).unwrap()),
        "5ab33aa77423f3668127449fc421ec32385aa5fee02eea27890acfd268daadf2"
    );
    assert_eq!(
        std::env::var_os("CODEX_HOME").as_deref(),
        Some(scoped.as_os_str())
    );

    let store = Scratch::new();
    let work = fixture.join(format!("candidate-actual-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&work).unwrap();
    let work_cleanup = Scratch(work.clone());
    let sub = work.join("fs");
    let file = sub.join("source");
    let copy = sub.join("copy");
    let large = work.join("owned-2mib");
    let unadmitted = work.join("intentionally-unadmitted");
    const LARGE_SIZE: usize = 2 * 1024 * 1024;
    fs::write(&large, vec![0; LARGE_SIZE]).unwrap();
    let long = json!({"command":[shell,helper],"cwd":work,
        "processId":PROCESS,"timeoutMs":32000,"outputBytesCap":128});
    let term = json!({"processId":PROCESS});
    let remove_nonempty = json!({"path":sub});
    let w = json!({"path":file,"dataBase64":B64});
    let cp = json!({"sourcePath":file,"destinationPath":copy});
    let file_steps = [
        (
            Action::CreateDirectory,
            Some("mkdir-01773"),
            json!({"path":sub}),
        ),
        (Action::WriteFile, Some("write-01773"), w.clone()),
        (Action::GetMetadata, None, json!({"path":file})),
        (Action::ReadDirectory, None, json!({"path":sub})),
        (Action::ReadFile, None, json!({"path":file})),
        (Action::Copy, Some("copy-01773"), cp.clone()),
        (Action::Remove, Some("remove-01773"), json!({"path":copy})),
    ];
    let mut allowed: Vec<_> = file_steps
        .iter()
        .map(|(a, id, p)| (*a, *id, a.check(p).unwrap()))
        .collect();
    for (a, id, p) in [
        (Action::ReadFile, None, json!({"path":large})),
        (
            Action::Remove,
            Some("deny-nonempty-01773"),
            remove_nonempty.clone(),
        ),
        (Action::Exec, Some(EXEC), long.clone()),
        (Action::Terminate, Some(CANCEL), term.clone()),
    ] {
        allowed.push((a, id, a.check(&p).unwrap()));
    }
    let daemon = DaemonClient::connect(
        &scoped,
        &tmp,
        Duration::from_secs(5),
        "isolated-native-owner",
        "0.1",
    )
    .unwrap();
    let backend = Arc::new(RealFixture {
        scope: scoped,
        tmp: tmp.clone(),
        allowed,
        large: large.clone(),
        owner: OwnedCommandChannel::start(daemon).unwrap(),
        calls: Mutex::new(Vec::new()),
    });
    let make_server = || {
        let mut s =
            CodexMcpServer::for_test(store.0.clone(), tmp.clone(), store.0.join("receipts"));
        s.native = Candidate::fixture(Arc::clone(&backend) as Arc<dyn Authority>);
        s
    };
    let mut server = make_server();
    assert_eq!(server.call_tool("codex_catalog", &json!({})).0["count"], 19);
    assert_eq!(server.tools().len(), 6);

    // Denials never reach invoke(), never inspect the intentionally unadmitted
    // path, and only read local input length or the owned large-file stat.
    let wrong_route = server.call_tool(
        "codex_call",
        &json!({"action":"fs/writeFile","arguments":w,"call_id":"blocked","intent":"fresh"}),
    );
    assert!(wrong_route.1);
    assert_eq!(wrong_route.0["error"], "codex_native_route_denied");
    let read = call(
        &mut server,
        Action::ReadFile,
        json!({"path":unadmitted}),
        "",
        "",
    );
    assert!(read.1);
    assert_eq!(read.0["error"], "codex_native_authority_denied");
    for pairs in [
        json!({"sourcePath":file,"destinationPath":unadmitted}),
        json!({"sourcePath":unadmitted,"destinationPath":copy}),
    ] {
        let result = call(&mut server, Action::Copy, pairs, "copy-01773", "fresh");
        assert!(result.1);
        assert_eq!(result.0["error"], "codex_native_authority_denied");
    }
    let big = "A".repeat(LARGE_SIZE / 3 * 4 + 3) + "=";
    let blocked = call(
        &mut server,
        Action::WriteFile,
        json!({"path":file,"dataBase64":big}),
        "write-01773",
        "fresh",
    );
    assert!(blocked.1);
    assert_eq!(blocked.0["error"], "codex_native_arguments_invalid");
    let blocked = call(&mut server, Action::ReadFile, json!({"path":large}), "", "");
    assert!(blocked.1);
    assert_eq!(blocked.0["error"], "codex_native_authority_denied");
    assert!(blocked
        .0
        .to_string()
        .contains("exceeds pre-upstream read budget"));
    assert!(backend.calls.lock().unwrap().is_empty());
    assert!(!store.0.join("receipts").exists());
    println!(
        "actual_01773_pre_upstream blocked_checks=6 calls=0 receipts=0 large_bytes={LARGE_SIZE}"
    );

    for (op, id, arguments) in file_steps {
        if op == Action::Remove {
            // Missing flags are false on the wire. Asking the real daemon
            // to remove this nonempty, fixture-owned dir must not remove it.
            let rc = call(
                &mut server,
                Action::Remove,
                remove_nonempty.clone(),
                "deny-nonempty-01773",
                "fresh",
            );
            assert!(rc.1);
            assert_eq!(rc.0["error"], "codex_native_delivery_unknown");
            assert!(file.is_file() && copy.is_file());
            println!(
                "actual_01773_remove_default nonempty_directory_unchanged=true response={}",
                rc.0
            );
        }
        let began = Instant::now();
        let result = response(
            op,
            began,
            call(
                &mut server,
                op,
                arguments.clone(),
                id.unwrap_or(""),
                "fresh",
            ),
        );
        match op {
            Action::GetMetadata => assert_eq!(result["data"]["sizeBytes"], 13),
            Action::ReadDirectory => {
                let entries = result["data"]["entries"].as_array().unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0]["fileName"], "source");
            }
            Action::ReadFile => assert_eq!(result["data"]["dataBase64"], B64),
            Action::Copy => {
                let original = mcp_kit::sha256_hex(&fs::read(&file).unwrap());
                let copied = mcp_kit::sha256_hex(&fs::read(&copy).unwrap());
                assert_eq!(original, copied);
                assert_eq!(
                    copied,
                    "638223eb6eabcdad04dc30ee198d06f6305233af8a655b9b0c8e3ed95832ed27"
                );
                println!("actual_01773_copy sha256={copied}");
            }
            Action::Remove => assert!(!copy.exists() && file.is_file()),
            _ => {}
        }
        if matches!(op, Action::WriteFile | Action::Copy) {
            let before = backend.calls.lock().unwrap().len();
            let replay = call(&mut server, op, arguments, id.unwrap(), "recovery");
            assert!(!replay.1);
            assert_eq!(replay.0["replayed_from_receipt"], true);
            assert_eq!(backend.calls.lock().unwrap().len(), before);
            println!("actual_01773_recovery {} forwarded_delta=0", op.name());
        }
    }

    std::thread::scope(|threads| {
        let execution = threads.spawn(|| {
            let mut origin = make_server();
            let began = Instant::now();
            response(
                Action::Exec,
                began,
                call(&mut origin, Action::Exec, long.clone(), EXEC, "fresh"),
            )
        });
        let marker = work.join("sleep-group.ready");
        let deadline = Instant::now() + Duration::from_secs(5);
        let (leader, child) = loop {
            let pids = fs::read_to_string(&marker).ok().map(|line| {
                line.split_ascii_whitespace()
                    .filter_map(|p| p.parse::<u32>().ok())
                    .collect::<Vec<_>>()
            });
            if let Some(p) = pids {
                if p.len() == 2 && p[0] > 1 && p[1] > 1 && p[0] != p[1] {
                    break (p[0], p[1]);
                }
            }
            assert!(
                Instant::now() < deadline,
                "fixture never reported both owned tasks"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let (_, _, leader_group) = task_stat(leader).unwrap();
        let (_, child_parent, child_group) = task_stat(child).unwrap();
        assert_eq!(
            (leader_group, child_parent, child_group),
            (leader, leader, leader)
        );
        // The original test-owned process ID is not an entitlement on another connection.
        let mut other = DaemonClient::connect(
            &backend.scope,
            &backend.tmp,
            Duration::from_secs(5),
            "isolated-non-owner",
            "0.1",
        )
        .unwrap();
        let wrong_owner = other
            .call(Action::Terminate.name(), term.clone())
            .expect_err("a different daemon connection must not own the active process ID");
        other.close();
        assert!(task_stat(leader).is_some() && task_stat(child).is_some());
        println!("actual_01773_nonowner_termination_rejected {wrong_owner}");

        let began = Instant::now();
        let ack = response(
            Action::Terminate,
            began,
            server.call_tool(
                TOOL,
                &json!({"action":Action::Terminate.name(),"arguments":term,
                "original_call_id":EXEC,"call_id":CANCEL,"intent":"fresh"}),
            ),
        );
        assert_eq!(ack["data"], json!({}));
        assert_eq!(ack["quiescence"], "unverified");
        let exit = execution.join().unwrap();
        assert_eq!(exit["data"]["exitCode"], 137);
        let before_recovery = backend.calls.lock().unwrap().len();
        let recovered = call(&mut server, Action::Exec, long.clone(), EXEC, "recovery");
        assert!(!recovered.1);
        assert_eq!(recovered.0["replayed_from_receipt"], true);
        assert_eq!(recovered.0["data"], exit["data"]);
        assert_eq!(backend.calls.lock().unwrap().len(), before_recovery);
        println!("actual_01773_command_receipt starts=1 re_exec=0 original_data_equal=true");
        let check = Instant::now() + Duration::from_secs(2);
        loop {
            let residual = [leader, child]
                .into_iter()
                .filter(|&pid| task_stat(pid).is_some())
                .count();
            if residual == 0 {
                println!("actual_01773_group_termination origin_ack_then_exit=137 fixture_group_residual=0 including_zombies=true after_ack_ms={}", began.elapsed().as_millis());
                break;
            }
            assert!(
                Instant::now() < check,
                "owned processes still in /proc: {residual}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    let forwarded = backend.calls.lock().unwrap();
    assert_eq!(forwarded.len(), 10); // 9 methods + one refused nonempty remove.
    for op in ACTIONS {
        assert!(forwarded.iter().any(|(name, _)| *name == op));
    }
    for (_, params) in forwarded.iter().filter(|(name, _)| *name == Action::Remove) {
        assert_eq!(params["recursive"], false);
        assert_eq!(params["force"], false);
    }
    drop(forwarded);
    drop(work_cleanup);
    assert!(!work.exists());
    println!("actual_01773_mcp distinct_native_methods=9 forwarded=10 recovery_reissued=0 model_turns=0 data_workspace_removed=true");
}
