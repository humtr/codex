//! Exercise production page-driver snapshots through the real Responses path.
//! Native callbacks are synthetic; no authenticated model or live Core is used.
use super::*;
use std::sync::atomic::Ordering;

fn native_fixture(scenario: &str) -> Value {
    let output = std::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/native_projection.mjs"
        ))
        .arg(scenario)
        .output()
        .expect("Node is required for the production page-driver integration");
    assert!(
        output.status.success(),
        "native fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fixture: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(fixture["starts"], 1);
    assert_eq!(fixture["stops"], 0);
    assert_eq!(fixture["cancels"], 0);
    assert_eq!(fixture["settled"]["state"], "settled");
    assert_eq!(fixture["settled"]["native_completed"], true);
    let unavailable = matches!(
        scenario,
        "released_commentary_hidden" | "released_reasoning_hidden"
    );
    assert_eq!(fixture["settled"]["output_unavailable"], unavailable);
    assert_eq!(
        fixture["settled"]["native_settlement"]["remote_head"],
        "private-terminal"
    );
    if unavailable {
        assert!(fixture["settled"]["native_settlement"]["message_id"].is_null());
        assert_eq!(fixture["settled"]["assistant_text"], "");
        assert_eq!(fixture["settled"]["items"], json!([]));
        assert_eq!(
            fixture["settled"]["output_error"],
            "native_public_visibility_conflict"
        );
        assert!(!fixture["events"]
            .to_string()
            .contains(fixture["expected"].as_str().unwrap()));
    } else {
        assert_eq!(
            fixture["settled"]["native_settlement"]["message_id"],
            "public-answer"
        );
        assert_eq!(fixture["settled"]["assistant_text"], fixture["expected"]);
    }
    assert!(!fixture["events_before_completion"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["item_kind"] == "answer"));
    for marker in ["SYNTHETIC_PRIVATE", "SYNTHETIC_UNRELEASED"] {
        assert!(!fixture.to_string().contains(marker), "{scenario}/{marker}");
    }
    fixture
}

fn stream_frames(raw: &[u8]) -> Vec<Value> {
    std::str::from_utf8(raw)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn answer(response: &Value) -> String {
    response["output"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["type"] == "message" && item["phase"] == "final_answer")
        .flat_map(|item| item["content"].as_array().unwrap())
        .filter_map(|part| part["text"].as_str())
        .collect()
}

fn assert_exact_public_projection(fixture: &Value, response: &Value, frames: &[Value]) {
    assert_eq!(response["status"], "completed");
    let output = response["output"].as_array().unwrap();
    let projection: Vec<Value> = output
        .iter()
        .flat_map(|item| {
            let (kind, parts) = match (item["type"].as_str(), item["phase"].as_str()) {
                (Some("reasoning"), _) => ("reasoning_summary", &item["summary"]),
                (Some("message"), Some("commentary")) => ("commentary", &item["content"]),
                (Some("message"), Some("final_answer")) => ("answer", &item["content"]),
                _ => panic!("unexpected public projection: {item}"),
            };
            let parts = parts.as_array().unwrap();
            // The wire groups adjacent reasoning items, retaining each source
            // item as its own summary part. Compare those parts individually.
            if kind == "reasoning_summary" {
                return parts
                    .iter()
                    .map(|part| json!({"kind":kind,"text":part["text"]}))
                    .collect::<Vec<_>>();
            }
            let text: String = parts
                .iter()
                .map(|part| part["text"].as_str().unwrap())
                .collect();
            vec![json!({"kind":kind,"text":text})]
        })
        .collect();
    let native_projection: Vec<Value> = fixture["settled"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!({"kind":item["kind"],"text":item["text"]}))
        .collect();
    assert_eq!(projection, native_projection);
    assert_eq!(output.last().unwrap()["phase"], "final_answer");
    assert_eq!(
        projection
            .iter()
            .filter(|item| item["kind"] == "answer")
            .count(),
        1
    );
    assert_eq!(answer(response), fixture["expected"].as_str().unwrap());
    if !frames.is_empty() {
        let completed: Vec<Value> = frames
            .iter()
            .filter(|frame| frame["type"] == "response.output_item.done")
            .map(|frame| frame["item"].clone())
            .collect();
        assert_eq!(&completed, output);
        let final_id = &output.last().unwrap()["id"];
        let streamed_answer: String = frames
            .iter()
            .filter(|frame| {
                frame["type"] == "response.output_text.delta" && &frame["item_id"] == final_id
            })
            .map(|frame| frame["delta"].as_str().unwrap())
            .collect();
        assert_eq!(streamed_answer, fixture["expected"].as_str().unwrap());
    }
    for marker in ["SYNTHETIC_PRIVATE", "SYNTHETIC_UNRELEASED"] {
        assert!(!response.to_string().contains(marker));
        assert!(!serde_json::to_string(frames).unwrap().contains(marker));
    }
}

async fn run_response(fixture: &Value, stream: bool, structured: bool) -> (Value, Vec<Value>) {
    let root = std::env::temp_dir().join(format!(
        "native-public-projection-{}",
        config::random_hex(8).unwrap()
    ));
    config::ensure_private_dir(&root).unwrap();
    let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
    let mut reply = fixture["settled"].clone();
    reply["test_delay_ms"] = json!(2);
    reply["test_snapshots"] = fixture["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| json!({"event":event}))
        .collect();
    let driver = MockDriver::new(reply);
    let mut body = json!({"stream":stream,"input":[{"role":"user","content":"Submit once"}]});
    if structured {
        body["text"] = json!({"format":{"type":"json_object"}});
    }
    let result = crate::responses::handle_responses(
        driver.clone(),
        &Default::default(),
        &Default::default(),
        store.clone(),
        Some("native-public-projection".into()),
        body.clone(),
    )
    .await;
    let (response, frames, failed) = match result {
        Ok(result) => {
            assert_eq!(result.status(), StatusCode::OK);
            let bytes = to_bytes(result.into_body(), 1_048_576).await.unwrap();
            let (response, frames) = if stream {
                let frames = stream_frames(&bytes);
                let terminal: Vec<_> = frames
                    .iter()
                    .filter(|frame| {
                        matches!(
                            frame["type"].as_str(),
                            Some("response.completed" | "response.failed")
                        )
                    })
                    .collect();
                assert_eq!(terminal.len(), 1, "one public terminal disposition");
                (terminal[0]["response"].clone(), frames)
            } else {
                (serde_json::from_slice::<Value>(&bytes).unwrap(), vec![])
            };
            let failed = response["status"] == "failed";
            (response, frames, failed)
        }
        Err(error) => {
            assert!(!stream);
            assert_eq!(fixture["settled"]["output_unavailable"], true);
            assert_eq!(error.code, "original_output_unavailable");
            // Nonstream failures return an error, not a fabricated response.
            (Value::Null, vec![], true)
        }
    };
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
    let binding = store
        .get("session:native-public-projection")
        .unwrap()
        .native
        .unwrap();
    assert_eq!(binding.remote_head.as_deref(), Some("private-terminal"));
    assert_eq!(binding.output_unavailable, failed);
    let saved_binding = serde_json::to_value(binding).unwrap();
    let old_store = Arc::downgrade(&store);
    drop(store);
    await_fixture_store_drop(old_store).await;
    let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
    assert_eq!(
        serde_json::to_value(
            store
                .get("session:native-public-projection")
                .unwrap()
                .native
                .unwrap()
        )
        .unwrap(),
        saved_binding
    );
    if failed {
        let error = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            store.clone(),
            Some("native-public-projection".into()),
            body,
        )
        .await
        .expect_err("the settled native effect cannot be repeated");
        assert_eq!(error.code, "response_input_already_sent");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    }
    drop(store);
    drop(driver);
    std::fs::remove_dir_all(root).unwrap();
    (response, frames)
}

#[tokio::test]
async fn full_native_answer_survives_tools_and_private_completion_in_json_and_sse() {
    let fixture = native_fixture("long_extension");
    assert!(fixture["expected"].as_str().unwrap().len() > 16_000);
    for stream in [false, true] {
        let (response, frames) = run_response(&fixture, stream, false).await;
        assert_eq!(response["status"], "completed");
        assert_eq!(answer(&response), fixture["expected"].as_str().unwrap());
        if stream {
            let last_message = frames
                .iter()
                .rev()
                .find(|frame| {
                    frame["type"] == "response.output_item.done"
                        && frame["item"]["type"] == "message"
                })
                .unwrap();
            assert_eq!(last_message["item"]["phase"], "final_answer");
            assert_eq!(
                last_message["item"]["content"][0]["text"],
                fixture["expected"]
            );
            assert!(frames
                .iter()
                .any(|frame| frame["type"] == "response.output_text.delta"
                    && frame["delta"].as_str().is_some_and(|text| !text.is_empty())));
        }
    }
}

#[tokio::test]
async fn native_answer_revisions_are_not_published_before_turn_completion() {
    let fixture = native_fixture("rewritten_answer");
    for stream in [false, true] {
        let (response, frames) = run_response(&fixture, stream, false).await;
        assert_eq!(response["status"], "completed");
        assert_eq!(answer(&response), fixture["expected"].as_str().unwrap());
        assert!(!frames
            .iter()
            .any(|frame| frame["type"] == "response.output_text.delta"
                && frame["delta"] == fixture["initial"]));
    }
}

#[tokio::test]
async fn native_json_extension_preserves_exact_bytes_without_synthetic_separator() {
    let fixture = native_fixture("json_extension");
    for stream in [false, true] {
        let (response, _) = run_response(&fixture, stream, true).await;
        assert_eq!(response["status"], "completed");
        let text = answer(&response);
        assert_eq!(text, fixture["expected"].as_str().unwrap());
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["count"], 1400);
    }
}

#[tokio::test]
async fn commentary_and_unpublished_drafts_do_not_own_the_later_native_answer() {
    for scenario in ["commentary_answer", "promoted_draft"] {
        let fixture = native_fixture(scenario);
        for stream in [false, true] {
            let (response, _) = run_response(&fixture, stream, false).await;
            assert_eq!(response["status"], "completed");
            assert_eq!(answer(&response), fixture["expected"].as_str().unwrap());
        }
    }
}

#[tokio::test]
async fn replaced_unreleased_answers_keep_only_the_current_public_projection() {
    for lifetime in ["growing", "finished"] {
        for (replacement, public_text) in [
            ("hidden", None),
            ("commentary", Some("Public replacement commentary.")),
            ("thoughts", Some("Public replacement summary.")),
            ("recap", Some("Public replacement recap.")),
            ("progress", Some("Running TermuxOrch.work_get")),
            ("empty", None),
            ("withdrawn", None),
        ] {
            let fixture = native_fixture(&format!("replace_{lifetime}_{replacement}"));
            let answers: Vec<_> = fixture["events"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|event| event["item_kind"] == "answer")
                .collect();
            assert_eq!(answers.len(), 1);
            assert_eq!(answers[0]["committed"], true);
            assert_eq!(answers[0]["streamable"], false);
            for stream in [false, true] {
                let (response, frames) = run_response(&fixture, stream, false).await;
                assert_exact_public_projection(&fixture, &response, &frames);
                if let Some(text) = public_text {
                    assert!(response["output"].to_string().contains(text));
                }
            }
        }
    }
}

#[tokio::test]
async fn a_complete_public_snapshot_replaces_private_visibility_without_leaking_old_bytes() {
    let fixture = native_fixture("private_to_public");
    for stream in [false, true] {
        let (response, frames) = run_response(&fixture, stream, false).await;
        assert_exact_public_projection(&fixture, &response, &frames);
    }
}

#[tokio::test]
async fn released_progress_visibility_conflicts_preserve_native_settlement_without_replay() {
    for (scenario, kind, text, committed) in [
        (
            "released_commentary_hidden",
            "commentary",
            "Already released commentary.",
            true,
        ),
        (
            "released_reasoning_hidden",
            "reasoning_summary",
            "Already released reasoning.",
            false,
        ),
    ] {
        let fixture = native_fixture(scenario);
        assert!(fixture["events_before_completion"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| {
                event["item_kind"] == kind
                    && event["text"] == text
                    && event["committed"] == committed
                    && (committed || event["streamable"] == true)
            }));
        for stream in [false, true] {
            // run_response also reopens the persisted binding and verifies the
            // same input is refused before a second MockDriver invocation.
            let (response, frames) = run_response(&fixture, stream, false).await;
            if stream {
                assert_eq!(response["status"], "failed");
                assert_eq!(response["error"]["code"], "original_output_unavailable");
                assert!(!frames.iter().any(|frame| {
                    frame["type"] == "response.completed"
                        || frame["item"]["phase"] == "final_answer"
                }));
            } else {
                assert!(response.is_null());
            }
            for marker in ["SYNTHETIC_PRIVATE", "SYNTHETIC_UNRELEASED"] {
                assert!(!response.to_string().contains(marker));
                assert!(!serde_json::to_string(&frames).unwrap().contains(marker));
            }
        }
    }
}
