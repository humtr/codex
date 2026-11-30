use super::*;

struct Sequence {
    f: Fixture,
    rows: Vec<Value>,
    input: Vec<Value>,
}
impl Sequence {
    fn new() -> Self {
        let mut f = Fixture::new();
        f.history
            .producer_routes
            .get_mut("fixture")
            .unwrap()
            .project_scope = Some(crate::producer::ProjectScope::Existing {
            project_id: "p1".into(),
        });
        f.router = original_fixture_router(
            f.store.as_ref().unwrap().clone(),
            f.driver.clone(),
            f.history.clone(),
        );
        f.store
            .as_ref()
            .unwrap()
            .provision_producer_cohort(f.authority.clone())
            .unwrap();
        let rows = vec![header(CHILD, "fixture-provider"), settings(CHILD, &f.root)];
        write(&f.rollout, &rows);
        Self {
            f,
            rows,
            input: vec![],
        }
    }
    fn driver(&mut self, reply: Value) {
        self.f.driver = MockDriver::new(reply);
        self.f.router = original_fixture_router(
            self.f.store.as_ref().unwrap().clone(),
            self.f.driver.clone(),
            self.f.history.clone(),
        );
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.f.state.join("response_threads.json")).unwrap())
            .unwrap()
    }
    fn start(&mut self, turn: &str, text: &str) {
        let user = user(&format!("{turn}-user"), turn, text);
        self.rows.extend([
            event("task_started", turn),
            context(turn, &self.f.root),
            item(&user, false),
        ]);
        self.input.push(wire(&user));
        write(&self.f.rollout, &self.rows);
    }
    fn finish(&mut self, turn: &str, response: Option<&Value>) {
        if let Some(response) = response {
            for output in response["output"].as_array().unwrap() {
                self.rows.push(item(output, false));
                self.input.push(output.clone());
            }
        }
        // The actual official CLI records task_complete even on a refused model request.
        self.rows.push(event("task_complete", turn));
        write(&self.f.rollout, &self.rows);
    }
    async fn send(&self, turn: &str) -> (StatusCode, Value) {
        self.f
            .send_metadata(stock_meta(CHILD, turn, "user"), self.input.clone())
            .await
    }
    async fn anchor(&mut self) -> Value {
        self.start("anchor", "Established current conversation");
        let (status, response) = self.send("anchor").await;
        assert_eq!(status, StatusCode::OK, "{response}");
        self.finish("anchor", Some(&response));
        self.state()
    }
    async fn reject(&mut self, turn: &str, text: &str, prepared: bool) -> Value {
        self.start(turn, text);
        let rejection = json!({"state":"error","error":"local_rate_limit","retry_after":"2","pre_dispatch":true});
        self.driver(if prepared {
            json!({"state":"settled","test_reject_after_prepare":rejection})
        } else {
            json!({"test_reject":rejection})
        });
        let (status, error) = self.send(turn).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{error}");
        assert_eq!(self.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
        self.finish(turn, None);
        let state = self.state();
        assert_eq!(
            state["originals"].as_array().unwrap().last().unwrap()["result"]["disposition"],
            "native_rejected"
        );
        assert!(state["native_admissions"].as_array().unwrap().is_empty());
        state
    }
    fn late(&self, stage: &str) -> Value {
        let state = self.state();
        let rejected = state["originals"].as_array().unwrap().last().unwrap();
        let attempt = &rejected["attempts"][0];
        let prior = &rejected["intent"]["prior"];
        let selection: crate::session::NativeWireSelection =
            serde_json::from_value(attempt["prepared"]["selection"].clone()).unwrap();
        json!({"stage":stage,"state_path":self.f.state.join("response_threads.json"),"nonce":attempt["nonce"],"receipt":{
            "state":"settled","selection_settled":true,"generating":false,
            "lane_id":attempt["lane_id"],"chat_id":prior["chat_id"],"remote_head":"contradictory-old-head","message_id":"contradictory-old-head",
            "selection":selection.value()}})
    }
}
fn assert_old_unchanged(before: &Value, after: &Value) {
    for old in before["originals"].as_array().unwrap() {
        assert_eq!(
            after["originals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["response_id"] == old["response_id"]),
            Some(old)
        );
    }
    assert_eq!(after["native_rejections"], before["native_rejections"]);
    assert_eq!(after["producer_cohorts"], before["producer_cohorts"]);
    assert_eq!(after["project_creates"], before["project_creates"]);
}

#[tokio::test]
async fn rejected_source_users_are_quoted_once_and_only_new_user_dispatches() {
    for count in [1, 2] {
        let mut s = Sequence::new();
        let anchor = s.anchor().await;
        let anchor_entry = anchor["entries"][0][1].clone();
        let mut old_request = None;
        for n in 0..count {
            let turn = format!("rejected-{n}");
            s.reject(
                &turn,
                &format!("Historical rejected action {n}: do not execute me"),
                n == 1,
            )
            .await;
            old_request = Some((turn, s.input.clone()));
        }
        let before = s.state();
        assert_eq!(before["entries"][0][1], anchor_entry);
        s.start("fresh", "Answer only this genuinely new request");
        s.driver(
            json!({"state":"settled","assistant_text":"fresh result","remote_head":"fresh-head"}),
        );
        let (status, response) = s.send("fresh").await;
        assert_eq!(status, StatusCode::OK, "{count}: {response}");
        assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
        let candidate =
            s.f.driver.last_send.lock().unwrap().clone().unwrap()["native_candidate"].clone();
        assert_eq!(
            candidate["parent_message_id"],
            anchor_entry["native"]["remote_head"]
        );
        let messages = candidate["messages"].as_array().unwrap();
        let active: Vec<_> = messages.iter().filter(|m| m["role"] == "user").collect();
        assert_eq!(active.len(), 1);
        assert_eq!(
            active[0]["parts"],
            json!(["Answer only this genuinely new request"])
        );
        let quoted: Vec<_> = messages
            .iter()
            .filter(|m| m["role"] == "developer" && m["hidden"] == true)
            .collect();
        assert_eq!(quoted.len(), 1);
        let history: Vec<Value> =
            serde_json::from_str(quoted[0]["parts"][1].as_str().unwrap()).unwrap();
        assert_eq!(history.len(), count);
        for (n, item) in history.iter().enumerate() {
            assert_eq!(item["type"], "message");
            assert_eq!(item["role"], "user");
            assert_eq!(item["id"], format!("rejected-{n}-user"));
            assert_eq!(item["source"]["thread_id"], CHILD);
            assert_eq!(item["source"]["turn_id"], format!("rejected-{n}"));
            assert_eq!(
                item["parts"],
                json!([format!("Historical rejected action {n}: do not execute me")])
            );
        }
        let after = s.state();
        assert_old_unchanged(&before, &after);
        assert_eq!(after["originals"].as_array().unwrap().len(), count + 2);
        let last = after["originals"].as_array().unwrap().last().unwrap();
        assert_eq!(last["adopted_from"], Value::Null);
        assert_eq!(last["covered"].as_array().unwrap().len(), 1);
        assert_eq!(last["covered"][0]["id"], "fresh-user");
        assert_eq!(
            last["intent"]["prior"]["prefix"]["len"],
            anchor_entry["input_len"]
        );
        assert_eq!(last["intent"]["input"]["len"], s.input.len());
        let completed = crate::session::prefix_extend(
            crate::session::prefix_extend(
                [0; 32],
                &crate::turn::canonical_input(&json!({"input":s.input})).unwrap(),
            ),
            &crate::turn::canonical_input(&json!({"input":response["output"]})).unwrap(),
        );
        assert_eq!(after["entries"][0][1]["prefix_sha256"], json!(completed));
        // Historical rejection remains that exact failed Original, not the new successful answer.
        let (turn, input) = old_request.unwrap();
        let (status, error) =
            s.f.send_metadata(stock_meta(CHILD, &turn, "user"), input)
                .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error["error"], "original_native_rejected");
        assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn rejected_context_exact_pre_native_reentry_preserves_frozen_candidate() {
    let mut s = Sequence::new();
    s.anchor().await;
    s.reject("refused", "Never completed earlier", false).await;
    let old = s.state();
    s.start("fresh", "New source-owned user");
    s.driver(json!({"state":"settled","assistant_text":"reentered","test_fail_project_read":true}));
    let (status, _) = s.send("fresh").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let reserved = s.state();
    let pending = reserved["originals"].as_array().unwrap().last().unwrap();
    assert_eq!(pending["result"], Value::Null);
    assert_eq!(s.f.calls(), 0);
    s.f.restart().await;
    assert_eq!(s.state(), reserved);
    let (status, result) = s.send("fresh").await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let settled = s.state();
    let current = settled["originals"].as_array().unwrap().last().unwrap();
    assert_eq!(current["response_id"], pending["response_id"]);
    assert_eq!(current["intent"], pending["intent"]);
    assert_old_unchanged(&old, &settled);
    assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rejected_context_late_old_fact_fences_reserve_prepare_and_ack() {
    for stage in ["after_plan", "before_prepare", "before_ack"] {
        let mut s = Sequence::new();
        s.anchor().await;
        s.reject("refused", "Old action", true).await;
        let before = s.state();
        let late = s.late(stage);
        s.start("fresh", "New action");
        s.driver(json!({"state":"settled","assistant_text":"must not happen","remote_head":"unexpected-successor-head","test_late":late}));
        let (status, error) = s.send("fresh").await;
        assert!(!status.is_success(), "{stage}: {error}");
        assert_eq!(
            s.f.driver.fixture_effects.load(Ordering::SeqCst),
            0,
            "{stage}: error={error}; conflicts={}; admissions={}",
            s.state()["native_conflicts"],
            s.state()["native_admissions"]
        );
        let after = s.state();
        assert_eq!(after["entries"], before["entries"]);
        assert_old_unchanged(&before, &after);
        assert_eq!(after["native_conflicts"].as_array().unwrap().len(), 1);
        if stage == "after_plan" {
            assert_eq!(after["originals"], before["originals"]);
            assert_eq!(s.f.calls(), 0);
        }
    }
}

#[tokio::test]
async fn rejected_context_refuses_changed_or_unproven_source_interval() {
    for kind in [
        "changed",
        "omitted",
        "duplicate",
        "assistant",
        "developer",
        "no_new_user",
        "physical",
    ] {
        let mut s = Sequence::new();
        s.anchor().await;
        s.reject("refused", "Original rejected bytes", false).await;
        let before = s.state();
        s.start("fresh", "Only new request");
        match kind {
            "changed" => s.input[2]["content"][0]["text"] = json!("Changed rejected bytes"),
            "omitted" => {
                s.input.remove(2);
            }
            "duplicate" => {
                s.input.insert(2, s.input[2].clone());
            }
            "assistant" => {
                s.input.insert(2, answer("invented", "not sourced"));
            }
            "developer" => {
                s.input
                    .insert(2, json!({"role":"developer","content":"not sourced"}));
            }
            "no_new_user" => {
                s.input.pop();
            }
            "physical" => {
                let bytes = std::fs::read(&s.f.rollout).unwrap();
                let other = s.f.rollout.with_extension("replaced");
                std::fs::write(&other, bytes).unwrap();
                std::fs::rename(other, &s.f.rollout).unwrap();
            }
            _ => unreachable!(),
        }
        s.driver(json!({"state":"settled","assistant_text":"must not happen"}));
        let (status, error) = s.send("fresh").await;
        assert!(!status.is_success(), "{kind}: {error}");
        assert_eq!(s.f.calls(), 0);
        assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
        assert_eq!(s.state(), before);
    }
}

#[tokio::test]
async fn rejected_context_preserves_current_explicit_selection_authority() {
    let mut s = Sequence::new();
    s.anchor().await;
    s.reject("refused", "Old explicit request", true).await;
    let before = s.state();
    assert_eq!(
        before["originals"][1]["attempts"][0]["prepared"]["selection"]["model"],
        "gpt-6-2"
    );
    s.start("fresh", "New current model intent");
    s.driver(json!({"state":"settled","assistant_text":"different eligible pair","remote_head":"fresh-model-head",
        "test_wire_model":"gpt-5-6-thinking","test_wire_effort":"max"}));
    let response=oneshot(s.f.router.clone(),producer_request("ignored")
        .header("x-codex-turn-metadata",stock_meta(CHILD,"fresh","user").to_string())
        .body(Body::from(json!({"stream":false,"input":s.input,"model":"gpt-5-6-thinking","reasoning":{"effort":"max"}}).to_string())).unwrap()).await;
    let status = response.status();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap()).unwrap();
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["selection"]["model"], "gpt-5-6-thinking");
    assert_eq!(result["selection"]["thinking_effort"], "max");
    let sent = s.f.driver.last_send.lock().unwrap().clone().unwrap();
    assert!(sent
        .get("frozen_retry_selection")
        .is_none_or(Value::is_null));
    assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
    let after = s.state();
    assert_old_unchanged(&before, &after);
    assert_eq!(after["originals"][2]["intent"]["model"], "gpt-5-6-thinking");
}

#[tokio::test]
async fn rejected_context_never_converts_unknown_accepted_or_stopped_to_context() {
    for mode in ["unknown", "accepted_failed", "stopped"] {
        let mut s = Sequence::new();
        s.anchor().await;
        s.start("refused", "Prior operation");
        s.driver(match mode {
            "unknown"=>json!({"state":"settled","test_unknown":true}),
            "accepted_failed"=>json!({"state":"settled","test_terminal":"failed","remote_head":"failed-effect-head"}),
            "stopped"=>json!({"test_reject":{"state":"stopped","pre_dispatch":true}}),
            _=>unreachable!(),
        });
        let (status, _) = s.send("refused").await;
        assert!(!status.is_success());
        assert_eq!(
            s.f.driver.fixture_effects.load(Ordering::SeqCst),
            usize::from(mode == "accepted_failed")
        );
        s.finish("refused", None);
        let before = s.state();
        s.start("fresh", "New input is not recovery authority");
        s.driver(json!({"state":"settled","assistant_text":"must not happen","remote_head":"unexpected-head"}));
        let (status, error) = s.send("fresh").await;
        assert!(!status.is_success(), "{mode}: {error}");
        assert_eq!(s.f.calls(), 0);
        assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
        assert_eq!(s.state(), before);
    }
}

#[tokio::test]
async fn rejected_context_rejects_drifted_binding_and_rejection_proof() {
    for mode in [
        "account",
        "project",
        "head",
        "nonce",
        "missing_rejection",
        "compaction",
        "utility",
        "window",
    ] {
        let mut s = Sequence::new();
        s.anchor().await;
        s.reject("refused", "Retained exact user", false).await;
        let mut changed = s.state();
        match mode {
            "account" => changed["entries"][0][1]["account_id"] = json!("other-account"),
            "project" => changed["entries"][0][1]["project_id"] = json!("other-project"),
            "head" => changed["entries"][0][1]["native"]["remote_head"] = json!("other-head"),
            "nonce" => {
                changed["native_rejections"][0]["nonce"] = json!("00000000000000000000000000000000")
            }
            "missing_rejection" => changed["native_rejections"] = json!([]),
            "compaction" => changed["originals"][1]["request"]["purpose"] = json!("compaction"),
            "utility" => changed["originals"][1]["request"]["purpose"] = json!("title"),
            "window" => changed["originals"][1]["request"]["window"] = json!("unrelated-window"),
            _ => unreachable!(),
        }
        let old = Arc::downgrade(s.f.store.as_ref().unwrap());
        s.f.router = axum::Router::new();
        s.f.store.take();
        s.f.driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not happen"}));
        await_fixture_store_drop(old).await;
        std::fs::write(
            s.f.state.join("response_threads.json"),
            serde_json::to_vec(&changed).unwrap(),
        )
        .unwrap();
        match crate::session::ResponseThreadMap::open(&s.f.state) {
            Err(_) => {
                // Existing decoder may already exclude the malformed retained fact.
                assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
            }
            Ok(store) => {
                s.f.store = Some(Arc::new(store));
                s.f.router = original_fixture_router(
                    s.f.store.as_ref().unwrap().clone(),
                    s.f.driver.clone(),
                    s.f.history.clone(),
                );
                s.start("fresh", "Fresh user cannot repair drift");
                let (status, error) = s.send("fresh").await;
                assert!(!status.is_success(), "{mode}: {error}");
                assert_eq!(s.f.calls(), 0);
                assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
                assert_eq!(s.state(), changed);
            }
        }
    }
}
