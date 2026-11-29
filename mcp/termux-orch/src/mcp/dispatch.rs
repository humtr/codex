use super::*;
use LocalDisposition::{NoEffect, Recorded, Unresolved};

fn participant_disposition(
    work: &WorkRecord,
    position: usize,
    code: &str,
    detail: impl Into<String>,
    disposition: LocalDisposition,
) -> LocalOutcome {
    let mut outcome = fail(code, detail);
    outcome["work_id"] = json!(work.work_id);
    outcome["participant"] = json!(work.participants[position]);
    (outcome, disposition)
}

impl OrchMcpHandler {
    pub(super) fn handle_dispatch(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(e) = check_allowed_keys(obj, DISPATCH_ALLOWED_KEYS) {
            return fail("invalid_arguments", e);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return fail("invalid_arguments", "missing action");
        };
        self.with_call_id_receipt(args, &format!("orch_dispatch:{action}"), || match action {
            "register_worker" => self.op_register_participant(obj, "worker"),
            "register_verifier" => self.op_register_participant(obj, "verifier"),
            "wait_set" => self.op_wait_set(obj),
            "wait_clear" => self.op_wait_clear(obj),
            other => (
                fail("invalid_arguments", format!("unsupported action '{other}'")),
                NoEffect,
            ),
        })
    }

    pub(super) fn op_register_participant(
        &self,
        obj: &Map<String, Value>,
        role: &str,
    ) -> LocalOutcome {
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
        let Some(backend) = obj
            .get("backend")
            .and_then(Value::as_str)
            .filter(|b| matches!(*b, "codex" | "chatgpt" | "shell"))
        else {
            return (
                fail("invalid_arguments", "'backend' must be codex|chatgpt|shell"),
                NoEffect,
            );
        };
        let slug = obj
            .get("slug")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(if role == "verifier" { "verify" } else { "task" });
        let task_summary = obj
            .get("task_summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("scoped subtask");
        let mut profile = obj
            .get("profile")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let owner_scope = obj
            .get("owner_scope")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let call_id = obj
            .get("call_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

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
        if !work.can_start() {
            return (
                fail(
                    "work_already_terminal",
                    format!("work '{wid}' is already {}", work.state),
                ),
                NoEffect,
            );
        }
        if let Some(position) = work.participants.iter().position(|p| p.call_id == call_id) {
            return participant_disposition(
                &work,
                position,
                "participant_call_already_registered",
                "Use the original participant",
                Unresolved,
            );
        }
        if work
            .wait_set
            .as_ref()
            .is_some_and(|ws| ws.armed && ws.then_verify_shell.is_some())
        {
            return (
                fail(
                    "continuation_armed",
                    "The fixed continuation owns this Work",
                ),
                NoEffect,
            );
        }
        if role == "worker" && work.active_worker_count() >= work.budget.max_concurrent_workers {
            return (
                fail(
                    "max_concurrent_workers_reached",
                    format!(
                        "active worker ceiling ({}) reached",
                        work.budget.max_concurrent_workers
                    ),
                ),
                NoEffect,
            );
        }

        let index = work.next_role_index(role);
        let tag = if role == "verifier" { "V" } else { "W" };
        let participant_id = format!("{tag}{index}");
        let mut session_title =
            format_participant_title(&work.session_prefixes, role, index, slug, task_summary);
        let reused = if let Some(id) = obj.get("reuse_verifier") {
            if role != "verifier"
                || backend == "shell"
                || obj.contains_key("ref_id")
                || ["model", "model_provider", "reasoning_effort"]
                    .iter()
                    .any(|k| obj.contains_key(*k))
            {
                return (fail("invalid_verifier_reuse", "Reuse requires an independent model verifier and preserves its selection; no ref_id or selection override"), NoEffect);
            }
            let Some(previous) = work
                .participants
                .iter()
                .find(|p| {
                    Some(p.participant_id.as_str()) == id.as_str()
                        && p.role == "verifier"
                        && p.backend == backend
                        && p.state == "completed"
                        && p.dispatch_id.is_some()
                        && p.verification.as_ref().is_some_and(|v| v.verdict.is_some())
                        && !p.ref_id.is_empty()
                })
                .cloned()
            else {
                return (
                    fail(
                        "invalid_verifier_reuse",
                        "Exact settled managed verifier required",
                    ),
                    NoEffect,
                );
            };
            if profile
                .as_ref()
                .is_some_and(|p| Some(p) != previous.profile.as_ref())
                || work.participants.iter().any(|p| {
                    p.session_id() == previous.session_id()
                        && (p.index > previous.index || !p.is_terminal())
                })
                || self
                    .ledger
                    .session_claimed(
                        &work,
                        backend,
                        &previous.ref_id,
                        &participant_id,
                        Some(previous.session_id()),
                    )
                    .unwrap_or(true)
            {
                return (
                    fail(
                        "invalid_verifier_reuse",
                        "Conflicting session claim, profile or later assignment",
                    ),
                    NoEffect,
                );
            }
            let event_id = format!("registered:{}:{}", previous.session_id(), previous.ref_id);
            let registration = match self.ledger.read_committed_event(&work, &event_id) {
                Ok(Some(event))
                    if event.kind == "verifier.registered"
                        && event.actor == previous.session_id() =>
                {
                    serde_json::from_value::<crate::ledger::SessionRegistration>(event.data).ok()
                }
                _ => None,
            };
            let origin = work.participants.iter().find(|p| {
                p.participant_id == previous.session_id()
                    && p.role == "verifier"
                    && p.session_origin.is_none()
            });
            let Some(registration) = registration.filter(|r| {
                r.participant_id == previous.session_id()
                    && r.session_origin.is_none()
                    && r.backend == backend
                    && r.ref_id == previous.ref_id
                    && r.profile == previous.profile
                    && r.codex_binding == previous.codex_binding
                    && origin.is_some_and(|p| {
                        p.dispatch_id.is_some()
                            && p.dispatch_id == r.dispatch_id
                            && p.ref_id == r.ref_id
                            && p.backend == r.backend
                            && p.profile == r.profile
                            && p.codex_binding == r.codex_binding
                    })
                    && r.account_id == work.account_id
                    && r.project_id == work.project_id
                    && (backend != "chatgpt"
                        || (r.account_user_id.is_some()
                            && r.account_user_id == work.account_user_id))
                    && !r.session_title.is_empty()
            }) else {
                return (
                    fail(
                        "invalid_verifier_reuse",
                        "Original session registration unconfirmed",
                    ),
                    NoEffect,
                );
            };
            session_title = registration.session_title;
            profile = previous.profile.clone();
            Some(previous)
        } else {
            None
        };
        let review_scope = if let Some(value) = obj.get("review_scope") {
            if role != "verifier" || backend == "shell" || obj.contains_key("ref_id") {
                return (
                    fail(
                        "invalid_review_scope",
                        "Scoped review requires a newly dispatched model verifier",
                    ),
                    NoEffect,
                );
            }
            let mut scope =
                match serde_json::from_value::<crate::ledger::ReviewScope>(value.clone()) {
                    Ok(scope) => scope,
                    Err(e) => return (fail("invalid_review_scope", e.to_string()), NoEffect),
                };
            if scope.participants.len() > 32 {
                return (
                    fail("invalid_review_scope", "At most 32 settled Worker IDs"),
                    NoEffect,
                );
            }
            scope.participants.sort();
            if scope.participants.windows(2).any(|ids| ids[0] == ids[1])
                || scope.participants.iter().any(|id| {
                    !work
                        .participants
                        .iter()
                        .any(|p| p.participant_id == *id && p.role == "worker" && p.is_terminal())
                })
            {
                return (
                    fail(
                        "invalid_review_scope",
                        "Distinct settled Worker IDs required",
                    ),
                    NoEffect,
                );
            }
            scope.workspace = match crate::workspace::root(&scope.workspace) {
                Ok(root) => root,
                Err(e) => return (fail("invalid_review_scope", e), NoEffect),
            };
            Some(scope)
        } else {
            None
        };
        let mut final_workspace = None;
        if role == "verifier"
            && review_scope.is_none()
            && backend != "shell"
            && !obj.contains_key("ref_id")
        {
            if let Some(cwd) = obj.get("cwd").and_then(Value::as_str) {
                let workspace = match crate::workspace::root(std::path::Path::new(cwd)) {
                    Ok(root) => root,
                    Err(e) => return (fail("invalid_workspace", e), NoEffect),
                };
                if work
                    .review_cwd
                    .as_ref()
                    .is_some_and(|root| root != &workspace)
                {
                    return (
                        fail(
                            "review_workspace_conflict",
                            "Final verification already owns a different workspace",
                        ),
                        NoEffect,
                    );
                }
                final_workspace = Some(workspace);
            }
        }
        let subject = if role == "verifier" {
            if let Some(workspace) = &final_workspace {
                let mut subject_work = work.clone();
                subject_work.review_cwd = Some(workspace.clone());
                subject_work.verification_subject()
            } else {
                review_scope.as_ref().map_or_else(
                    || work.verification_subject(),
                    |scope| self.ledger.scoped_review_subject(&work, scope),
                )
            }
        } else {
            String::new()
        };
        if review_scope.is_some() && !WorkRecord::verification_subject_available(&subject) {
            return (
                fail(
                    "review_subject_unavailable",
                    "Exact Git workspace evidence required",
                ),
                NoEffect,
            );
        }
        let verification = (role == "verifier").then(|| Verification {
            scope: review_scope.clone(),
            subject,
            challenge: generate_id("verify"),
            verdict: None,
            settled_subject: None,
            evidence: Vec::new(),
            blocking_issues: vec![],
        });

        let existing = obj
            .get("ref_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if existing.is_none() {
            match crate::relay::pause_if_budget_exhausted(
                &self.ledger,
                &mut work,
                now_unix(),
                false,
            ) {
                Ok(false) => (),
                Ok(true) => {
                    return (
                        fail("budget_exhausted", "Work wall budget exhausted"),
                        Recorded,
                    )
                }
                Err(error) => return (fail("ledger_write_failed", error), Unresolved),
            }
        }
        let shell_command = obj.get("command").and_then(Value::as_str);
        let prompt = obj.get("prompt").and_then(Value::as_str);
        let isolation = match obj
            .get("isolation")
            .cloned()
            .map(serde_json::from_value::<Isolation>)
            .transpose()
        {
            Ok(Some(value)) => value,
            Ok(None) if obj.get("read_only").and_then(Value::as_bool) == Some(true) => {
                Isolation::Readonly
            }
            Ok(None) => Isolation::SharedSerial,
            Err(error) => return (fail("invalid_arguments", error.to_string()), NoEffect),
        };
        let write_paths = match obj
            .get("write_paths")
            .cloned()
            .map(serde_json::from_value::<Vec<String>>)
            .transpose()
        {
            Ok(paths) => paths.unwrap_or_default(),
            Err(error) => return (fail("invalid_arguments", error.to_string()), NoEffect),
        };
        if let Err(error) = crate::workspace::validate_paths(&write_paths) {
            return (fail("invalid_arguments", error), NoEffect);
        }
        if (review_scope.is_some() || reused.is_some())
            && (isolation != Isolation::Readonly || !write_paths.is_empty())
        {
            return (
                fail(
                    "invalid_review_scope",
                    "Scoped model review must declare read-only isolation",
                ),
                NoEffect,
            );
        }
        if isolation == Isolation::Readonly && !write_paths.is_empty() {
            return (
                fail(
                    "invalid_arguments",
                    "readonly workers cannot declare write_paths",
                ),
                NoEffect,
            );
        }
        if existing.is_some_and(|id| {
            self.ledger
                .session_claimed(&work, backend, id, &participant_id, None)
                .unwrap_or(true)
        }) {
            return (fail("session_binding_conflict", "Session already belongs to a Work role or assignment; use explicit verifier reuse"),NoEffect);
        }
        let cwd = obj.get("cwd").and_then(Value::as_str);
        let scope = if role == "worker" && existing.is_none() && isolation != Isolation::Readonly {
            match cwd
                .map(|path| crate::workspace::root(std::path::Path::new(path)))
                .transpose()
            {
                Ok(scope) => scope,
                Err(error) => return (fail("invalid_workspace", error), NoEffect),
            }
        } else {
            None
        };
        let _workspace_lock = if scope.is_some() {
            match self.ledger.lock_writers() {
                Ok(lease) => Some(lease),
                Err(error) => return (fail("workspace_lock_failed", error.to_string()), NoEffect),
            }
        } else {
            None
        };
        let (write_workspace, worktree) = if isolation == Isolation::Worktree {
            let Some(repo) = scope
                .as_deref()
                .filter(|path| same_workspace_root(cwd, path))
            else {
                return (
                    fail(
                        "invalid_workspace",
                        "worktree requires a new worker at the repository root",
                    ),
                    NoEffect,
                );
            };
            if backend == "chatgpt" || write_paths.is_empty() {
                return (
                    fail(
                        "invalid_workspace",
                        "worktree requires shell or Codex and declared write_paths",
                    ),
                    NoEffect,
                );
            }
            if work.participants.iter().any(|p| {
                !p.is_terminal()
                    && p.worktree.as_ref().is_some_and(|tree| tree.repo == repo)
                    && p.write_paths.iter().any(|path| {
                        write_paths
                            .iter()
                            .any(|other| crate::workspace::overlaps(path, other))
                    })
            }) {
                return (
                    fail(
                        "worker_workspace_busy",
                        "An active isolated worker already owns those paths",
                    ),
                    NoEffect,
                );
            }
            match crate::workspace::WorkerTree::plan(&self.ledger, wid, &participant_id, repo) {
                Ok(tree) => (None, Some(tree)),
                Err(error) => return (fail("invalid_workspace", error), NoEffect),
            }
        } else {
            if let Some(path) = &scope {
                match self.ledger.writer_busy(path) {
                    Ok(false) => (),
                    Ok(true) => {
                        return (
                            fail(
                                "worker_workspace_busy",
                                "An active worker owns this workspace",
                            ),
                            NoEffect,
                        )
                    }
                    Err(error) => {
                        return (fail("workspace_read_failed", error.to_string()), NoEffect)
                    }
                }
            }
            (scope, None)
        };
        if shell_command.is_some() && backend != "shell" {
            return (
                fail("invalid_arguments", "command requires backend=shell"),
                NoEffect,
            );
        }
        if backend == "shell"
            && shell_command
                .or(prompt)
                .is_some_and(|c| c.trim().is_empty() || c.len() > 65536 || c.contains('\0'))
        {
            return (fail("invalid_arguments", "invalid shell command"), NoEffect);
        }
        if backend == "shell"
            && [existing, shell_command, prompt]
                .into_iter()
                .flatten()
                .count()
                != 1
        {
            return (
                fail(
                    "invalid_arguments",
                    "shell worker requires exactly one of ref_id, command, or prompt",
                ),
                NoEffect,
            );
        }
        let ref_id = if backend == "shell" {
            let receipt_id = existing.unwrap_or(&participant_id);
            if let Some(existing) = existing {
                if let Err(e) = crate::shell_job::ShellJob::new(&self.ledger, wid, existing)
                    .and_then(|job| job.validate_attach())
                {
                    return (fail("invalid_shell_receipt", e.to_string()), NoEffect);
                }
            }
            receipt_id.to_owned()
        } else {
            reused
                .as_ref()
                .map(|p| p.ref_id.clone())
                .unwrap_or_else(|| existing.unwrap_or_default().to_owned())
        };
        let launch = backend != "shell" && existing.is_none();
        if launch && prompt.is_none_or(|p| p.trim().is_empty()) {
            return (
                fail("invalid_arguments", "provide a prompt or existing ref_id"),
                NoEffect,
            );
        }
        if backend == "chatgpt" && (work.account_id.is_none() || work.account_user_id.is_none()) {
            return (
                fail(
                    "pinned_account_required",
                    "Work has no complete ChatGPT account and user pin",
                ),
                NoEffect,
            );
        }
        if launch && backend == "chatgpt" {
            let cooldown = self.owners.chatgpt_cooldown_remaining_secs();
            if cooldown > 0 {
                return (
                    fail(
                        "chatgpt_rate_limited",
                        format!("ChatGPT owner is in 429 cooldown for {cooldown}s; retry after cooldown"),
                    ),
                    NoEffect,
                );
            }
            let cap = self.owners.max_concurrent_chatgpt();
            let works = match self.ledger.list_works() {
                Ok(works) => works,
                Err(error) => return (fail("ledger_read_failed", error.to_string()), NoEffect),
            };
            let active_chatgpt: usize = works
                .iter()
                .filter(|w| !w.is_terminal() && w.account_id == work.account_id)
                .map(|w| {
                    w.participants
                        .iter()
                        .filter(|p| !p.is_terminal() && p.backend == "chatgpt")
                        .count()
                })
                .sum();
            if active_chatgpt >= cap {
                return (
                    fail(
                        "chatgpt_concurrency_limit",
                        format!(
                            "active ChatGPT participants for this account ({active_chatgpt}) reached cap ({cap}); wait for a participant to settle or set ORCH_MAX_CONCURRENT_CHATGPT"
                        ),
                    ),
                    NoEffect,
                );
            }
        }
        let codex_binding = if let Some(previous) = &reused {
            if let Err(error) = self.owners.confirm_verifier_reuse(&work, previous) {
                return (fail("verifier_reuse_unconfirmed", error), NoEffect);
            }
            previous.codex_binding.clone()
        } else if let Some(existing) = existing.filter(|_| backend != "shell") {
            if let Err(error) = self.reconcile_title_claim(backend, existing) {
                return (fail("session_binding_conflict", error), NoEffect);
            }
            match self
                .owners
                .confirm_session(&work, backend, existing, profile.as_deref())
            {
                Ok(binding) => binding,
                Err(error) => return (fail("session_binding_unconfirmed", error), NoEffect),
            }
        } else if launch && backend == "codex" {
            match self.owners.admit_codex(profile.as_deref(), None) {
                Ok(binding) => Some(binding),
                Err(error) => return (fail("codex_preflight_failed", error), NoEffect),
            }
        } else {
            None
        };
        let now = now_unix();
        if existing.is_none() {
            match crate::relay::pause_if_budget_exhausted(&self.ledger, &mut work, now, false) {
                Ok(false) => (),
                Ok(true) => {
                    return (
                        fail("budget_exhausted", "Work wall budget exhausted"),
                        Recorded,
                    )
                }
                Err(error) => return (fail("ledger_write_failed", error), Unresolved),
            }
        }
        let mut participant = Participant {
            original_codex_completion: None,
            next_remote_observe_unix: 0,
            session_origin: reused.as_ref().map(|p| p.session_id().to_owned()),
            registration_title: Some(session_title.clone()),
            extra: Default::default(),
            participant_id: participant_id.clone(),
            index,
            role: role.to_owned(),
            backend: backend.to_owned(),
            ref_id,
            turn_id: None,
            profile,
            codex_binding,
            model: (launch && matches!(backend, "chatgpt" | "codex"))
                .then(|| {
                    obj.get("model")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .flatten(),
            model_provider: if launch && backend == "codex" {
                obj.get("model_provider")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            } else {
                None
            },
            reasoning_effort: (launch && matches!(backend, "chatgpt" | "codex"))
                .then(|| {
                    obj.get("reasoning_effort")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .flatten(),
            selection: reused.as_ref().and_then(|p| p.selection.clone()),
            slug: slug.to_owned(),
            task_summary: task_summary.to_owned(),
            owner_scope,
            write_workspace,
            step_id: None,
            worktree,
            changed_paths: Vec::new(),
            write_paths,
            call_id,
            dispatch_id: launch.then(|| generate_id("dispatch")),
            state: if existing.is_none() {
                "starting"
            } else {
                "running"
            }
            .to_owned(),
            result_summary: None,
            verification,
            created_at_unix: now,
            updated_at_unix: now,
        };
        let position = work.participants.len();
        if participant.worktree.is_some() {
            work.verification_policy = VerificationPolicy::IndependentReview;
        }
        if let Some(workspace) = final_workspace {
            work.review_cwd = Some(workspace);
        }
        if review_scope.is_some() || reused.is_some() || participant.codex_binding.is_some() {
            work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
        }
        work.participants.push(participant.clone());
        if let Err(error) = self.ledger.save_work(&work) {
            return participant_disposition(
                &work,
                position,
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    "session_binding_conflict"
                } else {
                    "ledger_write_failed"
                },
                error.to_string(),
                Unresolved,
            );
        }
        if let Some(tree) = &participant.worktree {
            if let Err(error) = tree.prepare() {
                if let Err(e) = crate::relay::settle_participant(
                    &self.ledger,
                    &mut work,
                    position,
                    "failed",
                    &error,
                    None,
                ) {
                    return participant_disposition(
                        &work,
                        position,
                        "participant_settlement_pending",
                        e,
                        Unresolved,
                    );
                }
                return participant_disposition(
                    &work,
                    position,
                    "worktree_prepare_failed",
                    error,
                    Recorded,
                );
            }
        }
        drop(_workspace_lock);
        let cwd = participant
            .worktree
            .as_ref()
            .and_then(|tree| tree.path.to_str())
            .or(cwd);
        // The prepared reservation is durable, but no owner effect has
        // been attempted. Check the same wall budget after slow preparation.
        if existing.is_none() {
            if let Err(error) = self.admit_prepared_execution(&mut work, position) {
                return error;
            }
            participant.state = if launch { "dispatching" } else { "running" }.to_owned();
            work.participants[position] = participant.clone();
            if let Err(error) = self.ledger.save_work(&work) {
                return participant_disposition(
                    &work,
                    position,
                    "ledger_write_failed",
                    error.to_string(),
                    Unresolved,
                );
            }
        }
        if let Some(id) = &participant.dispatch_id {
            let mut text = format!(
                "[ORCH_DISPATCH {id}]\n{}",
                prompt.unwrap_or_default().trim()
            );
            if let Some(verification) = &participant.verification {
                if let Some(scope) = &verification.scope {
                    text.push_str(&format!(
                        "\n\nAdvisory review of exact subject {}. Scope: {}. Review the source, contracts, call paths and actual receipts; do not modify them. A negative verdict requests repair, not final Work failure.",
                        verification.subject, json!(scope)));
                }
                let result = json!({
                    "challenge": verification.challenge,
                    "verdict": "pass|fail|inconclusive",
                    "evidence_refs": ["exact artifact or test result inspected"],
                    "blocking_issues": []
                });
                text.push_str(&format!(
                    "\n\nReview the requested subject without making changes. Return only a JSON \
                     object of this shape: {result}. Use one verdict, repeat the challenge verbatim, \
                     and cite concrete evidence in a non-empty array."
                ));
            }
            if let Err(error) = self.admit_prepared_execution(&mut work, position) {
                return error;
            }
            let model = obj.get("model").and_then(Value::as_str);
            let reasoning_effort = obj.get("reasoning_effort").and_then(Value::as_str);
            let mut settlement_pending = None;
            let mut owner_observation = None;
            let result = if backend == "codex" {
                self.owners
                    .codex_dispatch_turn(
                        participant.codex_binding.as_ref(),
                        reused.as_ref().map(|p| p.ref_id.as_str()),
                        cwd,
                        &text,
                        model,
                        obj.get("model_provider").and_then(Value::as_str),
                        reasoning_effort,
                        obj.get("approval_policy").and_then(Value::as_str),
                        |assigned| {
                            self.ledger
                                .record_codex_participant(&mut work, position, assigned)
                        },
                    )
                    .map(|(tid, turn)| (tid, Some(turn), None))
            } else {
                let bound = participant.selection.as_ref();
                self.owners
                    .chatgpt_send(
                        &work,
                        reused.as_ref().map(|p| p.ref_id.as_str()),
                        id,
                        &text,
                        bound
                            .map(|s| s.model.as_str())
                            .or(participant.model.as_deref()),
                        if let Some(s) = bound {
                            s.thinking_effort.as_deref()
                        } else {
                            participant.reasoning_effort.as_deref()
                        },
                    )
                    .and_then(|receipt| {
                        owner_observation = Some(json!({"lane_id":receipt["lane_id"],"chat_id":receipt["chat_id"],
                            "state":receipt["state"],"error":receipt["error"],"detail":receipt["detail"]}));
                        if crate::owners::rejected_before_send(&receipt) {
                            let reason = receipt["error"].as_str().unwrap_or("unknown");
                            if let Err(error) = crate::relay::settle_participant(
                                &self.ledger, &mut work, position, "failed", reason, None,
                            ) {
                                settlement_pending = Some(error.clone());
                                return Err(error);
                            }
                            return Err(format!(
                                "owner rejected the request before dispatch: {reason}"
                            ));
                        }
                        receipt["chat_id"]
                            .as_str()
                            .filter(|chat| {
                                !chat.is_empty()
                                    && reused.as_ref().is_none_or(|p| p.ref_id == *chat)
                                    && !self
                                        .ledger
                                        .session_claimed(
                                            &work,
                                            backend,
                                            chat,
                                            &participant_id,
                                            participant.session_origin.as_deref(),
                                        )
                                        .unwrap_or(true)
                                    && matches!(
                                        receipt["state"].as_str(),
                                        Some("settled" | "in_progress")
                                    )
                            })
                            .and_then(|cid| {
                                crate::owners::native_selection_receipt(
                                    &receipt,
                                    id,
                                    Some(cid),
                                    work.chatgpt_scope(),
                                )
                                .filter(|selection| {
                                    bound.is_none_or(|expected| expected == selection)
                                })
                                .map(|selection| (cid.to_owned(), None, Some(selection)))
                            })
                            .ok_or(
                                "missing confirmed ChatGPT chat ID or effective selection receipt"
                                    .to_owned(),
                            )
                    })
            };
            if let Some(error) = settlement_pending {
                let (mut outcome, disposition) = participant_disposition(
                    &work,
                    position,
                    "participant_settlement_pending",
                    error,
                    Unresolved,
                );
                outcome["owner_observation"] = json!(owner_observation);
                return (outcome, disposition);
            }
            match result {
                Ok((ref_id, turn_id, selection)) => {
                    participant.ref_id = ref_id;
                    participant.turn_id = turn_id;
                    participant.selection = selection;
                    participant.state = "running".to_owned();
                    work.participants[position] = participant.clone();
                    if let Err(error) = self.ledger.save_work(&work) {
                        return participant_disposition(
                            &work,
                            position,
                            "dispatch_confirmation_pending",
                            error.to_string(),
                            Unresolved,
                        );
                    }
                }
                Err(error) => {
                    if backend == "codex" && crate::owners::CodexPreEffect::parse(&error).is_some()
                    {
                        if let Err(save_error) = crate::relay::settle_participant(
                            &self.ledger,
                            &mut work,
                            position,
                            "failed",
                            &error,
                            None,
                        ) {
                            return participant_disposition(
                                &work,
                                position,
                                "participant_settlement_pending",
                                save_error,
                                Unresolved,
                            );
                        }
                    }
                    let original = &work.participants[position];
                    return (
                        json!({"state":if original.state == "failed" {"error"} else {"pending"},
                            "work_id":wid, "participant":original, "detail":error, "owner_observation":owner_observation,
                            "warnings":if backend == "chatgpt" && original.state != "failed" {vec![crate::owners::PICKER_WARNING]} else {Vec::new()}}),
                        Recorded,
                    );
                }
            }
        }
        let ref_id = &participant.ref_id;
        let mut warnings = Vec::new();
        if launch && backend == "chatgpt" {
            warnings.push(crate::owners::PICKER_WARNING.to_owned());
        }
        if let Err(error) = self.ledger.project_session_registrations(&mut work) {
            warnings.push(format!("session_registration_pending: {error}"));
        }
        if backend != "shell" && reused.is_none() {
            warnings.push("session_title_pending_verification".to_owned());
        }

        if backend == "shell" && existing.is_none() {
            if let Err(error) = self.admit_prepared_execution(&mut work, position) {
                return error;
            }
            let command = shell_command.or(prompt).unwrap_or_default();
            let result = crate::shell_job::ShellJob::new(&self.ledger, wid, ref_id)
                .and_then(|job| job.spawn(self.ledger.root(), wid, command, cwd));
            if let Err(e) = result {
                warnings.push(format!("shell_spawn_failed: {e}"));
                return (
                    json!({
                        "state": "error",
                        "error": "shell_spawn_failed",
                        "work_id": wid,
                        "participant": participant,
                        "warnings": warnings
                    }),
                    Unresolved,
                );
            }
        }

        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "participant": work.participants.iter().find(|p| p.participant_id == participant_id),
                "session_title": session_title,
                "session_title_state": if backend == "shell" {"not_applicable"} else {"pending"},
                "warnings": warnings
            }),
            Recorded,
        )
    }

    fn admit_prepared_execution(
        &self,
        work: &mut WorkRecord,
        position: usize,
    ) -> Result<(), LocalOutcome> {
        if !crate::relay::pause_if_budget_exhausted(&self.ledger, work, now_unix(), false).map_err(
            |e| participant_disposition(work, position, "ledger_write_failed", e, Unresolved),
        )? {
            return Ok(());
        }
        crate::relay::settle_participant(
            &self.ledger,
            work,
            position,
            "failed",
            "Work wall budget exhausted before participant execution",
            None,
        )
        .map_err(|e| {
            participant_disposition(
                work,
                position,
                "participant_settlement_pending",
                e,
                Unresolved,
            )
        })?;
        Err((
            json!({"state":"error","error":"budget_exhausted",
            "work_id":work.work_id,"participant":work.participants[position]}),
            Recorded,
        ))
    }

    pub(super) fn op_wait_set(&self, obj: &Map<String, Value>) -> LocalOutcome {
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
        if !work.can_start() {
            return (
                fail(
                    "work_already_terminal",
                    "cannot arm Wait-Set on terminal work",
                ),
                NoEffect,
            );
        }
        if work
            .wait_set
            .as_ref()
            .is_some_and(|ws| ws.armed && ws.then_verify_shell.is_some())
        {
            return (
                fail(
                    "continuation_armed",
                    "Clear the pending continuation or cancel the Work",
                ),
                NoEffect,
            );
        }
        let default_target = if work.lead.is_some() { "lead" } else { "front" };
        let wake_target = obj
            .get("wake_target")
            .and_then(Value::as_str)
            .unwrap_or(default_target);
        if wake_target != "lead" && wake_target != "front" {
            return (
                fail("invalid_arguments", "'wake_target' must be lead|front"),
                NoEffect,
            );
        }
        if wake_target == "lead" && work.lead.is_none() {
            return (
                fail(
                    "lead_not_bound",
                    "Tier 1 direct work has no Lead; use wake_target='front' or promote first",
                ),
                NoEffect,
            );
        }
        let participants = |key| -> Vec<String> {
            obj.get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let all_of = participants("all_of");
        let any_of = participants("any_of");
        if let Some(id) = all_of
            .iter()
            .chain(&any_of)
            .find(|id| !work.participants.iter().any(|p| &p.participant_id == *id))
        {
            let known = work
                .participants
                .iter()
                .map(|p| p.participant_id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            return (
                fail(
                    "unknown_participant_id",
                    format!("Unknown participant_id '{id}'; known participant_ids: [{known}]"),
                ),
                NoEffect,
            );
        }
        let then_verify_shell = match obj.get("then_verify_shell") {
            Some(value) => match serde_json::from_value::<ShellContinuation>(value.clone()) {
                Ok(next)
                    if !next.command.trim().is_empty()
                        && next.command.len() <= 65536
                        && !next.command.contains('\0')
                        && next.cwd.as_ref().is_none_or(|cwd| {
                            !cwd.is_empty() && cwd.len() <= 512 && !cwd.contains('\0')
                        }) =>
                {
                    Some(next)
                }
                _ => {
                    return (
                        fail(
                            "invalid_arguments",
                            "Invalid then_verify_shell command or cwd",
                        ),
                        NoEffect,
                    )
                }
            },
            None => None,
        };
        let on_user_event = obj
            .get("on_user_event")
            .and_then(Value::as_bool)
            .unwrap_or(then_verify_shell.is_none());
        let now = now_unix();
        let deadline_unix = obj
            .get("deadline_secs")
            .and_then(Value::as_u64)
            .map(|s| now + s.clamp(5, 86_400));
        if all_of.is_empty() && any_of.is_empty() && deadline_unix.is_none() {
            return (
                fail(
                    "invalid_wait_set",
                    "Wait-Set requires at least one of all_of, any_of, or deadline_secs",
                ),
                NoEffect,
            );
        }
        if then_verify_shell.is_some()
            && (work.tier != "direct"
                || wake_target != "front"
                || all_of.is_empty()
                || !any_of.is_empty()
                || on_user_event)
        {
            return (
                fail(
                    "invalid_wait_set",
                    "Fixed shell verification needs a direct Work and valid all_of prerequisites",
                ),
                NoEffect,
            );
        }
        if then_verify_shell.is_some() && !work.required_steps_completed() {
            return (
                fail(
                    "steps_pending",
                    "The durable plan has unfinished or failed steps",
                ),
                NoEffect,
            );
        }
        if let Some(cp) = obj.get("checkpoint_md").and_then(Value::as_str) {
            if let Err(error) = self.ledger.write_checkpoint(wid, cp) {
                return (
                    fail("ledger_checkpoint_write_failed", error.to_string()),
                    Unresolved,
                );
            }
        }
        let ws = WaitSet {
            extra: Default::default(),
            wait_id: generate_id("wait"),
            wake_target: wake_target.to_owned(),
            all_of,
            any_of,
            on_user_event,
            deadline_unix,
            armed: true,
            created_at_unix: now,
            then_verify_shell,
            continuation_id: None,
            settled_round: None,
        };
        work.wait_set = Some(ws.clone());
        if work.state != "waiting_user" {
            work.state = "waiting".to_owned();
        }
        work.updated_at_unix = now;
        if let Err(e) = self.ledger.save_work(&work) {
            return (fail("ledger_write_failed", e.to_string()), Unresolved);
        }
        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "work_state": work.state,
                "wait_set": ws
            }),
            Recorded,
        )
    }

    pub(super) fn op_wait_clear(&self, obj: &Map<String, Value>) -> LocalOutcome {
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
        if let Some(ws) = work.wait_set.as_mut() {
            if ws.armed && ws.continuation_id.is_some() {
                return (
                    fail(
                        "continuation_started",
                        "Cancel the Work to stop a started continuation",
                    ),
                    NoEffect,
                );
            }
            ws.armed = false;
        }
        if work.state == "waiting" {
            work.state = "running".to_owned();
        }
        work.updated_at_unix = now_unix();
        if let Err(e) = self.ledger.save_work(&work) {
            return (fail("ledger_write_failed", e.to_string()), Unresolved);
        }
        (
            json!({
                "state": "ok",
                "work_id": work.work_id,
                "wait_armed": false
            }),
            Recorded,
        )
    }
}
