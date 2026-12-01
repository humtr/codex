use super::*;

impl OrchMcpHandler {
    fn rename_session(
        &self,
        backend: &str,
        reference: &str,
        profile: Option<&str>,
        title: &str,
        call_id: &str,
    ) -> Result<(), String> {
        let owner = self
            .ledger
            .managed_title_work(backend, reference)
            .map_err(|e| e.to_string())?;
        if let Some(id) = owner {
            let _work_lock = self.ledger.lock_work(&id).map_err(|e| e.to_string())?;
            let mut work = self
                .ledger
                .load_work_for_update(&id)
                .map_err(|e| e.to_string())?;
            work.require_attached().map_err(str::to_owned)?;
            let owner = work
                .session_owner(backend, reference)
                .map_err(|e| e.to_string())?
                .filter(|role| role != "front")
                .ok_or("session_title_owner_changed")?;
            if self
                .ledger
                .session_claimed(&work, backend, reference, &owner, None)
                .map_err(|e| e.to_string())?
                || !work.manual_title_ready(backend, reference)
            {
                return Err("session_title_owner_unconfirmed".to_owned());
            }
            let binding = if backend == "codex" {
                Some(work.codex_session_binding(reference, profile)?.clone())
            } else {
                if work.account_id.is_none() || work.account_user_id.is_none() {
                    return Err("rename_identity_unconfirmed".to_owned());
                }
                None
            };
            // Project any admitted registration first; a pending launch is
            // not a title authority. Work lock serializes this with relay.
            self.ledger
                .project_session_registrations(&mut work)
                .map_err(|e| e.to_string())?;
            let metadata = self
                .ledger
                .lock_session_metadata(backend, reference)
                .map_err(|e| e.to_string())?;
            // The previous automatic or manual invocation must be positively
            // settled before superseding its desired name.
            self.owners
                .reconcile_title_metadata(&self.ledger, &metadata, Some(&mut work))?;
            // Local binding alone is not current authority to override a
            // registered title. Prove the exact original owner first;
            // the actual rename then rechecks the same bound scope.
            self.owners.confirm_title_target(
                backend,
                reference,
                work.chatgpt_scope(),
                binding.as_ref(),
            )?;
            self.ledger
                .supersede_session_title(&mut work, backend, reference, &owner, call_id, title)
                .map_err(|e| e.to_string())?;
            self.owners.rename_session_title(
                &self.ledger,
                &metadata,
                title,
                Some(work.chatgpt_scope()),
                binding.as_ref(),
            )
        } else {
            let metadata = self
                .ledger
                .lock_session_metadata(backend, reference)
                .map_err(|e| e.to_string())?;
            // A new admission could have committed during the first scan.
            // The shared reference lease prevents one during this RPC.
            if self
                .ledger
                .managed_title_work(backend, reference)
                .map_err(|e| e.to_string())?
                .is_some()
            {
                return Err("session_title_owner_changed".to_owned());
            }
            self.owners
                .reconcile_title_metadata(&self.ledger, &metadata, None)?;
            let binding = if backend == "codex" {
                Some(self.owners.admit_codex(profile, Some(reference))?)
            } else {
                None
            };
            self.owners
                .rename_session_title(&self.ledger, &metadata, title, None, binding.as_ref())
        }
    }

    /// Resolve managed history under Work -> reference lock ordering.
    /// The receipt's exact registration prevents a stale inventory lookup
    /// from consuming an automatic effect without its original Work.
    fn reconcile_session_metadata(
        &self,
        backend: &str,
        reference: &str,
    ) -> Result<Option<crate::ledger::MetadataAttempt>, String> {
        let owner = self
            .ledger
            .managed_title_work(backend, reference)
            .map_err(|e| e.to_string())?;
        if let Some(id) = owner {
            let _lock = self.ledger.lock_work(&id).map_err(|e| e.to_string())?;
            let mut work = self
                .ledger
                .load_work_for_update(&id)
                .map_err(|e| e.to_string())?;
            work.require_attached().map_err(str::to_owned)?;
            let lease = self
                .ledger
                .lock_session_metadata(backend, reference)
                .map_err(|e| e.to_string())?;
            self.owners
                .reconcile_title_metadata(&self.ledger, &lease, Some(&mut work))
        } else {
            let lease = self
                .ledger
                .lock_session_metadata(backend, reference)
                .map_err(|e| e.to_string())?;
            self.owners
                .reconcile_title_metadata(&self.ledger, &lease, None)
        }
    }

    pub(super) fn handle_call(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(e) = check_allowed_keys(obj, &["action", "arguments"]) {
            return fail("invalid_arguments", e);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return fail("invalid_arguments", "missing extension action");
        };
        if self.extensions.get(action).is_none() {
            return self.extensions.validation_error(action, "unknown_action");
        }
        let empty = Map::new();
        let ext_args = match obj.get("arguments") {
            None => &empty,
            Some(Value::Object(m)) => m,
            Some(_) => {
                return self
                    .extensions
                    .validation_error(action, "'arguments' must be a JSON object")
            }
        };
        match action {
            "detach_work" => {
                if let Err(error) = check_allowed_keys(
                    ext_args,
                    &[
                        "call_id",
                        "work_id",
                        "reason",
                        "expected_lead_generation",
                        "lead_ref_id",
                    ],
                ) {
                    return self.extensions.validation_error(action, &error);
                }
                let Some(wid) = ext_args
                    .get("work_id")
                    .and_then(Value::as_str)
                    .filter(|id| is_safe_work_id(id))
                else {
                    return self
                        .extensions
                        .validation_error(action, "valid work_id required");
                };
                let Some(reason) =
                    ext_args
                        .get("reason")
                        .and_then(Value::as_str)
                        .filter(|reason| {
                            !reason.trim().is_empty()
                                && reason.len() <= 2000
                                && !reason.contains('\0')
                        })
                else {
                    return self
                        .extensions
                        .validation_error(action, "reason (1..=2000 bytes, no NUL) required");
                };
                self.with_call_id_receipt(
                    &Value::Object(ext_args.clone()),
                    "orch_call:detach_work",
                    || {
                        use LocalDisposition::{NoEffect, Recorded, Unresolved};
                        let _lock = match self.ledger.lock_work(wid) {
                            Ok(lock) => lock,
                            Err(error) => {
                                return (fail("ledger_lock_failed", error.to_string()), NoEffect)
                            }
                        };
                        // Do not require remote or historical projection recovery
                        // to revoke local authority over an intact Work snapshot.
                        let mut work = match self.ledger.load_work(wid) {
                            Ok(work) => work,
                            Err(error) => {
                                return (fail("work_not_found", error.to_string()), NoEffect)
                            }
                        };
                        if let Err(error) = check_lead_fence(&work, ext_args, true) {
                            return (error, NoEffect);
                        }
                        let call_id = ext_args["call_id"]
                            .as_str()
                            .expect("validated receipt identity");
                        if let Err(error) = work.detach(call_id, reason) {
                            return (fail(error, &work.state), NoEffect);
                        }
                        if let Err(error) = self.ledger.commit_detachment(&mut work) {
                            return (
                                fail("work_detachment_commit_failed", error.to_string()),
                                Unresolved,
                            );
                        }
                        (
                            json!({"state":"ok", "work_id":wid, "work_state":work.state,
                        "local_scheduling_revoked":true, "remote_settlement_claimed":false,
                        "original_claims_retained":true, "detachment":work.detachment}),
                            Recorded,
                        )
                    },
                )
            }
            "operation_status" => {
                let id = ext_args
                    .get("operation_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                crate::requests::Requests::open(&self.ledger)
                    .and_then(|requests| requests.status(id))
                    .unwrap_or_else(|error| fail("operation_status_failed", error.to_string()))
            }
            "relay_status" => {
                let works = match self.ledger.list_works() {
                    Ok(works) => works,
                    Err(err) => return fail("ledger_read_failed", err.to_string()),
                };
                let active = works.iter().filter(|w| !w.is_terminal()).count();
                let active_chatgpt: usize = works
                    .iter()
                    .map(|w| {
                        w.participants
                            .iter()
                            .filter(|p| !p.is_terminal() && p.backend == "chatgpt")
                            .count()
                    })
                    .sum();
                let pending: usize = works
                    .iter()
                    .filter(|w| !w.is_detached())
                    .map(|w| w.pending_deliveries.len())
                    .sum();
                let detached = works.iter().filter(|w| w.is_detached()).count();
                let health = crate::wake::request(false).unwrap_or(Value::Null);
                json!({
                    "state": "ok",
                    "state_root": self.ledger.root().display().to_string(),
                    "total_works": works.len(),
                    "active_works": active,
                    "detached_works": detached,
                    "active_chatgpt_workers": active_chatgpt,
                    "max_concurrent_chatgpt": self.owners.max_concurrent_chatgpt(),
                    "pending_deliveries": pending,
                    "relay_reachable": health["ok"] == true,
                    "chatgpt_cooldown_remaining_secs": health["chatgpt_cooldown_remaining_secs"],
                    "rate_limit_hits": health["rate_limit_hits"],
                    "remote_chatgpt_calls": health["remote_chatgpt_calls"],
                    "local_observe_calls": health["local_observe_calls"]
                })
            }
            "reconcile_delivery" => {
                if crate::wake::request(true)
                    .is_some_and(|response| response["state"] == "accepted")
                {
                    json!({"state":"accepted"})
                } else {
                    fail("relay_unreachable", "Relay wake was not accepted")
                }
            }
            "budget_extend" => {
                let Some(wid) = ext_args
                    .get("work_id")
                    .and_then(Value::as_str)
                    .filter(|s| is_safe_work_id(s))
                else {
                    return self
                        .extensions
                        .validation_error(action, "valid work_id required");
                };
                let _lock = match self.ledger.lock_work(wid) {
                    Ok(l) => l,
                    Err(e) => return fail("ledger_lock_failed", e.to_string()),
                };
                let mut work = match self.ledger.load_work_for_update(wid) {
                    Ok(w) => w,
                    Err(e) => return fail("work_not_found", e.to_string()),
                };
                if let Err(e) = check_lead_fence(&work, ext_args, true) {
                    return e;
                }
                if work.has_failed_fixed_verifier()
                    && (work.state == "waiting_user"
                        || (work.state == "failed_verification"
                            && ext_args.contains_key("failed_verification_challenge")))
                {
                    return fail(
                        "fixed_verification_step_failed",
                        "A failed fixed verification step cannot be reopened or replaced",
                    );
                }
                if let Some(value) = ext_args.get("failed_verification_challenge") {
                    let Some(challenge) =
                        value.as_str().filter(|s| !s.is_empty() && s.len() <= 128)
                    else {
                        return self.extensions.validation_error(
                            action,
                            "valid failed_verification_challenge required",
                        );
                    };
                    if work.state == "failed_verification"
                        && work.verification_dispositions.is_empty()
                    {
                        match self.ledger.legacy_verification_disposition(&work) {
                            Ok(Some(legacy)) if legacy == challenge => {
                                work.verification_dispositions.push(legacy);
                            }
                            Ok(_) => (),
                            Err(error) => return fail("ledger_read_failed", error.to_string()),
                        }
                    }
                    if work.state != "failed_verification"
                        || work.verification_dispositions.last().map(String::as_str)
                            != Some(challenge)
                        || !work.latest_final_verifiers().any(|p| {
                            p.verification.as_ref().is_some_and(|v| {
                                v.challenge == challenge && v.verdict == Some(Verdict::Fail)
                            })
                        })
                    {
                        return fail(
                            "verification_recovery_not_current",
                            "Exact disposed failed verification required",
                        );
                    }
                    work.state = "running".to_owned();
                }
                if let Some(add_w) = ext_args.get("add_wakeups").and_then(Value::as_u64) {
                    work.budget.max_wakeups = work
                        .budget
                        .max_wakeups
                        .saturating_add(add_w.clamp(1, 100) as u32);
                }
                if let Some(add_s) = ext_args.get("add_wall_secs").and_then(Value::as_u64) {
                    work.budget.max_wall_secs = work
                        .budget
                        .max_wall_secs
                        .saturating_add(add_s.clamp(60, 86_400));
                }
                if let Some(mc) = ext_args
                    .get("max_concurrent_workers")
                    .and_then(Value::as_u64)
                {
                    work.budget.max_concurrent_workers = mc.clamp(1, 16) as u32;
                }
                if work.state == "waiting_user" {
                    work.state = "running".to_owned();
                }
                work.updated_at_unix = now_unix();
                if let Err(e) = self.ledger.save_work(&work) {
                    return fail("ledger_write_failed", e.to_string());
                }
                json!({
                    "state": "ok",
                    "work_id": work.work_id,
                    "work_state": work.state,
                    "budget": work.budget
                })
            }
            "rename_session" => {
                let Some(backend) = ext_args
                    .get("backend")
                    .and_then(Value::as_str)
                    .filter(|b| matches!(*b, "chatgpt" | "codex"))
                else {
                    return self
                        .extensions
                        .validation_error(action, "backend must be chatgpt|codex");
                };
                let Some(ref_id) = ext_args
                    .get("ref_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
                    })
                else {
                    return self.extensions.validation_error(action, "ref_id required");
                };
                if ext_args.get("reconcile_only").and_then(Value::as_bool) == Some(true) {
                    if ext_args.contains_key("title")
                        || ext_args.contains_key("profile")
                        || validate_call_id(args.get("arguments").unwrap_or(&Value::Null)).is_err()
                    {
                        return self.extensions.validation_error(
                            action,
                            "reconcile_only requires call_id and cannot change title or route",
                        );
                    }
                    let result = self.reconcile_session_metadata(backend, ref_id);
                    return match result {
                        Ok(Some(attempt)) => {
                            let outcome = attempt.terminal.expect("terminal metadata").outcome;
                            json!({"state":"ok","backend":backend,"ref_id":ref_id,"attempt_id":attempt.attempt_id,"original_title":attempt.title,"original_disposition":if outcome.is_ok(){"verified"}else{"settled_error"},"original_error":outcome.err()})
                        }
                        Ok(None) => {
                            json!({"state":"ok","backend":backend,"ref_id":ref_id,"original_disposition":"no_pending_attempt"})
                        }
                        Err(error) => fail("rename_reconciliation_required", error),
                    };
                }
                let Some(title) = ext_args.get("title").and_then(Value::as_str).filter(|s| {
                    !s.trim().is_empty() && s.len() <= 180 && !s.chars().any(char::is_control)
                }) else {
                    return self
                        .extensions
                        .validation_error(action, "title (1..=180) required");
                };
                let call_id = match validate_call_id(args.get("arguments").unwrap_or(&Value::Null))
                {
                    Ok(id) => id,
                    Err(_) => {
                        return self
                            .extensions
                            .validation_error(action, "valid call_id required")
                    }
                };
                let res = self.rename_session(
                    backend,
                    ref_id,
                    ext_args.get("profile").and_then(Value::as_str),
                    title.trim(),
                    call_id,
                );
                match res {
                    Ok(()) => {
                        json!({ "state": "ok", "backend": backend, "ref_id": ref_id, "title": title.trim() })
                    }
                    Err(e) => fail("rename_failed", e),
                }
            }
            "lead_rollover" => {
                let Some(wid) = ext_args
                    .get("work_id")
                    .and_then(Value::as_str)
                    .filter(|s| is_safe_work_id(s))
                else {
                    return self
                        .extensions
                        .validation_error(action, "valid work_id required");
                };
                let _lock = match self.ledger.lock_work(wid) {
                    Ok(l) => l,
                    Err(e) => return fail("ledger_lock_failed", e.to_string()),
                };
                let mut work = match self.ledger.load_work_for_update(wid) {
                    Ok(w) => w,
                    Err(e) => return fail("work_not_found", e.to_string()),
                };
                if let Err(e) = check_lead_fence(&work, ext_args, true) {
                    return e;
                }
                if !work.can_start() {
                    return fail("work_already_terminal", &work.state);
                }
                let current_kind = work
                    .lead
                    .as_ref()
                    .map(|l| l.kind.as_str())
                    .unwrap_or("chatgpt");
                let next_kind = ext_args
                    .get("lead_kind")
                    .and_then(Value::as_str)
                    .unwrap_or(current_kind)
                    .to_owned();
                let reason = ext_args
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("manual rollover");
                let mut intent = crate::ledger::LeadRollover::new(&next_kind, reason);
                let text = |key: &str| {
                    ext_args
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(ToOwned::to_owned)
                };
                intent.model = text("lead_model");
                intent.reasoning_effort = text("lead_reasoning_effort");
                if next_kind == "codex" {
                    intent.profile = text("lead_profile");
                    intent.model_provider = text("lead_model_provider");
                }
                let rollover = crate::rollover::Rollover::new(&self.ledger, &self.owners);
                match rollover.start(
                    &mut work,
                    intent,
                    ext_args.get("checkpoint_md").and_then(Value::as_str),
                ) {
                    Ok(done) => json!({"state":if done {"ok"}else{"pending"},"work_id":wid,
                        "lead":work.lead_view(),"rollover":work.work_view()["lead_rollover"],
                        "warnings":if next_kind=="chatgpt" {vec![crate::owners::PICKER_WARNING]}else{vec![]}}),
                    Err(e) => {
                        let code = match e.as_str() {
                            "pinned_account_required"
                            | "pinned_user_required"
                            | "pinned_user_mismatch"
                            | "chatgpt_pinned_send_unavailable"
                            | "pinned_account_mismatch"
                            | "pinned_project_required"
                            | "pinned_project_mismatch"
                            | "lead_replay_in_progress"
                            | "lead_rollover_selection_conflict"
                            | "work_unavailable"
                            | "model_authority_generation_mismatch"
                            | "model_authority_unconfirmed"
                            | "model_authority_account_unconfirmed"
                            | "model_authority_changed"
                            | "model_selection_unconfirmed"
                            | "managed_send_required"
                            | "managed_selection_unverified"
                            | "managed_selection_unsupported"
                            | crate::owners::PICKER_UNVERIFIED => e.as_str(),
                            _ if crate::owners::CodexPreEffect::parse(&e).is_some() => {
                                crate::owners::CodexPreEffect::parse(&e)
                                    .expect("positive refusal")
                                    .code()
                            }
                            _ if e.starts_with("codex_selection_unconfirmed: ") => {
                                "codex_selection_unconfirmed"
                            }
                            _ => "lead_rollover_failed",
                        };
                        fail(code, &e)
                    }
                }
            }
            _ => self.extensions.validation_error(action, "unknown_action"),
        }
    }
}
