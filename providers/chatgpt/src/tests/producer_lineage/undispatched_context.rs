use super::*;

struct Sequence {
    f: Fixture,
    rows: Vec<Value>,
    input: Vec<Value>,
}
impl Sequence {
    fn new() -> Self {
        Self::from_fixture(Fixture::new())
    }
    fn from_fixture(mut f: Fixture) -> Self {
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
        let rows = if f.rollout.is_file() {
            std::fs::read_to_string(&f.rollout)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<Value>>()
        } else {
            let rows = vec![header(CHILD, "fixture-provider"), settings(CHILD, &f.root)];
            write(&f.rollout, &rows);
            rows
        };
        let input = rows
            .iter()
            .filter(|row| row["type"] == "response_item")
            .map(|row| wire(&row["payload"]))
            .collect();
        Self { f, rows, input }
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
    async fn load_fixture_state(&mut self, state: &Value) -> crate::error::Result<()> {
        let old = Arc::downgrade(self.f.store.as_ref().unwrap());
        self.f.router = axum::Router::new();
        self.f.store.take();
        self.f.driver =
            MockDriver::new(json!({"state":"settled","assistant_text":"must not happen"}));
        await_fixture_store_drop(old).await;
        std::fs::write(
            self.f.state.join("response_threads.json"),
            serde_json::to_vec(state).unwrap(),
        )
        .unwrap();
        let store = Arc::new(crate::session::ResponseThreadMap::open(&self.f.state)?);
        self.f.router =
            original_fixture_router(store.clone(), self.f.driver.clone(), self.f.history.clone());
        self.f.store = Some(store);
        Ok(())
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
    // Stop at the real reservation owner, before project binding or Native
    // admission. This is the persisted phase left by the observed C82 read
    // failure, without retaining a production-only failure injection path.
    async fn reserve_pending(&self, turn: &str) {
        use crate::session::{
            NativeInputIdentity, NativeResponseInput, OriginalHead, OriginalIntent,
        };
        let store = self.f.store.as_ref().unwrap();
        let metadata = stock_meta(CHILD, turn, "user");
        let body = json!({"stream":false,"input":self.input});
        let headers = producer_request("ignored").body(()).unwrap();
        let (request, _, _) = crate::producer::OriginalRequest::from_ingress(
            headers.headers(),
            &body,
            metadata.as_object().unwrap(),
            &self.f.history,
        )
        .unwrap();
        let evidence = self
            .f
            .route
            .evidence(
                &metadata,
                &body,
                store.producer_context_frontier(&request).unwrap(),
            )
            .await
            .unwrap();
        let prior = store.get(&request.thread_key).unwrap();
        let canonical = crate::turn::canonical_input(&body).unwrap();
        let context = store
            .undispatched_context(&request, Some(&evidence), &canonical)
            .unwrap();
        let response = format!("resp_reserved_{turn}");
        let plan = crate::turn::TurnPlan::prepare_bound(
            &body,
            Some(&prior),
            &response,
            Some(&evidence),
            Some(&evidence.cwd),
            &[],
            &config::McpConfig {
                bridge_guidance: false,
                ..Default::default()
            },
            None,
            context.as_ref(),
        )
        .unwrap();
        let mut semantic = plan.messages.clone();
        for message in &mut semantic {
            message.as_object_mut().unwrap().remove("id");
        }
        store
            .reserve_original(
                &request,
                &response,
                &format!("lane_reserved_{turn}"),
                false,
                Some((&evidence, plan.tail_start)),
                &crate::project::OwnerIdentity {
                    account_id: "acct-1".into(),
                    user_id: "user-1".into(),
                },
                OriginalIntent {
                    project_scope: prior
                        .project_id
                        .clone()
                        .map_or(crate::producer::ProjectScope::Unscoped, |project_id| {
                            crate::producer::ProjectScope::Existing { project_id }
                        }),
                    prior: Some(OriginalHead::from_entry(&prior).unwrap()),
                    input: Some(NativeResponseInput {
                        len: plan.input_len,
                        digest: plan.input_digest,
                    }),
                    parent: plan.parent,
                    candidate_digest: crate::session::sha256_bytes(
                        &serde_json::to_vec(&semantic).unwrap(),
                    ),
                    candidate_inputs: NativeInputIdentity::candidate_inputs(&plan.messages)
                        .unwrap(),
                    evidence_digest: Some(evidence.fingerprint()),
                    physical_rollout: evidence.physical.clone(),
                    cwd: Some(evidence.cwd.clone()),
                    model: None,
                    effort: None,
                    temporary: false,
                },
                false,
                context.as_ref().map(|proof| (proof, canonical.as_slice())),
            )
            .unwrap();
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
async fn undispatched_context_exact_pre_native_reentry_preserves_frozen_candidate() {
    let mut s = Sequence::new();
    s.anchor().await;
    s.reject("refused", "Never completed earlier", false).await;
    let old = s.state();
    s.start("fresh", "New source-owned user");
    s.reserve_pending("fresh").await;
    let reserved = s.state();
    let pending = reserved["originals"].as_array().unwrap().last().unwrap();
    assert_eq!(pending["result"], Value::Null);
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
async fn pre_native_history_stays_context_after_two_new_turns_and_blocks_stale_reentry() {
    for rejected_first in [false, true] {
        let mut s = Sequence::new();
        s.anchor().await;
        if rejected_first {
            s.reject("rejected", "Older positively refused input", true)
                .await;
        }
        s.start(
            "reserved",
            "Historical request left before Native admission: do not execute me",
        );
        let old_input = s.input.clone();
        s.reserve_pending("reserved").await;
        s.finish("reserved", None);
        let before = s.state();
        let pending = before["originals"].as_array().unwrap().last().unwrap();
        assert!(pending["result"].is_null());
        assert!(pending["project"].is_null());
        assert!(pending["attempts"].as_array().is_none_or(Vec::is_empty));
        let store = s.f.store.as_ref().unwrap();
        let bytes = std::fs::read(s.f.state.join("response_threads.json")).unwrap();
        assert_eq!(store.activation_status()["activation_idle"], true);
        assert_eq!(
            crate::session::ResponseThreadMap::activation_check(&s.f.state, "127.0.0.1:1").unwrap()
                ["native_pending"],
            0
        );
        assert_eq!(
            std::fs::read(s.f.state.join("response_threads.json")).unwrap(),
            bytes
        );
        let lease = store.lease(&format!("session:{CHILD}")).unwrap();
        assert_eq!(store.activation_status()["activation_idle"], false);
        drop(lease);
        assert_eq!(store.activation_status()["activation_idle"], true);
        s.f.restart().await;
        assert_eq!(s.state(), before);

        for (turn, text, head) in [
            ("fresh", "Answer only this genuinely new user", "fresh-head"),
            (
                "later",
                "Continue from the new completed response",
                "later-head",
            ),
        ] {
            s.start(turn, text);
            s.driver(json!({"state":"settled","assistant_text":format!("{turn} result"),"remote_head":head,"test_fail_project_read":true}));
            let (status, response) = s.send(turn).await;
            assert_eq!(
                status,
                StatusCode::OK,
                "{rejected_first}/{turn}: {response}"
            );
            assert_eq!(s.f.calls(), 1);
            assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
            assert_eq!(s.f.driver.fixture_project_reads.load(Ordering::SeqCst), 0);
            let messages = s.f.messages();
            let active: Vec<_> = messages.iter().filter(|m| m["role"] == "user").collect();
            assert_eq!(active.len(), 1);
            assert_eq!(active[0]["parts"], json!([text]));
            let quoted: Vec<_> = messages
                .iter()
                .filter(|m| m["role"] == "developer" && m["hidden"] == true)
                .collect();
            if turn == "fresh" {
                assert_eq!(quoted.len(), 1);
                let context: Vec<Value> =
                    serde_json::from_str(quoted[0]["parts"][1].as_str().unwrap()).unwrap();
                assert_eq!(context.len(), 1 + usize::from(rejected_first));
                let reserved = context.last().unwrap();
                assert_eq!(reserved["id"], "reserved-user");
                assert_eq!(reserved["source"]["turn_id"], "reserved");
                assert_eq!(
                    reserved["parts"],
                    json!(["Historical request left before Native admission: do not execute me"])
                );
            } else {
                assert!(quoted.is_empty());
            }
            assert_old_unchanged(&before, &s.state());
            s.finish(turn, Some(&response));
        }
        let settled = s.state();
        s.driver(json!({"state":"settled","assistant_text":"must not resend"}));
        let (status, _) =
            s.f.send_metadata(stock_meta(CHILD, "reserved", "user"), old_input)
                .await;
        assert!(!status.is_success());
        assert_eq!(s.f.calls(), 0);
        assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
        assert_eq!(s.state(), settled);
    }
}

#[tokio::test]
async fn bound_project_uses_binding_while_first_project_resolution_and_missing_anchor_stay_exact() {
    let mut s = Sequence::new();
    s.start("first", "First user needs configured project verification");
    s.driver(
        json!({"state":"settled","assistant_text":"first result","test_fail_project_read":true}),
    );
    let (status, _) = s.send("first").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(s.f.driver.fixture_project_reads.load(Ordering::SeqCst), 1);
    assert_eq!(s.f.calls(), 0);
    assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
    let reserved = s.state();
    // An exact pre-Native reentry still verifies the new configured project.
    let (status, response) = s.send("first").await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(s.f.driver.fixture_project_reads.load(Ordering::SeqCst), 2);
    assert_eq!(response["id"], reserved["originals"][0]["response_id"]);
    s.finish("first", Some(&response));
    s.start("next", "New user in the same bound conversation");
    s.driver(json!({"state":"settled","assistant_text":"next result","remote_head":"next-head","test_fail_project_read":true}));
    let (status, response) = s.send("next").await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(s.f.driver.fixture_project_reads.load(Ordering::SeqCst), 0);
    assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
    let payload = s.f.driver.last_send.lock().unwrap().clone().unwrap();
    assert_eq!(payload["project_id"], "p1");
    assert_eq!(payload["strict_project"], true);
    assert_eq!(payload["expected_account_id"], "acct-1");
    assert_eq!(payload["expected_user_id"], "user-1");

    let mut no_anchor = Sequence::new();
    no_anchor.start("first", "Unestablished conversation");
    no_anchor.driver(json!({"state":"settled","test_fail_project_read":true}));
    assert_eq!(
        no_anchor.send("first").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    no_anchor.finish("first", None);
    let before = no_anchor.state();
    no_anchor.start("later", "No settled anchor cannot be manufactured");
    no_anchor.driver(json!({"state":"settled","assistant_text":"must not happen"}));
    assert!(!no_anchor.send("later").await.0.is_success());
    assert_eq!(no_anchor.f.calls(), 0);
    assert_eq!(no_anchor.state(), before);
}

#[tokio::test]
async fn retained_current_admission_without_resolution_blocks_exact_and_new_turns() {
    let mut s = Sequence::new();
    s.anchor().await;
    s.start(
        "unknown",
        "Native outcome cannot be inferred from missing active projection",
    );
    s.driver(json!({"state":"settled","test_unknown":true}));
    assert!(!s.send("unknown").await.0.is_success());
    let mut retained = s.state();
    let grant = retained["native_admissions"][0].clone();
    assert!(grant.is_object());
    retained["originals"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["attempts"] = json!([grant]);
    let original = retained["originals"].as_array().unwrap().last().unwrap();
    assert!(original["result"].is_null());
    assert_eq!(original["attempts"][0]["lane_id"], original["lane_id"]);
    // Retain the actual admitted/prepared grant solely in the supported
    // attempt representation, with its outcome projection absent. Loading
    // that interrupted state does not confer the pre-Native phase.
    retained["native_admissions"] = json!([]);
    s.load_fixture_state(&retained).await.unwrap();
    assert_eq!(
        s.f.store.as_ref().unwrap().activation_status()["activation_idle"],
        false
    );
    assert!(
        crate::session::ResponseThreadMap::activation_check(&s.f.state, "127.0.0.1:1").unwrap()
            ["native_pending"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(!s.send("unknown").await.0.is_success());
    assert_eq!(s.f.calls(), 0);
    assert_eq!(s.state(), retained);
    s.finish("unknown", None);
    s.start(
        "fresh",
        "A new user cannot turn an unknown effect into context",
    );
    assert!(!s.send("fresh").await.0.is_success());
    assert_eq!(s.f.calls(), 0);
    assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 0);
    assert_eq!(s.state(), retained);
}

#[tokio::test]
async fn frozen_reservation_needs_anchored_noncreating_intent_for_later_context() {
    for mode in ["missing_intent", "creating", "missing_anchor"] {
        let mut s = Sequence::new();
        s.anchor().await;
        s.start("reserved", "Historical reservation");
        s.reserve_pending("reserved").await;
        s.finish("reserved", None);
        let mut changed = s.state();
        match mode {
            "missing_intent" => changed["originals"][1]["intent"] = Value::Null,
            "creating" => {
                changed["originals"][1]["intent"]["project_scope"] =
                    json!({"kind":"authorized_create","name":"Unresolved creation"})
            }
            "missing_anchor" => changed["originals"][1]["intent"]["prior"] = Value::Null,
            _ => unreachable!(),
        }
        s.load_fixture_state(&changed).await.unwrap();
        s.start("fresh", "New source input is not phase authority");
        assert!(!s.send("fresh").await.0.is_success(), "{mode}");
        assert_eq!(s.f.calls(), 0);
        assert_eq!(s.state(), changed);
    }
}

#[tokio::test]
async fn uncertain_project_post_never_becomes_a_context_or_second_post() {
    let mut s = Sequence::new();
    s.f.history
        .producer_routes
        .get_mut("fixture")
        .unwrap()
        .project_scope = Some(crate::producer::ProjectScope::AuthorizedCreate {
        name: "Lost".into(),
    });
    s.driver(json!({"state":"settled","assistant_text":"must not happen"}));
    s.start(
        "creating",
        "Authorized create with a lost assigned identity",
    );
    assert!(!s.send("creating").await.0.is_success());
    assert_eq!(s.f.driver.fixture_project_posts.load(Ordering::SeqCst), 1);
    assert_eq!(s.f.calls(), 0);
    let retained = s.state();
    assert!(retained["project_creates"][0]["assigned_id"].is_null());
    assert_eq!(
        s.f.store.as_ref().unwrap().activation_status()["activation_idle"],
        false
    );
    assert!(
        crate::session::ResponseThreadMap::activation_check(&s.f.state, "127.0.0.1:1").unwrap()
            ["native_pending"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(!s.send("creating").await.0.is_success());
    assert_eq!(s.f.driver.fixture_project_posts.load(Ordering::SeqCst), 1);
    assert_eq!(s.state(), retained);
    s.finish("creating", None);
    s.start("fresh", "New user cannot resolve an uncertain create");
    assert!(!s.send("fresh").await.0.is_success());
    assert_eq!(s.f.driver.fixture_project_posts.load(Ordering::SeqCst), 1);
    assert_eq!(s.f.calls(), 0);
    assert_eq!(s.state(), retained);
}

#[tokio::test]
#[ignore = "requires private captured ledger and rollout; explicitly rebases fixture authority"]
async fn captured_pre_native_state_continues_after_explicit_fixture_rebase() {
    // This is a captured-data counterexample, not live physical-source proof.
    // Keep the original canonical content and recorded head; relocate only
    // test source/owner authority into the existing isolated Core/Native mocks.
    // Never include captured identifiers or conversation bytes in assertions.
    let path = std::env::var("CODEX_CAPTURED_PRENATIVE_FIXTURE").unwrap();
    let capture_bytes = std::fs::read(path).unwrap();
    let capture: Value = serde_json::from_slice(&capture_bytes).unwrap();
    let mut retained = capture["state"].clone();
    let failed = retained["originals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["response_id"] == capture["failed_response_id"])
        .unwrap()
        .clone();
    assert!(failed["result"].is_null() && failed["project"].is_null());
    assert!(failed["attempts"].as_array().is_none_or(Vec::is_empty));
    assert!(failed["intent"]["project_scope"]["kind"] == "existing");
    let original_thread = failed["request"]["thread_key"].as_str().unwrap();
    let window = failed["request"]["window"].as_str().unwrap();
    let reopened = capture["explicitly_rebased_fixture"] == true;
    let mut s = if let Some(root) = std::env::var_os("CODEX_CAPTURED_PRENATIVE_ROOT") {
        let root = PathBuf::from(root);
        if reopened {
            assert!(capture["fixture_root"] == json!(root));
            // Reopen the exact saved files in the same owned test corpus. No
            // authority, Original, binding, cohort, or physical pin is rebased
            // after the initial captured-data import.
            for (path, field) in [
                (root.join("state/response_threads.json"), "state_sha256"),
                (
                    root.join(format!("rollout-2026-11-30T00-00-00-{CHILD}.jsonl")),
                    "rollout_sha256",
                ),
            ] {
                assert!(
                    json!(crate::session::sha256_bytes(&std::fs::read(path).unwrap()))
                        == capture[field]
                );
            }
            // The previous test process has dropped its mock Core owner.
            // Its socket path, unlike the corpus files, is not persistent state.
            std::fs::remove_file(root.join("core-owner.sock")).unwrap();
        } else {
            assert!(!root.exists(), "captured fixture root must be new");
        }
        Sequence::from_fixture(Fixture::at(root, false))
    } else {
        assert!(
            !reopened,
            "saved fixture continuation requires its original root"
        );
        assert!(
            std::env::var_os("CODEX_CAPTURED_PRENATIVE_OUTPUT").is_none(),
            "saved fixture requires an owned persistent root"
        );
        Sequence::new()
    };
    let fixture_cohort = s.state()["producer_cohorts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|cohort| cohort["authority"] == serde_json::to_value(&s.f.authority).unwrap())
        .unwrap()
        .clone();
    if reopened {
        assert!(s.state() == retained);
        assert!(json!(s.rows) == capture["rollout_rows"]);
    } else {
        s.rows = capture["rollout_rows"].as_array().unwrap().clone();
    }
    s.input = s
        .rows
        .iter()
        .filter(|row| row["type"] == "response_item")
        .map(|row| wire(&row["payload"]))
        .collect();
    let canonical = crate::turn::canonical_input(&json!({"input":s.input})).unwrap();
    let failed_len = failed["intent"]["input"]["len"].as_u64().unwrap() as usize;
    assert!(canonical.len() >= failed_len);
    assert!(
        json!(crate::session::prefix_extend(
            [0; 32],
            &canonical[..failed_len]
        )) == failed["intent"]["input"]["digest"]
    );
    let entry = retained["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e[0] == original_thread)
        .unwrap();
    let completed_len = entry[1]["input_len"].as_u64().unwrap() as usize;
    assert!(canonical.len() >= completed_len);
    assert!(
        json!(crate::session::prefix_extend(
            [0; 32],
            &canonical[..completed_len]
        )) == entry[1]["prefix_sha256"]
    );
    let quoted_pending = canonical.len() > completed_len;
    assert!(!quoted_pending || canonical.len() == failed_len);
    for row in s.rows.iter_mut().filter(|_| !reopened) {
        match row["type"].as_str() {
            Some("session_meta") => {
                row["payload"]["id"] = json!(CHILD);
                row["payload"]["session_id"] = json!(CHILD);
                row["payload"]["model_provider"] = json!("fixture-provider");
                row["payload"]["cwd"] = json!(s.f.root);
            }
            Some("turn_context") => row["payload"]["cwd"] = json!(s.f.root),
            Some("event_msg") if row["payload"]["type"] == "thread_settings_applied" => {
                row["payload"]["thread_id"] = json!(CHILD);
                row["payload"]["thread_settings"]["cwd"] = json!(s.f.root);
            }
            _ => (),
        }
    }
    fn continue_ordinals(rows: &mut [Value], from: usize) {
        if let Some(mut ordinal) = rows[from - 1]["ordinal"].as_u64() {
            for row in &mut rows[from..] {
                ordinal += 1;
                row["ordinal"] = json!(ordinal);
            }
        }
    }
    let fresh_turn = format!("captured-fixture-{}", config::random_hex(6).unwrap());
    let captured_len = s.rows.len();
    s.start(
        &fresh_turn,
        "Only this new isolated fixture request may execute",
    );
    continue_ordinals(&mut s.rows, captured_len);
    write(&s.f.rollout, &s.rows);
    let mut metadata = stock_meta(CHILD, &fresh_turn, "user");
    metadata["context_window_id"] = json!(window);
    let body = json!({"stream":false,"input":s.input});
    let evidence = s.f.route.evidence(&metadata, &body, None).await.unwrap();
    let pin = serde_json::to_value(evidence.physical.as_ref().unwrap()).unwrap();
    let lanes: Vec<Value> = retained["originals"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["request"]["thread_key"] == original_thread)
        .flat_map(|o| {
            std::iter::once(o["lane_id"].clone()).chain(
                o["attempts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|a| a["lane_id"].clone()),
            )
        })
        .collect();
    fn rebase_scope(value: &mut Value, failed: &Value) {
        match value {
            Value::Array(items) => {
                for item in items {
                    rebase_scope(item, failed);
                }
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    let replacement = match key.as_str() {
                        "account_id" | "expected_account_id"
                            if *item == failed["owner"]["account_id"] =>
                        {
                            Some("acct-1")
                        }
                        "user_id" | "expected_user_id" if *item == failed["owner"]["user_id"] => {
                            Some("user-1")
                        }
                        "project_id" | "expected_project_id"
                            if *item == failed["intent"]["project_scope"]["project_id"] =>
                        {
                            Some("p1")
                        }
                        _ => None,
                    };
                    if let Some(replacement) = replacement {
                        *item = json!(replacement);
                    } else {
                        rebase_scope(item, failed);
                    }
                }
            }
            _ => (),
        }
    }
    for original in retained["originals"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter(|_| !reopened)
    {
        if original["request"]["thread_key"] != original_thread {
            continue;
        }
        rebase_scope(original, &failed);
        original["request"]["thread_key"] = json!(format!("session:{CHILD}"));
        for (field, prefix) in [("key", "stock:"), ("turn_key", "")] {
            let raw = original["request"][field]
                .as_str()
                .unwrap()
                .strip_prefix(prefix)
                .unwrap();
            let mut identity: Value = serde_json::from_str(raw).unwrap();
            identity[0] = json!(CHILD);
            original["request"][field] = json!(format!("{prefix}{identity}"));
        }
        original["request"]["scope"] = json!(s.f.authority.scope);
        original["request"]["authority"] = serde_json::to_value(&s.f.authority).unwrap();
        original["intent"]["physical_rollout"] = pin.clone();
        original["intent"]["cwd"] = json!(s.f.root);
        for attempt in original
            .get_mut("attempts")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            attempt["response_key"] = json!(format!("session:{CHILD}"));
        }
    }
    for entry in retained["entries"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter(|_| !reopened)
    {
        if entry[0] == original_thread {
            entry[0] = json!(format!("session:{CHILD}"));
            rebase_scope(&mut entry[1], &failed);
        }
    }
    for field in [
        "native_selections",
        "native_rejections",
        "native_admissions",
    ] {
        for fact in retained[field]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter(|_| !reopened)
        {
            if lanes.contains(&fact["lane_id"]) {
                rebase_scope(fact, &failed);
            }
        }
    }
    if !reopened {
        retained["producer_cohorts"]
            .as_array_mut()
            .unwrap()
            .push(fixture_cohort);
        s.load_fixture_state(&retained).await.unwrap();
    }
    let before = s.state();
    assert!(s.f.store.as_ref().unwrap().activation_status()["activation_idle"] == true);
    assert!(
        crate::session::ResponseThreadMap::activation_check(&s.f.state, "127.0.0.1:1").unwrap()
            ["native_pending"]
            == 0
    );
    s.driver(json!({"state":"settled","assistant_text":"captured fixture result","remote_head":format!("{fresh_turn}-head"),"test_fail_project_read":true}));
    let (status, response) = s.f.send_metadata(metadata, s.input.clone()).await;
    assert!(
        status == StatusCode::OK,
        "captured fixture continuation refused"
    );
    assert_eq!(s.f.calls(), 1);
    assert_eq!(s.f.driver.fixture_effects.load(Ordering::SeqCst), 1);
    assert_eq!(s.f.driver.fixture_project_reads.load(Ordering::SeqCst), 0);
    let messages = s.f.messages();
    let active: Vec<_> = messages.iter().filter(|m| m["role"] == "user").collect();
    assert_eq!(active.len(), 1);
    assert!(active[0]["parts"] == json!(["Only this new isolated fixture request may execute"]));
    let quoted: Vec<_> = messages
        .iter()
        .filter(|m| m["role"] == "developer" && m["hidden"] == true)
        .collect();
    assert_eq!(quoted.len(), usize::from(quoted_pending));
    if quoted_pending {
        let history: Vec<Value> =
            serde_json::from_str(quoted[0]["parts"][1].as_str().unwrap()).unwrap();
        assert_eq!(history.len(), 1);
        assert!(history[0]["parts"] == canonical[failed_len - 1]["parts"]);
    }
    let after = s.state();
    for old in before["originals"].as_array().unwrap() {
        assert!(
            after["originals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["response_id"] == old["response_id"])
                == Some(old)
        );
    }
    for field in ["producer_cohorts", "native_rejections", "project_creates"] {
        assert!(after[field] == before[field]);
    }
    assert!(after["native_admissions"].as_array().unwrap().is_empty());
    let before_finish = s.rows.len();
    s.finish(&fresh_turn, Some(&response));
    continue_ordinals(&mut s.rows, before_finish);
    write(&s.f.rollout, &s.rows);
    if let Ok(path) = std::env::var("CODEX_CAPTURED_PRENATIVE_OUTPUT") {
        let next = json!({"state":after,"rollout_rows":s.rows,"failed_response_id":capture["failed_response_id"],
            "provenance":capture["provenance"],"explicitly_rebased_fixture":true,
            "fixture_root":s.f.root,
            "state_sha256":crate::session::sha256_bytes(&std::fs::read(s.f.state.join("response_threads.json")).unwrap()),
            "rollout_sha256":crate::session::sha256_bytes(&std::fs::read(&s.f.rollout).unwrap()),
            "previous_fixture_sha256":crate::session::sha256_bytes(&capture_bytes)});
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap();
        std::io::Write::write_all(&mut file, &serde_json::to_vec(&next).unwrap()).unwrap();
    }
}

#[tokio::test]
async fn undispatched_context_late_old_fact_fences_reserve_prepare_and_ack() {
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
async fn undispatched_context_refuses_changed_or_unproven_source_interval() {
    for reserved in [false, true] {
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
            if reserved {
                s.start("refused", "Original rejected bytes");
                s.reserve_pending("refused").await;
                s.finish("refused", None);
            } else {
                s.reject("refused", "Original rejected bytes", false).await;
            }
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
}

#[tokio::test]
async fn undispatched_context_preserves_current_explicit_selection_authority() {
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
async fn undispatched_context_never_converts_unknown_accepted_or_stopped_to_context() {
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
async fn undispatched_context_rejects_drifted_binding_and_rejection_proof() {
    for mode in [
        "account",
        "project",
        "head",
        "nonce",
        "missing_rejection",
        "missing_project",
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
            "missing_project" => changed["originals"][1]["project"] = Value::Null,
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
