use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

mod compaction_resume;

const GRAND: &str = "00000000-0000-4000-8000-000000000001";
const PARENT: &str = "00000000-0000-4000-8000-000000000002";
const CHILD: &str = "00000000-0000-4000-8000-000000000003";
const REVERT: &str = "00000000-0000-4000-8000-000000000004";
const OTHER: &str = "00000000-0000-4000-8000-000000000005";

fn event(kind: &str, turn: &str) -> Value {
    json!({"type":"event_msg","payload":{"type":kind,"turn_id":turn}})
}
fn user(id: &str, turn: &str, text: &str) -> Value {
    json!({"type":"message","id":id,"role":"user","content":[{"type":"input_text","text":text}],
        "internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":["user.text"],
        "content_item_metadata":[{"provenance":{"type":"user"}}]}})
}
fn answer(id: &str, text: &str) -> Value {
    json!({"type":"message","id":id,"role":"assistant","content":[{"type":"output_text","text":text}]})
}
fn wire(item: &Value) -> Value {
    let mut result = item.clone();
    result
        .as_object_mut()
        .unwrap()
        .remove("internal_chat_message_metadata_passthrough");
    result
}
fn item(item: &Value, inherited: bool) -> Value {
    json!({"type":"response_item","payload":item,"metadata":{"inherited_user_message":inherited}})
}
fn header(thread: &str, provider: &str) -> Value {
    json!({"type":"session_meta","payload":{"id":thread,"session_id":thread,"model_provider":provider,
        "thread_source":"user","context_window":{"window_id":"window-1"},"history_mode":"legacy"}})
}
fn settings(thread: &str, root: &Path) -> Value {
    json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":thread,"thread_settings":{"cwd":root}}})
}
fn context(turn: &str, root: &Path) -> Value {
    json!({"type":"turn_context","payload":{"turn_id":turn,"cwd":root}})
}
fn write(path: &Path, rows: &[Value]) -> Vec<u8> {
    let bytes = rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>()
        .into_bytes();
    std::fs::write(path, &bytes).unwrap();
    bytes
}
fn paginated(rows: &mut [Value], base: Option<&Value>) {
    rows[0]["payload"]["history_mode"] = json!("paginated");
    if let Some(base) = base {
        rows[0]["payload"]["history_base"] = base.clone();
    }
    let start = base.map_or(0, |base| base["end_ordinal_exclusive"].as_u64().unwrap());
    for (index, row) in rows.iter_mut().enumerate() {
        row["ordinal"] = json!(start + index as u64);
    }
}
fn bookmark(rollout: &str, rows: &[Value], bytes: &[u8]) -> Value {
    json!({"thread_id":rollout,"end_ordinal_exclusive":rows.last().unwrap()["ordinal"].as_u64().unwrap()+1,"end_byte_offset":bytes.len()})
}

fn write_copied(path: &Path, rows: &mut [Value], ordinal_boundary: bool) {
    if ordinal_boundary {
        paginated(rows, None);
        rows[0]["payload"]["subagent_history_start_ordinal"] = json!(4);
    }
    write(path, rows);
}

struct Fixture {
    root: PathBuf,
    state: PathBuf,
    rollout: PathBuf,
    index: PathBuf,
    route: crate::producer::PersistentRoute,
    authority: crate::producer::ProducerAuthority,
    history: config::HistoryConfig,
    store: Option<Arc<crate::session::ResponseThreadMap>>,
    driver: Arc<MockDriver>,
    router: axum::Router,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("lineage-{}", config::random_hex(6).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let state = root.join("state");
        config::ensure_private_dir(&state).unwrap();
        let rollout = root.join(format!("rollout-2026-11-30T00-00-00-{CHILD}.jsonl"));
        let index = root.join("state.sqlite");
        let db = rusqlite::Connection::open(&index).unwrap();
        db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT NOT NULL,model_provider TEXT NOT NULL);").unwrap();
        db.execute(
            "INSERT INTO threads VALUES(?1,?2,?3)",
            [CHILD, rollout.to_str().unwrap(), "fixture-provider"],
        )
        .unwrap();
        drop(db);
        let mut history = producer_history(Default::default());
        let configured = history.producer_routes.get_mut("fixture").unwrap();
        configured.clean_wire_only = false;
        configured.persistent = Some(crate::producer::PersistentRoute {
            owner: None,
            sqlite_index: Some(index.clone()),
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        });
        let route = configured.persistent.clone().unwrap();
        let authority = crate::producer::ProducerAuthority::from_route("fixture", configured);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
        let driver =
            MockDriver::new(json!({"state":"settled","assistant_text":"new child answer"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
        Self {
            root,
            state,
            rollout,
            index,
            route,
            authority,
            history,
            store: Some(store),
            driver,
            router,
        }
    }
    fn index(&self, thread: &str, path: &Path, provider: &str) {
        let db = rusqlite::Connection::open(&self.index).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO threads VALUES(?1,?2,?3)",
            [thread, path.to_str().unwrap(), provider],
        )
        .unwrap();
    }
    async fn send(&self, turn: &str, input: Vec<Value>) -> (StatusCode, Value) {
        let mut metadata = stock_meta(CHILD, turn, "user");
        metadata["forked_from_thread_id"] = json!(PARENT);
        self.send_metadata(metadata, input).await
    }
    async fn send_metadata(&self, metadata: Value, input: Vec<Value>) -> (StatusCode, Value) {
        let response = oneshot(
            self.router.clone(),
            producer_request("ignored")
                .header("x-codex-turn-metadata", metadata.to_string())
                .body(Body::from(
                    json!({"stream":false,"input":input}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        let status = response.status();
        let value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap())
                .unwrap();
        (status, value)
    }
    async fn restart(&mut self) {
        let old = Arc::downgrade(self.store.as_ref().unwrap());
        self.router = axum::Router::new();
        self.store.take();
        self.driver = MockDriver::new(
            json!({"state":"settled","assistant_text":"new child answer",
            "remote_head":"fixture-after-restart-head"}),
        );
        await_fixture_store_drop(old).await;
        let store = Arc::new(crate::session::ResponseThreadMap::open(&self.state).unwrap());
        self.router =
            original_fixture_router(store.clone(), self.driver.clone(), self.history.clone());
        self.store = Some(store);
    }
    fn messages(&self) -> Vec<Value> {
        self.driver.last_send.lock().unwrap().as_ref().unwrap()["native_candidate"]["messages"]
            .as_array()
            .unwrap()
            .clone()
    }
    fn calls(&self) -> usize {
        self.driver.fixture_calls.load(Ordering::SeqCst)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn copied_parent_lifecycle_and_checkpoint_are_only_child_context() {
    for (existing, ordinal_boundary) in [(false, false), (true, false), (false, true), (true, true)]
    {
        let mut fixture = Fixture::new();
        if !existing {
            // Provision this owned empty corpus before recording any work.
            fixture
                .store
                .as_ref()
                .unwrap()
                .provision_producer_cohort(fixture.authority.clone())
                .unwrap();
        }
        let parent_user = user("parent-user", "parent-active", "Past parent action");
        let parent_answer = answer("parent-answer", "Past parent answer");
        let mut leaf = header(CHILD, "fixture-provider");
        leaf["payload"]["forked_from_id"] = json!(PARENT);
        let mut rows = vec![
            leaf,
            header(PARENT, "different-parent-provider"),
            event("task_started", "parent-active"),
            // TokenBudget rewrites inherited checkpoint window fields. It
            // does not create a settled child compaction Original.
            json!({"type":"compacted","payload":{"previous_window_id":null,"window_id":"window-1","window_number":0,
                "message":"historical checkpoint","replacement_history":[parent_user,parent_answer],
                "replacement_history_metadata":[{"inherited_user_message":true},{"inherited_user_message":true}]}}),
            settings(CHILD, &fixture.root),
        ];
        let mut old = vec![wire(&parent_user), parent_answer];
        if existing {
            let own_old = user("own-old", "own-old-turn", "Past child action");
            let own_answer = answer("own-answer", "Past child answer");
            rows.extend([
                event("task_started", "own-old-turn"),
                context("own-old-turn", &fixture.root),
                item(&own_old, false),
                item(&own_answer, false),
                event("task_complete", "own-old-turn"),
            ]);
            old.extend([wire(&own_old), own_answer]);
            write_copied(&fixture.rollout, &mut rows, ordinal_boundary);
            // The copied parent remains active. Only the completed leaf
            // lifecycle determines whether this named capture is quiescent.
            let frontier = fixture.route.capture_context(CHILD, &[]).unwrap();
            fixture
                .store
                .as_ref()
                .unwrap()
                .adopt_producer_context(fixture.authority.clone(), frontier)
                .unwrap();
            let other_path = fixture
                .root
                .join(format!("rollout-2026-11-30T00-00-03-{OTHER}.jsonl"));
            fixture.index(OTHER, &other_path, "fixture-provider");
            let mut other_header = header(OTHER, "fixture-provider");
            other_header["payload"]["forked_from_id"] = json!(PARENT);
            let other_user = user("other-user", "other-turn", "A different child");
            write(
                &other_path,
                &[
                    other_header,
                    header(PARENT, "different-parent-provider"),
                    event("task_started", "parent-active"),
                    rows[3].clone(),
                    settings(OTHER, &fixture.root),
                    event("task_started", "other-turn"),
                    context("other-turn", &fixture.root),
                    item(&other_user, false),
                ],
            );
            let mut other_metadata = stock_meta(OTHER, "other-turn", "user");
            other_metadata["forked_from_thread_id"] = json!(PARENT);
            let (status, error) = fixture
                .send_metadata(
                    other_metadata,
                    vec![old[0].clone(), old[1].clone(), wire(&other_user)],
                )
                .await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");
            assert_eq!(error["error"], "producer_context_unavailable");
            assert_eq!(fixture.calls(), 0);
        }
        let fresh = user("fresh", "new-turn", "Execute only the new child request");
        rows.extend([
            event("task_started", "new-turn"),
            context("new-turn", &fixture.root),
            item(&fresh, false),
        ]);
        write_copied(&fixture.rollout, &mut rows, ordinal_boundary);
        let mut input = old.clone();
        input.push(wire(&fresh));
        let (status, first) = fixture.send("new-turn", input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{existing}: {first}");
        let messages = fixture.messages();
        assert_eq!(
            messages
                .iter()
                .filter(|message| message["role"] == "user")
                .count(),
            1
        );
        assert_eq!(
            messages.last().unwrap()["parts"],
            json!(["Execute only the new child request"])
        );
        let quoted: Vec<Value> =
            serde_json::from_str(messages[0]["parts"][1].as_str().unwrap()).unwrap();
        assert_eq!(quoted.len(), old.len());
        assert_eq!(quoted[0]["source"]["inherited"], true);
        assert_eq!(quoted[0]["source"]["inherited_user_message"], true);
        assert_eq!(fixture.send("new-turn", input.clone()).await.1, first);
        assert_eq!(fixture.calls(), 1);
        let state: Value = serde_json::from_slice(
            &std::fs::read(fixture.state.join("response_threads.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(state["originals"].as_array().unwrap().len(), 1);
        assert_eq!(
            state["originals"][0]["covered"].as_array().unwrap().len(),
            1
        );
        fixture.restart().await;
        assert_eq!(fixture.send("new-turn", input.clone()).await.1, first);
        assert_eq!(fixture.calls(), 0);
        let next = user("next", "next-turn", "Continue only the child");
        rows.extend([
            item(&first["output"][0], false),
            event("task_complete", "new-turn"),
            event("task_started", "next-turn"),
            context("next-turn", &fixture.root),
            item(&next, false),
        ]);
        write_copied(&fixture.rollout, &mut rows, ordinal_boundary);
        input.extend([first["output"][0].clone(), wire(&next)]);
        let (status, result) = fixture.send("next-turn", input).await;
        assert_eq!(status, StatusCode::OK, "{existing}: {result}");
        assert_eq!(fixture.calls(), 1);
        assert_eq!(fixture.messages().len(), 1);
        assert_eq!(
            fixture.messages()[0]["parts"],
            json!(["Continue only the child"])
        );
    }
}

#[tokio::test]
async fn paginated_bookmarks_pin_exact_physical_fragments_across_revert() {
    let mut fixture = Fixture::new();
    let grand_path = fixture
        .root
        .join(format!("rollout-2026-11-30T00-00-00-{GRAND}.jsonl"));
    let parent_path = fixture.root.join(format!(
        "rollout-2026-11-30T00-00-01-{PARENT}_{REVERT}.jsonl"
    ));
    let grand_user = user("grand-user", "grand-active", "Grandparent context");
    let mut grand = vec![
        header(GRAND, "old-provider"),
        event("task_started", "grand-active"),
        item(&grand_user, false),
    ];
    paginated(&mut grand, None);
    let grand_bytes = write(&grand_path, &grand);
    let grand_position = bookmark(GRAND, &grand, &grand_bytes);
    fixture.index(GRAND, &grand_path, "old-provider");
    let parent_user = user("parent-user", "parent-active", "Parent context");
    let mut parent = vec![
        header(PARENT, "another-provider"),
        event("task_started", "parent-active"),
        item(&parent_user, false),
    ];
    paginated(&mut parent, Some(&grand_position));
    let parent_bytes = write(&parent_path, &parent);
    let parent_position = bookmark(REVERT, &parent, &parent_bytes);
    // The stable parent's current row names a later physical rollout.
    // Its ID cannot resolve the immutable REVERT bookmark.
    fixture.index(
        PARENT,
        &fixture
            .root
            .join(format!("rollout-2026-11-30T00-00-02-{PARENT}.jsonl")),
        "another-provider",
    );
    let own_old = user("own-old", "own-old-turn", "Old child context");
    let mut leaf_header = header(CHILD, "fixture-provider");
    leaf_header["payload"]["forked_from_id"] = json!(PARENT);
    let mut leaf = vec![
        leaf_header,
        settings(CHILD, &fixture.root),
        event("task_started", "own-old-turn"),
        context("own-old-turn", &fixture.root),
        item(&own_old, false),
        event("task_complete", "own-old-turn"),
    ];
    paginated(&mut leaf, Some(&parent_position));
    write(&fixture.rollout, &leaf);
    let before = std::fs::read(fixture.state.join("response_threads.json")).ok();
    assert!(fixture.route.capture_context(CHILD, &[]).is_err());
    assert_eq!(
        std::fs::read(fixture.state.join("response_threads.json")).ok(),
        before
    );
    // Even an exact-key index row is not authority for a different physical
    // rollout. Revert's stable logical parent path is never a fallback.
    fixture.index(REVERT, &grand_path, "old-provider");
    assert!(fixture.route.capture_context(CHILD, &[]).is_err());
    let current_bytes = std::fs::read(&fixture.rollout).unwrap();
    for (field, delta) in [("end_byte_offset", -1_i64), ("end_ordinal_exclusive", 1)] {
        let mut bad_position = parent_position.clone();
        bad_position[field] = json!((bad_position[field].as_u64().unwrap() as i64 + delta) as u64);
        let mut bad_leaf = leaf.clone();
        paginated(&mut bad_leaf, Some(&bad_position));
        write(&fixture.rollout, &bad_leaf);
        assert!(fixture
            .route
            .capture_context(CHILD, std::slice::from_ref(&parent_path))
            .is_err());
        assert_eq!(
            std::fs::read(fixture.state.join("response_threads.json")).ok(),
            before
        );
    }
    std::fs::write(&fixture.rollout, current_bytes).unwrap();
    let mut cycle = parent.clone();
    cycle[0]["payload"]["history_base"]["thread_id"] = json!(CHILD);
    write(&parent_path, &cycle);
    assert!(fixture
        .route
        .capture_context(CHILD, std::slice::from_ref(&parent_path))
        .is_err());
    std::fs::write(&parent_path, &parent_bytes).unwrap();
    fixture.index(CHILD, &fixture.rollout, "wrong-leaf-provider");
    assert!(fixture
        .route
        .capture_context(CHILD, std::slice::from_ref(&parent_path))
        .is_err());
    fixture.index(CHILD, &fixture.rollout, "fixture-provider");
    let frontier = fixture
        .route
        .capture_context(CHILD, std::slice::from_ref(&parent_path))
        .unwrap();
    assert_eq!(frontier.fragments.len(), 2);
    fixture
        .store
        .as_ref()
        .unwrap()
        .adopt_producer_context(fixture.authority.clone(), frontier)
        .unwrap();
    let fresh = user("fresh", "new-turn", "Only the new leaf task");
    leaf.extend([
        event("task_started", "new-turn"),
        context("new-turn", &fixture.root),
        item(&fresh, false),
    ]);
    paginated(&mut leaf, Some(&parent_position));
    write(&fixture.rollout, &leaf);
    let input = vec![
        wire(&grand_user),
        wire(&parent_user),
        wire(&own_old),
        wire(&fresh),
    ];
    let mut changed = grand.clone();
    changed[2]["payload"]["content"][0]["text"] = json!("Changed grandparent");
    write(&grand_path, &changed);
    assert_ne!(
        fixture.send("new-turn", input.clone()).await.0,
        StatusCode::OK
    );
    assert_eq!(fixture.calls(), 0);
    // Changes beyond the immutable bound do not change imported context.
    let mut growing = grand.clone();
    growing.push(json!({"ordinal":3,"type":"event_msg","payload":{"type":"task_complete","turn_id":"grand-active"}}));
    write(&grand_path, &growing);
    let (status, first) = fixture.send("new-turn", input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let messages = fixture.messages();
    let quoted: Vec<Value> =
        serde_json::from_str(messages[0]["parts"][1].as_str().unwrap()).unwrap();
    assert_eq!(quoted[0]["source"]["thread_id"], GRAND);
    assert_eq!(quoted[1]["source"]["thread_id"], PARENT);
    assert_eq!(quoted[1]["source"]["rollout_id"], REVERT);
    assert_eq!(quoted[2]["source"]["thread_id"], CHILD);
    assert_eq!(
        messages.last().unwrap()["parts"],
        json!(["Only the new leaf task"])
    );
    assert_eq!(fixture.send("new-turn", input.clone()).await.1, first);
    assert_eq!(fixture.calls(), 1);
    fixture.restart().await;
    assert_eq!(fixture.send("new-turn", input).await.1, first);
    assert_eq!(fixture.calls(), 0);
}

#[tokio::test]
async fn referenced_fork_resolves_only_the_saved_logical_parents_exact_physical_file() {
    for existing in [false, true] {
        let mut fixture = Fixture::new();
        if !existing {
            fixture
                .store
                .as_ref()
                .unwrap()
                .provision_producer_cohort(fixture.authority.clone())
                .unwrap();
        }
        let parent_path = fixture.root.join(format!(
            "rollout-2026-11-30T00-00-01-{PARENT}_{REVERT}.jsonl"
        ));
        let old = user("old-parent", "parent-turn", "Saved reverted-parent context");
        let mut parent = vec![
            header(PARENT, "old-provider"),
            event("task_started", "parent-turn"),
            item(&old, false),
            event("task_complete", "parent-turn"),
        ];
        paginated(&mut parent, None);
        let bytes = write(&parent_path, &parent);
        let position = bookmark(REVERT, &parent, &bytes);
        let mut leaf_header = header(CHILD, "fixture-provider");
        leaf_header["payload"]["forked_from_id"] = json!(PARENT);
        let mut leaf = vec![leaf_header, settings(CHILD, &fixture.root)];
        let mut input = vec![wire(&old)];
        if existing {
            let own = user("old-child", "old-child-turn", "Saved child context");
            leaf.extend([
                event("task_started", "old-child-turn"),
                context("old-child-turn", &fixture.root),
                item(&own, false),
                event("task_complete", "old-child-turn"),
            ]);
            input.push(wire(&own));
        }
        paginated(&mut leaf, Some(&position));
        write(&fixture.rollout, &leaf);

        // The parent's current logical row may name a newer physical file.
        // It cannot replace the bookmark, even though its owner is correct.
        let newer = fixture
            .root
            .join(format!("rollout-2026-11-30T00-00-02-{PARENT}.jsonl"));
        write(&newer, &parent);
        fixture.index(PARENT, &newer, "old-provider");
        if existing {
            assert!(fixture.route.capture_context(CHILD, &[]).is_err());
        }
        let fresh = user("fresh-child", "new-turn", "Only the new fork request");
        let mut active = leaf.clone();
        active.extend([
            event("task_started", "new-turn"),
            context("new-turn", &fixture.root),
            item(&fresh, false),
        ]);
        paginated(&mut active, Some(&position));
        write(&fixture.rollout, &active);
        let mut request = input.clone();
        request.push(wire(&fresh));
        assert_ne!(
            fixture.send("new-turn", request.clone()).await.0,
            StatusCode::OK
        );
        assert_eq!(fixture.calls(), 0);

        fixture.index(PARENT, &parent_path, "old-provider");
        // An arbitrary wire fork claim is never used as an index key. The
        // saved fork header must establish this logical candidate itself.
        let mut unproven = active.clone();
        unproven[0]["payload"]
            .as_object_mut()
            .unwrap()
            .remove("forked_from_id");
        write(&fixture.rollout, &unproven);
        assert_ne!(
            fixture.send("new-turn", request.clone()).await.0,
            StatusCode::OK
        );
        assert_eq!(fixture.calls(), 0);

        if existing {
            write(&fixture.rollout, &leaf);
            let frontier = fixture.route.capture_context(CHILD, &[]).unwrap();
            assert_eq!(frontier.fragments.len(), 1);
            assert_eq!(frontier.fragments[0].physical.path, parent_path);
            fixture
                .store
                .as_ref()
                .unwrap()
                .adopt_producer_context(fixture.authority.clone(), frontier)
                .unwrap();
        }
        write(&fixture.rollout, &active);
        let (status, result) = fixture.send("new-turn", request.clone()).await;
        assert_eq!(status, StatusCode::OK, "{existing}: {result}");
        let messages = fixture.messages();
        let quoted: Vec<Value> =
            serde_json::from_str(messages[0]["parts"][1].as_str().unwrap()).unwrap();
        assert_eq!(quoted[0]["source"]["thread_id"], PARENT);
        assert_eq!(quoted[0]["source"]["rollout_id"], REVERT);
        assert_eq!(
            messages.last().unwrap()["parts"],
            json!(["Only the new fork request"])
        );
        assert_eq!(fixture.send("new-turn", request.clone()).await.1, result);
        assert_eq!(fixture.calls(), 1);
        fixture.restart().await;
        assert_eq!(fixture.send("new-turn", request).await.1, result);
        assert_eq!(fixture.calls(), 0);
    }
}

#[tokio::test]
async fn fresh_child_retained_source_items_share_inherited_projection() {
    let fixture = Fixture::new();
    fixture
        .store
        .as_ref()
        .unwrap()
        .provision_producer_cohort(fixture.authority.clone())
        .unwrap();
    let retained = user(
        "retained",
        "parent-turn",
        "Previously authorized parent data",
    );
    let fresh = user("fresh", "child-turn", "New child request");
    let developer = json!({"type":"message","id":"base","role":"developer","content":[{"type":"input_text","text":"Current child instruction"}]});
    let mut leaf = header(CHILD, "fixture-provider");
    leaf["payload"]["session_id"] = json!(GRAND);
    leaf["payload"]["parent_thread_id"] = json!(PARENT);
    leaf["payload"]["thread_source"] = json!("subagent");
    leaf["payload"]["source"] =
        json!({"subagent":{"thread_spawn":{"parent_thread_id":PARENT,"depth":2}}});
    let rows = vec![
        leaf,
        settings(CHILD, &fixture.root),
        item(&developer, false),
        item(&retained, true),
        event("task_started", "child-turn"),
        context("child-turn", &fixture.root),
        item(&fresh, false),
    ];
    write(&fixture.rollout, &rows);
    let mut metadata = stock_meta(CHILD, "child-turn", "subagent");
    metadata["session_id"] = json!(GRAND);
    metadata["parent_thread_id"] = json!(PARENT);
    metadata["subagent_kind"] = json!("thread_spawn");
    let input = vec![developer.clone(), wire(&retained), wire(&fresh)];
    // A wire-only flag cannot turn a saved genuine input into history.
    let mut wrong = rows.clone();
    wrong[3]["metadata"]["inherited_user_message"] = json!(false);
    write(&fixture.rollout, &wrong);
    let mut claimed = input.clone();
    claimed[1]["metadata"] = json!({"inherited_user_message":true});
    assert_ne!(
        fixture.send_metadata(metadata.clone(), claimed).await.0,
        StatusCode::OK
    );
    assert_eq!(fixture.calls(), 0);
    write(&fixture.rollout, &rows);
    let (status, result) = fixture.send_metadata(metadata, input).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let messages = fixture.messages();
    assert_eq!(messages[0]["role"], "developer");
    assert_eq!(messages[0]["parts"], json!(["Current child instruction"]));
    let quote: Vec<Value> =
        serde_json::from_str(messages[1]["parts"][1].as_str().unwrap()).unwrap();
    assert_eq!(quote.len(), 1);
    assert_eq!(quote[0]["source"]["inherited_user_message"], true);
    assert_eq!(
        messages.last().unwrap()["parts"],
        json!(["New child request"])
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "user")
            .count(),
        1
    );
    assert!(fixture
        .store
        .as_ref()
        .unwrap()
        .get(&format!("session:{PARENT}"))
        .is_none());
}

#[tokio::test]
async fn referenced_startup_interruption_closes_only_inherited_snapshot() {
    for named in [false, true] {
        for marker_role in [None, Some("user"), Some("developer")] {
            for existing in [false, true] {
                let fixture = Fixture::new();
                if !existing {
                    fixture
                        .store
                        .as_ref()
                        .unwrap()
                        .provision_producer_cohort(fixture.authority.clone())
                        .unwrap();
                }
                let parent_path = fixture
                    .root
                    .join(format!("rollout-2026-11-30T00-00-00-{PARENT}.jsonl"));
                let parent_user = user("parent-user", "parent-active", "Parent snapshot data");
                let mut parent = vec![header(PARENT, "parent-provider")];
                if named {
                    let mut started = event("task_started", "parent-active");
                    started["payload"]["root_turn_id"] = json!("parent-root-turn");
                    started["payload"]["started_at"] = json!(12345);
                    parent.push(started);
                }
                parent.push(item(&parent_user, false));
                paginated(&mut parent, None);
                let parent_bytes = write(&parent_path, &parent);
                let position = bookmark(PARENT, &parent, &parent_bytes);
                fixture.index(PARENT, &parent_path, "parent-provider");
                let mut child_header = header(CHILD, "fixture-provider");
                child_header["payload"]["forked_from_id"] = json!(PARENT);
                let mut rows = vec![child_header, settings(CHILD, &fixture.root)];
                let mut old = vec![wire(&parent_user)];
                if let Some(role) = marker_role {
                    let marker = json!({"type":"message","id":"startup-marker","role":role,
                        "content":[{"type":"input_text","text":"Inherited interruption context"}],
                        "internal_chat_message_metadata_passthrough":{"content_item_kinds":["generic.turn_aborted"],
                        "content_item_metadata":[{"provenance":{"type":"harness"}}]}});
                    rows.push(item(&marker, false));
                    old.push(wire(&marker));
                }
                let abort_at = rows.len();
                rows.push(json!({"type":"event_msg","payload":{"type":"turn_aborted",
                    "turn_id":named.then_some("parent-active"),"reason":"interrupted"}}));
                if named {
                    rows[abort_at]["payload"]["root_turn_id"] = json!("parent-root-turn");
                    rows[abort_at]["payload"]["started_at"] = json!(12345);
                }
                if existing {
                    let own_old = user("own-old", "own-old-turn", "Completed child context");
                    rows.extend([
                        event("task_started", "own-old-turn"),
                        context("own-old-turn", &fixture.root),
                        item(&own_old, false),
                        event("task_complete", "own-old-turn"),
                    ]);
                    old.push(wire(&own_old));
                    paginated(&mut rows, Some(&position));
                    let mut wrong = rows.clone();
                    wrong[abort_at]["payload"]["turn_id"] = json!("different-parent-turn");
                    write(&fixture.rollout, &wrong);
                    let before = std::fs::read(fixture.state.join("response_threads.json")).ok();
                    assert!(fixture.route.capture_context(CHILD, &[]).is_err());
                    assert_eq!(
                        std::fs::read(fixture.state.join("response_threads.json")).ok(),
                        before
                    );
                    write(&fixture.rollout, &rows);
                    let frontier = fixture.route.capture_context(CHILD, &[]).unwrap();
                    fixture
                        .store
                        .as_ref()
                        .unwrap()
                        .adopt_producer_context(fixture.authority.clone(), frontier)
                        .unwrap();
                }
                let fresh = user("fresh", "new-turn", "Only the new referenced child request");
                rows.extend([
                    event("task_started", "new-turn"),
                    context("new-turn", &fixture.root),
                    item(&fresh, false),
                ]);
                paginated(&mut rows, Some(&position));
                let mut input = old.clone();
                input.push(wire(&fresh));
                if !existing {
                    let mut wrong = rows.clone();
                    wrong[abort_at]["payload"]["turn_id"] = json!("different-parent-turn");
                    write(&fixture.rollout, &wrong);
                    assert_ne!(
                        fixture.send("new-turn", input.clone()).await.0,
                        StatusCode::OK
                    );
                    assert_eq!(fixture.calls(), 0);
                    // A real child start before an abort is owned by the
                    // child, even when it occurs during startup.
                    let mut owned = rows.clone();
                    owned[abort_at]["payload"]["turn_id"] = json!("prior-child-turn");
                    owned.insert(abort_at, event("task_started", "prior-child-turn"));
                    paginated(&mut owned, Some(&position));
                    write(&fixture.rollout, &owned);
                    assert_ne!(
                        fixture.send("new-turn", input.clone()).await.0,
                        StatusCode::OK
                    );
                    assert_eq!(fixture.calls(), 0);
                    // An already-completed parent has no interrupted
                    // snapshot to close. Do not hide an unexplained abort.
                    let mut completed_parent = parent.clone();
                    completed_parent.push(event("task_complete", "parent-active"));
                    paginated(&mut completed_parent, None);
                    let bytes = write(&parent_path, &completed_parent);
                    let completed_position = bookmark(PARENT, &completed_parent, &bytes);
                    let mut wrong = rows.clone();
                    paginated(&mut wrong, Some(&completed_position));
                    write(&fixture.rollout, &wrong);
                    assert_ne!(
                        fixture.send("new-turn", input.clone()).await.0,
                        StatusCode::OK
                    );
                    assert_eq!(fixture.calls(), 0);
                    std::fs::write(&parent_path, &parent_bytes).unwrap();
                }
                write(&fixture.rollout, &rows);
                let (status, result) = fixture.send("new-turn", input.clone()).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "named={named}, marker={marker_role:?}, existing={existing}: {result}"
                );
                let messages = fixture.messages();
                let quote: Vec<Value> =
                    serde_json::from_str(messages[0]["parts"][1].as_str().unwrap()).unwrap();
                assert_eq!(quote.len(), old.len());
                if marker_role.is_some() {
                    assert_eq!(quote[1]["source"]["inherited"], true);
                    assert_eq!(quote[1]["role"], marker_role.unwrap());
                }
                assert_eq!(
                    messages
                        .iter()
                        .filter(|message| message["role"] == "user")
                        .count(),
                    1
                );
                assert_eq!(
                    messages.last().unwrap()["parts"],
                    json!(["Only the new referenced child request"])
                );
                assert_eq!(fixture.send("new-turn", input.clone()).await.1, result);
                assert_eq!(fixture.calls(), 1);
                let next = user("next", "next-turn", "Continue only new child work");
                rows.extend([
                    item(&result["output"][0], false),
                    event("task_complete", "new-turn"),
                    event("task_started", "next-turn"),
                    context("next-turn", &fixture.root),
                    item(&next, false),
                ]);
                paginated(&mut rows, Some(&position));
                write(&fixture.rollout, &rows);
                input.extend([result["output"][0].clone(), wire(&next)]);
                let (status, continued) = fixture.send("next-turn", input).await;
                assert_eq!(status, StatusCode::OK, "{continued}");
                assert_eq!(fixture.calls(), 2);
                assert_eq!(fixture.messages().len(), 1);
                assert_eq!(
                    fixture.messages()[0]["parts"],
                    json!(["Continue only new child work"])
                );
            }
        }
    }
}
