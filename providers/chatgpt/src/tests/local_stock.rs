use super::*;
use crate::producer::{IngressAccess, OriginalRequest, PersistentRoute, ProducerAuthority};
use std::sync::atomic::Ordering;

struct StockFixture {
    root: PathBuf,
    state: PathBuf,
    rollout: PathBuf,
    history: config::HistoryConfig,
    store: Arc<crate::session::ResponseThreadMap>,
    metadata: Value,
    body: Value,
    rows: Vec<Value>,
}

fn user(id: &str, turn: &str, text: &str) -> Value {
    json!({"type":"message","id":id,"role":"user",
        "content":[{"type":"input_text","text":text}],
        "internal_chat_message_metadata_passthrough":{"turn_id":turn,
            "content_item_kinds":["user.text"],
            "content_item_metadata":[{"provenance":{"type":"user"}}]}})
}

fn wire(item: &Value) -> Value {
    let mut item = item.clone();
    item.as_object_mut()
        .unwrap()
        .remove("internal_chat_message_metadata_passthrough");
    item
}

impl StockFixture {
    fn new(enroll: bool) -> Self {
        let root =
            std::env::temp_dir().join(format!("local-stock-{}", config::random_hex(8).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let state = root.join("provider-state");
        config::ensure_private_dir(&state).unwrap();
        let rollout = root.join("source.jsonl");
        let index = root.join("state.sqlite");
        let db = rusqlite::Connection::open(&index).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT NOT NULL,model_provider TEXT NOT NULL);").unwrap();
        db.execute(
            "INSERT INTO threads VALUES(?1,?2,?3)",
            [
                "local-thread",
                rollout.to_str().unwrap(),
                "fixture-provider",
            ],
        )
        .unwrap();
        drop(db);
        let mut history = producer_history(Default::default());
        let configured = history.producer_routes.get_mut("fixture").unwrap();
        configured.clean_wire_only = false;
        configured.allow_local_stock = true;
        configured.persistent = Some(PersistentRoute {
            owner: None,
            sqlite_index: Some(index),
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        });
        let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
        if enroll {
            store
                .provision_producer_cohort(ProducerAuthority::from_route("fixture", configured))
                .unwrap();
        }
        let input = user("input-1", "turn-1", "Do this current task");
        let rows = vec![
            json!({"type":"session_meta","payload":{"id":"local-thread","session_id":"local-thread",
                "model_provider":"fixture-provider","thread_source":"user",
                "context_window":{"window_id":"window-1"}}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}),
            json!({"type":"turn_context","payload":{"turn_id":"turn-1","cwd":root}}),
            json!({"type":"response_item","payload":input}),
        ];
        let fixture = Self {
            root,
            state,
            rollout,
            history,
            store,
            metadata: stock_meta("local-thread", "turn-1", "user"),
            body: json!({"stream":false,"model":"gpt-6-2","reasoning":{"effort":"max"},
                "input":[wire(&input)]}),
            rows,
        };
        fixture.write();
        fixture
    }

    fn write(&self) {
        std::fs::write(
            &self.rollout,
            self.rows
                .iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.state.join("response_threads.json")).ok()
    }

    fn router(&self, driver: Arc<MockDriver>) -> axum::Router {
        original_fixture_router(self.store.clone(), driver, self.history.clone())
    }
}

async fn call(
    router: axum::Router,
    metadata: &Value,
    body: &Value,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri("/v1/responses")
        .header("content-type", "application/json")
        .header("x-codex-turn-metadata", metadata.to_string());
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = oneshot(router, request.body(Body::from(body.to_string())).unwrap()).await;
    let status = response.status();
    let value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap()).unwrap();
    (status, value)
}

const CREDENTIALS: &[(&str, &str)] = &[
    ("x-codex-producer-route", "fixture"),
    ("x-codex-producer-token", FIXTURE_TOKEN),
];

#[tokio::test]
async fn local_stock_and_credentials_share_one_original_across_restart() {
    let mut f = StockFixture::new(true);
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"owned result"}));
    let router = f.router(driver.clone());
    let request = producer_request("unused").body(Body::empty()).unwrap();
    let meta = f.metadata.as_object().unwrap();
    let credentialed =
        OriginalRequest::from_ingress(request.headers(), &f.body, meta, &f.history).unwrap();
    let local =
        OriginalRequest::from_ingress(&Default::default(), &f.body, meta, &f.history).unwrap();
    assert_eq!(credentialed.0, local.0);
    assert_eq!(credentialed.2, IngressAccess::Credentialed);
    assert_eq!(local.2, IngressAccess::LocalStock);
    let (status, answer) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        call(router.clone(), &f.metadata, &f.body, CREDENTIALS).await,
        (StatusCode::OK, answer.clone())
    );
    // Later source activity must not make an earlier settled result depend
    // on current-window execution proof. Only source access is revalidated.
    f.rows
        .push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}));
    f.rows
        .push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-2"}}));
    f.write();
    let before = f.bytes();
    assert_eq!(
        call(router.clone(), &f.metadata, &f.body, &[]).await,
        (StatusCode::OK, answer.clone())
    );
    assert_eq!(f.bytes(), before);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    let weak = Arc::downgrade(&f.store);
    drop(router);
    drop(driver);
    drop(f.store);
    await_fixture_store_drop(weak).await;
    let reopened = Arc::new(crate::session::ResponseThreadMap::open(&f.state).unwrap());
    let restarted = MockDriver::new(json!({"state":"settled","assistant_text":"no new effect"}));
    let router = original_fixture_router(reopened, restarted.clone(), f.history);
    assert_eq!(
        call(router, &f.metadata, &f.body, &[]).await,
        (StatusCode::OK, answer)
    );
    assert_eq!(restarted.fixture_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        std::fs::read(f.state.join("response_threads.json")).ok(),
        before
    );
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_never_downgrades_explicit_credentials_or_unsupported_requests() {
    let f = StockFixture::new(true);
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
    let router = f.router(driver.clone());
    let before = f.bytes();
    let cases: &[&[(&str, &str)]] = &[
        &[("x-codex-producer-route", "fixture")],
        &[("x-codex-producer-token", FIXTURE_TOKEN)],
        &[
            ("x-codex-producer-route", "fixture"),
            ("x-codex-producer-token", "wrong"),
        ],
        &[
            ("x-codex-producer-route", "unknown"),
            ("x-codex-producer-token", FIXTURE_TOKEN),
        ],
        &[
            ("x-codex-producer-route", "fixture"),
            ("x-codex-producer-route", "fixture"),
            ("x-codex-producer-token", FIXTURE_TOKEN),
        ],
        &[("x-codex-producer-route", "")],
    ];
    for headers in cases {
        let (status, result) = call(router.clone(), &f.metadata, &f.body, headers).await;
        assert!(
            matches!(status, StatusCode::UNAUTHORIZED | StatusCode::BAD_REQUEST),
            "{result}"
        );
    }
    let mut unknown = f.metadata.clone();
    unknown["installation_id"] = json!("other-installation");
    let mut detached = f.metadata.clone();
    detached["request_kind"] = json!("memory");
    detached["thread_source"] = json!("memory_generation");
    detached["root_turn_id"] = json!("turn-1");
    detached
        .as_object_mut()
        .unwrap()
        .remove("context_window_id");
    let mut unknown_purpose = f.metadata.clone();
    unknown_purpose["thread_source"] = json!("unknown-source");
    for metadata in [unknown, detached, unknown_purpose, json!({})] {
        let (status, result) = call(router.clone(), &metadata, &f.body, &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{result}");
    }
    assert_eq!(f.bytes(), before);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
    assert_eq!(driver.fixture_project_reads.load(Ordering::SeqCst), 0);
    assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_requires_opt_in_unique_route_and_durable_corpus() {
    let mut f = StockFixture::new(false);
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
    let before = f.bytes();
    let (status, value) = call(f.router(driver.clone()), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"], "producer_local_stock_source_unavailable");
    f.history
        .producer_routes
        .get_mut("fixture")
        .unwrap()
        .allow_local_stock = false;
    assert_eq!(
        call(f.router(driver.clone()), &f.metadata, &f.body, &[])
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    f.history
        .producer_routes
        .get_mut("fixture")
        .unwrap()
        .allow_local_stock = true;
    let mut other = f.history.producer_routes["fixture"].clone();
    other.scope = "other-scope".into();
    other.corpus_id = Some("other-corpus".into());
    f.history.producer_routes.insert("other".into(), other);
    let (status, value) = call(f.router(driver.clone()), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"], "producer_route_ambiguous");
    assert_eq!(f.bytes(), before);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[test]
fn local_stock_configuration_requires_the_existing_persistent_authority_contract() {
    let f = StockFixture::new(false);
    let valid = config::ProviderConfig {
        history: f.history.clone(),
        ..Default::default()
    };
    valid.validate().unwrap();
    for field in [
        "persistent",
        "corpus",
        "installation",
        "sqlite_home",
        "credential",
        "wire_only",
    ] {
        let mut config = valid.clone();
        let route = config.history.producer_routes.get_mut("fixture").unwrap();
        match field {
            "persistent" => route.persistent = None,
            "corpus" => route.corpus_id = None,
            "installation" => route.installation_id = None,
            "sqlite_home" => route.persistent.as_mut().unwrap().sqlite_home = None,
            "credential" => route.credential_file = None,
            "wire_only" => route.clean_wire_only = true,
            _ => unreachable!(),
        }
        assert_eq!(
            config.validate().unwrap_err().code,
            "producer_route_invalid",
            "{field}"
        );
    }
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_checks_original_inode_before_cached_delivery_but_credentials_keep_history_first(
) {
    let f = StockFixture::new(true);
    let driver =
        MockDriver::new(json!({"state":"settled","assistant_text":"private retained bytes"}));
    let router = f.router(driver.clone());
    let (status, answer) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let before = f.bytes();
    let original = f.root.join("original-source.jsonl");
    std::fs::rename(&f.rollout, &original).unwrap();
    std::fs::copy(&original, &f.rollout).unwrap();
    let (status, denied) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{denied}");
    assert!(!denied.to_string().contains("private retained bytes"));
    assert_eq!(f.bytes(), before);
    std::fs::remove_file(&f.rollout).unwrap();
    assert_eq!(
        call(router.clone(), &f.metadata, &f.body, &[]).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        call(router.clone(), &f.metadata, &f.body, CREDENTIALS).await,
        (StatusCode::OK, answer.clone())
    );
    assert_eq!(f.bytes(), before);
    std::fs::rename(original, &f.rollout).unwrap();
    assert_eq!(
        call(router, &f.metadata, &f.body, &[]).await,
        (StatusCode::OK, answer)
    );
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_context_only_access_rechecks_the_exact_frontier_without_widening_it() {
    let mut f = StockFixture::new(false);
    let answer = json!({"type":"message","id":"old-answer","role":"assistant","content":[{"type":"output_text","text":"Old answer"}]});
    f.rows
        .push(json!({"type":"response_item","payload":answer}));
    f.rows
        .push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}));
    f.write();
    let route = &f.history.producer_routes["fixture"];
    let frontier = route
        .persistent
        .as_ref()
        .unwrap()
        .capture_context("local-thread", &[])
        .unwrap();
    f.store
        .adopt_producer_context(ProducerAuthority::from_route("fixture", route), frontier)
        .unwrap();
    let fresh = user("input-2", "turn-2", "Only the new task");
    f.rows.extend([
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-2"}}),
        json!({"type":"turn_context","payload":{"turn_id":"turn-2","cwd":f.root}}),
        json!({"type":"response_item","payload":fresh}),
    ]);
    f.write();
    f.metadata["turn_id"] = json!("turn-2");
    f.body["input"] = json!([wire(&f.rows[3]["payload"]), answer, wire(&fresh)]);
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"new result"}));
    let router = f.router(driver.clone());
    let (status, result) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let before = f.bytes();
    f.rows[3]["payload"]["content"][0]["text"] = json!("Rewritten old source");
    f.write();
    assert_ne!(
        call(router.clone(), &f.metadata, &f.body, &[]).await.0,
        StatusCode::OK
    );
    assert_eq!(f.bytes(), before);
    assert_eq!(
        call(router.clone(), &f.metadata, &f.body, CREDENTIALS).await,
        (StatusCode::OK, result)
    );
    let mut unrelated = f.metadata.clone();
    unrelated["thread_id"] = json!("another-thread");
    unrelated["session_id"] = json!("another-thread");
    let (_, denied) = call(router, &unrelated, &f.body, &[]).await;
    assert_eq!(denied["error"], "producer_local_stock_source_unavailable");
    assert_eq!(f.bytes(), before);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_source_loss_does_not_recover_or_retry_an_unknown_original() {
    let f = StockFixture::new(true);
    let driver = MockDriver::new(json!({"state":"settled","test_unknown":true}));
    let router = f.router(driver.clone());
    let (status, _) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    let before = f.bytes();
    let retained = f.root.join("retained-source.jsonl");
    std::fs::rename(&f.rollout, &retained).unwrap();
    for retry in ["false", "true"] {
        assert_eq!(
            call(
                router.clone(),
                &f.metadata,
                &f.body,
                &[("x-codex-original-retry", retry)]
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(f.bytes(), before);
    }
    std::fs::rename(retained, &f.rollout).unwrap();
    let (status, value) = call(router, &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"], "native_reconciliation_required");
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_legacy_alias_without_source_pin_requires_credentials() {
    let f = StockFixture::new(true);
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"retained alias"}));
    let router = f.router(driver.clone());
    let (status, answer) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let weak = Arc::downgrade(&f.store);
    drop(router);
    drop(driver);
    drop(f.store);
    await_fixture_store_drop(weak).await;
    let path = f.state.join("response_threads.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    saved["originals"][0]["request"]["key"] = json!("stock:historical-alias");
    saved["originals"][0]["intent"]["physical_rollout"] = Value::Null;
    let before = serde_json::to_vec(&saved).unwrap();
    std::fs::write(&path, &before).unwrap();
    let reopened = Arc::new(crate::session::ResponseThreadMap::open(&f.state).unwrap());
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
    let router = original_fixture_router(reopened, driver.clone(), f.history);
    let (status, denied) = call(router.clone(), &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{denied}");
    assert_eq!(denied["error"], "producer_local_stock_source_unavailable");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        call(router, &f.metadata, &f.body, CREDENTIALS).await,
        (StatusCode::OK, answer)
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_source_pin_is_checked_against_the_current_original_under_owner_lock() {
    let f = StockFixture::new(true);
    let (original, route, access) = OriginalRequest::from_ingress(
        &Default::default(),
        &f.body,
        f.metadata.as_object().unwrap(),
        &f.history,
    )
    .unwrap();
    assert_eq!(access, IngressAccess::LocalStock);
    let observed =
        crate::producer::authorize_local_stock_access(&f.store, &original, &route, &f.metadata)
            .await
            .unwrap();
    assert!(f
        .store
        .inspect_original(&original, false, Some(&observed))
        .unwrap()
        .is_none());
    // Deterministically interleave another request after the first source
    // observation but before its original lookup. The newly created original
    // belongs to the replacement inode, not the first request's observed one.
    let retained = f.root.join("observed-source.jsonl");
    std::fs::rename(&f.rollout, &retained).unwrap();
    std::fs::copy(retained, &f.rollout).unwrap();
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"concurrent original"}));
    let router = f.router(driver.clone());
    let (status, answer) = call(router.clone(), &f.metadata, &f.body, CREDENTIALS).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let before = f.bytes();
    assert_eq!(
        f.store
            .inspect_original(&original, false, Some(&observed))
            .unwrap_err()
            .code,
        "producer_local_stock_source_unavailable"
    );
    assert_eq!(f.bytes(), before);
    assert_eq!(
        call(router, &f.metadata, &f.body, &[]).await,
        (StatusCode::OK, answer)
    );
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(f.root).unwrap();
}

#[tokio::test]
async fn local_stock_source_identity_and_restricted_policy_remain_common_gates() {
    let mut f = StockFixture::new(true);
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
    let router = f.router(driver.clone());
    let before = f.bytes();
    for field in ["id", "session_id", "model_provider", "thread_source"] {
        let original = f.rows[0]["payload"][field].clone();
        f.rows[0]["payload"][field] = json!("another-source");
        f.write();
        let (status, value) = call(router.clone(), &f.metadata, &f.body, &[]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(value["error"], "producer_provenance_conflict");
        f.rows[0]["payload"][field] = original;
    }
    f.rows[0]["payload"]["thread_source"] = json!("subagent");
    f.rows[0]["payload"]["parent_thread_id"] = json!("parent-thread");
    f.rows[0]["payload"]["source"] = json!({"subagent":"review"});
    f.write();
    f.metadata["thread_source"] = json!("subagent");
    f.metadata["parent_thread_id"] = json!("parent-thread");
    f.metadata["subagent_kind"] = json!("review");
    let (status, value) = call(router, &f.metadata, &f.body, &[]).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{value}");
    assert_eq!(value["error"], "native_execution_policy_unavailable");
    assert_eq!(f.bytes(), before);
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
    assert_eq!(driver.fixture_project_reads.load(Ordering::SeqCst), 0);
    assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
    std::fs::remove_dir_all(f.root).unwrap();
}
