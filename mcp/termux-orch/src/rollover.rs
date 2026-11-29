use crate::ledger::{
    format_lead_title, generate_id, now_unix, truncate_chars, LeadHistoryEntry, LeadReplay,
    LeadRollover, LeadRound, LeadRoundPurpose, Ledger, PendingDelivery, RoundDisposition,
    WorkRecord,
};
use crate::owners::{rejected_before_send, OwnerClient};
use serde_json::json;

const PAYLOAD_BUDGET: usize = 32 * 1024;
const SIZE_REJECTION: &str = "context limit (input_too_large)";

pub(crate) fn bounded_payload(text: &str) -> String {
    if text.len() <= PAYLOAD_BUDGET {
        return text.to_owned();
    }
    let suffix = "\n[Additional details retained in the Work checkpoint and Typed Inbox.]";
    let end = text.floor_char_boundary(PAYLOAD_BUDGET - suffix.len());
    format!("{}{suffix}", &text[..end])
}

pub struct Rollover<'a> {
    ledger: &'a Ledger,
    owners: &'a OwnerClient,
}

impl<'a> Rollover<'a> {
    pub fn new(ledger: &'a Ledger, owners: &'a OwnerClient) -> Self {
        Self { ledger, owners }
    }

    fn verify_account(&self, work: &WorkRecord) -> Result<(), String> {
        let pinned = work
            .account_id
            .as_deref()
            .ok_or("pinned_account_required")?;
        if self.owners.chatgpt_account_id()? != pinned {
            return Err("pinned_account_mismatch".to_owned());
        }
        Ok(())
    }

    /// Called under the existing per-Work ledger lock.
    pub fn start(
        &self,
        work: &mut WorkRecord,
        reason: &str,
        checkpoint: Option<&str>,
    ) -> Result<bool, String> {
        if !work.can_wake_lead() {
            return Err("work_already_terminal".to_owned());
        }
        if work.lead_replay.is_some() || work.pending_lead.is_some() {
            return Err("lead_replay_in_progress".to_owned());
        }
        if work.lead_rollover.is_some() {
            return self.advance(work);
        }
        let lead = work
            .lead
            .as_ref()
            .filter(|l| l.kind == "chatgpt")
            .ok_or("chatgpt_lead_required")?;
        let project = work.project_id.as_deref();
        self.verify_account(work)?;
        let chat = self.owners.chatgpt_read_chat(&lead.ref_id, 1)?;
        if chat["state"] != "ok" || chat["gizmo_id"].as_str() != project {
            return Err("pinned_project_mismatch".to_owned());
        }

        let checkpoint = match checkpoint {
            Some(text) => text.to_owned(),
            None => self
                .ledger
                .read_checkpoint(&work.work_id)
                .map_err(|e| e.to_string())?
                .unwrap_or_default(),
        };
        let snapshot = format!(
            "Lead L{} handoff — {}\n\n{checkpoint}",
            lead.generation,
            truncate_chars(reason, 240)
        );
        self.ledger
            .write_checkpoint(&work.work_id, &snapshot)
            .map_err(|e| e.to_string())?;
        work.lead_rollover = Some(LeadRollover {
            lane_id: generate_id("rollover"),
            reason: truncate_chars(reason, 240),
            dispatched: false,
            chat_id: None,
            next_probe_at_unix: 0,
            size_rejection: reason == SIZE_REJECTION,
        });
        self.save(work)?;
        if !work.lead_effect_available() {
            return Ok(false);
        }
        self.advance(work)
    }

    pub fn automatic_reason(&self, work: &WorkRecord, check_threshold: bool) -> Option<String> {
        let lead = work.lead.as_ref().filter(|l| l.kind == "chatgpt")?;
        if work.account_id.is_none()
            || work.state == "waiting_user"
            || work.budget.wakeups_used >= work.budget.max_wakeups
            || now_unix().saturating_sub(work.created_at_unix) > work.budget.max_wall_secs
            || self.owners.chatgpt_cooldown_remaining_secs() > 0
        {
            return None;
        }
        let local = self.owners.chatgpt_observe_chat(&lead.ref_id, true).ok()?;
        let error = local.error.as_deref().unwrap_or_default();
        if error == "input_too_large" {
            return Some(SIZE_REJECTION.to_owned());
        }
        if is_context_limit_error(error) {
            return Some(format!("context limit ({error})"));
        }
        if !check_threshold || work.budget.lead_rollover_turns == 0 || local.generating {
            return None;
        }
        let chat = self.owners.chatgpt_read_chat(&lead.ref_id, 1).ok()?;
        if chat["state"] != "ok" || chat["gizmo_id"].as_str() != work.project_id.as_deref() {
            return None;
        }
        let count = chat["user_turn_count"]
            .as_u64()?
            .saturating_sub(u64::from(lead.rollover_internal_turns));
        let threshold = u64::from(work.budget.lead_rollover_turns);
        if threshold > 0
            && count >= threshold
            && self
                .owners
                .chatgpt_observe(&lead.ref_id)
                .is_ok_and(|obs| obs.state == "settled" && !obs.generating)
        {
            return Some(format!("turn threshold ({count}/{threshold})"));
        }
        None
    }

    /// Reconcile the initial chat creation before swapping generations.
    pub fn advance(&self, work: &mut WorkRecord) -> Result<bool, String> {
        let mut rollover = work.lead_rollover.clone().ok_or("lead_rollover_missing")?;
        let lead = work.lead.clone().ok_or("chatgpt_lead_required")?;
        let generation = lead
            .generation
            .checked_add(1)
            .ok_or("lead_generation_exhausted")?;
        if now_unix() < rollover.next_probe_at_unix {
            return Ok(false);
        }
        let marker = format!("[ORCH_ROLLOVER {}]", rollover.lane_id);
        if !rollover.dispatched {
            if !work.can_wake_lead() || !work.lead_effect_available() {
                return Ok(false);
            }
            if crate::relay::pause_if_budget_exhausted(self.ledger, work, false)? {
                return Ok(false);
            }
            self.verify_account(work)?;
            let checkpoint = self
                .ledger
                .read_checkpoint(&work.work_id)
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let prompt = format!(
                "{marker}\nResume as Lead L{generation} for work_id={}.\nAcknowledge this handoff and wait for the Typed Inbox replay before taking action. Include expected_lead_generation={generation} in all Work mutations.\nGoal: {}\n\n{}",
                work.work_id,
                work.goal,
                format_args!("Criteria: {:?}\n{checkpoint}", work.completion_criteria),
            );
            let prompt = bounded_payload(&prompt);
            if crate::relay::pause_if_budget_exhausted(self.ledger, work, false)? {
                return Ok(false);
            }
            let mut next = lead.clone();
            next.generation = generation;
            next.ref_id.clear();
            next.kind = "chatgpt".to_owned();
            next.profile = None;
            work.begin_lead_round(LeadRound::new(
                rollover.lane_id.clone(),
                &next,
                LeadRoundPurpose::Bootstrap,
            ))?;
            rollover.dispatched = true;
            work.lead_rollover = Some(rollover.clone());
            self.save(work)?;
            let receipt = self.owners.chatgpt_send_pinned(
                work,
                work.lead.as_ref(),
                None,
                &rollover.lane_id,
                &prompt,
            )?;
            if rollover.size_rejection
                && rejected_before_send(&receipt, &rollover.lane_id)
                && receipt["error"] == "input_too_large"
            {
                work.lead_round
                    .as_mut()
                    .expect("round recorded")
                    .rejected("input_too_large");
                return self.finish_size_rejection(work, &rollover.lane_id);
            }
            if rejected_before_send(&receipt, &rollover.lane_id) {
                let round = work.lead_round.as_mut().expect("round recorded");
                round.rejected_receipt(&receipt, "lead_rollover_rejected");
                if let Some(at) = round.retry_not_before_unix {
                    // Keep the logical handoff. A new lane is allowed only
                    // because the original effect was positively rejected.
                    rollover.lane_id = generate_id("rollover");
                    rollover.dispatched = false;
                    rollover.chat_id = None;
                    rollover.next_probe_at_unix = at;
                    work.lead_rollover = Some(rollover);
                    self.save(work)?;
                    return Ok(false);
                }
                if rollover.size_rejection {
                    work.state = "waiting_user".to_owned();
                }
                work.lead_rollover = None;
                self.save(work)?;
                return Err(receipt["error"]
                    .as_str()
                    .unwrap_or("lead_rollover_rejected")
                    .to_owned());
            }
            if receipt["lane_id"] == rollover.lane_id
                && matches!(receipt["state"].as_str(), Some("in_progress" | "settled"))
            {
                if let Some(chat) = receipt["chat_id"].as_str().filter(|s| !s.is_empty()) {
                    rollover.chat_id = Some(chat.to_owned());
                    let round = work.lead_round.as_mut().expect("round recorded");
                    round.ref_id = chat.to_owned();
                    round.accepted = true;
                    work.lead_rollover = Some(rollover.clone());
                    self.save(work)?;
                }
            }
            return Ok(false);
        }
        let round = work
            .lead_round
            .as_ref()
            .filter(|r| {
                r.lane_id == rollover.lane_id && matches!(r.purpose, LeadRoundPurpose::Bootstrap)
            })
            .ok_or("lead_rollover_round_unconfirmed")?;
        if round.unresolved() {
            return Ok(false);
        }
        if !work.can_start()
            || round.disposition != Some(RoundDisposition::Completed)
            || !round.accepted
            || round.ref_id.is_empty()
        {
            work.lead_rollover = None;
            if work.can_start() {
                work.state = "waiting_user".to_owned();
            }
            self.save(work)?;
            return Ok(false);
        }
        if work.state == "waiting_user" {
            return Ok(false);
        }
        let chat_id = round.ref_id.clone();
        if rollover.chat_id.as_deref() != Some(chat_id.as_str()) {
            return Err("lead_rollover_round_mismatch".into());
        }
        self.verify_account(work)?;
        let title = format_lead_title(&work.session_prefixes, generation, &work.title);
        self.owners.chatgpt_rename_chat(&chat_id, &title)?;
        let mut next = work.lead.clone().unwrap();
        if !next
            .history
            .iter()
            .any(|row| row.generation == next.generation)
        {
            next.history.push(LeadHistoryEntry {
                generation: next.generation,
                kind: next.kind.clone(),
                ref_id: next.ref_id.clone(),
                started_at_unix: work.created_at_unix,
            });
        }
        next.generation = generation;
        next.ref_id = chat_id.to_owned();
        next.dispatch_id = Some(rollover.lane_id.clone());
        next.turn_id = None;
        next.rollover_internal_turns = 1;
        next.history.push(LeadHistoryEntry {
            generation,
            kind: "chatgpt".to_owned(),
            ref_id: chat_id.to_owned(),
            started_at_unix: now_unix(),
        });
        self.ledger.append_event_if_absent(
            work,
            &format!("rollover:{}", rollover.lane_id),
            "lead.rolled_over",
            &format!("L{generation}"),
            &format!("Lead rolled over to L{generation}: {}", rollover.reason),
            json!({"generation": generation, "previous_ref_id": next.history.iter().rev().nth(1).map(|row| &row.ref_id), "ref_id": chat_id, "reason": rollover.reason}),
        ).map_err(|e| e.to_string())?;
        work.lead = Some(next);
        work.lead_rollover = None;
        work.lead_replay = Some(LeadReplay {
            through_seq: work.last_seq,
            dispatched_until: None,
        });
        // Queued lead prompts carry the old snapshot. The durable replay owns
        // their events after the swap. Front reports retain their own delivery.
        if work
            .pending_deliveries
            .iter()
            .any(|d| d.target == "lead" && d.dispatch.is_some())
        {
            return Err("lead_delivery_unresolved".into());
        }
        work.pending_deliveries
            .retain(|delivery| delivery.target != "lead");
        for delivery in &mut work.pending_deliveries {
            delivery.advance_seq_to = None;
        }
        self.save(work)?;
        Ok(true)
    }

    pub fn replay(&self, work: &mut WorkRecord) -> Result<(), String> {
        let mut replay = work.lead_replay.clone().ok_or("lead_replay_missing")?;
        let lead = work.lead.clone().ok_or("chatgpt_lead_required")?;
        let chat_id = lead.ref_id.clone();
        self.verify_account(work)?;
        let after = work.consumed_seq;
        let mut events = self
            .ledger
            .read_first_events(&work.work_id, after, 8)
            .map_err(|e| e.to_string())?;
        events.retain(|event| event.seq <= replay.dispatched_until.unwrap_or(replay.through_seq));
        if replay.dispatched_until.is_none() {
            while events.len() > 1
                && serde_json::to_vec(&events)
                    .map_err(|e| e.to_string())?
                    .len()
                    > PAYLOAD_BUDGET - 1024
            {
                events.pop();
            }
        }
        let Some(last_seq) = events.last().map(|event| event.seq) else {
            return Err("lead_replay_events_missing".to_owned());
        };
        if events
            .iter()
            .enumerate()
            .any(|(i, event)| event.seq != after.saturating_add(1).saturating_add(i as u64))
            || replay
                .dispatched_until
                .is_some_and(|through| through != last_seq)
        {
            return Err("lead_replay_prefix_unconfirmed".to_owned());
        }
        if let Some(through) = replay.dispatched_until {
            let round=work.lead_round.as_ref().filter(|r|r.owns_lead(&lead)
                && matches!(r.purpose,LeadRoundPurpose::Replay{through_seq,..} if through_seq==through))
                .ok_or("lead_replay_round_unconfirmed")?;
            if round.unresolved() {
                return Ok(());
            }
            if round.disposition != Some(RoundDisposition::Completed) || !round.accepted {
                if work.can_start() {
                    work.state = "waiting_user".to_owned();
                }
                // No cursor advance for a failed substantive replay. Its
                // terminal receipt remains in lead_round and is projected once.
                work.lead_replay = None;
                self.save(work)?;
                return Ok(());
            }
            work.consumed_seq = through;
            if through >= replay.through_seq || !work.can_start() {
                work.lead_replay = None;
            } else {
                replay.dispatched_until = None;
                work.lead_replay = Some(replay);
            }
            work.lead.as_mut().unwrap().rollover_internal_turns += 1;
            self.save(work)?;
            return Ok(());
        }
        if !work.can_wake_lead() || !work.lead_effect_available() {
            return Ok(());
        }
        if self.owners.chatgpt_observe(&chat_id)?.state != "settled" {
            return Ok(());
        }
        if crate::relay::pause_if_budget_exhausted(self.ledger, work, false)? {
            return Ok(());
        }
        let lane = generate_id("replay");
        let purpose = LeadRoundPurpose::Replay {
            through_seq: last_seq,
            final_batch: last_seq >= replay.through_seq,
        };
        let marker = purpose.marker(&lane);
        let payload = serde_json::to_string(&events).map_err(|e| e.to_string())?;
        let instruction = if last_seq >= replay.through_seq {
            "This is the final replay batch. Resume from the current ledger and checkpoint unless the existing Wait-Set is still armed."
        } else {
            "Acknowledge these events and wait for the remaining replay batches."
        };
        let prompt=format!("{marker}\nwork_id={} expected_lead_generation={}\n{instruction}\nTyped Inbox events:\n{payload}",work.work_id,lead.generation);
        if prompt.len() > PAYLOAD_BUDGET {
            return Err("inbox_event_exceeds_replay_budget".into());
        }
        let round = LeadRound::new(lane.clone(), &lead, purpose);
        work.begin_lead_round(round)?;
        replay.dispatched_until = Some(last_seq);
        work.lead_replay = Some(replay);
        self.save(work)?;
        let receipt = self.owners.chatgpt_send_pinned(
            work,
            work.lead.as_ref(),
            Some(&chat_id),
            &lane,
            &prompt,
        )?;
        let round = work.lead_round.as_mut().expect("round recorded");
        if rejected_before_send(&receipt, &lane) {
            round.rejected_receipt(&receipt, "replay_rejected");
            work.lead_replay.as_mut().unwrap().dispatched_until = None;
        } else if receipt["lane_id"] == lane
            && receipt["chat_id"] == chat_id
            && matches!(receipt["state"].as_str(), Some("settled" | "in_progress"))
        {
            round.accepted = true;
        }
        self.save(work)?;
        Ok(())
    }

    fn finish_size_rejection(&self, work: &mut WorkRecord, lane_id: &str) -> Result<bool, String> {
        let id = format!("rollover-size:{lane_id}");
        let detail =
            "payload_too_large: the bounded checkpoint was rejected in the fresh ChatGPT chat";
        self.ledger
            .append_event_if_absent(
                work,
                &id,
                "lead.rollover_rejected",
                "runtime",
                detail,
                json!({"reason":"payload_too_large","lane_id":lane_id}),
            )
            .map_err(|e| e.to_string())?;
        work.lead_rollover = None;
        work.state = "waiting_user".to_owned();
        if let Some(wait) = work.wait_set.as_mut() {
            wait.armed = false;
        }
        let now = now_unix();
        crate::relay::enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id: id,
                target: "front".to_owned(),
                kind: "waiting_user".to_owned(),
                title: format!("{} — payload_too_large", work.title),
                payload_text: detail.to_owned(),
                advance_seq_to: None,
                dispatch: None,
                receipts_tracked: true,
                notified: false,
                attempts: 0,
                next_attempt_unix: now,
                last_error: None,
                created_at_unix: now,
            },
        );
        self.save(work)?;
        Ok(false)
    }

    fn save(&self, work: &WorkRecord) -> Result<(), String> {
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }
}

pub(crate) fn is_context_limit_error(code: &str) -> bool {
    matches!(
        code,
        "input_too_large"
            | "context_length_exceeded"
            | "context_window_exceeded"
            | "conversation_too_long"
            | "max_context_length_exceeded"
    )
}
