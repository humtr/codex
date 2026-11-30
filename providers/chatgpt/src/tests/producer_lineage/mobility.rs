use super::*;
use std::os::unix::fs::MetadataExt;

struct Source {
    fixture: Fixture,
    rows: Vec<Value>,
    base: Option<Value>,
    ancestor: Option<PathBuf>,
    metadata: Value,
    input: Vec<Value>,
}

impl Source {
    fn new(captured: bool, inherited: bool, reply: Value) -> Self {
        let mut fixture = Fixture::new();
        let configured = fixture.history.producer_routes.get_mut("fixture").unwrap();
        configured.allow_local_stock = true;
        if reply["test_fail_project_read"] == true {
            configured.project_scope = Some(crate::producer::ProjectScope::Existing {
                project_id: "p1".into(),
            });
        }
        fixture.driver = MockDriver::new(reply);
        fixture.router = original_fixture_router(
            fixture.store.as_ref().unwrap().clone(),
            fixture.driver.clone(),
            fixture.history.clone(),
        );
        if !captured {
            fixture
                .store
                .as_ref()
                .unwrap()
                .provision_producer_cohort(fixture.authority.clone())
                .unwrap();
        }
        let mut leaf = header(CHILD, "fixture-provider");
        let mut metadata = stock_meta(CHILD, "new-turn", "user");
        let mut input = Vec::new();
        let mut ancestor = None;
        let mut base = None;
        if inherited {
            let path = fixture.root.join(format!(
                "rollout-2026-11-30T00-00-01-{PARENT}_{REVERT}.jsonl"
            ));
            let old = user("parent-old", "parent-turn", "Past parent data");
            let mut rows = vec![
                header(PARENT, "old-provider"),
                event("task_started", "parent-turn"),
                item(&old, false),
                event("task_complete", "parent-turn"),
            ];
            paginated(&mut rows, None);
            let bytes = write(&path, &rows);
            base = Some(bookmark(REVERT, &rows, &bytes));
            fixture.index(PARENT, &path, "old-provider");
            ancestor = Some(path);
            input.push(wire(&old));
            leaf["payload"]["forked_from_id"] = json!(PARENT);
            metadata["forked_from_thread_id"] = json!(PARENT);
        }
        let mut rows = vec![leaf, settings(CHILD, &fixture.root)];
        if captured {
            let old = user("leaf-old", "leaf-old-turn", "Past leaf data");
            let old_answer = answer("leaf-old-answer", "Past leaf answer");
            rows.extend([
                event("task_started", "leaf-old-turn"),
                context("leaf-old-turn", &fixture.root),
                item(&old, false),
                item(&old_answer, false),
                event("task_complete", "leaf-old-turn"),
            ]);
            input.extend([wire(&old), old_answer]);
            if base.is_some() {
                paginated(&mut rows, base.as_ref());
            }
            write(&fixture.rollout, &rows);
            let frontier = fixture.route.capture_context(CHILD, &[]).unwrap();
            fixture
                .store
                .as_ref()
                .unwrap()
                .adopt_producer_context(fixture.authority.clone(), frontier)
                .unwrap();
        }
        let fresh = user("new-leaf", "new-turn", "Execute only this new leaf task");
        rows.extend([
            event("task_started", "new-turn"),
            context("new-turn", &fixture.root),
            item(&fresh, false),
        ]);
        input.push(wire(&fresh));
        let mut source = Self {
            fixture,
            rows,
            base,
            ancestor,
            metadata,
            input,
        };
        source.write();
        source
    }

    fn write(&mut self) {
        if self.base.is_some() {
            paginated(&mut self.rows, self.base.as_ref());
        }
        write(&self.fixture.rollout, &self.rows);
    }

    fn state_bytes(&self) -> Vec<u8> {
        std::fs::read(self.fixture.state.join("response_threads.json")).unwrap()
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&self.state_bytes()).unwrap()
    }

    fn move_leaf(&mut self, directory: &Path) {
        config::ensure_private_dir(directory).unwrap();
        let before = std::fs::metadata(&self.fixture.rollout).unwrap();
        let moved = directory.join(self.fixture.rollout.file_name().unwrap());
        std::fs::rename(&self.fixture.rollout, &moved).unwrap();
        let after = std::fs::metadata(&moved).unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        self.fixture.index(CHILD, &moved, "fixture-provider");
        self.fixture.rollout = moved;
    }

    fn move_ancestor(&mut self, directory: &Path) {
        config::ensure_private_dir(directory).unwrap();
        let old = self.ancestor.as_ref().unwrap();
        let before = std::fs::metadata(old).unwrap();
        let moved = directory.join(old.file_name().unwrap());
        std::fs::rename(old, &moved).unwrap();
        let after = std::fs::metadata(&moved).unwrap();
        assert_eq!((before.dev(), before.ino()), (after.dev(), after.ino()));
        self.fixture.index(PARENT, &moved, "old-provider");
        self.ancestor = Some(moved);
    }

    async fn send(&self, retry: bool, local: bool) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .header("content-type", "application/json")
            .header("x-codex-turn-metadata", self.metadata.to_string());
        if !local {
            request = request
                .header("x-codex-producer-route", "fixture")
                .header("x-codex-producer-token", FIXTURE_TOKEN);
        }
        if retry {
            request = request.header("x-codex-original-retry", "true");
        }
        let response = oneshot(
            self.fixture.router.clone(),
            request
                .body(Body::from(
                    json!({"stream":false,"input":self.input}).to_string(),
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

    fn next_turn(&mut self, response: &Value) {
        let next = user("next-leaf", "next-turn", "Continue only the new leaf task");
        self.rows.extend([
            item(&response["output"][0], false),
            event("task_complete", "new-turn"),
            event("task_started", "next-turn"),
            context("next-turn", &self.fixture.root),
            item(&next, false),
        ]);
        self.input
            .extend([response["output"][0].clone(), wire(&next)]);
        self.metadata["turn_id"] = json!("next-turn");
        self.write();
    }
}

#[tokio::test]
async fn archive_move_preserves_context_cached_result_and_next_turn_without_rewriting_pins() {
    for captured in [false, true] {
        for inherited in [false, true] {
            let mut source = Source::new(
                captured,
                inherited,
                json!({"state":"settled","assistant_text":"new answer"}),
            );
            let (status, first) = source.send(false, true).await;
            assert_eq!(status, StatusCode::OK, "{first}");
            let frozen = source.state();
            let unchanged = source.state_bytes();
            let archive = source.fixture.root.join("archived_sessions");
            source.move_leaf(&archive);
            if inherited {
                source.move_ancestor(&archive);
            }
            assert_eq!(
                source.send(false, true).await,
                (StatusCode::OK, first.clone())
            );
            assert_eq!(
                source.send(false, false).await,
                (StatusCode::OK, first.clone())
            );
            assert_eq!(source.state_bytes(), unchanged);
            assert_eq!(source.fixture.calls(), 1);
            source.fixture.restart().await;
            assert_eq!(
                source.send(false, true).await,
                (StatusCode::OK, first.clone())
            );
            assert_eq!(source.fixture.calls(), 0);
            assert_eq!(source.state_bytes(), unchanged);

            source.next_turn(&first);
            let (status, next) = source.send(false, true).await;
            assert_eq!(status, StatusCode::OK, "{captured}/{inherited}: {next}");
            assert_eq!(source.fixture.calls(), 1);
            assert_eq!(source.fixture.messages().len(), 1);
            assert_eq!(
                source.fixture.messages()[0]["parts"],
                json!(["Continue only the new leaf task"])
            );
            assert_eq!(
                source.state()["originals"][0]["intent"],
                frozen["originals"][0]["intent"]
            );
            assert_eq!(
                source.state()["producer_cohorts"],
                frozen["producer_cohorts"]
            );
            let root = source.fixture.root.clone();
            source.move_leaf(&root);
            if inherited {
                source.move_ancestor(&root);
            }
            let after = source.state_bytes();
            assert_eq!(source.send(false, true).await, (StatusCode::OK, next));
            assert_eq!(source.state_bytes(), after);
            assert_eq!(source.fixture.calls(), 1);
        }
    }
}

#[tokio::test]
async fn archive_move_resumes_only_exact_frozen_pre_effect_original() {
    for failure in ["test_fail_project_read", "test_reject_first"] {
        for captured in [false, true] {
            for inherited in [false, true] {
                let mut reply = json!({"state":"settled","assistant_text":"new answer"});
                reply[failure] = json!(true);
                let mut source = Source::new(captured, inherited, reply);
                let archive = source.fixture.root.join("archived_sessions");
                if captured {
                    // A captured frontier can predate the first Original's
                    // locator. Its path must not be rebased to that Original.
                    source.move_leaf(&archive);
                }
                let (status, error) = source.send(false, true).await;
                assert_ne!(status, StatusCode::OK, "{error}");
                let frozen = source.state();
                assert_eq!(frozen["originals"].as_array().unwrap().len(), 1);
                if captured {
                    let root = source.fixture.root.clone();
                    source.move_leaf(&root);
                } else {
                    source.move_leaf(&archive);
                }
                if captured && inherited {
                    source.move_ancestor(&archive);
                }
                source.fixture.restart().await;
                let (status, response) = source.send(failure == "test_reject_first", true).await;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "{failure}/{captured}/{inherited}: {response}"
                );
                assert_eq!(source.fixture.calls(), 1);
                let saved = source.state();
                assert_eq!(saved["originals"].as_array().unwrap().len(), 1);
                assert_eq!(
                    saved["originals"][0]["intent"],
                    frozen["originals"][0]["intent"]
                );
                assert_eq!(
                    saved["originals"][0]["response_id"],
                    frozen["originals"][0]["response_id"]
                );
                assert_eq!(saved["producer_cohorts"], frozen["producer_cohorts"]);
                assert_eq!(saved["native_rejections"], frozen["native_rejections"]);
                assert_eq!(source.send(false, true).await, (StatusCode::OK, response));
                assert_eq!(source.fixture.calls(), 1);
            }
        }
    }
}

#[tokio::test]
async fn archive_move_preserves_pre_user_compaction_original_and_captured_frontier() {
    for inherited in [false, true] {
        let mut source = Source::new(
            true,
            inherited,
            json!({"state":"settled","assistant_text":"summary","test_fail_project_read":true}),
        );
        // Core starts the task before its automatic compaction, but has not
        // recorded the current TurnContext or new user input yet.
        source.rows.truncate(source.rows.len() - 2);
        source.input.pop();
        source.input.push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":"Summarize the existing context only."}]}));
        source.metadata["request_kind"] = json!("compaction");
        source.metadata["compaction"] = json!({"trigger":"auto","reason":"model_downshift","implementation":"responses","phase":"pre_turn","strategy":"memento"});
        source.write();
        assert_ne!(source.send(false, true).await.0, StatusCode::OK);
        let frozen = source.state();
        assert_eq!(frozen["originals"].as_array().unwrap().len(), 1);
        assert_eq!(source.fixture.calls(), 0);
        let archive = source.fixture.root.join("archived_sessions");
        source.move_leaf(&archive);
        if inherited {
            source.move_ancestor(&archive);
        }
        source.fixture.restart().await;
        let (status, result) = source.send(false, true).await;
        assert_eq!(status, StatusCode::OK, "{inherited}: {result}");
        assert_eq!(source.fixture.calls(), 1);
        assert_eq!(
            source.state()["originals"][0]["intent"],
            frozen["originals"][0]["intent"]
        );
        assert_eq!(
            source.state()["producer_cohorts"],
            frozen["producer_cohorts"]
        );
        assert_eq!(
            source.fixture.messages().last().unwrap()["parts"],
            json!(["Summarize the existing context only."])
        );
        let after = source.state_bytes();
        assert_eq!(source.send(false, true).await, (StatusCode::OK, result));
        assert_eq!(source.fixture.calls(), 1);
        assert_eq!(source.state_bytes(), after);
    }
}

#[tokio::test]
async fn mobility_never_substitutes_new_inode_name_prefix_or_corpus() {
    let mut source = Source::new(
        true,
        true,
        json!({"state":"settled","assistant_text":"original answer"}),
    );
    let (status, first) = source.send(false, true).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let frozen = source.state_bytes();
    let leaf = source.fixture.rollout.clone();
    let leaf_bytes = std::fs::read(&leaf).unwrap();
    let archive = source.fixture.root.join("archived_sessions");
    config::ensure_private_dir(&archive).unwrap();
    let replacement = archive.join(leaf.file_name().unwrap());
    std::fs::write(&replacement, &leaf_bytes).unwrap();
    assert_ne!(
        std::fs::metadata(&leaf).unwrap().ino(),
        std::fs::metadata(&replacement).unwrap().ino()
    );
    source
        .fixture
        .index(CHILD, &replacement, "fixture-provider");
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);

    let wrong_name = source
        .fixture
        .root
        .join(format!("rollout-2026-11-30T00-00-00-{OTHER}.jsonl"));
    std::fs::rename(&leaf, &wrong_name).unwrap();
    source.fixture.index(CHILD, &wrong_name, "fixture-provider");
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);
    std::fs::rename(&wrong_name, &leaf).unwrap();
    source.fixture.index(CHILD, &leaf, "fixture-provider");

    // The logical thread stays the same, but a new physical rollout suffix
    // is a revert, not relocation of the Original's immutable locator.
    let reverted = source
        .fixture
        .root
        .join(format!("rollout-2026-11-30T00-00-00-{CHILD}_{OTHER}.jsonl"));
    std::fs::rename(&leaf, &reverted).unwrap();
    source.fixture.index(CHILD, &reverted, "fixture-provider");
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);
    std::fs::rename(&reverted, &leaf).unwrap();

    // Even an in-place compression preserving the inode cannot turn the
    // compressed name or representation into the frozen plain rollout.
    let compressed = leaf.with_extension("jsonl.zst");
    std::fs::write(&leaf, zstd::stream::encode_all(&leaf_bytes[..], 1).unwrap()).unwrap();
    std::fs::rename(&leaf, &compressed).unwrap();
    source.fixture.index(CHILD, &compressed, "fixture-provider");
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);
    std::fs::rename(&compressed, &leaf).unwrap();
    std::fs::write(&leaf, &leaf_bytes).unwrap();
    source.fixture.index(CHILD, &leaf, "fixture-provider");

    let mut changed = source.rows.clone();
    let old = changed
        .iter_mut()
        .find(|row| row["payload"]["id"] == "leaf-old")
        .unwrap();
    old["payload"]["content"][0]["text"] = json!("Changed historical context");
    write(&leaf, &changed);
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);
    std::fs::write(&leaf, &leaf_bytes).unwrap();

    let ancestor = source.ancestor.as_ref().unwrap().clone();
    let ancestor_bytes = std::fs::read(&ancestor).unwrap();
    let replacement_ancestor = archive.join(ancestor.file_name().unwrap());
    std::fs::write(&replacement_ancestor, &ancestor_bytes).unwrap();
    // The old locator is gone; the exact logical index now points to an
    // identical-byte replacement with a different inode. It cannot recover.
    let hidden = source.fixture.root.join("retained-parent.jsonl");
    std::fs::rename(&ancestor, &hidden).unwrap();
    source
        .fixture
        .index(PARENT, &replacement_ancestor, "old-provider");
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);
    std::fs::rename(&hidden, &ancestor).unwrap();
    source.fixture.index(PARENT, &ancestor, "old-provider");

    let outside =
        std::env::temp_dir().join(format!("outside-corpus-{}", config::random_hex(6).unwrap()));
    source.move_leaf(&outside);
    assert_ne!(source.send(false, true).await.0, StatusCode::OK);
    let root = source.fixture.root.clone();
    source.move_leaf(&root);
    std::fs::remove_dir(&outside).unwrap();
    assert_eq!(source.send(false, true).await, (StatusCode::OK, first));
    assert_eq!(source.fixture.calls(), 1);
    assert_eq!(source.state_bytes(), frozen);
}

#[tokio::test]
async fn mobility_does_not_recreate_missing_inherited_pins_or_change_frozen_evidence() {
    for move_parent in [false, true] {
        let mut source = Source::new(
            false,
            move_parent,
            json!({"state":"settled","assistant_text":"new answer","test_fail_project_read":true}),
        );
        assert_ne!(source.send(false, true).await.0, StatusCode::OK);
        let frozen = source.state_bytes();
        let archive = source.fixture.root.join("archived_sessions");
        source.move_leaf(&archive);
        if move_parent {
            // A fresh inherited frontier was never durably captured. Its
            // old ancestor locator cannot be reconstructed from a digest.
            source.move_ancestor(&archive);
        } else {
            let context = source
                .rows
                .iter_mut()
                .find(|row| row["type"] == "turn_context")
                .unwrap();
            context["payload"]["cwd"] = json!(archive);
            source.write();
        }
        assert_ne!(source.send(false, true).await.0, StatusCode::OK);
        assert_eq!(source.fixture.calls(), 0);
        assert_eq!(source.state_bytes(), frozen);
    }
}
