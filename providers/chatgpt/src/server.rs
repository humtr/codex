//! Unified localhost-only HTTP router composing:
//! - `GET /healthz`
//! - Type 1 OpenAI Responses API: `GET /v1/models`, `POST /v1/responses`
//! - Local authenticated `/control/*` control plane for `@TermuxChatGPT`
//! - Optional capability-scoped `/viewer/{capability}/{*path}` noVNC proxy

use crate::config::{HistoryConfig, McpConfig, ModelConfig};
use crate::control::{control_router, ControlState};
use crate::driver::DriverBackend;
use crate::error::Result;
use crate::maintenance::Admission;
use crate::responses::{handle_models, handle_responses_with_owner, ResponseThreadMap};
use crate::viewer::{viewer_router, ViewerSlot};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub(crate) const MAX_RESPONSES_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
struct AppState {
    driver: Arc<dyn DriverBackend>,
    admission: Arc<Admission>,
    model_cfg: Arc<ModelConfig>,
    history_cfg: Arc<HistoryConfig>,
    mcp_cfg: Arc<McpConfig>,
    threads: Arc<ResponseThreadMap>,
    catalog_path: Option<PathBuf>,
    sse_idle: Duration,
}

#[cfg(test)]
pub fn build_router(
    driver: Arc<dyn DriverBackend>,
    model_cfg: ModelConfig,
    history_cfg: HistoryConfig,
    control_token: String,
    viewer_slot: ViewerSlot,
) -> Router {
    build_router_with_threads(
        driver,
        model_cfg,
        history_cfg,
        McpConfig::default(),
        control_token,
        viewer_slot,
        ResponseThreadMap::default(),
        None,
        crate::stream::SSE_IDLE,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_router_with_threads(
    driver: Arc<dyn DriverBackend>,
    model_cfg: ModelConfig,
    history_cfg: HistoryConfig,
    mcp_cfg: McpConfig,
    control_token: String,
    viewer_slot: ViewerSlot,
    threads: ResponseThreadMap,
    catalog_path: Option<PathBuf>,
    sse_idle: Duration,
) -> Router {
    let model_cfg = Arc::new(model_cfg);
    let parallel_tool_calls = false;
    let threads = Arc::new(threads);
    let admission = Arc::new(Admission::default());
    let app_state = AppState {
        admission: Arc::clone(&admission),
        driver: Arc::clone(&driver),
        model_cfg: Arc::clone(&model_cfg),
        history_cfg: Arc::new(history_cfg),
        mcp_cfg: Arc::new(mcp_cfg),
        threads: Arc::clone(&threads),
        catalog_path: catalog_path.clone(),
        sse_idle,
    };
    let v1_router = Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/models", get(v1_models))
        .route(
            "/v1/responses",
            post(v1_responses).layer(DefaultBodyLimit::max(MAX_RESPONSES_BODY_BYTES)),
        )
        .with_state(app_state);

    let ctrl_router = control_router(ControlState {
        admission,
        driver,
        token: control_token.into(),
        threads,
        catalog_path,
        model_cfg,
        parallel_tool_calls,
    });

    v1_router
        .merge(ctrl_router)
        .merge(viewer_router(viewer_slot))
}

async fn healthz(State(st): State<AppState>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "chatgpt-provider",
        "version": env!("CARGO_PKG_VERSION"),
        "host_running": st.driver.host_running().await
    }))
}

async fn v1_models(State(st): State<AppState>) -> Json<Value> {
    handle_models(
        Arc::clone(&st.driver),
        &st.model_cfg,
        st.catalog_path.as_deref(),
        false,
    )
    .await
}

async fn v1_responses(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response> {
    let header_str = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    let session_hint = header_str("thread-id")
        .map(|tid| format!("thread:{tid}"))
        .or_else(|| header_str("session-id"));
    // Upstream carries the authoritative metadata in the request body; the
    // bounded HTTP header is a compatibility projection (and can be absent).
    let projected = headers
        .get("x-codex-turn-metadata")
        .map(|v| {
            v.to_str().map_err(|_| {
                crate::error::ProviderError::bad_request(
                    "invalid_turn_metadata",
                    "invalid metadata header encoding",
                )
            })
        })
        .transpose()?;
    let turn_metadata = crate::turn::resolve_turn_metadata(&body, projected)?;
    let operation = st.admission.acquire()?;
    handle_responses_with_owner(
        Arc::clone(&st.driver),
        &st.model_cfg,
        &st.history_cfg,
        &st.mcp_cfg,
        Arc::clone(&st.threads),
        session_hint,
        turn_metadata,
        st.sse_idle,
        body,
        Some(operation),
    )
    .await
}
