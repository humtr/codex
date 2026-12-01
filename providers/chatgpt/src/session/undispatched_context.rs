//! Derived ordinary continuation across Originals with no Native dispatch.
//! The existing state owner retains every Original; this view stores no new fact.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct UndispatchedContext {
    pub(super) anchor: OriginalHead,
    pub(super) owner: crate::project::OwnerIdentity,
    pub(super) start: usize,
    pub(super) end: usize,
    input: NativeResponseInput,
    physical: crate::producer::PhysicalRollout,
    originals: Vec<OriginalOperation>,
    rejections: Vec<NativeRejection>,
    history: Vec<Value>,
}
impl UndispatchedContext {
    pub fn end(&self) -> usize {
        self.end
    }
    pub fn history(&self) -> &[Value] {
        &self.history
    }
    pub fn matches_projection(&self, entry: &ThreadEntry, canonical: &[Value]) -> bool {
        self.anchor.matches(entry)
            && self.start == entry.input_len
            && self.end < canonical.len()
            && prefix_extend([0; 32], &canonical[..self.start]) == entry.prefix_sha256
            && prefix_extend([0; 32], &canonical[..self.end]) == self.input.digest
    }
}
fn unavailable() -> ProviderError {
    ProviderError::unavailable(
        "native_reconciliation_required",
        "undispatched original history lacks exact non-dispatch and source continuity",
    )
}

impl OriginalOperation {
    // This is an immutable fact about this Original and all its attempts,
    // independent of the conversation's later current head. The full context
    // proof below additionally joins its frozen anchor and source interval.
    pub(super) fn undispatched_rejections<'a>(
        &self,
        data: &'a ThreadFile,
    ) -> Option<Vec<&'a NativeRejection>> {
        let intent = self.intent.as_ref()?;
        let rejected = self.result.as_ref().is_some_and(|result| {
            result.disposition == OriginalDisposition::NativeRejected
                && self.attempts.iter().any(|a| a.lane_id == self.lane_id)
        });
        if self.request.purpose != crate::producer::Purpose::Ordinary
            || intent.temporary
            || self.temporary_completed.is_some()
            || intent.prior.is_none()
            || matches!(
                intent.project_scope,
                crate::producer::ProjectScope::AuthorizedCreate { .. }
            )
            || !(self.is_pre_native(data) || rejected)
            || data.original_conflicted(self)
            || data
                .native_admissions
                .iter()
                .any(|a| self.owns_lane(&a.lane_id))
            || data
                .native_selections
                .iter()
                .any(|r| self.owns_lane(&r.lane_id))
        {
            return None;
        }
        self.attempts
            .iter()
            .map(|attempt| {
                let mut found = data
                    .native_rejections
                    .iter()
                    .filter(|r| r.lane_id == attempt.lane_id);
                let rejection = found.next()?;
                (found.next().is_none()
                    && !rejection.stopped
                    && !attempt.stop_confirmed
                    && self.matches_attempt(attempt)
                    && rejection.matches_admission(attempt))
                .then_some(rejection)
            })
            .collect()
    }
}

impl ResponseThreadMap {
    pub fn undispatched_context(
        &self,
        request: &crate::producer::OriginalRequest,
        evidence: Option<&crate::producer::ProducerEvidence>,
        canonical: &[Value],
    ) -> Result<Option<UndispatchedContext>> {
        let data = self.data.lock().map_err(|_| original_pending())?;
        Self::undispatched_context_for(&data, request, evidence, canonical)
    }

    pub(super) fn undispatched_context_for(
        data: &ThreadFile,
        request: &crate::producer::OriginalRequest,
        evidence: Option<&crate::producer::ProducerEvidence>,
        canonical: &[Value],
    ) -> Result<Option<UndispatchedContext>> {
        use crate::producer::Purpose;
        // An exact pre-native reentry must not count its own reservation as
        // a predecessor, just as compaction adoption excludes that operation.
        let history: Vec<_> = data
            .originals
            .iter()
            .filter(|o| o.request.same_thread(request) && !o.request.same_operation(request))
            .collect();
        if !history.last().is_some_and(|o| {
            o.is_pre_native(data)
                || o.result
                    .as_ref()
                    .is_some_and(|r| r.disposition == OriginalDisposition::NativeRejected)
        }) {
            return Ok(None);
        }
        let e = evidence.ok_or_else(unavailable)?;
        let physical = e.physical.as_ref().ok_or_else(unavailable)?;
        let thread = request
            .thread_key
            .strip_prefix("session:")
            .ok_or_else(unavailable)?;
        if request.purpose != Purpose::Ordinary
            || request
                .authority
                .as_ref()
                .is_none_or(|a| a.persistent.is_none())
            || request.window.as_deref() != Some(e.window.as_str())
            || request.turn_key
                != serde_json::to_string(&(thread, e.turn_id.as_str()))
                    .map_err(|_| unavailable())?
            || e.adoption.is_some()
            || data.thread_continuation_fenced(&request.thread_key)
        {
            return Err(unavailable());
        }
        let entry = data
            .entries
            .iter()
            .find(|(key, _)| key == &request.thread_key)
            .map(|(_, entry)| entry)
            .ok_or_else(unavailable)?;
        let anchor = OriginalHead::from_entry(entry)?;
        if entry.native.as_ref().is_none_or(|n| n.output_unavailable)
            || entry.input_len == 0
            || canonical.len() <= entry.input_len
            || prefix_extend([0; 32], &canonical[..entry.input_len]) != entry.prefix_sha256
            || data.native_admissions.iter().any(|a| {
                a.response_key.as_deref() == Some(request.thread_key.as_str())
                    || a.chat_id.as_deref() == Some(anchor.chat_id.as_str())
                    || a.source_chat.as_deref() == Some(anchor.chat_id.as_str())
            })
        {
            return Err(unavailable());
        }
        let pos = history
            .iter()
            .rposition(|o| o.response_id == anchor.response_id && o.lane_id == anchor.lane_id)
            .ok_or_else(unavailable)?;
        let settled = history[pos];
        if settled.request.purpose != Purpose::Ordinary
            || entry.account_id.as_deref() != Some(settled.owner.account_id.as_str())
            || !settled.request.same_authority(request)
            || settled
                .intent
                .as_ref()
                .and_then(|i| i.physical_rollout.as_ref())
                .is_none_or(|frozen| !physical.same_object(frozen))
            || settled
                .project
                .as_ref()
                .is_none_or(|p| p.project_id != entry.project_id)
            || !settled
                .result
                .as_ref()
                .is_some_and(|r| r.disposition == OriginalDisposition::Settled)
            || !data.native_selections.iter().any(|r| {
                r.lane_id == settled.lane_id
                    && !data.conflicted(r)
                    && r.outcome == NativeOutcome::Settled
                    && Self::response_matches_receipt(entry, r)
                    && r.selection.account_id == settled.owner.account_id
                    && r.selection.user_id.as_deref() == Some(settled.owner.user_id.as_str())
            })
            || pos + 1 == history.len()
        {
            return Err(unavailable());
        }
        let mut proof = UndispatchedContext {
            anchor,
            owner: settled.owner.clone(),
            start: entry.input_len,
            end: entry.input_len,
            input: NativeResponseInput {
                len: entry.input_len,
                digest: entry.prefix_sha256,
            },
            physical: physical.clone(),
            originals: Vec::new(),
            rejections: Vec::new(),
            history: Vec::new(),
        };
        let mut seen = HashSet::new();
        for o in &history[pos + 1..] {
            let intent = o.intent.as_ref().ok_or_else(unavailable)?;
            let rejections = o.undispatched_rejections(data).ok_or_else(unavailable)?;
            let input = intent.input.as_ref().ok_or_else(unavailable)?;
            let frozen = intent.physical_rollout.as_ref().ok_or_else(unavailable)?;
            let scope_matches = match &intent.project_scope {
                crate::producer::ProjectScope::Existing { project_id } => {
                    entry.project_id.as_ref() == Some(project_id)
                }
                crate::producer::ProjectScope::Unscoped => entry.project_id.is_none(),
                crate::producer::ProjectScope::AuthorizedCreate { .. } => false,
            };
            if o.request.purpose != Purpose::Ordinary
                || !o.request.same_authority(request)
                || o.request.turn_key == request.turn_key
                || o.owner != proof.owner
                || intent.prior.as_ref() != Some(&proof.anchor)
                || intent.parent != proof.anchor.head
                || !scope_matches
                || o.project
                    .as_ref()
                    .is_some_and(|p| p.project_id != entry.project_id)
                || !physical.same_object(frozen)
                || (o.request.window != request.window
                    && !o
                        .request
                        .window
                        .as_deref()
                        .is_some_and(|w| e.permits_hydration(w, frozen)))
                || input.len <= proof.end
                || input.len > canonical.len()
                || prefix_extend([0; 32], &canonical[..input.len]) != input.digest
            {
                return Err(unavailable());
            }
            proof.rejections.extend(rejections.into_iter().cloned());
            // Only exact, positively sourced genuine users can become this
            // historical range. Advancing the active tail never launders an
            // unsupported assistant, tool, developer or anonymous wire item.
            if o.covered.len() != input.len - proof.end {
                return Err(unavailable());
            }
            for (offset, value) in canonical[proof.end..input.len].iter().enumerate() {
                let index = proof.end + offset;
                let mut found = e.users.iter().filter(|(i, _)| *i == index);
                let (_, item) = found.next().ok_or_else(unavailable)?;
                if found.next().is_some()
                    || value["type"] != "message"
                    || value["role"] != "user"
                    || !item.genuine
                    || item.turn_id == e.turn_id
                    || o.request.turn_key
                        != serde_json::to_string(&(thread, item.turn_id.as_str()))
                            .map_err(|_| unavailable())?
                    || o.covered.iter().filter(|old| *old == item).count() != 1
                    || !seen.insert(item.id.clone())
                    || e.hidden_indices.contains(&index)
                    || e.context_indices.contains(&index)
                {
                    return Err(unavailable());
                }
                let mut quoted = value.clone();
                quoted["id"] = json!(item.id);
                quoted["source"] = json!({"thread_id":thread,"context_window_id":o.request.window,"turn_id":item.turn_id});
                proof.history.push(quoted);
            }
            proof.end = input.len;
            proof.input = input.clone();
            proof.originals.push((*o).clone());
        }
        if proof.end >= canonical.len()
            || !e.users.iter().any(|(i, item)| {
                *i >= proof.end
                    && item.genuine
                    && item.turn_id == e.turn_id
                    && !seen.contains(&item.id)
            })
        {
            return Err(unavailable());
        }
        Ok(Some(proof))
    }
}
