use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

struct LegacySource {
    root: PathBuf,
    state: PathBuf,
    rollout: PathBuf,
    _owner: CoreOwnerFixture,
    rows: Vec<Value>,
    old: Vec<Value>,
    history: config::HistoryConfig,
    authority: crate::producer::ProducerAuthority,
    persistent: crate::producer::PersistentRoute,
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

impl LegacySource {
    fn new(request_prefix: bool, defect: Option<&str>) -> Self {
        let root =
            std::env::temp_dir().join(format!("legacy-context-{}", config::random_hex(6).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let state = root.join("state");
        config::ensure_private_dir(&state).unwrap();
        let rollout = root.join("legacy.jsonl");
        let owner = CoreOwnerFixture::new(&root);
        owner.set_thread("legacy", &rollout, "fixture-provider");
        let mut history = producer_history(Default::default());
        let route = history.producer_routes.get_mut("fixture").unwrap();
        route.clean_wire_only = false;
        route.persistent = Some(crate::producer::PersistentRoute {
            owner: Some(owner.binding()),
            sqlite_index: None,
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        });
        let persistent = route.persistent.clone().unwrap();
        let authority = crate::producer::ProducerAuthority::from_route("fixture", route);
        let old = vec![
            user("old-user", "old-turn", "An earlier authorized task"),
            json!({"type":"message","id":"old-answer","role":"assistant",
                "content":[{"type":"output_text","text":"The published earlier answer"}]}),
        ];
        let canonical = crate::turn::canonical_input(&json!({"input":old})).unwrap();
        // This is the real v3 persisted representation. There is no Original,
        // Native receipt, nonce, user identity, or fabricated selection in it.
        let mut entry = json!({"chat_id":"legacy-chat","account_id":"acct-1","project_id":"p1",
            "input_len":2,"prefix_sha256":crate::session::prefix_extend([0;32], &canonical),
            "native":{"response_id":"legacy-response","remote_head":"legacy-head",
                "request_input_len":if request_prefix {1} else {0},
                "request_input_sha256":if request_prefix {crate::session::prefix_extend([0;32], &canonical[..1])} else {[0;32]},
                "output_unavailable":false}});
        match defect {
            Some("missing_head") => entry["native"]["remote_head"] = Value::Null,
            Some("zero_prefix") => entry["prefix_sha256"] = json!(vec![0; 32]),
            Some("changed_prefix") => entry["prefix_sha256"] = json!(vec![7; 32]),
            Some("different_account") => entry["account_id"] = json!("other-account"),
            _ => {}
        }
        std::fs::write(
            state.join("response_threads.json"),
            serde_json::to_vec(&json!({"schema_version":3,
                "entries":[["session:legacy",entry]],"title_attempts":[]}))
            .unwrap(),
        )
        .unwrap();
        std::fs::set_permissions(
            state.join("response_threads.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let mut rows = vec![
            json!({"type":"session_meta","payload":{"id":"legacy","session_id":"legacy",
                "model_provider":"fixture-provider","thread_source":"user",
                "context_window":{"window_id":"window-1"}}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old-turn"}}),
            json!({"type":"turn_context","payload":{"turn_id":"old-turn","cwd":root}}),
        ];
        rows.extend(
            old.iter()
                .map(|item| json!({"type":"response_item","payload":item})),
        );
        rows.push(
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"old-turn"}}),
        );
        let source = Self {
            root,
            state,
            rollout,
            _owner: owner,
            rows,
            old,
            history,
            authority,
            persistent,
        };
        source.write();
        source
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

    fn import(&self, store: &crate::session::ResponseThreadMap) -> Result<()> {
        let frontier = self.persistent.capture_context("legacy", &[])?;
        store.adopt_producer_context(self.authority.clone(), frontier)
    }

    fn append(&mut self, turn: &str) -> Value {
        let current = user("new-user", turn, "Only this new task may execute");
        self.rows.extend([
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn}}),
            json!({"type":"turn_context","payload":{"turn_id":turn,"cwd":self.root}}),
            json!({"type":"response_item","payload":current}),
        ]);
        self.write();
        let mut input: Vec<_> = self.old.iter().map(wire).collect();
        input.push(wire(&current));
        json!({"stream":false,"model":"gpt-6-2","reasoning":{"effort":"high"},"input":input})
    }

    fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.state.join("response_threads.json")).unwrap())
            .unwrap()
    }
}

impl Drop for LegacySource {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.root).unwrap();
    }
}

#[tokio::test]
async fn explicit_context_preserves_v3_native_anchor_and_creates_only_the_new_original() {
    for request_prefix in [false, true] {
        let mut source = LegacySource::new(request_prefix, None);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
        let before = serde_json::to_value(store.get("session:legacy").unwrap()).unwrap();
        source.import(&store).unwrap();
        assert_eq!(
            serde_json::to_value(store.get("session:legacy").unwrap()).unwrap(),
            before
        );
        let adopted = source.saved();
        assert!(adopted["originals"].as_array().unwrap().is_empty());
        assert!(adopted["native_selections"].as_array().unwrap().is_empty());
        assert!(adopted["native_admissions"].as_array().unwrap().is_empty());
        let body = source.append("new-turn");
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"A new answer"}));
        let router = original_fixture_router(store.clone(), driver.clone(), source.history.clone());
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "ignored",
            body.clone(),
            false,
            Some(stock_meta("legacy", "new-turn", "user")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["chat_id"], "legacy-chat");
        assert_eq!(sent["project_id"], "p1");
        assert_eq!(sent["expected_account_id"], "acct-1");
        assert_eq!(sent["expected_user_id"], "user-1");
        assert_eq!(sent["native_candidate"]["parent_message_id"], "legacy-head");
        let messages = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(
            messages[0]["parts"],
            json!(["Only this new task may execute"])
        );
        let saved = source.saved();
        assert_eq!(saved["originals"].as_array().unwrap().len(), 1);
        assert_eq!(saved["native_selections"].as_array().unwrap().len(), 1);
        let original = &saved["originals"][0];
        assert_eq!(original["intent"]["prior"]["chat_id"], "legacy-chat");
        assert_eq!(original["intent"]["prior"]["head"], "legacy-head");
        assert_eq!(original["intent"]["prior"]["lane_id"], "legacy-response");
        assert_eq!(original["intent"]["prior"]["prefix"]["len"], 2);
        assert_eq!(
            original_fixture_call(
                router.clone(),
                "fixture",
                "ignored",
                body.clone(),
                false,
                Some(stock_meta("legacy", "new-turn", "user"))
            )
            .await
            .1,
            result
        );
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        drop(router);
        drop(driver);
        let weak = Arc::downgrade(&store);
        drop(store);
        await_fixture_store_drop(weak).await;
        let reopened = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
        let restarted =
            MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
        let router = original_fixture_router(reopened, restarted.clone(), source.history.clone());
        assert_eq!(
            original_fixture_call(
                router,
                "fixture",
                "ignored",
                body,
                false,
                Some(stock_meta("legacy", "new-turn", "user"))
            )
            .await
            .1,
            result
        );
        assert_eq!(restarted.fixture_calls.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn legacy_adoption_requires_positive_head_prefix_account_and_explicit_source_grant() {
    for defect in [
        "missing_head",
        "zero_prefix",
        "changed_prefix",
        "different_account",
        "no_grant",
    ] {
        let mut source = LegacySource::new(true, Some(defect));
        let store = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
        if matches!(defect, "missing_head" | "zero_prefix") {
            let before = source.saved();
            assert_eq!(
                source.import(&store).unwrap_err().code,
                "producer_context_conflict"
            );
            assert_eq!(source.saved(), before);
        } else if defect != "no_grant" {
            source.import(&store).unwrap();
        }
        let body = source.append("new-turn");
        let before = source.saved();
        let driver =
            MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
        let router = original_fixture_router(store, driver.clone(), source.history.clone());
        let (status, result) = original_fixture_call(
            router,
            "fixture",
            "ignored",
            body,
            false,
            Some(stock_meta("legacy", "new-turn", "user")),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "{defect}: {result}");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0, "{defect}");
        assert_eq!(
            driver.fixture_project_posts.load(Ordering::SeqCst),
            0,
            "{defect}"
        );
        assert_eq!(source.saved(), before, "{defect}");
    }
}

#[tokio::test]
async fn unknown_first_new_effect_keeps_legacy_anchor_and_never_replays_it() {
    let mut source = LegacySource::new(true, None);
    let store = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
    let before = serde_json::to_value(store.get("session:legacy").unwrap()).unwrap();
    source.import(&store).unwrap();
    let body = source.append("new-turn");
    let driver = MockDriver::new(json!({"state":"settled","test_unknown":true}));
    let router = original_fixture_router(store.clone(), driver.clone(), source.history.clone());
    for retry in [false, false, true] {
        let (status, _) = original_fixture_call(
            router.clone(),
            "fixture",
            "ignored",
            body.clone(),
            retry,
            Some(stock_meta("legacy", "new-turn", "user")),
        )
        .await;
        assert_ne!(status, StatusCode::OK);
    }
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        serde_json::to_value(store.get("session:legacy").unwrap()).unwrap(),
        before
    );
    let saved = source.saved();
    assert_eq!(saved["originals"].as_array().unwrap().len(), 1);
    assert_eq!(saved["native_admissions"].as_array().unwrap().len(), 1);
    assert!(saved["native_selections"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn legacy_first_new_original_resumes_its_own_pre_effect_failure() {
    for failure in ["test_fail_project_read", "test_reject_first"] {
        let mut source = LegacySource::new(true, None);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
        source.import(&store).unwrap();
        let body = source.append("new-turn");
        let mut reply = json!({"state":"settled","assistant_text":"Only the new effect succeeded"});
        reply[failure] = json!(true);
        let driver = MockDriver::new(reply);
        let router = original_fixture_router(store, driver.clone(), source.history.clone());
        let first = original_fixture_call(
            router.clone(),
            "fixture",
            "ignored",
            body.clone(),
            false,
            Some(stock_meta("legacy", "new-turn", "user")),
        )
        .await;
        let rejected = failure == "test_reject_first";
        if rejected {
            assert_ne!(first.0, StatusCode::OK, "{failure}: {}", first.1);
            assert_eq!(
                source.saved()["entries"][0][1]["native"]["remote_head"],
                "legacy-head"
            );
            assert_eq!(driver.fixture_effects.load(Ordering::SeqCst), 0);
        } else {
            // The imported binding owns its project. A failed metadata read
            // cannot block this first bound effect or create another Original.
            assert_eq!(first.0, StatusCode::OK, "{failure}: {}", first.1);
            assert_eq!(driver.fixture_project_reads.load(Ordering::SeqCst), 0);
            assert_eq!(driver.fixture_effects.load(Ordering::SeqCst), 1);
        }
        let frozen = source.saved();
        assert_eq!(frozen["originals"].as_array().unwrap().len(), 1);
        let second = original_fixture_call(
            router,
            "fixture",
            "ignored",
            body,
            true,
            Some(stock_meta("legacy", "new-turn", "user")),
        )
        .await;
        assert_eq!(second.0, StatusCode::OK, "{failure}: {}", second.1);
        let saved = source.saved();
        if !rejected {
            assert_eq!(second, first);
            assert_eq!(saved, frozen);
        }
        assert_eq!(saved["originals"].as_array().unwrap().len(), 1);
        assert_eq!(
            saved["originals"][0]["response_id"],
            frozen["originals"][0]["response_id"]
        );
        assert_eq!(saved["native_selections"].as_array().unwrap().len(), 1);
        assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
        assert_eq!(driver.fixture_effects.load(Ordering::SeqCst), 1);
        assert_eq!(
            driver.fixture_calls.load(Ordering::SeqCst),
            if rejected { 2 } else { 1 }
        );
    }
}

fn pending_for(field: &str, lane: &str) -> crate::session::NativeAdmission {
    crate::session::NativeAdmission {
        lane_id: lane.into(),
        nonce: config::random_hex(16).unwrap(),
        chat_id: (field == "chat_id").then(|| "legacy-chat".into()),
        source_chat: (field == "source_chat").then(|| "legacy-chat".into()),
        expected_account_id: Some("acct-1".into()),
        expected_user_id: Some("user-1".into()),
        expected_project_id: Some("p1".into()),
        strict_project: true,
        response_key: (field == "response_key").then(|| "session:legacy".into()),
        response_input: (field == "response_key").then_some(crate::session::NativeResponseInput {
            len: 2,
            digest: [4; 32],
        }),
        temporary: false,
        prepared: None,
        stop_confirmed: false,
    }
}

#[tokio::test]
async fn imported_legacy_grant_never_bypasses_preexisting_native_admission_or_late_conflict() {
    for boundary in ["response_key", "chat_id", "source_chat", "late_conflict"] {
        let mut source = LegacySource::new(true, None);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
        source.import(&store).unwrap();
        if boundary == "late_conflict" {
            for (index, lane) in ["legacy-response", "contradictory-lane"]
                .into_iter()
                .enumerate()
            {
                let admission = pending_for("chat_id", lane);
                store.reserve_native(admission.clone()).unwrap();
                let receipt = crate::session::NativeTurnReceipt::from_value(&json!({
                    "state":"settled","generating":false,"selection_settled":true,
                    "lane_id":lane,"chat_id":"legacy-chat","remote_head":"legacy-head","message_id":"legacy-head",
                    "selection":{"scope":"wire_only","picker_verified":false,"account_id":"acct-1","user_id":"user-1",
                    "project_id":"p1","catalog_scope":"gizmo","model":"gpt-6-2","thinking_effort":if index==0 {"high"} else {"max"}}
                })).unwrap();
                let prepared = crate::session::NativePrepared::from_value(&json!({
                    "parent_id":"earlier-parent","inputs":[{"id":"earlier-input","role":"user"}],
                    "selection":receipt.selection.value()}))
                .unwrap();
                store
                    .prepare_native(&admission.lane_id, &admission.nonce, prepared)
                    .unwrap();
                let result = store.record_native(receipt, Some(&admission.nonce));
                if index == 0 {
                    result.unwrap();
                } else {
                    assert_eq!(
                        result.unwrap_err().code,
                        "native_selection_receipt_conflict"
                    );
                }
            }
        } else {
            store
                .reserve_native(pending_for(boundary, "preexisting-unknown"))
                .unwrap();
        }
        let body = source.append("new-turn");
        let before = source.saved();
        let driver =
            MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
        let router = original_fixture_router(store, driver.clone(), source.history.clone());
        let (status, result) = original_fixture_call(
            router,
            "fixture",
            "ignored",
            body,
            false,
            Some(stock_meta("legacy", "new-turn", "user")),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "{boundary}: {result}");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
        assert_eq!(source.saved(), before, "{boundary}");
    }
}

#[tokio::test]
async fn legacy_native_anchor_compacts_before_new_input_then_adopts_the_replacement_window() {
    let mut source = LegacySource::new(true, None);
    let store = Arc::new(crate::session::ResponseThreadMap::open(&source.state).unwrap());
    source.import(&store).unwrap();
    source.rows.extend([
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"legacy","thread_settings":{"cwd":source.root}}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new-turn"}}),
    ]);
    source.write();
    let mut metadata = stock_meta("legacy", "new-turn", "user");
    metadata["request_kind"] = json!("compaction");
    metadata["compaction"] = json!({"trigger":"auto","reason":"context_limit","implementation":"responses","phase":"pre_turn","strategy":"memento"});
    let mut input: Vec<_> = source.old.iter().map(wire).collect();
    input.push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":"Summarize existing context."}]}));
    let body =
        json!({"stream":false,"model":"gpt-6-2","reasoning":{"effort":"high"},"input":input});
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"compact result"}));
    let router = original_fixture_router(store.clone(), driver.clone(), source.history.clone());
    let (status, checkpoint) = original_fixture_call(
        router.clone(),
        "fixture",
        "ignored",
        body.clone(),
        false,
        Some(metadata.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{checkpoint}");
    let sent = driver.last_send.lock().unwrap().clone().unwrap();
    assert_eq!(sent["chat_id"], "legacy-chat");
    assert_eq!(sent["native_candidate"]["parent_message_id"], "legacy-head");
    let messages = sent["native_candidate"]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["hidden"], true);
    assert_eq!(messages[0]["parts"], json!(["Summarize existing context."]));
    assert_eq!(source.saved()["originals"][0]["covered"], json!([]));
    let summary = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:\ncompact result";
    let summary_item = json!({"type":"message","id":"summary","role":"user","content":[{"type":"input_text","text":summary}],
        "internal_chat_message_metadata_passthrough":{"turn_id":"new-turn","content_item_kinds":["compaction.summary"],"content_item_metadata":[{"provenance":{"type":"harness"}}]}});
    let fresh = user("new-user", "new-turn", "A new action after compaction");
    source.rows.extend([
        json!({"type":"compacted","payload":{"previous_window_id":"window-1","window_id":"window-2",
            "compaction_response_id":checkpoint["id"],"message":summary,"replacement_history":[source.old[0],summary_item],
            "replacement_history_metadata":[{"client_authored":false,"retained_source":{"complete":true,"id":{"message_id":"old-user","turn_id":"old-turn","role":"user"}}},{"client_authored":false}]}}),
        json!({"type":"turn_context","payload":{"turn_id":"new-turn","cwd":source.root}}),
        json!({"type":"response_item","payload":fresh}),
    ]);
    source.write();
    let mut resumed = stock_meta("legacy", "new-turn", "user");
    resumed["context_window_id"] = json!("window-2");
    let (status, answer) = original_fixture_call(router.clone(), "fixture", "ignored",
        json!({"stream":false,"model":"gpt-6-2","reasoning":{"effort":"high"},"input":[wire(&source.old[0]),wire(&summary_item),wire(&fresh)]}),
        false, Some(resumed)).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    let sent = driver.last_send.lock().unwrap().clone().unwrap();
    assert_eq!(sent["chat_id"], "legacy-chat");
    assert_eq!(
        sent["native_candidate"]["parent_message_id"],
        "fixture-head-1"
    );
    assert_eq!(
        sent["native_candidate"]["messages"][0]["parts"],
        json!(["A new action after compaction"])
    );
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        original_fixture_call(router, "fixture", "ignored", body, false, Some(metadata))
            .await
            .1,
        checkpoint
    );
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 2);
    assert_eq!(source.saved()["originals"].as_array().unwrap().len(), 2);
}
