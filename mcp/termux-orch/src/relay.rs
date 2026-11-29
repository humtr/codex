//! Deterministic `Runtime (R)` daemon (`termux-orch relay`).
//!
//! Scans active `Work`s in `~/.local/state/codex/orchestration/jobs/`:
//! 1. Observes running `Worker` / `Verifier` participants via existing owners
//!    (`codex app-server daemon` or `chatgpt-provider /control/observe`).
//! 2. Appends idempotent settlement events into `Typed Inbox` (`events.jsonl`).
//! 3. Evaluates declarative `Wait-Set` triggers (`all_of`, `any_of`, `on_user_event`,
//!    `deadline_secs`) under hard Circuit Breakers (`max_wakeups`, `max_wall_secs`,
//!    cooldown).
//! 4. Delivers wake-ups and `Front` reports (`inject_and_notify` default or
//!    `notify_only`) with server `stream_status` collision guard + exponential
//!    backoff + `termux-notification`, advancing `consumed_seq` only on confirmed
//!    dispatch.

use crate::ledger::{
    generate_id, now_unix, truncate_chars, InboxEvent, Isolation, LeadRound, LeadRoundPurpose,
    Ledger, Participant, PendingDelivery, RoundDisposition, StepFailure, Verdict, Verification,
    VerificationPolicy, WaitSet, WorkRecord,
};
use crate::owners::{OwnerClient, DEFAULT_429_COOLDOWN_SECS};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DEFAULT_ROLLOVER_CHECK_SECS: u64 = 60;
mod daemon;
mod delivery;
mod steps;

pub use daemon::{run_relay_daemon, run_requests};
pub use delivery::enqueue_delivery_if_absent;
use delivery::DeliveryOutcome;

fn relay_log(event: &str, fields: serde_json::Value) {
    eprintln!(
        "{}",
        json!({
            "component": "termux-orch-relay",
            "event": event,
            "ts_unix": now_unix(),
            "data": fields
        })
    );
}

/// Apply the same durable budget disposition at every new-effect admission.
/// Do not call this to reconcile or project an already admitted effect.
pub(crate) fn pause_if_budget_exhausted(
    ledger: &Ledger,
    work: &mut WorkRecord,
    now: u64,
    needs_wake_slot: bool,
) -> Result<bool, String> {
    let Some((limit, value)) = work.exhausted_budget(now, needs_wake_slot) else {
        return Ok(false);
    };
    if !work.can_start() {
        return Ok(true);
    }
    let id = format!("budget_trip:{limit}:{value}");
    let cause = format!("{limit} ({value}) exhausted");
    let data = json!({"cause":cause,"limit":limit,"value":value});
    let (event, _) = ledger
        .append_event_if_absent(
            work,
            &id,
            "budget.exhausted",
            "runtime",
            &cause,
            data.clone(),
        )
        .map_err(|e| e.to_string())?;
    if event.kind != "budget.exhausted" || event.data != data {
        return Err("budget_disposition_conflict".to_owned());
    }
    work.state = "waiting_user".to_owned();
    work.updated_at_unix = now;
    if !ledger
        .delivery_recorded(&work.work_id, &id)
        .map_err(|e| e.to_string())?
    {
        enqueue_delivery_if_absent(work,PendingDelivery{
            delivery_id:id,target:"front".to_owned(),kind:"budget_exhausted".to_owned(),
            title:format!("[Work] {} — budget exhausted",work.title),
            payload_text:format!("[ORCH_BUDGET_EXHAUSTED] work_id={}\n{cause}\nExtend the budget with orch_call(budget_extend) or cancel the Work.",work.work_id),
            advance_seq_to: None,
            notification_only_reason: None,dispatch:None,receipts_tracked:true,notified:false,
            attempts:0,next_attempt_unix:now,last_error:None,created_at_unix:now,
        });
    }
    ledger.save_work(work).map_err(|e| e.to_string())?;
    Ok(true)
}

pub(crate) fn pause_for_inbox_problem(
    ledger: &Ledger,
    work: &mut WorkRecord,
    reason: &str,
) -> Result<(), String> {
    if !work.can_start() {
        return Ok(());
    }
    let id = format!("inbox-prefix:{}:{reason}", work.consumed_seq);
    let detail = format!(
        "{reason}: Inbox prefix after {} requires recovery; cursor retained",
        work.consumed_seq
    );
    let data = json!({"consumed_seq":work.consumed_seq,"reason":reason});
    // A malformed complete Inbox row forbids appending to that log.
    // Preserve the bad bytes, but persist the blocked Work and its existing
    // notification outbox so the user has a durable actionable state.
    match ledger.append_event_if_absent(
        work,
        &id,
        "inbox.prefix_unconfirmed",
        "runtime",
        &detail,
        data.clone(),
    ) {
        Ok((event, _)) if event.kind == "inbox.prefix_unconfirmed" && event.data == data => (),
        Ok(_) => return Err("inbox_prefix_disposition_conflict".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            relay_log(
                "inbox_recovery_notice_unprojected",
                json!({"work_id":work.work_id,"reason":reason}),
            );
        }
        Err(error) => return Err(error.to_string()),
    }
    work.state = "waiting_user".to_owned();
    if !ledger
        .delivery_recorded(&work.work_id, &id)
        .map_err(|e| e.to_string())?
    {
        enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id: id,
                target: "front".to_owned(),
                kind: "waiting_user".to_owned(),
                title: format!("{} — Inbox recovery required", work.title),
                payload_text: detail,
                advance_seq_to: None,
                notification_only_reason: None,
                dispatch: None,
                receipts_tracked: true,
                notified: false,
                attempts: 0,
                next_attempt_unix: now_unix(),
                last_error: None,
                created_at_unix: now_unix(),
            },
        );
    }
    ledger.save_work(work).map_err(|e| e.to_string())
}

#[derive(Debug, Default, Clone)]
pub struct TickSummary {
    pub works_scanned: usize,
    pub participants_settled: usize,
    pub wait_sets_fired: usize,
    pub deliveries_sent: usize,
    pub deliveries_deferred: usize,
    pub budget_trips: usize,
    pub errors: usize,
}

pub struct RelayEngine {
    ledger: Ledger,
    owners: OwnerClient,
    rollover_checks: Mutex<HashMap<String, (Instant, u64)>>,
    rollover_check_interval: Duration,
}

#[derive(Clone, Copy)]
enum ObserveTarget {
    LeadRound,
    Participant(usize),
}
impl ObserveTarget {
    fn deadline(self, work: &mut WorkRecord) -> Result<&mut u64, String> {
        match self {
            Self::LeadRound => work
                .lead_round
                .as_mut()
                .map(|r| &mut r.next_remote_observe_unix)
                .ok_or("lead_round_missing".into()),
            Self::Participant(index) => work
                .participants
                .get_mut(index)
                .map(|p| &mut p.next_remote_observe_unix)
                .ok_or("participant_missing".into()),
        }
    }
}

impl RelayEngine {
    pub fn new(ledger: Ledger, owners: OwnerClient) -> Self {
        let secs = std::env::var("ORCH_ROLLOVER_CHECK_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|n| n.clamp(0, 600))
            .unwrap_or(DEFAULT_ROLLOVER_CHECK_SECS);
        Self {
            ledger,
            owners,
            rollover_checks: Mutex::new(HashMap::new()),
            rollover_check_interval: Duration::from_secs(secs),
        }
    }

    fn should_check_rollover(&self, work: &WorkRecord) -> bool {
        if self.owners.chatgpt_cooldown_remaining_secs() > 0 {
            return false;
        }
        let Ok(mut guard) = self.rollover_checks.lock() else {
            return false;
        };
        let now = Instant::now();
        match guard.get(&work.work_id).copied() {
            None => {
                guard.insert(work.work_id.clone(), (now, work.last_seq));
                true
            }
            Some((last_at, last_seq)) => {
                if now.duration_since(last_at) < self.rollover_check_interval {
                    return false;
                }
                if work.budget.lead_rollover_turns == 0 && work.last_seq == last_seq {
                    return false;
                }
                guard.insert(work.work_id.clone(), (now, work.last_seq));
                true
            }
        }
    }

    fn invalidate_rollover_check(&self, work_id: &str) {
        if let Ok(mut guard) = self.rollover_checks.lock() {
            guard.remove(work_id);
        }
    }

    /// A single durable admission for remote observation/marker read of an
    /// existing Work-owned effect. Reserve before the call, then pace from
    /// completion and any new owner cooldown. Reentry does not reset it.
    fn remote_observe<T>(
        &self,
        work: &mut WorkRecord,
        target: ObserveTarget,
        operation: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let now = now_unix();
        if self.owners.chatgpt_cooldown_remaining_secs() > 0 || *target.deadline(work)? > now {
            return Err("remote_observe_deferred".into());
        }
        *target.deadline(work)? = now.saturating_add(60);
        self.ledger.save_work(work).map_err(|e| e.to_string())?;
        let result = operation();
        *target.deadline(work)? = now_unix()
            .saturating_add(60)
            .max(self.owners.chatgpt_cooldown_until_unix());
        self.ledger.save_work(work).map_err(|e| e.to_string())?;
        result
    }

    /// Inspect the actual original lane locally first. Only a positive
    /// recovery-needed receipt or unavailable historical public output can
    /// admit remote recovery, never an absent lane or unrelated history.
    fn observe_exact_lane(
        &self,
        work: &mut WorkRecord,
        target: ObserveTarget,
        lane: &str,
        chat: Option<&str>,
        want_output: bool,
        observed: Option<Value>,
    ) -> Result<Value, String> {
        let local = match observed {
            Some(value) => value,
            None => self.owners.chatgpt_observe_exact(lane, chat, true)?,
        };
        let exact =
            local["lane_id"] == lane && chat.is_none_or(|expected| local["chat_id"] == expected);
        let recover = local["remote_recovery_required"] == true
            && local["state"] == "error"
            && local["chat_id"].is_string();
        let output = want_output
            && local["state"] == "settled"
            && local["output_unavailable"] == true
            && local["message_id"].is_string()
            && crate::owners::native_terminal_disposition(&local);
        if exact && (recover || output) {
            // Prepared wire evidence authorizes only recovery of this
            // original scope; it does not establish accepted selection.
            let scope_matches = match target {
                ObserveTarget::Participant(index) => crate::owners::participant_scope_matches(
                    &local,
                    &work.participants[index],
                    work.chatgpt_scope(),
                ),
                ObserveTarget::LeadRound => {
                    crate::owners::native_receipt_identity(&local, lane, chat, work.chatgpt_scope())
                }
            };
            if !scope_matches {
                return Err("chatgpt_observation_identity_unconfirmed".into());
            }
            let exact_chat = local["chat_id"].as_str().or(chat);
            let value = self.remote_observe(work, target, || {
                self.owners.chatgpt_observe_exact(lane, exact_chat, false)
            })?;
            if (crate::owners::native_terminal_disposition(&value) || value["generating"] == true)
                && (value["lane_id"] != lane || value["chat_id"].as_str() != exact_chat)
            {
                return Err("chatgpt_observation_identity_unconfirmed".into());
            }
            return Ok(value);
        }
        Ok(local)
    }

    fn observe_chatgpt_participant(
        &self,
        work: &mut WorkRecord,
        index: usize,
        observed: Option<Value>,
    ) -> Result<crate::owners::ChatGptObservation, String> {
        let p = work.participants[index].clone();
        let target = ObserveTarget::Participant(index);
        if let Some(lane) = p.dispatch_id.as_deref() {
            let value =
                self.observe_exact_lane(work, target, lane, Some(&p.ref_id), true, observed)?;
            if crate::owners::native_terminal_disposition(&value)
                && !crate::owners::participant_scope_matches(&value, &p, work.chatgpt_scope())
            {
                return Err("chatgpt_observation_identity_unconfirmed".into());
            }
            return OwnerClient::parse_chatgpt_observation(&value, &p.ref_id, Some(lane), true);
        }
        let local = self.owners.chatgpt_observe_chat(&p.ref_id, true)?;
        if local.state != "not_found" {
            return Ok(local);
        }
        self.remote_observe(work, target, || self.owners.chatgpt_observe(&p.ref_id))
    }

    fn require_dispatch_reconciliation(
        &self,
        work: &mut WorkRecord,
        index: usize,
        now: u64,
        reason: &str,
    ) -> Result<(), String> {
        let p = &mut work.participants[index];
        if p.is_terminal() || p.state == "reconciliation_required" {
            return Ok(());
        }
        let dispatch = p.dispatch_id.clone();
        let participant = p.participant_id.clone();
        let chat = p.ref_id.clone();
        let (id, original) = match dispatch.as_deref() {
            Some(dispatch) => (
                format!("dispatch-reconciliation:{dispatch}"),
                format!("original dispatch {dispatch}"),
            ),
            None => (
                format!("session-reconciliation:{participant}:{chat}"),
                format!("attached session {chat}"),
            ),
        };
        let detail =
            format!("{participant}: {original}: {reason}; reconciliation required (not settled)");
        p.state = "reconciliation_required".to_owned();
        p.result_summary = Some(detail.clone());
        p.updated_at_unix = now;
        if work.state != "cancelling" {
            work.state = "waiting_user".to_owned();
        }
        self.ledger
            .append_event_if_absent(
                work,
                &id,
                "participant.reconciliation_required",
                "runtime",
                &detail,
                json!({"participant_id":participant,"dispatch_id":dispatch,"ref_id":chat}),
            )
            .map_err(|error| error.to_string())?;
        if self
            .ledger
            .delivery_recorded(&work.work_id, &id)
            .map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id: id,
                target: "front".to_owned(),
                kind: "waiting_user".to_owned(),
                title: format!("{} — dispatch reconciliation required", work.title),
                payload_text: detail,
                advance_seq_to: None,
                notification_only_reason: None,
                dispatch: None,
                receipts_tracked: true,
                notified: false,
                attempts: 0,
                next_attempt_unix: now,
                last_error: None,
                created_at_unix: now,
            },
        );
        Ok(())
    }

    fn reconcile_lead_round(&self, work: &mut WorkRecord, now: u64) -> Result<bool, String> {
        match work.retained_lead_effect() {
            Ok(Some(round)) if work.lead_round.is_none() => {
                work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
                work.lead_round = Some(round);
                self.ledger.save_work(work).map_err(|e| e.to_string())?;
            }
            Ok(_) => (),
            Err(error) => {
                self.notice_lead_reconciliation(work, None, error)?;
                return Ok(false);
            }
        }
        let Some(mut round) = work.lead_round.clone() else {
            return Ok(false);
        };
        let mut freshly_active = false;
        if round.unresolved() && now >= round.next_probe_at_unix {
            let result = if round.backend == "chatgpt" {
                self.observe_exact_lane(
                    work,
                    ObserveTarget::LeadRound,
                    &round.lane_id,
                    (!round.ref_id.is_empty()).then_some(round.ref_id.as_str()),
                    false,
                    None,
                )
                .and_then(|receipt| {
                    self.owners
                        .observe_lead_round(work, &mut round, Some(&receipt))
                })
            } else {
                self.owners.observe_lead_round(work, &mut round, None)
            };
            // The durable remote pacing update belongs to this same round.
            if let Some(saved) = &work.lead_round {
                round.next_remote_observe_unix = saved.next_remote_observe_unix;
            }
            match result {
                Ok(selection) => {
                    round.unconfirmed_reads = 0;
                    if round.unresolved() && round.accepted {
                        // Only a fresh exact positive running observation
                        // authorizes an interrupt; pace both owners.
                        freshly_active = round.backend != "codex"
                            || round.error.as_deref()
                                != Some(crate::owners::CODEX_OUTPUT_UNAVAILABLE);
                        round.next_probe_at_unix = now.saturating_add(2);
                    }
                    if matches!(round.purpose, LeadRoundPurpose::Launch) {
                        if let Some(lead) = work.pending_lead.as_mut().filter(|lead| {
                            lead.dispatch_id.as_deref() == Some(round.lane_id.as_str())
                                && lead.generation == round.generation
                        }) {
                            lead.ref_id = round.ref_id.clone();
                            lead.turn_id = round.turn_id.clone();
                            if selection.is_some() {
                                lead.selection = selection;
                            }
                        }
                    } else if matches!(round.purpose, LeadRoundPurpose::Bootstrap) {
                        if let Some(rollover) = work
                            .lead_rollover
                            .as_mut()
                            .filter(|r| r.lane_id == round.lane_id)
                        {
                            if !round.ref_id.is_empty() {
                                rollover.chat_id = Some(round.ref_id.clone());
                            }
                            if selection.is_some() {
                                rollover.selection = selection;
                            }
                        }
                    }
                }
                Err(error) => {
                    round.next_probe_at_unix =
                        now_unix().saturating_add(if error == "remote_observe_deferred" {
                            2
                        } else {
                            60
                        });
                    if matches!(
                        error.as_str(),
                        "lead_round_original_lane_missing"
                            | "lead_round_marker_unconfirmed"
                            | "lead_round_thread_unconfirmed"
                            | "codex_delivery_marker_ambiguous"
                            | "lead_round_turn_unconfirmed"
                            | "lead_round_native_identity_unconfirmed"
                            | "lead_round_native_disposition_unconfirmed"
                            | "lead_round_native_selection_unconfirmed"
                            | "codex_observation_thread_mismatch"
                    ) {
                        round.unconfirmed_reads = round.unconfirmed_reads.saturating_add(1);
                    }
                    // An uncertain/mismatched receipt is not settlement and
                    // cannot authorize retry or a new generation.
                    if round.unconfirmed_reads >= 5
                        || error == "lead_round_original_lane_missing"
                        || crate::owners::codex_reconciliation_required(&error)
                    {
                        work.lead_round = Some(round.clone());
                        self.ledger.save_work(work).map_err(|e| e.to_string())?;
                        self.notice_lead_reconciliation(work, Some(&round), &error)?;
                    }
                }
            }
            work.lead_round = Some(round.clone());
            self.ledger.save_work(work).map_err(|e| e.to_string())?;
        }
        if matches!(round.purpose, LeadRoundPurpose::Launch) {
            if let Some(mut lead) = work.pending_lead.clone().filter(|l| {
                l.dispatch_id.as_deref() == Some(round.lane_id.as_str())
                    && l.generation == round.generation
            }) {
                if round.accepted
                    && !matches!(
                        round.disposition,
                        Some(
                            RoundDisposition::Failed
                                | RoundDisposition::Stopped
                                | RoundDisposition::RejectedBeforeDispatch
                        )
                    )
                    && (lead.kind == "codex" && lead.turn_id.is_some()
                        || lead.kind == "chatgpt" && lead.selection.is_some())
                    && !round.ref_id.is_empty()
                    && !work.is_terminal()
                    && work.state != "cancelling"
                {
                    if self
                        .ledger
                        .session_claimed(
                            work,
                            &lead.kind,
                            &round.ref_id,
                            &format!("L{}", lead.generation),
                            None,
                        )
                        .unwrap_or(true)
                    {
                        self.notice_lead_reconciliation(
                            work,
                            Some(&round),
                            "lead_session_binding_conflict",
                        )?;
                        return Ok(false);
                    }
                    lead.registration_title.get_or_insert_with(|| {
                        crate::ledger::format_lead_title(
                            &work.session_prefixes,
                            lead.generation,
                            &work.title,
                        )
                    });
                    work.bind_lead(lead);
                    self.ledger.save_work(work).map_err(|e| e.to_string())?;
                } else if !round.unresolved() {
                    // Failed/rejected launch has no usable replacement
                    // binding. Keep exact round receipt, pause for recovery.
                    work.pending_lead = None;
                    if work.can_start() {
                        work.state = "waiting_user".to_owned();
                    }
                    self.ledger.save_work(work).map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(freshly_active)
    }

    fn notice_lead_reconciliation(
        &self,
        work: &mut WorkRecord,
        round: Option<&LeadRound>,
        reason: &str,
    ) -> Result<(), String> {
        let (id,detail,data)=match round {
            Some(round)=>(format!("lead-round-reconciliation:{}", round.lane_id),
                format!("L{} original round {} requires reconciliation: {reason}; no replay",round.generation,round.lane_id),
                json!({"lane_id":round.lane_id,"generation":round.generation,"backend":round.backend})),
            None=>("lead-ownership-reconciliation".to_owned(),
                format!("Retained Lead ownership requires reconciliation: {reason}; preserve every original effect"),
                json!({"reason":"lead_ownership_unconfirmed"})),
        };
        let (event, _) = self
            .ledger
            .append_event_if_absent(
                work,
                &id,
                "lead.round_reconciliation_required",
                "runtime",
                &detail,
                data.clone(),
            )
            .map_err(|e| e.to_string())?;
        if event.kind != "lead.round_reconciliation_required" || event.data != data {
            return Err("lead_round_reconciliation_event_conflict".to_owned());
        }
        if work.can_start() {
            work.state = "waiting_user".to_owned();
        }
        if !self
            .ledger
            .delivery_recorded(&work.work_id, &id)
            .map_err(|e| e.to_string())?
        {
            enqueue_delivery_if_absent(
                work,
                PendingDelivery {
                    delivery_id: id,
                    target: "front".to_owned(),
                    kind: "waiting_user".to_owned(),
                    title: format!("{} — Lead round reconciliation", work.title),
                    payload_text: detail,
                    advance_seq_to: None,
                    notification_only_reason: None,
                    dispatch: None,
                    receipts_tracked: true,
                    notified: false,
                    attempts: 0,
                    next_attempt_unix: now_unix(),
                    last_error: None,
                    created_at_unix: now_unix(),
                },
            );
        }
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }

    /// The recorded terminal receipt is the decision source even after a
    /// later conversation head changes. Never re-observe it for projection.
    fn project_lead_round(&self, work: &mut WorkRecord, now: u64) -> Result<(), String> {
        if work.retained_lead_effect().is_err() {
            return Ok(());
        }
        let Some(round) = work
            .lead_round
            .clone()
            .filter(|r| !r.unresolved() && !r.projected)
        else {
            return Ok(());
        };
        // Preserve scheduling intent until its own receipt/cursor projection
        // has completed. In particular, a bootstrap/replay acknowledgement
        // must not be interpreted as a substantive new Lead turn.
        if work.pending_lead.is_some()
            || work.pending_deliveries.iter().any(|d| {
                work.owns_delivery(d)
                    && !(round.disposition == Some(RoundDisposition::RejectedBeforeDispatch)
                        && d.dispatch.is_none()
                        && d.last_error == round.error
                        && match round.rejection() {
                            Some(crate::ledger::LeadRejection::RetryAt(at)) => {
                                d.next_attempt_unix >= at
                            }
                            Some(crate::ledger::LeadRejection::Context) => true,
                            _ => false,
                        })
            })
            || (matches!(round.purpose, LeadRoundPurpose::Bootstrap)
                && work.lead_rollover.as_ref().is_some_and(|r| r.dispatched))
            || (matches!(round.purpose, LeadRoundPurpose::Replay { .. })
                && work
                    .lead_replay
                    .as_ref()
                    .is_some_and(|r| r.dispatched_until.is_some()))
        {
            return Ok(());
        }
        let disposition = round.disposition.expect("terminal round");
        let mut data = json!({"lane_id":round.lane_id,"generation":round.generation,
            "backend":round.backend,"ref_id":round.ref_id,"turn_id":round.turn_id,
            "purpose":round.purpose,"disposition":disposition,"error":round.error});
        if let Some(at) = round.retry_not_before_unix {
            data["retry_not_before_unix"] = json!(at);
        }
        // Keep the established typed launch-failure contract without
        // creating a second event for the same terminal execution.
        let kind = if matches!(round.purpose, LeadRoundPurpose::Launch)
            && disposition != RoundDisposition::Completed
        {
            "lead.dispatch_failed"
        } else {
            "lead.round_settled"
        };
        let (event, _) = self
            .ledger
            .append_event_if_absent(
                work,
                &format!("lead-round:{}", round.lane_id),
                kind,
                "runtime",
                &format!(
                    "L{} original round settled: {:?}",
                    round.generation, disposition
                ),
                data.clone(),
            )
            .map_err(|e| e.to_string())?;
        // The deployed round-v1 writer fsynced the same terminal event
        // without the optional retry deadline. A later snapshot save may
        // already have upgraded the Work schema, so validate the exact
        // legacy event shape here, not the current snapshot schema.
        // The durable round remains the deadline authority; never repair
        // the old event or calculate a new deadline on projection.
        if !round.accepted
            && disposition == RoundDisposition::RejectedBeforeDispatch
            && round.retry_not_before_unix.is_some()
            && matches!(
                round.error.as_deref(),
                Some("backend_http_429" | "retry_after_cooldown" | "local_rate_limit")
            )
            && event.data.get("retry_not_before_unix").is_none()
        {
            data.as_object_mut()
                .expect("round settlement object")
                .remove("retry_not_before_unix");
        }
        if event.kind != kind || event.actor != "runtime" || event.data != data {
            return Err("lead_round_disposition_event_conflict".to_owned());
        }
        if kind == "lead.dispatch_failed"
            && work.can_start()
            && !work.lead.as_ref().is_some_and(|lead| round.owns_lead(lead))
        {
            self.project_launch_failure_notice(work, &round, &event.summary, now)?;
        }
        work.lead_round
            .as_mut()
            .expect("same locked round")
            .projected = true;
        work.derive_lead_continuation(now);
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }

    /// Reuse C48's already committed notification identity, including the
    /// event-only and delivery-ack-before-snapshot interruption windows.
    /// A completed notice cannot be made pending again by schema import.
    fn project_launch_failure_notice(
        &self,
        work: &mut WorkRecord,
        round: &LeadRound,
        summary: &str,
        now: u64,
    ) -> Result<(), String> {
        let current_id = format!("lead-round:{}", round.lane_id);
        let legacy_id = format!("lead-reconcile:{}", round.lane_id);
        let current_ack = format!("delivered:{current_id}");
        let legacy_ack = format!("delivered:{legacy_id}");
        // One exact receipt scan at terminal projection, not another
        // inventory pass or an ordinary per-tick notification registry.
        let events = self
            .ledger
            .read_committed_events(work, |event| {
                event.event_id == legacy_id
                    || event.event_id == current_ack
                    || event.event_id == legacy_ack
            })
            .map_err(|e| e.to_string())?;
        let conflict = || "lead_launch_notice_conflict".to_owned();
        let legacy = events.iter().find(|e| e.event_id == legacy_id);
        let (id, ack, title, payload) = if let Some(event) = legacy {
            let reason = event.data["reason"].as_str().ok_or_else(conflict)?;
            if event.kind != "lead.reconciliation_required"
                || event.actor != "runtime"
                || event.data != json!({"lane_id":round.lane_id,"reason":reason})
            {
                return Err(conflict());
            }
            (
                &legacy_id,
                &legacy_ack,
                format!("{} - Lead reconciliation", work.title),
                format!(
                    "Original Lead round {}: {reason}. Retained; no replay.",
                    round.lane_id
                ),
            )
        } else {
            (
                &current_id,
                &current_ack,
                format!("{} - Lead launch failed", work.title),
                summary.to_owned(),
            )
        };
        let mut pending = work
            .pending_deliveries
            .iter()
            .filter(|d| d.delivery_id == current_id || d.delivery_id == legacy_id);
        if let Some(d) = pending.next() {
            if &d.delivery_id != id
                || d.target != "front"
                || d.kind != "waiting_user"
                || d.advance_seq_to.is_some()
                || pending.next().is_some()
            {
                return Err(conflict());
            }
        }
        for event in events.iter().filter(|e| e.event_id != legacy_id) {
            if &event.event_id != ack || event.actor != "runtime" {
                return Err(conflict());
            }
            let data = json!({"delivery_id":id,"target":"front","kind":"waiting_user"});
            let valid = match event.kind.as_str() {
                "delivery.front_sent" => event.data == data,
                "delivery.notification_only" => {
                    event.data
                        == json!({
                    "delivery_id":id,"target":"front","kind":"waiting_user",
                    "reason":crate::owners::PICKER_UNVERIFIED})
                }
                _ => false,
            };
            if !valid {
                return Err(conflict());
            }
        }
        work.state = "waiting_user".to_owned();
        if events.iter().any(|e| &e.event_id == ack) {
            // C48 could fsync the delivery receipt before saving removal
            // or the notified bit. The exact receipt, not that stale row,
            // proves completion. Do not contact the notification owner.
            work.pending_deliveries.retain(|d| &d.delivery_id != id);
        } else {
            enqueue_delivery_if_absent(
                work,
                PendingDelivery {
                    delivery_id: id.clone(),
                    target: "front".to_owned(),
                    kind: "waiting_user".to_owned(),
                    title,
                    payload_text: payload,
                    advance_seq_to: None,
                    notification_only_reason: None,
                    dispatch: None,
                    receipts_tracked: true,
                    notified: false,
                    attempts: 0,
                    next_attempt_unix: now,
                    last_error: None,
                    created_at_unix: now,
                },
            );
        }
        Ok(())
    }

    fn ensure_lead_continuation(&self, work: &mut WorkRecord, now: u64) -> Result<(), String> {
        if work.derive_lead_continuation(now) {
            self.ledger.save_work(work).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn tick_once(&self) -> TickSummary {
        let mut summary = TickSummary::default();
        let Ok(ids) = self.ledger.list_work_ids() else {
            summary.errors += 1;
            return summary;
        };
        for work_id in ids {
            if let Ok(part) = self.process_work(&work_id) {
                summary.works_scanned += 1;
                summary.participants_settled += part.participants_settled;
                summary.wait_sets_fired += part.wait_sets_fired;
                summary.deliveries_sent += part.deliveries_sent;
                summary.deliveries_deferred += part.deliveries_deferred;
                summary.budget_trips += part.budget_trips;
            } else {
                summary.errors += 1;
            }
        }
        summary
    }

    /// The existing relay reconciles only the pending title of a registered
    /// binding. It never dispatches a model, and a persisted verified event
    /// is enough to recover a crash before the pending cursor was removed.
    fn reconcile_session_titles(&self, work: &mut WorkRecord, now: u64) -> Result<(), String> {
        if matches!(work.state.as_str(), "cancelling" | "cancelled") {
            return Ok(());
        }
        let mut idx = 0;
        while idx < work.pending_session_titles.len() {
            let pending = work.pending_session_titles[idx].clone();
            let (event, registration) = self
                .ledger
                .pending_title_registration(work, &pending)
                .map_err(|e| e.to_string())?;
            if self
                .ledger
                .recover_title_disposition(work, &event, &registration)
                .map_err(|e| e.to_string())?
            {
                let metadata = match self
                    .ledger
                    .lock_session_metadata(&registration.backend, &registration.ref_id)
                {
                    Ok(lease) => lease,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        idx += 1;
                        continue;
                    }
                    Err(e) => return Err(e.to_string()),
                };
                // A terminal record may remain after event fsync and a
                // crash before cursor removal. Project/release it first.
                if metadata
                    .pending()
                    .map_err(|e| e.to_string())?
                    .as_ref()
                    .is_some_and(|a| {
                        a.registration.as_ref().is_some_and(|r| {
                            r.work_id == work.work_id
                                && r.registration_id == pending.registration_id
                        })
                    })
                {
                    self.owners
                        .reconcile_title_metadata(&self.ledger, &metadata, Some(work))?;
                }
                if work
                    .pending_session_titles
                    .get(idx)
                    .is_some_and(|p| p.registration_id == pending.registration_id)
                {
                    work.pending_session_titles.remove(idx);
                    self.ledger.save_work(work).map_err(|e| e.to_string())?;
                }
                continue;
            }
            if now < pending.next_attempt_unix
                || !registration.ready(work)
                || self
                    .ledger
                    .session_claimed(
                        work,
                        &registration.backend,
                        &registration.ref_id,
                        &registration.participant_id,
                        (registration.role == "verifier")
                            .then_some(registration.participant_id.as_str()),
                    )
                    .map_err(|e| e.to_string())?
            {
                idx += 1;
                continue;
            }
            let metadata = match self
                .ledger
                .lock_session_metadata(&registration.backend, &registration.ref_id)
            {
                Ok(lease) => lease,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    idx += 1;
                    continue;
                }
                Err(error) => return Err(error.to_string()),
            };
            // Persist pacing before the actual metadata effect. Only a
            // matching readback can verify the registered name.
            work.pending_session_titles[idx].next_attempt_unix = now.saturating_add(60);
            self.ledger.save_work(work).map_err(|e| e.to_string())?;
            let result =
                self.owners
                    .rename_registered_title(&self.ledger, work, &metadata, &registration);
            if let Err(error) = result {
                // An already committed cursor removal can be followed by
                // a receipt unlink failure. Never index the next cursor or
                // re-create the old desire in that case.
                let Some(entry) = work
                    .pending_session_titles
                    .get_mut(idx)
                    .filter(|p| p.registration_id == pending.registration_id)
                else {
                    return Err(error);
                };
                entry.next_attempt_unix = if crate::owners::title_authority_conflict(&error) {
                    u64::MAX
                } else {
                    now.saturating_add(60.max(if registration.backend == "chatgpt" {
                        self.owners.chatgpt_cooldown_remaining_secs()
                    } else {
                        0
                    }))
                };
                entry.last_error = Some(truncate_chars(&error, 240));
                self.ledger.save_work(work).map_err(|e| e.to_string())?;
            }
            if work
                .pending_session_titles
                .get(idx)
                .is_some_and(|p| p.registration_id == pending.registration_id)
            {
                idx += 1;
            }
        }
        Ok(())
    }

    fn reconcile_session_titles_or_defer(&self, work: &mut WorkRecord, now: u64) {
        if let Err(reason) = self.reconcile_session_titles(work, now) {
            relay_log(
                "session_title_deferred",
                json!({
                "work_id":work.work_id,"reason":truncate_chars(&reason,240)}),
            );
        }
    }

    pub(crate) fn process_work(&self, work_id: &str) -> Result<TickSummary, String> {
        let _lock = self.ledger.lock_work(work_id).map_err(|e| e.to_string())?;
        let mut work = self
            .ledger
            .load_work_for_update(work_id)
            .map_err(|e| e.to_string())?;
        let mut summary = TickSummary::default();
        // Revocation ends this runtime's authority over the Work, including
        // observations and metadata. Retained uncertainty is evidence, not
        // an invitation to resume reconciliation on a later tick.
        if work.is_detached() {
            return Ok(summary);
        }
        if work.is_terminal()
            && work.lead_effect_available()
            && work.pending_deliveries.is_empty()
            && (work.lead_replay.is_none() || work.state == "cancelled")
        {
            self.ledger
                .project_session_registrations(&mut work)
                .map_err(|e| e.to_string())?;
            self.reconcile_session_titles_or_defer(&mut work, now_unix());
            return Ok(summary);
        }

        let mut dirty = false;
        let now = now_unix();

        let freshly_active = self.reconcile_lead_round(&mut work, now)?;
        let rollover = crate::rollover::Rollover::new(&self.ledger, &self.owners);
        // Project committed evidence before cancellation/terminal cleanup.
        // No new effect is possible through these recovery branches.
        rollover.recover_committed_handoff(&mut work)?;
        if !work.can_start()
            && work.retained_lead_effect().is_ok()
            && work
                .lead_replay
                .as_ref()
                .is_some_and(|r| r.dispatched_until.is_some())
            && work.lead_round.as_ref().is_some_and(|r| !r.unresolved())
        {
            rollover.replay(&mut work)?;
        }
        // Reconcile participant owners independently of Lead scheduling.
        if !work.is_terminal() {
            let mut missing_lanes = Vec::new();
            // Reuse the same tick's owner receipt after recovering a
            // binding; do not observe its lane a second time.
            let mut recovered_observations = HashMap::new();
            let cancelling = work.state == "cancelling";
            for idx in 0..work.participants.len() {
                let participant = work.participants[idx].clone();
                if participant.state != "dispatching"
                    && !(participant.state == "reconciliation_required"
                        && (participant.backend == "chatgpt"
                            && (participant.ref_id.is_empty()
                                || participant.session_origin.is_some())
                            || participant.backend == "codex" && participant.turn_id.is_none()))
                {
                    continue;
                }
                let Some(id) = participant.dispatch_id.as_deref() else {
                    continue;
                };
                let account = work.account_id.clone();
                let user = work.account_user_id.clone();
                let project = work.project_id.clone();
                let scope = crate::ledger::ChatGptScope {
                    account: account.as_deref(),
                    user: user.as_deref(),
                    project: project.as_deref(),
                };
                let binding = if participant.backend == "chatgpt" {
                    let expected =
                        (!participant.ref_id.is_empty()).then_some(participant.ref_id.as_str());
                    let Ok(lane) = self.observe_exact_lane(
                        &mut work,
                        ObserveTarget::Participant(idx),
                        id,
                        expected,
                        false,
                        None,
                    ) else {
                        continue;
                    };
                    if crate::owners::durable_pre_dispatch_rejection(
                        &lane,
                        id,
                        (!participant.ref_id.is_empty()).then_some(participant.ref_id.as_str()),
                        work.chatgpt_scope(),
                    ) {
                        settle_participant(
                            &self.ledger,
                            &mut work,
                            idx,
                            if cancelling { "cancelled" } else { "failed" },
                            lane["error"].as_str().expect("verified rejection reason"),
                            None,
                        )?;
                        summary.participants_settled += 1;
                        continue;
                    }
                    if crate::owners::chatgpt_lane_missing(&lane, id, expected) {
                        if !cancelling && participant.state != "reconciliation_required" {
                            missing_lanes.push(idx);
                        }
                        continue;
                    }
                    if crate::owners::native_dispatch_binding(&lane, &participant, scope).is_none()
                    {
                        continue;
                    }
                    let binding = if crate::owners::native_terminal_disposition(&lane) {
                        self.owners
                            .reconcile_model_dispatch(&participant, Some(&lane), scope)
                    } else {
                        self.remote_observe(&mut work, ObserveTarget::Participant(idx), || {
                            self.owners
                                .reconcile_model_dispatch(&participant, Some(&lane), scope)
                        })
                    };
                    if binding.as_ref().is_ok_and(Option::is_some) {
                        recovered_observations.insert(idx, lane);
                    }
                    binding
                } else {
                    self.owners
                        .reconcile_model_dispatch(&participant, None, scope)
                };
                let binding = match binding {
                    Ok(binding) => binding,
                    Err(error) => {
                        if participant.backend == "codex"
                            && crate::owners::codex_reconciliation_required(&error)
                        {
                            self.require_dispatch_reconciliation(&mut work, idx, now, &error)?;
                            dirty = true;
                        }
                        continue;
                    }
                };
                if let Some((ref_id, turn_id, selection)) = binding {
                    if self
                        .ledger
                        .session_claimed(
                            &work,
                            &participant.backend,
                            &ref_id,
                            &participant.participant_id,
                            participant.session_origin.as_deref(),
                        )
                        .unwrap_or(true)
                    {
                        if !cancelling {
                            self.require_dispatch_reconciliation(
                                &mut work,
                                idx,
                                now,
                                "original session binding or selection conflicts",
                            )?;
                            dirty = true;
                        }
                        continue;
                    }
                    let participant = &mut work.participants[idx];
                    participant.ref_id = ref_id;
                    participant.turn_id = turn_id;
                    if selection.is_some() || participant.session_origin.is_none() {
                        participant.selection = selection;
                    }
                    participant.state = "running".to_owned();
                    participant.registration_title.get_or_insert_with(|| {
                        crate::ledger::format_participant_title(
                            &work.session_prefixes,
                            &participant.role,
                            participant.index,
                            &participant.slug,
                            &participant.task_summary,
                        )
                    });
                    dirty = true;
                }
            }
            self.ledger
                .project_session_registrations(&mut work)
                .map_err(|e| e.to_string())?;
            if work.state == "cancelling" {
                self.progress_cancellation(&mut work, freshly_active, &mut recovered_observations)?;
            }
            let mut newly_settled: Vec<(usize, String, String)> = Vec::new();
            for idx in 0..work.participants.len() {
                let p = work.participants[idx].clone();
                // Explicit starting reservations precede every external
                // execution. Their command/prompt is caller-owned, so a crash
                // cannot replay it. Fixed steps/continuations own durable commands.
                if p.state == "starting" && p.call_id.is_some() && p.step_id.is_none() {
                    newly_settled.push((
                        idx,
                        "failed".to_owned(),
                        "Explicit participant preparation interrupted before execution".to_owned(),
                    ));
                    continue;
                }
                if !work.can_start()
                    || p.is_terminal()
                    || matches!(p.state.as_str(), "dispatching" | "starting")
                    || (p.state == "reconciliation_required"
                        && (p.ref_id.is_empty()
                            || p.backend == "chatgpt" && p.session_origin.is_some()
                            || p.backend == "codex"
                                && p.dispatch_id.is_some()
                                && p.turn_id.is_none()))
                {
                    continue;
                }
                if p.backend != "shell"
                    && !p.ref_id.is_empty()
                    && self
                        .ledger
                        .session_claimed(
                            &work,
                            &p.backend,
                            &p.ref_id,
                            &p.participant_id,
                            p.session_origin.as_deref(),
                        )
                        .unwrap_or(true)
                {
                    self.require_dispatch_reconciliation(
                        &mut work,
                        idx,
                        now,
                        "session ownership conflicts",
                    )?;
                    dirty = true;
                    continue;
                }
                match p.backend.as_str() {
                    "codex" => {
                        let original = p.managed_codex_identity();
                        let known_completed =
                            p.known_codex_completion().map_err(|e| e.to_string())?;
                        if p.dispatch_id.is_some() && original.is_none() {
                            self.require_dispatch_reconciliation(
                                &mut work,
                                idx,
                                now,
                                "codex_original_turn_identity_unconfirmed",
                            )?;
                            dirty = true;
                            continue;
                        }
                        match self.owners.codex_observe_turn(
                            p.codex_binding.as_ref(),
                            &p.ref_id,
                            p.turn_id.as_deref(),
                        ) {
                            Ok(obs) => {
                                if known_completed
                                    && obs.turn_status.as_deref() != Some("completed")
                                {
                                    // An incompatible later snapshot cannot revoke the
                                    // original cessation or supply a different outcome.
                                    self.require_dispatch_reconciliation(
                                        &mut work,
                                        idx,
                                        now,
                                        "codex_original_completion_conflict",
                                    )?;
                                    dirty = true;
                                    continue;
                                }
                                if obs.turn_status.as_deref() == Some("completed") {
                                    if let Some(identity) = original {
                                        self.ledger
                                            .record_codex_completion(&mut work, idx, identity)
                                            .map_err(|e| e.to_string())?;
                                    }
                                }
                                let settled =
                                    match obs.turn_status.as_deref() {
                                        Some("completed") => {
                                            if let Some(text) = obs.last_assistant_text {
                                                Some(("completed", text))
                                            } else {
                                                self.require_dispatch_reconciliation(
                                                &mut work, idx, now,
                                                "codex_original_turn_output_unavailable: completed",
                                            )?;
                                                dirty = true;
                                                None
                                            }
                                        }
                                        Some(status @ ("failed" | "interrupted")) => {
                                            Some(("failed", format!("Codex turn {status}")))
                                        }
                                        _ => None,
                                    };
                                if let Some((state, detail)) = settled {
                                    newly_settled.push((idx, state.to_owned(), detail));
                                }
                            }
                            Err(error) if crate::owners::codex_reconciliation_required(&error) => {
                                self.require_dispatch_reconciliation(&mut work, idx, now, &error)?;
                                dirty = true;
                            }
                            Err(_) => (),
                        }
                    }
                    "chatgpt" => {
                        if let Ok(obs) = self.observe_chatgpt_participant(
                            &mut work,
                            idx,
                            recovered_observations.remove(&idx),
                        ) {
                            if obs.local_identity_missing {
                                if p.state != "reconciliation_required" {
                                    missing_lanes.push(idx);
                                }
                            } else if !obs.generating
                                && obs.state == "settled"
                                && !obs.output_unavailable
                            {
                                newly_settled.push((
                                    idx,
                                    "completed".to_owned(),
                                    obs.assistant_text,
                                ));
                            } else if !obs.generating && obs.state == "stopped" {
                                newly_settled.push((
                                    idx,
                                    "failed".to_owned(),
                                    "ChatGPT turn stopped".to_owned(),
                                ));
                            } else if obs.state == "error" {
                                let detail =
                                    obs.error.unwrap_or_else(|| "chatgpt_turn_error".to_owned());
                                if !obs.terminal_turn
                                    && matches!(
                                        detail.as_str(),
                                        "backend_http_429"
                                            | "retry_after_cooldown"
                                            | "local_rate_limit"
                                    )
                                {
                                    relay_log(
                                        "worker_observe_rate_limited",
                                        json!({
                                            "work_id": work_id,
                                            "participant": p.participant_id,
                                            "retry_after_secs": obs.retry_after_secs.unwrap_or(DEFAULT_429_COOLDOWN_SECS)
                                        }),
                                    );
                                } else if obs.terminal_turn && !obs.generating {
                                    newly_settled.push((idx, "failed".to_owned(), detail));
                                }
                            }
                        }
                    }
                    "shell" => {
                        let result =
                            crate::shell_job::ShellJob::new(&self.ledger, work_id, &p.ref_id)
                                .and_then(|job| job.observe(p.created_at_unix));
                        match result {
                            Ok(Some((state, summary))) => newly_settled.push((idx, state, summary)),
                            Ok(None) => (),
                            Err(e)
                                if matches!(
                                    e.kind(),
                                    std::io::ErrorKind::InvalidData
                                        | std::io::ErrorKind::InvalidInput
                                ) =>
                            {
                                newly_settled.push((
                                    idx,
                                    "failed".to_owned(),
                                    format!("invalid shell receipt: {e}"),
                                ));
                            }
                            Err(_) => (),
                        }
                    }
                    _ => {}
                }
            }

            for index in missing_lanes {
                self.require_dispatch_reconciliation(
                    &mut work,
                    index,
                    now,
                    "no tracked local lane",
                )?;
                dirty = true;
            }
            // A worker settling in this tick changes the subject of an earlier review.
            newly_settled.sort_by_key(|(idx, _, _)| work.participants[*idx].role == "verifier");
            // Save any newly recovered identity before its outcome.
            if dirty {
                self.ledger.save_work(&work).map_err(|e| e.to_string())?;
                dirty = false;
            }
            for (idx, mut next_state, mut text) in newly_settled {
                let mut changed_paths = None;
                if let Some(tree) = &work.participants[idx].worktree {
                    match self.audit_worker_tree(&work, idx, tree) {
                        Ok(paths) => changed_paths = Some(paths),
                        Err(error) => {
                            next_state = "failed".to_owned();
                            text = error;
                        }
                    }
                }
                settle_participant(
                    &self.ledger,
                    &mut work,
                    idx,
                    &next_state,
                    &text,
                    changed_paths,
                )?;
                summary.participants_settled += 1;
            }
        }

        if dirty {
            self.ledger.save_work(&work).map_err(|e| e.to_string())?;
            dirty = false;
        }
        if work.can_wake_lead() {
            if let Some(wait) = work
                .wait_set
                .clone()
                .filter(|w| w.armed && w.then_verify_shell.is_some())
            {
                self.continue_with_shell(&mut work, &wait, now)?;
            }
        }
        if work.can_start() && work.state != "waiting_user" && !work.steps.is_empty() {
            self.process_steps(&mut work, now)?;
        }
        if work.can_start()
            && work.state != "waiting_user"
            && work.steps.is_empty()
            && work.verification_policy != VerificationPolicy::None
            && work.participants.iter().all(Participant::is_terminal)
        {
            self.dispose_negative_verification(&mut work, "front", None)?;
            if work.can_wake_lead() && work.independent_review_unstarted() {
                let cwd = work.review_cwd.clone().expect("review workspace");
                self.start_plan_review(&mut work, &cwd, now)?;
            }
        }
        if work.is_terminal() && work.retained_lead_effect().is_ok() {
            let round = work.lead_round.as_ref();
            // Discard unstarted scheduling, or only the exact already
            // disposed attempt. Never discard a different uncertain effect.
            if work.lead_rollover.as_ref().is_some_and(|intent| {
                !intent.dispatched
                    || round.is_some_and(|r| {
                        !r.unresolved()
                            && r.lane_id == intent.lane_id
                            && matches!(r.purpose, LeadRoundPurpose::Bootstrap)
                    })
            }) {
                work.lead_rollover = None;
                dirty = true;
            }
            if work.lead_replay.as_ref().is_some_and(|replay| replay.dispatched_until.is_none()
                || round.is_some_and(|r| !r.unresolved() && matches!(r.purpose,
                    LeadRoundPurpose::Replay{through_seq,..} if Some(through_seq)==replay.dispatched_until))) {
                work.lead_replay=None;
                dirty=true;
            }
            if dirty {
                self.ledger.save_work(&work).map_err(|e| e.to_string())?;
                dirty = false;
            }
        }
        self.project_lead_round(&mut work, now)?;
        if work.can_start()
            && work.pending_lead.is_none()
            && work
                .lead_rollover
                .as_ref()
                .is_some_and(|intent| work.can_wake_lead() || intent.dispatched)
        {
            if let Err(error) = rollover.advance(&mut work) {
                relay_log(
                    "lead_rollover_deferred",
                    json!({"work_id":work.work_id,"reason":truncate_chars(&error,160)}),
                );
            }
        }
        self.project_lead_round(&mut work, now)?;
        self.reconcile_session_titles_or_defer(&mut work, now);
        if work.can_start()
            && work
                .lead_replay
                .as_ref()
                .is_some_and(|replay| work.can_wake_lead() || replay.dispatched_until.is_some())
        {
            if let Err(error) = rollover.replay(&mut work) {
                relay_log(
                    "lead_replay_deferred",
                    json!({"work_id":work.work_id,"reason":truncate_chars(&error,160)}),
                );
            }
        }
        self.project_lead_round(&mut work, now)?;
        // Restore any continuation from a previously projected/resumed
        // round before a threshold handoff can replace that round.
        self.ensure_lead_continuation(&mut work, now)?;
        if work.can_wake_lead()
            && work.lead_effect_available()
            && work.pending_lead.is_none()
            && work.lead_rollover.is_none()
            && work.lead_replay.is_none()
            && work.lead.as_ref().is_some_and(|l| l.kind == "chatgpt")
        {
            let threshold_due =
                work.budget.lead_rollover_turns > 0 && self.should_check_rollover(&work);
            if let Some(reason) = rollover.automatic_reason(&work, threshold_due) {
                relay_log(
                    "lead_rollover_auto_triggered",
                    json!({"work_id":work.work_id,"reason":reason}),
                );
                let intent = crate::ledger::LeadRollover::new("chatgpt", &reason);
                if let Err(error) = rollover.start(&mut work, intent, None) {
                    relay_log(
                        "lead_rollover_deferred",
                        json!({"work_id":work.work_id,"reason":truncate_chars(&error,160)}),
                    );
                }
            }
        }

        // 2. Evaluate armed Wait-Set.
        if work.can_wake_lead()
            && work.pending_lead.is_none()
            && work.lead_rollover.is_none()
            && work.lead_replay.is_none()
        {
            // Only one delivery may own the next Inbox prefix. Otherwise a
            // newly armed Wait-Set can advance past an earlier deferred wake.
            if let Some(ws) = work.wait_set.clone().filter(|w| {
                w.armed
                    && (w.wake_target != "lead" || work.lead_effect_available())
                    && w.then_verify_shell.is_none()
                    && !work.pending_deliveries.iter().any(|d| d.kind == "wakeup")
            }) {
                let user_event = ws.on_user_event
                    && self
                        .ledger
                        .has_user_event_after(&work.work_id, work.consumed_seq)
                        .map_err(|e| e.to_string())?;
                let reason = evaluate_wait_set(&work, &ws, user_event, now);
                if let Some(trigger_reason) = reason {
                    if pause_if_budget_exhausted(&self.ledger, &mut work, now, true)? {
                        summary.budget_trips += 1;
                    } else if now
                        >= work
                            .budget
                            .last_wakeup_unix
                            .saturating_add(work.budget.min_cooldown_secs)
                    {
                        let payload = prepare_wakeup_payload(&self.ledger, &work, &trigger_reason);
                        match payload {
                            Err(reason) => {
                                pause_for_inbox_problem(&self.ledger, &mut work, &reason)?
                            }
                            Ok((wakeup_text, target_seq)) => {
                                let target_kind = ws.wake_target.clone();
                                let wait_id = ws.wait_id.clone();

                                if let Some(w) = work.wait_set.as_mut() {
                                    w.armed = false;
                                }
                                work.budget.wakeups_used += 1;
                                work.budget.last_wakeup_unix = now;
                                work.state = "running".to_owned();
                                work.updated_at_unix = now;

                                let wakeup_title = format!("[Work] {} — 라운드 깨우기", work.title);
                                let advance_seq_to = (!(ws.wake_target == "front"
                                    && work.delivery_mode == "notify_only"))
                                    .then_some(target_seq);
                                enqueue_delivery_if_absent(
                                    &mut work,
                                    PendingDelivery {
                                        delivery_id: format!("wakeup:{wait_id}:{target_seq}"),
                                        target: target_kind,
                                        kind: "wakeup".to_owned(),
                                        title: wakeup_title,
                                        payload_text: wakeup_text,
                                        advance_seq_to,
                                        notification_only_reason: None,
                                        dispatch: None,
                                        receipts_tracked: true,
                                        notified: false,
                                        attempts: 0,
                                        next_attempt_unix: now,
                                        last_error: None,
                                        created_at_unix: now,
                                    },
                                );
                                summary.wait_sets_fired += 1;
                                dirty = true;
                            }
                        }
                    }
                }
            }
        }

        if dirty {
            work.updated_at_unix = now_unix();
            self.ledger.save_work(&work).map_err(|e| e.to_string())?;
        }
        // Persist each dispatch before contacting its owner, and settle it
        // before starting another delivery.
        let mut index = 0;
        while index < work.pending_deliveries.len() {
            let mut delivery = work.pending_deliveries[index].clone();
            if delivery.notification_only_reason.is_none()
                && delivery.target == "lead"
                && work.retained_lead_effect().is_err()
            {
                index += 1;
                continue;
            }
            if delivery.notification_only_reason.is_none()
                && delivery.target == "lead"
                && !work.can_wake_lead()
                && !work.owns_delivery(&delivery)
                && delivery.dispatch.is_none()
            {
                index += 1;
                continue;
            }
            if delivery.next_attempt_unix > now
                && !(delivery.notification_only_reason.is_none()
                    && work.owns_delivery(&delivery)
                    && work
                        .lead_round
                        .as_ref()
                        .is_some_and(|r| !r.projected && !r.unresolved() || r.accepted))
            {
                index += 1;
                continue;
            }
            let outcome = self.attempt_delivery(&mut work, index, &mut delivery)?;
            if delivery.notified && !work.pending_deliveries[index].notified {
                // A successful out-of-band notification is separate from
                // its Inbox projection. Persist it before appending, so a
                // corrupt Inbox or interrupted append cannot resend it on
                // every relay tick.
                work.pending_deliveries[index] = delivery.clone();
                self.ledger.save_work(&work).map_err(|e| e.to_string())?;
            }
            match outcome {
                DeliveryOutcome::Delivered => {
                    if work.state != "cancelling" && work.state != "cancelled" {
                        if let Some(seq) = delivery.advance_seq_to {
                            work.consumed_seq = work.consumed_seq.max(seq);
                        }
                    }
                    let kind = if delivery.target == "front" {
                        "delivery.front_sent"
                    } else {
                        "wakeup.lead_sent"
                    };
                    let mut data = json!({"delivery_id":delivery.delivery_id,"target":delivery.target,"kind":delivery.kind});
                    if delivery.target == "lead" {
                        let round = work
                            .lead_round
                            .as_ref()
                            .filter(|r| r.accepted && work.owns_delivery(&delivery))
                            .ok_or("lead_delivery_owner_unconfirmed")?;
                        data["lane_id"] = json!(round.lane_id);
                        data["turn_id"] = json!(round.turn_id);
                        data["generation"] = json!(round.generation);
                    }
                    let (event, _) = self
                        .ledger
                        .append_event_if_absent(
                            &mut work,
                            &format!("delivered:{}", delivery.delivery_id),
                            kind,
                            "runtime",
                            &format!("{} delivered ({})", delivery.kind, delivery.target),
                            data.clone(),
                        )
                        .map_err(|e| e.to_string())?;
                    if event.kind != kind || event.data != data {
                        return Err("delivery_receipt_projection_conflict".to_owned());
                    }
                    relay_log(
                        "delivery_sent",
                        json!({
                            "work_id": work.work_id,
                            "delivery_id": delivery.delivery_id,
                            "target": delivery.target,
                            "kind": delivery.kind
                        }),
                    );
                    if delivery.target == "lead" {
                        self.invalidate_rollover_check(&work.work_id);
                    }
                    work.pending_deliveries.remove(index);
                    summary.deliveries_sent += 1;
                }
                DeliveryOutcome::NotificationOnly(reason) => {
                    let data = json!({"delivery_id":delivery.delivery_id,"target":delivery.target,"kind":delivery.kind,"reason":reason});
                    let (event, _) = self
                        .ledger
                        .append_event_if_absent(
                            &mut work,
                            &format!("delivered:{}", delivery.delivery_id),
                            "delivery.notification_only",
                            "runtime",
                            &format!(
                                "{} notified without chat injection: {reason}",
                                delivery.kind
                            ),
                            data.clone(),
                        )
                        .map_err(|error| error.to_string())?;
                    if event.kind != "delivery.notification_only"
                        || event.actor != "runtime"
                        || event.data != data
                    {
                        return Err("delivery_receipt_projection_conflict".into());
                    }
                    // The lead pause already committed with the original
                    // disposition. A retry is not a new pause decision.
                    work.pending_deliveries.remove(index);
                    summary.deliveries_sent += 1;
                }
                DeliveryOutcome::Defer {
                    reason,
                    min_backoff_secs,
                } => {
                    delivery.attempts = delivery.attempts.saturating_add(1);
                    let shift = delivery.attempts.saturating_sub(1).min(4);
                    let completed = now_unix();
                    // An exact rejected round has already chosen its
                    // absolute deadline. Other readiness/unknown transport
                    // deferrals keep the existing exponential outbox pace.
                    let retry_at = work
                        .lead_round
                        .as_ref()
                        .filter(|r| {
                            work.owns_delivery(&delivery)
                                && r.error.as_deref() == Some(reason.as_str())
                        })
                        .and_then(|r| match r.rejection() {
                            Some(crate::ledger::LeadRejection::RetryAt(at)) => Some(at),
                            _ => None,
                        });
                    delivery.next_attempt_unix = match retry_at {
                        Some(at) => at.max(completed.saturating_add(min_backoff_secs)),
                        None => {
                            completed.saturating_add((5u64 << shift).min(60).max(min_backoff_secs))
                        }
                    };
                    let backoff = delivery.next_attempt_unix.saturating_sub(completed);
                    delivery.last_error = Some(truncate_chars(&reason, 240));
                    relay_log(
                        "delivery_deferred",
                        json!({
                            "work_id": work.work_id,
                            "delivery_id": delivery.delivery_id,
                            "target": delivery.target,
                            "attempts": delivery.attempts,
                            "backoff_secs": backoff,
                            "reason": truncate_chars(&reason, 120)
                        }),
                    );
                    work.pending_deliveries[index] = delivery;
                    index += 1;
                    summary.deliveries_deferred += 1;
                }
                DeliveryOutcome::Escalate(reason) => {
                    let escalation_title = format!("[Work] {} — 전달 확인 필요", work.title);
                    let escalation_body = format!(
                        "delivery_id={} target={} 사유: {}",
                        delivery.delivery_id, delivery.target, reason
                    );
                    let _ = self.owners.send_notification(
                        &work.work_id,
                        &escalation_title,
                        &escalation_body,
                    );
                    let _ = self.ledger.append_event_if_absent(
                        &mut work,
                        &format!("escalated:{}", delivery.delivery_id),
                        "delivery.escalated",
                        "runtime",
                        &escalation_body,
                        json!({
                            "delivery_id": delivery.delivery_id,
                            "target": delivery.target,
                            "reason": reason,
                            "original_dispatch": delivery.dispatch
                        }),
                    );
                    relay_log(
                        "delivery_escalated",
                        json!({
                            "work_id": work.work_id,
                            "delivery_id": delivery.delivery_id,
                            "target": delivery.target,
                            "reason": truncate_chars(&reason, 120)
                        }),
                    );
                    if work.can_start() {
                        work.state = "waiting_user".to_owned();
                    }
                    if delivery.target == "lead"
                        && (delivery.dispatch.is_some() || work.owns_delivery(&delivery))
                    {
                        delivery.next_attempt_unix = now.saturating_add(60);
                        work.pending_deliveries[index] = delivery;
                        index += 1;
                    } else {
                        work.pending_deliveries.remove(index);
                    }
                    summary.deliveries_deferred += 1;
                }
            }
            work.updated_at_unix = now_unix();
            self.ledger.save_work(&work).map_err(|e| e.to_string())?;
        }
        self.project_lead_round(&mut work, now_unix())?;
        self.ensure_lead_continuation(&mut work, now_unix())?;
        Ok(summary)
    }

    fn progress_cancellation(
        &self,
        work: &mut WorkRecord,
        freshly_active: bool,
        recovered_observations: &mut HashMap<usize, Value>,
    ) -> Result<(), String> {
        for index in 0..work.participants.len() {
            let participant = work.participants[index].clone();
            if participant.is_terminal() {
                continue;
            }
            let stopped = if participant.state == "starting"
                && participant.call_id.is_some()
                && participant.step_id.is_none()
            {
                true
            } else if participant.backend == "shell" {
                crate::shell_job::ShellJob::new(&self.ledger, &work.work_id, &participant.ref_id)
                    .and_then(|job| job.confirmed_exit())
                    .unwrap_or(false)
            } else {
                self.stop_model_launch(work, index, recovered_observations.remove(&index))?
            };
            if stopped {
                settle_participant(
                    &self.ledger,
                    work,
                    index,
                    "cancelled",
                    "Participant cancellation settled",
                    None,
                )?;
            }
        }
        let lead_settled = if work.retained_lead_effect().is_err() {
            false
        } else if let Some(round) = work.lead_round.as_ref() {
            if round.unresolved()
                && round.backend == "codex"
                && round.accepted
                && round.error.as_deref() == Some(crate::owners::CODEX_OUTPUT_UNAVAILABLE)
            {
                // The original turn is known completed; cancellation does
                // not require its public text or authorize another interrupt.
                true
            } else if round.unresolved() {
                // Reconciliation above resolves the exact lane/turn. Do
                // not stop a guessed latest turn or the original launch.
                if freshly_active && round.accepted && !round.ref_id.is_empty() {
                    match round.backend.as_str() {
                        "chatgpt" => {
                            if self.owners.chatgpt_scope_current(work.chatgpt_scope()) {
                                let _ =
                                    self.owners.chatgpt_stop_lane(&round.lane_id, &round.ref_id);
                            }
                        }
                        "codex" => {
                            if let Some(turn) = round.turn_id.as_deref() {
                                let _ = self.owners.codex_interrupt_turn(
                                    round.codex_binding.as_ref(),
                                    &round.ref_id,
                                    turn,
                                );
                            }
                        }
                        _ => (),
                    }
                }
                false
            } else {
                true
            }
        } else {
            // A legacy attached session owns no launch. Historical wakeups
            // discarded their identity; they cannot be declared stopped.
            work.pending_lead.is_none()
                && work.lead_rollover.as_ref().is_none_or(|r| !r.dispatched)
                && work
                    .lead_replay
                    .as_ref()
                    .is_none_or(|r| r.dispatched_until.is_none())
                && !work
                    .pending_deliveries
                    .iter()
                    .any(|d| d.target == "lead" && d.dispatch.is_some())
                && work
                    .lead
                    .as_ref()
                    .is_none_or(|lead| lead.dispatch_id.is_none())
        };
        if !lead_settled && work.lead_round.is_none() && work.retained_lead_effect().is_ok() {
            self.notice_lead_reconciliation(
                work,
                None,
                "legacy_current_turn_identity_unconfirmed",
            )?;
        }
        if lead_settled && work.participants.iter().all(Participant::is_terminal) {
            work.pending_lead = None;
            work.lead_rollover = None;
            work.lead_replay = None;
            work.pending_deliveries
                .retain(|d| d.target != "lead" || d.notification_only_reason.is_some());
            work.state = "cancelled".to_owned();
            self.ledger
                .append_event_if_absent(
                    work,
                    "work:cancelled",
                    "work.cancelled",
                    "runtime",
                    "Work cancellation settled",
                    json!({}),
                )
                .map_err(|e| e.to_string())?;
        }
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }

    fn stop_model_launch(
        &self,
        work: &mut WorkRecord,
        index: usize,
        observed: Option<Value>,
    ) -> Result<bool, String> {
        let p = work.participants[index].clone();
        // An attached session has no Work-owned launch to stop.
        let Some(dispatch) = p.dispatch_id.as_deref() else {
            return Ok(true);
        };
        Ok(match p.backend.as_str() {
            "codex" => {
                // Historical exact completion establishes cessation even if
                // today's account or daemon is unavailable. No interrupt or
                // result/verdict is authorized by this fact.
                if p.known_codex_completion().map_err(|e| e.to_string())? {
                    return Ok(true);
                }
                let Some(identity) = p.managed_codex_identity() else {
                    return Ok(false);
                };
                let Some(turn) = p.turn_id.as_deref() else {
                    return Ok(false);
                };
                let obs = match self.owners.codex_observe_turn(
                    p.codex_binding.as_ref(),
                    &p.ref_id,
                    Some(turn),
                ) {
                    Ok(obs) => obs,
                    Err(error) => {
                        if crate::owners::codex_reconciliation_required(&error) {
                            self.require_dispatch_reconciliation(work, index, now_unix(), &error)?;
                        }
                        return Ok(false);
                    }
                };
                match obs.turn_status.as_deref() {
                    Some("completed") => {
                        self.ledger
                            .record_codex_completion(work, index, identity)
                            .map_err(|e| e.to_string())?;
                        true
                    }
                    Some("failed" | "interrupted") => true,
                    Some("inProgress") => {
                        if let Err(error) = self.owners.codex_interrupt_turn(
                            p.codex_binding.as_ref(),
                            &p.ref_id,
                            turn,
                        ) {
                            if crate::owners::codex_reconciliation_required(&error) {
                                self.require_dispatch_reconciliation(
                                    work,
                                    index,
                                    now_unix(),
                                    &error,
                                )?;
                            }
                        }
                        false
                    }
                    _ => false,
                }
            }
            "chatgpt" => {
                let expected = (!p.ref_id.is_empty()).then_some(p.ref_id.as_str());
                let Ok(receipt) = self.observe_exact_lane(
                    work,
                    ObserveTarget::Participant(index),
                    dispatch,
                    expected,
                    false,
                    observed,
                ) else {
                    return Ok(false);
                };
                if crate::owners::durable_pre_dispatch_rejection(
                    &receipt,
                    dispatch,
                    expected,
                    work.chatgpt_scope(),
                ) {
                    return Ok(true);
                }
                if expected.is_none()
                    || receipt["lane_id"] != dispatch
                    || receipt["chat_id"] != p.ref_id
                {
                    return Ok(false);
                }
                if receipt["generating"] == true {
                    if crate::owners::participant_scope_matches(&receipt, &p, work.chatgpt_scope())
                        && self.owners.chatgpt_scope_current(work.chatgpt_scope())
                    {
                        let _ = self.owners.chatgpt_stop_lane(dispatch, &p.ref_id);
                    }
                    false
                } else {
                    // Historical terminal proof does not need a current
                    // account read merely to release a cancellation wait.
                    crate::owners::native_terminal_disposition(&receipt)
                        && crate::owners::participant_scope_matches(
                            &receipt,
                            &p,
                            work.chatgpt_scope(),
                        )
                }
            }
            _ => false,
        })
    }

    fn continue_with_shell(
        &self,
        work: &mut WorkRecord,
        wait: &WaitSet,
        now: u64,
    ) -> Result<(), String> {
        let Some(check) = &wait.then_verify_shell else {
            return Ok(());
        };
        let index = if let Some(id) = &wait.continuation_id {
            work.participants
                .iter()
                .position(|p| &p.participant_id == id)
                .ok_or("missing shell continuation participant")?
        } else {
            if pause_if_budget_exhausted(&self.ledger, work, now, false)? {
                return Ok(());
            }
            if wait.deadline_unix.is_some_and(|deadline| now >= deadline) {
                return self.finish_shell_continuation(
                    work,
                    wait,
                    "waiting_user",
                    "The shell check did not start before its deadline.",
                );
            }
            if work.participants.iter().any(|p| !p.is_terminal()) {
                return Ok(());
            }
            if wait.all_of.iter().any(|id| {
                !work
                    .participants
                    .iter()
                    .any(|p| &p.participant_id == id && p.state == "completed")
            }) || !work.required_steps_completed()
                || !self.ledger.verification_passed(work, true)
            {
                return self.finish_shell_continuation(
                    work,
                    wait,
                    "failed",
                    "A prerequisite did not pass. The shell check was not started.",
                );
            }
            let index = work.next_role_index("verifier");
            let id = format!("V{index}");
            let participant = Participant {
                original_codex_completion: None,
                next_remote_observe_unix: 0,
                session_origin: None,
                registration_title: None,
                extra: Default::default(),
                participant_id: id.clone(),
                index,
                role: "verifier".to_owned(),
                backend: "shell".to_owned(),
                ref_id: id.clone(),
                turn_id: None,
                profile: None,
                codex_binding: None,
                model: None,
                model_provider: None,
                reasoning_effort: None,
                selection: None,
                slug: wait.wait_id.clone(),
                task_summary: "Scheduled shell check".to_owned(),
                owner_scope: None,
                write_workspace: None,
                step_id: None,
                worktree: None,
                changed_paths: vec![],
                write_paths: vec![],
                call_id: None,
                dispatch_id: None,
                state: "starting".to_owned(),
                result_summary: None,
                verification: Some(Verification {
                    scope: None,
                    subject: work.verification_subject(),
                    challenge: generate_id("verify"),
                    verdict: None,
                    settled_subject: None,
                    evidence: Vec::new(),
                    blocking_issues: vec![],
                }),
                created_at_unix: now,
                updated_at_unix: now,
            };
            work.wait_set.as_mut().unwrap().continuation_id = Some(id);
            work.participants.push(participant);
            work.state = "running".to_owned();
            self.ledger.save_work(work).map_err(|e| e.to_string())?;
            work.participants.len() - 1
        };
        let participant = &work.participants[index];
        if participant.is_terminal() {
            if !work.required_steps_completed() {
                return self.finish_shell_continuation(
                    work,
                    wait,
                    "failed",
                    "A required fixed step did not pass. The shell check cannot complete the Work.",
                );
            }
            let result = participant
                .result_summary
                .as_deref()
                .unwrap_or("No verification receipt")
                .to_owned();
            let passed = self.ledger.verification_passed(work, false);
            return self.finish_shell_continuation(
                work,
                wait,
                if passed { "completed" } else { "failed" },
                &result,
            );
        }
        if participant.state == "starting" {
            let job =
                crate::shell_job::ShellJob::new(&self.ledger, &work.work_id, &participant.ref_id)
                    .map_err(|e| e.to_string())?;
            if job.has_owner().map_err(|e| e.to_string())? {
                work.participants[index].state = "running".to_owned();
                self.ledger.save_work(work).map_err(|e| e.to_string())?;
            } else if !work.required_steps_completed() {
                let detail = "A required fixed step did not pass. The shell check was not started.";
                settle_participant(&self.ledger, work, index, "failed", detail, None)?;
                return self.finish_shell_continuation(work, wait, "failed", detail);
            } else if pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)? {
                return Ok(());
            } else if let Err(error) = job.spawn(
                self.ledger.root(),
                &work.work_id,
                &check.command,
                check.cwd.as_deref(),
            ) {
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    let detail = format!("The shell check could not start: {error}");
                    settle_participant(&self.ledger, work, index, "failed", &detail, None)?;
                    return self.finish_shell_continuation(work, wait, "failed", &detail);
                }
            }
        }
        Ok(())
    }

    fn finish_shell_continuation(
        &self,
        work: &mut WorkRecord,
        wait: &WaitSet,
        state: &str,
        detail: &str,
    ) -> Result<(), String> {
        let delivery_id = format!("continuation:{}", wait.wait_id);
        let now = now_unix();
        let detail = truncate_chars(detail, 1500);
        self.ledger
            .append_event_if_absent(
                work,
                &delivery_id,
                "continuation.finished",
                "runtime",
                &detail,
                json!({"state":state,"verifier":wait.continuation_id}),
            )
            .map_err(|e| e.to_string())?;
        work.state = state.to_owned();
        work.wait_set.as_mut().unwrap().armed = false;
        enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id,
                target: "front".to_owned(),
                kind: state.to_owned(),
                title: format!("{} — {state}", work.title),
                payload_text: format!("Work {} {state}\n{detail}", work.work_id),
                advance_seq_to: None,
                notification_only_reason: None,
                dispatch: None,
                receipts_tracked: true,
                notified: false,
                attempts: 0,
                next_attempt_unix: now,
                last_error: None,
                created_at_unix: now,
            },
        );
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelVerdict {
    challenge: String,
    verdict: Verdict,
    #[serde(alias = "evidence_refs")]
    evidence: Vec<String>,
    #[serde(default)]
    blocking_issues: Vec<String>,
}

pub(crate) fn settle_participant(
    ledger: &Ledger,
    work: &mut WorkRecord,
    index: usize,
    state: &str,
    text: &str,
    changed_paths: Option<Vec<String>>,
) -> Result<(), String> {
    let mut settled = work.participants[index].clone();
    if settled.is_terminal() {
        return Err("participant_already_terminal".to_owned());
    }
    settled.state = state.to_owned();
    settled.result_summary = Some(truncate_chars(text, 1500));
    if let Some(paths) = changed_paths {
        settled.changed_paths = paths;
    }
    if let Some(v) = settled
        .verification
        .as_mut()
        .filter(|_| state != "cancelled")
    {
        let subject = ledger.review_subject(work, v);
        let (verdict, evidence, issues) =
            verifier_result(&work.participants[index], &subject, state, text);
        v.verdict = Some(verdict);
        v.settled_subject = Some(subject);
        v.evidence = evidence;
        v.blocking_issues = issues;
    }
    ledger
        .commit_participant_settlement(work, index, &settled)
        .map_err(|e| e.to_string())
}

fn verifier_result(
    p: &Participant,
    subject: &str,
    state: &str,
    text: &str,
) -> (Verdict, Vec<String>, Vec<String>) {
    let unverified = (Verdict::Inconclusive, Vec::new(), Vec::new());
    if !WorkRecord::verification_subject_available(subject) {
        return unverified;
    }
    let Some(verification) = p.verification.as_ref().filter(|v| v.subject == subject) else {
        return unverified;
    };
    if p.backend == "shell" {
        let verdict = if state == "completed" && text.starts_with("exit_code=0\n") {
            Verdict::Pass
        } else if text.starts_with("exit_code=") {
            Verdict::Fail
        } else {
            return unverified;
        };
        return (
            verdict,
            vec![format!("shell/{}.exit.json", p.ref_id)],
            vec![],
        );
    }
    if state != "completed" {
        return unverified;
    }
    let text = text.trim();
    // ChatGPT can store a literal JSON response in one presentation escape
    // envelope. Decode only that exact outer envelope, not arbitrary markup
    // or JSON embedded in prose. The same strict verdict checks still apply.
    let text = if p.backend == "chatgpt" {
        text.strip_prefix("<escape>")
            .and_then(|inner| inner.strip_suffix("</escape>"))
            .unwrap_or(text)
    } else {
        text
    };
    let Ok(result) = serde_json::from_str::<ModelVerdict>(text) else {
        return unverified;
    };
    if result.challenge != verification.challenge
        || result.evidence.is_empty()
        || result.evidence.len() > 20
        || result
            .evidence
            .iter()
            .any(|r| r.trim().is_empty() || r.len() > 400)
    {
        return unverified;
    }
    if result.verdict == Verdict::Pass && !result.blocking_issues.is_empty() {
        return unverified;
    }
    if result.blocking_issues.len() > 20
        || result
            .blocking_issues
            .iter()
            .any(|issue| issue.is_empty() || issue.len() > 400)
    {
        return unverified;
    }
    (result.verdict, result.evidence, result.blocking_issues)
}

fn evaluate_wait_set(
    work: &WorkRecord,
    ws: &crate::ledger::WaitSet,
    user_event: bool,
    now: u64,
) -> Option<String> {
    if user_event {
        return Some("user_event".to_owned());
    }
    // This fact was recorded after projection; it survives bootstrap/replay
    // replacing the current round. The caller fences current owner effects.
    if ws.settled_round.is_some() {
        return Some("settled_lead_round".to_owned());
    }
    if !ws.all_of.is_empty() {
        let all_done = ws.all_of.iter().all(|pid| {
            work.participants
                .iter()
                .find(|p| p.participant_id == *pid)
                .is_some_and(|p| p.is_terminal())
        });
        if all_done {
            return Some(format!("barrier_all_of({})", ws.all_of.join(",")));
        }
    }
    if !ws.any_of.is_empty() {
        if let Some(hit) = ws.any_of.iter().find(|pid| {
            work.participants
                .iter()
                .find(|p| p.participant_id == **pid)
                .is_some_and(|p| p.is_terminal())
        }) {
            return Some(format!("barrier_any_of({hit})"));
        }
    }
    if let Some(dl) = ws.deadline_unix {
        if now >= dl {
            return Some("deadline_watchdog".to_owned());
        }
    }
    None
}

fn prepare_wakeup_payload(
    ledger: &Ledger,
    work: &WorkRecord,
    reason: &str,
) -> Result<(String, u64), String> {
    let checkpoint = ledger
        .read_checkpoint(&work.work_id)
        .map_err(|_| "checkpoint_unavailable".to_owned())?
        .unwrap_or_default();
    let mut events = ledger
        .read_contiguous_prefix(&work.work_id, work.consumed_seq, work.last_seq, 20)
        .map_err(|_| "inbox_prefix_unconfirmed".to_owned())?;
    loop {
        let text = build_wakeup_prompt(work, reason, &checkpoint, &events);
        if text.len() <= 32 * 1024 - 256 {
            return Ok((
                text,
                events.last().map_or(work.consumed_seq, |event| event.seq),
            ));
        }
        if events.len() <= 1 {
            return Err("inbox_event_exceeds_wakeup_budget".to_owned());
        }
        events.pop();
    }
}

fn build_wakeup_prompt(
    work: &WorkRecord,
    reason: &str,
    checkpoint: &str,
    events: &[InboxEvent],
) -> String {
    let mut out = format!(
        "[ORCH_WAKEUP] work_id={} tier={} title=\"{}\" trigger={}\n",
        work.work_id, work.tier, work.title, reason
    );
    out.push_str(&format!(
        "Goal: {}\nBudget: wakeups {}/{}\n",
        truncate_chars(&work.goal, 400),
        work.budget.wakeups_used + 1,
        work.budget.max_wakeups
    ));
    if !checkpoint.trim().is_empty() {
        out.push_str("\n### Checkpoint\n");
        out.push_str(&truncate_chars(checkpoint.trim(), 2000));
        out.push('\n');
    }
    if !work.participants.is_empty() {
        out.push_str("\n### Participants\n");
        let start = work.participants.len().saturating_sub(12);
        if start > 0 {
            out.push_str("Earlier participants are available from orch_works(read).\n");
        }
        for p in &work.participants[start..] {
            out.push_str(&format!(
                "- {} [{} / {} / ref={}] state={}: {}\n",
                p.participant_id,
                p.role,
                p.backend,
                p.ref_id,
                p.state,
                p.result_summary
                    .as_deref()
                    .map(|s| truncate_chars(s, 300))
                    .unwrap_or_else(|| p.task_summary.clone())
            ));
        }
    }
    if !events.is_empty() {
        out.push_str("\n### Unconsumed Inbox Events\n");
        for ev in events {
            out.push_str(&format!(
                "- #{} [{}] ({}): {}\n",
                ev.seq,
                ev.kind,
                ev.actor,
                truncate_chars(&ev.summary, 300)
            ));
        }
    }
    if let Some(last) = events.last() {
        out.push_str(&format!(
            "\nUse orch_works(inbox) with after_seq={} to read later events.\n",
            last.seq
        ));
    }
    out.push_str(
        "\nReview the results above. Continue the next round via `@TermuxCodex`/`@TermuxChatGPT`/`@TermuxShell` + `@TermuxOrch` (`orch_dispatch`), or report to the user via `orch_report` (never target your own currently generating chat via `@TermuxChatGPT` and avoid retired `@TermuxBridge`).",
    );
    out
}
