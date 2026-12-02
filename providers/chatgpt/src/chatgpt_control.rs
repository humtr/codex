//! Provider-owned wire contract, independent of optional consumers.
//! Consumers may reuse these pure types; they own their own workflow and
//! receipt policies. No executor, storage, or reverse dependency.
use serde_json::Value;

/// Native execution outcome. Readiness and transport failures are not outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Rejected,
    InProgress,
    Settled,
    Stopped,
    Failed,
    Unknown,
}

impl TurnOutcome {
    pub fn parse(value: &Value) -> Result<Self, &'static str> {
        let state: Self = serde_json::from_value(value["state"].clone())
            .map_err(|_| "missing or unrecognized native turn outcome")?;
        if (state == Self::Rejected) != (value["executed"] == false)
            || (matches!(
                state,
                Self::Rejected | Self::Settled | Self::Stopped | Self::Failed
            ) && value["generating"] == true)
        {
            return Err("contradictory native execution evidence");
        }
        Ok(state)
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Settled | Self::Stopped | Self::Failed)
    }
}

/// Identity resolved at the native first-dispatch boundary, not a planned parent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DispatchIdentity {
    pub account_id: String,
    pub project_id: Option<String>,
    pub chat_id: Option<String>,
    pub user_message_id: String,
    pub parent_message_id: String,
}

impl DispatchIdentity {
    pub fn valid(&self) -> bool {
        fn id(s: &str) -> bool {
            !s.is_empty()
                && s.len() <= 256
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        }
        id(&self.account_id)
            && id(&self.user_message_id)
            && id(&self.parent_message_id)
            && self.project_id.as_deref().is_none_or(id)
            && self.chat_id.as_deref().is_none_or(id)
    }
}

impl DispatchIdentity {
    /// Decode identity for the exact lane, including a rejected gate exchange.
    pub(crate) fn read(value: &Value, lane: &str) -> Option<Self> {
        if value["lane_id"] != lane
            || value.get("project_id").is_none()
            || value.get("chat_id").is_none()
        {
            return None;
        }
        let identity: Self = serde_json::from_value(value.clone()).ok()?;
        identity.valid().then_some(identity)
    }

    /// Extract evidence of admission. A rejected gate may carry identity
    /// for comparison with its original intent, before any remote effect.
    pub fn from_result(value: &Value, lane: &str) -> Option<Self> {
        let outcome = TurnOutcome::parse(value).ok()?;
        let identity = Self::read(value, lane)?;
        (outcome != TurnOutcome::Rejected && (!outcome.terminal() || identity.chat_id.is_some()))
            .then_some(identity)
    }

    pub fn agrees_with(&self, original: &Self) -> bool {
        self.account_id == original.account_id
            && self.project_id == original.project_id
            && self.user_message_id == original.user_message_id
            && self.parent_message_id == original.parent_message_id
            && original
                .chat_id
                .as_ref()
                .is_none_or(|chat| self.chat_id.as_ref() == Some(chat))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_outcome_and_origin_required() {
        assert!(TurnOutcome::parse(&json!({"state":"rejected"})).is_err());
        assert!(TurnOutcome::parse(&json!({"state":"settled","generating":true})).is_err());
        assert!(TurnOutcome::parse(&json!({"state":"settled","executed":false})).is_err());
        assert!(TurnOutcome::parse(&json!({"state":"ready"})).is_err());
        let mut receipt = json!({"state":"in_progress","lane_id":"lane",
            "account_id":"acct","project_id":null,"chat_id":null,
            "user_message_id":"user","parent_message_id":"parent"});
        let origin = DispatchIdentity::from_result(&receipt, "lane").unwrap();
        receipt["state"] = json!("settled");
        assert!(DispatchIdentity::from_result(&receipt, "lane").is_none());
        receipt["chat_id"] = json!("chat");
        assert!(DispatchIdentity::from_result(&receipt, "other-lane").is_none());
        assert!(DispatchIdentity::from_result(&receipt, "lane")
            .unwrap()
            .agrees_with(&origin));
        receipt["project_id"] = json!("other-project");
        assert!(!DispatchIdentity::from_result(&receipt, "lane")
            .unwrap()
            .agrees_with(&origin));
        receipt["state"] = json!("rejected");
        receipt["executed"] = json!(false);
        assert!(DispatchIdentity::read(&receipt, "lane").is_some());
        assert!(DispatchIdentity::from_result(&receipt, "lane").is_none());
    }
}
