use crate::ledger::{
    format_lead_title, generate_id, now_unix, LeadBinding, LeadRejection, LeadReplay, LeadRollover,
    LeadRound, LeadRoundPurpose, Ledger, PendingDelivery, RoundDisposition, WorkRecord,
};
use crate::owners::OwnerClient;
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
        let scope = work.chatgpt_scope();
        let pinned = scope.account.ok_or("pinned_account_required")?;
        let user = scope.user.ok_or("pinned_user_required")?;
        let (actual_account, actual_user) = self.owners.chatgpt_identity()?;
        if actual_account != pinned {
            return Err("pinned_account_mismatch".into());
        }
        if actual_user != user {
            return Err("pinned_user_mismatch".into());
        }
        Ok(())
    }

    /// Scheduling intent and execution round are distinct. A request made
    /// during an owned turn persists the handoff, not another model effect.
    pub fn start(
        &self,
        work: &mut WorkRecord,
        mut intent: LeadRollover,
        checkpoint: Option<&str>,
    ) -> Result<bool, String> {
        if !work.can_start()
            || work.has_failed_fixed_verifier()
            || work
                .wait_set
                .as_ref()
                .is_some_and(|w| w.armed && w.then_verify_shell.is_some())
        {
            return Err("work_unavailable".to_owned());
        }
        if work.lead_replay.is_some() || work.pending_lead.is_some() {
            return Err("lead_replay_in_progress".to_owned());
        }
        if let Some(pending) = &work.lead_rollover {
            if pending.backend != intent.backend
                || intent
                    .profile
                    .as_ref()
                    .is_some_and(|p| Some(p) != pending.profile.as_ref())
                || intent
                    .model
                    .as_ref()
                    .is_some_and(|m| Some(m) != pending.model.as_ref())
                || intent
                    .model_provider
                    .as_ref()
                    .is_some_and(|p| Some(p) != pending.model_provider.as_ref())
                || intent
                    .reasoning_effort
                    .as_ref()
                    .is_some_and(|e| Some(e) != pending.reasoning_effort.as_ref())
            {
                return Err("lead_rollover_selection_conflict".to_owned());
            }
            return self.advance(work);
        }
        let needs_slot = !Self::context_handoff_is_charged(work);
        if crate::relay::pause_if_budget_exhausted(self.ledger, work, now_unix(), needs_slot)? {
            return Err("budget_exhausted".to_owned());
        }
        let lead = work.lead.as_ref().ok_or("lead_not_bound")?;
        match intent.backend.as_str() {
            "chatgpt" => {
                self.verify_account(work)?;
                if lead.kind == "chatgpt"
                    && intent.model.is_none()
                    && !lead.has_admitted_chatgpt_selection()
                {
                    return Err(crate::owners::PICKER_UNVERIFIED.to_owned());
                }
            }
            "codex" => {
                if lead.kind == "codex" && intent.profile.is_none() {
                    intent.profile = lead.profile.clone();
                }
                intent.codex_binding = if lead.kind == "codex" && intent.profile == lead.profile {
                    self.owners
                        .codex_preflight(lead.codex_binding.as_ref())
                        .map_err(|e| format!("codex_preflight_failed: {e}"))?;
                    lead.codex_binding.clone()
                } else {
                    Some(
                        self.owners
                            .admit_codex(intent.profile.as_deref(), None)
                            .map_err(|e| format!("codex_preflight_failed: {e}"))?,
                    )
                };
            }
            _ => return Err("unsupported_lead_backend".to_owned()),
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
            lead.generation, intent.reason
        );
        self.ledger
            .write_checkpoint(&work.work_id, &snapshot)
            .map_err(|e| e.to_string())?;
        intent.size_rejection = intent.reason == SIZE_REJECTION;
        let generation = lead
            .generation
            .checked_add(1)
            .ok_or("lead_generation_exhausted")?;
        intent.registration_title = Some(format_lead_title(
            &work.session_prefixes,
            generation,
            &work.title,
        ));
        work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
        work.lead_rollover = Some(intent);
        // A manual, explicitly authorized handoff may resume a user pause.
        // Automatic callers are already fenced by can_wake_lead.
        if work.state == "waiting_user" {
            work.state = "running".to_owned();
        }
        self.save(work)?;
        let result = self.advance(work);
        // A synchronous admission failure before persisting a dispatch
        // does not leave an unauthorized automatic retry of this request.
        if result.is_err() && work.lead_rollover.as_ref().is_some_and(|r| !r.dispatched) {
            work.lead_rollover = None;
            self.save(work)?;
        }
        result
    }

    fn context_handoff_is_charged(work: &WorkRecord) -> bool {
        work.budget.wakeups_used > 0
            && work.lead_round.as_ref().is_some_and(|round| {
                matches!(round.purpose, LeadRoundPurpose::Wake { .. })
                    && work.lead.as_ref().is_some_and(|lead| round.owns_lead(lead))
                    && matches!(
                        round.disposition,
                        Some(RoundDisposition::Failed | RoundDisposition::RejectedBeforeDispatch)
                    )
                    && round.error.as_deref().is_some_and(is_context_limit_error)
            })
    }

    pub fn automatic_reason(&self, work: &WorkRecord, check_threshold: bool) -> Option<String> {
        let lead = work
            .lead
            .as_ref()
            .filter(|l| l.has_admitted_chatgpt_selection())?;
        if work.account_id.is_none()
            || !work.can_wake_lead()
            || !work.lead_effect_available()
            || work.lead_rollover.is_some()
            || work.lead_replay.is_some()
            || self.owners.chatgpt_cooldown_remaining_secs() > 0
        {
            return None;
        }
        // Context error strings are never independent admission evidence.
        // Only a positive pre-effect rejection or exact durable terminal
        // failure of this owned round can authorize a context handoff.
        if let Some(error) = work
            .lead_round
            .as_ref()
            .filter(|r| {
                r.owns_lead(lead)
                    && matches!(
                        r.disposition,
                        Some(RoundDisposition::Failed | RoundDisposition::RejectedBeforeDispatch)
                    )
            })
            .and_then(|r| r.error.as_deref())
            .filter(|e| is_context_limit_error(e))
        {
            return Some(if error == "input_too_large" {
                SIZE_REJECTION.to_owned()
            } else {
                format!("context limit ({error})")
            });
        }
        if !check_threshold
            || work.budget.lead_rollover_turns == 0
            || work.exhausted_budget(now_unix(), true).is_some()
        {
            return None;
        }
        let chat = self.owners.chatgpt_read_chat(&lead.ref_id, 1).ok()?;
        if chat["state"] != "ok"
            || chat["chat_id"] != lead.ref_id
            || chat.get("gizmo_id") != Some(&json!(work.project_id))
        {
            return None;
        }
        let count = chat["user_turn_count"]
            .as_u64()?
            .saturating_sub(u64::from(lead.rollover_internal_turns));
        let threshold = u64::from(work.budget.lead_rollover_turns);
        if count >= threshold
            && self
                .owners
                .chatgpt_observe(&lead.ref_id)
                .is_ok_and(|obs| obs.ready_for_send && !obs.generating)
        {
            return Some(format!("turn threshold ({count}/{threshold})"));
        }
        None
    }

    fn resolve_replacement(
        &self,
        work: &WorkRecord,
        intent: &mut LeadRollover,
    ) -> Result<bool, String> {
        let old = work.lead.as_ref().ok_or("lead_not_bound")?;
        if self
            .ledger
            .session_claimed(
                work,
                &old.kind,
                &old.ref_id,
                &format!("L{}", old.generation),
                None,
            )
            .map_err(|e| e.to_string())?
        {
            return Err("session_binding_conflict".into());
        }
        if intent.backend == "chatgpt" {
            self.verify_account(work)?;
            if old.kind == "chatgpt" {
                let chat = self.owners.chatgpt_read_chat(&old.ref_id, 1)?;
                if chat["state"] != "ok"
                    || chat["chat_id"] != old.ref_id
                    || chat.get("gizmo_id") != Some(&json!(work.project_id))
                {
                    return Err("pinned_project_mismatch".to_owned());
                }
                if !self.owners.chatgpt_observe(&old.ref_id)?.ready_for_send {
                    return Ok(false);
                }
                if intent.model.is_none() {
                    let selection = old
                        .selection
                        .as_ref()
                        .filter(|_| old.has_admitted_chatgpt_selection())
                        .ok_or(crate::owners::PICKER_UNVERIFIED)?;
                    intent.model = Some(selection.model.clone());
                    if intent.reasoning_effort.is_none() {
                        intent.reasoning_effort = Some(selection.wire_effort());
                    }
                }
            }
        } else {
            self.owners
                .codex_preflight(intent.codex_binding.as_ref())
                .map_err(|e| format!("codex_preflight_failed: {e}"))?;
            if old.kind == "codex"
                && old.codex_binding.is_some()
                && old.codex_binding == intent.codex_binding
            {
                if self
                    .owners
                    .codex_observe_thread(old.codex_binding.as_ref(), &old.ref_id)?
                    .is_active
                {
                    return Ok(false);
                }
                if intent.model.is_none()
                    || intent.model_provider.is_none()
                    || intent.reasoning_effort.is_none()
                {
                    let bound = self
                        .owners
                        .codex_thread_selection(old.codex_binding.as_ref(), &old.ref_id)
                        .map_err(|e| {
                            if matches!(
                                crate::owners::CodexPreEffect::parse(&e),
                                Some(crate::owners::CodexPreEffect::Preflight(_))
                            ) {
                                e
                            } else {
                                format!("codex_selection_unconfirmed: {e}")
                            }
                        })?;
                    let provider_changed = intent
                        .model_provider
                        .as_ref()
                        .is_some_and(|p| bound["model_provider"] != *p);
                    let model_changed = intent.model.as_ref().is_some_and(|m| bound["model"] != *m);
                    if intent.model_provider.is_none() {
                        intent.model_provider =
                            bound["model_provider"].as_str().map(ToOwned::to_owned);
                    }
                    if !provider_changed && intent.model.is_none() {
                        intent.model = bound["model"].as_str().map(ToOwned::to_owned);
                    }
                    if !provider_changed && !model_changed && intent.reasoning_effort.is_none() {
                        intent.reasoning_effort = Some(
                            bound["reasoning_effort"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .ok_or("codex_selection_unconfirmed: current daemon effort unset")?
                                .to_owned(),
                        );
                    }
                }
            }
        }
        Ok(true)
    }

    /// Both model backends use the same replacement bootstrap, exact
    /// execution ownership and Inbox replay, not separate rollover routes.
    pub fn advance(&self, work: &mut WorkRecord) -> Result<bool, String> {
        if self.recover_committed_handoff(work)? {
            return Ok(true);
        }
        // The shared handoff projector preserves the old registration
        // before replacing the in-record binding.
        let mut intent = work.lead_rollover.clone().ok_or("lead_rollover_missing")?;
        let old = work.lead.clone().ok_or("lead_not_bound")?;
        let generation = old
            .generation
            .checked_add(1)
            .ok_or("lead_generation_exhausted")?;
        if !intent.dispatched {
            if !work.can_wake_lead()
                || !work.lead_effect_available()
                || work
                    .pending_deliveries
                    .iter()
                    .any(|d| d.target == "lead" && d.dispatch.is_some())
            {
                return Ok(false);
            }
            if crate::relay::pause_if_budget_exhausted(self.ledger, work, now_unix(), false)? {
                return Ok(false);
            }
            if intent.backend == "chatgpt" && self.owners.chatgpt_cooldown_remaining_secs() > 0 {
                return Ok(false);
            }
            // The canonical round alone owns the retry deadline. Retain
            // its original lane on the undispatched intent until due.
            let retrying =
                if let Some(round) = work.lead_round.as_ref().filter(|r| {
                    r.lane_id == intent.lane_id && r.purpose == LeadRoundPurpose::Bootstrap
                }) {
                    match round.rejection() {
                        Some(LeadRejection::RetryAt(at)) if now_unix() < at => return Ok(false),
                        Some(LeadRejection::RetryAt(_)) if round.projected => true,
                        _ => return Err("lead_rollover_retry_unconfirmed".into()),
                    }
                } else {
                    false
                };
            match self.resolve_replacement(work, &mut intent) {
                Ok(true) => (),
                Ok(false) => return Ok(false),
                Err(error)
                    if intent.backend == "codex"
                        && crate::owners::codex_binding_unconfirmed(&error) =>
                {
                    // A previously admitted deferred handoff may lose its
                    // authority before dispatch. Pause that intent; the
                    // synchronous initial caller may still reject it.
                    self.pause_admission(work, &intent.lane_id, &error)?;
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
            if retrying {
                intent.lane_id = generate_id("rollover");
                intent.chat_id = None;
                intent.selection = None;
            }
            let checkpoint = self
                .ledger
                .read_checkpoint(&work.work_id)
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            intent.registration_title.get_or_insert_with(|| {
                format_lead_title(&work.session_prefixes, generation, &work.title)
            });
            let next = LeadBinding {
                registration_title: intent.registration_title.clone(),
                kind: intent.backend.clone(),
                ref_id: String::new(),
                profile: intent.profile.clone(),
                codex_binding: intent.codex_binding.clone(),
                model: intent.model.clone(),
                model_provider: intent.model_provider.clone(),
                reasoning_effort: intent.reasoning_effort.clone(),
                selection: None,
                generation,
                history: vec![],
                rollover_internal_turns: 0,
                dispatch_id: Some(intent.lane_id.clone()),
                turn_id: None,
            };
            let purpose = LeadRoundPurpose::Bootstrap;
            let marker = purpose.marker(&intent.lane_id);
            let prompt=bounded_payload(&format!(
                "{marker}\nResume as Lead L{generation} for work_id={}.\nAcknowledge this handoff and wait for the Typed Inbox replay before taking action. Include expected_lead_generation={generation} in all Work mutations.\nGoal: {}\n\nCriteria: {:?}\n{checkpoint}",
                work.work_id,work.goal,work.completion_criteria));
            if crate::relay::pause_if_budget_exhausted(self.ledger, work, now_unix(), false)? {
                return Ok(false);
            }
            work.begin_lead_round(LeadRound::new(intent.lane_id.clone(), &next, purpose))?;
            intent.dispatched = true;
            work.lead_rollover = Some(intent.clone());
            self.save(work)?;
            // The same projection handles a synchronous response and a
            // later recovered disposition. Uncertain transport keeps the
            // original attempted lane and never admits a new one.
            if let Err(error) = self.dispatch_round(work, &next, &prompt) {
                if work.lead_round.as_ref().is_some_and(|r| r.unresolved()) {
                    return Ok(false);
                }
                return Err(error);
            }
            intent = work.lead_rollover.clone().expect("bootstrap intent");
        }
        let Some(round) = work.lead_round.clone().filter(|r| {
            r.lane_id == intent.lane_id
                && r.generation == generation
                && r.backend == intent.backend
                && matches!(r.purpose, LeadRoundPurpose::Bootstrap)
        }) else {
            return Err("lead_rollover_round_unconfirmed".to_owned());
        };
        if round.unresolved() {
            return Ok(false);
        }
        if round.disposition != Some(RoundDisposition::Completed) {
            if matches!(round.rejection(), Some(LeadRejection::RetryAt(_))) {
                intent.dispatched = false;
                // Retain the original generation, requested model/effort,
                // title, checkpoint and last rejected lane. No new effect.
                work.lead_rollover = Some(intent);
                self.save(work)?;
                return Ok(false);
            }
            if intent.size_rejection && round.error.as_deref() == Some("input_too_large") {
                return self.finish_size_rejection(work, &intent.lane_id);
            }
            work.lead_rollover = None;
            let reason = round.error.as_deref().unwrap_or("terminal round");
            if matches!(
                round.rejection(),
                Some(LeadRejection::Selection | LeadRejection::Authority)
            ) {
                self.pause_admission(work, &round.lane_id, reason)?;
            } else {
                self.pause_round(
                    work,
                    &round,
                    "replacement bootstrap did not complete; original Lead retained",
                )?;
            }
            // The caller sees the real terminal refusal rather than a
            // successful handoff. The same saved outcome drives recovery.
            return Err(reason.to_owned());
        }
        if !work.can_wake_lead() {
            return Ok(false);
        }
        self.project_handoff(work, false)
    }

    /// Project a previously fsynced handoff without initiating a new effect.
    /// Cancellation, a later pause or a budget limit cannot uncommit it.
    pub(crate) fn recover_committed_handoff(&self, work: &mut WorkRecord) -> Result<bool, String> {
        self.project_handoff(work, true)
    }

    fn project_handoff(&self, work: &mut WorkRecord, committed_only: bool) -> Result<bool, String> {
        let Some(intent) = work.lead_rollover.clone().filter(|r| r.dispatched) else {
            return Ok(false);
        };
        let event_id = format!("rollover:{}", intent.lane_id);
        let committed = self
            .ledger
            .read_committed_event(work, &event_id)
            .map_err(|e| e.to_string())?;
        if committed.is_none() && (committed_only || !work.can_wake_lead()) {
            return Ok(false);
        }
        // The retained inventory must identify only this exact original
        // bootstrap. A committed event is not permission to discard a
        // conflicting attempt, reinterpret a round, or start a new one.
        if !work
            .retained_lead_effect()
            .is_ok_and(|r| r.is_some_and(|r| r.lane_id == intent.lane_id))
        {
            return Err("lead_rollover_round_unconfirmed".to_owned());
        }
        let old = work.lead.clone().ok_or("lead_not_bound")?;
        let generation = old
            .generation
            .checked_add(1)
            .ok_or("lead_generation_exhausted")?;
        let round = work
            .lead_round
            .clone()
            .filter(|r| {
                r.lane_id == intent.lane_id
                    && r.generation == generation
                    && r.backend == intent.backend
                    && r.profile == intent.profile
                    && r.codex_binding == intent.codex_binding
                    && intent.chat_id.as_deref() == Some(r.ref_id.as_str())
                    && r.purpose == LeadRoundPurpose::Bootstrap
                    && r.disposition == Some(RoundDisposition::Completed)
                    && !r.projected
            })
            .ok_or("lead_rollover_round_unconfirmed")?;
        // A durable completed original turn is historical evidence, not
        // admission to the daemon today. Legacy snapshots may lack a route.
        // Preserve their exact terminal handoff (including committed cutoff)
        // without inventing one; every fresh replay/effect requires a binding.
        if !round.accepted
            || round.ref_id.is_empty()
            || (round.backend == "chatgpt" && intent.selection.is_none())
            || (round.backend == "codex" && round.turn_id.is_none())
        {
            return Err("replacement_owner_unconfirmed".to_owned());
        }
        let next = LeadBinding {
            registration_title: intent.registration_title.clone().or_else(|| {
                Some(format_lead_title(
                    &work.session_prefixes,
                    generation,
                    &work.title,
                ))
            }),
            kind: round.backend.clone(),
            ref_id: round.ref_id.clone(),
            profile: round.profile.clone(),
            codex_binding: round.codex_binding.clone(),
            model: intent.model.clone(),
            model_provider: intent.model_provider.clone(),
            reasoning_effort: intent.reasoning_effort.clone(),
            selection: intent.selection.clone(),
            generation,
            history: vec![],
            rollover_internal_turns: 1,
            dispatch_id: Some(round.lane_id.clone()),
            turn_id: round.turn_id.clone(),
        };
        if self
            .ledger
            .session_claimed(
                work,
                &next.kind,
                &next.ref_id,
                &format!("L{generation}"),
                None,
            )
            .unwrap_or(true)
        {
            return Err("lead_session_binding_conflict".to_owned());
        }
        // Check all authority before the commit. Old dispatched outbox
        // records cannot be silently removed even during recovery.
        if work
            .pending_deliveries
            .iter()
            .any(|d| d.target == "lead" && d.dispatch.is_some())
        {
            return Err("old_lead_delivery_unresolved".to_owned());
        }
        let data = json!({"generation":generation,"previous_ref_id":old.ref_id,
            "ref_id":round.ref_id,"reason":intent.reason});
        let actor = format!("L{generation}");
        if committed.as_ref().is_some_and(|e| {
            e.kind != "lead.rolled_over"
                || e.actor != actor
                || e.data != data
                || e.seq <= work.consumed_seq
        }) {
            return Err("lead_rollover_projection_conflict".to_owned());
        }
        self.ledger
            .project_session_registrations(work)
            .map_err(|e| e.to_string())?;
        let (event, _) = self
            .ledger
            .append_event_if_absent(
                work,
                &event_id,
                "lead.rolled_over",
                &actor,
                &format!("Lead rolled over to L{generation}: {}", intent.reason),
                data.clone(),
            )
            .map_err(|e| e.to_string())?;
        if event.kind != "lead.rolled_over"
            || event.actor != actor
            || event.data != data
            || event.seq <= work.consumed_seq
        {
            return Err("lead_rollover_projection_conflict".to_owned());
        }
        work.bind_lead(next);
        work.lead_rollover = None;
        work.lead_replay = work.can_start().then_some(LeadReplay {
            through_seq: event.seq,
            dispatched_until: None,
        });
        work.pending_deliveries
            .retain(|d| d.target != "lead" || d.notification_only_reason.is_some());
        for delivery in &mut work.pending_deliveries {
            delivery.advance_seq_to = None;
        }
        self.save(work)?;
        self.ledger
            .project_session_registrations(work)
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Dispatch the already persisted bootstrap/replay round through its
    /// owner. Shared capture logic records exact terminal evidence, not a
    /// successful HTTP response or a user marker alone.
    fn dispatch_round(
        &self,
        work: &mut WorkRecord,
        lead: &LeadBinding,
        prompt: &str,
    ) -> Result<(), String> {
        let mut round = work.lead_round.clone().ok_or("lead_round_missing")?;
        let bootstrap = matches!(round.purpose, LeadRoundPurpose::Bootstrap);
        if round.backend == "chatgpt" {
            let selection = lead.selection.as_ref();
            let (model, effort) = if bootstrap {
                (lead.model.as_deref(), lead.reasoning_effort.as_deref())
            } else {
                (
                    selection.map(|s| s.model.as_str()),
                    selection.and_then(|s| s.thinking_effort.as_deref()),
                )
            };
            let receipt = self.owners.chatgpt_send(
                work,
                (!bootstrap).then_some(lead.ref_id.as_str()),
                &round.lane_id,
                prompt,
                model,
                effort,
            )?;
            let selection = crate::owners::capture_native_send(
                &mut round,
                &receipt,
                work.chatgpt_scope(),
                lead.selection.as_ref(),
            )?;
            if bootstrap {
                let intent = work.lead_rollover.as_mut().expect("bootstrap intent");
                if !round.ref_id.is_empty() {
                    intent.chat_id = Some(round.ref_id.clone());
                }
                if selection.is_some() {
                    intent.selection = selection;
                }
            }
        } else {
            let result = self.owners.codex_dispatch_turn(
                lead.codex_binding.as_ref(),
                (!bootstrap).then_some(lead.ref_id.as_str()),
                None,
                prompt,
                if bootstrap {
                    lead.model.as_deref()
                } else {
                    None
                },
                if bootstrap {
                    lead.model_provider.as_deref()
                } else {
                    None
                },
                if bootstrap {
                    lead.reasoning_effort.as_deref()
                } else {
                    None
                },
                None,
                |thread| {
                    if bootstrap
                        && self
                            .ledger
                            .session_claimed(
                                work,
                                &lead.kind,
                                thread,
                                &format!("L{}", lead.generation),
                                None,
                            )
                            .unwrap_or(true)
                    {
                        return Err(
                            "codex_selection_rejected_before_turn: session_binding_conflict"
                                .to_owned(),
                        );
                    }
                    work.lead_round.as_mut().expect("round saved").ref_id = thread.to_owned();
                    if bootstrap {
                        work.lead_rollover.as_mut().unwrap().chat_id = Some(thread.to_owned());
                    }
                    self.save(work)
                },
            );
            round = work.lead_round.clone().expect("round saved");
            match result {
                Ok((thread, Some(turn))) if !turn.is_empty() && thread == round.ref_id => {
                    round.turn_id = Some(turn);
                    round.accepted = true;
                }
                Err(error) if crate::owners::CodexPreEffect::parse(&error).is_some() => {
                    round.rejected(&error, None);
                }
                Err(error) => return Err(error),
                _ => return Err("lead_round_turn_unconfirmed".to_owned()),
            }
        }
        let original = work.lead_round.replace(round);
        if let Err(error) = self.save(work) {
            work.lead_round = original;
            // Caller must recover from the exact durable attempt, not use a
            // tentative binding from an unconfirmed write.
            if let Some(intent) = work.lead_rollover.as_mut().filter(|_| bootstrap) {
                intent.chat_id = work
                    .lead_round
                    .as_ref()
                    .and_then(|r| (!r.ref_id.is_empty()).then(|| r.ref_id.clone()));
                intent.selection = None;
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn replay(&self, work: &mut WorkRecord) -> Result<(), String> {
        let mut replay = work.lead_replay.clone().ok_or("lead_replay_missing")?;
        let lead = work.lead.clone().ok_or("lead_not_bound")?;
        // The same frozen prefix owns admission irrespective of which
        // connection detects the refusal. Actual attempted lanes retain
        // their separate immutable round receipts.
        let replay_scope = format!(
            "replay-L{}-{}-{}",
            lead.generation, work.consumed_seq, replay.through_seq
        );
        if let Some(through) = replay.dispatched_until {
            if through <= work.consumed_seq
                || through > replay.through_seq
                || replay.through_seq > work.last_seq
            {
                return Err("lead_replay_prefix_unconfirmed".to_owned());
            }
            let Some(round)=work.lead_round.clone().filter(|r|r.owns_lead(&lead)
                && matches!(r.purpose,LeadRoundPurpose::Replay{through_seq,..} if through_seq==through)) else {
                return Err("lead_replay_round_unconfirmed".to_owned());
            };
            if round.unresolved() {
                return Ok(());
            }
            if let Some(rejection) = round.rejection() {
                replay.dispatched_until = None;
                work.lead_replay = Some(replay);
                match rejection {
                    LeadRejection::RetryAt(_) => self.save(work)?,
                    LeadRejection::Selection | LeadRejection::Authority => self.pause_admission(
                        work,
                        &replay_scope,
                        round.error.as_deref().unwrap_or("lead_replay_rejected"),
                    )?,
                    LeadRejection::Context | LeadRejection::Pause => {
                        work.lead_replay = None;
                        self.pause_round(work, &round, "replay rejected; Inbox cursor retained")?;
                    }
                }
                return Ok(());
            }
            if round.disposition != Some(RoundDisposition::Completed) || !round.accepted {
                work.lead_replay = None;
                self.pause_round(
                    work,
                    &round,
                    "replay turn did not complete; Inbox cursor retained",
                )?;
                return Ok(());
            }
            // A stored exact terminal receipt is not revalidated against
            // a later chat head. The cursor and scheduling projection are
            // saved together, before another replay effect can begin.
            work.consumed_seq = work.consumed_seq.max(through);
            if through >= replay.through_seq {
                work.lead_replay = None;
            } else {
                replay.dispatched_until = None;
                work.lead_replay = Some(replay);
            }
            work.lead.as_mut().unwrap().rollover_internal_turns += 1;
            return self.save(work);
        }
        if !work.can_wake_lead() || !work.lead_effect_available() {
            return Ok(());
        }
        if self
            .ledger
            .session_claimed(
                work,
                &lead.kind,
                &lead.ref_id,
                &format!("L{}", lead.generation),
                None,
            )
            .map_err(|e| e.to_string())?
        {
            return self.pause_admission(work, &replay_scope, "session_binding_conflict");
        }
        if work.lead_round.as_ref().is_some_and(|r| {
            r.owns_lead(&lead)
                && matches!(r.purpose, LeadRoundPurpose::Replay { .. })
                && matches!(r.rejection(),Some(LeadRejection::RetryAt(at)) if now_unix()<at)
        }) {
            return Ok(());
        }
        if lead.kind == "chatgpt" && self.owners.chatgpt_cooldown_remaining_secs() > 0 {
            return Ok(());
        }
        if crate::relay::pause_if_budget_exhausted(self.ledger, work, now_unix(), false)? {
            return Ok(());
        }
        let mut events = match self.ledger.read_contiguous_prefix(
            &work.work_id,
            work.consumed_seq,
            replay.through_seq,
            8,
        ) {
            Ok(events) => events,
            Err(_) => {
                return crate::relay::pause_for_inbox_problem(
                    self.ledger,
                    work,
                    "inbox_prefix_unconfirmed",
                )
            }
        };
        while events.len() > 1
            && serde_json::to_vec(&events)
                .map_err(|e| e.to_string())?
                .len()
                > PAYLOAD_BUDGET - 1024
        {
            events.pop();
        }
        let Some(last_seq) = events.last().map(|e| e.seq) else {
            return crate::relay::pause_for_inbox_problem(
                self.ledger,
                work,
                "lead_replay_events_missing",
            );
        };
        let final_batch = last_seq >= replay.through_seq;
        let lane = generate_id("replay");
        let purpose = LeadRoundPurpose::Replay {
            through_seq: last_seq,
            final_batch,
        };
        let marker = purpose.marker(&lane);
        let payload = serde_json::to_string(&events).map_err(|e| e.to_string())?;
        let instruction = if final_batch {
            "This is the final replay batch. Resume from the current ledger and checkpoint unless the existing Wait-Set is still armed."
        } else {
            "Acknowledge these events and wait for the remaining replay batches."
        };
        let prompt=format!("{marker}\nwork_id={} expected_lead_generation={}\n{instruction}\nTyped Inbox events:\n{payload}",work.work_id,lead.generation);
        if prompt.len() > PAYLOAD_BUDGET {
            return crate::relay::pause_for_inbox_problem(
                self.ledger,
                work,
                "inbox_event_exceeds_replay_budget",
            );
        }
        if lead.kind == "chatgpt" {
            if !lead.has_admitted_chatgpt_selection() {
                return self.pause_admission(work, &replay_scope, crate::owners::PICKER_UNVERIFIED);
            }
            self.verify_account(work)?;
            if !self.owners.chatgpt_observe(&lead.ref_id)?.ready_for_send {
                return Ok(());
            }
        } else {
            // This is fresh admission, not projection of an earlier receipt.
            // An unavailable original route must preserve the replay cursor
            // and notify Front rather than silently retry a guessed daemon.
            match self
                .owners
                .codex_observe_thread(lead.codex_binding.as_ref(), &lead.ref_id)
            {
                Ok(obs) if obs.is_active => return Ok(()),
                Ok(_) => (),
                Err(error) if crate::owners::codex_binding_unconfirmed(&error) => {
                    return self.pause_admission(work, &replay_scope, &error);
                }
                Err(error) => return Err(error),
            }
        }
        if crate::relay::pause_if_budget_exhausted(self.ledger, work, now_unix(), false)? {
            return Ok(());
        }
        work.begin_lead_round(LeadRound::new(lane, &lead, purpose))?;
        replay.dispatched_until = Some(last_seq);
        work.lead_replay = Some(replay);
        self.save(work)?;
        // Failure leaves exact original round for the next observation.
        // A known pre-effect rejection is projected by this same replay owner.
        let _ = self.dispatch_round(work, &lead, &prompt);
        Ok(())
    }

    fn pause_round(
        &self,
        work: &mut WorkRecord,
        round: &LeadRound,
        detail: &str,
    ) -> Result<(), String> {
        let id = format!("lead-round-failed:{}", round.lane_id);
        let reason = format!(
            "{detail}: {}",
            round.error.as_deref().unwrap_or("terminal round")
        );
        let data = json!({"lane_id":round.lane_id,"generation":round.generation,"disposition":round.disposition});
        let (event, _) = self
            .ledger
            .append_event_if_absent(
                work,
                &id,
                "lead.handoff_failed",
                "runtime",
                &reason,
                data.clone(),
            )
            .map_err(|e| e.to_string())?;
        if event.kind != "lead.handoff_failed" || event.data != data {
            return Err("lead_handoff_failure_conflict".to_owned());
        }
        if work.can_start() {
            work.state = "waiting_user".to_owned();
        }
        if self
            .ledger
            .delivery_recorded(&work.work_id, &id)
            .map_err(|e| e.to_string())?
        {
            return self.save(work);
        }
        let now = now_unix();
        crate::relay::enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id: id,
                target: "front".to_owned(),
                kind: "waiting_user".to_owned(),
                title: format!("{} — handoff requires recovery", work.title),
                payload_text: reason,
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
        self.save(work)
    }

    fn pause_admission(
        &self,
        work: &mut WorkRecord,
        lane_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        let authority = crate::owners::codex_authority_cause(reason);
        let route = authority.is_some();
        let reason = authority.unwrap_or(reason);
        // A pause is evidence of a particular condition for a particular
        // attempt/prefix, not an identity for every future refusal. Repeated
        // observations of the same condition recover the same notice;
        // explicit resumption may encounter a different condition.
        let (id, kind, label) = if route {
            (
                format!("lead-route:{lane_id}:{reason}"),
                "lead.route_unverified",
                "original Codex route unavailable",
            )
        } else {
            (
                format!("lead-selection:{lane_id}:{reason}"),
                "lead.selection_unverified",
                "selection unavailable",
            )
        };
        let detail = if route {
            format!(
                "{reason}: Lead original Codex route unavailable; explicit user action required"
            )
        } else {
            format!("{reason}: Lead selection unavailable; explicit user action required")
        };
        let data = json!({"reason":reason,"lane_id":lane_id});
        let (event, _) = self
            .ledger
            .append_event_if_absent(work, &id, kind, "runtime", &detail, data.clone())
            .map_err(|error| error.to_string())?;
        if event.kind != kind || event.actor != "runtime" || event.data != data {
            return Err("lead_selection_projection_conflict".to_owned());
        }
        if work.can_start() {
            work.state = "waiting_user".to_owned();
        }
        if self
            .ledger
            .delivery_recorded(&work.work_id, &id)
            .map_err(|e| e.to_string())?
        {
            return self.save(work);
        }
        let now = now_unix();
        crate::relay::enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id: id,
                target: "front".to_owned(),
                kind: "waiting_user".to_owned(),
                title: format!("{} — {label}", work.title),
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
        self.save(work)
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
        self.save(work)?;
        Ok(false)
    }

    fn save(&self, work: &WorkRecord) -> Result<(), String> {
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }
}

pub(crate) fn is_context_limit_error(code: &str) -> bool {
    LeadRejection::for_error(code, None) == LeadRejection::Context
}

pub(crate) fn selection_admission_error(error: &str) -> bool {
    LeadRejection::for_error(error, None) == LeadRejection::Selection
}
