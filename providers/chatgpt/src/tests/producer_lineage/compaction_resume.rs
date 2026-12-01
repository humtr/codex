use super::*;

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

async fn send(fixture: &Fixture, metadata: Value, body: Value, retry: bool) -> (StatusCode, Value) {
    original_fixture_call(
        fixture.router.clone(),
        "fixture",
        "ignored",
        body,
        retry,
        Some(metadata),
    )
    .await
}

#[tokio::test]
async fn exact_retry_uses_predecessor_not_the_pending_compaction_or_following_operation() {
    for failure in ["test_fail_project_read", "test_reject_first"] {
        let mut fixture = Fixture::new();
        fixture
            .history
            .producer_routes
            .get_mut("fixture")
            .unwrap()
            .project_scope = Some(crate::producer::ProjectScope::Existing {
            project_id: "p1".into(),
        });
        let mut reply = json!({"state":"settled","assistant_text":"summary"});
        reply[failure] = json!(true);
        set_driver(&mut fixture, reply);
        let old = user("old-user", "old-turn", "Historical action");
        let old_answer = answer("old-answer", "Historical answer");
        let mut rows = vec![
            header(CHILD, "fixture-provider"),
            settings(CHILD, &fixture.root),
            event("task_started", "old-turn"),
            context("old-turn", &fixture.root),
            item(&old, false),
            item(&old_answer, false),
            event("task_complete", "old-turn"),
        ];
        write(&fixture.rollout, &rows);
        let frontier = fixture.route.capture_context(CHILD, &[]).unwrap();
        fixture
            .store
            .as_ref()
            .unwrap()
            .adopt_producer_context(fixture.authority.clone(), frontier)
            .unwrap();
        rows.push(event("task_started", "new-turn"));
        write(&fixture.rollout, &rows);
        let mut metadata = stock_meta(CHILD, "new-turn", "user");
        metadata["request_kind"] = json!("compaction");
        metadata["compaction"] = json!({"trigger":"auto","reason":"context_limit","implementation":"responses","phase":"pre_turn","strategy":"memento"});
        let body = json!({"stream":false,"input":[wire(&old),old_answer,
            {"type":"message","role":"user","content":[{"type":"input_text","text":"Summarize only this context."}]}]});
        let first = send(&fixture, metadata.clone(), body.clone(), false).await;
        assert_ne!(first.0, StatusCode::OK, "{failure}: {}", first.1);
        let frozen = saved(&fixture);
        assert_eq!(frozen["originals"].as_array().unwrap().len(), 1);
        assert_eq!(fixture.calls(), usize::from(failure == "test_reject_first"));
        fixture.restart().await;
        let (status, checkpoint) =
            send(&fixture, metadata, body, failure == "test_reject_first").await;
        assert_eq!(status, StatusCode::OK, "initial/{failure}: {checkpoint}");
        assert_eq!(fixture.calls(), 1);
        let compacted = saved(&fixture);
        assert_eq!(
            compacted["originals"][0]["intent"],
            frozen["originals"][0]["intent"]
        );
        assert_eq!(
            compacted["originals"][0]["response_id"],
            frozen["originals"][0]["response_id"]
        );
        assert_eq!(compacted["native_rejections"], frozen["native_rejections"]);

        let summary = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:\nnew child answer";
        let mut summary_item = user("summary", "new-turn", summary);
        summary_item["internal_chat_message_metadata_passthrough"]["content_item_kinds"] =
            json!(["compaction.summary"]);
        summary_item["internal_chat_message_metadata_passthrough"]["content_item_metadata"] =
            json!([{"provenance":{"type":"harness"}}]);
        let fresh = user("fresh-user", "new-turn", "Only this new task");
        rows.extend([
            json!({"type":"compacted","payload":{"previous_window_id":"window-1","window_id":"window-2","compaction_response_id":checkpoint["id"],"message":summary,"replacement_history":[old,summary_item],
                "replacement_history_metadata":[{"client_authored":false,"retained_source":{"complete":true,"id":{"message_id":"old-user","turn_id":"old-turn","role":"user"}}},{"client_authored":false}]}}),
            context("new-turn", &fixture.root),
            item(&fresh, false),
        ]);
        write(&fixture.rollout, &rows);
        let mut metadata = stock_meta(CHILD, "new-turn", "user");
        metadata["context_window_id"] = json!("window-2");
        let body = json!({"stream":false,"input":[wire(&old),wire(&summary_item),wire(&fresh)]});
        let mut reply =
            json!({"state":"settled","assistant_text":"new answer","remote_head":"after-adoption"});
        reply[failure] = json!(true);
        set_driver(&mut fixture, reply);
        let first = send(&fixture, metadata.clone(), body.clone(), false).await;
        let rejected = failure == "test_reject_first";
        if rejected {
            assert_ne!(
                first.0,
                StatusCode::OK,
                "after adoption/{failure}: {}",
                first.1
            );
            assert_eq!(fixture.driver.fixture_effects.load(Ordering::SeqCst), 0);
        } else {
            // After the checkpoint binds the destination, its project metadata
            // is no longer an admission prerequisite. Exact restart replay must
            // return this one completed effect without another Native send.
            assert_eq!(
                first.0,
                StatusCode::OK,
                "after adoption/{failure}: {}",
                first.1
            );
            assert_eq!(
                fixture.driver.fixture_project_reads.load(Ordering::SeqCst),
                0
            );
            assert_eq!(fixture.driver.fixture_effects.load(Ordering::SeqCst), 1);
            assert_eq!(fixture.messages().len(), 1);
            assert_eq!(
                fixture.messages()[0]["parts"],
                json!(["Only this new task"])
            );
        }
        let frozen = saved(&fixture);
        assert_eq!(frozen["originals"].as_array().unwrap().len(), 2);
        assert_eq!(fixture.calls(), 1);
        fixture.restart().await;
        set_driver(
            &mut fixture,
            json!({"state":"settled","assistant_text":"new answer","remote_head":"after-adoption-restart"}),
        );
        let (status, result) = send(&fixture, metadata.clone(), body.clone(), rejected).await;
        assert_eq!(status, StatusCode::OK, "after adoption/{failure}: {result}");
        assert_eq!(fixture.calls(), usize::from(rejected));
        assert_eq!(
            fixture.driver.fixture_effects.load(Ordering::SeqCst),
            usize::from(rejected)
        );
        if rejected {
            assert_eq!(fixture.messages().len(), 1);
            assert_eq!(
                fixture.messages()[0]["parts"],
                json!(["Only this new task"])
            );
        } else {
            assert_eq!(result, first.1);
        }
        let after = saved(&fixture);
        if !rejected {
            assert_eq!(after, frozen);
        }
        assert_eq!(after["originals"].as_array().unwrap().len(), 2);
        assert_eq!(after["originals"][0], frozen["originals"][0]);
        assert_eq!(
            after["originals"][1]["intent"],
            frozen["originals"][1]["intent"]
        );
        assert_eq!(
            after["originals"][1]["response_id"],
            frozen["originals"][1]["response_id"]
        );
        assert_eq!(after["native_rejections"], frozen["native_rejections"]);
        assert_eq!(
            send(&fixture, metadata, body, false).await,
            (StatusCode::OK, result)
        );
        assert_eq!(fixture.calls(), usize::from(rejected));
    }
}
