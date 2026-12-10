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
    assert_eq!(meta["annotations"]["readOnlyHint"], false);
    assert_eq!(meta["annotations"]["destructiveHint"], true);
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
#[ignore = "requires explicit isolated 0.175.0 daemon fixture, never a deployed daemon"]
fn native_mcp_fixture_to_real_0175_fd35_daemon() {
    use codex_daemon_client::{DaemonClient, OwnedCommandChannel};
    use std::time::{Duration, Instant};

    struct RealFixture {
        scope: PathBuf,
        tmp: PathBuf,
        read: PathBuf,
        expected_exec: Map<String, Value>,
        owner: OwnedCommandChannel,
        calls: AtomicUsize,
    }
    impl Authority for RealFixture {
        fn covers(&self, a: Action) -> bool {
            matches!(a, Action::ReadFile | Action::Exec)
        }
        fn admit(
            &self,
            a: Action,
            p: &Map<String, Value>,
            caller: &Caller<'_>,
        ) -> Result<(), &'static str> {
            if caller.scope != self.scope || caller.original_call_id.is_some() {
                return Err("not the isolated fixture identity");
            }
            match a {
                Action::ReadFile
                    if p["path"].as_str().map(Path::new) == Some(self.read.as_path())
                        && caller.call_id.is_none()
                        && std::fs::symlink_metadata(&self.read)
                            .is_ok_and(|m| m.file_type().is_file() && m.len() == 13) =>
                {
                    Ok(())
                }
                Action::Exec
                    if p == &self.expected_exec && caller.call_id == Some("fixed-0175-exec") =>
                {
                    Ok(())
                }
                _ => Err("not an exact authorized scratch operation"),
            }
        }
        fn invoke(
            &self,
            a: Action,
            p: Map<String, Value>,
            caller: &Caller<'_>,
        ) -> Result<Value, &'static str> {
            self.admit(a, &p, caller)?;
            self.calls.fetch_add(1, Ordering::Relaxed);
            match a {
                Action::ReadFile => {
                    let mut c = DaemonClient::connect(
                        &self.scope,
                        &self.tmp,
                        Duration::from_secs(5),
                        "isolated-native-read",
                        "0.1",
                    )
                    .map_err(|_| "fixture connect failed")?;
                    let result = c
                        .call(a.name(), Value::Object(p))
                        .map_err(|_| "fixture read failed");
                    c.close();
                    result
                }
                Action::Exec => self
                    .owner
                    .exec(Value::Object(p), Duration::from_secs(7))
                    .map_err(|_| "fixture exec failed"),
                _ => Err("not implemented by fixture authority"),
            }
        }
    }
    // Ordinary binaries never compile this authority. This explicitly selected
    // test runs only against a scratch daemon and owns the scratch file itself.
    let fixture = PathBuf::from(
        std::env::var_os("TERMUX_CODEX_TEST_FIXTURE_ROOT").expect("explicit scratch fixture"),
    );
    let scoped = PathBuf::from(
        std::env::var_os("TERMUX_CODEX_TEST_DAEMON_HOME").expect("explicit scratch daemon home"),
    );
    let tmp = PathBuf::from(
        std::env::var_os("TERMUX_CODEX_TEST_DAEMON_TMP").expect("explicit scratch daemon TMPDIR"),
    );
    let printf = PathBuf::from(
        std::env::var_os("TERMUX_CODEX_TEST_PRINTF").expect("explicit scratch fixture printf"),
    );
    let fixture = fixture.canonicalize().unwrap();
    assert!(scoped.canonicalize().unwrap().starts_with(&fixture));
    assert!(printf.canonicalize().unwrap().starts_with(&fixture));
    assert!(fixture
        .components()
        .any(|c| matches!(c,Component::Normal(n) if n.to_string_lossy().starts_with("r175."))));
    assert_eq!(
        std::env::var_os("CODEX_HOME").as_deref(),
        Some(scoped.as_os_str())
    );
    let root = Scratch::new();
    let work = fixture.join(format!("candidate-actual-{}", std::process::id()));
    std::fs::create_dir(&work).unwrap();
    let cleanup = Scratch(work);
    let file = cleanup.0.join("only-owned-file");
    std::fs::write(&file, b"ASTRA175\x00FS\xff\n").unwrap();
    let params = json!({"command":[printf,"r175-integrated"],"cwd":cleanup.0,
        "processId":"termuxcodex-fixed-0175","timeoutMs":1500,"outputBytesCap":128});
    let c = DaemonClient::connect(
        &scoped,
        &tmp,
        Duration::from_secs(5),
        "isolated-native-exec",
        "0.1",
    )
    .unwrap();
    let backend = Arc::new(RealFixture {
        scope: scoped,
        tmp: tmp.clone(),
        read: file.clone(),
        expected_exec: params.as_object().unwrap().clone(),
        owner: OwnedCommandChannel::start(c).unwrap(),
        calls: AtomicUsize::new(0),
    });
    let mut server = CodexMcpServer::for_test(root.0.clone(), tmp, root.0.join("receipts"));
    server.native = Candidate::fixture(Arc::clone(&backend) as Arc<dyn Authority>);
    let catalog = server.call_tool("codex_catalog", &json!({})).0;
    assert_eq!(catalog["count"], 12);
    assert_eq!(server.tools().len(), 6);
    let began = Instant::now();
    let (read, err) = call(&mut server, Action::ReadFile, json!({"path":file}), "", "");
    assert!(!err, "{read}");
    assert_eq!(read["data"]["dataBase64"], "QVNUUkExNzUARlP/Cg==");
    println!(
        "actual_0175_mcp_fs_read {}ms {}",
        began.elapsed().as_millis(),
        read
    );
    let began = Instant::now();
    let (exe, err) = call(
        &mut server,
        Action::Exec,
        params.clone(),
        "fixed-0175-exec",
        "fresh",
    );
    assert!(!err, "{exe}");
    assert_eq!(
        exe["data"],
        json!({"exitCode":0,"stdout":"r175-integrated","stderr":""})
    );
    println!(
        "actual_0175_mcp_exec {}ms {}",
        began.elapsed().as_millis(),
        exe
    );
    let (recovered, err) = call(
        &mut server,
        Action::Exec,
        params.clone(),
        "fixed-0175-exec",
        "recovery",
    );
    assert!(!err, "{recovered}");
    assert_eq!(recovered["replayed_from_receipt"], true);
    let mut wrong = params;
    wrong["command"][1] = json!("not-affirmed-fixture");
    assert!(call(&mut server, Action::Exec, wrong, "fixed-0175-exec", "fresh").1);
    assert_eq!(backend.calls.load(Ordering::Relaxed), 2);
    println!("actual_0175_mcp_native_calls=2 recovery_new_calls=0 model_turns=0");
}
