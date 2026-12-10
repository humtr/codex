//! Type 1 OpenAI-compatible `/v1/models` and `/v1/responses` HTTP handlers.
//!
//! Orchestrates `catalog`, `session`, `turn`, and `stream` so each user turn
//! delegates one turn to the native CompletionClient, which owns preparation
//! and dispatch, while ChatGPT executes registered remote MCP connectors.

#[cfg(test)]
use crate::catalog::CatalogModel;
pub use crate::catalog::{
    build_codex_model_catalog, fallback_catalog_models, normalize_catalog,
    sync_catalog_from_status, sync_model_catalog_file, validate_reasoning_effort,
};
pub use crate::session::ResponseThreadMap;

use crate::cdp::lane_channel;
use crate::compaction::{self, Handoff};
use crate::config::{random_hex, HistoryConfig, McpConfig, ModelConfig};
use crate::driver::{parse_turn_outcome, DriverBackend, TurnOutcome};
use crate::error::{ProviderError, Result};
use crate::session::{wire_uuid, DispatchIdentity, PendingSend, ThreadEntry, ThreadLease};
#[cfg(test)]
use crate::stream::SSE_IDLE;
use crate::stream::{
    estimate_tokens, format_sse_frame, MpscSseStream, ResponsesEncoder, TurnAssembly,
    RESPONSES_WAIT_MS, SSE_KEEPALIVE_INTERVAL, SSE_LIMIT,
};
use crate::turn::{
    build_utility_wire_messages, derive_auto_project_name, extract_workspace_cwd, request_route,
    RequestRoute, TurnPlan,
};
use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

pub async fn handle_models(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    catalog_path: Option<&Path>,
    parallel_tool_calls: bool,
) -> Json<Value> {
    let mut ids: Vec<String> = model_cfg.available.clone();
    if let Ok(st) = driver.catalog_status().await {
        if let Some(catalog) =
            crate::catalog::catalog_from_status(catalog_path, &st, model_cfg, parallel_tool_calls)
        {
            let visible: Vec<String> = catalog["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|entry| entry.get("visibility").and_then(Value::as_str) == Some("list"))
                .filter_map(|entry| entry.get("slug").and_then(Value::as_str))
                .map(ToOwned::to_owned)
                .collect();
            if !visible.is_empty() {
                ids = visible;
            }
        }
    }
    let data: Vec<Value> = ids
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "object": "model",
                "created": 0,
                "owned_by": "chatgpt-desktop"
            })
        })
        .collect();
    Json(json!({ "object": "list", "data": data }))
}

#[cfg(test)]
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub async fn handle_responses(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    body: Value,
) -> Result<Response> {
    handle_responses_with_metadata(
        driver,
        model_cfg,
        history_cfg,
        &McpConfig::default(),
        threads,
        session_hint,
        None,
        SSE_IDLE,
        body,
    )
    .await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn handle_responses_with_metadata(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    mcp_cfg: &McpConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    turn_metadata: Option<Value>,
    sse_idle: Duration,
    body: Value,
) -> Result<Response> {
    handle_responses_with_owner(
        driver,
        model_cfg,
        history_cfg,
        mcp_cfg,
        threads,
        session_hint,
        turn_metadata,
        sse_idle,
        body,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_responses_with_owner(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    mcp_cfg: &McpConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    turn_metadata: Option<Value>,
    sse_idle: Duration,
    body: Value,
    mut operation: Option<crate::maintenance::Operation>,
) -> Result<Response> {
    let (explicit_model, requested_effort) =
        crate::catalog::selection_intent(&body["model"], &body["reasoning"]["effort"])?;
    let requested_model = explicit_model
        .as_deref()
        .unwrap_or(&model_cfg.default)
        .to_owned();
    let route = request_route(turn_metadata.as_ref())?;
    if route == RequestRoute::Compaction {
        let metadata = turn_metadata.as_ref().expect("validated Core metadata");
        if metadata["request_kind"] != "compaction"
            || metadata["compaction"]["trigger"] != "manual"
            || metadata["compaction"]["phase"] != "standalone_turn"
        {
            return Err(ProviderError::bad_request(
                "manual_compaction_required",
                "only explicit Core /compact can prepare a ChatGPT handoff",
            ));
        }
        let turn = metadata["turn_id"]
            .as_str()
            .filter(|id| crate::control::is_safe_control_id(id))
            .ok_or_else(|| {
                ProviderError::bad_request(
                    "compact_input_invalid",
                    "manual compaction has no Core turn ID",
                )
            })?;
        let model = model_cfg.compaction.as_ref().ok_or_else(|| {
            ProviderError::unavailable(
                "compact_model_unconfigured",
                "configure model.compaction to use an independent Codex model",
            )
        })?;
        if let Some(op) = &mut operation {
            op.mark_effect_boundary();
        }
        let summary = compaction::summarize(model, &body).await?;
        if let Some(op) = &mut operation {
            op.prove_completion();
        }
        let id = compaction::local_response_id(turn, &summary);
        let mut encoder = ResponsesEncoder::new(id, requested_model);
        let mut assembly = TurnAssembly::new(true);
        let result =
            json!({"state":"settled","items":[{"id":"compaction","kind":"answer","text":summary}]});
        assembly.reconcile_settled(&result)?;
        let mut frames = encoder.start();
        let (closing, response) = encoder.finish(&mut assembly, &result);
        frames.extend(closing);
        if body["stream"].as_bool().unwrap_or(true) {
            return Ok((
                [(header::CONTENT_TYPE, "text/event-stream")],
                frames.iter().map(format_sse_frame).collect::<String>(),
            )
                .into_response());
        }
        return Ok(Json(response).into_response());
    }
    let utility = route == RequestRoute::Utility;
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(true);
    let resp_id = format!("resp_{}", random_hex(8)?);
    let lane_id = resp_id.clone();

    let preserve_text = utility
        || matches!(
            body["text"]["format"]["type"].as_str(),
            Some("json_schema" | "json_object")
        );
    let assembly = TurnAssembly::new(preserve_text);
    let mut encoder = ResponsesEncoder::new(
        resp_id.clone(),
        explicit_model.clone().unwrap_or_else(|| "unknown".into()),
    );
    encoder.input_tokens = estimate_tokens(&json!([body["input"], body["instructions"]]));

    if utility {
        let util_messages = build_utility_wire_messages(&body)?;
        let (util_project_id, util_account, temporary) = if let Some(pid) = history_cfg
            .utility_project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            (Some(pid.to_owned()), None, false)
        } else if let Some(pname) = history_cfg
            .utility_project_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(op) = &mut operation {
                op.mark_effect_boundary();
            }
            let (id, account) = threads
                .resolve_project_by_name(&driver, pname, Some("project_v2"))
                .await?;
            if let Some(op) = &mut operation {
                op.prove_completion();
            }
            (Some(id), Some(account), false)
        } else {
            (None, None, true)
        };
        let parent = wire_uuid()?;
        let send_payload = json!({
            "lane_id": lane_id,
            "chat_id": null,
            "project_id": util_project_id,
            "expected_account_id": util_account,
            "temporary": temporary,
            "prompt": "",
            "model": requested_model,
            "utility": true,
            "preserve_text": preserve_text,
            "native_candidate": {
                "messages": util_messages,
                "parent_message_id": parent
            },
            "wait_ms": RESPONSES_WAIT_MS
        });
        return dispatch_responses_turn(
            driver,
            None,
            send_payload,
            lane_id,
            assembly,
            encoder,
            stream,
            sse_idle,
            operation,
        )
        .await;
    }

    let (mut session_key, core_thread_id) = match session_hint {
        Some(hint) => {
            if let Some(tid) = hint.strip_prefix("thread:") {
                let tid = tid.to_owned();
                let key = (tid.len() <= 512).then(|| {
                    threads
                        .core_key(&tid)
                        .unwrap_or_else(|| format!("session:{tid}"))
                });
                (key, Some(tid))
            } else {
                let key = (hint.len() <= 512).then(|| format!("session:{hint}"));
                (key, None)
            }
        }
        None => (
            body.get("prompt_cache_key")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && s.len() <= 512)
                .map(|key| format!("session:{key}")),
            None,
        ),
    };
    if session_key.is_none() {
        if let Some(prev_id) = body.get("previous_response_id").and_then(Value::as_str) {
            session_key = threads
                .current_response_key(prev_id)
                .or_else(|| Some(format!("response:{prev_id}")));
        }
    }
    let session_key = session_key.unwrap_or_else(|| format!("response:{resp_id}"));
    let lease = threads.lease(&session_key)?;
    threads.check_key_health(&session_key)?;

    let mut prior = lease.entry();
    if let Some(pending) = prior.as_ref().and_then(|entry| entry.sending.as_ref()) {
        prior = reconcile_pending_send(&driver, &lease, pending).await?;
    }
    let mut expected_account = prior.as_ref().and_then(|e| e.account_id.clone());
    // Preserve a verified unprojected binding as well as a projected one.
    let inherited_project = prior
        .as_ref()
        .filter(|e| e.account_id.is_some() || e.project_id.is_some())
        .map(|e| e.project_id.clone());
    let requested_project = turn_metadata
        .as_ref()
        .and_then(|m| m.get("project_id"))
        .filter(|v| !v.is_null());
    let explicit_project = match requested_project {
        Some(v) => Some(
            v.as_str()
                .filter(|id| crate::control::is_safe_control_id(id))
                .ok_or_else(|| {
                    ProviderError::bad_request(
                        "invalid_project_id",
                        "explicit project_id is invalid",
                    )
                })?,
        ),
        None => None,
    };
    if let (Some(entry), Some(project)) = (prior.as_ref(), explicit_project) {
        if entry.project_id.as_deref() != Some(project) {
            let mut error = ProviderError::bad_request(
                "pinned_project_mismatch",
                "explicit project differs from bound project",
            );
            error.status = StatusCode::CONFLICT;
            return Err(error);
        }
    }
    let cwd = extract_workspace_cwd(&body, turn_metadata.as_ref());
    let plan = TurnPlan::prepare(&body, prior.as_ref(), cwd.as_deref(), mcp_cfg)?;
    if plan.fresh_handoff {
        prior = None;
    }

    let effective_project_id = if let Some(entry) = &prior {
        entry.project_id.clone()
    } else if let Some(project) = inherited_project {
        project
    } else if let Some(explicit) = explicit_project.or_else(|| {
        history_cfg
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }) {
        Some(explicit.to_owned())
    } else if let Some(pname) = history_cfg
        .project_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(op) = &mut operation {
            op.mark_effect_boundary();
        }
        let (id, account) = threads
            .resolve_project_by_name(&driver, pname, None)
            .await?;
        if let Some(op) = &mut operation {
            op.prove_completion();
        }
        expected_account = Some(account);
        Some(id)
    } else if history_cfg.auto_project {
        let auto_name = derive_auto_project_name(cwd.as_deref());
        if let Some(op) = &mut operation {
            op.mark_effect_boundary();
        }
        let (id, account) = threads
            .resolve_project_by_name(&driver, &auto_name, None)
            .await?;
        if let Some(op) = &mut operation {
            op.prove_completion();
        }
        expected_account = Some(account);
        Some(id)
    } else {
        None
    };

    lease.mark_sending(PendingSend {
        lane_id: lane_id.clone(),
        user_message_id: plan.last_user_message_id(),
        parent: None,
        chat_id: prior
            .as_ref()
            .map(|e| e.chat_id.clone())
            .filter(|s| !s.is_empty()),
        account_id: expected_account.clone(),
        project_id: effective_project_id.clone(),
        core_thread_id: core_thread_id.clone(),
        admitted: false,
        fresh_chat: false,
        input_len: plan.input_len,
        input_sha256: plan.input_digest,
        handoff_window: None,
    })?;

    let previous_origin = prior
        .as_ref()
        .and_then(|entry| entry.native.as_ref())
        .filter(|binding| binding.remote_head.as_deref().is_none_or(str::is_empty))
        .and_then(|binding| {
            Some(
                json!({ "user_message_id": binding.user_message_id.as_ref()?,
            "parent_message_id": binding.parent_message_id.as_ref()?, "fresh_chat": binding.fresh_chat }),
            )
        });
    let send_payload = json!({
        "lane_id": lane_id,
        "chat_id": prior.as_ref().map(|entry| &entry.chat_id),
        "expected_account_id": expected_account,
        "project_id": effective_project_id,
        "prompt": "",
        "model": explicit_model,
        "reasoning_effort": requested_effort,
        "preserve_text": preserve_text,
        "native_candidate": {
            "messages": plan.messages,
            "parent_message_id": plan.parent,
            "previous_origin": previous_origin
        },
        "wait_ms": RESPONSES_WAIT_MS
    });

    dispatch_responses_turn(
        driver,
        Some(lease),
        send_payload,
        lane_id,
        assembly,
        encoder,
        stream,
        sse_idle,
        operation,
    )
    .await
}

pub async fn handoff(
    driver: Arc<dyn DriverBackend>,
    threads: Arc<ResponseThreadMap>,
    model_cfg: &ModelConfig,
    request: Handoff,
    admission: &Arc<crate::maintenance::Admission>,
) -> Result<Value> {
    let invalid = || {
        ProviderError::bad_request(
            "handoff_source_invalid",
            "handoff must name one saved Core compaction",
        )
    };
    if !crate::control::is_safe_control_id(&request.thread_id)
        || !crate::control::is_safe_control_id(&request.turn_id)
        || request.window == 0
        || request.input_len == 0
        || request.model.trim().is_empty()
        || request.summary.trim().is_empty()
        || request.summary.len() > compaction::MAX_SUMMARY_BYTES
        || request.response_id != compaction::local_response_id(&request.turn_id, &request.summary)
    {
        return Err(invalid());
    }
    let lane = request.lane();
    let key = threads.core_key(&request.thread_id).ok_or_else(|| {
        ProviderError::bad_request(
            "handoff_binding_missing",
            "Core has no bound ChatGPT conversation",
        )
    })?;
    let receipt = |entry: &ThreadEntry| -> Result<Option<Value>> {
        let Some(last) = &entry.handoff else {
            return Ok(None);
        };
        if last.window < request.window {
            return Ok(None);
        }
        if last.window != request.window || last.lane != lane {
            return Err(invalid());
        }
        let Some(chat_id) = last.chat_id.as_deref().filter(|id| !id.is_empty()) else {
            return Err(ProviderError::unavailable(
                "handoff_terminal_failure",
                "original handoff ended without a successful transfer",
            ));
        };
        Ok(Some(
            json!({"state":"settled","chat_id":chat_id,"lane_id":lane}),
        ))
    };
    let lease = threads.lease(&key)?;
    threads.check_key_health(&key)?;
    let mut entry = lease.entry().ok_or_else(invalid)?;
    if let Some(result) = receipt(&entry)? {
        return Ok(result);
    }
    if let Some(pending) = &entry.sending {
        let original = pending.lane_id == lane;
        entry = reconcile_pending_send(&driver, &lease, pending)
            .await?
            .ok_or_else(invalid)?;
        if let Some(result) = receipt(&entry)? {
            return Ok(result);
        }
        if original {
            return Err(ProviderError::unavailable(
                "handoff_unresolved",
                "original handoff was not confirmed",
            ));
        }
    }
    let account = entry.account_id.ok_or_else(|| {
        ProviderError::bad_request(
            "handoff_account_unknown",
            "source ChatGPT account has not been verified",
        )
    })?;
    let user = wire_uuid()?;
    let parent = wire_uuid()?;
    let effort = validate_reasoning_effort(request.reasoning_effort.as_deref())?;
    let operation = admission.acquire()?;
    lease.mark_sending(PendingSend {
        lane_id: lane.clone(),
        user_message_id: Some(user.clone()),
        parent: None,
        chat_id: None,
        account_id: Some(account.clone()),
        project_id: entry.project_id.clone(),
        core_thread_id: Some(request.thread_id.clone()),
        admitted: false,
        fresh_chat: false,
        input_len: request.input_len,
        input_sha256: request.input_sha256,
        handoff_window: Some(request.window),
    })?;
    let payload = json!({
        "lane_id":lane, "chat_id":null, "expected_account_id":account, "project_id":entry.project_id,
        "model":request.model, "reasoning_effort":effort,
        "preserve_text":true, "wait_ms":RESPONSES_WAIT_MS,
        "native_candidate":{"messages":[{"id":user,"role":"user","parts":[request.summary]}],
                            "parent_message_id":parent}
    });
    let delivery = dispatch_responses_turn(
        driver,
        Some(lease),
        payload,
        lane.clone(),
        TurnAssembly::new(true),
        ResponsesEncoder::new(lane.clone(), model_cfg.default.clone()),
        false,
        crate::stream::SSE_IDLE,
        Some(operation),
    )
    .await;
    threads.check_key_health(&key)?;
    if let Some(result) = threads
        .get(&key)
        .as_ref()
        .map(receipt)
        .transpose()?
        .flatten()
    {
        return Ok(result);
    }
    delivery?;
    Err(ProviderError::unavailable(
        "handoff_unresolved",
        "original handoff is still pending",
    ))
}

async fn reconcile_pending_send(
    driver: &Arc<dyn DriverBackend>,
    lease: &ThreadLease,
    pending: &PendingSend,
) -> Result<Option<ThreadEntry>> {
    let target_chat = pending.chat_id.as_deref();
    let mut query = json!({ "lane_id": pending.lane_id, "chat_id": target_chat });
    if pending.admitted {
        query["account_id"] = json!(pending.account_id);
        query["project_id"] = json!(pending.project_id);
        query["user_message_id"] = json!(pending.user_message_id);
        query["parent_message_id"] = json!(pending.parent);
        if pending.fresh_chat {
            query["fresh_chat"] = json!(true);
        }
    }
    let (reason, retry_after) = match driver.observe_chat(query).await {
        Ok(obs) if obs["lane_id"] == pending.lane_id => {
            match TurnOutcome::parse(&obs) {
                Ok(TurnOutcome::Rejected) if !pending.admitted => {
                    lease.reject_pending(&pending.lane_id, &obs)?;
                    return Ok(lease.entry());
                }
                // Once the gate identity is durable, only its original live
                // ACK exchange can qualify a refusal as nonexecution. A later
                // rejected snapshot alone cannot undo a possible ACK/effect.
                Ok(TurnOutcome::Rejected) => {}
                Ok(outcome) if pending.admitted => {
                    if outcome.terminal() {
                        return lease.commit_pending(&pending.lane_id, &obs, None).map(Some);
                    }
                    if let Some(identity) = DispatchIdentity::from_result(&obs, &pending.lane_id) {
                        lease.refine_identity(&pending.lane_id, &identity)?;
                    }
                }
                _ => {}
            }
            (
                obs["error"].as_str().map(|code| {
                    match obs["detail"].as_str().filter(|detail| !detail.is_empty()) {
                        Some(detail) => format!("{code}: {detail}"),
                        None => code.to_owned(),
                    }
                }),
                obs["retry_after"].as_str().map(ToOwned::to_owned),
            )
        }
        Err(err) => (
            Some(format!("{}: {}", err.code, err.detail)),
            err.retry_after,
        ),
        _ => (None, None),
    };
    let mut err = crate::error::ProviderError::bad_request(
        "response_pending_unknown",
        format!(
            "previous transmission on this session is unresolved (lane_id={}, chat_id={}, cause={}); observe remote chat before sending again",
            pending.lane_id,
            lease.entry().and_then(|e| e.sending).and_then(|p| p.chat_id).as_deref().unwrap_or("unknown"),
            reason.as_deref().unwrap_or("unproved_outcome")
        ),
    ).with_retry_after(retry_after);
    err.status = StatusCode::CONFLICT;
    Err(err)
}

#[allow(clippy::too_many_arguments)]
fn settle_and_commit(
    driver_res: &Value,
    assembly: &mut TurnAssembly,
    encoder: &mut ResponsesEncoder,
    delivery_error: Option<ProviderError>,
    lease: Option<&ThreadLease>,
    lane_id: &str,
) -> Result<(Vec<Value>, Value)> {
    // Only the owner's typed outcome can settle or clear the pending effect.
    // Neither output projection nor an error code determines execution.
    let outcome = parse_turn_outcome(driver_res)?;
    if outcome == TurnOutcome::Rejected {
        if let Some(lease) = lease {
            lease.reject_pending(lane_id, driver_res).map_err(|error| ProviderError {
                detail: format!("original lane {lane_id} proved nonexecution; pending settlement failed: {}", error.detail),
                ..error
            })?;
        }
    }
    let owner_error = || {
        crate::stream::classify_driver_error(
            driver_res["error"]
                .as_str()
                .unwrap_or("completion_outcome_unknown"),
            driver_res["detail"]
                .as_str()
                .unwrap_or("native turn result is unavailable"),
            driver_res["retry_after"].as_str().map(ToOwned::to_owned),
        )
    };
    let reconciled = match outcome {
        TurnOutcome::Settled if driver_res["error"].is_string() => Err(owner_error()),
        TurnOutcome::Settled => assembly.reconcile_settled(driver_res),
        TurnOutcome::InProgress => Err(crate::error::ProviderError::unavailable(
            "chatgpt_response_in_progress",
            "ChatGPT response is still in progress",
        )),
        TurnOutcome::Stopped => Err(crate::error::ProviderError::unavailable(
            "chatgpt_generation_stopped",
            "ChatGPT generation was stopped",
        )),
        TurnOutcome::Rejected | TurnOutcome::Failed | TurnOutcome::Unknown => Err(owner_error()),
    };
    let finished = match (reconciled, delivery_error) {
        (Err(err), _) => Err(err),
        (Ok(()), Some(err)) => Err(err),
        (Ok(()), None) => Ok(encoder.finish(assembly, driver_res)),
    };
    if outcome.terminal() {
        if let Some(lease) = lease {
            let output = finished
                .as_ref()
                .ok()
                .and_then(|(_, response)| response["output"].as_array())
                .and_then(|items| {
                    items
                        .iter()
                        .filter_map(|item| crate::turn::canonical_item(item).transpose())
                        .collect::<Result<Vec<_>>>()
                        .ok()
                });
            lease.commit_pending(lane_id, driver_res, output.as_deref())?;
        }
    }
    finished
}

/// Delivery is attached to one turn, not its execution owner. Dropping or
/// failing it never implicitly stops an operation.
enum Delivery {
    Sse(mpsc::Sender<String>),
    Json(oneshot::Sender<Result<Value>>),
    Detached,
}

impl Delivery {
    async fn closed(&mut self) {
        match self {
            Self::Sse(tx) => tx.closed().await,
            Self::Json(tx) => tx.closed().await,
            Self::Detached => std::future::pending().await,
        }
    }

    fn detach(&mut self, encoder: &mut ResponsesEncoder, error: ProviderError) {
        match std::mem::replace(self, Self::Detached) {
            Self::Sse(tx) => {
                let _ = tx.try_send(format_sse_frame(&encoder.failed(error)));
            }
            Self::Json(tx) => {
                let _ = tx.send(Err(error));
            }
            Self::Detached => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_responses_turn(
    driver: Arc<dyn DriverBackend>,
    lease: Option<ThreadLease>,
    send_payload: Value,
    lane_id: String,
    mut assembly: TurnAssembly,
    mut encoder: ResponsesEncoder,
    stream: bool,
    sse_idle: Duration,
    mut operation: Option<crate::maintenance::Operation>,
) -> Result<Response> {
    let (mut delivery, sse_rx, json_rx) = if stream {
        let (tx, rx) = mpsc::channel::<String>(32);
        (Delivery::Sse(tx), Some(rx), None)
    } else {
        let (tx, rx) = oneshot::channel();
        (Delivery::Json(tx), None, Some(rx))
    };
    tokio::spawn(async move {
        if let Some(op) = &mut operation {
            op.mark_effect_boundary();
        }
        let (event_tx, mut event_rx) = lane_channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        // JSON and SSE use the same native observation and settlement path.
        let mut turn = driver.send_message(
            send_payload,
            Some(event_tx),
            lease.as_ref(),
            stream.then_some(stop_rx),
        );
        let mut pending_frames = VecDeque::new();
        if stream {
            pending_frames.extend(encoder.start().iter().map(format_sse_frame));
        }
        let mut keepalive = tokio::time::interval_at(
            tokio::time::Instant::now() + SSE_KEEPALIVE_INTERVAL,
            SSE_KEEPALIVE_INTERVAL,
        );
        let idle = tokio::time::sleep(sse_idle);
        let limit = tokio::time::sleep(SSE_LIMIT);
        tokio::pin!(idle, limit);
        let mut event_open = true;
        let mut delivery_error = None;
        let outcome = loop {
            // A single pending frame batch and the existing bounded lane
            // mailbox provide backpressure without blocking owner observation.
            let sse = match &delivery {
                Delivery::Sse(tx) => Some(tx.clone()),
                _ => None,
            };
            let attached = !matches!(delivery, Delivery::Detached);
            let error = tokio::select! {
                biased;
                result = &mut turn => break result,
                _ = &mut limit, if attached => Some(ProviderError::unavailable(
                    "chatgpt_stream_limit", "response delivery exceeded two hours")),
                _ = delivery.closed(), if attached => {
                    // Only SSE peer closure is the qualified native interrupt
                    // convention. JSON loss detaches delivery, not execution.
                    if sse.is_some() { let _ = stop_tx.send(true); }
                    Some(ProviderError::unavailable("chatgpt_delivery_closed", "client disconnected"))
                }
                _ = &mut idle, if attached => Some(ProviderError::unavailable(
                    if pending_frames.is_empty() {"chatgpt_stream_idle"} else {"chatgpt_delivery_backpressure"},
                    if !pending_frames.is_empty() {"response delivery blocked".to_owned()}
                    else if sse_idle.as_secs() > 0 { format!("no upstream event within {}s",sse_idle.as_secs()) }
                    else { format!("no upstream event within {}ms",sse_idle.as_millis()) })),
                event = event_rx.recv(), if event_open && pending_frames.is_empty() => {
                    if let Some(event) = event {
                        idle.as_mut().reset(tokio::time::Instant::now() + sse_idle);
                        let change = assembly.apply_event(event);
                        if sse.is_some() {
                            pending_frames.extend(encoder.flush_update(&mut assembly, change).iter().map(format_sse_frame));
                        }
                        None
                    } else { event_open = false; None }
                }
                sent = async {
                    sse.as_ref().unwrap().send(pending_frames.front().unwrap().clone()).await
                }, if sse.is_some() && !pending_frames.is_empty() => {
                    if sent.is_ok() { pending_frames.pop_front(); None }
                    else {
                        let _ = stop_tx.send(true);
                        Some(ProviderError::unavailable("chatgpt_delivery_closed", "client disconnected"))
                    }
                }
                _ = keepalive.tick(), if sse.is_some() && pending_frames.is_empty() => {
                    pending_frames.push_back(format_sse_frame(&encoder.keepalive()));
                    None
                }
            };
            if let Some(error) = error {
                delivery_error = Some(error.clone());
                delivery.detach(&mut encoder, error);
                pending_frames.clear();
                // Delivery deadlines do not cancel the original turn.
                // Keep the same owner future and lease until the driver returns.
            }
        };
        let exact_terminal = outcome
            .as_ref()
            .is_ok_and(|value| crate::maintenance::exact_completion(value, &lane_id));
        let result = outcome.and_then(|settled| {
            while let Ok(event) = event_rx.try_recv() {
                let change = assembly.apply_event(event);
                if matches!(&delivery, Delivery::Sse(_)) {
                    pending_frames.extend(
                        encoder
                            .flush_update(&mut assembly, change)
                            .iter()
                            .map(format_sse_frame),
                    );
                }
            }
            settle_and_commit(
                &settled,
                &mut assembly,
                &mut encoder,
                delivery_error,
                lease.as_ref(),
                &lane_id,
            )
        });
        // No delivery write owns the session after the original result
        // was committed (or its unresolved intent retained).
        drop(turn);
        let pending_protected = lease
            .as_ref()
            .and_then(ThreadLease::entry)
            .is_some_and(|e| e.sending.is_some());
        if let Some(op) = &mut operation {
            if exact_terminal && !pending_protected {
                op.prove_completion();
            }
        }
        drop(lease);
        drop(operation);
        match delivery {
            Delivery::Sse(tx) => {
                let frames = match result {
                    Ok((frames, _)) => frames,
                    Err(err) => vec![encoder.failed(err)],
                };
                pending_frames.extend(frames.iter().map(format_sse_frame));
                // The binding is already committed; closing or a final write
                // timeout must not issue a stop or trigger redispatch.
                let deadline = limit.deadline().min(idle.deadline());
                let _ = tokio::time::timeout_at(deadline, async {
                    for frame in pending_frames {
                        if tx.send(frame).await.is_err() {
                            break;
                        }
                    }
                })
                .await;
            }
            Delivery::Json(tx) => {
                let _ = tx.send(result.map(|(_, response)| response));
            }
            Delivery::Detached => {}
        }
    });

    if let Some(rx) = sse_rx {
        Ok((
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            Body::from_stream(MpscSseStream { rx }),
        )
            .into_response())
    } else {
        let value = json_rx
            .expect("JSON delivery receiver")
            .await
            .map_err(|_| {
                ProviderError::unavailable(
                    "chatgpt_observer_lost",
                    "turn observation ended without a result",
                )
            })??;
        Ok((StatusCode::OK, Json(value)).into_response())
    }
}

use axum::body::Body;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::{ItemOrder, StreamEvent, StreamItemKind};
    use crate::stream::ContentState;
    use crate::turn::{format_mcp_bridge_directive, TurnPlan};

    #[test]
    fn model_catalog_omits_unverified_context_and_compaction_limits() {
        let models = vec![
            CatalogModel {
                slug: "gpt-6-2".into(),
                title: Some("GPT-6.2".into()),
                description: Some("Flagship".into()),
                tags: vec![],
                supported_efforts: None,
                default_effort: None,
            },
            CatalogModel {
                slug: "gpt-6-2-thinking".into(),
                title: Some("GPT-6.2".into()),
                description: None,
                tags: vec![],
                supported_efforts: None,
                default_effort: None,
            },
            CatalogModel {
                slug: "gpt-6.2-sol-wm".into(),
                title: Some("GPT-6.2 Sol".into()),
                description: None,
                tags: vec![],
                supported_efforts: None,
                default_effort: None,
            },
        ];
        let catalog = build_codex_model_catalog(&models, &ModelConfig::default(), false);
        let list = catalog["models"].as_array().unwrap();
        let entry = list.iter().find(|m| m["slug"] == "gpt-6-2").unwrap();
        assert_eq!(entry["visibility"], "list");
        assert!(entry.get("context_window").is_none());
        assert!(entry.get("effective_context_window_percent").is_none());
        assert!(entry.get("auto_compact_token_limit").is_none());
        assert_eq!(entry["supports_parallel_tool_calls"], false);
        assert_eq!(entry["supports_reasoning_summary_parameter"], true);
        let wm = list.iter().find(|m| m["slug"] == "gpt-6.2-sol-wm").unwrap();
        assert_eq!(wm["visibility"], "hide");
    }

    #[test]
    fn utility_detection_excludes_compaction_and_normal_turns() {
        for (metadata, expected) in [
            (None, RequestRoute::Ordinary),
            (
                Some(json!({"request_kind":"turn","thread_source":"thread_title"})),
                RequestRoute::Utility,
            ),
            (
                Some(json!({"request_kind":"compaction"})),
                RequestRoute::Compaction,
            ),
            (Some(json!({"request_kind":"turn"})), RequestRoute::Ordinary),
            (
                Some(json!({"request_kind":"turn","thread_source":"user"})),
                RequestRoute::Ordinary,
            ),
        ] {
            assert_eq!(request_route(metadata.as_ref()).unwrap(), expected);
        }
        assert!(request_route(Some(
            &json!({"request_kind":"memory","thread_source":"user"})
        ))
        .is_err());
    }

    #[test]
    fn turn_plan_injects_mcp_bridge_and_hides_codex_preambles() {
        let body = json!({
            "instructions": "You are Codex.",
            "input": [
                {"role": "user", "content": "<environment_context><cwd>/home/u/prj/codex</cwd></environment_context>"},
                {"role": "user", "content": "Run git status"}
            ]
        });
        let cwd = extract_workspace_cwd(&body, None);
        assert_eq!(cwd.as_deref(), Some("/home/u/prj/codex"));
        let plan = TurnPlan::prepare(&body, None, cwd.as_deref(), &McpConfig::default()).unwrap();
        assert_eq!(plan.messages.len(), 3);
        assert_eq!(plan.messages[0]["hidden"], true);
        assert!(plan.messages[1].get("hidden").is_none());
        let dev = plan.messages[2]["parts"][0].as_str().unwrap();
        assert_eq!(
            dev,
            "You are Codex.\n\nUse available connected tools for Termux host work. Do not target the currently generating chat.\nWorkspace cwd: /home/u/prj/codex"
        );
        assert_eq!(plan.messages[2]["one_turn"], true);
    }

    #[test]
    fn turn_plan_rejects_input_image_and_retired_tool_outputs() {
        let img = json!({"input": [{"role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,AA=="}]}]});
        let err = TurnPlan::prepare(&img, None, None, &McpConfig::default())
            .err()
            .unwrap();
        assert_eq!(err.code, "native_content_unsupported");

        let tool_out =
            json!({"input": [{"type": "function_call_output", "call_id": "c1", "output": "ok"}]});
        let err = TurnPlan::prepare(&tool_out, None, None, &McpConfig::default())
            .err()
            .unwrap();
        assert_eq!(err.code, "local_tools_retired");
        assert_eq!(
            err.detail,
            "client-side local_function tool outputs are retired. Use connected tools available in ChatGPT."
        );
    }

    #[test]
    fn mcp_bridge_directive_respects_disabled_flag_and_preferred_list() {
        let disabled = McpConfig {
            bridge_guidance: false,
            preferred_connectors: vec![],
        };
        assert!(format_mcp_bridge_directive(Some("/tmp"), &disabled).is_none());

        let pref = McpConfig {
            bridge_guidance: true,
            preferred_connectors: vec!["TermuxShell".into(), "TermuxCodex".into()],
        };
        let text = format_mcp_bridge_directive(Some("/repo"), &pref).unwrap();
        assert!(text.contains("Preferred connectors, when available: TermuxShell, TermuxCodex"));
        assert!(text.contains("Workspace cwd: /repo"));
        let default = format_mcp_bridge_directive(None, &McpConfig::default()).unwrap();
        assert_eq!(default, "Use available connected tools for Termux host work. Do not target the currently generating chat.");
    }

    #[test]
    fn stream_encoder_streams_append_only_reasoning_and_answer_with_usage() {
        let mut assembly = TurnAssembly::default();
        let mut enc = ResponsesEncoder::new("resp_s1".into(), "gpt-6-2".into());
        enc.input_tokens = 20;
        let _ = enc.start();

        let change = assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "r1".into(),
            item_kind: StreamItemKind::ReasoningSummary,
            text: "Running TermuxShell".into(),
            committed: false,
            streamable: true,
            order: ItemOrder::Tail,
        });
        let f1 = enc.flush_update(&mut assembly, change);
        assert!(f1
            .iter()
            .any(|f| f["type"] == "response.reasoning_summary_text.delta"));

        let change = assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "r1".into(),
            item_kind: StreamItemKind::ReasoningSummary,
            text: "Running TermuxShell: git status".into(),
            committed: true,
            streamable: true,
            order: ItemOrder::Tail,
        });
        let f2 = enc.flush_update(&mut assembly, change);
        assert!(f2
            .iter()
            .any(|f| f["type"] == "response.reasoning_summary_text.done"));

        assembly
            .reconcile_settled(&json!({
                "state": "settled",
                "items": [{"id": "a1", "kind": "answer", "text": "Clean tree."}],
                "usage": {"input_tokens": 100, "output_tokens": 25}
            }))
            .unwrap();
        let (_, final_resp) = enc.finish(
            &mut assembly,
            &json!({"usage": {"input_tokens": 100, "output_tokens": 25}}),
        );
        assert_eq!(final_resp["usage"]["total_tokens"], 125);
        assert_eq!(final_resp["parallel_tool_calls"], false);
        assert_eq!(final_resp["output"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn presentation_deltas_match_all_settled_frames_and_json() {
        let raw = "Start 한국어 ✅ <badge color=\"success\">Ready</badge> and `Vec<T>` end.";
        let expected = crate::presentation::render_for_codex_tui(raw);
        assert!(expected.contains("Ready"));
        assert!(!expected.contains("<badge"));
        let settled = json!({
            "state": "settled",
            "items": [{"id": "a", "kind": "answer", "text": raw}]
        });
        let mut enc = ResponsesEncoder::new("resp_projection".into(), "gpt-6-2".into());
        let mut assembly = TurnAssembly::default();
        let mut frames = enc.start();
        for (end, _) in raw.char_indices().skip(1) {
            let change = assembly.upsert_text(
                "a".into(),
                StreamItemKind::Answer,
                raw[..end].to_owned(),
                ContentState::Streaming,
                ItemOrder::Tail,
            );
            frames.extend(enc.flush_update(&mut assembly, change));
        }
        assert!(frames
            .iter()
            .any(|f| f["type"] == "response.output_text.delta"));
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled);
        frames.extend(tail);
        assert_eq!(frames.last().unwrap()["response"], response);
        let output = response["output"].as_array().unwrap();
        assert_eq!(output.last().unwrap()["phase"], "final_answer");
        assert_eq!(output.last().unwrap()["content"][0]["text"], expected);
        assert_eq!(output.len(), 1, "{output:?}");
        assert_sequential_messages(&frames, &response);
        let mut nonstream = TurnAssembly::default();
        nonstream.reconcile_settled(&settled).unwrap();
        let (_, nonstream_response) =
            ResponsesEncoder::new("resp_projection".into(), "gpt-6-2".into())
                .finish(&mut nonstream, &settled);
        let final_only = nonstream_response["output"].as_array().unwrap();
        assert_eq!(final_only.len(), 1);
        assert_eq!(final_only[0]["phase"], "final_answer");
        assert_eq!(final_only[0]["content"][0]["text"], expected);
    }

    fn assert_sequential_messages(frames: &[Value], response: &Value) {
        let mut active = None;
        let mut delta = String::new();
        let mut phase = Value::Null;
        let mut next_index = 0;
        for (seq, frame) in frames.iter().enumerate() {
            assert_eq!(frame["sequence_number"], seq);
            match frame["type"].as_str().unwrap() {
                "response.output_item.added" => {
                    assert!(active.is_none());
                    assert_eq!(frame["output_index"], next_index);
                    active = Some(frame["item"]["id"].clone());
                    phase = frame["item"]["phase"].clone();
                    delta.clear();
                }
                "response.output_text.delta" => {
                    assert_eq!(Some(&frame["item_id"]), active.as_ref());
                    assert_eq!(frame["output_index"], next_index);
                    delta.push_str(frame["delta"].as_str().unwrap());
                }
                "response.output_text.done" => assert_eq!(frame["text"], delta),
                "response.content_part.done" => assert_eq!(frame["part"]["text"], delta),
                "response.output_item.done" => {
                    assert_eq!(Some(&frame["item"]["id"]), active.as_ref());
                    if phase.is_null() {
                        assert!(matches!(
                            frame["item"]["phase"].as_str(),
                            Some("partial_answer" | "final_answer")
                        ));
                    } else {
                        assert_eq!(frame["item"]["phase"], phase);
                    }
                    assert_eq!(frame["item"]["content"][0]["text"], delta);
                    assert_eq!(frame["item"], response["output"][next_index]);
                    active = None;
                    next_index += 1;
                }
                _ => {}
            }
        }
        assert!(active.is_none());
        assert_eq!(next_index, response["output"].as_array().unwrap().len());
    }

    #[test]
    fn answer_drafts_are_held_until_settlement_and_emitted_last() {
        let mut enc = ResponsesEncoder::new("resp_held".into(), "gpt-6-2".into());
        let mut assembly = TurnAssembly::default();
        let change = assembly.upsert_text(
            "a".into(),
            StreamItemKind::Answer,
            "Draft".into(),
            ContentState::Mutable,
            ItemOrder::Tail,
        );
        let live_frames = enc.flush_update(&mut assembly, change);
        assert!(live_frames.is_empty());

        let settled = json!({
            "state": "settled",
            "items": [
                {"id": "c1", "kind": "commentary", "text": "Checking..."},
                {"id": "a", "kind": "answer", "text": "Start <bold>Done</bold>"}
            ]
        });
        assembly.reconcile_settled(&settled).unwrap();
        let (frames, response) = enc.finish(&mut assembly, &settled);
        assert!(frames
            .iter()
            .any(|f| f["type"] == "response.output_text.delta" && f["delta"] == "Start **Done**"));
        let out = response["output"].as_array().unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(out[0]["phase"], "commentary");
        assert_eq!(out[1]["phase"], "final_answer");
        assert_eq!(out[1]["content"][0]["text"], "Start **Done**");
    }

    #[test]
    fn revised_live_answer_preserves_real_segments_without_correction_prose() {
        let mut enc = ResponsesEncoder::new("resp_revised".into(), "model".into());
        let mut assembly = TurnAssembly::default();
        let mut frames = enc.start();
        for text in ["Original", "Original text", "Different"] {
            let change = assembly.apply_event(StreamEvent::ItemUpsert {
                item_id: "answer:source".into(),
                item_kind: StreamItemKind::Answer,
                text: text.into(),
                committed: false,
                streamable: true,
                order: ItemOrder::Tail,
            });
            frames.extend(enc.flush_update(&mut assembly, change));
        }
        let change = assembly.apply_event(StreamEvent::ItemRemove {
            item_id: "answer:source".into(),
        });
        frames.extend(enc.flush_update(&mut assembly, change));
        let settled = json!({"state":"settled","items":[{"id":"new-final","kind":"answer","text":"Correct <bold>answer</bold>"}]});
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled);
        frames.extend(tail);
        let output = response["output"].as_array().unwrap();
        assert_eq!(output.len(), 3);
        for (item, (phase, text)) in output.iter().zip([
            ("partial_answer", "Original text"),
            ("partial_answer", "Different"),
            ("final_answer", "Correct **answer**"),
        ]) {
            assert_eq!(item["phase"], phase);
            assert_eq!(item["content"][0]["text"], text);
        }
        assert_sequential_messages(&frames, &response);
    }

    #[test]
    fn late_progress_is_live_and_the_settled_answer_is_last() {
        let mut enc = ResponsesEncoder::new("resp_late".into(), "model".into());
        let mut assembly = TurnAssembly::default();
        let _ = enc.start();
        let answer = |text: &str| StreamEvent::ItemUpsert {
            item_id: "answer:source".into(),
            item_kind: StreamItemKind::Answer,
            text: text.into(),
            committed: false,
            streamable: true,
            order: ItemOrder::Tail,
        };
        let change = assembly.apply_event(answer("Provisional"));
        assert!(enc
            .flush_update(&mut assembly, change)
            .iter()
            .any(|f| f["delta"] == "Provisional"));
        let change = assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "late".into(),
            item_kind: StreamItemKind::Commentary,
            text: "More work".into(),
            committed: true,
            streamable: false,
            order: ItemOrder::Tail,
        });
        let frames = enc.flush_update(&mut assembly, change);
        assert!(frames.iter().any(|f| f["delta"] == "More work"));
        assert!(frames
            .iter()
            .any(|f| f["type"] == "response.output_item.done"
                && f["item"]["phase"] == "partial_answer"));
        let change = assembly.apply_event(answer("Provisional extended"));
        assert!(enc
            .flush_update(&mut assembly, change)
            .iter()
            .any(|f| f["delta"] == "Provisional extended"));
        let settled = json!({"state":"settled","items":[
            {"id":"late","kind":"commentary","text":"More work"},
            {"id":"final","kind":"answer","text":"Authoritative final"}
        ]});
        assembly.reconcile_settled(&settled).unwrap();
        let (_, response) = enc.finish(&mut assembly, &settled);
        let items = response["output"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert_eq!(items[1]["content"][0]["text"], "More work");
        assert_eq!(items[2]["phase"], "partial_answer");
        assert_eq!(items[2]["content"][0]["text"], "Provisional extended");
        assert_eq!(items[3]["phase"], "final_answer");
        assert_eq!(items[3]["content"][0]["text"], "Authoritative final");
    }

    #[test]
    fn answer_phase_is_resolved_once_and_closed_parts_are_not_replayed() {
        use ContentState::{Committed, Streaming};
        use StreamItemKind::{Answer, Commentary, PartialAnswer};
        let a = |kind, text: &'static str, state, order| ("a", kind, text, state, order);
        use ItemOrder::{Keep, Tail};
        let t = ("t", Commentary, "Working", Committed, Tail);
        let b = ("b", Answer, "Final", Committed, Tail);
        let cases = [
            (
                vec![
                    a(PartialAnswer, "Draft", Streaming, Tail),
                    a(Answer, "Draft continues", Streaming, Tail),
                ],
                vec![("a", "answer", "Draft continues")],
                vec![("final_answer", "Draft continues")],
            ),
            (
                vec![
                    a(Answer, "Draft", Streaming, Tail),
                    t,
                    b,
                    a(PartialAnswer, "Draft", Committed, Keep),
                ],
                vec![
                    ("a", "partial_answer", "Draft"),
                    ("t", "commentary", "Working"),
                    ("b", "answer", "Final"),
                ],
                vec![
                    ("partial_answer", "Draft"),
                    ("commentary", "Working"),
                    ("final_answer", "Final"),
                ],
            ),
            (
                vec![
                    a(PartialAnswer, "Draft", Streaming, Tail),
                    t,
                    a(PartialAnswer, "Draft", Committed, Keep),
                ],
                vec![
                    ("a", "partial_answer", "Draft"),
                    ("t", "commentary", "Working"),
                ],
                vec![("partial_answer", "Draft"), ("commentary", "Working")],
            ),
            (
                vec![
                    a(Answer, "Draft", Streaming, Tail),
                    t,
                    a(Answer, "Draft", Committed, Tail),
                ],
                vec![("t", "commentary", "Working"), ("a", "answer", "Draft")],
                vec![
                    ("partial_answer", "Draft"),
                    ("commentary", "Working"),
                    ("final_answer", "Draft"),
                ],
            ),
            (
                vec![
                    a(Answer, "Draft", Streaming, Tail),
                    t,
                    a(Answer, "Draft continues", Committed, Tail),
                ],
                vec![
                    ("t", "commentary", "Working"),
                    ("a", "answer", "Draft continues"),
                ],
                vec![
                    ("partial_answer", "Draft"),
                    ("commentary", "Working"),
                    ("final_answer", "Draft continues"),
                ],
            ),
            (
                vec![
                    a(Answer, "X", Streaming, Tail),
                    t,
                    a(Answer, "Y", Streaming, Tail),
                    a(Answer, "X", Committed, Tail),
                ],
                vec![("t", "commentary", "Working"), ("a", "answer", "X")],
                vec![
                    ("partial_answer", "X"),
                    ("commentary", "Working"),
                    ("partial_answer", "Y"),
                    ("final_answer", "X"),
                ],
            ),
            (
                vec![
                    a(Answer, "Same", Committed, Tail),
                    a(Answer, "Same", Streaming, Keep),
                    a(Answer, "Same", Committed, Tail),
                    a(PartialAnswer, "Same", Committed, Tail),
                ],
                vec![("a", "partial_answer", "Same"), ("b", "answer", "Same")],
                vec![
                    ("final_answer", "Same"),
                    ("partial_answer", "Same"),
                    ("final_answer", "Same"),
                ],
            ),
            (
                vec![
                    a(Answer, "Draft", Streaming, Tail),
                    (
                        "hidden",
                        Commentary,
                        "<MemoryCite id='private'/>",
                        Committed,
                        Tail,
                    ),
                    a(Answer, "Draft continues", Committed, Tail),
                ],
                vec![
                    ("hidden", "commentary", "<MemoryCite id='private'/>"),
                    ("a", "answer", "Draft continues"),
                ],
                vec![("final_answer", "Draft continues")],
            ),
        ];
        for (updates, settled, expected) in cases {
            let mut assembly = TurnAssembly::default();
            let mut enc = ResponsesEncoder::new("resp_a61".into(), "model".into());
            let mut frames = enc.start();
            for (id, kind, text, state, order) in updates {
                let change = assembly.upsert_text(id.into(), kind, text.into(), state, order);
                frames.extend(enc.flush_update(&mut assembly, change));
            }
            let settled = json!({"state":"settled", "items":settled.into_iter().map(|(id,kind,text)| json!({"id":id,"kind":kind,"text":text})).collect::<Vec<_>>()});
            assembly.reconcile_settled(&settled).unwrap();
            let (tail, response) = enc.finish(&mut assembly, &settled);
            frames.extend(tail);
            let actual = response["output"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        item["phase"].as_str().unwrap(),
                        item["content"][0]["text"].as_str().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected, "{frames:?}");
            assert_sequential_messages(&frames, &response);
        }
    }

    #[test]
    fn grouped_reasoning_part_references_survive_item_close_and_withdrawal() {
        use ContentState::{Committed, Streaming};
        use StreamItemKind::{Answer, ReasoningSummary};
        let mut assembly = TurnAssembly::default();
        let mut enc = ResponsesEncoder::new("resp_parts".into(), "model".into());
        let mut frames = enc.start();
        for (id, kind, text, state, order) in [
            ("r1", ReasoningSummary, "one", Committed, ItemOrder::Tail),
            ("r2", ReasoningSummary, "two", Committed, ItemOrder::Tail),
            ("r1", ReasoningSummary, "one", Committed, ItemOrder::Keep),
            ("a", Answer, "draft", Streaming, ItemOrder::Tail),
            ("r2", ReasoningSummary, "two", Committed, ItemOrder::Keep),
        ] {
            let change = assembly.upsert_text(id.into(), kind, text.into(), state, order);
            frames.extend(enc.flush_update(&mut assembly, change));
        }
        let change = assembly.apply_event(StreamEvent::ItemRemove {
            item_id: "r1".into(),
        });
        frames.extend(enc.flush_update(&mut assembly, change));
        let change = assembly.upsert_text(
            "r1".into(),
            ReasoningSummary,
            "one".into(),
            Committed,
            ItemOrder::Tail,
        );
        frames.extend(enc.flush_update(&mut assembly, change));
        let settled = json!({"state":"settled","items":[
            {"id":"r2","kind":"reasoning_summary","text":"two"},
            {"id":"r1","kind":"reasoning_summary","text":"one"},
            {"id":"a","kind":"answer","text":"draft"}
        ]});
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled);
        frames.extend(tail);
        let output = response["output"].as_array().unwrap();
        assert_eq!(output.len(), 4, "{output:?}");
        assert_eq!(
            output[0]["summary"],
            json!([
                {"type":"summary_text","text":"one"}, {"type":"summary_text","text":"two"}
            ])
        );
        assert_eq!(output[1]["phase"], "partial_answer");
        assert_eq!(
            output[2]["summary"],
            json!([{"type":"summary_text","text":"one"}])
        );
        assert_eq!(output[3]["phase"], "final_answer");
        let mut active = None;
        let mut done = 0;
        for (seq, frame) in frames.iter().enumerate() {
            assert_eq!(frame["sequence_number"], seq);
            match frame["type"].as_str().unwrap() {
                "response.output_item.added" => {
                    assert!(active.is_none());
                    assert_eq!(frame["output_index"], done);
                    active = Some(frame["item"]["id"].clone());
                }
                "response.output_item.done" => {
                    assert_eq!(active.take().unwrap(), frame["item"]["id"]);
                    assert_eq!(frame["item"], output[done]);
                    done += 1;
                }
                _ if frame.get("item_id").is_some() => {
                    assert_eq!(Some(&frame["item_id"]), active.as_ref());
                    assert_eq!(frame["output_index"], done);
                }
                _ => {}
            }
        }
        assert_eq!(done, 4);
        assert!(active.is_none());
    }

    #[test]
    fn qualification_compares_rendered_bytes_even_when_raw_text_is_unchanged() {
        let raw = "Stable <box audit-panic><text>한국어 {user.secret}</text></box> after";
        let prefix = crate::presentation::render_stream_prefix(raw);
        let final_text = crate::presentation::render_for_codex_tui(raw);
        assert!(!prefix.is_empty() && final_text.starts_with(&prefix) && prefix != final_text);
        let mut assembly = TurnAssembly::default();
        let mut enc = ResponsesEncoder::new("resp_render".into(), "model".into());
        let mut frames = enc.start();
        let change = assembly.upsert_text(
            "a".into(),
            StreamItemKind::PartialAnswer,
            raw.into(),
            ContentState::Streaming,
            ItemOrder::Tail,
        );
        frames.extend(enc.flush_update(&mut assembly, change));
        let settled = json!({"state":"settled","items":[{"id":"a","kind":"answer","text":raw}]});
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled);
        frames.extend(tail);
        assert_eq!(response["output"].as_array().unwrap().len(), 1);
        assert_eq!(response["output"][0]["content"][0]["text"], final_text);
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["type"] == "response.output_text.delta")
                .map(|f| f["delta"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [prefix.as_str(), final_text.strip_prefix(&prefix).unwrap()]
        );
        assert_sequential_messages(&frames, &response);
    }

    #[test]
    fn local_part_closure_resolves_held_presentation_without_replay() {
        use ContentState::{Committed, Streaming};
        use StreamItemKind::{Answer, Commentary, PartialAnswer};
        for (raw, safe) in [
            ("Checking the `fixture`", "Checking the "),
            ("Checking: $5", "Checking: "),
            ("`fixture`", ""),
            ("$5", ""),
        ] {
            assert_eq!(crate::presentation::render_stream_prefix(raw), safe);
            assert_eq!(crate::presentation::render_for_codex_tui(raw), raw);
            for kind in [Commentary, Answer, PartialAnswer] {
                let mut assembly = TurnAssembly::default();
                let mut enc = ResponsesEncoder::new("resp_local_close".into(), "model".into());
                let mut frames = enc.start();
                let change =
                    assembly.upsert_text("a".into(), kind, raw.into(), Streaming, ItemOrder::Tail);
                let live = enc.flush_update(&mut assembly, change);
                assert_eq!(
                    live.iter()
                        .filter(|f| f["type"] == "response.output_text.delta")
                        .map(|f| f["delta"].as_str().unwrap())
                        .collect::<String>(),
                    safe
                );
                if safe.is_empty() {
                    assert!(live.is_empty());
                }
                frames.extend(live);
                // An actually invisible projection must not force local closure.
                let change = assembly.upsert_text(
                    "invisible".into(),
                    Commentary,
                    "<MemoryCite/>".into(),
                    Committed,
                    ItemOrder::Tail,
                );
                assert!(enc.flush_update(&mut assembly, change).is_empty());
                let change = assembly.upsert_text(
                    "b".into(),
                    Commentary,
                    "Working".into(),
                    Streaming,
                    ItemOrder::Tail,
                );
                let switched = enc.flush_update(&mut assembly, change);
                let old_phase = if kind == Commentary {
                    "commentary"
                } else {
                    "partial_answer"
                };
                let closed = switched
                    .iter()
                    .find(|f| f["type"] == "response.output_item.done")
                    .unwrap();
                assert_eq!(closed["item"]["phase"], old_phase);
                assert_eq!(closed["item"]["content"][0]["text"], raw);
                frames.extend(switched);
                // Neither an unchanged live snapshot nor later native closure
                // may interrupt the active second source or replay the first.
                let change =
                    assembly.upsert_text("a".into(), kind, raw.into(), Streaming, ItemOrder::Keep);
                assert!(enc.flush_update(&mut assembly, change).is_empty());
                let closed_kind = if kind == Commentary {
                    Commentary
                } else {
                    PartialAnswer
                };
                let change = assembly.upsert_text(
                    "a".into(),
                    closed_kind,
                    raw.into(),
                    Committed,
                    ItemOrder::Keep,
                );
                assert!(enc.flush_update(&mut assembly, change).is_empty());
                let change = assembly.upsert_text(
                    "f".into(),
                    Answer,
                    "Final".into(),
                    Committed,
                    ItemOrder::Tail,
                );
                frames.extend(enc.flush_update(&mut assembly, change));
                let settled = json!({"state":"settled","items":[
                    {"id":"a","kind":old_phase,"text":raw},
                    {"id":"b","kind":"commentary","text":"Working"},
                    {"id":"f","kind":"answer","text":"Final"}
                ]});
                assembly.reconcile_settled(&settled).unwrap();
                let (tail, response) = enc.finish(&mut assembly, &settled);
                frames.extend(tail);
                let output = response["output"].as_array().unwrap();
                assert_eq!(output.len(), 3, "{kind:?} {raw:?}: {output:?}");
                for (item, (phase, text)) in output.iter().zip([
                    (old_phase, raw),
                    ("commentary", "Working"),
                    ("final_answer", "Final"),
                ]) {
                    assert_eq!(item["phase"], phase);
                    assert_eq!(item["content"][0]["text"], text);
                }
                assert_sequential_messages(&frames, &response);
            }
        }
    }

    #[test]
    fn local_part_closure_keeps_real_revisions_and_withdrawal_distinct() {
        use ContentState::{Committed, Streaming};
        use StreamItemKind::{Answer, Commentary};
        let mut assembly = TurnAssembly::default();
        let mut enc = ResponsesEncoder::new("resp_local_revision".into(), "model".into());
        let mut frames = enc.start();
        for (id, kind, text, state, order) in [
            ("a", Commentary, "Check `old`", Streaming, ItemOrder::Tail),
            ("b", Commentary, "Working", Committed, ItemOrder::Tail),
            ("a", Commentary, "Check `new`", Streaming, ItemOrder::Tail),
            (
                "a",
                Commentary,
                "Check `new` and $5",
                Streaming,
                ItemOrder::Tail,
            ),
            ("c", Commentary, "Working", Committed, ItemOrder::Tail),
            (
                "a",
                Commentary,
                "Check `new` and $5",
                Committed,
                ItemOrder::Keep,
            ),
            (
                "a",
                Commentary,
                "Old `withheld`",
                Streaming,
                ItemOrder::Tail,
            ),
            (
                "a",
                Commentary,
                "New `withdrawn`",
                Streaming,
                ItemOrder::Tail,
            ),
        ] {
            let change = assembly.upsert_text(id.into(), kind, text.into(), state, order);
            frames.extend(enc.flush_update(&mut assembly, change));
        }
        let change = assembly.apply_event(StreamEvent::ItemRemove {
            item_id: "a".into(),
        });
        frames.extend(enc.flush_update(&mut assembly, change));
        let change = assembly.upsert_text(
            "a".into(),
            Commentary,
            "New `withdrawn`".into(),
            Streaming,
            ItemOrder::Tail,
        );
        frames.extend(enc.flush_update(&mut assembly, change));
        let change = assembly.upsert_text(
            "f".into(),
            Answer,
            "Final".into(),
            Committed,
            ItemOrder::Tail,
        );
        frames.extend(enc.flush_update(&mut assembly, change));
        // An actual later native revision must still be delivered, even after
        // the final source. Only status/local-render-only replay is removed.
        let change = assembly.upsert_text(
            "a".into(),
            Commentary,
            "Actual late $6".into(),
            Committed,
            ItemOrder::Tail,
        );
        frames.extend(enc.flush_update(&mut assembly, change));
        let settled = json!({"state":"settled","items":[
            {"id":"b","kind":"commentary","text":"Working"},
            {"id":"c","kind":"commentary","text":"Working"},
            {"id":"f","kind":"answer","text":"Final"},
            {"id":"a","kind":"commentary","text":"Actual late $6"}
        ]});
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled);
        frames.extend(tail);
        let actual = response["output"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["phase"].as_str().unwrap(),
                    item["content"][0]["text"].as_str().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            [
                ("commentary", "Check `old`"),
                ("commentary", "Working"),
                ("commentary", "Check `new` and $5"),
                ("commentary", "Working"),
                ("commentary", "Old "),
                ("commentary", "New "),
                ("commentary", "New `withdrawn`"),
                ("final_answer", "Final"),
                ("commentary", "Actual late $6"),
            ]
        );
        assert_sequential_messages(&frames, &response);
    }

    #[test]
    fn fully_held_public_sources_keep_latest_observation_order() {
        use ContentState::{Committed, Streaming};
        use StreamItemKind::{Answer, Commentary};
        for (updates, settled, expected) in [
            (
                vec![
                    ("a", Commentary, "$5", Streaming),
                    ("b", Commentary, "`fixture`", Streaming),
                    ("a", Commentary, "$6", Streaming),
                    ("f", Answer, "Final", Committed),
                ],
                vec![
                    ("b", "commentary", "`fixture`"),
                    ("a", "commentary", "$6"),
                    ("f", "answer", "Final"),
                ],
                vec![
                    ("commentary", "`fixture`"),
                    ("commentary", "$6"),
                    ("final_answer", "Final"),
                ],
            ),
            (
                vec![
                    ("a", Answer, "Draft", Streaming),
                    ("b", Commentary, "$5", Streaming),
                    ("a", Answer, "Draft", Committed),
                ],
                vec![("b", "commentary", "$5"), ("a", "answer", "Draft")],
                vec![
                    ("partial_answer", "Draft"),
                    ("commentary", "$5"),
                    ("final_answer", "Draft"),
                ],
            ),
        ] {
            let mut assembly = TurnAssembly::default();
            let mut enc = ResponsesEncoder::new("resp_held_order".into(), "model".into());
            let mut frames = enc.start();
            for (id, kind, text, state) in updates {
                let change =
                    assembly.upsert_text(id.into(), kind, text.into(), state, ItemOrder::Tail);
                frames.extend(enc.flush_update(&mut assembly, change));
            }
            let settled = json!({"state":"settled","items":settled.into_iter().map(|(id,kind,text)| json!({"id":id,"kind":kind,"text":text})).collect::<Vec<_>>()});
            assembly.reconcile_settled(&settled).unwrap();
            let (tail, response) = enc.finish(&mut assembly, &settled);
            frames.extend(tail);
            let actual = response["output"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        item["phase"].as_str().unwrap(),
                        item["content"][0]["text"].as_str().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
            assert_sequential_messages(&frames, &response);
        }
    }

    #[test]
    fn r3_adjacent_hint_coalescing_order_boundary() {
        use ItemOrder::{Keep, Tail};
        use StreamItemKind::{Answer, PartialAnswer};
        let upsert = |id: &str, kind, text: &str, committed, order| StreamEvent::ItemUpsert {
            item_id: id.into(),
            item_kind: kind,
            text: text.into(),
            committed,
            streamable: true,
            order,
        };
        let observed = [
            upsert("answer:a", Answer, "$5", false, Tail),
            upsert("answer:b", Answer, "$6", false, Tail),
            upsert("answer:a", PartialAnswer, "$5", false, Tail),
            upsert("answer:a", PartialAnswer, "$5", true, Keep),
            upsert("answer:f", Answer, "Final", true, Tail),
        ];
        let settled = json!({"state":"settled","items":[
            {"id":"answer:b","kind":"partial_answer","text":"$6"},
            {"id":"answer:a","kind":"partial_answer","text":"$5"},
            {"id":"answer:f","kind":"answer","text":"Final"}
        ]});
        for schedule in 0..16 {
            let (tx, mut rx) = crate::cdp::lane_channel();
            let mut assembly = TurnAssembly::default();
            let mut enc = ResponsesEncoder::new("r3_coalescing".into(), "model".into());
            let mut frames = enc.start();
            let mut drained = vec![];
            for (i, event) in observed.iter().enumerate() {
                assert!(tx.send_nonblocking(event.clone()));
                if i == 4 || schedule & (1 << i) != 0 {
                    while let Ok(event) = rx.try_recv() {
                        drained.push(event.clone());
                        let change = assembly.apply_event(event);
                        frames.extend(enc.flush_update(&mut assembly, change));
                    }
                }
            }
            if schedule == 0 {
                assert_eq!(
                    drained,
                    vec![
                        observed[0].clone(),
                        observed[1].clone(),
                        upsert("answer:a", PartialAnswer, "$5", true, Tail),
                        observed[4].clone()
                    ]
                );
            } else if schedule == 15 {
                assert_eq!(drained, observed);
            }
            assert_eq!(
                assembly
                    .items
                    .iter()
                    .map(|i| i.id.as_str())
                    .collect::<Vec<_>>(),
                ["answer:b", "answer:a", "answer:f"]
            );
            assembly.reconcile_settled(&settled).unwrap();
            let (tail, response) = enc.finish(&mut assembly, &settled);
            frames.extend(tail);
            assert_sequential_messages(&frames, &response);
            let actual = response["output"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| {
                    (
                        i["phase"].as_str().unwrap(),
                        i["content"][0]["text"].as_str().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                actual,
                vec![
                    ("partial_answer", "$6"),
                    ("partial_answer", "$5"),
                    ("final_answer", "Final")
                ],
                "{schedule}"
            );
        }
    }

    #[test]
    fn observation_order_distinguishes_partial_closure_from_revision() {
        use ContentState::{Committed, Mutable, Streaming};
        use StreamItemKind::{Answer, Commentary, PartialAnswer, ReasoningSummary};
        // Source order is independent of whether the old snapshot rendered
        // any bytes. Explicit hint changes preserve Native observation order;
        // closing an unchanged provisional answer as partial does not.
        for (old_kind, old_state, kind, state, text, moves) in [
            (Answer, Streaming, Answer, Streaming, "$5", false),
            (
                PartialAnswer,
                Streaming,
                PartialAnswer,
                Streaming,
                "$5",
                false,
            ),
            (Answer, Streaming, PartialAnswer, Streaming, "$5", true),
            (PartialAnswer, Streaming, Answer, Streaming, "$5", true),
            (Answer, Streaming, PartialAnswer, Committed, "$5", false),
            (
                PartialAnswer,
                Streaming,
                PartialAnswer,
                Committed,
                "$5",
                false,
            ),
            (Answer, Streaming, PartialAnswer, Committed, "$7", true),
            (PartialAnswer, Streaming, Answer, Committed, "$5", true),
            (Answer, Streaming, Answer, Committed, "$5", true),
            (Answer, Committed, PartialAnswer, Committed, "$5", true),
            (PartialAnswer, Committed, Answer, Committed, "$5", true),
            (Answer, Committed, Answer, Committed, "$5", false),
            (
                PartialAnswer,
                Committed,
                PartialAnswer,
                Committed,
                "$7",
                true,
            ),
            (Answer, Streaming, Answer, Streaming, "$5 more", true),
            (Commentary, Streaming, Commentary, Committed, "$5", false),
            (Commentary, Streaming, Answer, Streaming, "$5", true),
            (
                ReasoningSummary,
                Mutable,
                ReasoningSummary,
                Streaming,
                "$5",
                true,
            ),
            (
                ReasoningSummary,
                Mutable,
                ReasoningSummary,
                Committed,
                "$5",
                true,
            ),
            (Answer, Mutable, PartialAnswer, Committed, "$5", true),
            (
                ReasoningSummary,
                Streaming,
                ReasoningSummary,
                Committed,
                "$5",
                false,
            ),
        ] {
            let mut assembly = TurnAssembly::default();
            assembly.upsert_text(
                "a".into(),
                old_kind,
                "$5".into(),
                old_state,
                ItemOrder::Tail,
            );
            assembly.upsert_text("b".into(), Answer, "$5".into(), Streaming, ItemOrder::Tail);
            assembly.upsert_text(
                "a".into(),
                kind,
                text.into(),
                state,
                if moves {
                    ItemOrder::Tail
                } else {
                    ItemOrder::Keep
                },
            );
            let actual = assembly
                .items
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                actual,
                if moves {
                    vec!["b", "a"]
                } else {
                    vec!["a", "b"]
                },
                "{old_kind:?} {old_state:?} -> {kind:?} {state:?}: {text}"
            );
            assert_eq!(
                assembly.items.iter().find(|i| i.id == "a").unwrap().state,
                state
            );
        }
    }

    #[test]
    fn r2_independent_active_revision_after_held_sources() {
        use ContentState::{Committed, Streaming};
        use StreamItemKind::{Answer, Commentary};
        for (initial, changed, expected_old, expected_new) in [
            ("Initial", "Initial again $6", "Initial", "Initial again $6"),
            ("Initial", "`new`", "Initial", "`new`"),
            ("Check `old`", "Revised `new`", "Check ", "Revised `new`"),
            ("Check `old`", "Check `new`", "Check ", "Check `new`"),
        ] {
            let mut assembly = TurnAssembly::default();
            let mut enc = ResponsesEncoder::new("r2_active_revision".into(), "model".into());
            let mut frames = enc.start();
            let change = assembly.upsert_text(
                "a".into(),
                Commentary,
                initial.into(),
                Streaming,
                ItemOrder::Tail,
            );
            frames.extend(enc.flush_update(&mut assembly, change));
            for (id, text) in [("b", "$5"), ("c", "`held`")] {
                let change = assembly.upsert_text(
                    id.into(),
                    Commentary,
                    text.into(),
                    Streaming,
                    ItemOrder::Tail,
                );
                assert!(enc.flush_update(&mut assembly, change).is_empty());
            }
            // A real later revision may supersede the old active source;
            // earlier held sources must precede the new source revision.
            let change = assembly.upsert_text(
                "a".into(),
                Commentary,
                changed.into(),
                Streaming,
                ItemOrder::Tail,
            );
            frames.extend(enc.flush_update(&mut assembly, change));
            let change = assembly.upsert_text(
                "f".into(),
                Answer,
                "Final".into(),
                Committed,
                ItemOrder::Tail,
            );
            frames.extend(enc.flush_update(&mut assembly, change));
            // Native commitment of unchanged commentary is not a new item.
            for (id, text) in [("a", changed), ("b", "$5"), ("c", "`held`")] {
                let change = assembly.upsert_text(
                    id.into(),
                    Commentary,
                    text.into(),
                    Committed,
                    ItemOrder::Keep,
                );
                assert!(
                    enc.flush_update(&mut assembly, change).is_empty(),
                    "{initial:?} -> {changed:?}: {id}"
                );
            }
            let settled = json!({"state":"settled","items":[
                {"id":"b","kind":"commentary","text":"$5"},
                {"id":"c","kind":"commentary","text":"`held`"},
                {"id":"a","kind":"commentary","text":changed},
                {"id":"f","kind":"answer","text":"Final"}
            ]});
            assembly.reconcile_settled(&settled).unwrap();
            let (tail, response) = enc.finish(&mut assembly, &settled);
            frames.extend(tail);
            let actual = response["output"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| {
                    (
                        i["phase"].as_str().unwrap(),
                        i["content"][0]["text"].as_str().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            eprintln!("R2 revision {initial:?} -> {changed:?}: {actual:?}");
            assert_eq!(
                actual,
                vec![
                    ("commentary", expected_old),
                    ("commentary", "$5"),
                    ("commentary", "`held`"),
                    ("commentary", expected_new),
                    ("final_answer", "Final")
                ]
            );
            assert_sequential_messages(&frames, &response);
        }
    }

    // A real revision crosses an earlier held/represented source. Error
    // terminals do not erase already emitted history or expose stale suffixes.
    #[test]
    fn intermediate_wire_revision_withdrawal_and_terminal() {
        use StreamItemKind::{Answer, Commentary};
        let deltas = |frames: &[Value]| -> Vec<String> {
            frames
                .iter()
                .filter(|f| f["type"] == "response.output_text.delta")
                .map(|f| f["delta"].as_str().unwrap().to_owned())
                .collect()
        };
        let mut count = 0;
        for exact in [false, true] {
            for terminal in ["final", "withdraw-outputless", "overflow"] {
                let final_available = terminal == "final";
                let mut asm = TurnAssembly::new(exact);
                let mut enc = ResponsesEncoder::new("revision_trace".into(), "model".into());
                let mut frames = enc.start();
                let mut expected = vec![
                    ("commentary", if exact { "Old `held`" } else { "Old " }),
                    ("commentary", "$5"),
                    (
                        "commentary",
                        if final_available || exact {
                            "New `suffix`"
                        } else {
                            "New "
                        },
                    ),
                ];
                if final_available {
                    expected.push(("final_answer", "  Final `raw`  "));
                }

                let mut steps = Vec::new();
                let mut closed_count = 0;
                let mut observe =
                    |event: StreamEvent, expected_delta: &[&str], expected_closed: usize| {
                        let change = asm.apply_event(event);
                        let batch = enc.flush_update(&mut asm, change);
                        let actual_delta = deltas(&batch);
                        assert_eq!(
                            actual_delta,
                            expected_delta,
                            "{exact} {terminal} step {}",
                            steps.len()
                        );
                        if exact {
                            assert!(
                                batch
                                    .iter()
                                    .all(|f| f["type"] != "response.output_item.added"
                                        || f["item"]["phase"] == "commentary"),
                                "exact live answer"
                            );
                        }
                        for f in batch
                            .iter()
                            .filter(|f| f["type"] == "response.output_item.done")
                        {
                            let (phase, text) = expected[closed_count];
                            assert_eq!(f["output_index"], closed_count);
                            assert_eq!(
                                f["item"]["id"],
                                format!("msg_revision_trace_{closed_count}")
                            );
                            assert_eq!(f["item"]["phase"], phase);
                            assert_eq!(f["item"]["content"][0]["text"], text);
                            closed_count += 1;
                        }
                        assert_eq!(
                            closed_count,
                            expected_closed,
                            "{exact} {terminal} step {}",
                            steps.len()
                        );
                        steps.push(actual_delta);
                        frames.extend(batch);
                    };
                let up = |id: &str, kind, text: &str, committed, order| StreamEvent::ItemUpsert {
                    item_id: id.into(),
                    item_kind: kind,
                    text: text.into(),
                    committed,
                    streamable: true,
                    order,
                };
                observe(
                    up("a", Commentary, "Old `held`", false, ItemOrder::Tail),
                    if exact { &["Old `held`"] } else { &["Old "] },
                    0,
                );
                observe(
                    up("b", Commentary, "$5", false, ItemOrder::Tail),
                    if exact { &["$5"] } else { &[] },
                    usize::from(exact),
                );
                observe(
                    up("a", Commentary, "New `suffix`", false, ItemOrder::Tail),
                    if exact {
                        &["New `suffix`"]
                    } else {
                        &["$5", "New "]
                    },
                    2,
                );
                // Already represented B: a same-text commit cannot replay.
                observe(up("b", Commentary, "$5", true, ItemOrder::Keep), &[], 2);
                if final_available {
                    observe(
                        up("a", Commentary, "New `suffix`", true, ItemOrder::Keep),
                        if exact { &[] } else { &["`suffix`"] },
                        3,
                    );
                    observe(
                        up("f", Answer, "  Final `raw`  ", true, ItemOrder::Tail),
                        if exact { &[] } else { &["  Final `raw`  "] },
                        if exact { 3 } else { 4 },
                    );
                } else {
                    observe(
                        StreamEvent::ItemRemove {
                            item_id: "a".into(),
                        },
                        &[],
                        3,
                    );
                }
                if terminal == "overflow" {
                    observe(StreamEvent::Overflow, &[], 3);
                }
                let settled = if final_available {
                    json!({"state":"settled","items":[{"id":"b","kind":"commentary","text":"$5"},{"id":"a","kind":"commentary","text":"New `suffix`"},{"id":"f","kind":"answer","text":"  Final `raw`  "}]})
                } else {
                    json!({"state":"settled","output_unavailable":true,"items":[{"id":"b","kind":"commentary","text":"$5"}]})
                };
                let error = match (exact, terminal) {
                    (_, "overflow") => Some("cdp_lane_overflow"),
                    (true, "withdraw-outputless") => Some("chatgpt_output_unavailable"),
                    _ => None,
                };
                let result = asm.reconcile_settled(&settled);
                let (tail, response) = if let Some(code) = error {
                    let err = result.unwrap_err();
                    assert_eq!(err.code, code);
                    let failed = enc.failed(err);
                    assert_eq!(failed["response"]["error"]["code"], code);
                    let response = failed["response"].clone();
                    (vec![failed], response)
                } else {
                    result.unwrap();
                    enc.finish(&mut asm, &settled)
                };
                assert_eq!(
                    deltas(&tail),
                    if exact && final_available {
                        vec!["  Final `raw`  "]
                    } else {
                        vec![]
                    }
                );
                frames.extend(tail);

                // Independently literal-checked wire history (not a copy of the
                // earlier frame vector). Failure may have closed wire items
                // but MUST NOT advertise them as canonical terminal output.
                let closed = frames
                    .iter()
                    .filter(|f| f["type"] == "response.output_item.done")
                    .map(|f| f["item"].clone())
                    .collect::<Vec<_>>();
                let actual = closed
                    .iter()
                    .map(|i| {
                        (
                            i["phase"].as_str().unwrap(),
                            i["content"][0]["text"].as_str().unwrap(),
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(actual, expected);
                assert_sequential_messages(&frames, &json!({"output":closed}));
                let end = frames.last().unwrap();
                assert_eq!(end["response"], response);
                if error.is_some() {
                    assert_eq!(end["type"], "response.failed");
                    assert_eq!(response["status"], "failed");
                    assert_eq!(response["output"], json!([]));
                } else {
                    assert_eq!(end["type"], "response.completed");
                    assert_eq!(response["status"], "completed");
                    assert_eq!(response["end_turn"], true);
                    assert_eq!(response["output"], json!(closed));
                }
                let canonical = response["output"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| crate::turn::canonical_item(i).unwrap().unwrap())
                    .collect::<Vec<_>>();
                let expected_canonical = if error.is_some() {
                    vec![]
                } else {
                    expected.iter().map(|(phase,text)| json!({"type":"message","role":"assistant","phase":phase,"parts":[text]})).collect::<Vec<_>>()
                };
                assert_eq!(canonical, expected_canonical);
                assert_eq!(
                    frames
                        .iter()
                        .filter(|f| matches!(
                            f["type"].as_str(),
                            Some("response.completed" | "response.failed")
                        ))
                        .count(),
                    1
                );
                eprintln!("ENCODER_TRACE exact={exact} terminal={terminal} steps={steps:?} closed={actual:?} final={}", end["type"]);
                count += 1;
            }
        }
        assert_eq!(count, 6);
    }

    #[test]
    fn w2_terminal_raw_joined_bounds_and_defensive_reconciliation() {
        let limit = crate::stream::MAX_FINAL_ANSWER_BYTES;
        for multibyte in [false, true] {
            for offset in [-1isize, 0, 1] {
                let first = if multibyte {
                    "한".repeat(174762)
                } else {
                    "a".repeat(524287)
                };
                let total = (limit as isize + offset) as usize;
                let remainder = total - first.len() - 2;
                let last = if multibyte {
                    "😀".repeat(remainder / 4) + &"x".repeat(remainder % 4)
                } else {
                    "b".repeat(remainder)
                };
                assert_eq!(first.len() + 2 + last.len(), total);
                for exact in [false, true] {
                    let mut assembly = TurnAssembly::new(exact);
                    let settled = json!({"state":"settled","items":[
                        {"id":"a","kind":"answer","text":first},
                        {"id":"b","kind":"answer","text":last}
                    ]});
                    let result = assembly.reconcile_settled(&settled);
                    if offset <= 0 {
                        result.unwrap();
                        assert_eq!(assembly.items.len(), 2);
                        assert_eq!(
                            assembly.items[0].content,
                            crate::stream::AssembledContent::Answer(first.clone())
                        );
                        assert_eq!(
                            assembly.items[1].content,
                            crate::stream::AssembledContent::Answer(last.clone())
                        );
                    } else {
                        assert_eq!(result.unwrap_err().code, "native_content_bound");
                    }
                }
            }
        }
        let mut assembly = TurnAssembly::default();
        let settled = json!({"state":"settled","items":[
            {"id":"a","kind":"commentary","text":"old"},
            {"id":"","kind":"answer","text":"ignored"},
            {"id":"b","kind":"answer","text":"final"},
            {"id":"a","kind":"commentary","text":"new"},
            {"id":"b","kind":"unknown","text":"ignored"},
            {"id":"a","kind":"commentary","text":""}
        ]});
        assembly.reconcile_settled(&settled).unwrap();
        assert_eq!(
            assembly
                .items
                .iter()
                .map(|i| i.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(
            assembly.items[0].content,
            crate::stream::AssembledContent::Commentary("new".into())
        );
        assert_eq!(
            assembly.items[1].content,
            crate::stream::AssembledContent::Answer("final".into())
        );
        for kind in ["answer", "partial_answer"] {
            let mut assembly = TurnAssembly::default();
            let bad = json!({"state":"settled","items":[{"id":"a","kind":kind,"text":"x".repeat(limit+1)}]});
            assert_eq!(
                assembly.reconcile_settled(&bad).unwrap_err().code,
                "native_content_bound"
            );
        }
        let mut assembly = TurnAssembly::default();
        assembly.apply_event(StreamEvent::Overflow);
        assert_eq!(
            assembly.reconcile_settled(&settled).unwrap_err().code,
            "cdp_lane_overflow"
        );
    }

    #[test]
    fn exact_output_does_not_stream_provisional_text() {
        let mut enc = ResponsesEncoder::new("resp_exact".into(), "model".into());
        let mut assembly = TurnAssembly::new(true);
        let change = assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "answer:live".into(),
            item_kind: StreamItemKind::Answer,
            text: "draft".into(),
            committed: false,
            streamable: true,
            order: ItemOrder::Tail,
        });
        assert!(enc.flush_update(&mut assembly, change).is_empty());
        let raw = "{\"value\":\"<bold>literal</bold>\"}";
        let settled =
            json!({"state":"settled","items":[{"id":"final","kind":"answer","text":raw}]});
        assembly.reconcile_settled(&settled).unwrap();
        let (_, response) = enc.finish(&mut assembly, &settled);
        assert_eq!(response["output"][0]["content"][0]["text"], raw);
    }

    #[test]
    fn commentary_only_and_output_unavailable_do_not_publish_final_answer() {
        for settled in [
            json!({
                "state": "settled",
                "output_unavailable": true,
                "items": [{"id": "c1", "kind": "commentary", "text": "Only progress"}]
            }),
            json!({
                "state": "settled",
                "items": [{"id": "c1", "kind": "commentary", "text": "Only commentary"}]
            }),
            json!({"state": "settled", "items": []}),
            json!({"state":"settled","items":[{"id":"p","kind":"partial_answer","text":"Partial only"}]}),
            json!({"state":"settled","items":[{"id":"r","kind":"reasoning_summary","text":"PUBLIC_SUMMARY_ONLY"}]}),
        ] {
            let mut assembly = TurnAssembly::default();
            assembly.reconcile_settled(&settled).unwrap();
            let (_, response) = ResponsesEncoder::new("resp_empty".into(), "model".into())
                .finish(&mut assembly, &settled);
            assert_eq!(response["end_turn"], true);
            assert!(response["output"]
                .as_array()
                .unwrap()
                .iter()
                .all(|i| i["phase"] != "final_answer"));
            let mut exact = TurnAssembly::new(true);
            let err = exact.reconcile_settled(&settled).unwrap_err();
            assert_eq!(err.code, "chatgpt_output_unavailable");
        }
    }

    #[tokio::test]
    async fn exact_cooldown_refusal_from_page_driver_clears_only_in_caller() {
        let store = Arc::new(ResponseThreadMap::default());
        let lease = store.lease("session:cooldown").unwrap();
        let params = json!({"lane_id":"cooldown","native_candidate":{
            "parent_message_id":"parent","messages":[{"id":"user","role":"user","parts":["fixture"]}]
        },"model":"auto","preserve_text":true});
        lease
            .mark_sending(PendingSend {
                lane_id: "cooldown".into(),
                user_message_id: Some("user".into()),
                ..Default::default()
            })
            .unwrap();
        let result = crate::driver::fixture_page_driver_stream(
            &params,
            "ack-cooldown",
            None,
            Some(&lease),
            None,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(result["state"], "rejected");
        assert_eq!(result["retry_after"], "60");
        assert!(lease.entry().unwrap().sending.unwrap().admitted);
        let err = settle_and_commit(
            &result,
            &mut TurnAssembly::new(true),
            &mut ResponsesEncoder::new("cooldown".into(), "model".into()),
            None,
            Some(&lease),
            "cooldown",
        )
        .unwrap_err();
        assert_eq!(err.code, "rate_limit_exceeded");
        assert_eq!(err.retry_after.as_deref(), Some("60"));
        assert!(lease.entry().is_none());
    }

    #[test]
    fn preeffect_rejection_preserves_original_binding_and_storage_failure() {
        for scope in ["fresh", "bound", "handoff", "write-failure"] {
            let root =
                std::env::temp_dir().join(format!("cgp-rejection-{}", random_hex(8).unwrap()));
            std::fs::create_dir(&root).unwrap();
            std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
            let store = Arc::new(ResponseThreadMap::open(&root).unwrap());
            let key = "session:original";
            if matches!(scope, "bound" | "handoff") {
                let mut entry = ThreadEntry::default();
                entry.chat_id = "old-chat".into();
                entry.account_id = Some("account".into());
                entry.core_thread_id = Some("core".into());
                store.record([(key.into(), entry)]).unwrap();
            }
            let lease = store.lease(key).unwrap();
            let before = lease.entry();
            lease
                .mark_sending(PendingSend {
                    lane_id: "lane".into(),
                    user_message_id: Some("user".into()),
                    chat_id: (scope == "bound").then(|| "old-chat".into()),
                    core_thread_id: before.as_ref().and_then(|r| r.core_thread_id.clone()),
                    handoff_window: (scope == "handoff").then_some(1),
                    ..Default::default()
                })
                .unwrap();
            let pending = lease.entry();
            let bindings = root.join("bindings");
            let held = root.join("held-bindings");
            if scope == "write-failure" {
                std::fs::rename(&bindings, &held).unwrap();
            }
            let proof = json!({"state":"rejected","executed":false,"lane_id":"lane","error":"host_rootfs_not_found"});
            let err = settle_and_commit(
                &proof,
                &mut TurnAssembly::new(true),
                &mut ResponsesEncoder::new("lane".into(), "model".into()),
                None,
                Some(&lease),
                "lane",
            )
            .unwrap_err();
            let expected = if scope == "write-failure" {
                assert_eq!(err.code, "response_thread_map_write");
                assert!(err.detail.contains("proved nonexecution"));
                assert_eq!(lease.entry(), pending);
                std::fs::rename(&held, &bindings).unwrap();
                pending
            } else {
                assert!(err.detail.contains("host_rootfs_not_found"));
                assert_eq!(lease.entry(), before);
                // A second clear is not idempotently successful.
                assert!(lease.reject_pending("lane", &proof).is_err());
                before
            };
            drop(lease);
            drop(store);
            let reopened = ResponseThreadMap::open(&root).unwrap();
            assert_eq!(reopened.get(key), expected, "{scope}");
            drop(reopened);
            std::fs::remove_dir_all(root).unwrap();
        }
        let proof = json!({"state":"rejected","executed":false,"lane_id":"utility","error":"host_rootfs_not_found"});
        assert!(settle_and_commit(
            &proof,
            &mut TurnAssembly::new(true),
            &mut ResponsesEncoder::new("utility".into(), "model".into()),
            None,
            None,
            "utility"
        )
        .unwrap_err()
        .detail
        .contains("host_rootfs_not_found"));
    }

    #[test]
    fn original_pending_commit_survives_restart_and_requires_exact_identity() {
        use crate::session::{prefix_extend, DispatchIdentity, PendingSend};
        let dir = std::env::temp_dir().join(format!("cgp-original-{}", random_hex(6).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let input = crate::turn::canonical_input(
            &json!({"input":[{"role":"user","content":"Original request"}]}),
        )
        .unwrap();
        let digest = prefix_extend([0; 32], &input);
        let p = PendingSend {
            lane_id: "lane".into(),
            user_message_id: Some("user-anchor".into()),
            parent: Some("planned-parent".into()),
            project_id: Some("project".into()),
            core_thread_id: Some("core".into()),
            input_len: input.len(),
            input_sha256: digest,
            ..PendingSend::default()
        };
        let key = "response:lane";
        let lease = store.lease(key).unwrap();
        lease.mark_sending(p.clone()).unwrap();
        assert!(lease.mark_sending(p.clone()).is_err());
        let identity = DispatchIdentity {
            account_id: "account".into(),
            project_id: Some("project".into()),
            chat_id: None,
            user_message_id: "user-anchor".into(),
            parent_message_id: "actual-parent".into(),
        };
        assert!(lease.refine_identity("wrong-lane", &identity).is_err());
        let mut wrong = identity.clone();
        wrong.user_message_id = "wrong-user".into();
        assert!(lease.refine_identity("lane", &wrong).is_err());
        lease.refine_identity("lane", &identity).unwrap();
        let mut learned = identity.clone();
        learned.chat_id = Some("new-chat".into());
        lease.refine_identity("lane", &learned).unwrap();
        assert!(lease.refine_identity("lane", &identity).is_err());
        let mut wrong = learned.clone();
        wrong.chat_id = Some("other-chat".into());
        assert!(lease.refine_identity("lane", &wrong).is_err());
        wrong = learned.clone();
        wrong.parent_message_id = "other-parent".into();
        assert!(lease.refine_identity("lane", &wrong).is_err());
        assert!(lease
            .reject_pending(
                "lane",
                &json!({"state":"rejected","executed":false,"lane_id":"lane"})
            )
            .is_err());
        assert!(store
            .bind_chat_conditional(
                "new-chat",
                Some("account"),
                Some("project"),
                Some("head"),
                Some("account"),
                Some("project"),
                Some("head"),
                None,
                "other-core"
            )
            .is_err());
        drop(lease);
        drop(store);
        let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let lease = store.lease(key).unwrap();
        let pending = lease.entry().unwrap().sending.unwrap();
        assert!(pending.admitted);
        assert!(pending.fresh_chat);
        assert_eq!(pending.parent.as_deref(), Some("actual-parent"));
        assert_eq!(pending.chat_id.as_deref(), Some("new-chat"));
        let mut result = serde_json::to_value(identity).unwrap();
        result["state"] = json!("settled");
        result["lane_id"] = json!("lane");
        result["chat_id"] = json!("new-chat");
        let mut wrong = result.clone();
        wrong["account_id"] = json!("different-account");
        assert!(lease.commit_pending("lane", &wrong, None).is_err());
        assert_eq!(store.get(key).unwrap().sending.as_ref(), Some(&pending));
        let entry = lease.commit_pending("lane", &result, None).unwrap();
        assert!(entry.sending.is_none());
        assert_eq!(entry.chat_id, "new-chat");
        assert_eq!(store.core_key("core").as_deref(), Some(key));
        let state = entry.native.as_ref().unwrap();
        assert!(state.remote_head.is_none());
        assert_eq!(state.user_message_id.as_deref(), Some("user-anchor"));
        assert_eq!(state.parent_message_id.as_deref(), Some("actual-parent"));
        assert!(state.fresh_chat);
        assert!(state.output_unavailable);
        assert!(lease.commit_pending("lane", &result, None).is_err());

        let prepare =
            |body: &Value| TurnPlan::prepare(body, Some(&entry), None, &McpConfig::default());
        let same = json!({"input":[{"role":"user","content":"Original request"}]});
        assert_eq!(
            prepare(&same).err().unwrap().code,
            "response_input_already_sent"
        );
        let progress = json!({"input":[{"role":"user","content":"Original request"},{"role":"assistant","content":"Previously observed draft"},
            {"type":"reasoning","summary":[{"type":"summary_text","text":"public work"}]},
            {"role":"user","content":"<turn_aborted>machine only"}]});
        assert_eq!(
            prepare(&progress).err().unwrap().code,
            "native_user_input_required"
        );
        let mut next = progress;
        next["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"New user request"}));
        let plan = prepare(&next).unwrap();
        assert_eq!(plan.parent, "user-anchor");
        assert_eq!(plan.input_len, 5);
        assert!(!plan
            .messages
            .iter()
            .any(|m| m["parts"][0] == "Previously observed draft"));
        assert!(plan
            .messages
            .iter()
            .any(|m| m["parts"][0] == "New user request"));
        drop(lease);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn per_row_store_isolates_corrupt_rows_persists_pending_and_blocks_duplicate_writer() {
        use crate::session::{sha256_hex, PendingSend, ThreadBinding, ThreadEntry, THREAD_SCHEMA};
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("cgp-binding-{}", random_hex(6).unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let store = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        // Second writer on the same root must fail via flock.
        assert!(ResponseThreadMap::open(&dir).is_err());

        // Write healthy session B and pending session P.
        let mut entry_b = ThreadEntry::default();
        entry_b.chat_id = "chat-b".into();
        entry_b.account_id = Some("acct-1".into());
        entry_b.project_id = Some("proj-1".into());
        entry_b.input_len = 2;
        entry_b.prefix_sha256 = [1u8; 32];
        entry_b.native = Some(ThreadBinding {
            response_id: "resp_b".into(),
            remote_head: Some("msg_b".into()),
            user_message_id: None,
            parent_message_id: None,
            fresh_chat: false,
            request_input_len: 1,
            request_input_sha256: [1u8; 32],
            output_unavailable: false,
        });
        store.record([("session:s_b".into(), entry_b)]).unwrap();
        store
            .lease("session:s_pending")
            .unwrap()
            .mark_sending(PendingSend {
                lane_id: "resp_p1".into(),
                user_message_id: Some("u1".into()),
                parent: Some("p0".into()),
                chat_id: Some("chat-p".into()),
                input_len: 1,
                input_sha256: [2u8; 32],
                ..PendingSend::default()
            })
            .unwrap();
        drop(store);

        // Corrupt session C row file on disk.
        let bindings = dir.join("bindings");
        let corrupt_path = bindings.join(format!("{}.json", sha256_hex(b"session:s_corrupt")));
        std::fs::write(&corrupt_path, b"{not-valid-json").unwrap();
        std::fs::set_permissions(&corrupt_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // A canonical direct row retains its original identity across reopen and update.
        let direct_path = bindings.join(format!("{}.json", sha256_hex(b"session:s_direct")));
        let direct = json!({
            "schema": THREAD_SCHEMA,
            "key": "session:s_direct",
            "entry": {
                "chat_id": "chat-d",
                "account_id": "acct-1",
                "project_id": "proj-1",
                "input_len": 2,
                "prefix_sha256": vec![0u8; 32],
                "native": {
                    "response_id": "resp_d",
                    "remote_head": "msg_d",
                    "request_input_len": 1,
                    "request_input_sha256": vec![0u8; 32]
                }
            }
        });
        std::fs::write(&direct_path, serde_json::to_vec(&direct).unwrap()).unwrap();
        std::fs::set_permissions(&direct_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let original_direct = std::fs::read(&direct_path).unwrap();
        let reopened = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(std::fs::read(&direct_path).unwrap(), original_direct);
        let b_path = bindings.join(format!("{}.json", sha256_hex(b"session:s_b")));
        let written: Value = serde_json::from_slice(&std::fs::read(b_path).unwrap()).unwrap();
        assert_eq!(written["schema"], THREAD_SCHEMA);
        assert_eq!(reopened.corrupt_row_count(), 1);
        assert!(reopened.check_key_health("session:s_corrupt").is_err());
        assert!(reopened.check_key_health("session:s_b").is_ok());

        let b = reopened.get("session:s_b").unwrap();
        assert_eq!(b.chat_id, "chat-b");
        assert_eq!(b.native.unwrap().remote_head.as_deref(), Some("msg_b"));

        let d = reopened.get("session:s_direct").unwrap();
        assert_eq!(d.chat_id, "chat-d");
        reopened
            .update_key(
                "session:s_direct",
                |e| {
                    let mut row = e.unwrap().clone();
                    row.input_len += 1;
                    Ok(Some(row))
                },
                |p| std::fs::File::open(p)?.sync_all(),
            )
            .unwrap();
        let normalized: Value =
            serde_json::from_slice(&std::fs::read(&direct_path).unwrap()).unwrap();
        assert_eq!(normalized["schema"], THREAD_SCHEMA);
        assert_eq!(normalized["entry"]["chat_id"], "chat-d");

        let p = reopened.get("session:s_pending").unwrap();
        assert_eq!(p.sending.unwrap().lane_id, "resp_p1");

        // A renamed row whose directory fsync fails must remain visible
        // to the owner, but cannot be used to admit a subsequent operation.
        let err = reopened.update_key(
            "session:s_b",
            |existing| {
                let mut entry = existing.unwrap().clone();
                entry.chat_id = "chat-b-new".into();
                Ok(Some(entry))
            },
            |_| Err(std::io::Error::other("injected fsync failure")),
        );
        assert!(err.is_err());
        assert_eq!(reopened.get("session:s_b").unwrap().chat_id, "chat-b-new");
        assert!(reopened.check_key_health("session:s_b").is_err());
        assert!(reopened
            .update_key("session:s_b", |e| Ok(e.cloned()), |_| Ok(()))
            .is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_model_config_avoids_hardcoded_versions() {
        let cfg = ModelConfig::default();
        assert_eq!(cfg.available, vec!["auto"]);
    }

    use crate::driver::BoxFuture;

    struct ObserveOnly(Value);
    macro_rules! no_args {
        ($($name:ident),*) => {$(
            fn $name(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { panic!("unexpected non-observation operation") })
            }
        )*}
    }
    macro_rules! with_args {
        ($($name:ident),*) => {$(
            fn $name(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { panic!("unexpected non-observation operation") })
            }
        )*}
    }
    impl DriverBackend for ObserveOnly {
        fn host_running(&self) -> BoxFuture<'_, bool> {
            Box::pin(async { true })
        }
        no_args!(status, viewer_info, restart_host);
        with_args!(
            list_chats,
            read_chat,
            rename_chat,
            list_projects,
            read_project,
            create_project,
            stop_generation,
            list_connectors,
            register_connector,
            refresh_connector
        );
        fn send_message<'a>(
            &'a self,
            _: Value,
            _: Option<crate::cdp::LaneSender>,
            _: Option<&'a ThreadLease>,
            _: Option<tokio::sync::watch::Receiver<bool>>,
        ) -> BoxFuture<'a, Result<Value>> {
            Box::pin(async { panic!("must never dispatch") })
        }
        fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
            let v = self.0.clone();
            Box::pin(async move { Ok(v) })
        }
    }
    #[tokio::test]
    async fn reconciliation_preserves_learned_identity_and_retry_after() {
        let store = Arc::new(ResponseThreadMap::default());
        let lease = store.lease("session:probe").unwrap();
        lease
            .mark_sending(PendingSend {
                lane_id: "lane".into(),
                user_message_id: Some("user".into()),
                project_id: Some("project".into()),
                ..Default::default()
            })
            .unwrap();
        lease
            .refine_identity(
                "lane",
                &DispatchIdentity {
                    account_id: "account".into(),
                    project_id: Some("project".into()),
                    chat_id: None,
                    user_message_id: "user".into(),
                    parent_message_id: "parent".into(),
                },
            )
            .unwrap();
        let pending = lease.entry().unwrap().sending.unwrap();
        let observe: Arc<dyn DriverBackend> = Arc::new(ObserveOnly(json!({
            "state":"in_progress","lane_id":"lane","chat_id":"new-chat","account_id":"account",
            "project_id":"project","user_message_id":"user","parent_message_id":"parent","generating":true
        })));
        let err = reconcile_pending_send(&observe, &lease, &pending)
            .await
            .unwrap_err();
        assert_eq!(err.code, "response_pending_unknown");
        let pending = lease.entry().unwrap().sending.unwrap();
        assert_eq!(pending.chat_id.as_deref(), Some("new-chat"));
        assert!(pending.admitted);
        assert!(err.detail.contains("new-chat"));
        let throttle: Arc<dyn DriverBackend> = Arc::new(ObserveOnly(json!({
            "state":"unknown","lane_id":"lane","error":"backend_http_429","retry_after":"45"
        })));
        let err = reconcile_pending_send(&throttle, &lease, &pending)
            .await
            .unwrap_err();
        assert_eq!(err.code, "response_pending_unknown");
        assert_eq!(err.retry_after.as_deref(), Some("45"));
        assert!(err.detail.contains("backend_http_429"));
        assert_eq!(lease.entry().unwrap().sending.unwrap(), pending);
        let semantic: Arc<dyn DriverBackend> = Arc::new(ObserveOnly(json!({
            "state":"unknown","lane_id":"lane","error":"backend_semantic_error",
            "detail":r#"{"message":"graph unavailable","code":"fixture_graph"}"#,"retry_after":"17"
        })));
        let err = reconcile_pending_send(&semantic, &lease, &pending)
            .await
            .unwrap_err();
        assert_eq!(err.code, "response_pending_unknown");
        assert_eq!(err.retry_after.as_deref(), Some("17"));
        assert!(err.detail.contains("backend_semantic_error"));
        assert!(err.detail.contains("graph unavailable"));
        assert!(err.detail.contains("fixture_graph"));
        assert_eq!(lease.entry().unwrap().sending.unwrap(), pending);
        // Fresh observation has its own header, or none; preserve the pending
        // identity and project exactly that observation into the HTTP error.
        for header in [None, Some("7")] {
            let mut observed = json!({
                "state":"unknown","lane_id":"lane","error":"backend_semantic_error",
                "detail":r#"{"code":"fixture_new_observation","message":"new observation denied"}"#
            });
            if let Some(header) = header {
                observed["retry_after"] = json!(header);
            }
            let fresh: Arc<dyn DriverBackend> = Arc::new(ObserveOnly(observed));
            let err = reconcile_pending_send(&fresh, &lease, &pending)
                .await
                .unwrap_err();
            assert_eq!(err.code, "response_pending_unknown");
            assert!(err.detail.contains("fixture_new_observation"));
            assert_eq!(err.retry_after.as_deref(), header);
            assert_eq!(lease.entry().unwrap().sending.unwrap(), pending);
            let response = axum::response::IntoResponse::into_response(err);
            assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
            assert_eq!(
                response
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .and_then(|value| value.to_str().ok()),
                header
            );
        }
        let mut rejected = json!({"state":"rejected","executed":false,"lane_id":"lane","chat_id":"new-chat",
            "account_id":"account","project_id":"project","user_message_id":"different-user","parent_message_id":"parent"});
        let wrong: Arc<dyn DriverBackend> = Arc::new(ObserveOnly(rejected.clone()));
        assert!(reconcile_pending_send(&wrong, &lease, &pending)
            .await
            .is_err());
        assert_eq!(lease.entry().unwrap().sending.unwrap(), pending);
        rejected["user_message_id"] = json!("user");
        let refused: Arc<dyn DriverBackend> = Arc::new(ObserveOnly(rejected));
        assert!(reconcile_pending_send(&refused, &lease, &pending)
            .await
            .is_err());
        assert_eq!(lease.entry().unwrap().sending.unwrap(), pending);
    }
}
