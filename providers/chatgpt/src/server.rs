//! Unified localhost-only HTTP router composing:
//! - `GET /healthz`
//! - Type 1 OpenAI Responses API: `GET /v1/models`, `POST /v1/responses`
//! - Local authenticated `/control/*` control plane for `@TermuxChatGPT`
//! - Optional capability-scoped `/viewer/{capability}/{*path}` noVNC proxy

use crate::config::{HistoryConfig, McpConfig, ModelConfig};
use crate::control::{control_router, ControlState};
use crate::driver::DriverBackend;
use crate::error::Result;
use crate::responses::{handle_models, handle_responses_with_metadata, ResponseThreadMap};
use crate::viewer::{viewer_router, ViewerSlot};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone)]
struct AppState {
    driver: Arc<dyn DriverBackend>,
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
        Arc::new(ResponseThreadMap::default()),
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
    threads: Arc<ResponseThreadMap>,
    catalog_path: Option<PathBuf>,
    sse_idle: Duration,
) -> Router {
    let model_cfg = Arc::new(model_cfg);
    let parallel_tool_calls = false;
    let app_state = AppState {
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
        .route("/v1/responses", post(v1_responses))
        .with_state(app_state);

    let ctrl_router = control_router(ControlState {
        driver,
        token: control_token.into(),
        catalog_path,
        parallel_tool_calls,
        threads: Arc::clone(&threads),
    });

    v1_router
        .merge(ctrl_router)
        .merge(viewer_router(viewer_slot))
        .layer(middleware::from_fn_with_state(threads, activation_fence))
}

async fn activation_fence(
    State(threads): State<Arc<ResponseThreadMap>>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::GET && request.uri().path() == "/healthz" {
        return next.run(request).await;
    }
    // Keep the shared permit through all planning and synchronous
    // dispatch. The Responses owner task also retains its own permit
    // when it outlives the HTTP handler.
    let _permit = match threads.activation_permit() {
        Ok(permit) => permit,
        Err(err) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "state":"error","error":err.code,"detail":err.detail,"pre_dispatch":true
                })),
            )
                .into_response()
        }
    };
    next.run(request).await
}

async fn healthz(State(st): State<AppState>) -> Json<Value> {
    let mut health = st.threads.activation_status();
    health["ok"] = json!(true);
    health["service"] = json!("chatgpt-provider");
    health["version"] = json!(env!("CARGO_PKG_VERSION"));
    health["host_running"] = json!(st.driver.host_running().await);
    Json(health)
}

async fn v1_models(State(st): State<AppState>) -> Json<Value> {
    handle_models(Arc::clone(&st.driver), st.catalog_path.as_deref(), false).await
}

async fn v1_responses(
    State(st): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Response> {
    let session_hint = headers
        .get("thread-id")
        .or_else(|| headers.get("session-id"))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    // Upstream carries the authoritative metadata in the request body; the
    // bounded HTTP header is a compatibility projection (and can be absent).
    let parse_metadata = |s: &str| {
        serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
    };
    let mut turn_metadata = body["client_metadata"]["x-codex-turn-metadata"]
        .as_str()
        .and_then(parse_metadata)
        .or_else(|| {
            headers
                .get("x-codex-turn-metadata")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_metadata)
        });
    // The independently produced compatibility fields are not fields
    // inside the Codex-owned JSON blob. Normalize their proven wire
    // sources once, without deriving a model selection from them.
    let subagent = body["client_metadata"]["x-openai-subagent"]
        .as_str()
        .or_else(|| {
            headers
                .get("x-openai-subagent")
                .and_then(|v| v.to_str().ok())
        })
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let memgen = headers
        .get("x-openai-memgen-request")
        .and_then(|v| v.to_str().ok())
        == Some("true");
    if subagent.is_some() || memgen || turn_metadata.is_some() {
        let meta = turn_metadata.get_or_insert_with(|| serde_json::json!({}));
        let obj = meta.as_object_mut().expect("parsed metadata object");
        obj.remove("x-openai-subagent");
        obj.remove("x-openai-memgen-request");
        if let Some(source) = subagent {
            obj.insert("x-openai-subagent".into(), Value::String(source.into()));
        }
        if memgen {
            obj.insert("x-openai-memgen-request".into(), Value::Bool(true));
        }
    }
    handle_responses_with_metadata(
        Arc::clone(&st.driver),
        &st.model_cfg,
        &st.history_cfg,
        &st.mcp_cfg,
        Arc::clone(&st.threads),
        session_hint,
        turn_metadata,
        st.sse_idle,
        body,
    )
    .await
}
