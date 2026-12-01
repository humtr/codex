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
    assert_eq!(fixture["settled"]["output_unavailable"], false);
    assert_eq!(
        fixture["settled"]["native_settlement"]["remote_head"],
        "private-terminal"
    );
    assert_eq!(
        fixture["settled"]["native_settlement"]["message_id"],
        "public-answer"
    );
    assert_eq!(fixture["settled"]["assistant_text"], fixture["expected"]);
    assert!(!fixture
        .to_string()
        .contains("SYNTHETIC_PRIVATE_MUST_NOT_LEAK"));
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
    .await
    .unwrap();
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
        (serde_json::from_slice(&bytes).unwrap(), vec![])
    };
    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
    assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
    let binding = store
        .get("session:native-public-projection")
        .unwrap()
        .native
        .unwrap();
    assert_eq!(binding.remote_head.as_deref(), Some("private-terminal"));
    assert_eq!(binding.output_unavailable, response["status"] == "failed");
    if response["status"] == "failed" {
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
