//! Provider project identity and single create owner. No name-based
//! recovery of an uncertain POST, no process-global unscoped name cache.
use crate::{
    driver::DriverBackend,
    error::{ProviderError, Result},
    session::{sha256_bytes, ResponseThreadMap},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerIdentity {
    pub account_id: String,
    pub user_id: String,
}
impl OwnerIdentity {
    pub fn valid(&self) -> bool {
        crate::producer::token(&self.account_id) && crate::producer::token(&self.user_id)
    }
    pub async fn current(driver: &Arc<dyn DriverBackend>) -> Result<Self> {
        let status = driver.account_status().await?;
        let owner = Self {
            account_id: status["account"]["account_id"]
                .as_str()
                .unwrap_or("")
                .to_owned(),
            user_id: status["account"]["id"].as_str().unwrap_or("").to_owned(),
        };
        if status["state"] != "ok"
            || status["auth_state"] != "authenticated"
            || status["pinned_send"] != true
            || !owner.valid()
        {
            return Err(ProviderError::unavailable(
                "project_owner_unavailable",
                "verified native account and user required",
            ));
        }
        Ok(owner)
    }
    fn matches(&self, v: &Value) -> bool {
        v["identity_verified"] == true
            && v["account_id"] == self.account_id
            && v["user_id"] == self.user_id
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRequest {
    pub operation_id: String,
    pub name: String,
    pub instructions: Option<String>,
    pub memory_scope: Option<String>,
    pub expected_account_id: Option<String>,
    pub expected_user_id: Option<String>,
}
impl CreateRequest {
    pub fn valid(&self) -> bool {
        crate::producer::token(&self.operation_id)
            && !self.name.is_empty()
            && self.name.len() <= 120
            && self.name.trim() == self.name
            && !self.name.chars().any(char::is_control)
            && self
                .instructions
                .as_ref()
                .is_none_or(|s| s.len() <= 16384 && !s.contains('\0'))
            && self
                .memory_scope
                .as_deref()
                .is_none_or(|s| matches!(s, "unset" | "project_v2"))
            && self.expected_account_id.is_some() == self.expected_user_id.is_some()
            && self
                .expected_account_id
                .as_deref()
                .is_none_or(crate::producer::token)
            && self
                .expected_user_id
                .as_deref()
                .is_none_or(crate::producer::token)
    }
    pub fn fingerprint(&self) -> [u8; 32] {
        sha256_bytes(&serde_json::to_vec(self).expect("typed project request"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateRecord {
    pub operation_id: String,
    pub fingerprint: [u8; 32],
    pub owner: OwnerIdentity,
    pub name: String,
    pub assigned_id: Option<String>,
    pub verified: bool,
}
impl CreateRecord {
    pub fn valid(&self) -> bool {
        crate::producer::token(&self.operation_id)
            && self.owner.valid()
            && !self.name.is_empty()
            && self.name.len() <= 120
            && self
                .assigned_id
                .as_deref()
                .is_none_or(crate::producer::token)
            && (!self.verified || self.assigned_id.is_some())
    }
    pub fn response(&self) -> Value {
        json!({"state":if self.verified {"ok"} else {"pending"},"operation_id":self.operation_id,
            "project_id":self.assigned_id,"name":self.name,"account_id":self.owner.account_id,
            "user_id":self.owner.user_id,"identity_verified":self.verified,
            "project_receipt_durable":true,"project_effect_settled":self.verified})
    }
}

fn uncertain() -> ProviderError {
    ProviderError::unavailable(
        "project_create_reconciliation_required",
        "original project creation outcome is uncertain; do not create again",
    )
}
fn lookup_error() -> ProviderError {
    ProviderError::unavailable(
        "project_lookup_unavailable",
        "complete exact account-scoped project evidence unavailable",
    )
}

pub async fn read_existing(
    driver: &Arc<dyn DriverBackend>,
    owner: &OwnerIdentity,
    id: &str,
) -> Result<Value> {
    if !crate::producer::token(id) {
        return Err(lookup_error());
    }
    let v = driver
        .read_project(json!({"project_id":id,"metadata_only":true,
        "expected_account_id":owner.account_id,"expected_user_id":owner.user_id}))
        .await?;
    if v["state"] != "ok"
        || v["project_id"] != id
        || !owner.matches(&v)
        || !v["name"].as_str().is_some_and(|s| !s.is_empty())
    {
        return Err(lookup_error());
    }
    Ok(v)
}

/// Absence is only established at the end of a fully validated page chain.
/// Duplicate exact names or IDs are not a create grant.
pub async fn lookup_name(
    driver: &Arc<dyn DriverBackend>,
    owner: &OwnerIdentity,
    name: &str,
) -> Result<Option<String>> {
    let mut cursor: Option<String> = None;
    let mut cursors = HashSet::new();
    let mut ids = HashSet::new();
    let mut found = None;
    for _ in 0..64 {
        let v = driver
            .list_projects(json!({"limit":100,"cursor":cursor,
            "expected_account_id":owner.account_id,"expected_user_id":owner.user_id}))
            .await?;
        if v["state"] != "ok" || !owner.matches(&v) {
            return Err(lookup_error());
        }
        let rows = v["projects"]
            .as_array()
            .filter(|a| a.len() <= 100)
            .ok_or_else(lookup_error)?;
        for p in rows {
            let id = p["id"]
                .as_str()
                .filter(|s| crate::producer::token(s))
                .ok_or_else(lookup_error)?;
            let pname = p["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(lookup_error)?;
            if !ids.insert(id.to_owned()) {
                return Err(lookup_error());
            }
            if pname == name {
                if found.is_some() {
                    return Err(ProviderError::unavailable(
                        "project_lookup_ambiguous",
                        "multiple exact project names in this owner scope",
                    ));
                }
                found = Some(id.to_owned());
            }
        }
        match v.get("next_cursor") {
            Some(Value::Null) => return Ok(found),
            Some(Value::String(c))
                if !c.is_empty() && c.len() <= 1024 && cursors.insert(c.clone()) =>
            {
                cursor = Some(c.clone())
            }
            _ => return Err(lookup_error()),
        }
    }
    Err(lookup_error())
}

/// The only Provider entry for a project POST. The historical record is
/// checked before obtaining a current account; assigned ID recovery is
/// read-only and can never invoke a second POST.
pub async fn create_owned(
    store: &ResponseThreadMap,
    driver: &Arc<dyn DriverBackend>,
    request: &CreateRequest,
) -> Result<Value> {
    if !request.valid() {
        return Err(ProviderError::bad_request(
            "project_request_invalid",
            "stable operation identity and valid project intent required",
        ));
    }
    let mut record = match store.project_original(request)? {
        Some(r) if r.verified => return Ok(r.response()),
        Some(r) if r.assigned_id.is_none() => return Err(uncertain()),
        Some(r) => r,
        None => {
            let owner = OwnerIdentity::current(driver).await?;
            if request
                .expected_account_id
                .as_ref()
                .is_some_and(|a| a != &owner.account_id)
                || request
                    .expected_user_id
                    .as_ref()
                    .is_some_and(|u| u != &owner.user_id)
            {
                return Err(ProviderError::unavailable(
                    "project_owner_mismatch",
                    "original expected native account or user unavailable",
                ));
            }
            let mut r = CreateRecord {
                operation_id: request.operation_id.clone(),
                fingerprint: request.fingerprint(),
                owner,
                name: request.name.clone(),
                assigned_id: None,
                verified: false,
            };
            let _lock = store.project_scope_lock(&r.owner, &r.name).await?;
            store.ensure_project_name_resolved(&r.owner, &r.name)?;
            if lookup_name(driver, &r.owner, &r.name).await?.is_some() {
                return Err(ProviderError::unavailable(
                    "project_name_exists",
                    "an existing project needs explicit existing-ID adoption; no create attempted",
                ));
            }
            store.reserve_project(&r)?;
            let result=driver.create_project(json!({"name":request.name,"instructions":request.instructions,"memory_scope":request.memory_scope,
                "expected_account_id":r.owner.account_id,"expected_user_id":r.owner.user_id})).await.map_err(|_|uncertain())?;
            // The page returns the assigned identity from the original
            // POST before any separate readback. Missing ID is uncertainty.
            let id = result["project_id"]
                .as_str()
                .filter(|s| crate::producer::token(s))
                .ok_or_else(uncertain)?;
            if result["state"] != "assigned"
                || result["account_id"] != r.owner.account_id
                || result["user_id"] != r.owner.user_id
            {
                return Err(uncertain());
            }
            r.assigned_id = Some(id.to_owned());
            store.record_project(&r)?;
            r
        }
    };
    let id = record.assigned_id.as_deref().ok_or_else(uncertain)?;
    let read = read_existing(driver, &record.owner, id)
        .await
        .map_err(|_| uncertain())?;
    if read["name"] != record.name
        || request.memory_scope.as_deref() == Some("project_v2")
            && read["memory_scope"] != "project_v2"
    {
        return Err(uncertain());
    }
    record.verified = true;
    store.record_project(&record)?;
    Ok(record.response())
}

pub fn automatic_operation_id(original_key: &str) -> String {
    let digest = sha256_bytes(original_key.as_bytes());
    format!(
        "responses-project-{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}
