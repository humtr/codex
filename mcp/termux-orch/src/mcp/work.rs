use super::*;
use LocalDisposition::{NoEffect, Recorded, Unresolved};

fn lead_operation_outcome(
    work: &WorkRecord,
    mut outcome: Value,
    disposition: LocalDisposition,
) -> LocalOutcome {
    outcome["work_id"] = json!(work.work_id);
    outcome["lead"] = json!(work.lead_view());
    outcome["pending_lead"] = json!(work.pending_lead);
    outcome["lead_round"] = json!(work.lead_round);
    (outcome, disposition)
}

impl OrchMcpHandler {
    pub(super) fn handle_work(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(e) = check_allowed_keys(obj, WORK_ALLOWED_KEYS) {
            return fail("invalid_arguments", e);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return fail("invalid_arguments", "missing action");
        };
        if action != "migrate_account"
            && (obj.contains_key("legacy_user_id") || obj.contains_key("native_account_id"))
        {
            return fail(
                "invalid_arguments",
                "account recovery fields require migrate_account",
            );
        }
        self.with_call_id_receipt(args, &format!("orch_work:{action}"), || match action {
            "create" => self.op_work_create(obj),
            "promote" => self.op_work_promote(obj),
            "rebind_front" => self.op_work_rebind_front(obj),
            "migrate_account" => self.op_work_migrate_account(obj),
            "update_scope" => self.op_work_update_scope(obj),
            "cancel" => self.op_work_cancel(obj),
            other => (
                fail("invalid_arguments", format!("unsupported action '{other}'")),
                NoEffect,
            ),
        })
    }

    pub(super) fn op_work_create(&self, obj: &Map<String, Value>) -> LocalOutcome {
        let Some(title) = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 120)
        else {
            return (
                fail(
                    "invalid_arguments",
                    "'title' (1..=120 chars) is required for action=create",
                ),
                NoEffect,
            );
        };
        let Some(goal) = obj
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 8192)
        else {
            return (
                fail(
                    "invalid_arguments",
                    "'goal' (1..=8192 chars) is required for action=create",
                ),
                NoEffect,
            );
        };
        let tier = obj.get("tier").and_then(Value::as_str).unwrap_or_else(|| {
            if [
                "lead_kind",
                "lead_ref_id",
                "lead_profile",
                "lead_model",
                "lead_model_provider",
                "lead_cwd",
                "lead_reasoning_effort",
            ]
            .iter()
            .any(|k| obj.contains_key(*k))
            {
                "orchestrated"
            } else {
                "direct"
            }
        });
        if tier != "direct" && tier != "orchestrated" {
            return (
                fail("invalid_arguments", "'tier' must be direct|orchestrated"),
                NoEffect,
            );
        }
        let mut steps = match obj
            .get("steps")
            .cloned()
            .map(serde_json::from_value::<Vec<StepSpec>>)
            .transpose()
        {
            Ok(plan) => plan.unwrap_or_default(),
            Err(error) => return (fail("invalid_steps", error.to_string()), NoEffect),
        };
        if let Err(error) = StepSpec::validate_plan(&mut steps) {
            return (fail("invalid_steps", error), NoEffect);
        }
        let verification_policy = match obj
            .get("verification_policy")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
        {
            Ok(Some(policy)) => policy,
            Ok(None)
                if steps.iter().any(|step| {
                    step.write_paths.len() > 1
                        || step
                            .write_paths
                            .iter()
                            .any(|path| path == "SPEC.md" || path.starts_with("docs/spec/"))
                }) || steps
                    .iter()
                    .filter(|step| step.isolation == crate::ledger::Isolation::Worktree)
                    .count()
                    > 1 =>
            {
                VerificationPolicy::IndependentReview
            }
            Ok(None) if steps.iter().any(|step| step.auto_verify) => VerificationPolicy::Automated,
            Ok(None) => VerificationPolicy::None,
            Err(error) => return (fail("invalid_arguments", error.to_string()), NoEffect),
        };
        if !steps.is_empty()
            && verification_policy == VerificationPolicy::Automated
            && !steps.iter().any(|step| step.auto_verify)
        {
            return (
                fail(
                    "invalid_steps",
                    "automated verification needs a verification step",
                ),
                NoEffect,
            );
        }
        let delivery_mode = obj
            .get("delivery_mode")
            .and_then(Value::as_str)
            .unwrap_or("inject_and_notify");
        if delivery_mode != "inject_and_notify" && delivery_mode != "notify_only" {
            return (
                fail(
                    "invalid_arguments",
                    "'delivery_mode' must be inject_and_notify|notify_only",
                ),
                NoEffect,
            );
        }
        let criteria: Vec<String> = obj
            .get("completion_criteria")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| truncate_chars(s.trim(), 300))
                    .filter(|s| !s.is_empty())
                    .take(20)
                    .collect()
            })
            .unwrap_or_default();

        let session_prefixes = match parse_session_prefixes(obj) {
            Ok(prefixes) => prefixes.unwrap_or_default(),
            Err(e) => return (fail("invalid_arguments", e), NoEffect),
        };
        let project_scope = match project_label(obj, "project_scope") {
            Ok(scope) => scope,
            Err(e) => return (fail("invalid_arguments", e), NoEffect),
        };
        let project_label = match project_label(obj, "project_name") {
            Ok(label) => label,
            Err(e) => return (fail("invalid_arguments", e), NoEffect),
        };
        let explicit_project = obj
            .get("project_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let codex_binding = if tier == "orchestrated"
            && obj.get("lead_kind").and_then(Value::as_str) == Some("codex")
            && obj
                .get("lead_ref_id")
                .and_then(Value::as_str)
                .is_none_or(|id| id.trim().is_empty())
        {
            match self
                .owners
                .admit_codex(obj.get("lead_profile").and_then(Value::as_str), None)
            {
                Ok(binding) => Some(binding),
                Err(error) => return (fail("codex_preflight_failed", error), NoEffect),
            }
        } else {
            None
        };
        let (account_id, project_id, project_name) = match project_scope {
            Some(scope) => match self.bind_project(scope, project_label, explicit_project, None) {
                Ok((account, id, name)) => (Some(account), Some(id), Some(name)),
                Err(e) => return (fail("project_binding_failed", e), Unresolved),
            },
            None if project_label.is_some() => {
                return (
                    fail("invalid_arguments", "project_name requires project_scope"),
                    NoEffect,
                )
            }
            None => (None, explicit_project.map(ToOwned::to_owned), None),
        };
        let after_project = if project_scope.is_some() {
            Unresolved
        } else {
            NoEffect
        };
        let mut warnings = Vec::new();

        // Resolve optional Front chat (explicit id or marker) and apply `[F1] <title>`.
        let mut front_chat_id = obj
            .get("front_chat_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if front_chat_id.is_none() {
            if let Some(marker) = obj
                .get("front_marker")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                match self.resolve_front_chat_by_marker(marker, project_id.as_deref()) {
                    Ok(cid) => front_chat_id = Some(cid),
                    Err(e) => warnings.push(e),
                }
            }
        }

        let now = now_unix();
        let call_id = obj
            .get("call_id")
            .and_then(Value::as_str)
            .expect("validated create call_id");
        let work_id = format!("work_{}", &sha256_hex(call_id.as_bytes())[..32]);
        let mut front_history = Vec::new();
        if let Some(ref fcid) = front_chat_id {
            front_history.push(FrontHistoryEntry {
                generation: 1,
                chat_id: fcid.clone(),
                bound_at_unix: now,
            });
        }

        let mut budget = WorkBudget::default();
        if let Some(turns) = obj.get("lead_rollover_turns").and_then(Value::as_u64) {
            budget.lead_rollover_turns = turns.min(1000) as u32;
        }
        if let Some(mw) = obj.get("max_wakeups").and_then(Value::as_u64) {
            budget.max_wakeups = mw.clamp(1, 200) as u32;
        }
        if let Some(ms) = obj.get("max_wall_secs").and_then(Value::as_u64) {
            budget.max_wall_secs = ms.clamp(60, 86_400);
        }
        if let Some(mc) = obj.get("max_concurrent_workers").and_then(Value::as_u64) {
            budget.max_concurrent_workers = mc.clamp(1, 16) as u32;
        }

        let identity = self.current_chatgpt_identity();
        if account_id
            .as_ref()
            .zip(identity.as_ref())
            .is_some_and(|(pinned, (account, _))| pinned != account)
        {
            return (
                fail("account_mismatch", "Account changed during Work admission"),
                after_project,
            );
        }
        let account_user_id = identity.as_ref().map(|(_, user)| user.clone());
        let account_id = account_id.or_else(|| identity.map(|(account, _)| account));
        let mut work = WorkRecord {
            admitted_claims: Default::default(),
            extra: Default::default(),
            schema: if account_user_id.is_some() {
                crate::ledger::SCOPED_REVIEW_SCHEMA
            } else {
                WORK_SCHEMA
            }
            .to_owned(),
            work_id: work_id.clone(),
            title: title.to_owned(),
            tier: tier.to_owned(),
            goal: goal.to_owned(),
            completion_criteria: criteria,
            state: "running".to_owned(),
            detachment: None,
            account_id,
            account_user_id,
            project_id: project_id.clone(),
            project_name: project_name.clone(),
            project_scope: project_scope.map(ToOwned::to_owned),
            session_prefixes,
            delivery_mode: delivery_mode.to_owned(),
            front: FrontBinding {
                latest_chat_id: front_chat_id.clone(),
                generation: if front_chat_id.is_some() { 1 } else { 0 },
                projected_generation: Some(if front_chat_id.is_some() { 1 } else { 0 }),
                history: front_history,
            },
            lead: None,
            lead_history: vec![],
            pending_lead: None,
            lead_round: None,
            lead_rollover: None,
            lead_replay: None,
            participants: Vec::new(),
            steps,
            verification_policy,
            verification_dispositions: vec![],
            review_cwd: None,
            wait_set: None,
            pending_deliveries: Vec::new(),
            pending_session_titles: vec![],
            consumed_seq: 0,
            last_seq: 0,
            budget,
            created_at_unix: now,
            updated_at_unix: now,
        };

        let _lock = match self.ledger.lock_work(&work_id) {
            Ok(l) => l,
            Err(e) => return (fail("ledger_lock_failed", e.to_string()), after_project),
        };
        if let Some(front) = work.front.latest_chat_id.as_deref() {
            if self
                .ledger
                .session_claimed(&work, "chatgpt", front, "front", None)
                .unwrap_or(true)
            {
                return (
                    fail(
                        "session_binding_conflict",
                        "Front is already a managed model session",
                    ),
                    after_project,
                );
            }
            if let Err(error) = self.reconcile_title_claim("chatgpt", front) {
                return (fail("session_binding_conflict", error), after_project);
            }
        }
        if let Err(e) = self.ledger.append_event_if_absent(
            &mut work,
            "work:created",
            "work.created",
            "front",
            &format!("Work '{title}' created (tier={tier})"),
            json!({ "tier": tier, "project_id": project_id }),
        ) {
            return (
                json!({"state":"rejected","error":"ledger_event_write_failed","detail":e.to_string(),"work_id":work_id}),
                Unresolved,
            );
        }
        let initial_cp = format!(
            "# Checkpoint: {title}\n\n- work_id: `{work_id}`\n- tier: `{tier}`\n- goal: {goal}\n"
        );
        if let Err(e) = self.ledger.write_checkpoint(&work_id, &initial_cp) {
            return (
                json!({"state":"rejected","error":"ledger_checkpoint_write_failed","detail":e.to_string(),"work_id":work_id}),
                Unresolved,
            );
        }
        if let Err(e) = self.ledger.save_work(&work) {
            return (
                json!({"state":"rejected","error":"ledger_write_failed","detail":e.to_string(),"work_id":work_id}),
                Unresolved,
            );
        }

        // Do not mutate a conversation title before the Front claim
        // has passed the atomic shared admission boundary.
        if let Some(front) = work.front.latest_chat_id.as_deref() {
            let title = format_front_title(&work.session_prefixes, 1, &work.title);
            if let Err(e) = self
                .ledger
                .lock_session_metadata("chatgpt", front)
                .map_err(|e| e.to_string())
                .and_then(|metadata| {
                    self.owners
                        .rename_session_title(&self.ledger, &metadata, &title, None, None)
                })
            {
                warnings.push(format!("front_rename_skipped: {e}"));
            }
        }
        let mut status = "ok";
        if tier == "orchestrated" {
            match self.spawn_or_bind_lead(&mut work, 1, obj, &mut warnings, codex_binding) {
                Ok(true) => (),
                Ok(false) => status = "pending",
                Err((failure, disposition)) => {
                    return lead_operation_outcome(
                        &work,
                        failure,
                        if matches!(disposition, NoEffect) {
                            Recorded
                        } else {
                            disposition
                        },
                    );
                }
            }
        }
        (
            json!({
                "state": status,
                "work_id": work_id,
                "title": title,
                "tier": tier,
                "project_id": work.project_id,
                "project_name": work.project_name,
                "project_scope": work.project_scope,
                "session_prefixes": work.session_prefixes,
                "front_chat_id": work.front.latest_chat_id,
                "lead": work.lead_view(),
                "pending_lead":work.pending_lead,
                "lead_round":work.lead_round,
                "delivery_mode": work.delivery_mode,
                "warnings": warnings
            }),
            Recorded,
        )
    }

    pub(super) fn spawn_or_bind_lead(
        &self,
        work: &mut WorkRecord,
        generation: u32,
        obj: &Map<String, Value>,
        warnings: &mut Vec<String>,
        codex_binding: Option<crate::ledger::CodexBinding>,
    ) -> Result<bool, LocalOutcome> {
        if work.pending_lead.is_some() {
            return Ok(false);
        }
        if !work.lead_effect_available() {
            return Err((
                fail(
                    "lead_round_unresolved",
                    "The original Lead round must settle before replacement",
                ),
                NoEffect,
            ));
        }
        let kind = obj
            .get("lead_kind")
            .and_then(Value::as_str)
            .unwrap_or("chatgpt");
        if !matches!(kind, "chatgpt" | "codex") {
            return Err((
                fail("invalid_arguments", "'lead_kind' must be chatgpt|codex"),
                NoEffect,
            ));
        }
        let mut lead = LeadBinding {
            registration_title: Some(format_lead_title(
                &work.session_prefixes,
                generation,
                &work.title,
            )),
            kind: kind.to_owned(),
            ref_id: String::new(),
            profile: obj
                .get("lead_profile")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            codex_binding,
            model: obj
                .get("lead_model")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            model_provider: if kind == "codex" {
                obj.get("lead_model_provider")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            } else {
                None
            },
            reasoning_effort: obj
                .get("lead_reasoning_effort")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            selection: None,
            generation,
            history: Vec::new(),
            rollover_internal_turns: 0,
            dispatch_id: None,
            turn_id: None,
        };
        work.retain_unbound_creation();
        if let Some(existing) = obj
            .get("lead_ref_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if self
                .ledger
                .session_claimed(work, kind, existing, &format!("L{generation}"), None)
                .unwrap_or(true)
            {
                return Err((
                    fail(
                        "session_binding_conflict",
                        "Lead session already belongs to a Work role",
                    ),
                    NoEffect,
                ));
            }
            self.reconcile_title_claim(kind, existing)
                .map_err(|e| (fail("session_binding_conflict", e), NoEffect))?;
            lead.codex_binding = self
                .owners
                .confirm_session(work, kind, existing, lead.profile.as_deref())
                .map_err(|e| (fail("session_binding_unconfirmed", e), NoEffect))?;
            lead.ref_id = existing.to_owned();
        } else {
            match crate::relay::pause_if_budget_exhausted(&self.ledger, work, now_unix(), false) {
                Ok(false) => (),
                Ok(true) => {
                    return Err((
                        fail("budget_exhausted", "Work wall budget exhausted"),
                        Recorded,
                    ))
                }
                Err(error) => return Err((fail("ledger_write_failed", error), Unresolved)),
            }
            if kind == "chatgpt" {
                let (account, user) = self
                    .owners
                    .chatgpt_identity()
                    .map_err(|e| (fail("lead_account_unavailable", e), NoEffect))?;
                if work
                    .account_id
                    .as_ref()
                    .is_some_and(|pinned| pinned != &account)
                    || work
                        .account_user_id
                        .as_ref()
                        .is_some_and(|pinned| pinned != &user)
                {
                    return Err((
                        fail(
                            "account_mismatch",
                            "Work belongs to a different account or user",
                        ),
                        NoEffect,
                    ));
                }
                if work.account_user_id.is_none()
                    && (work.account_id.is_some()
                        || work.front.latest_chat_id.is_some()
                        || work
                            .lead
                            .iter()
                            .chain(work.pending_lead.iter())
                            .any(|l| l.kind == "chatgpt")
                        || work.lead_history.iter().any(|h| h.kind == "chatgpt")
                        || work.participants.iter().any(|p| p.backend == "chatgpt"))
                {
                    return Err((
                        fail(
                            "pinned_user_required",
                            "Original Work user authority is unconfirmed",
                        ),
                        NoEffect,
                    ));
                }
                work.account_id = Some(account);
                work.account_user_id = Some(user);
                work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
            }
            match crate::relay::pause_if_budget_exhausted(&self.ledger, work, now_unix(), false) {
                Ok(false) => (),
                Ok(true) => {
                    return Err((
                        fail("budget_exhausted", "Work wall budget exhausted"),
                        Recorded,
                    ))
                }
                Err(error) => return Err((fail("ledger_write_failed", error), Unresolved)),
            }
            let id = generate_id("dispatch");
            lead.dispatch_id = Some(id.clone());
            work.begin_lead_round(LeadRound::new(id.clone(), &lead, LeadRoundPurpose::Launch))
                .map_err(|e| (fail("lead_round_unresolved", e), NoEffect))?;
            work.pending_lead = Some(lead.clone());
            self.ledger
                .save_work(work)
                .map_err(|e| (fail("ledger_write_failed", e.to_string()), Unresolved))?;
            let criteria = work.completion_criteria.join("\n- ");
            let mcp_note = if kind == "chatgpt" {
                " Use connected MCP tools (`@TermuxShell`, `@TermuxCodex`, `@TermuxChatGPT`, `@TermuxOrch`) in single-turn mode, avoid retired `@TermuxBridge`, and never target your own currently generating chat via `@TermuxChatGPT`."
            } else {
                ""
            };
            let prompt = format!(
                "[ORCH_DISPATCH {id}]\nYou are Lead [L{generation}] for durable Work `{}` (\"{}\").\n\
                 Goal: {}\nCompletion criteria:\n- {criteria}\n\n\
                 Use the available owner tools to dispatch scoped Workers and Verifiers (`backend`: `codex` | `chatgpt` | `shell`).{mcp_note} Register them and arm \
                 the Wait-Set with @TermuxOrch, then end your turn. Report milestones, blockers, and verified \
                 completion via orch_report. Include expected_lead_generation={generation} in Work mutations.",
                work.work_id, work.title, work.goal
            );
            let mut rejection_saved = false;
            let result = if kind == "codex" {
                self.owners
                    .codex_dispatch_turn(
                        lead.codex_binding.as_ref(),
                        None,
                        obj.get("lead_cwd").and_then(Value::as_str),
                        &prompt,
                        lead.model.as_deref(),
                        lead.model_provider.as_deref(),
                        lead.reasoning_effort.as_deref(),
                        None,
                        |assigned| self.ledger.record_codex_round(work, assigned),
                    )
                    .map(|(tid, turn)| (tid, Some(turn), None))
            } else {
                self.owners
                    .chatgpt_send(
                        work,
                        None,
                        &id,
                        &prompt,
                        lead.model.as_deref(),
                        lead.reasoning_effort.as_deref(),
                    )
                    .and_then(|receipt| {
                        let scope = crate::ledger::ChatGptScope {
                            account: work.account_id.as_deref(),
                            user: work.account_user_id.as_deref(),
                            project: work.project_id.as_deref(),
                        };
                        let round = work.lead_round.as_mut().expect("launch recorded");
                        let selection =
                            crate::owners::capture_native_send(round, &receipt, scope, None)?;
                        if round.disposition
                            == Some(crate::ledger::RoundDisposition::RejectedBeforeDispatch)
                        {
                            // Initial launch is an explicit caller-owned effect,
                            // not an automatically scheduled continuation.
                            let reason = round
                                .error
                                .clone()
                                .unwrap_or_else(|| "lead_dispatch_rejected".into());
                            work.pending_lead = None;
                            self.ledger.save_work(work).map_err(|e| e.to_string())?;
                            rejection_saved = true;
                            return Err(reason);
                        }
                        let chat = round.ref_id.clone();
                        if let Some(selection) = selection {
                            Ok((chat, None, Some(selection)))
                        } else {
                            // Retain the exact terminal disposition of a failed
                            // launch; it cannot establish a usable new binding.
                            self.ledger.save_work(work).map_err(|e| e.to_string())?;
                            Err("original Lead launch ended without successful selection"
                                .to_owned())
                        }
                    })
            };
            if kind == "chatgpt" && (result.is_ok() || work.pending_lead.is_some()) {
                warnings.push(crate::owners::PICKER_WARNING.to_owned());
            }
            match result {
                Ok((ref_id, turn_id, selection)) => {
                    if self
                        .ledger
                        .session_claimed(work, kind, &ref_id, &format!("L{generation}"), None)
                        .unwrap_or(true)
                    {
                        // Keep the original accepted/uncertain round and its
                        // pending launch; do not bind a conflicting reference.
                        if let Some(pending) = work.pending_lead.as_mut() {
                            pending.ref_id = ref_id;
                            pending.turn_id = turn_id;
                            pending.selection = selection;
                        }
                        self.ledger.save_work(work).map_err(|e| {
                            (fail("ledger_write_failed", e.to_string()), Unresolved)
                        })?;
                        warnings.push("lead_session_binding_conflict".to_owned());
                        return Ok(false);
                    }
                    lead.ref_id = ref_id;
                    lead.turn_id = turn_id;
                    lead.selection = selection;
                    let round = work.lead_round.as_mut().expect("launch recorded");
                    round.ref_id = lead.ref_id.clone();
                    round.turn_id = lead.turn_id.clone();
                    round.accepted = true;
                }
                Err(error)
                    if kind == "codex"
                        && crate::owners::CodexPreEffect::parse(&error).is_some() =>
                {
                    let created = work
                        .pending_lead
                        .as_ref()
                        .map(|p| p.ref_id.clone())
                        .filter(|id| !id.is_empty());
                    let code = crate::owners::CodexPreEffect::parse(&error)
                        .expect("positive refusal")
                        .code();
                    if let Some(round) = work.lead_round.as_mut() {
                        // Explicit initial launch is disposed, not retried,
                        // but preserve the original cause in its receipt.
                        round.rejected(&error, None);
                    }
                    work.pending_lead = None;
                    self.ledger
                        .save_work(work)
                        .map_err(|e| (fail("ledger_write_failed", e.to_string()), Unresolved))?;
                    let mut rejection = fail(code, error);
                    rejection["thread_id"] = json!(created);
                    return Err((rejection, Recorded));
                }
                Err(error) if work.pending_lead.is_some() => {
                    warnings.push(format!("lead_dispatch_pending: {error}"));
                    return Ok(false);
                }
                Err(error) => {
                    return Err((
                        fail("lead_dispatch_rejected", error),
                        if rejection_saved {
                            Recorded
                        } else {
                            Unresolved
                        },
                    ))
                }
            }
        }
        work.bind_lead(lead);
        self.ledger
            .save_work(work)
            .map_err(|e| (fail("ledger_write_failed", e.to_string()), Unresolved))?;
        if let Err(error) = self.ledger.project_session_registrations(work) {
            warnings.push(format!("lead_registration_pending: {error}"));
        } else {
            warnings.push("lead_title_pending_verification".to_owned());
        }
        Ok(true)
    }

    pub(super) fn op_work_promote(&self, obj: &Map<String, Value>) -> LocalOutcome {
        let Some(wid) = obj
            .get("work_id")
            .and_then(Value::as_str)
            .filter(|s| is_safe_work_id(s))
        else {
            return (
                fail("invalid_work_id", "valid work_id is required for promote"),
                NoEffect,
            );
        };
        let _lock = match self.ledger.lock_work(wid) {
            Ok(l) => l,
            Err(e) => return (fail("ledger_lock_failed", e.to_string()), NoEffect),
        };
        let mut work = match self.ledger.load_work_for_update(wid) {
            Ok(w) => w,
            Err(e) => return (fail("work_not_found", e.to_string()), NoEffect),
        };
        if !work.can_start()
            || work
                .wait_set
                .as_ref()
                .is_some_and(|w| w.armed && w.then_verify_shell.is_some())
        {
            return (
                fail("work_unavailable", "Work cannot start a Lead"),
                NoEffect,
            );
        }
        if let Err(e) = check_lead_fence(&work, obj, work.lead.is_some()) {
            return (e, NoEffect);
        }
        if work.tier == "orchestrated" && work.lead.is_some() {
            return (
                json!({
                    "state": "ok",
                    "work_id": work.work_id,
                    "tier": "orchestrated",
                    "already_promoted": true,
                    "lead": work.lead_view()
                }),
                Recorded,
            );
        }
        let codex_binding = if obj.get("lead_kind").and_then(Value::as_str) == Some("codex")
            && obj
                .get("lead_ref_id")
                .and_then(Value::as_str)
                .is_none_or(|id| id.trim().is_empty())
        {
            match self
                .owners
                .admit_codex(obj.get("lead_profile").and_then(Value::as_str), None)
            {
                Ok(binding) => Some(binding),
                Err(error) => return (fail("codex_preflight_failed", error), NoEffect),
            }
        } else {
            None
        };
        let mut warnings = Vec::new();
        match self.spawn_or_bind_lead(&mut work, 1, obj, &mut warnings, codex_binding) {
            Ok(true) => (),
            Ok(false) => {
                return (
                    json!({"state":"pending","work_id":wid,"warnings":warnings,
                        "pending_lead":work.pending_lead,"lead_round":work.lead_round}),
                    Recorded,
                )
            }
            Err((error, disposition)) => return lead_operation_outcome(&work, error, disposition),
        }
        let lead = work.lead.clone().unwrap();
        if let Err(error) = self.ledger.append_event_if_absent(
            &mut work,
            "work:promoted:1",
            "work.promoted",
            "front",
            &format!(
                "Promoted Tier 1 direct work to Tier 3 orchestrated ({}:{})",
                lead.kind, lead.ref_id
            ),
            json!({ "lead": lead }),
        ) {
            return lead_operation_outcome(
                &work,
                fail("ledger_event_write_failed", error.to_string()),
                Unresolved,
            );
        }
        if let Err(e) = self.ledger.save_work(&work) {
            return lead_operation_outcome(
                &work,
                fail("ledger_write_failed", e.to_string()),
                Unresolved,
            );
        }
        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "tier": work.tier,
                "lead": work.lead_view(),
                "preserved_participants": work.participants.len(),
                "warnings": warnings
            }),
            Recorded,
        )
    }

    pub(super) fn op_work_rebind_front(&self, obj: &Map<String, Value>) -> LocalOutcome {
        let Some(wid) = obj
            .get("work_id")
            .and_then(Value::as_str)
            .filter(|s| is_safe_work_id(s))
        else {
            return (
                fail(
                    "invalid_work_id",
                    "valid work_id is required for rebind_front",
                ),
                NoEffect,
            );
        };
        let _lock = match self.ledger.lock_work(wid) {
            Ok(l) => l,
            Err(e) => return (fail("ledger_lock_failed", e.to_string()), NoEffect),
        };
        let mut work = match self.ledger.load_work_for_update(wid) {
            Ok(w) => w,
            Err(e) => return (fail("work_not_found", e.to_string()), NoEffect),
        };
        if let Err(e) = check_lead_fence(&work, obj, true) {
            return (e, NoEffect);
        }

        let Some(pinned) = work.account_id.as_deref() else {
            return (
                fail("pinned_account_required", "Work has no ChatGPT account pin"),
                NoEffect,
            );
        };
        let Some(pinned_user) = work.account_user_id.as_deref() else {
            return (
                fail(
                    "pinned_user_required",
                    "Original Work user authority is unconfirmed",
                ),
                NoEffect,
            );
        };
        match self.owners.chatgpt_identity() {
            Ok((account, user)) if account == pinned && user == pinned_user => (),
            Ok(_) => {
                return (
                    fail("account_mismatch", "Work belongs to a different account"),
                    NoEffect,
                )
            }
            Err(_) => {
                return (
                    fail(
                        "account_unavailable",
                        "The active ChatGPT account could not be confirmed",
                    ),
                    NoEffect,
                )
            }
        }
        let resolved_chat_id = if let Some(cid) = obj
            .get("front_chat_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            cid.to_owned()
        } else if let Some(marker) = obj
            .get("front_marker")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match self.resolve_front_chat_by_marker(marker, work.project_id.as_deref()) {
                Ok(cid) => cid,
                Err(e) => return (fail("front_resolve_failed", e), NoEffect),
            }
        } else {
            return (
                fail(
                    "invalid_arguments",
                    "rebind_front requires front_chat_id or front_marker",
                ),
                NoEffect,
            );
        };

        if self
            .ledger
            .session_claimed(&work, "chatgpt", &resolved_chat_id, "front", None)
            .unwrap_or(true)
        {
            return (
                fail(
                    "session_binding_conflict",
                    "Front is already a managed model session",
                ),
                NoEffect,
            );
        }
        if let Err(error) = self.reconcile_title_claim("chatgpt", &resolved_chat_id) {
            return (fail("session_binding_conflict", error), NoEffect);
        }
        match self.owners.chatgpt_read_chat(&resolved_chat_id, 1) {
            Ok(chat) if chat["state"] == "ok" && chat["chat_id"] == resolved_chat_id => (),
            _ => {
                return (
                    fail(
                        "front_chat_unverified",
                        "The active account could not read the target chat",
                    ),
                    NoEffect,
                )
            }
        }
        if !self.owners.chatgpt_scope_current(work.chatgpt_scope()) {
            return (
                fail(
                    "account_unavailable",
                    "ChatGPT account changed during verification",
                ),
                NoEffect,
            );
        }

        let now = now_unix();
        if work.front.latest_chat_id.as_deref() == Some(&resolved_chat_id) {
            return (
                json!({"state":"ok", "work_id":wid, "front_generation":work.front.generation,
                "front_chat_id":resolved_chat_id, "work_state":work.state}),
                Recorded,
            );
        }
        let next_gen = work.front.generation + 1;
        work.front.generation = next_gen;
        work.front.latest_chat_id = Some(resolved_chat_id.clone());
        work.front.history.push(FrontHistoryEntry {
            generation: next_gen,
            chat_id: resolved_chat_id.clone(),
            bound_at_unix: now,
        });

        if let Err(e) = self.ledger.commit_front_rebind(&mut work) {
            let code = if e.kind() == std::io::ErrorKind::AlreadyExists {
                "session_binding_conflict"
            } else {
                "ledger_write_failed"
            };
            return (
                json!({"state":"rejected","error":code,"detail":e.to_string(),
                "work_id":wid,"front_chat_id":resolved_chat_id,"front_generation":next_gen}),
                Unresolved,
            );
        }
        let mut warnings = Vec::new();
        let ftitle = format_front_title(&work.session_prefixes, next_gen, &work.title);
        if let Err(e) = self
            .ledger
            .lock_session_metadata("chatgpt", &resolved_chat_id)
            .map_err(|e| e.to_string())
            .and_then(|metadata| {
                self.owners
                    .rename_session_title(&self.ledger, &metadata, &ftitle, None, None)
            })
        {
            warnings.push(format!("front_rename_skipped: {e}"));
        }
        let cp = self.ledger.read_checkpoint(wid).ok().flatten();
        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "front_generation": next_gen,
                "front_chat_id": resolved_chat_id,
                "front_title": ftitle,
                "work_state": work.state,
                "tier": work.tier,
                "participants": work.participants,
                "checkpoint_md": cp,
                "warnings": warnings
            }),
            Recorded,
        )
    }

    fn op_work_migrate_account(&self, obj: &Map<String, Value>) -> LocalOutcome {
        let reject = |code: &str, detail: &str| (fail(code, detail), NoEffect);
        if let Err(e) = check_allowed_keys(
            obj,
            &[
                "action",
                "call_id",
                "work_id",
                "legacy_user_id",
                "native_account_id",
                "front_chat_id",
                "front_marker",
                "project_id",
                "expected_lead_generation",
                "lead_ref_id",
                "reason",
            ],
        ) {
            return reject("invalid_arguments", &e);
        }
        let token = |key: &str| {
            obj.get(key).and_then(Value::as_str).filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && !s.chars().any(|c| c.is_control() || c.is_whitespace())
            })
        };
        let Some(wid) = token("work_id").filter(|s| is_safe_work_id(s)) else {
            return reject("invalid_work_id", "valid work ID required");
        };
        let (Some(legacy), Some(native), Some(front), Some(marker), Some(reason)) = (
            token("legacy_user_id").filter(|s| s.starts_with("user-")),
            token("native_account_id"),
            token("front_chat_id"),
            obj.get("front_marker")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.len() <= 160 && !s.chars().any(char::is_control)),
            obj.get("reason")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && s.len() <= 1000),
        ) else {
            return reject(
                "invalid_arguments",
                "explicit old user, native account, exact Front/marker and reason required",
            );
        };
        if legacy == native {
            return reject(
                "invalid_arguments",
                "legacy user and native account must be distinct",
            );
        }
        let _lock = match self.ledger.lock_work(wid) {
            Ok(lock) => lock,
            Err(e) => return reject("ledger_lock_failed", &e.to_string()),
        };
        let mut work = match self.ledger.load_work_for_update(wid) {
            Ok(work) => work,
            Err(e) => return reject("work_not_found", &e.to_string()),
        };
        if work.account_id.as_deref() != Some(legacy)
            || work
                .account_user_id
                .as_deref()
                .is_some_and(|user| user != legacy)
            || work.front.latest_chat_id.as_deref() != Some(front)
            || obj.get("project_id").and_then(Value::as_str) != work.project_id.as_deref()
        {
            return reject(
                "legacy_account_authority_mismatch",
                "existing Work account, Front or project pin differs",
            );
        }
        if work.lead.is_some()
            && (obj.get("expected_lead_generation").is_none() || token("lead_ref_id").is_none())
        {
            return reject(
                "stale_lead_generation",
                "exact existing Lead generation and reference required",
            );
        }
        if let Err(e) = check_lead_fence(&work, obj, true) {
            return (e, NoEffect);
        }
        if work.state != "waiting_user"
            || work.wait_set.as_ref().is_some_and(|w| w.armed)
            || work.pending_lead.is_some()
            || !work.lead_effect_available()
            || work.lead_rollover.is_some()
            || work.lead_replay.is_some()
            || !work.pending_session_titles.is_empty()
            || work
                .lead
                .as_ref()
                .is_some_and(|l| l.registration_title.is_some())
            || work
                .participants
                .iter()
                .any(|p| !p.is_terminal() || p.registration_title.is_some())
            || work
                .pending_deliveries
                .iter()
                .any(|d| d.dispatch.is_some() || d.target == "lead")
        {
            return reject(
                "legacy_account_recovery_not_quiescent",
                "pause the original Work with no unresolved owner dispatch or armed wake",
            );
        }
        // A legacy user pin is only an old identity hint. A successful
        // migration requires the newly verified native account as well.
        let verify_account = || -> Result<(), String> {
            let status = self.owners.chatgpt_status()?;
            if status["auth_state"] != "authenticated"
                || status["pinned_send"] != true
                || status["account"]["id"] != legacy
                || status["account"]["account_id"] != native
            {
                return Err("native_account_identity_unconfirmed".into());
            }
            Ok(())
        };
        if let Err(e) = verify_account() {
            return reject("legacy_account_authority_unconfirmed", &e);
        }
        let front_read = match self.owners.chatgpt_read_chat_pinned(front, native, legacy) {
            Ok(value) => value,
            Err(e) => return reject("legacy_front_identity_unconfirmed", &e),
        };
        if !crate::owners::has_user_marker(&front_read, marker) {
            return reject(
                "legacy_front_marker_unconfirmed",
                "exact user-authored Front marker not found",
            );
        }
        if let Some(lead) = work.lead.as_ref().filter(|l| l.kind == "chatgpt") {
            if lead.selection.is_some() {
                return reject(
                    "legacy_account_authority_mismatch",
                    "legacy pin has conflicting admitted selection evidence",
                );
            }
            let chat = match self
                .owners
                .chatgpt_read_chat_pinned(&lead.ref_id, native, legacy)
            {
                Ok(value) => value,
                Err(e) => return reject("legacy_lead_identity_unconfirmed", &e),
            };
            if chat.get("gizmo_id") != Some(&json!(work.project_id))
                || !self
                    .owners
                    .chatgpt_observe(&lead.ref_id)
                    .is_ok_and(|o| o.ready_for_send && !o.generating)
            {
                return reject(
                    "legacy_lead_identity_unconfirmed",
                    "existing Lead project or idle state is unconfirmed",
                );
            }
        }
        if let Err(e) = verify_account() {
            return reject("legacy_account_authority_unconfirmed", &e);
        }
        if let Some(scope) = work.project_scope.as_deref() {
            let Some(project) = work.project_id.as_deref() else {
                return reject(
                    "legacy_project_identity_unconfirmed",
                    "existing project scope lacks a bound ID",
                );
            };
            // Existing project owner writes the canonical native-account
            // binding only for the exact existing project, never creates it.
            if let Err(e) = self.bind_project(
                scope,
                work.project_name.as_deref(),
                Some(project),
                Some((native, legacy)),
            ) {
                return (fail("legacy_project_binding_failed", e), Unresolved);
            }
        } else if let Some(project) = work.project_id.as_deref() {
            if let Err(e) = self
                .owners
                .chatgpt_read_project_pinned(project, native, legacy)
            {
                return reject("legacy_project_identity_unconfirmed", &e);
            }
        }
        if let Err(e) = verify_account() {
            return (
                fail("legacy_account_authority_unconfirmed", e),
                if work.project_scope.is_some() {
                    Unresolved
                } else {
                    NoEffect
                },
            );
        }
        let data = json!({"legacy_user_id":legacy,"native_account_id":native,
            "front_chat_id":front,"front_generation":work.front.generation,
            "project_id":work.project_id,"lead_ref_id":work.lead.as_ref().map(|l|&l.ref_id),
            "lead_generation":work.lead.as_ref().map(|l|l.generation),"reason":reason});
        let call_id = obj["call_id"].as_str().expect("validated call ID");
        let event = match self.ledger.append_event_if_absent(
            &mut work,
            &format!("account-migration:{call_id}"),
            "user.account_authority_migrated",
            "front",
            "Explicit legacy account pin migration",
            data.clone(),
        ) {
            Ok((event, _)) => event,
            Err(e) => return (fail("ledger_write_failed", e.to_string()), Unresolved),
        };
        if event.data != data || event.kind != "user.account_authority_migrated" {
            return (
                fail(
                    "orch_call_id_payload_conflict",
                    "different migration disposition already recorded",
                ),
                Unresolved,
            );
        }
        work.account_id = Some(native.to_owned());
        work.account_user_id = Some(legacy.to_owned());
        work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
        if let Err(e) = self.ledger.save_work(&work) {
            return (fail("ledger_write_failed", e.to_string()), Unresolved);
        }
        (
            json!({"state":"ok","work_id":wid,"work_state":work.state,"account_id":work.account_id,
            "front":work.front,"lead":work.lead_view(),"last_seq":work.last_seq,
            "selection_recovery_required":work.lead.as_ref().is_some_and(|l|l.kind=="chatgpt"&&!l.has_admitted_chatgpt_selection())}),
            Recorded,
        )
    }

    pub(super) fn op_work_update_scope(&self, obj: &Map<String, Value>) -> LocalOutcome {
        let Some(wid) = obj
            .get("work_id")
            .and_then(Value::as_str)
            .filter(|s| is_safe_work_id(s))
        else {
            return (
                fail("invalid_work_id", "valid work_id is required"),
                NoEffect,
            );
        };
        let _lock = match self.ledger.lock_work(wid) {
            Ok(l) => l,
            Err(e) => return (fail("ledger_lock_failed", e.to_string()), NoEffect),
        };
        let mut work = match self.ledger.load_work_for_update(wid) {
            Ok(w) => w,
            Err(e) => return (fail("work_not_found", e.to_string()), NoEffect),
        };
        if let Err(e) = check_lead_fence(&work, obj, true) {
            return (e, NoEffect);
        }
        match parse_session_prefixes(obj) {
            Ok(Some(prefixes)) => work.session_prefixes = prefixes,
            Ok(None) => {}
            Err(e) => return (fail("invalid_arguments", e), NoEffect),
        }
        if let Some(g) = obj
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            work.goal = g.to_owned();
        }
        if let Some(arr) = obj.get("completion_criteria").and_then(Value::as_array) {
            work.completion_criteria = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| truncate_chars(s.trim(), 300))
                .filter(|s| !s.is_empty())
                .take(20)
                .collect();
        }
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("scope updated by user");
        let cid = obj.get("call_id").and_then(Value::as_str).unwrap_or("upd");
        let scope_data = json!({
            "goal": work.goal,
            "completion_criteria": work.completion_criteria,
            "session_prefixes": work.session_prefixes
        });
        if let Err(error) = self.ledger.append_event_if_absent(
            &mut work,
            &format!("scope:{cid}"),
            "user.scope_updated",
            "front",
            reason,
            scope_data,
        ) {
            return (
                fail("ledger_event_write_failed", error.to_string()),
                Unresolved,
            );
        }
        if let Err(e) = self.ledger.save_work(&work) {
            return (fail("ledger_write_failed", e.to_string()), Unresolved);
        }
        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "goal": work.goal,
                "completion_criteria": work.completion_criteria,
                "last_seq": work.last_seq
            }),
            Recorded,
        )
    }

    pub(super) fn op_work_cancel(&self, obj: &Map<String, Value>) -> LocalOutcome {
        let Some(wid) = obj
            .get("work_id")
            .and_then(Value::as_str)
            .filter(|s| is_safe_work_id(s))
        else {
            return (
                fail("invalid_work_id", "valid work_id is required"),
                NoEffect,
            );
        };
        let _lock = match self.ledger.lock_work(wid) {
            Ok(l) => l,
            Err(e) => return (fail("ledger_lock_failed", e.to_string()), NoEffect),
        };
        let mut work = match self.ledger.load_work_for_update(wid) {
            Ok(w) => w,
            Err(e) => return (fail("work_not_found", e.to_string()), NoEffect),
        };
        if let Err(e) = check_lead_fence(&work, obj, true) {
            return (e, NoEffect);
        }
        if work.is_terminal() {
            return (fail("work_already_terminal", &work.state), NoEffect);
        }
        work.state = "cancelling".to_owned();
        if let Some(round) = work.lead_round.as_mut().filter(|r| r.unresolved()) {
            round.next_probe_at_unix = 0;
        }
        if let Some(ws) = work.wait_set.as_mut() {
            ws.armed = false;
        }
        let owned = work
            .lead_round
            .as_ref()
            .and_then(|round| match &round.purpose {
                LeadRoundPurpose::Wake { delivery_id } => Some(delivery_id.clone()),
                _ => None,
            });
        work.pending_deliveries.retain(|delivery| {
            delivery.notification_only_reason.is_some()
                || delivery.dispatch.is_some()
                || owned.as_deref() == Some(delivery.delivery_id.as_str())
        });
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("cancelled by user");
        if let Err(error) = self.ledger.append_event_if_absent(
            &mut work,
            "work:cancel_requested",
            "work.cancel_requested",
            "front",
            reason,
            json!({ "reason": reason }),
        ) {
            return (
                fail("ledger_event_write_failed", error.to_string()),
                Unresolved,
            );
        }
        if let Err(e) = self.ledger.save_work(&work) {
            return (fail("ledger_write_failed", e.to_string()), Unresolved);
        }
        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "work_state": work.state
            }),
            Recorded,
        )
    }
}
