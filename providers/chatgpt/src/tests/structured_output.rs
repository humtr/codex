use super::*;
use crate::output_format::OutputFormat;
use std::sync::atomic::Ordering;

fn state() -> (
    PathBuf,
    config::HistoryConfig,
    Arc<crate::session::ResponseThreadMap>,
) {
    let root = std::env::temp_dir().join(format!(
        "output-contract-{}",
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
    (root, history, store)
}

fn frames(raw: &str) -> Vec<Value> {
    raw.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn guardian_format() -> Value {
    // Official 0.172 ext/guardian-reviewer/src/assessment.rs contract: only
    // outcome is required. strict=false must not make optional fields required.
    json!({"type":"json_schema","name":"codex_output_schema","strict":false,"schema":{
        "type":"object","additionalProperties":false,
        "properties":{
            "risk_level":{"type":"string","enum":["low","medium","high","critical"]},
            "user_authorization":{"type":"string","enum":["unknown","low","medium","high"]},
            "outcome":{"type":"string","enum":["allow","deny"]},
            "rationale":{"type":"string"}
        },"required":["outcome"]}})
}

#[tokio::test]
async fn structured_output_upstream_schemas_preserve_exact_bytes_in_json_and_sse() {
    let cases = [
        (guardian_format(), " \n{\"outcome\":\"allow\"}\n"),
        // Official 0.172 tui/src/app/thread_title.rs schema, submitted as an
        // ordinary request. This proves JSON delivery, not title permissions.
        (json!({"type":"json_schema","name":"codex_output_schema","strict":true,"schema":{
            "type":"object","properties":{"title":{"type":"string","minLength":1,"maxLength":36}},
            "required":["title"],"additionalProperties":false}}),
            "{\"title\":\"<badge>literal</badge>\"}"),
        // Official 0.172 memories/write/src/phase1_output.rs V1 and V2.
        (json!({"type":"json_schema","name":"memory_v1","strict":true,"schema":{
            "type":"object","properties":{"rollout_summary":{"type":"string"},
            "rollout_slug":{"type":["string","null"]},"raw_memory":{"type":"string"}},
            "required":["rollout_summary","rollout_slug","raw_memory"],"additionalProperties":false}}),
            "{\"rollout_summary\":\"<badge>literal</badge>\", \"rollout_slug\":null,\"raw_memory\":\"x\"}"),
        (json!({"type":"json_schema","name":"memory_v2","schema":{
            "type":"object","properties":{"rollout_summary":{"type":"string"},"rollout_slug":{"type":"string"}},
            "required":["rollout_summary","rollout_slug"],"additionalProperties":false}}),
            "{\"rollout_summary\":\"summary\",\"rollout_slug\":\"slug\"}"),
        (json!({"type":"json_object"}), "{\"value\": [null, false, 3]}"),
        (json!({"type":"json_schema","name":"local_reference","schema":{
            "$schema":"https://json-schema.org/draft/2020-12/schema",
            "$defs":{"entry":{"type":"object","properties":{"kind":{"const":"n"},"value":{"type":"integer","minimum":1}},
                "required":["kind","value"],"additionalProperties":false}},"$ref":"#/$defs/entry"}}),
            "{\"kind\":\"n\",\"value\":3}"),
    ];
    for (format, answer) in cases {
        for stream in [false, true] {
            let (root, history, store) = state();
            let driver = MockDriver::new(json!({"state":"settled","items":[
                {"id":"r","kind":"reasoning_summary","text":"summary is not JSON"},
                {"id":"c","kind":"commentary","text":"{ commentary is not JSON"},
                {"id":"a","kind":"answer","text":answer}],"test_delay_ms":0,"test_snapshots":[
                {"item_id":"r","kind":"reasoning","text":"summary is not JSON","committed":true},
                {"item_id":"c","kind":"commentary","text":"{ commentary is not JSON","committed":true},
                {"item_id":"a","kind":"answer","text":answer,"committed":true}]}));
            let router = original_fixture_router(store.clone(), driver.clone(), history);
            let body = json!({"input":"Return the requested result","instructions":"Keep this caller instruction.",
                "stream":stream,"text":{"format":format}});
            let response = oneshot(
                router.clone(),
                producer_request("structured-success")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let raw = String::from_utf8(
                to_bytes(response.into_body(), 1_048_576)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap();
            let response: Value = if stream {
                let events = frames(&raw);
                assert!(
                    !events.iter().any(|e| e["type"] == "response.failed"),
                    "{raw}"
                );
                let text: String = events
                    .iter()
                    .filter(|e| e["type"] == "response.output_text.delta" && e["output_index"] == 2)
                    .map(|e| e["delta"].as_str().unwrap())
                    .collect();
                assert_eq!(text, answer);
                events
                    .iter()
                    .find(|e| e["type"] == "response.completed")
                    .unwrap()["response"]
                    .clone()
            } else {
                serde_json::from_str(&raw).unwrap()
            };
            assert_eq!(response["output"][0]["type"], "reasoning");
            assert_eq!(
                response["output"][0]["summary"][0]["text"],
                "summary is not JSON"
            );
            assert_eq!(response["output"][1]["phase"], "commentary");
            assert_eq!(
                response["output"][1]["content"][0]["text"],
                "{ commentary is not JSON"
            );
            assert_eq!(response["output"][2]["phase"], "final_answer");
            assert_eq!(response["output"][2]["content"][0]["text"], answer);
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            let messages = sent["native_candidate"]["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[1]["role"], "developer");
            assert_eq!(messages[1]["one_turn"], true);
            let instructions = messages[1]["parts"][0].as_str().unwrap();
            assert!(instructions
                .starts_with("Keep this caller instruction.\n\n[Response output contract]"));
            if format["type"] == "json_schema" {
                assert!(instructions.contains(&serde_json::to_string(&format).unwrap()));
            }
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
            assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
            drop(router);
            drop(driver);
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[tokio::test]
async fn structured_output_invalid_request_fails_before_native_or_project_effect() {
    let (root, mut history, store) = state();
    history.project_name = Some("A new project that must not be created".into());
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"{}"}));
    let router = original_fixture_router(store.clone(), driver.clone(), history);
    for (format, code) in [
        (
            json!({"type":"unsupported-secret-format"}),
            "response_format_unsupported",
        ),
        (
            json!({"type":"json_schema","name":"fixture","schema":{"type":"private-invalid-type"}}),
            "response_schema_invalid",
        ),
        (
            json!({"type":"json_schema","name":"fixture","schema":{"$ref":"https://private.invalid/schema"}}),
            "response_schema_invalid",
        ),
        (
            json!({"type":"json_schema","name":"fixture","schema":{"$ref":"file:///private/schema.json"}}),
            "response_schema_invalid",
        ),
        (
            json!({"type":"json_schema","name":"fixture","schema":{"$ref":"#/$defs/missing"}}),
            "response_schema_invalid",
        ),
        (
            json!({"type":"json_schema","name":"fixture","schema":{"pattern":"[invalid"}}),
            "response_schema_invalid",
        ),
        (
            json!({"type":"json_schema","name":"fixture","strict":"true","schema":{}}),
            "response_format_invalid",
        ),
        (
            json!({"type":"json_object","ignored":"private-content"}),
            "response_format_invalid",
        ),
        (
            json!({"type":"json_schema","name":"fixture","description":"x".repeat(65_536),"schema":{}}),
            "response_format_invalid",
        ),
    ] {
        for stream in [false, true] {
            let (status, error) = original_fixture_call(
                router.clone(),
                "fixture",
                "invalid-format",
                json!({"input":"Never send","stream":stream,"text":{"format":format}}),
                false,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
            assert_eq!(error["error"], code, "{error}");
            let safe = error.to_string();
            assert!(
                !safe.contains("private-")
                    && !safe.contains("private.invalid")
                    && !safe.contains("/private/")
            );
        }
    }
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
    assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
    assert!(driver.last_send.lock().unwrap().is_none());
    let saved: Value =
        serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
            .unwrap();
    assert!(saved["originals"].as_array().unwrap().is_empty());
    drop(router);
    drop(driver);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn structured_output_failure_keeps_native_prefix_and_blocks_retry_after_restart() {
    for (format, answer) in [
        (guardian_format(), "```json\n{\"outcome\":\"allow\"}\n```"),
        (guardian_format(), "{\"outcome\":\"maybe\"}"),
        (
            guardian_format(),
            "{\"outcome\":\"allow\",\"unexpected\":true}",
        ),
        (json!({"type":"json_object"}), "[]"),
        (json!({"type":"json_object"}), "{\"x\":1,\"x\":2}"),
    ] {
        for stream in [false, true] {
            let (root, history, store) = state();
            let driver = MockDriver::new(
                json!({"state":"settled","assistant_text":answer,"test_delay_ms":0,
                "test_snapshots":[{"item_id":"a","kind":"answer","text":answer,"committed":true}]}),
            );
            let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
            let body = json!({"input":"Execute once","prompt_cache_key":"structured-thread","stream":stream,"text":{"format":format}});
            let response = oneshot(
                router.clone(),
                producer_request("structured-failure")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(
                response.status(),
                if stream {
                    StatusCode::OK
                } else {
                    StatusCode::SERVICE_UNAVAILABLE
                }
            );
            let raw = String::from_utf8(
                to_bytes(response.into_body(), 1_048_576)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap();
            if stream {
                let events = frames(&raw);
                for (sequence, event) in events.iter().enumerate() {
                    assert_eq!(event["sequence_number"], sequence);
                }
                assert!(
                    !events.iter().any(|e| matches!(
                        e["type"].as_str(),
                        Some(
                            "response.output_text.delta"
                                | "response.output_text.done"
                                | "response.output_item.done"
                                | "response.completed"
                        )
                    )),
                    "{raw}"
                );
                assert_eq!(events.last().unwrap()["type"], "response.failed");
                assert_eq!(
                    events.last().unwrap()["response"]["error"]["code"],
                    "structured_output_invalid"
                );
            } else {
                assert_eq!(
                    serde_json::from_str::<Value>(&raw).unwrap()["error"],
                    "structured_output_invalid"
                );
            }
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
            assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
            let entry = store.get("raw:\"structured-thread\"").unwrap();
            let native = entry.native.unwrap();
            assert_eq!(native.remote_head.as_deref(), Some("fixture-head-1"));
            assert!(native.output_unavailable);
            assert_eq!(entry.input_len, native.request_input_len);
            assert_eq!(entry.prefix_sha256, native.request_input_sha256);
            let weak = Arc::downgrade(&store);
            drop(router);
            drop(driver);
            drop(store);
            await_fixture_store_drop(weak).await;
            let before = std::fs::read(root.join("response_threads.json")).unwrap();
            let reopened = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
            let driver =
                MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
            let router = original_fixture_router(reopened.clone(), driver.clone(), history);
            for retry in [false, true] {
                let (status, result) = original_fixture_call(
                    router.clone(),
                    "fixture",
                    "structured-failure",
                    body.clone(),
                    retry,
                    None,
                )
                .await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(result["error"], "original_output_unavailable", "{result}");
            }
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
            assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
            assert_eq!(
                std::fs::read(root.join("response_threads.json")).unwrap(),
                before
            );
            drop(router);
            drop(driver);
            drop(reopened);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn structured_output_stream_keeps_start_and_keepalive_but_buffers_invalid_output() {
    use futures_util::StreamExt;
    let (root, history, store) = state();
    let driver = MockDriver::new(
        json!({"state":"settled","assistant_text":"invalid JSON","test_delay_ms":0,
        "test_snapshots":[{"item_id":"a","kind":"answer","text":"invalid JSON","committed":true}]}),
    );
    let gate = Arc::new(tokio::sync::Notify::new());
    *driver.stream_gate.lock().unwrap() = Some(gate.clone());
    driver.attach_test_store(store.clone());
    let body =
        json!({"input":"Produce an object","stream":true,"text":{"format":{"type":"json_object"}}});
    let request = producer_request("buffered-format")
        .body(Body::empty())
        .unwrap();
    let metadata = crate::producer::metadata(request.headers(), &body).unwrap();
    let (original, route, access) = crate::producer::OriginalRequest::from_ingress(
        request.headers(),
        &body,
        &metadata,
        &history,
    )
    .unwrap();
    // The HTTP fixture collects the complete TCP response. Use its same
    // production handler here to observe a live body before completion.
    let response = crate::responses::handle_original_responses(
        driver.clone(),
        &Default::default(),
        &history,
        &config::McpConfig {
            bridge_guidance: false,
            ..Default::default()
        },
        store.clone(),
        original,
        route,
        access,
        Value::Object(metadata),
        crate::stream::SSE_IDLE,
        body,
        false,
    )
    .await
    .unwrap();
    let mut stream = response.into_body().into_data_stream();
    for kind in ["response.created", "response.in_progress"] {
        let chunk = stream.next().await.unwrap().unwrap();
        assert_eq!(
            frames(std::str::from_utf8(&chunk).unwrap())[0]["type"],
            kind
        );
    }
    tokio::task::yield_now().await;
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_secs(13)).await;
    let chunk = stream.next().await.unwrap().unwrap();
    assert_eq!(std::str::from_utf8(&chunk).unwrap(), ": keepalive\n\n");
    gate.notify_one();
    let mut rest = String::new();
    while let Some(chunk) = stream.next().await {
        rest.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
    }
    let events = frames(&rest);
    assert_eq!(events.len(), 1, "{rest}");
    assert_eq!(events[0]["type"], "response.failed");
    assert_eq!(events[0]["sequence_number"], 2);
    assert_eq!(
        events[0]["response"]["error"]["code"],
        "structured_output_invalid"
    );
    assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
    drop(driver);
    drop(store);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn structured_output_preserves_native_failure_precedence() {
    for (selection_durable, output_unavailable, expected) in [
        (false, false, "native_selection_settlement_unconfirmed"),
        (false, true, "native_selection_settlement_unconfirmed"),
        (true, true, "original_output_unavailable"),
    ] {
        for stream in [false, true] {
            let (root, _, store) = state();
            let driver = MockDriver::new(json!({"state":"settled","chat_id":"chat-format-failure",
                "account_id":"account-fixture","remote_head":"head-format-failure","assistant_text":"invalid JSON",
                "selection_durable":selection_durable,"output_unavailable":output_unavailable}));
            let body = json!({"input":"Execute once","stream":stream,"text":{"format":{"type":"json_object"}}});
            let history = config::HistoryConfig {
                project_id: Some("g-p-fixture".into()),
                ..Default::default()
            };
            let result = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                store.clone(),
                Some("format-failure".into()),
                body.clone(),
            )
            .await;
            if stream {
                let bytes = to_bytes(result.unwrap().into_body(), 65_536).await.unwrap();
                let events = frames(std::str::from_utf8(&bytes).unwrap());
                assert_eq!(events.len(), 3);
                assert_eq!(events[2]["type"], "response.failed");
                assert_eq!(events[2]["sequence_number"], 2);
                assert_eq!(events[2]["response"]["error"]["code"], expected);
            } else {
                assert_eq!(result.unwrap_err().code, expected);
            }
            assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
            let native = store.get("session:format-failure").unwrap().native.unwrap();
            assert_eq!(native.remote_head.as_deref(), Some("head-format-failure"));
            assert!(native.output_unavailable);
            *driver.last_send.lock().unwrap() = None;
            let error = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                store.clone(),
                Some("format-failure".into()),
                body,
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, "response_input_already_sent");
            assert!(driver.last_send.lock().unwrap().is_none());
            drop(driver);
            drop(store);
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

#[tokio::test]
async fn structured_output_legacy_replay_validates_without_rewriting_or_redispatch() {
    let (root, history, store) = state();
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"legacy plain prose"}));
    let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
    let mut body = json!({"input":"Legacy request","stream":false});
    let (status, result) = original_fixture_call(
        router.clone(),
        "fixture",
        "legacy-format",
        body.clone(),
        false,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let weak = Arc::downgrade(&store);
    drop(router);
    drop(driver);
    drop(store);
    await_fixture_store_drop(weak).await;
    // Before output-format support, this format changed the original request
    // fingerprint but neither its native candidate nor its public output.
    // Reproduce that coherent old record in an owned disposable state root.
    body["text"] = json!({"format":{"type":"json_object"}});
    let request = producer_request("legacy-format")
        .body(Body::empty())
        .unwrap();
    let meta = crate::producer::metadata(request.headers(), &body).unwrap();
    let (original, _, _) =
        crate::producer::OriginalRequest::from_ingress(request.headers(), &body, &meta, &history)
            .unwrap();
    let path = root.join("response_threads.json");
    let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    saved["originals"][0]["request"] = serde_json::to_value(original).unwrap();
    let before = serde_json::to_vec(&saved).unwrap();
    std::fs::write(&path, &before).unwrap();
    let reopened = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
    let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
    let router = original_fixture_router(reopened.clone(), driver.clone(), history);
    for stream in [false, true] {
        body["stream"] = json!(stream);
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "legacy-format",
            body.clone(),
            false,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(result["error"], "structured_output_invalid", "{result}");
    }
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
    assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(router);
    drop(driver);
    drop(reopened);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn structured_output_uses_schema_semantics_and_deterministic_one_turn_intent() {
    let body = json!({"input":"Produce values","text":{"format":{"type":"json_schema","name":"array_result","schema":{
        "$schema":"http://json-schema.org/draft-07/schema#","type":"array",
        "items":{"oneOf":[{"type":"integer","minimum":2},{"type":"string","pattern":"^(?=x)x+$"}]},"minItems":2}}}});
    let format = OutputFormat::parse(&body).unwrap();
    let response = |text: &str| {
        json!({"output":[{"type":"message","phase":"commentary","content":[{"type":"output_text","text":"not JSON"}]},
        {"type":"message","phase":"final_answer","content":[{"type":"output_text","text":text}]}]})
    };
    assert!(format.validate_response(&response("[2,\"xxx\"]")).is_ok());
    for invalid in [
        "[1,\"xxx\"]",
        "[2,\"xy\"]",
        "[2]",
        "[2,\"xxx\"] trailing",
        "```json\n[2,\"xxx\"]\n```",
    ] {
        assert_eq!(
            format
                .validate_response(&response(invalid))
                .unwrap_err()
                .code,
            "structured_output_invalid"
        );
    }
    assert_eq!(
        format.planning_body(&body).unwrap(),
        OutputFormat::parse(&body)
            .unwrap()
            .planning_body(&body)
            .unwrap()
    );
    assert!(body.get("instructions").is_none());
    let plain = json!({"input":"Ordinary text","text":{"format":{"type":"text"}}});
    let format = OutputFormat::parse(&plain).unwrap();
    assert!(!format.structured());
    assert_eq!(&*format.planning_body(&plain).unwrap(), &plain);
    assert!(format
        .validate_response(&response("ordinary prose"))
        .is_ok());
}

#[test]
fn structured_output_dependency_preserves_original_numeric_fingerprint() {
    // This ingress literal has a different binary float with serde_json's
    // float_roundtrip feature. The admitted parser's canonical form and hash
    // are part of original-call identity, even when a schema library is added.
    let body = crate::producer::strict_json(
        br#"{"input":"number identity","temperature":51.248178375505404,"text":{"format":{"type":"json_object"}}}"#,
    )
    .unwrap();
    assert_eq!(body["temperature"].to_string(), "51.24817837550541");
    let request = producer_request("numeric-fingerprint")
        .body(Body::empty())
        .unwrap();
    let metadata = crate::producer::metadata(request.headers(), &body).unwrap();
    let (original, _, _) = crate::producer::OriginalRequest::from_ingress(
        request.headers(),
        &body,
        &metadata,
        &producer_history(Default::default()),
    )
    .unwrap();
    let fingerprint: String = original
        .fingerprint
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        fingerprint,
        "02cd3b95e93d5198757abaa03cc001897096bc423d4247251cfb35e1e4ac2ade"
    );
}
