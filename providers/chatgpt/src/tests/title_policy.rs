use super::*;
use std::sync::atomic::Ordering;

#[tokio::test]
async fn historical_title_results_and_unknown_effects_precede_new_policy_admission() {
    for state in ["completed", "projection_lost", "unknown", "rejected"] {
        let root = std::env::temp_dir().join(format!(
            "historical-title-{}",
            config::random_hex(8).unwrap()
        ));
        config::ensure_private_dir(&root).unwrap();
        let history = producer_history(Default::default());
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        store
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture",
                &history.producer_routes["fixture"],
            ))
            .unwrap();
        let driver = MockDriver::new(json!({"state":"settled",
            "assistant_text":"{\"title\":\"Retained title\"}",
            "test_lose_projection":state == "projection_lost",
            "test_unknown":state == "unknown",
            "test_reject_first":state == "rejected"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
        let mut body = json!({"input":"A synthetic historical utility request","stream":false,
            "text":{"format":{"type":"json_object"}}});
        let (status, _) = original_fixture_call(
            router.clone(),
            "fixture",
            "historical-title",
            body.clone(),
            false,
            Some(stock_meta(
                "historical-thread",
                "historical-turn",
                "memory_generation",
            )),
        )
        .await;
        assert_eq!(status.is_success(), state == "completed");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        let weak = Arc::downgrade(&store);
        drop(router);
        drop(driver);
        drop(store);
        await_fixture_store_drop(weak).await;

        // Reproduce a coherent pre-policy title record in this disposable
        // fixture. Both utilities use the same temporary native owner and
        // projection. Only the original's declared purpose/identity differs;
        // retain every native attempt, settlement, result and uncertainty.
        // No production path can create this record by bypassing the gate.
        let metadata = stock_meta("historical-thread", "historical-turn", "thread_title");
        let request = producer_request("historical-title")
            .header("x-codex-turn-metadata", metadata.to_string())
            .body(Body::empty())
            .unwrap();
        let merged = crate::producer::metadata(request.headers(), &body).unwrap();
        let (original, _, _) = crate::producer::OriginalRequest::from_ingress(
            request.headers(),
            &body,
            &merged,
            &history,
        )
        .unwrap();
        assert_eq!(original.purpose, crate::producer::Purpose::Title);
        let path = root.join("response_threads.json");
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["originals"].as_array().unwrap().len(), 1);
        assert_eq!(
            saved["originals"][0]["request"]["thread_key"],
            original.thread_key
        );
        assert_eq!(
            saved["originals"][0]["request"]["turn_key"],
            original.turn_key
        );
        assert_eq!(saved["originals"][0]["intent"]["temporary"], true);
        saved["originals"][0]["request"] = serde_json::to_value(original).unwrap();
        let mut before = serde_json::to_vec(&saved).unwrap();
        std::fs::write(&path, &before).unwrap();
        let mut recovery_pending = state == "projection_lost";
        let retained = saved["originals"][0]["result"]["public_response"].clone();
        if state == "unknown" {
            assert!(saved["originals"][0]["result"].is_null());
            assert_eq!(saved["native_admissions"].as_array().unwrap().len(), 1);
        }

        let reopened = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not run",
            "test_fail_project_read":true}));
        let router = original_fixture_router(reopened.clone(), driver.clone(), history);
        for stream in [false, true] {
            for retry in [false, true] {
                body["stream"] = json!(stream);
                let mut request = producer_request("historical-title")
                    .header("x-codex-turn-metadata", metadata.to_string());
                if retry {
                    request = request.header("x-codex-original-retry", "true");
                }
                let response = oneshot(
                    router.clone(),
                    request.body(Body::from(body.to_string())).unwrap(),
                )
                .await;
                let status = response.status();
                let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
                if state == "completed" {
                    assert_eq!(status, StatusCode::OK);
                    let result: Value = if stream {
                        std::str::from_utf8(&bytes)
                            .unwrap()
                            .lines()
                            .filter_map(|line| line.strip_prefix("data: "))
                            .map(|line| serde_json::from_str::<Value>(line).unwrap())
                            .find(|event| event["type"] == "response.completed")
                            .unwrap()["response"]
                            .clone()
                    } else {
                        serde_json::from_slice(&bytes).unwrap()
                    };
                    assert_eq!(result, retained);
                } else {
                    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                    let error: Value = serde_json::from_slice(&bytes).unwrap();
                    let expected = match state {
                        "projection_lost" => "original_output_unavailable",
                        "unknown" => "native_reconciliation_required",
                        "rejected" if retry => "native_execution_policy_unavailable",
                        "rejected" => "original_native_rejected",
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        error["error"], expected,
                        "{state}/{stream}/{retry}: {error}"
                    );
                }
                let after = std::fs::read(&path).unwrap();
                if recovery_pending {
                    // The existing owner may finalize the missing publication
                    // from a durable temporary completion, without inventing
                    // public output or rewriting any other historical fact.
                    let mut expected = saved.clone();
                    assert!(expected["originals"][0]["result"].is_null());
                    expected["originals"][0]["result"] = json!({
                        "public_digest":null,"compaction_summary_digest":null,
                        "public_response":null,"disposition":"temporary_unavailable"});
                    assert_eq!(serde_json::from_slice::<Value>(&after).unwrap(), expected);
                    before = after;
                    recovery_pending = false;
                } else {
                    assert_eq!(
                        after, before,
                        "history changed for {state}/{stream}/{retry}"
                    );
                }
                assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
                assert_eq!(driver.fixture_project_reads.load(Ordering::SeqCst), 0);
                assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
                assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
            }
        }
        let weak = Arc::downgrade(&reopened);
        drop(router);
        drop(driver);
        drop(reopened);
        await_fixture_store_drop(weak).await;
        std::fs::remove_dir_all(root).unwrap();
    }
}
