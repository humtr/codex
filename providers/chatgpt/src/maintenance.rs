//! Process-local Provider HTTP admission, not an AppHost or release lock.
//! A paused epoch is never inferred from process liveness or reused after restart.

use crate::error::{ProviderError, Result};
use axum::http::StatusCode;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
pub(crate) struct Admission {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    epoch: Option<String>,
    paused: bool,
    active: usize,
    unproved_completion: bool,
}

#[derive(PartialEq, Eq, serde::Serialize)]
pub(crate) struct AdmissionStatus {
    epoch: String,
    paused: bool,
    active: usize,
    unproved_completion: bool,
}

impl AdmissionStatus {
    pub(crate) fn same_paused_snapshot(&self, current: &Self) -> bool {
        self.paused && self == current
    }
}

impl Admission {
    fn lock(&self) -> Result<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| {
            ProviderError::internal("provider_admission_lock", "admission state is unavailable")
        })
    }

    pub(crate) fn acquire(self: &Arc<Self>) -> Result<Operation> {
        let mut state = self.lock()?;
        if state.paused {
            return Err(ProviderError::unavailable(
                "provider_admission_paused",
                "this Provider is not accepting new effects",
            ));
        }
        state.active = state.active.checked_add(1).ok_or_else(|| {
            ProviderError::internal(
                "provider_admission_count",
                "admission capacity is unavailable",
            )
        })?;
        Ok(Operation {
            owner: Arc::clone(self),
            armed: false,
        })
    }

    pub(crate) fn status(&self) -> Result<AdmissionStatus> {
        let mut state = self.lock()?;
        state.status()
    }

    pub(crate) fn change(&self, epoch: &str, paused: bool) -> Result<AdmissionStatus> {
        let mut state = self.lock()?;
        if state.epoch.as_deref() != Some(epoch) {
            let mut error = ProviderError::bad_request(
                "provider_admission_epoch_changed",
                "read the current Provider admission state before making a change",
            );
            error.status = StatusCode::CONFLICT;
            return Err(error);
        }
        if state.paused != paused {
            let successor = crate::config::random_hex(16)?;
            state.paused = paused;
            state.epoch = Some(successor);
        }
        state.status()
    }
}

impl State {
    fn status(&mut self) -> Result<AdmissionStatus> {
        let epoch = match &self.epoch {
            Some(epoch) => epoch.clone(),
            None => {
                let epoch = crate::config::random_hex(16)?;
                self.epoch = Some(epoch.clone());
                epoch
            }
        };
        Ok(AdmissionStatus {
            epoch,
            paused: self.paused,
            active: self.active,
            unproved_completion: self.unproved_completion,
        })
    }
}

pub(crate) fn exact_completion(value: &serde_json::Value, lane: &str) -> bool {
    use crate::driver::TurnOutcome;
    value["lane_id"] == lane
        && TurnOutcome::parse(value).is_ok_and(|outcome| {
            outcome == TurnOutcome::Rejected
                || (outcome.terminal()
                    && crate::session::DispatchIdentity::from_result(value, lane).is_some())
        })
}

/// Keep the permit in the actual owner, not the response writer. An interrupted
/// effect without terminal proof is not counted as active forever, but latches
/// uncertainty. An operator reopening this process cannot clear that evidence.
pub(crate) struct Operation {
    owner: Arc<Admission>,
    armed: bool,
}

impl Operation {
    pub(crate) fn mark_effect_boundary(&mut self) {
        self.armed = true;
    }

    pub(crate) fn prove_completion(&mut self) {
        self.armed = false;
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Ok(mut state) = self.owner.state.lock() {
            state.active -= 1;
            state.unproved_completion |= self.armed;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maintenance_cancellation_is_not_quiescence_and_reopen_does_not_erase_it() {
        let gate = Arc::new(Admission::default());
        let mut authorized = gate.acquire().unwrap();
        authorized.mark_effect_boundary();
        let first = gate.status().unwrap();
        let paused = gate.change(&first.epoch, true).unwrap();
        assert_eq!(paused.active, 1);
        assert!(gate.acquire().is_err());
        drop(authorized);
        let status = gate.status().unwrap();
        assert_eq!(status.active, 0);
        assert!(status.unproved_completion);
        let reopen = gate.change(&status.epoch, false).unwrap();
        assert!(reopen.unproved_completion);
        drop(gate.acquire().unwrap());
        assert!(gate.status().unwrap().unproved_completion);
        assert_ne!(Admission::default().status().unwrap().epoch, reopen.epoch);
    }

    #[test]
    fn maintenance_foreign_or_partial_completion_is_never_a_drain_proof() {
        let v = serde_json::json!({"state":"settled","lane_id":"original","chat_id":"chat",
            "project_id":null,"account_id":"acct","user_message_id":"user","parent_message_id":"parent"});
        assert!(exact_completion(&v, "original"));
        assert!(!exact_completion(&v, "different"));
        assert!(!exact_completion(
            &serde_json::json!({"state":"settled","lane_id":"original"}),
            "original"
        ));
        assert!(!exact_completion(
            &serde_json::json!({"state":"in_progress","lane_id":"original"}),
            "original"
        ));
        assert!(exact_completion(
            &serde_json::json!({"state":"rejected","executed":false,"lane_id":"original"}),
            "original"
        ));
    }
}
