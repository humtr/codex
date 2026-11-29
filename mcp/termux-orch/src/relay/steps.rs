use super::*;

impl RelayEngine {
    pub(super) fn audit_worker_tree(
        &self,
        work: &WorkRecord,
        index: usize,
        tree: &crate::workspace::WorkerTree,
    ) -> Result<Vec<String>, String> {
        let participant = &work.participants[index];
        let paths = tree.declared_changes(&participant.write_paths)?;
        let mut conflicts = tree.conflicting_paths(&paths)?;
        for other in &work.participants {
            if other.participant_id == participant.participant_id
                || other
                    .worktree
                    .as_ref()
                    .is_none_or(|other| other.repo != tree.repo)
            {
                continue;
            }
            for path in &paths {
                if other
                    .changed_paths
                    .iter()
                    .any(|old| crate::workspace::overlaps(path, old))
                {
                    conflicts.push(path.clone());
                }
            }
        }
        conflicts.sort();
        conflicts.dedup();
        if !conflicts.is_empty() {
            return Err(format!(
                "Changes in {} overlap another edit: {conflicts:?}",
                tree.path.display()
            ));
        }
        Ok(paths)
    }

    pub(super) fn process_steps(&self, work: &mut WorkRecord, now: u64) -> Result<(), String> {
        let plan = work.steps.clone();
        let active = work.participants.iter().any(|p| !p.is_terminal());
        for step in &plan {
            let participant = work
                .participants
                .iter()
                .find(|p| p.step_id.as_deref() == Some(&step.step_id));
            if let Some(p) = participant.filter(|p| p.state == "failed") {
                if active {
                    return Ok(());
                }
                let detail = p
                    .result_summary
                    .clone()
                    .unwrap_or_else(|| format!("{} failed", step.step_id));
                let verdict = p.verification.as_ref().and_then(|v| v.verdict);
                let state = if verdict == Some(Verdict::Fail) {
                    "failed_verification"
                } else if step.on_failure == StepFailure::WakeLead
                    || verdict == Some(Verdict::Inconclusive)
                {
                    "waiting_user"
                } else {
                    "failed"
                };
                let target = if step.on_failure == StepFailure::WakeLead && work.lead.is_some() {
                    "lead"
                } else {
                    "front"
                };
                if step.auto_verify {
                    let fixed_participant = p.participant_id.clone();
                    // A failed fixed check is not replaceable by another review.
                    if verdict.is_some()
                        && self.dispose_negative_verification(work, target, Some(&detail))?
                    {
                        return Ok(());
                    }
                    return self.settle_plan_event(
                        work,
                        "waiting_user",
                        &format!(
                            "Fixed verification step {} failed and cannot reopen: {detail}",
                            step.step_id
                        ),
                        target,
                        None,
                        format!("plan:fixed-verifier:{fixed_participant}"),
                    );
                }
                return self.settle_plan(work, state, &detail, target);
            }
        }
        if pause_if_budget_exhausted(&self.ledger, work, now, false)? {
            return Ok(());
        }
        for step in &plan {
            let participant = work
                .participants
                .iter()
                .position(|p| p.step_id.as_deref() == Some(&step.step_id));
            let idx = if let Some(index) = participant {
                if work.participants[index].state != "starting" {
                    continue;
                }
                index
            } else {
                if work.active_worker_count() >= work.budget.max_concurrent_workers {
                    continue;
                }
                let completed = |id: &str| {
                    work.participants
                        .iter()
                        .any(|p| p.step_id.as_deref() == Some(id) && p.state == "completed")
                };
                if !step.depends_on.iter().all(|id| completed(id))
                    || (step.auto_verify
                        && (active
                            || plan
                                .iter()
                                .filter(|s| !s.auto_verify)
                                .any(|s| !completed(&s.step_id))))
                {
                    continue;
                }
                let lease = self.ledger.lock_writers().map_err(|e| e.to_string())?;
                let workspace = crate::workspace::root(&step.cwd)?;
                let (write_workspace, worktree) = match step.isolation {
                    Isolation::Readonly => (None, None),
                    Isolation::SharedSerial => {
                        if self
                            .ledger
                            .writer_busy(&workspace)
                            .map_err(|e| e.to_string())?
                        {
                            continue;
                        }
                        (Some(workspace), None)
                    }
                    Isolation::Worktree => {
                        if work
                            .participants
                            .iter()
                            .filter(|p| !p.is_terminal())
                            .any(|p| {
                                p.worktree
                                    .as_ref()
                                    .is_some_and(|tree| tree.repo == workspace)
                                    && plan
                                        .iter()
                                        .find(|spec| p.step_id.as_deref() == Some(&spec.step_id))
                                        .is_some_and(|spec| {
                                            spec.write_paths.iter().any(|a| {
                                                step.write_paths
                                                    .iter()
                                                    .any(|b| crate::workspace::overlaps(a, b))
                                            })
                                        })
                            })
                        {
                            continue;
                        }
                        let tree = match crate::workspace::WorkerTree::plan(
                            &self.ledger,
                            &work.work_id,
                            &step.step_id,
                            &workspace,
                        ) {
                            Ok(tree) => tree,
                            Err(error) => {
                                return self.settle_plan(work, "waiting_user", &error, "front")
                            }
                        };
                        (None, Some(tree))
                    }
                };
                let role = if step.auto_verify {
                    "verifier"
                } else {
                    "worker"
                };
                let index = work.next_role_index(role);
                let id = if step.auto_verify {
                    format!("V{index}")
                } else {
                    format!("W{index}")
                };
                work.participants.push(Participant {
                    next_remote_observe_unix: 0,
                    session_origin: None,
                    registration_title: None,
                    extra: Default::default(),
                    participant_id: id.clone(),
                    index,
                    role: role.to_owned(),
                    backend: "shell".to_owned(),
                    ref_id: id,
                    turn_id: None,
                    profile: None,
                    codex_binding: None,
                    model: None,
                    model_provider: None,
                    reasoning_effort: None,
                    selection: None,
                    slug: step.step_id.clone(),
                    task_summary: step.step_id.clone(),
                    owner_scope: None,
                    write_workspace,
                    step_id: Some(step.step_id.clone()),
                    worktree,
                    changed_paths: vec![],
                    write_paths: step.write_paths.clone(),
                    call_id: None,
                    dispatch_id: None,
                    state: "starting".to_owned(),
                    result_summary: None,
                    verification: step.auto_verify.then(|| Verification {
                        scope: None,
                        subject: work.verification_subject(),
                        challenge: generate_id("verify"),
                        verdict: None,
                        settled_subject: None,
                        evidence: vec![],
                        blocking_issues: vec![],
                    }),
                    created_at_unix: now,
                    updated_at_unix: now,
                });
                self.ledger.save_work(work).map_err(|e| e.to_string())?;
                drop(lease);
                work.participants.len() - 1
            };
            if pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)? {
                return Ok(());
            }
            let p = &work.participants[idx];
            let job = crate::shell_job::ShellJob::new(&self.ledger, &work.work_id, &p.ref_id)
                .map_err(|e| e.to_string())?;
            if job.has_owner().map_err(|e| e.to_string())? {
                work.participants[idx].state = "running".to_owned();
                self.ledger.save_work(work).map_err(|e| e.to_string())?;
                continue;
            }
            let cwd = if let Some(tree) = &p.worktree {
                if let Err(error) = tree.prepare() {
                    settle_participant(&self.ledger, work, idx, "failed", &error, None)?;
                    return Ok(());
                }
                tree.path.clone()
            } else {
                step.cwd.clone()
            };
            // Fixed plans own their durable command, so a budget pause
            // leaves the same starting participant and prepared tree.
            if pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)? {
                return Ok(());
            }
            if let Err(error) = job.spawn(
                self.ledger.root(),
                &work.work_id,
                &step.command,
                cwd.to_str(),
            ) {
                settle_participant(&self.ledger, work, idx, "failed", &error.to_string(), None)?;
                return Ok(());
            }
        }
        if work.participants.iter().any(|p| !p.is_terminal()) || !work.required_steps_completed() {
            return Ok(());
        }
        if work.verification_policy == VerificationPolicy::IndependentReview
            && !work
                .participants
                .iter()
                .any(|p| p.is_final_verifier() && p.backend != "shell")
        {
            return self.start_plan_review(work, &plan[0].cwd, now);
        }
        let mut detail = String::new();
        for p in &work.participants {
            if let Some(result) = &p.result_summary {
                detail.push_str(&format!(
                    "{} {}: {}\n",
                    p.participant_id,
                    p.slug,
                    truncate_chars(result, 180)
                ));
            }
            if let Some(tree) = &p.worktree {
                detail.push_str(&format!(
                    "{} changes retained in {} ({})\n",
                    p.participant_id,
                    tree.path.display(),
                    tree.branch
                ));
            }
        }
        if self.dispose_negative_verification(work, "front", Some(&detail))? {
            return Ok(());
        }
        if self.ledger.verification_passed(work, false) {
            // An upgraded active plan may already have a legacy plan:finished
            // negative event. Its successful round needs a distinct identity.
            let challenge = work
                .latest_final_verifiers()
                .next()
                .and_then(|p| p.verification.as_ref())
                .map(|v| v.challenge.clone());
            self.settle_plan_round(work, "completed", &detail, "front", challenge.as_deref())?;
        } else if work.verification_dispositions.is_empty() {
            self.settle_plan(
                work,
                "waiting_user",
                "verification_inconclusive: missing or stale evidence",
                "front",
            )?;
        }
        // A resumed negative round is waiting for fresh evidence, not another
        // identical plan.finished disposition. Strict completion remains gated.
        Ok(())
    }

    pub(super) fn start_plan_review(
        &self,
        work: &mut WorkRecord,
        cwd: &Path,
        now: u64,
    ) -> Result<(), String> {
        if pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)? {
            return Ok(());
        }
        let lead = work.lead.as_ref().filter(|lead| lead.kind == "codex");
        let profile = lead.and_then(|lead| lead.profile.clone());
        let binding = match lead {
            Some(lead) => self
                .owners
                .codex_preflight(lead.codex_binding.as_ref())
                .and_then(|()| {
                    lead.codex_binding
                        .clone()
                        .ok_or("codex_original_route_unconfirmed".to_owned())
                }),
            None => self.owners.admit_codex(None, None),
        };
        let codex_binding = match binding {
            Ok(binding) => Some(binding),
            Err(error) => {
                return self.settle_plan(
                    work,
                    "waiting_user",
                    &format!("codex_preflight_failed: {error}"),
                    "front",
                )
            }
        };
        if pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)? {
            return Ok(());
        }
        let index = work.next_role_index("verifier");
        let id = format!("V{index}");
        let dispatch = generate_id("dispatch");
        let verification = Verification {
            scope: None,
            subject: work.verification_subject(),
            challenge: generate_id("verify"),
            verdict: None,
            settled_subject: None,
            evidence: vec![],
            blocking_issues: vec![],
        };
        let position = work.participants.len();
        work.participants.push(Participant {
            next_remote_observe_unix: 0,
            session_origin: None,
            registration_title: Some(crate::ledger::format_participant_title(
                &work.session_prefixes,
                "verifier",
                index,
                "plan-review",
                "Independent review of the completed steps",
            )),
            extra: Default::default(),
            participant_id: id,
            index,
            role: "verifier".to_owned(),
            backend: "codex".to_owned(),
            ref_id: String::new(),
            turn_id: None,
            profile: profile.clone(),
            codex_binding: codex_binding.clone(),
            model: None,
            model_provider: None,
            reasoning_effort: None,
            selection: None,
            slug: "plan-review".to_owned(),
            task_summary: "Independent review of the completed steps".to_owned(),
            owner_scope: None,
            write_workspace: None,
            step_id: None,
            worktree: None,
            changed_paths: vec![],
            write_paths: vec![],
            call_id: None,
            dispatch_id: Some(dispatch.clone()),
            state: "dispatching".to_owned(),
            result_summary: None,
            verification: Some(verification.clone()),
            created_at_unix: now,
            updated_at_unix: now,
        });
        work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
        self.ledger.save_work(work).map_err(|e| e.to_string())?;
        let evidence: Vec<_> = work.participants.iter().filter(|p| p.role == "worker")
            .map(|p| json!({"task":p.slug,"output":p.result_summary,"worktree":p.worktree,"paths":p.changed_paths})).collect();
        let prompt = format!(
            "[ORCH_DISPATCH {dispatch}]\nIndependently review the actual work and test receipts without editing.\nGoal: {}\nCriteria: {:?}\nWork artifacts: {evidence:?}\nReturn only this JSON object shape: {}",
            work.goal, work.completion_criteria,
            json!({"challenge":verification.challenge,"verdict":"pass|fail|inconclusive","evidence_refs":["path or receipt"],"blocking_issues":[]}),
        );
        let reply = self.owners.codex_dispatch_turn(
            codex_binding.as_ref(),
            None,
            cwd.to_str(),
            &prompt,
            None,
            None,
            None,
            Some("never"),
            |id| {
                if self
                    .ledger
                    .session_claimed(
                        work,
                        "codex",
                        id,
                        &work.participants[position].participant_id,
                        None,
                    )
                    .unwrap_or(true)
                {
                    return Err(
                        "codex_selection_rejected_before_turn: session_binding_conflict".to_owned(),
                    );
                }
                work.participants[position].ref_id = id.to_owned();
                self.ledger.save_work(work).map_err(|e| e.to_string())
            },
        );
        if let Ok((thread, Some(turn))) = reply {
            let p = &mut work.participants[position];
            p.ref_id = thread;
            p.turn_id = Some(turn);
            p.state = "running".to_owned();
            self.ledger.save_work(work).map_err(|e| e.to_string())?;
            self.ledger
                .project_session_registrations(work)
                .map_err(|e| e.to_string())?;
        } else if work.participants[position].ref_id.is_empty()
            || reply
                .as_ref()
                .is_err_and(|error| crate::owners::CodexPreEffect::parse(error).is_some())
        {
            let detail = format!(
                "verification_inconclusive: {}",
                reply
                    .err()
                    .unwrap_or_else(|| "independent Codex owner was unavailable".to_owned())
            );
            settle_participant(&self.ledger, work, position, "failed", &detail, None)?;
            self.ledger
                .project_session_registrations(work)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub(super) fn dispose_negative_verification(
        &self,
        work: &mut WorkRecord,
        target: &str,
        detail: Option<&str>,
    ) -> Result<bool, String> {
        // Legacy records lack a challenge in plan:finished. Import only the
        // earlier, evidenced disposition, even if its subject is now stale.
        if work.participants.iter().any(|p| {
            p.verification.as_ref().is_some_and(|v| {
                v.scope.is_none()
                    && v.settled_subject.is_none()
                    && matches!(v.verdict, Some(Verdict::Fail | Verdict::Inconclusive))
                    && !work.verification_dispositions.contains(&v.challenge)
            })
        }) {
            if let Some(challenge) = self
                .ledger
                .legacy_verification_disposition(work)
                .map_err(|e| e.to_string())?
                .filter(|id| !work.verification_dispositions.contains(id))
            {
                work.verification_dispositions.push(challenge);
                self.ledger.save_work(work).map_err(|e| e.to_string())?;
            }
        }
        let Some(p) = work.pending_negative_verifier() else {
            return Ok(false);
        };
        let v = p.verification.as_ref().expect("negative verifier");
        let challenge = v.challenge.clone();
        let state = if v.verdict == Some(Verdict::Fail) {
            "failed_verification"
        } else {
            "waiting_user"
        };
        let detail = detail
            .or(p.result_summary.as_deref())
            .unwrap_or("No review result")
            .to_owned();
        work.verification_dispositions.push(challenge.clone());
        self.settle_plan_round(work, state, &detail, target, Some(&challenge))?;
        Ok(true)
    }

    pub(super) fn settle_plan(
        &self,
        work: &mut WorkRecord,
        state: &str,
        detail: &str,
        target: &str,
    ) -> Result<(), String> {
        self.settle_plan_round(work, state, detail, target, None)
    }

    fn settle_plan_round(
        &self,
        work: &mut WorkRecord,
        state: &str,
        detail: &str,
        target: &str,
        challenge: Option<&str>,
    ) -> Result<(), String> {
        let delivery_id = challenge.map_or_else(
            || "plan:finished".to_owned(),
            |id| format!("plan:verification:{id}"),
        );
        self.settle_plan_event(work, state, detail, target, challenge, delivery_id)
    }

    fn settle_plan_event(
        &self,
        work: &mut WorkRecord,
        state: &str,
        detail: &str,
        target: &str,
        challenge: Option<&str>,
        delivery_id: String,
    ) -> Result<(), String> {
        let detail = truncate_chars(detail, 4000);
        self.ledger
            .append_event_if_absent(
                work,
                &delivery_id,
                "plan.finished",
                "runtime",
                &detail,
                json!({"state":state,"verification_challenge":challenge}),
            )
            .map_err(|e| e.to_string())?;
        work.state = state.to_owned();
        if let Some(wait) = work.wait_set.as_mut() {
            wait.armed = false;
        }
        enqueue_delivery_if_absent(
            work,
            PendingDelivery {
                delivery_id,
                target: target.to_owned(),
                kind: state.to_owned(),
                title: format!("{} — {state}", work.title),
                payload_text: format!("Work {} {state}\n{detail}", work.work_id),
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
        self.ledger.save_work(work).map_err(|e| e.to_string())
    }
}
