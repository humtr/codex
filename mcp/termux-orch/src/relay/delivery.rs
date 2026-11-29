use super::*;
use crate::ledger::LeadRejection;
use crate::owners::DEFAULT_429_COOLDOWN_SECS;

const MAX_UNCONFIRMED_READBACK_ATTEMPTS: u32 = 5;

impl RelayEngine {
    pub(super) fn attempt_delivery(
        &self,
        work: &mut WorkRecord,
        index: usize,
        delivery: &mut PendingDelivery,
    ) -> Result<DeliveryOutcome, String> {
        use DeliveryOutcome::{Defer, Delivered, Escalate, NotificationOnly};
        let defer = |reason: String| Defer {
            reason,
            min_backoff_secs: 0,
        };
        let defer_with = |reason: String, min_backoff_secs: u64| Defer {
            reason,
            min_backoff_secs,
        };
        if delivery.notification_only_reason.is_some() {
            return Ok(self.retry_notification_only(work, delivery));
        }
        if !delivery.receipts_tracked {
            // Older wakeups could contain only a fragment of the acknowledged range.
            delivery.advance_seq_to = None;
            if delivery.attempts != 0
                && delivery.dispatch.is_none()
                && !delivery.last_error.as_deref().is_some_and(|error| {
                    error.starts_with("front_chat_busy(")
                        || matches!(
                            error,
                            "lead_chat_busy" | "lead_codex_active" | "no_lead_bound"
                        )
                })
            {
                return Ok(defer("legacy_delivery_receipt_unconfirmed".to_owned()));
            }
            delivery.receipts_tracked = true;
        }
        if delivery.target == "front" {
            let picker_unverified = delivery.dispatch.is_none()
                && work.delivery_mode == "inject_and_notify"
                && work.front.latest_chat_id.is_some();
            if !delivery.notified {
                let payload = if picker_unverified {
                    format!(
                        "{}\n[{}: existing chat not injected]",
                        delivery.payload_text,
                        crate::owners::PICKER_UNVERIFIED
                    )
                } else {
                    delivery.payload_text.clone()
                };
                delivery.notified =
                    self.owners
                        .send_notification(&work.work_id, &delivery.title, &payload);
            }
            if delivery.dispatch.is_none() {
                delivery.advance_seq_to = None;
                return Ok(if !delivery.notified {
                    defer("front_notification_failed".to_owned())
                } else if picker_unverified {
                    NotificationOnly(crate::owners::PICKER_UNVERIFIED.to_owned())
                } else {
                    Delivered
                });
            }
        }
        // The Work's complete ownership inventory is the only legacy
        // adoption decision. Never adopt or marker-read a different effect.
        if delivery.target == "lead"
            && (work.retained_lead_effect().is_err()
                || delivery.dispatch.is_some() && !work.owns_delivery(delivery))
        {
            return Ok(defer("legacy_lead_effect_identity_unconfirmed".to_owned()));
        }
        if delivery.target == "lead"
            && work.owns_delivery(delivery)
            && work.lead_round.as_ref().is_some_and(|r| !r.projected)
        {
            let round = work.lead_round.clone().expect("owned delivery");
            if round.accepted {
                return Ok(Delivered);
            }
            if round.rejection().is_some() {
                return self.project_wake_rejection(work, index, delivery, &round);
            }
            return Ok(defer("lead_round_original_receipt_pending".to_owned()));
        }
        if let Some(dispatch) = &delivery.dispatch {
            let marker = format!("[ORCH_DELIVERY {}]", dispatch.lane_id);
            let confirmation = match dispatch.backend.as_str() {
                "chatgpt" if delivery.target == "front" => {
                    self.owners.chatgpt_original_front_delivery(
                        &dispatch.lane_id,
                        &dispatch.ref_id,
                        work.chatgpt_scope(),
                    )
                }
                "chatgpt" => {
                    let rem = self.owners.chatgpt_cooldown_remaining_secs();
                    if rem > 0 {
                        return Ok(defer_with("backend_http_429".to_owned(), rem));
                    }
                    self.owners.chatgpt_has_delivery_marker(
                        &dispatch.ref_id,
                        work.chatgpt_scope(),
                        &marker,
                    )
                }
                "codex" => self.owners.codex_has_delivery_marker(
                    dispatch.codex_binding.as_ref(),
                    &dispatch.ref_id,
                    &marker,
                ),
                _ => return Ok(defer("unsupported_delivery_backend".to_owned())),
            };
            return Ok(match confirmation {
                Ok(true) => Delivered,
                Ok(false) => {
                    if delivery.attempts >= MAX_UNCONFIRMED_READBACK_ATTEMPTS {
                        Escalate(format!(
                            "delivery_receipt_unconfirmed after {} verified readbacks",
                            delivery.attempts
                        ))
                    } else {
                        defer("delivery_receipt_unconfirmed".to_owned())
                    }
                }
                Err(error) => {
                    let backoff = if error.contains("backend_http_429")
                        || error.contains("retry_after_cooldown")
                    {
                        self.owners
                            .chatgpt_cooldown_remaining_secs()
                            .max(DEFAULT_429_COOLDOWN_SECS)
                    } else {
                        0
                    };
                    defer_with(error, backoff)
                }
            });
        }

        if delivery.target != "lead" {
            return Ok(defer("unsupported_delivery_target".to_owned()));
        }
        if work.can_wake_lead() && pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)?
        {
            return Ok(defer("budget_exhausted".to_owned()));
        }
        if work.owns_delivery(delivery) {
            if let Some(round) = work.lead_round.clone() {
                match round.rejection() {
                    Some(LeadRejection::Context) => {
                        return Ok(defer("context_limit_handoff_required".into()))
                    }
                    Some(LeadRejection::RetryAt(at)) if now_unix() < at => {
                        return Ok(defer_with(
                            round.error.clone().unwrap_or_default(),
                            at.saturating_sub(now_unix()),
                        ))
                    }
                    Some(
                        LeadRejection::Selection | LeadRejection::Authority | LeadRejection::Pause,
                    ) => {
                        return self.notify_admission_unavailable(
                            work,
                            index,
                            delivery,
                            round
                                .error
                                .clone()
                                .unwrap_or_else(|| "delivery_rejected".into()),
                        )
                    }
                    _ => (),
                }
            }
        }
        if !work.can_wake_lead()
            || !work.lead_effect_available()
            || work.pending_lead.is_some()
            || work.lead_rollover.is_some()
            || work.lead_replay.is_some()
        {
            return Ok(defer("lead_effect_unavailable".to_owned()));
        }
        let Some(lead) = work.lead.clone() else {
            return Ok(defer("no_lead_bound".to_owned()));
        };
        if self
            .ledger
            .session_claimed(
                work,
                &lead.kind,
                &lead.ref_id,
                &format!("L{}", lead.generation),
                None,
            )
            .unwrap_or(true)
        {
            return self.notify_admission_unavailable(
                work,
                index,
                delivery,
                "session_binding_conflict".into(),
            );
        }
        let (backend, ref_id, codex_binding) = (
            lead.kind.as_str(),
            lead.ref_id.clone(),
            lead.codex_binding.clone(),
        );
        if backend == "chatgpt" {
            let reason = if !lead.has_admitted_chatgpt_selection() {
                Some(crate::owners::PICKER_UNVERIFIED)
            } else {
                delivery
                    .last_error
                    .as_deref()
                    .filter(|error| crate::rollover::selection_admission_error(error))
            };
            if let Some(reason) = reason {
                let reason = reason.to_owned();
                return self.notify_admission_unavailable(work, index, delivery, reason);
            }
        }
        if backend == "chatgpt" && work.account_id.is_none() {
            return Ok(defer("delivery_account_unverified".to_owned()));
        }
        if backend == "chatgpt" {
            let rem = self.owners.chatgpt_cooldown_remaining_secs();
            if rem > 0 {
                return Ok(defer_with("backend_http_429".to_owned(), rem));
            }
        }
        let ready = match backend {
            "chatgpt" => self.owners.chatgpt_observe(&ref_id).and_then(|obs| {
                if obs.ready_for_send && !obs.generating {
                    Ok(())
                } else if obs.state == "error"
                    && matches!(
                        obs.error.as_deref(),
                        Some("backend_http_429" | "retry_after_cooldown" | "local_rate_limit")
                    )
                {
                    Err(format!(
                        "backend_http_429:retry_after={}",
                        obs.retry_after_secs.unwrap_or(DEFAULT_429_COOLDOWN_SECS)
                    ))
                } else if obs.state == "error" {
                    Err(obs
                        .error
                        .unwrap_or_else(|| "chat_readiness_unconfirmed".to_owned()))
                } else if obs.generating {
                    Err(format!(
                        "{}_chat_busy({})",
                        delivery.target,
                        obs.remote_stream_status.as_deref().unwrap_or("local")
                    ))
                } else {
                    Err("chat_readiness_unconfirmed".to_owned())
                }
            }),
            "codex" => self
                .owners
                .codex_observe_thread(codex_binding.as_ref(), &ref_id)
                .and_then(|obs| {
                    if obs.is_active {
                        Err("lead_codex_active".to_owned())
                    } else {
                        Ok(())
                    }
                }),
            _ => return Ok(defer("unsupported_delivery_backend".to_owned())),
        };
        if let Err(error) = ready {
            if backend == "codex" && crate::owners::codex_binding_unconfirmed(&error) {
                return self.notify_admission_unavailable(work, index, delivery, error);
            }
            let backoff = if error.starts_with("backend_http_429") {
                self.owners
                    .chatgpt_cooldown_remaining_secs()
                    .max(DEFAULT_429_COOLDOWN_SECS)
            } else {
                0
            };
            return Ok(defer_with(error, backoff));
        }
        if pause_if_budget_exhausted(&self.ledger, work, now_unix(), false)? {
            return Ok(defer("budget_exhausted".to_owned()));
        }
        let lane_id = generate_id("delivery");
        let marker = format!("[ORCH_DELIVERY {lane_id}]");
        work.begin_lead_round(LeadRound::new(
            lane_id.clone(),
            &lead,
            LeadRoundPurpose::Wake {
                delivery_id: delivery.delivery_id.clone(),
            },
        ))?;
        // A new attempt must not inherit the prior attempt's rejection
        // projection. A crash after saving a same-code rejection cannot
        // mistake the stale outbox reason/deadline for the new decision.
        delivery.last_error = None;
        work.pending_deliveries[index] = delivery.clone();
        self.ledger.save_work(work).map_err(|e| e.to_string())?;
        let prompt = if delivery.target == "lead" && backend == "chatgpt" {
            crate::rollover::bounded_payload(&format!("{marker}\n{}", delivery.payload_text))
        } else {
            format!("{marker}\n{}", delivery.payload_text)
        };
        Ok(match backend {
            "chatgpt" => match self.owners.chatgpt_send(
                work,
                Some(&ref_id),
                &lane_id,
                &prompt,
                lead.selection.as_ref().map(|s| s.model.as_str()),
                lead.selection
                    .as_ref()
                    .and_then(|s| s.thinking_effort.as_deref()),
            ) {
                Ok(receipt) => {
                    let mut round = work.lead_round.clone().expect("round recorded");
                    match crate::owners::capture_native_send(
                        &mut round,
                        &receipt,
                        work.chatgpt_scope(),
                        lead.selection.as_ref(),
                    ) {
                        Ok(_) => {
                            work.lead_round = Some(round.clone());
                            self.ledger.save_work(work).map_err(|e| e.to_string())?;
                            if round.rejection().is_some() {
                                self.project_wake_rejection(work, index, delivery, &round)?
                            } else {
                                Delivered
                            }
                        }
                        Err(error) => defer(error),
                    }
                }
                Err(error) => defer(error),
            },
            "codex" => match self.owners.codex_dispatch_turn(
                codex_binding.as_ref(),
                Some(&ref_id),
                None,
                &prompt,
                // A wake continues the daemon-owned thread selection; an
                // original launch hint cannot override later user choice.
                None,
                None,
                None,
                None,
                |_| Ok(()),
            ) {
                Ok((thread, Some(turn))) if thread == ref_id && !turn.is_empty() => {
                    let round = work.lead_round.as_mut().expect("round recorded");
                    round.turn_id = Some(turn);
                    round.accepted = true;
                    self.ledger.save_work(work).map_err(|e| e.to_string())?;
                    Delivered
                }
                Ok(_) => defer("delivery_receipt_unconfirmed".to_owned()),
                Err(error) if crate::owners::CodexPreEffect::parse(&error).is_some() => {
                    let mut round = work.lead_round.clone().expect("round recorded");
                    round.rejected(&error, None);
                    work.lead_round = Some(round.clone());
                    self.ledger.save_work(work).map_err(|e| e.to_string())?;
                    self.project_wake_rejection(work, index, delivery, &round)?
                }
                Err(error) => defer(error),
            },
            _ => unreachable!("unsupported backend rejected before dispatch"),
        })
    }

    /// Synchronous and recovered rejections share the same scheduling
    /// projection. The persisted attempt is the only proof of no effect.
    fn project_wake_rejection(
        &self,
        work: &mut WorkRecord,
        index: usize,
        delivery: &mut PendingDelivery,
        round: &LeadRound,
    ) -> Result<DeliveryOutcome, String> {
        let reason = round
            .error
            .clone()
            .unwrap_or_else(|| "delivery_rejected".into());
        Ok(match round.rejection().expect("positive rejected round") {
            LeadRejection::RetryAt(at) => {
                delivery.dispatch = None;
                DeliveryOutcome::Defer {
                    reason,
                    min_backoff_secs: at.saturating_sub(now_unix()).max(
                        if round.backend == "chatgpt" {
                            self.owners.chatgpt_cooldown_remaining_secs()
                        } else {
                            0
                        },
                    ),
                }
            }
            LeadRejection::Context => {
                delivery.dispatch = None;
                self.invalidate_rollover_check(&work.work_id);
                DeliveryOutcome::Defer {
                    reason,
                    min_backoff_secs: 0,
                }
            }
            LeadRejection::Selection | LeadRejection::Authority | LeadRejection::Pause => {
                // Exact positive rejection proves no accepted owner effect.
                // Retain the original round; the outbox now only notifies.
                delivery.dispatch = None;
                return self.notify_admission_unavailable(work, index, delivery, reason);
            }
        })
    }

    fn notify_admission_unavailable(
        &self,
        work: &mut WorkRecord,
        index: usize,
        delivery: &mut PendingDelivery,
        reason: String,
    ) -> Result<DeliveryOutcome, String> {
        if delivery.dispatch.is_some() {
            return Err("notification_only_effect_unconfirmed".into());
        }
        delivery.advance_seq_to = None;
        delivery.notification_only_reason = Some(
            crate::owners::codex_authority_cause(&reason)
                .unwrap_or(&reason)
                .to_owned(),
        );
        delivery.receipts_tracked = true;
        if work.can_start() {
            work.state = "waiting_user".to_owned();
        }
        work.schema = crate::ledger::SCOPED_REVIEW_SCHEMA.to_owned();
        work.pending_deliveries[index] = delivery.clone();
        // Commit the no-injection decision before contacting the notifier.
        // Identity restoration, restart or notification failure cannot turn
        // this original outbox row into a new model effect.
        self.ledger.save_work(work).map_err(|e| e.to_string())?;
        Ok(self.retry_notification_only(work, delivery))
    }

    fn retry_notification_only(
        &self,
        work: &WorkRecord,
        delivery: &mut PendingDelivery,
    ) -> DeliveryOutcome {
        let reason = delivery
            .notification_only_reason
            .clone()
            .expect("persisted notification-only decision");
        if !delivery.notified {
            delivery.notified = self.owners.send_notification(
                &work.work_id,
                &delivery.title,
                &format!(
                    "{}\n[{reason}: Lead not injected; explicit user action required]",
                    delivery.payload_text
                ),
            );
        }
        if delivery.notified {
            DeliveryOutcome::NotificationOnly(reason)
        } else {
            DeliveryOutcome::Defer {
                reason,
                min_backoff_secs: 0,
            }
        }
    }
}

pub(super) enum DeliveryOutcome {
    Delivered,
    NotificationOnly(String),
    Defer {
        reason: String,
        min_backoff_secs: u64,
    },
    Escalate(String),
}

pub fn enqueue_delivery_if_absent(work: &mut WorkRecord, del: PendingDelivery) {
    if !work
        .pending_deliveries
        .iter()
        .any(|d| d.delivery_id == del.delivery_id)
    {
        work.pending_deliveries.push(del);
    }
}
