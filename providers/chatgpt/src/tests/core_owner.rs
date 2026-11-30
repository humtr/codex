//! One exact official-owner transport for persistent-source fixtures. This
//! runs on its own thread because capture/import also call the sync client.
use axum::extract::ws::{Message, WebSocketUpgrade};
use codex_daemon_client::{CodexAuthEvidence, CodexBinding, CodexRoute};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub(super) struct CoreOwnerFixture {
    binding: CodexBinding,
    threads: Arc<Mutex<BTreeMap<String, Value>>>,
    account: Arc<Mutex<Value>>,
    reads: Arc<AtomicUsize>,
    violations: Arc<Mutex<Vec<String>>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl CoreOwnerFixture {
    pub(super) fn new(home: &Path) -> Self {
        assert_eq!(home.canonicalize().unwrap(), home);
        let socket = home.join("core-owner.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let threads = Arc::new(Mutex::new(BTreeMap::<String, Value>::new()));
        let account = Arc::new(Mutex::new(
            json!({"requiresOpenaiAuth":true,"account":null}),
        ));
        let reads = Arc::new(AtomicUsize::new(0));
        let violations = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new().route(
            "/",
            axum::routing::get({
                let home = home.to_owned();
                let threads = threads.clone();
                let account = account.clone();
                let reads = reads.clone();
                let violations = violations.clone();
                move |ws: WebSocketUpgrade| {
                    let home = home.clone();
                    let threads = threads.clone();
                    let account = account.clone();
                    let reads = reads.clone();
                    let violations = violations.clone();
                    async move {
                        ws.on_upgrade(move |mut socket| async move {
                            while let Some(Ok(Message::Text(message))) = socket.recv().await {
                                let request: Value = serde_json::from_str(message.as_str()).unwrap();
                                let method = request["method"].as_str().unwrap_or("");
                                if method == "initialized" {
                                    continue;
                                }
                                let result = match method {
                                    "initialize" => Some(json!({"codexHome":home,"userAgent":"fixture"})),
                                    "account/read" if request["params"] == json!({"refreshToken":false}) => {
                                        Some(account.lock().unwrap().clone())
                                    }
                                    "thread/read" if request["params"]["includeTurns"] == false => {
                                        reads.fetch_add(1, Ordering::SeqCst);
                                        request["params"]["threadId"].as_str().and_then(|id| {
                                            threads.lock().unwrap().get(id).cloned()
                                        }).map(|thread| json!({"thread":thread}))
                                    }
                                    other => {
                                        violations.lock().unwrap().push(format!("unexpected fixture RPC {other}"));
                                        None
                                    }
                                };
                                let reply = match result {
                                    Some(result) => json!({"id":request["id"],"result":result}),
                                    None => json!({"id":request["id"],"error":{"code":-32600,"message":"exact fixture thread unavailable"}}),
                                };
                                if socket.send(Message::Text(reply.to_string().into())).await.is_err() {
                                    break;
                                }
                            }
                        })
                    }
                }
            }),
        );
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let worker = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
                    tokio::select! {
                        result = async { axum::serve(listener, app).await } => result.unwrap(),
                        _ = stopped => {},
                    }
                });
        });
        Self {
            binding: CodexBinding {
                route: CodexRoute::Socket { path: socket },
                reported_home: home.to_owned(),
                auth: CodexAuthEvidence {
                    requires_openai_auth: true,
                    account_type: None,
                    user_id: None,
                },
            },
            threads,
            account,
            reads,
            violations,
            stop: Some(stop),
            worker: Some(worker),
        }
    }

    pub(super) fn binding(&self) -> CodexBinding {
        self.binding.clone()
    }

    pub(super) fn set_thread(&self, id: &str, path: &Path, provider: &str) {
        assert!(path.is_absolute());
        self.threads.lock().unwrap().insert(
            id.to_owned(),
            json!({"id":id,"status":{"type":"notLoaded"},"modelProvider":provider,"path":path}),
        );
    }
}

#[test]
fn source_metadata_observation_never_grants_an_execution_client_or_changes_owner() {
    use std::time::Duration;
    let home = std::env::temp_dir().join(format!(
        "core-owner-{}",
        crate::config::random_hex(6).unwrap()
    ));
    crate::config::ensure_private_dir(&home).unwrap();
    let home = home.canonicalize().unwrap();
    let owner = CoreOwnerFixture::new(&home);
    let path = home.join("saved.jsonl");
    owner.set_thread("saved", &path, "fixture-provider");
    let binding = owner.binding();
    let timeout = Duration::from_secs(3);
    let observed = binding
        .route
        .source_binding(timeout, "fixture", "1")
        .unwrap();
    assert_eq!(observed, binding);
    let metadata = observed
        .read_thread_metadata("saved", timeout, "fixture", "1")
        .unwrap();
    assert_eq!(metadata.path, path);
    assert_eq!(metadata.model_provider, "fixture-provider");
    assert_eq!(owner.reads.load(Ordering::SeqCst), 1);

    // The local owner is the same even when its default OpenAI account is
    // signed out. Core, not the connection adapter, owns provider eligibility.
    let (mut client, connected) = binding
        .route
        .connect_bound(timeout, "fixture", "1")
        .unwrap();
    assert_eq!(connected, binding);
    client.close();
    binding.connect(timeout, "fixture", "1").unwrap().close();
    // The observed source owner changes after binding. Reject before asking
    // it for a thread, even though the new account could execute model calls.
    *owner.account.lock().unwrap() = json!({"requiresOpenaiAuth":true,"account":{"type":"apiKey"}});
    assert_eq!(
        observed
            .read_thread_metadata("saved", timeout, "fixture", "1")
            .unwrap_err(),
        "codex_bound_identity_mismatch"
    );
    assert_eq!(owner.reads.load(Ordering::SeqCst), 1);
    drop(owner);
    std::fs::remove_dir_all(home).unwrap();
}

impl Drop for CoreOwnerFixture {
    fn drop(&mut self) {
        let _ = self.stop.take().unwrap().send(());
        let joined = self.worker.take().unwrap().join();
        if !std::thread::panicking() {
            joined.unwrap();
            assert!(self.violations.lock().unwrap().is_empty());
        }
    }
}
