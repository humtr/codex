//! Administrative lifetime is independent of original remote disposition.
use crate::ledger::{self, Ledger, WorkRecord};
use crate::mcp::OrchMcpHandler;
use crate::owners::{OwnerClient, OwnerConfig};
use crate::relay::RelayEngine;
use mcp_kit::McpHandler;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

struct Fixture {
    root: PathBuf,
    ledger: Ledger,
    owners: OwnerClient,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(ledger::generate_id("orch-detachment"));
        fs::create_dir(&root).unwrap();
        let ledger = Ledger::open(root.join("ledger")).unwrap();
        let owners = OwnerClient::new(OwnerConfig {
            provider_url: "http://127.0.0.1:1".to_owned(),
            token_path: None,
            home: root.clone(),
            tmpdir: root.clone(),
            codex_socket_override: Some(root.join("original-daemon.sock")),
            notify_cmd: Some(format!("touch {}", root.join("notification-ran").display())),
        });
        Self {
            root,
            ledger,
            owners,
        }
    }

    fn handler(&self) -> OrchMcpHandler {
        OrchMcpHandler::new(
            self.ledger.clone(),
            self.owners.clone(),
            self.root.join("receipts"),
        )
    }

    fn work(&self, id: &str) -> WorkRecord {
        serde_json::from_value(json!({
            "schema":ledger::SCOPED_REVIEW_SCHEMA, "work_id":id,
            "title":"Retained original", "tier":"orchestrated", "goal":"Original objective",
            "completion_criteria":[], "state":"waiting_user", "account_id":"account",
            "account_user_id":"user", "project_id":null, "project_name":null,
            "delivery_mode":"inject_and_notify",
            "front":{"latest_chat_id":null,"generation":0,"projected_generation":0,"history":[]},
            "lead":null, "wait_set":null, "consumed_seq":0,"last_seq":0,
            "budget":ledger::WorkBudget::default(),
            "created_at_unix":ledger::now_unix(), "updated_at_unix":ledger::now_unix()
        }))
        .unwrap()
    }

    fn unresolved_work(&self, id: &str) -> WorkRecord {
        let mut work = self.work(id);
        let lead = serde_json::from_value(json!({
            "kind":"chatgpt","ref_id":"original-lead","profile":null,
            "generation":3,"history":[],"rollover_internal_turns":1,
            "dispatch_id":"dispatch_original","turn_id":null
        }))
        .unwrap();
        work.bind_lead(lead);
        let mut round = ledger::LeadRound::new(
            "wake-original".to_owned(),
            work.lead.as_ref().unwrap(),
            ledger::LeadRoundPurpose::Wake {
                delivery_id: "pending-lead".to_owned(),
            },
        );
        round.accepted = true;
        round.error = Some("original_owner_unavailable".to_owned());
        work.lead_round = Some(round);
        work.wait_set = Some(
            serde_json::from_value(json!({
                "wait_id":"original-wait", "wake_target":"lead", "all_of":["W1"],
                "on_user_event":true, "deadline_unix":1, "armed":true,
                "created_at_unix":1
            }))
            .unwrap(),
        );
        for (index, backend) in ["chatgpt", "codex", "shell"].iter().enumerate() {
            work.participants.push(serde_json::from_value(json!({
                "participant_id":format!("W{}",index+1),"index":index+1,"role":"worker",
                "backend":backend,"ref_id":format!("original-{backend}"),"profile":null,
                "slug":backend,"task_summary":"Unresolved original", "owner_scope":null,
                "call_id":format!("original-call-{index}"),"dispatch_id":format!("dispatch_{index}"),
                "state":"reconciliation_required","result_summary":null,
                "write_workspace":self.root.join("original-source"),
                "created_at_unix":1,"updated_at_unix":1
            })).unwrap());
        }
        for target in ["lead", "front"] {
            work.pending_deliveries.push(serde_json::from_value(json!({
                "delivery_id":format!("pending-{target}"),"target":target,"kind":"milestone",
                "title":"Original","payload_text":"retained message","advance_seq_to":null,
                "dispatch":if target == "lead" {json!({"backend":"chatgpt","ref_id":"original-lead",
                    "profile":null,"lane_id":"wake-original"})} else {Value::Null},
                "notified":false,"attempts":2,"next_attempt_unix":0,
                "last_error":"original_unknown","created_at_unix":1
            })).unwrap());
        }
        work.pending_session_titles
            .push(ledger::PendingSessionTitle {
                registration_id: "registered:W1:original-chatgpt".to_owned(),
                next_attempt_unix: 0,
                last_error: Some("unsettled original rename".to_owned()),
            });
        work
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn detach_args(work: &WorkRecord, call: &str) -> Value {
    let mut args = json!({"call_id":call,"work_id":work.work_id,
        "reason":"Operator continues in an independent preserved checkout"});
    if let Some(lead) = &work.lead {
        args["expected_lead_generation"] = json!(lead.generation);
        args["lead_ref_id"] = json!(lead.ref_id);
    }
    json!({"action":"detach_work","arguments":args})
}

fn original_evidence(work: &WorkRecord) -> Value {
    let mut value = serde_json::to_value(work).unwrap();
    for key in [
        "schema",
        "state",
        "detachment",
        "last_seq",
        "updated_at_unix",
    ] {
        value.as_object_mut().unwrap().remove(key);
    }
    if let Some(wait) = value["wait_set"].as_object_mut() {
        wait.remove("armed");
    }
    value
}

#[test]
fn detached_work_preserves_original_effects_and_revokes_all_runtime_routes() {
    let f = Fixture::new();
    let work = f.unresolved_work("work_detach_original");
    f.ledger.save_work(&work).unwrap();
    let work = f.ledger.load_work(&work.work_id).unwrap();
    let other = f.work("work_unrelated");
    f.ledger.save_work(&other).unwrap();
    let mut handler = f.handler();
    let request = detach_args(&work, "detach-original");
    let (result, error) = handler.call_tool("orch_call", &request);
    assert!(!error, "{result}");
    assert_eq!(result["work_state"], "detached");
    assert_eq!(result["remote_settlement_claimed"], false);
    let detached = f.ledger.load_work(&work.work_id).unwrap();
    assert!(detached.is_terminal());
    assert!(!detached.can_start());
    assert_eq!(detached.schema, ledger::DETACHED_WORK_SCHEMA);
    assert!(!detached.wait_set.as_ref().unwrap().armed);
    assert_eq!(original_evidence(&work), original_evidence(&detached));

    // A new handler/relay represents process restart. Even unavailable,
    // contradictory or pending original metadata cannot trigger owner I/O.
    let before = fs::read(f.ledger.work_dir(&work.work_id).unwrap().join("work.json")).unwrap();
    let owners_before = (
        f.owners.local_observe_calls(),
        f.owners.remote_chatgpt_calls(),
    );
    let engine = RelayEngine::new(f.ledger.clone(), f.owners.clone());
    for _ in 0..2 {
        let tick = engine.tick_once();
        assert_eq!(tick.errors, 0);
        assert_eq!(tick.works_scanned, 2);
        assert_eq!(tick.deliveries_sent, 0);
    }
    assert_eq!(
        owners_before,
        (
            f.owners.local_observe_calls(),
            f.owners.remote_chatgpt_calls()
        )
    );
    assert!(!f.root.join("notification-ran").exists());
    assert_eq!(
        before,
        fs::read(f.ledger.work_dir(&work.work_id).unwrap().join("work.json")).unwrap()
    );

    let mutations = [
        (
            "orch_work",
            json!({"action":"update_scope","call_id":"scope","work_id":work.work_id,"goal":"changed"}),
        ),
        (
            "orch_work",
            json!({"action":"rebind_front","call_id":"rebind","work_id":work.work_id,"front_chat_id":"new-front"}),
        ),
        (
            "orch_work",
            json!({"action":"cancel","call_id":"cancel","work_id":work.work_id}),
        ),
        (
            "orch_dispatch",
            json!({"action":"register_worker","call_id":"worker","work_id":work.work_id,"backend":"shell","command":"true"}),
        ),
        (
            "orch_dispatch",
            json!({"action":"wait_set","call_id":"wait","work_id":work.work_id,"wake_target":"lead","on_user_event":true}),
        ),
        (
            "orch_dispatch",
            json!({"action":"wait_clear","call_id":"clear","work_id":work.work_id}),
        ),
        (
            "orch_report",
            json!({"action":"milestone","call_id":"report","work_id":work.work_id,"summary":"changed"}),
        ),
        (
            "orch_call",
            json!({"action":"budget_extend","arguments":{"work_id":work.work_id,"add_wakeups":3}}),
        ),
        (
            "orch_call",
            json!({"action":"lead_rollover","arguments":{"call_id":"rollover","work_id":work.work_id}}),
        ),
    ];
    let mut handler = f.handler();
    for (tool, args) in mutations {
        let (result, error) = handler.call_tool(tool, &args);
        assert!(error, "{tool}: {result}");
        assert_eq!(result["error"], "work_detached", "{tool}: {result}");
    }
    for reconcile_only in [false, true] {
        let mut args = json!({"action":"rename_session","arguments":{
            "call_id":format!("rename-{reconcile_only}"),"backend":"chatgpt","ref_id":"original-chatgpt"}});
        if reconcile_only {
            args["arguments"]["reconcile_only"] = json!(true);
        } else {
            args["arguments"]["title"] = json!("changed");
        }
        let (result, error) = handler.call_tool("orch_call", &args);
        assert!(error, "{result}");
        assert_eq!(result["detail"], "work_detached");
    }
    assert_eq!(
        owners_before,
        (
            f.owners.local_observe_calls(),
            f.owners.remote_chatgpt_calls()
        )
    );
    assert!(f
        .ledger
        .session_claimed(&other, "chatgpt", "original-chatgpt", "W1", None)
        .unwrap());
    assert!(f
        .ledger
        .session_claimed(&other, "chatgpt", "original-lead", "L1", None)
        .unwrap());
    assert!(f
        .ledger
        .writer_busy(&f.root.join("original-source"))
        .unwrap());
    assert!(!f
        .ledger
        .writer_busy(&f.root.join("independent-source"))
        .unwrap());

    let (changed, error) = handler.call_tool(
        "orch_work",
        &json!({"action":"update_scope",
        "call_id":"unrelated-scope","work_id":other.work_id,"goal":"Continues independently"}),
    );
    assert!(!error, "{changed}");
    assert_eq!(
        f.ledger.load_work(&other.work_id).unwrap().goal,
        "Continues independently"
    );
    let (read, error) = handler.call_tool(
        "orch_works",
        &json!({"action":"read","work_id":work.work_id}),
    );
    assert!(!error, "{read}");
    let (repeated, error) = handler.call_tool("orch_call", &request);
    assert!(!error, "{repeated}");
    assert_eq!(repeated["replayed_from_receipt"], true);
    let mut changed_request = request;
    changed_request["arguments"]["reason"] = json!("Different request");
    let (conflict, error) = handler.call_tool("orch_call", &changed_request);
    assert!(error, "{conflict}");
    assert!(conflict["error"].as_str().unwrap().contains("conflict"));
}

#[test]
fn detached_snapshot_fences_before_audit_projection_and_recovers_once() {
    let f = Fixture::new();
    let work = f.unresolved_work("work_detach_crash");
    f.ledger.save_work(&work).unwrap();
    let original = original_evidence(&f.ledger.load_work(&work.work_id).unwrap());
    // Fail the actual audit append after the atomic authority commit.
    let event_path = f
        .ledger
        .work_dir(&work.work_id)
        .unwrap()
        .join("events.jsonl");
    fs::create_dir(&event_path).unwrap();
    let mut handler = f.handler();
    let request = detach_args(&work, "detach-crash");
    let (result, error) = handler.call_tool("orch_call", &request);
    assert!(error, "{result}");
    assert_eq!(result["state"], "delivery_unknown");
    assert_eq!(result["error"], "work_detachment_commit_failed");
    assert!(f.ledger.load_work(&work.work_id).unwrap().is_detached());
    let engine = RelayEngine::new(f.ledger.clone(), f.owners.clone());
    assert_eq!(engine.tick_once().errors, 1);
    assert_eq!(f.owners.remote_chatgpt_calls(), 0);
    fs::remove_dir(&event_path).unwrap();
    assert!(f
        .ledger
        .read_events(&work.work_id, 0, 100)
        .unwrap()
        .is_empty());
    for _ in 0..2 {
        assert_eq!(engine.tick_once().errors, 0);
    }
    let recovered = f.ledger.load_work(&work.work_id).unwrap();
    assert_eq!(original_evidence(&recovered), original);
    let events = f.ledger.read_events(&work.work_id, 0, 100).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "work.detached");
    assert_eq!(events[0].data["previous_state"], "waiting_user");
    assert_eq!(f.owners.remote_chatgpt_calls(), 0);
    assert_eq!(f.owners.local_observe_calls(), 0);
    assert!(!f.root.join("notification-ran").exists());
    let (retained, error) = handler.call_tool("orch_call", &request);
    assert!(error, "{retained}");
    assert_eq!(retained["state"], "delivery_unknown");
    assert_eq!(retained["replayed_from_receipt"], true);
}

#[test]
fn detached_admission_fences_stale_callers_and_schema_downgrades() {
    let f = Fixture::new();
    let work = f.unresolved_work("work_detach_fencing");
    f.ledger.save_work(&work).unwrap();
    let before = original_evidence(&f.ledger.load_work(&work.work_id).unwrap());
    let mut handler = f.handler();
    let mut stale = detach_args(&work, "detach-stale");
    stale["arguments"]["expected_lead_generation"] = json!(2);
    let (result, error) = handler.call_tool("orch_call", &stale);
    assert!(error, "{result}");
    assert_eq!(result["error"], "stale_lead_generation");
    assert_eq!(
        before,
        original_evidence(&f.ledger.load_work(&work.work_id).unwrap())
    );

    // Queue the original request before revocation, but do not execute it.
    let queued = json!({"action":"register_worker","call_id":"queued-original",
        "work_id":work.work_id,"backend":"chatgpt","prompt":"Must never dispatch"});
    let requests = crate::requests::Requests::open(&f.ledger).unwrap();
    assert_eq!(
        requests.submit("orch_dispatch", &queued, || None).unwrap()["state"],
        "queued"
    );
    let (result, error) = handler.call_tool("orch_call", &detach_args(&work, "detach-valid"));
    assert!(!error, "{result}");
    let detached = f.ledger.load_work(&work.work_id).unwrap();
    for legacy in [
        ledger::WORK_SCHEMA,
        ledger::ROUND_SCHEMA,
        ledger::SCOPED_REVIEW_SCHEMA,
    ] {
        let mut wrong = detached.clone();
        wrong.schema = legacy.to_owned();
        assert!(f.ledger.save_work(&wrong).is_err(), "{legacy}");
    }
    let mut revived = detached.clone();
    revived.state = "running".to_owned();
    assert!(f.ledger.save_work(&revived).is_err());
    let mut rearmed = detached;
    rearmed.wait_set.as_mut().unwrap().armed = true;
    assert!(f.ledger.save_work(&rearmed).is_err());

    // A request already queued before revocation is processed once and
    // receives the local refusal, without reaching its model owner.
    requests
        .run(|tool, args, _| Some(handler.call_tool(tool, args).0))
        .unwrap();
    let status = requests
        .status(&mcp_kit::sha256_hex(b"queued-original"))
        .unwrap();
    assert_eq!(status["error"], "work_detached");
    assert_eq!(f.owners.remote_chatgpt_calls(), 0);
}

#[test]
fn replay_import_and_cursor_projection_share_one_original_round() {
    use ledger::{LeadReplay, LeadRoundPurpose, RoundDisposition};
    let f = Fixture::new();
    let mut work = f.work("work_replay_import");
    let lead = serde_json::from_value(json!({
        "kind":"chatgpt","ref_id":"original-lead","profile":null,
        "generation":2,"history":[],"rollover_internal_turns":1,
        "dispatch_id":"dispatch_original","turn_id":null
    }))
    .unwrap();
    work.bind_lead(lead);
    work.schema = ledger::WORK_SCHEMA.to_owned();
    work.account_user_id = None;
    work.consumed_seq = 2;
    work.last_seq = 10;
    work.lead_replay = Some(LeadReplay {
        through_seq: 10,
        legacy_dispatched_until: Some(5),
    });
    let dir = f.ledger.work_dir(&work.work_id).unwrap();
    ledger::ensure_private_dir(&dir).unwrap();
    let file = dir.join("work.json");
    let original = serde_json::to_vec(&work).unwrap();
    ledger::write_atomic_private(&file, &original).unwrap();

    let mut imported = f.ledger.load_work(&work.work_id).unwrap();
    let round = imported.lead_round.as_ref().unwrap();
    assert_eq!(round.lane_id, "work_replay_import_L2_inbox_5");
    assert_eq!(
        round.purpose,
        LeadRoundPurpose::Replay {
            through_seq: 5,
            final_batch: false
        }
    );
    assert!(round.unresolved() && !round.accepted && !round.projected);
    assert!(imported
        .lead_replay
        .as_ref()
        .unwrap()
        .legacy_dispatched_until
        .is_none());
    assert!(!imported.lead_effect_available());
    assert_eq!(
        fs::read(&file).unwrap(),
        original,
        "read-only import must not rewrite evidence"
    );

    f.ledger.save_work(&imported).unwrap();
    let pending: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(
        pending["lead_replay"]["dispatched_until"], 5,
        "v2 readers retain pending ownership"
    );
    assert_eq!(pending["lead_round"]["accepted"], false);
    assert_eq!(pending["lead_round"]["disposition"], Value::Null);
    assert_eq!(pending["consumed_seq"], 2);
    imported = f.ledger.load_work(&work.work_id).unwrap();
    assert!(imported.retained_lead_effect().unwrap().is_some());

    let round = imported.lead_round.as_mut().unwrap();
    round.accepted = true;
    round.disposition = Some(RoundDisposition::Completed);
    f.ledger.save_work(&imported).unwrap();
    let rollover = crate::rollover::Rollover::new(&f.ledger, &f.owners);
    rollover.project_replay(&mut imported).unwrap();
    rollover.project_replay(&mut imported).unwrap();
    assert_eq!(imported.consumed_seq, 5);
    assert_eq!(imported.lead.as_ref().unwrap().rollover_internal_turns, 2);
    assert_eq!(imported.lead_replay.as_ref().unwrap().through_seq, 10);
    assert!(imported.replay_round().is_none());
    let settled: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(settled["lead_replay"]["dispatched_until"].is_null());
    assert_eq!(settled["consumed_seq"], 5);
    assert_eq!(f.owners.remote_chatgpt_calls(), 0);

    // A different legacy prefix must remain unknown rather than overwrite
    // the exact current attempt or become permission to schedule another.
    let mut contradictory = pending;
    contradictory["lead_replay"]["dispatched_until"] = json!(6);
    ledger::write_atomic_private(&file, &serde_json::to_vec(&contradictory).unwrap()).unwrap();
    let retained = f.ledger.load_work(&work.work_id).unwrap();
    assert!(retained.retained_lead_effect().is_err());
    assert!(!retained.lead_effect_available());
    f.ledger.save_work(&retained).unwrap();
    let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["lead_replay"]["dispatched_until"], 6);
    assert_eq!(saved["lead_round"]["purpose"]["through_seq"], 5);

    // Snapshot derivation preserves the ledger's fallible serialization
    // contract and cannot replace the prior state with a partial write.
    use std::os::unix::ffi::OsStringExt;
    let before = fs::read(&file).unwrap();
    let mut invalid_path = retained;
    invalid_path.review_cwd = Some(PathBuf::from(std::ffi::OsString::from_vec(vec![0xff])));
    assert!(f.ledger.save_work(&invalid_path).is_err());
    assert_eq!(fs::read(&file).unwrap(), before);
}

#[test]
fn creation_import_keeps_intent_and_all_claims_without_identity_mirrors() {
    use ledger::{
        LeadBinding, LeadRollover, LeadRound, LeadRoundPurpose, NativeSelection, RoundDisposition,
    };
    let f = Fixture::new();
    for bootstrap in [false, true] {
        for backend in ["codex", "chatgpt"] {
            let id = format!("work_creation_{backend}_{bootstrap}");
            let reference = format!("original-{backend}-{bootstrap}");
            let conflicting = format!("conflicting-{backend}-{bootstrap}");
            let mut work = f.work(&id);
            let generation = if bootstrap { 2 } else { 1 };
            let lane = format!("dispatch-{backend}-{bootstrap}");
            let plan: LeadBinding = serde_json::from_value(json!({
                "registration_title":"Frozen title", "kind":backend,"ref_id":reference,
                "profile":null,"model":"kept-model","model_provider":"kept-provider",
                "reasoning_effort":"max", "generation":generation,"history":[],
                "rollover_internal_turns":if bootstrap { 1 } else { 0 },
                "dispatch_id":lane,"turn_id":if backend == "codex" { json!("assigned-turn") } else { Value::Null },
                "selection":if backend == "chatgpt" {json!(NativeSelection {
                    model:"kept-model".to_owned(), thinking_effort:Some("max".to_owned())
                })} else {Value::Null}
            })).unwrap();
            let purpose = if bootstrap {
                let mut old = plan.clone();
                old.ref_id = format!("old-{reference}");
                old.generation = 1;
                old.dispatch_id = None;
                old.turn_id = None;
                work.bind_lead(old);
                let mut intent = LeadRollover::new(backend, "frozen reason");
                intent.lane_id = lane.clone();
                intent.registration_title = plan.registration_title.clone();
                intent.model = plan.model.clone();
                intent.model_provider = plan.model_provider.clone();
                intent.reasoning_effort = plan.reasoning_effort.clone();
                intent.selection = plan.selection.clone();
                intent.legacy_dispatched = true;
                intent.legacy_chat_id = Some(reference.clone());
                work.lead_rollover = Some(intent);
                LeadRoundPurpose::Bootstrap
            } else {
                work.pending_lead = Some(plan.clone());
                LeadRoundPurpose::Launch
            };
            let mut round = LeadRound::new(lane, &plan, purpose);
            round.turn_id = plan.turn_id.clone();
            round.accepted = true;
            work.lead_round = Some(round);
            let dir = f.ledger.work_dir(&id).unwrap();
            ledger::ensure_private_dir(&dir).unwrap();
            let file = dir.join("work.json");
            let original = serde_json::to_vec(&work).unwrap();
            ledger::write_atomic_private(&file, &original).unwrap();
            let loaded = f.ledger.load_work(&id).unwrap();
            assert_eq!(fs::read(&file).unwrap(), original);
            assert_eq!(
                serde_json::to_value(
                    loaded
                        .creation_candidate(loaded.lead_round.as_ref().unwrap())
                        .unwrap()
                )
                .unwrap(),
                serde_json::to_value(&plan).unwrap()
            );
            if bootstrap {
                let intent = loaded.lead_rollover.as_ref().unwrap();
                assert!(!intent.legacy_dispatched && intent.legacy_chat_id.is_none());
            } else {
                let pending = loaded.pending_lead.as_ref().unwrap();
                assert!(pending.ref_id.is_empty() && pending.turn_id.is_none());
            }
            assert_eq!(
                loaded.session_owner(backend, &reference).unwrap(),
                Some(format!("L{generation}"))
            );
            let mut completed = loaded.clone();
            completed.lead_round.as_mut().unwrap().disposition = Some(RoundDisposition::Completed);
            assert!(
                !completed.manual_title_ready(backend, &reference),
                "Unbound creation still owns its title"
            );
            f.ledger.save_work(&loaded).unwrap();
            let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            if bootstrap {
                assert_eq!(saved["lead_rollover"]["chat_id"], reference);
                assert_eq!(saved["lead_rollover"]["dispatched"], true);
            } else {
                assert_eq!(saved["pending_lead"]["ref_id"], reference);
                assert_eq!(
                    saved["pending_lead"]["turn_id"],
                    serde_json::json!(plan.turn_id)
                );
            }
            let mut contradictory = saved;
            if bootstrap {
                contradictory["lead_rollover"]["chat_id"] = json!(conflicting);
            } else {
                contradictory["pending_lead"]["ref_id"] = json!(conflicting);
            }
            ledger::write_atomic_private(&file, &serde_json::to_vec(&contradictory).unwrap())
                .unwrap();
            let retained = f.ledger.load_work(&id).unwrap();
            assert!(retained.retained_lead_effect().is_err());
            assert!(!retained.lead_effect_available());
            for known in [&reference, &conflicting] {
                assert_eq!(
                    retained.session_owner(backend, known).unwrap(),
                    Some(format!("L{generation}"))
                );
            }
            f.ledger.save_work(&retained).unwrap();
            let unchanged: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            assert_eq!(unchanged["lead_round"]["ref_id"], reference);
            assert_eq!(
                if bootstrap {
                    &unchanged["lead_rollover"]["chat_id"]
                } else {
                    &unchanged["pending_lead"]["ref_id"]
                },
                &json!(conflicting)
            );
            if bootstrap {
                // An old created-session claim without a saved round is
                // still an attempted effect even if its legacy flag is false.
                work.lead_round = None;
                work.lead_rollover.as_mut().unwrap().legacy_dispatched = false;
                ledger::write_atomic_private(&file, &serde_json::to_vec(&work).unwrap()).unwrap();
                let original = f.ledger.load_work(&id).unwrap();
                let round = original.rollover_round().unwrap();
                assert_eq!(round.ref_id, reference);
                assert!(!round.accepted && round.unresolved() && round.turn_id.is_none());
                assert!(!original.lead_effect_available());
                assert_eq!(
                    original.session_owner(backend, &reference).unwrap(),
                    Some(format!("L{generation}"))
                );
            }
        }
    }
}

#[test]
fn assigned_creation_identity_is_persisted_once_before_binding() {
    use codex_daemon_client::AssignedIdentity;
    use ledger::{LeadBinding, LeadRound, LeadRoundPurpose};
    let f = Fixture::new();
    let mut work = f.work("work_assigned_creation");
    let plan: LeadBinding = serde_json::from_value(json!({
        "kind":"codex","ref_id":"","profile":null,"generation":1,
        "history":[],"rollover_internal_turns":0,"dispatch_id":"dispatch-owned","turn_id":null
    }))
    .unwrap();
    work.lead_round = Some(LeadRound::new(
        "dispatch-owned".to_owned(),
        &plan,
        LeadRoundPurpose::Launch,
    ));
    work.pending_lead = Some(plan);
    f.ledger.save_work(&work).unwrap();
    f.ledger
        .record_codex_round(&mut work, AssignedIdentity::Thread("created-thread"))
        .unwrap();
    assert!(work.pending_lead.as_ref().unwrap().ref_id.is_empty());
    let loaded = f.ledger.load_work(&work.work_id).unwrap();
    assert_eq!(loaded.lead_round.as_ref().unwrap().ref_id, "created-thread");
    assert_eq!(loaded.pending_lead_view().unwrap().ref_id, "created-thread");
    assert_eq!(
        loaded.session_owner("codex", "created-thread").unwrap(),
        Some("L1".to_owned())
    );
    assert!(!loaded.lead_effect_available());
    f.ledger
        .record_codex_round(
            &mut work,
            AssignedIdentity::Turn {
                thread_id: "created-thread",
                turn_id: "assigned-turn",
            },
        )
        .unwrap();
    assert!(work.pending_lead.as_ref().unwrap().turn_id.is_none());
    let file = f.ledger.work_dir(&work.work_id).unwrap().join("work.json");
    let bytes = fs::read(&file).unwrap();
    let stored: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(stored["lead_round"]["turn_id"], "assigned-turn");
    assert_eq!(stored["pending_lead"]["turn_id"], "assigned-turn");
    assert!(f
        .ledger
        .record_codex_round(&mut work, AssignedIdentity::Thread("different-thread"))
        .is_err());
    assert_eq!(fs::read(&file).unwrap(), bytes);
}
