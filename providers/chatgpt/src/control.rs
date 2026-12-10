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
    routing::{get, post, put},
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
        .route("/control/chats/{id}", get(read_chat))
        .route("/control/chats/{id}/binding", put(put_chat_binding))
        .route("/control/chats/{id}/rename", post(rename_chat))
        .route("/control/projects", get(list_projects).post(create_project))
        .route("/control/projects/{id}", get(read_project))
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
        .route("/control/connectors/{id}/refresh", post(refresh_connector))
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
    Ok(Json(
        st.driver
            .list_connectors(json!({
                "account_id": q.account_id,
                "sku": q.sku,
                "include_details": q.include_details.unwrap_or(true),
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
