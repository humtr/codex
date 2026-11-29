//! Authenticated local `/control/*` HTTP API (consumed by `@TermuxChatGPT`).
//!
//! Every `/control/*` endpoint requires `Authorization: Bearer <token>` matching
//! the `0600` token at `<state_dir>/control.token` in constant time.

use crate::catalog::sync_catalog_from_status;
use crate::config::constant_time_eq;
use crate::driver::DriverBackend;
use crate::error::{ProviderError, Result};
use crate::session::{ResponseThreadMap, TitleAdmission, TitleIntent};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone)]
pub struct ControlState {
    pub driver: Arc<dyn DriverBackend>,
    pub token: Arc<str>,
    pub catalog_path: Option<PathBuf>,
    pub parallel_tool_calls: bool,
    pub threads: Arc<ResponseThreadMap>,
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
        .route("/control/chats", get(list_chats))
        .route("/control/chats/{id}", get(read_chat))
        .route("/control/chats/{id}/rename", post(rename_chat))
        .route("/control/projects", get(list_projects).post(create_project))
        .route("/control/projects/{id}", get(read_project))
        .route("/control/send", post(send_message))
        .route("/control/observe", post(observe_chat))
        .route("/control/stop", post(stop_generation))
        .route(
            "/control/originals/{lane}",
            get(read_consumer_receipt).post(ack_consumer),
        )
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
struct ListChatsQuery {
    limit: Option<u64>,
    cursor: Option<String>,
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct ReadChatQuery {
    limit: Option<u64>,
    expected_account_id: Option<String>,
    expected_user_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameBody {
    title_attempt_id: String,
    phase: String,
    title_nonce: Option<String>,
    title: Option<String>,
    expected_account_id: Option<String>,
    expected_user_id: Option<String>,
    expected_project_id: Option<String>,
    #[serde(default)]
    strict_project: bool,
}

#[derive(Deserialize)]
struct ListProjectsQuery {
    metadata_only: Option<bool>,
    limit: Option<u64>,
    cursor: Option<String>,
    expected_account_id: Option<String>,
    expected_user_id: Option<String>,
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
    sync_catalog_from_status(st.catalog_path.as_deref(), &status, st.parallel_tool_calls);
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

fn is_safe_control_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
}

fn scoped_read_args(account: Option<String>, user: Option<String>) -> Result<Value> {
    match (account, user) {
        (None, None) => Ok(json!({})),
        (Some(account), Some(user))
            if is_safe_control_id(&account) && is_safe_control_id(&user) =>
        {
            Ok(json!({"expected_account_id":account,"expected_user_id":user}))
        }
        _ => Err(ProviderError::bad_request(
            "pinned_read_identity_invalid",
            "both exact account and user pins are required",
        )),
    }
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
    let mut args = scoped_read_args(q.expected_account_id, q.expected_user_id)?;
    args["chat_id"] = json!(id);
    args["limit"] = json!(limit);
    Ok(Json(st.driver.read_chat(args).await?))
}

const TITLE_MEDIA_TYPE: &str = "application/vnd.codex.title-v2";

async fn rename_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response> {
    require_bearer(&headers, &st.token)?;
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some(TITLE_MEDIA_TYPE)
    {
        return Ok((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({"state":"error","error":"title_authority_generation_mismatch"})),
        )
            .into_response());
    }
    let raw: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ProviderError::bad_request("invalid_rename_request", "invalid rename JSON"))?;
    let project_present = raw.get("expected_project_id").is_some();
    let body: RenameBody = serde_json::from_value(raw)
        .map_err(|_| ProviderError::bad_request("invalid_rename_request", "invalid rename JSON"))?;
    if !is_safe_control_id(&id)
        || body.title_attempt_id.len() != 64
        || !body
            .title_attempt_id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ProviderError::bad_request(
            "invalid_rename_request",
            "invalid title attempt identity",
        ));
    }
    if body.phase != "prepare" {
        let nonce = body
            .title_nonce
            .as_deref()
            .filter(|n| {
                n.len() == 32
                    && n.bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            .ok_or_else(|| {
                ProviderError::bad_request(
                    "invalid_rename_request",
                    "exact prepared title nonce required",
                )
            })?;
        if !matches!(body.phase.as_str(), "execute" | "observe")
            || body.title.is_some()
            || body.expected_account_id.is_some()
            || body.expected_user_id.is_some()
            || body.strict_project
            || project_present
        {
            return Err(ProviderError::bad_request(
                "invalid_rename_request",
                "execution/observation addresses only the exact original token",
            ));
        }
        // Every durable title transition participates in the same installed
        // generation fence as native turn admission. In particular, do not
        // record an attempted execution while activation owns the store.
        let permit = st.threads.activation_permit()?;
        return match st.threads.admit_title(
            &id,
            &body.title_attempt_id,
            nonce,
            body.phase == "observe",
        )? {
            TitleAdmission::Refused(receipt) => Ok(Json(receipt).into_response()),
            TitleAdmission::Existing(intent, nonce, receipt) => {
                if receipt["title_receipt_durable"] == true {
                    Ok(Json(receipt).into_response())
                } else {
                    Ok(Json(observe_title(&st, &intent, &nonce).await?).into_response())
                }
            }
            TitleAdmission::Start(intent, nonce) => {
                let pending = intent.pending(&nonce);
                // The prepared-token transition was fsynced before the
                // page invocation. HTTP cancellation cannot release it.
                let task = tokio::spawn(async move {
                    let _permit = permit;
                    let mut result =
                        match st.driver.rename_chat(intent.page_args(&nonce, false)).await {
                            Ok(result) => result,
                            Err(_) => return Ok(intent.pending(&nonce)),
                        };
                    if result["pre_dispatch"] == true
                        && matches!(
                            result["error"].as_str(),
                            Some(
                                "model_authority_generation_mismatch"
                                    | "title_authority_generation_mismatch"
                                    | "title_page_capacity"
                            )
                        )
                    {
                        result["title_attempt_id"] = json!(intent.title_attempt_id);
                        result["title_nonce"] = json!(nonce);
                        result["chat_id"] = json!(intent.chat_id);
                        result["title_effect_settled"] = json!(true);
                    }
                    st.threads.settle_title(&intent, &nonce, result)
                });
                Ok(Json(match task.await {
                    Ok(result) => result?,
                    Err(_) => pending,
                })
                .into_response())
            }
        };
    }
    if body.title_nonce.is_some() {
        return Err(ProviderError::bad_request(
            "invalid_rename_request",
            "preparation does not accept an execution token",
        ));
    }
    let title = body.title.as_deref().unwrap_or("").trim();
    let args = scoped_read_args(body.expected_account_id, body.expected_user_id)?;
    if body
        .expected_project_id
        .as_deref()
        .is_some_and(|p| !is_safe_control_id(p))
        || (body.expected_project_id.is_some() && !body.strict_project)
        || (body.strict_project && (!project_present || args["expected_account_id"].is_null()))
    {
        return Err(ProviderError::bad_request(
            "invalid_rename_scope",
            "strict project scope requires exact identity pins",
        ));
    }
    let intent = TitleIntent {
        title_attempt_id: body.title_attempt_id,
        chat_id: id,
        title: title.to_owned(),
        expected_account_id: args["expected_account_id"].as_str().map(str::to_owned),
        expected_user_id: args["expected_user_id"].as_str().map(str::to_owned),
        expected_project_id: body.expected_project_id,
        strict_project: body.strict_project,
    };
    if !intent.valid() {
        return Err(ProviderError::bad_request(
            "invalid_rename_request",
            "invalid title or scope",
        ));
    }
    let _permit = st.threads.activation_permit()?;
    Ok(Json(st.threads.prepare_title(&intent)?).into_response())
}

async fn observe_title(st: &ControlState, intent: &TitleIntent, nonce: &str) -> Result<Value> {
    match st.driver.rename_chat(intent.page_args(nonce, true)).await {
        Ok(result) => st.threads.settle_title(intent, nonce, result),
        Err(_) => Ok(intent.pending(nonce)),
    }
}

async fn list_projects(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Query(q): Query<ListProjectsQuery>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let mut args = scoped_read_args(q.expected_account_id, q.expected_user_id)?;
    args["limit"] = json!(limit);
    args["cursor"] = json!(q.cursor);
    Ok(Json(st.driver.list_projects(args).await?))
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
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let mut args = scoped_read_args(q.expected_account_id, q.expected_user_id)?;
    args["project_id"] = json!(id);
    args["limit"] = json!(limit);
    args["cursor"] = json!(q.cursor);
    args["metadata_only"] = json!(q.metadata_only);
    Ok(Json(st.driver.read_project(args).await?))
}

const PROJECT_MEDIA_TYPE: &str = "application/vnd.codex.project-v1";
async fn create_project(
    State(st): State<ControlState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some(PROJECT_MEDIA_TYPE)
    {
        return Err(ProviderError {
            code: "project_contract_required",
            detail: "stable original project operation contract required".to_owned(),
            status: StatusCode::UNSUPPORTED_MEDIA_TYPE,
            retry_after: None,
        });
    }
    let value = crate::producer::strict_json(&bytes)?;
    let request: crate::project::CreateRequest = serde_json::from_value(value).map_err(|_| {
        ProviderError::bad_request(
            "project_request_invalid",
            "invalid project original operation",
        )
    })?;
    Ok(Json(
        crate::project::create_owned(&st.threads, &st.driver, &request).await?,
    ))
}

const SELECTION_MEDIA_TYPE: &str = "application/vnd.codex.selection-v1";
const PINNED_USER_SELECTION_MEDIA_TYPE: &str = "application/vnd.codex.selection-v2";
const CONSUMER_SELECTION_MEDIA_TYPE: &str = "application/vnd.codex.selection-v3";
const CONSUMER_ACK_MEDIA_TYPE: &str = "application/vnd.codex.consumer-ack-v1";

async fn read_consumer_receipt(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(lane): Path<String>,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if !is_safe_control_id(&lane) {
        return Err(ProviderError::bad_request(
            "invalid_lane_id",
            "exact original lane required",
        ));
    }
    Ok(Json(st.threads.consumer_receipt(&lane)?))
}
async fn ack_consumer(
    State(st): State<ControlState>,
    headers: HeaderMap,
    Path(lane): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some(CONSUMER_ACK_MEDIA_TYPE)
        || !is_safe_control_id(&lane)
    {
        return Err(ProviderError::bad_request(
            "native_consumer_ack_invalid",
            "exact versioned consumer ACK required",
        ));
    }
    let ack = serde_json::from_value(crate::producer::strict_json(&bytes)?).map_err(|_| {
        ProviderError::bad_request("native_consumer_ack_invalid", "invalid exact consumer ACK")
    })?;
    Ok(Json(st.threads.acknowledge_consumer(&lane, &ack)?))
}

async fn send_message(
    State(st): State<ControlState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    require_bearer(&headers, &st.token)?;
    let media = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok());
    let consumer_version = media == Some(CONSUMER_SELECTION_MEDIA_TYPE);
    let pinned_user = media == Some(PINNED_USER_SELECTION_MEDIA_TYPE) || consumer_version;
    if !pinned_user && media != Some(SELECTION_MEDIA_TYPE) {
        return Ok((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({
                "state":"error","error":"model_authority_generation_mismatch","pre_dispatch":true
            })),
        )
            .into_response());
    }
    let body = crate::producer::strict_json(&bytes)?;
    let consumer = if consumer_version {
        let c: crate::session::NativeConsumer = serde_json::from_value(body["consumer"].clone())
            .map_err(|_| {
                ProviderError::bad_request(
                    "native_consumer_invalid",
                    "exact consumer obligation required",
                )
            })?;
        if !c.valid_admission() {
            return Err(ProviderError::bad_request(
                "native_consumer_invalid",
                "invalid consumer obligation",
            ));
        }
        Some(c)
    } else {
        if body.get("consumer").is_some() {
            return Err(ProviderError::bad_request(
                "native_consumer_invalid",
                "consumer obligation requires selection-v3",
            ));
        }
        None
    };
    if !body.is_object() || !body["lane_id"].as_str().is_some_and(is_safe_control_id) {
        return Err(ProviderError::bad_request(
            "invalid_lane_id",
            "send requires an original lane ID",
        ));
    }
    for name in ["strict_project", "orch_wake", "preserve_selection"] {
        if body.get(name).is_some_and(|v| !v.is_boolean()) {
            return Err(ProviderError::bad_request(
                "invalid_arguments",
                format!("{name} must be boolean"),
            ));
        }
    }
    if body["strict_project"] == true
        && (!body["expected_account_id"]
            .as_str()
            .is_some_and(is_safe_control_id)
            || body.get("project_id").is_none())
    {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "strict scope requires account and project binding",
        ));
    }
    // A v2 caller requires the complete original user/account/project
    // authority. A v1 request must not imply this stronger guarantee.
    if (pinned_user
        && (body["strict_project"] != true
            || !body["expected_user_id"]
                .as_str()
                .is_some_and(is_safe_control_id)))
        || (!pinned_user && !body["expected_user_id"].is_null())
    {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "pinned user selection requires selection-v2 and exact account, user and project",
        ));
    }
    for name in [
        "chat_id",
        "project_id",
        "expected_account_id",
        "expected_user_id",
    ] {
        if body
            .get(name)
            .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(is_safe_control_id))
        {
            return Err(ProviderError::bad_request(
                "invalid_arguments",
                format!("invalid {name}"),
            ));
        }
    }
    let prompt = body
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 64 * 1024)
        .ok_or_else(|| {
            ProviderError::bad_request("prompt_invalid", "prompt must be non-empty <= 64 KiB")
        })?;
    let wait_ms = body
        .get("wait_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000)
        .min(300_000);
    Ok(Json(
        st.driver
            .send_message(json!({
                "lane_id": body.get("lane_id"),
                "chat_id": body.get("chat_id"),
                "project_id": body.get("project_id"),
                "expected_account_id": body.get("expected_account_id"),
                "expected_user_id": body.get("expected_user_id"),
                "prompt": prompt,
                "model": body.get("model"),
                "reasoning_effort": body.get("reasoning_effort"),
                "wait_ms": wait_ms,
                "orch_wake": body["orch_wake"] == true,
                "strict_project": body["strict_project"] == true,
                "preserve_selection": body["preserve_selection"] == true,
                "consumer":consumer
            }))
            .await?,
    )
    .into_response())
}

const OBSERVATION_MEDIA_TYPE: &str = "application/vnd.codex.observation-v1";

async fn observe_chat(
    State(st): State<ControlState>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response> {
    require_bearer(&headers, &st.token)?;
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some(OBSERVATION_MEDIA_TYPE)
    {
        return Ok((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(json!({
                "state":"error","error":"observation_authority_generation_mismatch"
            })),
        )
            .into_response());
    }
    let body: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ProviderError::bad_request("invalid_arguments", "invalid observation JSON"))?;
    if !body.is_object() || body.get("local_only").is_some_and(|v| !v.is_boolean()) {
        return Err(ProviderError::bad_request(
            "invalid_arguments",
            "observation requires an object and boolean local_only",
        ));
    }
    for name in ["chat_id", "lane_id"] {
        if body
            .get(name)
            .is_some_and(|v| !v.is_null() && !v.as_str().is_some_and(is_safe_control_id))
        {
            return Err(ProviderError::bad_request(
                "invalid_arguments",
                format!("invalid {name}"),
            ));
        }
    }
    Ok(Json(
        st.driver
            .observe_chat(json!({
                "chat_id": body.get("chat_id"),
                "lane_id": body.get("lane_id"),
                "local_only": body["local_only"] == true
            }))
            .await?,
    )
    .into_response())
}

#[derive(Deserialize, Default)]
struct StopGenerationBody {
    chat_id: Option<String>,
    lane_id: Option<String>,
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
    Ok(Json(
        st.driver
            .stop_generation(json!({
                "chat_id": body.chat_id,
                "lane_id": body.lane_id,
                "all": body.all.unwrap_or(false),
            }))
            .await?,
    ))
}

async fn get_viewer(State(st): State<ControlState>, headers: HeaderMap) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    Ok(Json(st.driver.viewer_info().await?))
}

async fn open_viewer(State(st): State<ControlState>, headers: HeaderMap) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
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
    crate::host::open_android_url(&prefix, &url).await?;
    Ok(Json(json!({
        "state": "ok",
        "viewer_open_requested": true,
        "url": url
    })))
}

async fn restart_host(State(st): State<ControlState>, headers: HeaderMap) -> Result<Json<Value>> {
    require_bearer(&headers, &st.token)?;
    Ok(Json(st.driver.restart_host().await?))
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
    Ok(Json(
        st.driver
            .register_connector(json!({
                "name": name,
                "tunnel_id": tunnel_id,
                "description": description,
                "account_id": body.account_id,
                "sku": body.sku,
                "refresh": body.refresh.unwrap_or(true),
            }))
            .await?,
    ))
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
    Ok(Json(
        st.driver
            .refresh_connector(json!({
                "connector_id": id,
                "account_id": body.account_id,
                "sku": body.sku,
                "link_if_missing": body.link_if_missing.unwrap_or(false),
            }))
            .await?,
    ))
}
