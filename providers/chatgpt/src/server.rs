//! Unified localhost-only HTTP router composing:
//! - `GET /healthz`
//! - Type 1 OpenAI Responses API: `GET /v1/models`, `POST /v1/responses`
//! - Local authenticated `/control/*` control plane for `@TermuxChatGPT`
//! - Optional capability-scoped `/viewer/{capability}/{*path}` noVNC proxy

use crate::config::{HistoryConfig, McpConfig, ModelConfig};
use crate::control::{control_router, ControlState};
use crate::driver::DriverBackend;
use crate::error::Result;
use crate::responses::{handle_models, ResponseThreadMap};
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
    let threads = Arc::new(ResponseThreadMap::default());
    for (route, cfg) in &history_cfg.producer_routes {
        threads
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(route, cfg))
            .unwrap();
    }
    build_router_with_threads(
        driver,
        model_cfg,
        history_cfg,
        McpConfig::default(),
        control_token,
        viewer_slot,
        threads,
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
    #[cfg(test)]
    if !history_cfg.producer_routes.is_empty() {
        driver.attach_test_store(Arc::clone(&threads));
    }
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
    bytes: axum::body::Bytes,
) -> Result<Response> {
    let retry = crate::producer::retry_requested(&headers)?;
    let body = crate::producer::strict_json(&bytes)?;
    let metadata = crate::producer::metadata(&headers, &body)?;
    let (original, route, access) = crate::producer::OriginalRequest::from_ingress(
        &headers,
        &body,
        &metadata,
        &st.history_cfg,
    )?;
    crate::responses::handle_original_responses(
        Arc::clone(&st.driver),
        &st.model_cfg,
        &st.history_cfg,
        &st.mcp_cfg,
        Arc::clone(&st.threads),
        original,
        route,
        access,
        Value::Object(metadata),
        st.sse_idle,
        body,
        retry,
    )
    .await
}
