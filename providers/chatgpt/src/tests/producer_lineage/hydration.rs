use super::*;
use std::os::unix::fs::MetadataExt;

const COLD: &str = "child-initial-window";
const FORK: &str = "parent-initial-window";
const DEEP: &str = "grand-initial-window";

fn saved(fixture: &Fixture) -> Value {
    serde_json::from_slice(&std::fs::read(fixture.state.join("response_threads.json")).unwrap())
        .unwrap()
}
fn set_driver(fixture: &mut Fixture, reply: Value) {
    fixture.driver = MockDriver::new(reply);
    fixture.router = original_fixture_router(
        fixture.store.as_ref().unwrap().clone(),
        fixture.driver.clone(),
        fixture.history.clone(),
    );
}

struct Fork {
    fixture: Fixture,
    leaf: Vec<Value>,
    parent: Vec<Value>,
    parent_path: PathBuf,
    position: Option<Value>,
    input: Vec<Value>,
}
impl Fork {
    fn new(referenced: bool, nested: bool) -> Self {
        let fixture = Fixture::new();
        fixture
            .store
            .as_ref()
            .unwrap()
            .provision_producer_cohort(fixture.authority.clone())
            .unwrap();
        let parent_path = fixture
            .root
            .join(format!("rollout-2026-11-30T00-00-01-{PARENT}.jsonl"));
        let mut inherited = Vec::new();
        let mut base = None;
        if nested {
            assert!(referenced);
            let grand_path = fixture
                .root
                .join(format!("rollout-2026-11-30T00-00-00-{GRAND}.jsonl"));
            let old = user("grand-user", "grand-turn", "Grand context");
            let mut grand = vec![
                header(GRAND, "grand-provider"),
                event("task_started", "grand-turn"),
                item(&old, false),
                event("task_complete", "grand-turn"),
            ];
            grand[0]["payload"]["context_window"]["window_id"] = json!(DEEP);
            paginated(&mut grand, None);
            let bytes = write(&grand_path, &grand);
            base = Some(bookmark(GRAND, &grand, &bytes));
            fixture.index(GRAND, &grand_path, "grand-provider");
            inherited.push(wire(&old));
        }
        let old = user("parent-user", "parent-turn", "Historical parent action");
        // Preserve the actual regression's blank and nonblank phased answers.
        let mut blank = answer("parent-blank", "");
        blank["phase"] = json!("final_answer");
        let mut previous = answer("parent-answer", "Historical public answer");
        previous["phase"] = json!("final_answer");
        let mut parent = vec![
            header(PARENT, "parent-provider"),
            event("task_started", "parent-turn"),
            item(&old, false),
            item(&blank, false),
            item(&previous, false),
            event("task_complete", "parent-turn"),
        ];
        parent[0]["payload"]["context_window"]["window_id"] = json!(FORK);
        if nested {
            parent[0]["payload"]["forked_from_id"] = json!(GRAND);
        }
        let position = if referenced {
            paginated(&mut parent, base.as_ref());
            let bytes = write(&parent_path, &parent);
            fixture.index(PARENT, &parent_path, "parent-provider");
            Some(bookmark(PARENT, &parent, &bytes))
        } else {
            None
        };
        inherited.extend([wire(&old), blank, previous]);
        let mut leaf_header = header(CHILD, "fixture-provider");
        leaf_header["payload"]["context_window"]["window_id"] = json!(COLD);
        leaf_header["payload"]["forked_from_id"] = json!(PARENT);
        let mut leaf = vec![leaf_header];
        if !referenced {
            leaf.extend(parent.clone());
        }
        leaf.push(settings(CHILD, &fixture.root));
        let mut result = Self {
            fixture,
            leaf,
            parent,
            parent_path,
            position,
            input: inherited,
        };
        result.write();
        result
    }
    fn write(&mut self) {
        if let Some(position) = &self.position {
            paginated(&mut self.leaf, Some(position));
        }
        write(&self.fixture.rollout, &self.leaf);
    }
    fn start(&mut self, turn: &str, text: &str) {
        let new = user(&format!("{turn}-user"), turn, text);
        self.leaf.extend([
            event("task_started", turn),
            context(turn, &self.fixture.root),
            item(&new, false),
        ]);
        self.input.push(wire(&new));
        self.write();
    }
    fn finish(&mut self, turn: &str, response: &Value) {
        self.leaf.extend([
            item(&response["output"][0], false),
            event("task_complete", turn),
        ]);
        self.input.push(response["output"][0].clone());
        self.write();
    }
    fn metadata(&self, turn: &str, window: &str) -> Value {
        let mut result = stock_meta(CHILD, turn, "user");
        result["forked_from_thread_id"] = json!(PARENT);
        result["context_window_id"] = json!(window);
        result["history_initialization"] = json!("cold_resume");
        result
    }
    async fn send(&self, turn: &str, window: &str) -> (StatusCode, Value) {
        self.fixture
            .send_metadata(self.metadata(turn, window), self.input.clone())
            .await
    }
    fn state(&self) -> Value {
        saved(&self.fixture)
    }
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.fixture.state.join("response_threads.json")).unwrap()
    }
}

#[tokio::test]
async fn source_windows_follow_real_fork_then_cold_resume_without_prefix_reset() {
    for referenced in [false, true] {
        let mut fork = Fork::new(referenced, referenced);
        fork.start("first", "Only the fresh fork request");
        for window in ["unrelated-window", DEEP] {
            let (status, error) = fork.send("first", window).await;
            assert_ne!(status, StatusCode::OK, "{window}: {error}");
            assert_eq!(fork.fixture.calls(), 0);
        }
        let mut metadata = fork.metadata("first", FORK);
        // Request-only initialization labels are not source authority.
        metadata["history_initialization"] = json!("cold_resume");
        let (status, first) = fork
            .fixture
            .send_metadata(metadata, fork.input.clone())
            .await;
        assert_eq!(status, StatusCode::OK, "{referenced}: {first}");
        let frozen = fork.state();
        let first_input = fork.input.clone();
        assert_eq!(frozen["originals"][0]["request"]["window"], FORK);
        assert_eq!(
            frozen["originals"][0]["covered"].as_array().unwrap().len(),
            1
        );
        let messages = fork.fixture.messages();
        assert_eq!(
            messages
                .iter()
                .filter(|item| item["role"] == "user")
                .count(),
            1
        );
        let quoted: Vec<Value> =
            serde_json::from_str(messages[0]["parts"][1].as_str().unwrap()).unwrap();
        assert!(quoted
            .iter()
            .all(|item| item["source"]["context_window_id"] == FORK));
        assert_eq!(fork.send("first", FORK).await.1, first);
        let before = fork.bytes();
        assert_ne!(fork.send("first", COLD).await.0, StatusCode::OK);
        assert_eq!(fork.bytes(), before);
        assert_eq!(fork.fixture.calls(), 1);
        fork.finish("first", &first);
        fork.fixture.restart().await;
        assert_eq!(
            fork.fixture
                .send_metadata(fork.metadata("first", FORK), first_input)
                .await
                .1,
            first
        );
        assert_eq!(fork.fixture.calls(), 0);
        fork.start("second", "Only the new resumed request");
        let mut short = fork.input.clone();
        short.remove(0);
        let (status, error) = fork
            .fixture
            .send_metadata(fork.metadata("second", COLD), short)
            .await;
        assert_ne!(status, StatusCode::OK, "short prefix: {error}");
        let mut changed = fork.input.clone();
        changed[0]["content"][0]["text"] = json!("Changed source history");
        assert_ne!(
            fork.fixture
                .send_metadata(fork.metadata("second", COLD), changed)
                .await
                .0,
            StatusCode::OK
        );
        let mut no_new = fork.input.clone();
        no_new.pop();
        assert_ne!(
            fork.fixture
                .send_metadata(fork.metadata("second", COLD), no_new)
                .await
                .0,
            StatusCode::OK
        );
        assert_eq!(fork.fixture.calls(), 0);
        assert_eq!(fork.state()["originals"].as_array().unwrap().len(), 1);
        let (status, second) = fork.send("second", COLD).await;
        assert_eq!(status, StatusCode::OK, "cold resume: {second}");
        assert_eq!(fork.fixture.calls(), 1);
        assert_eq!(fork.fixture.messages().len(), 1);
        assert_eq!(
            fork.fixture.messages()[0]["parts"],
            json!(["Only the new resumed request"])
        );
        let state = fork.state();
        assert_eq!(state["originals"].as_array().unwrap().len(), 2);
        assert_eq!(state["originals"][0], frozen["originals"][0]);
        assert_eq!(state["originals"][1]["request"]["window"], COLD);
        assert_eq!(
            state["originals"][1]["intent"]["prior"]["response_id"],
            first["id"]
        );
        assert_eq!(state["native_admissions"].as_array().unwrap().len(), 0);
        assert_eq!(fork.send("second", COLD).await.1, second);
        assert_ne!(fork.send("second", FORK).await.0, StatusCode::OK);
        assert_eq!(fork.fixture.calls(), 1);
    }
}

#[tokio::test]
async fn source_windows_require_the_same_owner_bookmark_and_physical_leaf() {
    let mut fork = Fork::new(true, false);
    fork.start("first", "First fresh request");
    let original_leaf = fork.leaf.clone();
    let original_position = fork.position.clone().unwrap();
    for field in ["end_byte_offset", "end_ordinal_exclusive"] {
        fork.position.as_mut().unwrap()[field] =
            json!(original_position[field].as_u64().unwrap() + 1);
        fork.write();
        assert_ne!(fork.send("first", FORK).await.0, StatusCode::OK);
        assert_eq!(fork.fixture.calls(), 0);
        fork.position = Some(original_position.clone());
    }
    fork.leaf = original_leaf;
    fork.leaf[0]["payload"]["forked_from_id"] = json!(OTHER);
    fork.write();
    assert_ne!(fork.send("first", FORK).await.0, StatusCode::OK);
    fork.leaf[0]["payload"]["forked_from_id"] = json!(PARENT);
    fork.write();
    let (status, first) = fork.send("first", FORK).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    fork.finish("first", &first);
    fork.start("second", "Second fresh request");
    let old = fork.fixture.rollout.with_extension("saved");
    let bytes = std::fs::read(&fork.fixture.rollout).unwrap();
    let inode = std::fs::metadata(&fork.fixture.rollout).unwrap().ino();
    std::fs::rename(&fork.fixture.rollout, &old).unwrap();
    std::fs::write(&fork.fixture.rollout, bytes).unwrap();
    assert_ne!(
        std::fs::metadata(&fork.fixture.rollout).unwrap().ino(),
        inode
    );
    let before = fork.bytes();
    assert_ne!(fork.send("second", COLD).await.0, StatusCode::OK);
    assert_eq!(fork.fixture.calls(), 1);
    assert_eq!(fork.bytes(), before);
}

#[tokio::test]
async fn source_windows_cannot_bypass_pending_or_unknown_originals() {
    for failure in ["test_fail_project_read", "test_unknown"] {
        let mut fork = Fork::new(true, false);
        fork.fixture
            .history
            .producer_routes
            .get_mut("fixture")
            .unwrap()
            .project_scope = Some(crate::producer::ProjectScope::Existing {
            project_id: "p1".into(),
        });
        let mut reply = json!({"state":"settled","assistant_text":"unused"});
        reply[failure] = json!(true);
        set_driver(&mut fork.fixture, reply);
        fork.start("first", "Possibly unsettled operation");
        assert_ne!(fork.send("first", FORK).await.0, StatusCode::OK);
        let effects = fork.fixture.calls();
        let frozen = fork.state();
        assert_eq!(frozen["originals"].as_array().unwrap().len(), 1);
        assert_ne!(fork.send("first", COLD).await.0, StatusCode::OK);
        fork.leaf.push(event("task_complete", "first"));
        fork.start("second", "Must wait for the original");
        assert_ne!(fork.send("second", COLD).await.0, StatusCode::OK);
        assert_eq!(fork.fixture.calls(), effects);
        assert_eq!(fork.state()["originals"], frozen["originals"]);
    }
}

#[tokio::test]
async fn inherited_checkpoint_replaces_seeds_and_unsupported_history_adds_no_alias() {
    for kind in ["complete", "empty", "rollback", "legacy"] {
        let mut fork = Fork::new(true, false);
        let retained = fork.parent[2]["payload"].clone();
        fork.parent.push(json!({"type":"compacted","payload":{
            "window_number":1,"first_window_id":FORK,"previous_window_id":FORK,
            "window_id":"checkpoint-window","replacement_history":[retained],
            "replacement_history_metadata":[{"inherited_user_message":true}]}}));
        if kind == "empty" {
            fork.parent.last_mut().unwrap()["payload"]["replacement_history"] = json!([]);
            fork.parent.last_mut().unwrap()["payload"]["replacement_history_metadata"] = json!([]);
        }
        if kind == "rollback" {
            fork.parent.push(
                json!({"type":"event_msg","payload":{"type":"thread_rolled_back","num_turns":1}}),
            );
        } else if kind == "legacy" {
            fork.parent.last_mut().unwrap()["payload"]
                .as_object_mut()
                .unwrap()
                .remove("window_number");
        }
        paginated(&mut fork.parent, None);
        let bytes = write(&fork.parent_path, &fork.parent);
        fork.position = Some(bookmark(PARENT, &fork.parent, &bytes));
        fork.input = if kind == "empty" {
            vec![]
        } else {
            vec![wire(&retained)]
        };
        fork.start("first", "A genuinely new request");
        if matches!(kind, "complete" | "empty") {
            for stale in [FORK, COLD, DEEP] {
                assert_ne!(fork.send("first", stale).await.0, StatusCode::OK);
            }
            assert_eq!(fork.fixture.calls(), 0);
            let (status, response) = fork.send("first", "checkpoint-window").await;
            assert_eq!(status, StatusCode::OK, "{response}");
            assert_eq!(fork.fixture.calls(), 1);
        } else {
            assert_ne!(fork.send("first", FORK).await.0, StatusCode::OK);
            assert_eq!(fork.fixture.calls(), 0);
            // Unsupported alias reconstruction does not repeal the existing
            // single cold-window source path or invent a checkpoint alternate.
            let (status, response) = fork.send("first", COLD).await;
            assert_eq!(status, StatusCode::OK, "{kind}: {response}");
        }
    }
}

#[tokio::test]
async fn explicit_context_frontier_keeps_its_cold_window_and_bytes() {
    let mut fork = Fork::new(true, false);
    // Make an ordinary old child task, then explicitly capture it as context.
    fork.start("old-child", "Old child request");
    fork.leaf.push(event("task_complete", "old-child"));
    fork.write();
    let frontier = fork.fixture.route.capture_context(CHILD, &[]).unwrap();
    assert_eq!(frontier.window, COLD);
    fork.fixture
        .store
        .as_ref()
        .unwrap()
        .adopt_producer_context(fork.fixture.authority.clone(), frontier.clone())
        .unwrap();
    let frozen = fork.state()["producer_cohorts"].clone();
    fork.start("first", "Only after the exact captured frontier");
    assert_ne!(fork.send("first", FORK).await.0, StatusCode::OK);
    assert_eq!(fork.fixture.calls(), 0);
    let (status, first) = fork.send("first", COLD).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(fork.state()["producer_cohorts"], frozen);
    fork.fixture.restart().await;
    assert_eq!(fork.send("first", COLD).await.1, first);
    assert_eq!(fork.fixture.calls(), 0);
    assert_eq!(fork.state()["producer_cohorts"], frozen);
}

#[tokio::test]
async fn legacy_captured_checkpoint_without_initial_window_remains_usable() {
    let fixture = Fixture::new();
    let old = user("old-user", "old-turn", "Old source input");
    let mut source_header = header(CHILD, "fixture-provider");
    source_header["payload"]
        .as_object_mut()
        .unwrap()
        .remove("context_window");
    let mut rows = vec![
        source_header,
        settings(CHILD, &fixture.root),
        event("task_started", "old-turn"),
        context("old-turn", &fixture.root),
        json!({"type":"compacted","payload":{"previous_window_id":null,
            "window_id":"window-1","replacement_history":[old]}}),
        event("task_complete", "old-turn"),
    ];
    write(&fixture.rollout, &rows);
    let frontier = fixture.route.capture_context(CHILD, &[]).unwrap();
    assert_eq!(frontier.window, "window-1");
    fixture
        .store
        .as_ref()
        .unwrap()
        .adopt_producer_context(fixture.authority.clone(), frontier)
        .unwrap();
    let frozen = saved(&fixture)["producer_cohorts"].clone();
    let fresh = user("fresh-user", "fresh-turn", "New input after legacy capture");
    rows.extend([
        event("task_started", "fresh-turn"),
        context("fresh-turn", &fixture.root),
        item(&fresh, false),
    ]);
    write(&fixture.rollout, &rows);
    let (status, response) = fixture
        .send_metadata(
            stock_meta(CHILD, "fresh-turn", "user"),
            vec![wire(&old), wire(&fresh)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(fixture.calls(), 1);
    assert_eq!(
        fixture.messages().last().unwrap()["parts"],
        json!(["New input after legacy capture"])
    );
    assert_eq!(saved(&fixture)["producer_cohorts"], frozen);
}

#[tokio::test]
async fn owned_checkpoint_uses_fork_predecessor_then_removes_all_hydration_aliases() {
    let mut fork = Fork::new(true, false);
    fork.start("first", "First child request");
    let (status, first) = fork.send("first", FORK).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let original = fork.state()["originals"][0].clone();
    fork.finish("first", &first);
    fork.leaf.push(event("task_started", "compact-turn"));
    fork.write();
    let mut metadata = fork.metadata("compact-turn", FORK);
    metadata["request_kind"] = json!("compaction");
    metadata["compaction"] = json!({"trigger":"auto","reason":"context_limit",
        "implementation":"responses","phase":"pre_turn","strategy":"memento"});
    let mut input = fork.input.clone();
    input.push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":"Summarize this exact context."}]}));
    let (status, compacted) = fork.fixture.send_metadata(metadata, input).await;
    assert_eq!(status, StatusCode::OK, "{compacted}");
    assert_eq!(fork.fixture.calls(), 2);
    let originals = fork.state()["originals"].clone();
    let summary = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:\nnew child answer";
    let mut summary_item = user("checkpoint-summary", "compact-turn", summary);
    summary_item["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
        json!(["compaction.summary"]);
    summary_item["internal_chat_message_metadata_passthrough"]["content_item_metadata"] =
        json!([{"provenance":{"type":"harness"}}]);
    fork.leaf.push(json!({"type":"compacted","payload":{
        "previous_window_id":FORK,"window_id":"child-checkpoint-window","window_number":1,
        "compaction_response_id":compacted["id"],"message":summary,
        "replacement_history":[summary_item],"replacement_history_metadata":[{"client_authored":false}]}}));
    let fresh = user(
        "after-checkpoint",
        "compact-turn",
        "Only the new post-compaction task",
    );
    fork.leaf.extend([
        context("compact-turn", &fork.fixture.root),
        item(&fresh, false),
    ]);
    fork.input = vec![wire(&summary_item), wire(&fresh)];
    fork.write();
    for stale in [FORK, COLD] {
        assert_ne!(fork.send("compact-turn", stale).await.0, StatusCode::OK);
        assert_eq!(fork.fixture.calls(), 2);
        assert_eq!(fork.state()["originals"], originals);
    }
    let (status, response) = fork.send("compact-turn", "child-checkpoint-window").await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(fork.fixture.calls(), 3);
    assert_eq!(fork.fixture.messages().len(), 1);
    assert_eq!(
        fork.fixture.messages()[0]["parts"],
        json!(["Only the new post-compaction task"])
    );
    let state = fork.state();
    assert_eq!(state["originals"].as_array().unwrap().len(), 3);
    assert_eq!(state["originals"][0], original);
    assert_eq!(state["originals"][1], originals[1]);
    assert_eq!(
        state["originals"][2]["request"]["window"],
        "child-checkpoint-window"
    );
    fork.finish("compact-turn", &response);
    // Capture must accept the actual FORK predecessor before choosing its
    // deterministic final cold-resume view. No obsolete seed survives it.
    let frontier = fork.fixture.route.capture_context(CHILD, &[]).unwrap();
    assert_eq!(frontier.window, "child-checkpoint-window");
}
