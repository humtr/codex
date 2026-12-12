//! Authenticated local `/control/*` HTTP API (consumed by `@TermuxChatGPT`).
//!
//! Every `/control/*` endpoint requires `Authorization: Bearer <token>` matching
//! the `0600` token at `<state_dir>/control.token` in constant time.

use crate::config::{constant_time_eq, ModelConfig};
use crate::driver::DriverBackend;
use crate::error::{ProviderError, Result};
use crate::responses::{sync_catalog_from_status, ResponseThreadMap};
use crate::session::ThreadEntry;
use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct ControlState {
    pub driver: Arc<dyn DriverBackend>,
    pub(crate) admission: Arc<crate::maintenance::Admission>,
    pub token: Arc<str>,
    pub threads: Arc<ResponseThreadMap>,
    pub catalog_path: Option<PathBuf>,
    pub model_cfg: Arc<ModelConfig>,
    pub parallel_tool_calls: bool,
}

fn require_bearer(headers: &HeaderMap, expected: &str) -> Result<()> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| {
            ProviderError::unauthorized(
                "control_auth_required",
                "missing Authorization: Bearer <token> header",
            )
        })?;
    let provided = raw.strip_prefix("Bearer ").ok_or_else(|| {
        ProviderError::unauthorized(
            "control_auth_invalid",
            "Authorization header must use Bearer scheme",
        )
    })?;
    if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
        return Err(ProviderError::unauthorized(
            "control_auth_rejected",
            "invalid control bearer token",
        ));
    }
    Ok(())
}

pub fn control_router(state: ControlState) -> Router {
    Router::new()
        .route("/control/status", get(get_status))
        .route(
            "/control/admission",
            get(admission_status).post(change_admission),
        )
        .route("/control/chats", get(list_chats))
        .route("/control/chats/search", get(search_chats))
        .route(
            "/control/chats/{id}",
            get(read_chat).patch(update_chat).delete(delete_chat),
        )
        .route("/control/chats/{id}/binding", put(put_chat_binding))
        .route("/control/chats/{id}/rename", post(rename_chat))
        .route("/control/chats/{id}/branch", post(branch_chat))
        .route("/control/chats/{id}/files", get(list_chat_files))
        .route("/control/chats/{id}/lock", post(lock_chat))
        .route("/control/projects", get(list_projects).post(create_project))
        .route("/control/projects/memberships", post(project_memberships))
        .route(
            "/control/projects/{id}",
            get(read_project)
                .patch(update_project)
                .delete(delete_project),
        )
        .route("/control/projects/{id}/files", get(list_project_files))
        .route("/control/send", post(send_message))
        .route("/control/handoff", post(handoff))
        .route("/control/observe", post(observe_chat))
        .route("/control/stop", post(stop_generation))
        .route("/control/viewer", get(get_viewer))
        .route("/control/viewer/open", post(open_viewer))
        .route("/control/host/restart", post(restart_host))
        .route(
            "/control/connectors",
            get(list_connectors).post(register_connector),
        )
        .route(
            "/control/connectors/{id}",
            patch(update_connector).delete(delete_connector),
        )
        .route("/control/connectors/{id}/refresh", post(refresh_connector))
        .route("/control/connectors/{id}/actions", get(connector_actions))
        .route("/control/dots/primary", get(dot_primary))
        .route("/control/dots/{id}", get(dot_get))
        .route("/control/dots/{id}/threads", get(dot_threads))
        .route("/control/dots/{id}/activity", get(dot_activity))
        .route("/control/dots/{id}/runtime", post(dot_runtime))
        .route("/control/dots/{id}/thread", post(dot_start_thread))
        .route("/control/dots/{id}/dm", post(dot_dm))
        .route(
            "/control/dots/rooms/{room_id}/messages",
            get(dot_room_messages).post(dot_room_send),
        )
        .route(
            "/control/dots/{id}/automations",
            get(dot_automations_list).post(dot_automation_manage),
        )
        .route("/control/memories", get(list_memories))
        .route("/control/memories/{id}", delete(delete_memory))
        .route("/control/memories/{id}/status", patch(update_memory_status))
        .route(
            "/control/instructions",
            get(get_instructions).patch(update_instructions),
        )
        .route(
            "/control/automations",
            get(list_automations).post(manage_automation),
        )
        .route("/control/settings", get(get_user_settings))
        .route("/control/settings/model", patch(set_default_model))
        .route("/control/library/nodes", get(library_list))
        .route("/control/library/recents", get(library_recents))
        .route("/control/library/search", post(library_search))
        .route("/control/library/files/{id}", get(library_get_file))
        .route("/control/library/storage", get(library_storage))
        .route("/control/library/directories", post(library_mkdir))
        .route("/control/library/files/inline", post(library_write_inline))
        .route(
            "/control/library/items/{id}",
            patch(library_rename).delete(library_trash),
        )
        .route("/control/library/files/{id}/move", patch(library_move))
        .route("/control/library/files/{id}/restore", post(library_restore))
        .route(
            "/control/library/favorites",
            get(library_favorites).post(library_favorite_add),
        )
        .route(
            "/control/library/favorites/{id}",
            delete(library_favorite_remove),
        )
        .with_state(state)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeAdmission {
    epoch: String,
    paused: bool,
}

fn admission_report(
    st: &ControlState,
    status: crate::maintenance::AdmissionStatus,
) -> Result<Json<Value>> {
    let bindings = st.threads.pending_counts()?;
    let stable_pause = status.same_paused_snapshot(&st.admission.status()?);
    Ok(Json(json!({
        "scope": "this_provider_http",
        "admission": status,
        "bindings": bindings,
        "paused_snapshot_unchanged": stable_pause,
        "apphost_external_quiescence": "unverified",
        "mcp_receipt_quiescence": "unverified"
    })))
}

async fn admission_status(
    State(st): State<ControlState>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    admission_report(&st, st.admission.status()?)
}

async fn change_admission(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<ChangeAdmission>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    admission_report(&st, st.admission.change(&body.epoch, body.paused)?)
}

async fn guarded_value(
    st: &ControlState,
    effect: impl std::future::Future<Output = Result<Value>>,
) -> Result<Json<Value>> {
    let mut op = st.admission.acquire()?;
    op.mark_effect_boundary();
    let value = effect.await?;
    if matches!(
        value["state"].as_str(),
        Some("ok" | "rejected" | "settled" | "stopped" | "failed")
    ) && value["generating"] != true
    {
        op.prove_completion();
    }
    Ok(Json(value))
}

#[derive(Deserialize)]
struct ListChatsQuery {
    limit: Option<u64>,
    cursor: Option<String>,
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct ReadChatQuery {
    limit: Option<u64>,
}

#[derive(Deserialize)]
struct RenameBody {
    title: String,
}

#[derive(Deserialize)]
struct ListProjectsQuery {
    expected_account_id: Option<String>,
    limit: Option<u64>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct CreateProjectBody {
    expected_account_id: Option<String>,
    name: String,
    instructions: Option<String>,
    #[serde(default)]
    memory_scope: Option<String>,
}

#[derive(Deserialize)]
struct StatusQuery {
    account_only: Option<bool>,
}

async fn get_status(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<StatusQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if q.account_only == Some(true) {
        return Ok(Json(st.driver.account_status().await?));
    }
    let status = st.driver.status().await?;
    sync_catalog_from_status(
        st.catalog_path.as_deref(),
        &status,
        &st.model_cfg,
        st.parallel_tool_calls,
    );
    Ok(Json(status))
}

async fn list_chats(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<ListChatsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    Ok(Json(
        st.driver
            .list_chats(json!({
                "limit": limit,
                "cursor": q.cursor,
                "archived": q.archived.unwrap_or(false)
            }))
            .await?,
    ))
}

pub(crate) fn is_safe_control_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
}

fn binding_summary(
    account: Option<&str>,
    project: Option<&str>,
    current_node: Option<&str>,
    entry: Option<&ThreadEntry>,
) -> Value {
    json!({
        "account": account.or_else(|| entry.and_then(|e| e.account_id.as_deref())),
        "project": project.or_else(|| entry.and_then(|e| e.project_id.as_deref())),
        "current_node": current_node
            .or_else(|| entry.and_then(|e| e.native.as_ref()?.remote_head.as_deref())),
        "core": entry.and_then(|e| e.core_thread_id.as_deref()),
        "pending_lane": entry.and_then(|e| e.sending.as_ref().map(|p| p.lane_id.as_str())),
    })
}

async fn read_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<ReadChatQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if !is_safe_control_id(&id) {
        return Err(ProviderError::bad_request(
            "invalid_chat_id",
            "invalid chat id",
        ));
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let mut res = st
        .driver
        .read_chat(json!({ "chat_id": id, "limit": limit, "verify_account": true }))
        .await?;
    if res.get("state").and_then(Value::as_str) == Some("ok") {
        let acct = res
            .get("account_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let proj = res
            .get("gizmo_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let node = res
            .get("current_node")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let found = st.threads.find_by_chat(acct.as_deref(), &id);
        let summary = binding_summary(
            acct.as_deref(),
            proj.as_deref(),
            node.as_deref(),
            found.as_ref().map(|(_, e)| e),
        );
        if let Some(obj) = res.as_object_mut() {
            obj.insert("binding".to_owned(), summary);
        }
    }
    Ok(Json(res))
}

#[derive(Deserialize)]
struct ExpectedBinding {
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    core: Option<String>,
}

#[derive(Deserialize)]
struct PutBindingBody {
    expected: ExpectedBinding,
    core: String,
}

async fn put_chat_binding(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<PutBindingBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let _operation = st.admission.acquire()?;
    if !is_safe_control_id(&id) {
        return Err(ProviderError::bad_request(
            "invalid_chat_id",
            "invalid chat id",
        ));
    }
    if !is_safe_control_id(&body.core) {
        return Err(ProviderError::bad_request(
            "invalid_core_thread_id",
            "invalid core thread id",
        ));
    }
    let live = st
        .driver
        .read_chat(json!({ "chat_id": id, "binding_only": true, "verify_account": true }))
        .await?;
    if live.get("state").and_then(Value::as_str) != Some("ok") {
        return Err(ProviderError::unavailable(
            "chat_unavailable",
            live.get("detail")
                .and_then(Value::as_str)
                .unwrap_or("target chat is inaccessible on active account"),
        ));
    }
    let live_acct = live.get("account_id").and_then(Value::as_str);
    let live_proj = live.get("gizmo_id").and_then(Value::as_str);
    let live_head = live.get("current_node").and_then(Value::as_str);
    let saved = st.threads.bind_chat_conditional(
        &id,
        live_acct,
        live_proj,
        live_head,
        body.expected.account.as_deref(),
        body.expected.project.as_deref(),
        body.expected.head.as_deref(),
        body.expected.core.as_deref(),
        &body.core,
    )?;
    Ok(Json(json!({
        "state": "ok",
        "chat_id": id,
        "binding": binding_summary(live_acct, live_proj, live_head, Some(&saved))
    })))
}

async fn rename_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RenameBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let title = body.title.trim();
    if !is_safe_control_id(&id) || title.is_empty() || title.len() > 200 {
        return Err(ProviderError::bad_request(
            "invalid_rename_request",
            "chat_id and non-empty title <= 200 bytes required",
        ));
    }
    guarded_value(
        &st,
        st.driver
            .rename_chat(json!({ "chat_id": id, "title": title })),
    )
    .await
}

async fn list_projects(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<ListProjectsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_project_page_pin(&q)?;
    let limit = q.limit.unwrap_or(20);
    Ok(Json(
        st.driver
            .list_projects(json!({ "limit": limit, "cursor": q.cursor, "expected_account_id": q.expected_account_id }))
            .await?,
    ))
}

async fn read_project(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<ListProjectsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if !is_safe_control_id(&id) {
        return Err(ProviderError::bad_request(
            "invalid_project_id",
            "invalid project id",
        ));
    }
    validate_project_page_pin(&q)?;
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    Ok(Json(
        st.driver
            .read_project(json!({ "project_id": id, "limit": limit, "cursor": q.cursor, "expected_account_id": q.expected_account_id }))
            .await?,
    ))
}

async fn create_project(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<CreateProjectBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let name = body.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(ProviderError::bad_request(
            "invalid_project_name",
            "project name must be 1..=120 bytes",
        ));
    }
    if let Some(ref scope) = body.memory_scope {
        if !matches!(scope.as_str(), "unset" | "project_v2") {
            return Err(ProviderError::bad_request(
                "invalid_memory_scope",
                "memory_scope must be \"unset\" or \"project_v2\"",
            ));
        }
    }
    validate_account_pin(body.expected_account_id.as_deref())?;
    let mut params = json!({ "name": name, "instructions": body.instructions, "expected_account_id": body.expected_account_id });
    if let Some(ref scope) = body.memory_scope {
        params["memory_scope"] = json!(scope);
    }
    guarded_value(&st, st.threads.create_project(&st.driver, params)).await
}

fn validate_project_page_pin(q: &ListProjectsQuery) -> Result<()> {
    validate_account_pin(q.expected_account_id.as_deref())?;
    if q.cursor.as_deref().is_some_and(|cursor| !cursor.is_empty())
        && q.expected_account_id.is_none()
    {
        return Err(ProviderError::bad_request(
            "project_account_pin_required",
            "subsequent project pages require the original account_id",
        ));
    }
    Ok(())
}

fn validate_account_pin(pin: Option<&str>) -> Result<()> {
    if pin.is_some_and(|id| !is_safe_control_id(id)) {
        return Err(ProviderError::bad_request(
            "invalid_expected_account_id",
            "invalid account id",
        ));
    }
    Ok(())
}

fn pre_dispatch_bad_request(code: &str, detail: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "state": "rejected",
            "executed": false,
            "error": code,
            "detail": detail,
        })),
    )
}

fn control_user_uuid(lane: &str) -> String {
    // Immutable identity-domain bytes for existing and pending control
    // receipts. Renaming the domain would change remote retry identity.
    const CONTROL_USER_ID_DOMAIN: &str = "control-user-v1:";
    let hex = crate::session::sha256_hex(format!("{CONTROL_USER_ID_DOMAIN}{lane}").as_bytes());
    format!(
        "{}-{}-4{}-8{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

async fn send_message(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>)> {
    require_bearer(&headers, &st.token)?;
    for (field, code, detail) in [
        ("chat_id", "invalid_chat_id", "invalid identifier"),
        ("project_id", "invalid_project_id", "invalid identifier"),
        ("lane_id", "invalid_lane_id", "invalid lane_id"),
        (
            "expected_account_id",
            "invalid_expected_account_id",
            "expected_account_id must be a valid account id",
        ),
        (
            "expected_head",
            "invalid_expected_head",
            "invalid expected_head",
        ),
    ] {
        if body
            .get(field)
            .filter(|v| !v.is_null())
            .is_some_and(|v| !v.as_str().is_some_and(is_safe_control_id))
        {
            return Ok(pre_dispatch_bad_request(code, detail));
        }
    }
    let (requested_model, requested_effort) =
        match crate::catalog::selection_intent(&body["model"], &body["reasoning_effort"]) {
            Ok(intent) => intent,
            Err(err) => return Ok(pre_dispatch_bad_request(err.code, &err.detail)),
        };
    let Some(prompt) = body
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 64 * 1024)
    else {
        return Ok(pre_dispatch_bad_request(
            "prompt_invalid",
            "prompt must be non-empty <= 64 KiB",
        ));
    };
    let wait_ms = body
        .get("wait_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000)
        .min(300_000);
    let lane = match body["lane_id"].as_str() {
        Some(lane) => lane.to_owned(),
        None => format!("lane_{}", crate::config::random_hex(16)?),
    };
    let mut account = body["expected_account_id"].as_str();
    let mut project = body["project_id"].as_str();
    let bound = body["chat_id"]
        .as_str()
        .and_then(|chat| st.threads.find_by_chat(None, chat))
        .filter(|(_, entry)| entry.account_id.is_some());
    if let Some((_, entry)) = &bound {
        if account
            .zip(entry.account_id.as_deref())
            .is_some_and(|(a, b)| a != b)
        {
            return Ok(pre_dispatch_bad_request(
                "pinned_account_mismatch",
                "target has a different bound account",
            ));
        }
        if project.is_some() && project != entry.project_id.as_deref() {
            return Ok(pre_dispatch_bad_request(
                "pinned_project_mismatch",
                "target has a different bound project",
            ));
        }
        account = account.or(entry.account_id.as_deref());
        project = entry.project_id.as_deref();
    }
    let mut payload = json!({
        "lane_id": lane,
        "user_message_id": control_user_uuid(&lane),
        "chat_id": body.get("chat_id"),
        "project_id": project,
        "expected_account_id": account,
        "strict_project": bound.is_some(),
        "prompt": prompt,
        "model": requested_model,
        "reasoning_effort": requested_effort,
        "wait_ms": wait_ms
    });
    if let Some(eh) = body.get("expected_head").and_then(Value::as_str) {
        payload["expected_head"] = json!(eh);
    }
    let mut operation = match st.admission.acquire() {
        Ok(operation) => operation,
        Err(error) if error.code == "provider_admission_paused" => {
            let (_, Json(mut rejected)) = pre_dispatch_bad_request(error.code, &error.detail);
            rejected["lane_id"] = json!(lane);
            return Ok((error.status, Json(rejected)));
        }
        Err(error) => return Err(error),
    };
    operation.mark_effect_boundary();
    let res = st.driver.send_message(payload, None, None, None).await?;
    crate::driver::parse_turn_outcome(&res)?;
    if crate::maintenance::exact_completion(&res, &lane) {
        operation.prove_completion();
    }
    Ok((StatusCode::OK, Json(res)))
}

async fn handoff(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(request): Json<crate::compaction::Handoff>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if st.model_cfg.compaction.is_none() {
        return Err(ProviderError::unavailable(
            "compact_model_unconfigured",
            "manual handoff is not configured",
        ));
    }
    Ok(Json(
        crate::responses::handoff(st.driver, st.threads, &st.model_cfg, request, &st.admission)
            .await?,
    ))
}

async fn observe_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if let Some(cid) = body.get("chat_id").and_then(Value::as_str) {
        if !is_safe_control_id(cid) {
            return Err(ProviderError::bad_request(
                "invalid_chat_id",
                "invalid chat_id",
            ));
        }
    }
    if let Some(lid) = body.get("lane_id").and_then(Value::as_str) {
        if !is_safe_control_id(lid) {
            return Err(ProviderError::bad_request(
                "invalid_lane_id",
                "invalid lane_id",
            ));
        }
    }
    let mut params = json!({
        "chat_id": body.get("chat_id"), "lane_id": body.get("lane_id"),
        "local_only": body["local_only"] == true
    });
    for key in [
        "account_id",
        "project_id",
        "user_message_id",
        "parent_message_id",
    ] {
        if let Some(value) = body.get(key) {
            if !value.is_null() && !value.as_str().is_some_and(is_safe_control_id) {
                return Err(ProviderError::bad_request(
                    "invalid_operation_identity",
                    "invalid operation identity",
                ));
            }
            params[key] = value.clone();
        }
    }
    // Only a cold Control observation needs the lane-derived anchor.
    // The driver prefers an original live record; internal Core recovery
    // carries its own recorded identity and never enters this HTTP route.
    if let Some(lane) = params["lane_id"].as_str() {
        params["control_user_message_id"] = json!(control_user_uuid(lane));
    }
    Ok(Json(st.driver.observe_chat(params).await?))
}

#[derive(Deserialize, Default)]
struct StopGenerationBody {
    chat_id: Option<String>,
    lane_id: Option<String>,
    account_id: Option<String>,
    all: Option<bool>,
}

async fn stop_generation(
    State(st): State<ControlState>,
    headers: HeaderMap,
    body: Option<Json<StopGenerationBody>>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if let Some(cid) = body.chat_id.as_deref() {
        if !is_safe_control_id(cid) {
            return Err(ProviderError::bad_request(
                "invalid_chat_id",
                "invalid chat_id",
            ));
        }
    }
    if let Some(lid) = body.lane_id.as_deref() {
        if !is_safe_control_id(lid) {
            return Err(ProviderError::bad_request(
                "invalid_lane_id",
                "invalid lane_id",
            ));
        }
    }
    if body
        .account_id
        .as_deref()
        .is_some_and(|id| !is_safe_control_id(id))
    {
        return Err(ProviderError::bad_request(
            "invalid_account_id",
            "invalid account_id",
        ));
    }
    guarded_value(
        &st,
        st.driver.stop_generation(json!({
            "chat_id": body.chat_id,
            "lane_id": body.lane_id,
            "account_id": body.account_id,
            "all": body.all.unwrap_or(false),
        })),
    )
    .await
}

async fn get_viewer(State(st): State<ControlState>, headers: HeaderMap) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    Ok(Json(st.driver.viewer_info().await?))
}

async fn open_viewer(State(st): State<ControlState>, headers: HeaderMap) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let mut operation = st.admission.acquire()?;
    let info = st.driver.viewer_info().await?;
    let url = info
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ProviderError::unavailable(
                "viewer_unavailable",
                "viewer is not active (start host and ensure viewer assets are installed)",
            )
        })?
        .to_owned();
    let prefix = std::path::PathBuf::from(
        std::env::var_os("PREFIX")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/data/data/com.termux/files/usr".into()),
    );
    operation.mark_effect_boundary();
    crate::host::open_android_url(&prefix, &url).await?;
    operation.prove_completion();
    Ok(Json(json!({
        "state": "ok",
        "viewer_open_requested": true,
        "url": url
    })))
}

async fn restart_host(State(st): State<ControlState>, headers: HeaderMap) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    guarded_value(&st, st.driver.restart_host()).await
}

#[derive(Deserialize)]
struct ListConnectorsQuery {
    account_id: Option<String>,
    sku: Option<String>,
    include_details: Option<bool>,
    tunnel_id: Option<String>,
    tunnel_only: Option<bool>,
    include_actions: Option<bool>,
}

#[derive(Deserialize)]
struct RegisterConnectorBody {
    name: String,
    tunnel_id: String,
    description: Option<String>,
    account_id: Option<String>,
    sku: Option<String>,
    refresh: Option<bool>,
}

#[derive(Deserialize, Default)]
struct RefreshConnectorBody {
    account_id: Option<String>,
    sku: Option<String>,
    link_if_missing: Option<bool>,
}

fn is_valid_tunnel_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("tunnel_") else {
        return false;
    };
    let is_lower_alnum = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    if rest.len() == 32 && is_lower_alnum(rest) {
        return true;
    }
    if let Some((prefix, suffix)) = rest.split_once('_') {
        return prefix.len() == 4
            && suffix.len() == 32
            && is_lower_alnum(prefix)
            && is_lower_alnum(suffix);
    }
    false
}

async fn list_connectors(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<ListConnectorsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if let Some(aid) = q.account_id.as_deref() {
        if !is_safe_control_id(aid) {
            return Err(ProviderError::bad_request(
                "invalid_account_id",
                "invalid account_id",
            ));
        }
    }
    if let Some(tid) = q.tunnel_id.as_deref() {
        if !is_valid_tunnel_id(tid) {
            return Err(ProviderError::bad_request(
                "invalid_tunnel_id",
                "tunnel_id must match tunnel_[xxxx_]<32-lowercase-alnum>",
            ));
        }
    }
    Ok(Json(
        st.driver
            .list_connectors(json!({
                "account_id": q.account_id,
                "sku": q.sku,
                "include_details": q.include_details.unwrap_or(true),
                "tunnel_id": q.tunnel_id,
                "tunnel_only": q.tunnel_only.unwrap_or(false),
                "include_actions": q.include_actions.unwrap_or(true),
            }))
            .await?,
    ))
}

async fn register_connector(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<RegisterConnectorBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let name = body.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(ProviderError::bad_request(
            "invalid_connector_name",
            "connector name must be 1..=120 bytes",
        ));
    }
    let tunnel_id = body.tunnel_id.trim();
    if !is_valid_tunnel_id(tunnel_id) {
        return Err(ProviderError::bad_request(
            "invalid_tunnel_id",
            "tunnel_id must match tunnel_[xxxx_]<32-lowercase-alnum>",
        ));
    }
    if let Some(aid) = body.account_id.as_deref() {
        if !is_safe_control_id(aid) {
            return Err(ProviderError::bad_request(
                "invalid_account_id",
                "invalid account_id",
            ));
        }
    }
    let description = body.description.unwrap_or_default();
    if description.len() > 500 {
        return Err(ProviderError::bad_request(
            "invalid_connector_description",
            "description must be <= 500 bytes",
        ));
    }
    guarded_value(
        &st,
        st.driver.register_connector(json!({
            "name": name,
            "tunnel_id": tunnel_id,
            "description": description,
            "account_id": body.account_id,
            "sku": body.sku,
            "refresh": body.refresh.unwrap_or(true),
        })),
    )
    .await
}

async fn refresh_connector(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<RefreshConnectorBody>>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if !is_safe_control_id(&id) {
        return Err(ProviderError::bad_request(
            "invalid_connector_id",
            "invalid connector id",
        ));
    }
    let body = body.map(|Json(b)| b).unwrap_or_default();
    if let Some(aid) = body.account_id.as_deref() {
        if !is_safe_control_id(aid) {
            return Err(ProviderError::bad_request(
                "invalid_account_id",
                "invalid account_id",
            ));
        }
    }
    guarded_value(
        &st,
        st.driver.refresh_connector(json!({
            "connector_id": id,
            "account_id": body.account_id,
            "sku": body.sku,
            "link_if_missing": body.link_if_missing.unwrap_or(false),
        })),
    )
    .await
}

fn validate_opt_id(val: Option<&str>, code: &'static str, label: &str) -> Result<()> {
    if let Some(id) = val {
        if !is_safe_control_id(id) {
            return Err(ProviderError::bad_request(code, format!("invalid {label}")));
        }
    }
    Ok(())
}

fn validate_req_id(val: &str, code: &'static str, label: &str) -> Result<()> {
    if !is_safe_control_id(val) {
        return Err(ProviderError::bad_request(code, format!("invalid {label}")));
    }
    Ok(())
}

#[derive(Deserialize, Default)]
struct AccountOnlyQuery {
    account_id: Option<String>,
}

#[derive(Deserialize, Default)]
struct DeleteConnectorQuery {
    unlink_only: Option<bool>,
    account_id: Option<String>,
    sku: Option<String>,
    link_id: Option<String>,
}

async fn delete_connector(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DeleteConnectorQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_connector_id", "connector_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    validate_opt_id(q.link_id.as_deref(), "invalid_link_id", "link_id")?;
    guarded_value(
        &st,
        st.driver.control_op(
            "deleteConnector",
            json!({
                "connector_id": id,
                "unlink_only": q.unlink_only.unwrap_or(false),
                "account_id": q.account_id,
                "sku": q.sku,
                "link_id": q.link_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct UpdateConnectorBody {
    name: Option<String>,
    description: Option<String>,
    apps_privacy_control: Option<Value>,
    account_id: Option<String>,
    sku: Option<String>,
    link_id: Option<String>,
}

async fn update_connector(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateConnectorBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_connector_id", "connector_id")?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    validate_opt_id(body.link_id.as_deref(), "invalid_link_id", "link_id")?;
    if body.name.is_none() && body.description.is_none() && body.apps_privacy_control.is_none() {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "at least one of name, description, or apps_privacy_control is required",
        ));
    }
    if let Some(ref name) = body.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(ProviderError::bad_request(
                "invalid_connector_name",
                "name must be 1..=120 bytes",
            ));
        }
    }
    if let Some(ref desc) = body.description {
        if desc.len() > 500 {
            return Err(ProviderError::bad_request(
                "invalid_connector_description",
                "description must be <= 500 bytes",
            ));
        }
    }
    let mut params = json!({
        "connector_id": id,
        "account_id": body.account_id,
        "sku": body.sku,
        "link_id": body.link_id,
    });
    if let Some(name) = body.name {
        params["name"] = json!(name);
    }
    if let Some(description) = body.description {
        params["description"] = json!(description);
    }
    if let Some(privacy) = body.apps_privacy_control {
        params["apps_privacy_control"] = privacy;
    }
    guarded_value(&st, st.driver.control_op("updateConnector", params)).await
}

#[derive(Deserialize, Default)]
struct ConnectorActionsQuery {
    account_id: Option<String>,
    sku: Option<String>,
    link_id: Option<String>,
}

async fn connector_actions(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<ConnectorActionsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_connector_id", "connector_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    validate_opt_id(q.link_id.as_deref(), "invalid_link_id", "link_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "connectorActions",
                json!({
                    "connector_id": id,
                    "account_id": q.account_id,
                    "sku": q.sku,
                    "link_id": q.link_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
struct SearchChatsQuery {
    query: String,
    cursor: Option<String>,
}

async fn search_chats(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<SearchChatsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let query = q.query.trim();
    if query.is_empty() || query.len() > 256 {
        return Err(ProviderError::bad_request(
            "invalid_query",
            "query must be 1..=256 bytes",
        ));
    }
    Ok(Json(
        st.driver
            .control_op("searchChats", json!({ "query": query, "cursor": q.cursor }))
            .await?,
    ))
}

#[derive(Deserialize)]
struct UpdateChatBody {
    archived: Option<bool>,
    starred: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    project_id: Option<Option<String>>,
    expected_project_id: Option<String>,
}

fn deserialize_double_option<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

async fn update_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateChatBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_chat_id", "chat_id")?;
    validate_opt_id(
        body.expected_project_id.as_deref(),
        "invalid_project_id",
        "expected_project_id",
    )?;
    if body.archived.is_none() && body.starred.is_none() && body.project_id.is_none() {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "at least one of archived, starred, or project_id is required",
        ));
    }
    let mut params = json!({
        "chat_id": id,
        "expected_project_id": body.expected_project_id,
    });
    if let Some(archived) = body.archived {
        params["archived"] = json!(archived);
    }
    if let Some(starred) = body.starred {
        params["starred"] = json!(starred);
    }
    if let Some(project_opt) = body.project_id {
        if let Some(ref pid) = project_opt {
            validate_req_id(pid, "invalid_project_id", "project_id")?;
        }
        params["project_id"] = json!(project_opt);
    }
    guarded_value(&st, st.driver.control_op("updateChat", params)).await
}

#[derive(Deserialize, Default)]
struct DeleteChatQuery {
    delete_artifacts: Option<bool>,
}

async fn delete_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DeleteChatQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_chat_id", "chat_id")?;
    guarded_value(
        &st,
        st.driver.control_op(
            "deleteChat",
            json!({
                "chat_id": id,
                "delete_artifacts": q.delete_artifacts.unwrap_or(false),
            }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct BranchChatBody {
    message_id: String,
}

async fn branch_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<BranchChatBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_chat_id", "chat_id")?;
    validate_req_id(&body.message_id, "invalid_message_id", "message_id")?;
    guarded_value(
        &st,
        st.driver.control_op(
            "branchChat",
            json!({ "chat_id": id, "message_id": body.message_id }),
        ),
    )
    .await
}

#[derive(Deserialize, Default)]
struct PagedAccountQuery {
    limit: Option<u64>,
    cursor: Option<String>,
    account_id: Option<String>,
}

async fn list_chat_files(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PagedAccountQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_chat_id", "chat_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "listChatFiles",
                json!({
                    "chat_id": id,
                    "limit": q.limit.unwrap_or(50).clamp(1, 200),
                    "cursor": q.cursor,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
struct LockChatBody {
    locked: bool,
}

async fn lock_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<LockChatBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_chat_id", "chat_id")?;
    guarded_value(
        &st,
        st.driver
            .control_op("lockChat", json!({ "chat_id": id, "locked": body.locked })),
    )
    .await
}

#[derive(Deserialize)]
struct UpdateProjectBody {
    name: Option<String>,
    instructions: Option<String>,
    emoji: Option<String>,
    theme: Option<String>,
    memory_scope: Option<String>,
}

async fn update_project(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateProjectBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_project_id", "project_id")?;
    if body.name.is_none()
        && body.instructions.is_none()
        && body.emoji.is_none()
        && body.theme.is_none()
        && body.memory_scope.is_none()
    {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "at least one project field is required",
        ));
    }
    let mut params = json!({ "project_id": id });
    if let Some(name) = body.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(ProviderError::bad_request(
                "invalid_project_name",
                "name must be 1..=120 bytes",
            ));
        }
        params["name"] = json!(trimmed);
    }
    if let Some(instructions) = body.instructions {
        if instructions.len() > 16384 {
            return Err(ProviderError::bad_request(
                "invalid_instructions",
                "instructions must be <= 16384 bytes",
            ));
        }
        params["instructions"] = json!(instructions);
    }
    if let Some(emoji) = body.emoji {
        params["emoji"] = json!(emoji);
    }
    if let Some(theme) = body.theme {
        params["theme"] = json!(theme);
    }
    if let Some(memory_scope) = body.memory_scope {
        params["memory_scope"] = json!(memory_scope);
    }
    guarded_value(&st, st.driver.control_op("updateProject", params)).await
}

async fn delete_project(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_project_id", "project_id")?;
    guarded_value(
        &st,
        st.driver
            .control_op("deleteProject", json!({ "project_id": id })),
    )
    .await
}

#[derive(Deserialize)]
struct ProjectMembershipsBody {
    chat_ids: Vec<String>,
}

async fn project_memberships(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<ProjectMembershipsBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if body.chat_ids.is_empty() || body.chat_ids.len() > 100 {
        return Err(ProviderError::bad_request(
            "invalid_chat_ids",
            "chat_ids must contain 1..=100 IDs",
        ));
    }
    for cid in &body.chat_ids {
        validate_req_id(cid, "invalid_chat_id", "chat_id")?;
    }
    Ok(Json(
        st.driver
            .control_op("projectMemberships", json!({ "chat_ids": body.chat_ids }))
            .await?,
    ))
}

async fn list_project_files(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_project_id", "project_id")?;
    Ok(Json(
        st.driver
            .control_op("listProjectFiles", json!({ "project_id": id }))
            .await?,
    ))
}

async fn dot_primary(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op("dotPrimary", json!({ "account_id": q.account_id }))
            .await?,
    ))
}

#[derive(Deserialize, Default)]
struct DotGetQuery {
    include_status: Option<bool>,
    account_id: Option<String>,
}

async fn dot_get(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DotGetQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "dotGet",
                json!({
                    "dot_id": id,
                    "include_status": q.include_status.unwrap_or(false),
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

async fn dot_threads(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PagedAccountQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "dotThreads",
                json!({
                    "dot_id": id,
                    "limit": q.limit.unwrap_or(50).clamp(1, 100),
                    "cursor": q.cursor,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize, Default)]
struct DotActivityQuery {
    topic_id: Option<String>,
    limit: Option<u64>,
    cursor: Option<String>,
    account_id: Option<String>,
}

async fn dot_activity(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DotActivityQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    validate_opt_id(q.topic_id.as_deref(), "invalid_topic_id", "topic_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "dotActivity",
                json!({
                    "dot_id": id,
                    "topic_id": q.topic_id,
                    "limit": q.limit.unwrap_or(25).clamp(1, 100),
                    "cursor": q.cursor,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
struct DotRuntimeBody {
    action: String,
    clear_safety_flag: Option<bool>,
    account_id: Option<String>,
}

async fn dot_runtime(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DotRuntimeBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if !matches!(body.action.as_str(), "wake" | "pause" | "resume") {
        return Err(ProviderError::bad_request(
            "invalid_action",
            "action must be wake, pause, or resume",
        ));
    }
    guarded_value(
        &st,
        st.driver.control_op(
            "dotRuntime",
            json!({
                "dot_id": id,
                "action": body.action,
                "clear_safety_flag": body.clear_safety_flag.unwrap_or(false),
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize, Default)]
struct AccountOnlyBody {
    account_id: Option<String>,
}

async fn dot_start_thread(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<AccountOnlyBody>>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "dotStartThread",
            json!({ "dot_id": id, "account_id": body.account_id }),
        ),
    )
    .await
}

#[derive(Deserialize, Default)]
struct DotDmBody {
    text: Option<String>,
    account_id: Option<String>,
}

async fn dot_dm(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<DotDmBody>>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if let Some(ref text) = body.text {
        if text.len() > 32768 {
            return Err(ProviderError::bad_request(
                "invalid_text",
                "text must be <= 32768 bytes",
            ));
        }
    }
    guarded_value(
        &st,
        st.driver.control_op(
            "dotDm",
            json!({
                "dot_id": id,
                "text": body.text,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize, Default)]
struct RoomMessagesQuery {
    limit: Option<u64>,
    before: Option<String>,
    after: Option<String>,
    account_id: Option<String>,
}

async fn dot_room_messages(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(room_id): Path<String>,
    Query(q): Query<RoomMessagesQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&room_id, "invalid_room_id", "room_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "dotRoomMessages",
                json!({
                    "room_id": room_id,
                    "limit": q.limit.unwrap_or(25).clamp(1, 100),
                    "before": q.before,
                    "after": q.after,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
struct RoomSendBody {
    text: String,
    account_id: Option<String>,
}

async fn dot_room_send(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(room_id): Path<String>,
    Json(body): Json<RoomSendBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&room_id, "invalid_room_id", "room_id")?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if body.text.trim().is_empty() || body.text.len() > 32768 {
        return Err(ProviderError::bad_request(
            "invalid_text",
            "text must be 1..=32768 bytes",
        ));
    }
    guarded_value(
        &st,
        st.driver.control_op(
            "dotRoomSend",
            json!({
                "room_id": room_id,
                "text": body.text,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

async fn dot_automations_list(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<PagedAccountQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "dotAutomationsList",
                json!({
                    "dot_id": id,
                    "limit": q.limit.unwrap_or(50).clamp(1, 100),
                    "cursor": q.cursor,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
struct AutomationManageBody {
    action: String,
    automation_id: Option<String>,
    title: Option<String>,
    prompt: Option<String>,
    schedule: Option<String>,
    timezone: Option<String>,
    is_enabled: Option<bool>,
    notifications_enabled: Option<bool>,
    email_enabled: Option<bool>,
    account_id: Option<String>,
}

async fn dot_automation_manage(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AutomationManageBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_dot_id", "dot_id")?;
    validate_opt_id(
        body.automation_id.as_deref(),
        "invalid_automation_id",
        "automation_id",
    )?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if !matches!(body.action.as_str(), "create" | "set_status" | "remove") {
        return Err(ProviderError::bad_request(
            "invalid_action",
            "action must be create, set_status, or remove",
        ));
    }
    guarded_value(
        &st,
        st.driver.control_op(
            "dotAutomationManage",
            json!({
                "dot_id": id,
                "action": body.action,
                "automation_id": body.automation_id,
                "title": body.title,
                "prompt": body.prompt,
                "schedule": body.schedule,
                "timezone": body.timezone,
                "is_enabled": body.is_enabled,
                "notifications_enabled": body.notifications_enabled,
                "email_enabled": body.email_enabled,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

async fn list_memories(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op("listMemories", json!({ "account_id": q.account_id }))
            .await?,
    ))
}

async fn delete_memory(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_memory_id", "memory_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    guarded_value(
        &st,
        st.driver.control_op(
            "deleteMemory",
            json!({ "memory_id": id, "account_id": q.account_id }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct UpdateMemoryStatusBody {
    status: String,
    account_id: Option<String>,
}

async fn update_memory_status(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateMemoryStatusBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_memory_id", "memory_id")?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if body.status.trim().is_empty() || body.status.len() > 64 {
        return Err(ProviderError::bad_request(
            "invalid_status",
            "status must be 1..=64 bytes",
        ));
    }
    guarded_value(
        &st,
        st.driver.control_op(
            "updateMemoryStatus",
            json!({
                "memory_id": id,
                "status": body.status,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

async fn get_instructions(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op("getInstructions", json!({ "account_id": q.account_id }))
            .await?,
    ))
}

#[derive(Deserialize)]
struct UpdateInstructionsBody {
    about_user_message: Option<String>,
    about_model_message: Option<String>,
    enabled: Option<bool>,
    name_user_message: Option<String>,
    role_user_message: Option<String>,
    traits_model_message: Option<String>,
    other_user_message: Option<String>,
    account_id: Option<String>,
}

async fn update_instructions(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<UpdateInstructionsBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    let mut params = json!({ "account_id": body.account_id });
    let mut count = 0;
    for (k, v) in [
        ("about_user_message", body.about_user_message),
        ("about_model_message", body.about_model_message),
        ("name_user_message", body.name_user_message),
        ("role_user_message", body.role_user_message),
        ("traits_model_message", body.traits_model_message),
        ("other_user_message", body.other_user_message),
    ] {
        if let Some(s) = v {
            if s.len() > 8192 {
                return Err(ProviderError::bad_request(
                    "invalid_instructions",
                    format!("{k} must be <= 8192 bytes"),
                ));
            }
            params[k] = json!(s);
            count += 1;
        }
    }
    if let Some(enabled) = body.enabled {
        params["enabled"] = json!(enabled);
        count += 1;
    }
    if count == 0 {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "at least one instruction field is required",
        ));
    }
    guarded_value(&st, st.driver.control_op("updateInstructions", params)).await
}

#[derive(Deserialize, Default)]
struct ListAutomationsQuery {
    limit: Option<u64>,
    cursor: Option<String>,
    filter: Option<String>,
    account_id: Option<String>,
}

async fn list_automations(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<ListAutomationsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "listAutomations",
                json!({
                    "limit": q.limit.unwrap_or(25).clamp(1, 100),
                    "cursor": q.cursor,
                    "filter": q.filter,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

async fn manage_automation(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<AutomationManageBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(
        body.automation_id.as_deref(),
        "invalid_automation_id",
        "automation_id",
    )?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if !matches!(body.action.as_str(), "save" | "set_status" | "remove") {
        return Err(ProviderError::bad_request(
            "invalid_action",
            "action must be save, set_status, or remove",
        ));
    }
    guarded_value(
        &st,
        st.driver.control_op(
            "manageAutomation",
            json!({
                "action": body.action,
                "automation_id": body.automation_id,
                "title": body.title,
                "prompt": body.prompt,
                "schedule": body.schedule,
                "is_enabled": body.is_enabled,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

async fn get_user_settings(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op("getUserSettings", json!({ "account_id": q.account_id }))
            .await?,
    ))
}

#[derive(Deserialize)]
struct SetDefaultModelBody {
    model_slug: String,
    thinking_effort: Option<String>,
    account_id: Option<String>,
}

async fn set_default_model(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<SetDefaultModelBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&body.model_slug, "invalid_model_slug", "model_slug")?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "setDefaultModel",
            json!({
                "model_slug": body.model_slug,
                "thinking_effort": body.thinking_effort,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize, Default)]
struct LibraryListQuery {
    parent_directory_id: Option<String>,
    cursor: Option<String>,
    include_files: Option<bool>,
    account_id: Option<String>,
}

async fn library_list(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<LibraryListQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(
        q.parent_directory_id.as_deref(),
        "invalid_directory_id",
        "parent_directory_id",
    )?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "libraryList",
                json!({
                    "parent_directory_id": q.parent_directory_id,
                    "cursor": q.cursor,
                    "include_files": q.include_files.unwrap_or(true),
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

async fn library_recents(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<PagedAccountQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "libraryRecents",
                json!({
                    "limit": q.limit.unwrap_or(25).clamp(1, 100),
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize, Default)]
struct LibrarySearchBody {
    query: Option<String>,
    cursor: Option<String>,
    limit: Option<u64>,
    shared_only: Option<bool>,
    account_id: Option<String>,
}

async fn library_search(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<LibrarySearchBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    if let Some(ref query) = body.query {
        if query.len() > 256 {
            return Err(ProviderError::bad_request(
                "invalid_query",
                "query must be <= 256 bytes",
            ));
        }
    }
    Ok(Json(
        st.driver
            .control_op(
                "librarySearch",
                json!({
                    "query": body.query,
                    "cursor": body.cursor,
                    "limit": body.limit.unwrap_or(25).clamp(1, 100),
                    "shared_only": body.shared_only.unwrap_or(false),
                    "account_id": body.account_id,
                }),
            )
            .await?,
    ))
}

async fn library_get_file(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_file_id", "file_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "libraryGetFile",
                json!({ "file_id": id, "account_id": q.account_id }),
            )
            .await?,
    ))
}

async fn library_storage(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op("libraryStorage", json!({ "account_id": q.account_id }))
            .await?,
    ))
}

#[derive(Deserialize)]
struct LibraryMkdirBody {
    name: String,
    parent_directory_id: Option<String>,
    account_id: Option<String>,
}

async fn library_mkdir(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<LibraryMkdirBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if body.name.trim().is_empty() || body.name.len() > 200 {
        return Err(ProviderError::bad_request(
            "invalid_name",
            "name must be 1..=200 bytes",
        ));
    }
    validate_opt_id(
        body.parent_directory_id.as_deref(),
        "invalid_directory_id",
        "parent_directory_id",
    )?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryMkdir",
            json!({
                "name": body.name,
                "parent_directory_id": body.parent_directory_id,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct LibraryWriteInlineBody {
    file_name: String,
    content: String,
    directory_id: Option<String>,
    create_key: Option<String>,
    account_id: Option<String>,
}

async fn library_write_inline(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<LibraryWriteInlineBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if body.file_name.trim().is_empty() || body.file_name.len() > 200 {
        return Err(ProviderError::bad_request(
            "invalid_file_name",
            "file_name must be 1..=200 bytes",
        ));
    }
    if body.content.len() > 131_072 {
        return Err(ProviderError::bad_request(
            "content_too_large",
            "content must be <= 128 KiB",
        ));
    }
    validate_opt_id(
        body.directory_id.as_deref(),
        "invalid_directory_id",
        "directory_id",
    )?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryWriteInline",
            json!({
                "file_name": body.file_name,
                "content": body.content,
                "directory_id": body.directory_id,
                "create_key": body.create_key,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct LibraryRenameBody {
    kind: String,
    name: String,
    account_id: Option<String>,
}

async fn library_rename(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<LibraryRenameBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_item_id", "item_id")?;
    if !matches!(body.kind.as_str(), "file" | "directory") {
        return Err(ProviderError::bad_request(
            "invalid_kind",
            "kind must be file or directory",
        ));
    }
    if body.name.trim().is_empty() || body.name.len() > 200 {
        return Err(ProviderError::bad_request(
            "invalid_name",
            "name must be 1..=200 bytes",
        ));
    }
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryRename",
            json!({
                "item_id": id,
                "kind": body.kind,
                "name": body.name,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct LibraryMoveBody {
    directory_id: Option<String>,
    account_id: Option<String>,
}

async fn library_move(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<LibraryMoveBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_file_id", "file_id")?;
    validate_opt_id(
        body.directory_id.as_deref(),
        "invalid_directory_id",
        "directory_id",
    )?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryMove",
            json!({
                "file_id": id,
                "directory_id": body.directory_id,
                "account_id": body.account_id,
            }),
        ),
    )
    .await
}

#[derive(Deserialize)]
struct LibraryTrashQuery {
    kind: String,
    account_id: Option<String>,
}

async fn library_trash(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<LibraryTrashQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_item_id", "item_id")?;
    if !matches!(q.kind.as_str(), "file" | "directory") {
        return Err(ProviderError::bad_request(
            "invalid_kind",
            "kind must be file or directory",
        ));
    }
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryTrash",
            json!({
                "item_id": id,
                "kind": q.kind,
                "account_id": q.account_id,
            }),
        ),
    )
    .await
}

async fn library_restore(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<AccountOnlyBody>>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_file_id", "file_id")?;
    let body = body.map(|Json(b)| b).unwrap_or_default();
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryRestore",
            json!({ "file_id": id, "account_id": body.account_id }),
        ),
    )
    .await
}

async fn library_favorites(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<PagedAccountQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    Ok(Json(
        st.driver
            .control_op(
                "libraryFavorites",
                json!({
                    "limit": q.limit.unwrap_or(25).clamp(1, 100),
                    "cursor": q.cursor,
                    "account_id": q.account_id,
                }),
            )
            .await?,
    ))
}

#[derive(Deserialize)]
struct LibraryFavoriteAddBody {
    file_id: String,
    account_id: Option<String>,
}

async fn library_favorite_add(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Json(body): Json<LibraryFavoriteAddBody>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&body.file_id, "invalid_file_id", "file_id")?;
    validate_opt_id(
        body.account_id.as_deref(),
        "invalid_account_id",
        "account_id",
    )?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryFavoriteAdd",
            json!({ "file_id": body.file_id, "account_id": body.account_id }),
        ),
    )
    .await
}

async fn library_favorite_remove(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<AccountOnlyQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    validate_req_id(&id, "invalid_favorite_id", "favorite_id")?;
    validate_opt_id(q.account_id.as_deref(), "invalid_account_id", "account_id")?;
    guarded_value(
        &st,
        st.driver.control_op(
            "libraryFavoriteRemove",
            json!({ "favorite_id": id, "account_id": q.account_id }),
        ),
    )
    .await
}
