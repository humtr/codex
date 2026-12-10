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
