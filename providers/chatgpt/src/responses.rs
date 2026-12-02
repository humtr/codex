//! Type 1 OpenAI-compatible `/v1/models` and `/v1/responses` HTTP handlers.
//!
//! Orchestrates `catalog`, `session`, `turn`, and `stream` so each user turn
//! dispatches one prompt-box-identical `POST /f/conversation` without
//! `local_function_names` while ChatGPT executes registered remote MCP
//! connectors server-side inside that single turn.

#[cfg(test)]
use crate::catalog::CatalogModel;
pub use crate::catalog::{
    build_codex_model_catalog, fallback_catalog_models, new_live_model_set, normalize_catalog,
    resolve_dispatch_model_and_effort, sync_catalog_from_status, sync_model_catalog_file,
    validate_reasoning_effort, LiveModelSet,
};
pub use crate::session::ResponseThreadMap;

use crate::cdp::lane_channel;
use crate::compaction::{self, Handoff};
use crate::config::{random_hex, HistoryConfig, McpConfig, ModelConfig};
use crate::driver::DriverBackend;
use crate::error::{ProviderError, Result};
use crate::session::{
    wire_uuid, HandoffResult, PendingSend, ThreadBinding, ThreadEntry, ThreadLease,
};
#[cfg(test)]
use crate::stream::SSE_IDLE;
use crate::stream::{
    estimate_tokens, format_sse_frame, send_chunk_until, send_frames, send_frames_until,
    CancelTurnGuard, MpscSseStream, ResponsesEncoder, TurnAssembly, RESPONSES_WAIT_MS,
    SSE_KEEPALIVE_INTERVAL, SSE_LIMIT,
};
use crate::turn::{
    build_utility_wire_messages, derive_auto_project_name, extract_workspace_cwd,
    is_background_utility_request, is_compaction_request, TurnPlan, TurnStrategy,
};
use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub async fn handle_models(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    catalog_path: Option<&Path>,
    live_models: Option<&LiveModelSet>,
    parallel_tool_calls: bool,
) -> Json<Value> {
    let mut ids: Vec<String> = model_cfg.available.clone();
    if let Ok(st) = driver.status().await {
        if st.get("state").and_then(Value::as_str) == Some("ok") {
            sync_catalog_from_status(
                catalog_path,
                &st,
                model_cfg,
                live_models,
                parallel_tool_calls,
            );
            let live = crate::catalog::catalog_models_from_status(&st);
            if !live.is_empty() {
                let catalog = build_codex_model_catalog(&live, model_cfg, parallel_tool_calls);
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
    live_models: Option<&LiveModelSet>,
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
        live_models,
        SSE_IDLE,
        body,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_responses_with_metadata(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    mcp_cfg: &McpConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    turn_metadata: Option<Value>,
    live_models: Option<&LiveModelSet>,
    sse_idle: Duration,
    body: Value,
) -> Result<Response> {
    let requested_model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&model_cfg.default)
        .to_owned();
    let requested_effort = validate_reasoning_effort(
        body.get("reasoning")
            .and_then(|r| r.get("effort"))
            .and_then(Value::as_str),
    )?;
    let known_slugs = live_models
        .and_then(|lock| lock.read().ok().map(|guard| guard.clone()))
        .unwrap_or_else(|| {
            model_cfg
                .available
                .iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        });
    if is_compaction_request(turn_metadata.as_ref()) {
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
        let summary = compaction::summarize(model, &body).await?;
        let id = compaction::local_response_id(turn, &summary);
        let mut encoder = ResponsesEncoder::new(id, requested_model);
        let mut assembly = TurnAssembly::new(true);
        let result = json!({"state":"settled","assistant_text":summary});
        assembly.reconcile_settled(&result)?;
        let mut frames = encoder.start();
        let (closing, response) = encoder.finish(&mut assembly, &result)?;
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
    let utility = is_background_utility_request(turn_metadata.as_ref(), &body);
    let (mut model, mut effort) = resolve_dispatch_model_and_effort(
        &requested_model,
        requested_effort.as_deref(),
        &known_slugs,
    );
    if utility {
        let preferred_instant = format!("{}-instant", requested_model.trim().to_ascii_lowercase());
        if known_slugs.contains(&preferred_instant) {
            model = preferred_instant;
            effort = None;
        } else if let Some(instant) = known_slugs.iter().filter(|s| s.ends_with("-instant")).max() {
            model = instant.clone();
            effort = None;
        } else if !known_slugs.is_empty()
            && !known_slugs.contains(&model)
            && !matches!(model.as_str(), "auto" | "research")
        {
            model = model_cfg.default.clone();
            effort = None;
        }
    }
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(true);
    let resp_id = format!("resp_{}", random_hex(8)?);
    let lane_id = resp_id.clone();

    let preserve_text = utility
        || matches!(
            body["text"]["format"]["type"].as_str(),
            Some("json_schema" | "json_object")
        );
    let assembly = TurnAssembly::new(preserve_text);
    let mut encoder = ResponsesEncoder::new(resp_id.clone(), requested_model.clone());
    encoder.input_tokens = estimate_tokens(&json!([body["input"], body["instructions"]]));

    if utility {
        let util_messages = build_utility_wire_messages(&body)?;
        let (util_project_id, temporary) = if let Some(pid) = history_cfg
            .utility_project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            (Some(pid.to_owned()), false)
        } else if let Some(pname) = history_cfg
            .utility_project_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved = threads
                .resolve_project_by_name(&driver, pname, Some("project_v2"))
                .await
                .ok()
                .flatten();
            let is_temp = resolved.is_none();
            (resolved, is_temp)
        } else {
            (None, true)
        };
        let parent = wire_uuid()?;
        let send_payload = json!({
            "lane_id": lane_id,
            "chat_id": null,
            "project_id": util_project_id,
            "temporary": temporary,
            "prompt": "",
            "model": model,
            "reasoning_effort": effort,
            "preserve_text": preserve_text,
            "native_candidate": {
                "messages": util_messages,
                "parent_message_id": parent
            },
            "wait_ms": RESPONSES_WAIT_MS
        });
        return dispatch_responses_turn(
            driver,
            threads,
            None,
            None,
            None,
            None,
            None,
            None,
            send_payload,
            lane_id,
            assembly,
            encoder,
            stream,
            sse_idle,
        )
        .await;
    }

    let (mut session_key, core_thread_id) = match session_hint {
        Some(hint) => {
            if let Some(tid) = hint.strip_prefix("thread:") {
                let tid = tid.to_owned();
                let key = (tid.len() <= 512).then(|| format!("session:{tid}"));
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
    let lease = session_key
        .as_deref()
        .map(|key| threads.lease(key))
        .transpose()?;
    if let Some(key) = session_key.as_deref() {
        threads.check_key_health(key)?;
    }

    let mut prior = session_key.as_deref().and_then(|key| threads.get(key));
    if let (Some(key), Some(entry)) = (session_key.as_deref(), prior.as_ref()) {
        if let Some(pending) = entry.sending.as_ref() {
            prior = Some(reconcile_pending_send(&driver, &threads, key, pending, entry).await?);
        }
    }
    let chat_lease = prior
        .as_ref()
        .filter(|e| !e.chat_id.is_empty())
        .map(|e| {
            threads.lease(&format!(
                "chat:{}:{}",
                e.account_id.as_deref().unwrap_or(""),
                e.chat_id
            ))
        })
        .transpose()?;
    let expected_account = prior.as_ref().and_then(|e| e.account_id.clone());
    let inherited_project_id = prior.as_ref().and_then(|e| e.project_id.clone());
    let cwd = extract_workspace_cwd(&body, turn_metadata.as_ref());
    let active_connectors = if mcp_cfg.bridge_guidance && mcp_cfg.preferred_connectors.is_empty() {
        threads.active_mcp_connectors(&driver).await
    } else {
        Vec::new()
    };

    let plan = TurnPlan::prepare(
        &body,
        prior.as_ref(),
        &resp_id,
        TurnStrategy::McpSingleTurn,
        cwd.as_deref(),
        &active_connectors,
        mcp_cfg,
        turn_metadata.as_ref(),
    )?;
    if plan.fresh_handoff {
        prior = None;
    }

    let effective_project_id = if let Some(entry) = &prior {
        entry.project_id.clone()
    } else if let Some(pid) = inherited_project_id {
        Some(pid)
    } else if let Some(explicit) = turn_metadata
        .as_ref()
        .and_then(|m| m.get("project_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            history_cfg
                .project_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
    {
        Some(explicit.to_owned())
    } else if let Some(pname) = history_cfg
        .project_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        threads
            .resolve_project_by_name(&driver, pname, None)
            .await?
    } else if history_cfg.auto_project {
        let auto_name = derive_auto_project_name(cwd.as_deref());
        threads
            .resolve_project_by_name(&driver, &auto_name, None)
            .await?
    } else {
        None
    };

    if let Some(key) = session_key.as_deref() {
        threads.mark_sending(
            key,
            PendingSend {
                lane_id: lane_id.clone(),
                user_message_id: plan.last_user_message_id(),
                parent: Some(plan.parent.clone()),
                chat_id: prior
                    .as_ref()
                    .map(|e| e.chat_id.clone())
                    .filter(|s| !s.is_empty()),
                input_len: plan.input_len,
                input_sha256: plan.input_digest,
                handoff_window: None,
            },
        )?;
    }

    let send_payload = json!({
        "lane_id": lane_id,
        "chat_id": prior.as_ref().map(|entry| &entry.chat_id),
        "expected_account_id": expected_account,
        "project_id": effective_project_id,
        "prompt": "",
        "model": model,
        "reasoning_effort": effort,
        "preserve_text": preserve_text,
        "is_continuation": prior.is_some(),
        "native_candidate": {
            "messages": plan.messages,
            "parent_message_id": plan.parent
        },
        "wait_ms": RESPONSES_WAIT_MS
    });

    dispatch_responses_turn(
        driver,
        threads,
        lease,
        chat_lease,
        session_key,
        Some(plan),
        effective_project_id,
        core_thread_id,
        send_payload,
        lane_id,
        assembly,
        encoder,
        stream,
        sse_idle,
    )
    .await
}

pub async fn handoff(
    driver: Arc<dyn DriverBackend>,
    threads: Arc<ResponseThreadMap>,
    model_cfg: &ModelConfig,
    request: Handoff,
) -> Result<Value> {
    let invalid = || {
        ProviderError::bad_request(
            "handoff_source_invalid",
            "handoff must name a saved Core compaction",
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
    let key = threads.core_key(&request.thread_id).ok_or_else(|| {
        ProviderError::bad_request(
            "handoff_binding_missing",
            "Core has no bound ChatGPT conversation",
        )
    })?;
    let lease = threads.lease(&key)?;
    threads.check_key_health(&key)?;
    let lane = request.lane();
    let mut prior = threads.get(&key).ok_or_else(invalid)?;
    if let Some(pending) = &prior.sending {
        prior = reconcile_pending_send(&driver, &threads, &key, pending, &prior).await?;
    }
    if let Some(receipt) = prior
        .handoff
        .as_ref()
        .filter(|r| r.window >= request.window)
    {
        return if receipt.window == request.window && receipt.lane == lane {
            Ok(json!({"state":"settled","lane_id":lane,"chat_id":receipt.chat_id}))
        } else {
            Err(invalid())
        };
    }
    let account = prior.account_id.as_deref().ok_or_else(|| {
        ProviderError::bad_request(
            "handoff_account_unknown",
            "source ChatGPT account has not been verified",
        )
    })?;
    let user = wire_uuid()?;
    let parent = wire_uuid()?;
    let effort = validate_reasoning_effort(request.reasoning_effort.as_deref())?;
    let (model, effort) = resolve_dispatch_model_and_effort(
        &request.model,
        effort.as_deref(),
        &model_cfg.available.iter().cloned().collect(),
    );
    let mut pending = PendingSend {
        lane_id: lane.clone(),
        user_message_id: Some(user.clone()),
        parent: Some(parent.clone()),
        chat_id: None,
        input_len: request.input_len,
        input_sha256: request.input_sha256,
        handoff_window: Some(request.window),
    };
    threads.mark_sending(&key, pending.clone())?;
    let payload = json!({
        "lane_id":lane,"handoff":true,"expected_account_id":account,"project_id":prior.project_id,
        "model":model,"reasoning_effort":effort,
        "native_candidate":{"messages":[{"id":user,"role":"user","parts":[request.summary]}],
                            "parent_message_id":parent}
    });
    tokio::spawn(async move {
        let _lease = lease;
        let (events, mut receiver) = lane_channel();
        let mut owner = driver.stream_message(payload, events);
        let mut events_open = true;
        let result = loop {
            let event = tokio::select! {
                event = receiver.recv(), if events_open => event,
                result = &mut owner => break result,
            };
            match event {
                Some(crate::cdp::StreamEvent::ChatIdentified { chat_id })
                    if pending.chat_id.is_none() =>
                {
                    pending.chat_id = Some(chat_id);
                    threads.mark_sending(&key, pending.clone())?;
                }
                Some(_) => {}
                None => events_open = false,
            }
        };
        if let Ok(reply) = result {
            if reply["executed"] == false && pending.chat_id.is_none() {
                threads.clear_sending(&key, &lane)?;
                return Err(crate::stream::classify_driver_error(
                    reply["error"].as_str().unwrap_or("handoff_rejected"),
                    reply["detail"]
                        .as_str()
                        .unwrap_or("handoff was rejected before dispatch"),
                    reply["retry_after"].as_str().map(ToOwned::to_owned),
                ));
            }
            if pending.chat_id.is_none() && reply["lane_id"] == lane {
                if let Some(chat_id) = reply["chat_id"].as_str() {
                    pending.chat_id = Some(chat_id.to_owned());
                    threads.mark_sending(&key, pending.clone())?;
                }
            }
        }
        let final_entry = reconcile_pending_send(&driver, &threads, &key, &pending, &prior).await?;
        Ok(json!({"state":"settled","lane_id":lane,"chat_id":final_entry.chat_id}))
    })
    .await
    .map_err(|_| {
        ProviderError::unavailable(
            "handoff_unresolved",
            "original handoff outcome could not be read",
        )
    })?
}

async fn reconcile_pending_send(
    driver: &Arc<dyn DriverBackend>,
    threads: &ResponseThreadMap,
    key: &str,
    pending: &PendingSend,
    prior: &ThreadEntry,
) -> Result<ThreadEntry> {
    if let (Some(window), Some(user), Some(account)) = (
        pending.handoff_window,
        pending.user_message_id.as_deref(),
        prior.account_id.as_deref(),
    ) {
        let observation = driver
            .observe_chat(json!({
                "lane_id":pending.lane_id,"chat_id":pending.chat_id,"handoff_user_id":user,
                "expected_account_id":account,"project_id":prior.project_id
            }))
            .await?;
        if observation["state"] == "settled" && observation["lane_id"] == pending.lane_id {
            let chat = observation["chat_id"].as_str().filter(|x| {
                *x != prior.chat_id
                    && crate::control::is_safe_control_id(x)
                    && pending
                        .chat_id
                        .as_deref()
                        .is_none_or(|expected| expected == *x)
            });
            let head = observation["remote_head"]
                .as_str()
                .filter(|x| crate::control::is_safe_control_id(x));
            if let (Some(chat), Some(head)) = (chat, head) {
                let mut next = prior.clone();
                next.chat_id = chat.to_owned();
                next.input_len = pending.input_len;
                next.prefix_sha256 = pending.input_sha256;
                next.native = Some(ThreadBinding {
                    response_id: pending.lane_id.clone(),
                    remote_head: Some(head.to_owned()),
                    request_input_len: pending.input_len,
                    request_input_sha256: pending.input_sha256,
                    output_unavailable: false,
                });
                next.handoff = Some(HandoffResult {
                    window,
                    lane: pending.lane_id.clone(),
                    chat_id: chat.to_owned(),
                });
                next.sending = None;
                threads.record([(key.to_owned(), next.clone())])?;
                return Ok(next);
            }
        }
        return Err(ProviderError::unavailable(
            "response_pending_unknown",
            "original handoff is awaiting exact settlement proof",
        )
        .with_retry_after(observation["retry_after"].as_str().map(ToOwned::to_owned)));
    }
    let target_chat = pending
        .chat_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| (!prior.chat_id.is_empty()).then_some(prior.chat_id.as_str()));
    let mut query = json!({ "lane_id": pending.lane_id });
    if let Some(cid) = target_chat {
        query["chat_id"] = json!(cid);
    }
    if let Ok(obs) = driver.observe_chat(query).await {
        let same_lane =
            obs.get("lane_id").and_then(Value::as_str) == Some(pending.lane_id.as_str());
        let settled = obs.get("state").and_then(Value::as_str) == Some("settled");
        let obs_chat = obs
            .get("chat_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .or(target_chat);
        if settled && same_lane {
            if let Some(chat_id) = obs_chat {
                let remote_head = obs
                    .get("remote_head")
                    .or_else(|| obs.get("message_id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 256)
                    .map(str::to_owned);
                let recovered = ThreadEntry {
                    chat_id: chat_id.to_owned(),
                    account_id: prior.account_id.clone(),
                    project_id: prior.project_id.clone(),
                    core_thread_id: prior.core_thread_id.clone(),
                    input_len: pending.input_len,
                    prefix_sha256: pending.input_sha256,
                    native: Some(ThreadBinding {
                        response_id: pending.lane_id.clone(),
                        remote_head,
                        request_input_len: pending.input_len,
                        request_input_sha256: pending.input_sha256,
                        output_unavailable: true,
                    }),
                    sending: None,
                    handoff: prior.handoff.clone(),
                };
                threads.record([(key.to_owned(), recovered.clone())])?;
                return Ok(recovered);
            }
        }
    }
    let mut err = crate::error::ProviderError::bad_request(
        "response_pending_unknown",
        format!(
            "previous transmission on this session is unresolved (lane_id={}, chat_id={}); observe remote chat before sending again",
            pending.lane_id,
            target_chat.unwrap_or("unknown")
        ),
    );
    err.status = StatusCode::CONFLICT;
    Err(err)
}

#[allow(clippy::too_many_arguments)]
fn settle_and_commit(
    driver_res: &Value,
    assembly: &mut TurnAssembly,
    encoder: &mut ResponsesEncoder,
    projection_error: Option<crate::error::ProviderError>,
    plan: Option<&TurnPlan>,
    threads: &ResponseThreadMap,
    session_key: Option<&str>,
    lane_id: &str,
    effective_project_id: Option<String>,
    core_thread_id: Option<String>,
    cancel_guard: &mut CancelTurnGuard,
) -> Result<(Vec<Value>, Value)> {
    let remote_settled = driver_res.get("state").and_then(Value::as_str) == Some("settled")
        || driver_res.get("remote_settled").and_then(Value::as_bool) == Some(true);
    let pre_dispatch_rejected = driver_res.get("executed").and_then(Value::as_bool) == Some(false);
    let reconciled = assembly.reconcile_settled(driver_res);
    if remote_settled
        || pre_dispatch_rejected
        || reconciled
            .as_ref()
            .err()
            .is_some_and(|e| e.code != "chatgpt_response_in_progress")
    {
        cancel_guard.disarm();
    }
    if pre_dispatch_rejected {
        if let Some(key) = session_key {
            let _ = threads.clear_sending(key, lane_id);
        }
    }
    let finished = match (reconciled, projection_error) {
        (Err(err), _) => Err(err),
        (Ok(()), Some(err)) => Err(err),
        (Ok(()), None) => encoder.finish(assembly, driver_res),
    };
    if remote_settled {
        if let Some(plan) = plan {
            plan.commit(
                threads,
                session_key,
                driver_res,
                finished
                    .as_ref()
                    .ok()
                    .map(|(_, response)| &response["output"]),
                effective_project_id,
                core_thread_id,
            )?;
        }
    }
    finished
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_responses_turn(
    driver: Arc<dyn DriverBackend>,
    threads: Arc<ResponseThreadMap>,
    lease: Option<ThreadLease>,
    chat_lease: Option<ThreadLease>,
    session_key: Option<String>,
    plan: Option<TurnPlan>,
    effective_project_id: Option<String>,
    core_thread_id: Option<String>,
    send_payload: Value,
    lane_id: String,
    mut assembly: TurnAssembly,
    mut encoder: ResponsesEncoder,
    stream: bool,
    sse_idle: Duration,
) -> Result<Response> {
    if !stream {
        let (_lease, _chat_lease) = (lease, chat_lease);
        let mut cancel_guard = CancelTurnGuard::new(Arc::clone(&driver), lane_id.clone());
        let driver_res = driver.send_message(send_payload).await?;
        let (_, final_resp) = settle_and_commit(
            &driver_res,
            &mut assembly,
            &mut encoder,
            None,
            plan.as_ref(),
            &threads,
            session_key.as_deref(),
            &lane_id,
            effective_project_id,
            core_thread_id,
            &mut cancel_guard,
        )?;
        return Ok((StatusCode::OK, Json(final_resp)).into_response());
    }

    let (tx, rx) = mpsc::channel::<String>(32);
    for frame in encoder.start() {
        let _ = tx.try_send(format_sse_frame(&frame));
    }
    tokio::spawn(async move {
        let (_lease, _chat_lease) = (lease, chat_lease);
        let mut cancel = CancelTurnGuard::new(Arc::clone(&driver), lane_id.clone());
        let (event_tx, mut event_rx) = lane_channel();
        let mut turn = driver.stream_message(send_payload, event_tx);
        let mut keepalive = tokio::time::interval_at(
            tokio::time::Instant::now() + SSE_KEEPALIVE_INTERVAL,
            SSE_KEEPALIVE_INTERVAL,
        );
        let idle = tokio::time::sleep(sse_idle);
        let limit = tokio::time::sleep(SSE_LIMIT);
        tokio::pin!(idle, limit);
        let mut event_open = true;
        let mut projection_error = None;
        let outcome = loop {
            let write_deadline = idle.deadline().min(limit.deadline());
            tokio::select! {
                biased;
                _ = tx.closed() => {
                    cancel.cancel_now().await;
                    return;
                }
                _ = &mut limit => break Err(crate::error::ProviderError::unavailable(
                    "chatgpt_stream_limit",
                    "response exceeded two hours",
                )),
                _ = &mut idle => break Err(crate::error::ProviderError::unavailable(
                    "chatgpt_stream_idle",
                    if sse_idle.as_secs() > 0 {
                        format!("no upstream event within {}s", sse_idle.as_secs())
                    } else {
                        format!("no upstream event within {}ms", sse_idle.as_millis())
                    },
                )),
                event = event_rx.recv(), if event_open => {
                    match event {
                        Some(event) => {
                            idle.as_mut().reset(tokio::time::Instant::now() + sse_idle);
                            assembly.apply_event(event);
                            if projection_error.is_none() {
                                match encoder.flush_ready(&mut assembly) {
                                    Ok(frames) => {
                                        if !frames.is_empty() && !send_frames_until(&tx, frames, write_deadline).await {
                                            cancel.cancel_now().await;
                                            return;
                                        }
                                    }
                                    Err(err) => projection_error = Some(err),
                                }
                            }
                        }
                        None => event_open = false,
                    }
                }
                result = &mut turn => break result,
                _ = keepalive.tick() => {
                    if !send_chunk_until(&tx, ": keepalive\n\n".to_owned(), write_deadline).await {
                        cancel.cancel_now().await;
                        return;
                    }
                }
            }
        };
        let result = (|| -> Result<Vec<Value>> {
            let settled = outcome?;
            while let Ok(event) = event_rx.try_recv() {
                assembly.apply_event(event);
            }
            settle_and_commit(
                &settled,
                &mut assembly,
                &mut encoder,
                projection_error,
                plan.as_ref(),
                &threads,
                session_key.as_deref(),
                &lane_id,
                effective_project_id,
                core_thread_id,
                &mut cancel,
            )
            .map(|(frames, _)| frames)
        })();
        let frames = match result {
            Ok(frames) => frames,
            Err(err) => vec![encoder.failed(err)],
        };
        send_frames(&tx, frames).await;
    });

    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/event-stream; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        Body::from_stream(MpscSseStream { rx }),
    )
        .into_response())
}

use axum::body::Body;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::{StreamEvent, StreamItemKind};
    use crate::stream::ContentState;
    use crate::turn::{format_mcp_bridge_directive, TurnPlan, TurnStrategy};
    use std::collections::HashSet;

    #[test]
    fn model_catalog_omits_unverified_context_and_compaction_limits() {
        let models = vec![
            CatalogModel {
                slug: "gpt-6-2".into(),
                title: Some("GPT-6.2".into()),
                description: Some("Flagship".into()),

                tags: vec![],
            },
            CatalogModel {
                slug: "gpt-6-2-thinking".into(),
                title: Some("GPT-6.2".into()),
                description: None,

                tags: vec![],
            },
            CatalogModel {
                slug: "gpt-6.2-sol-wm".into(),
                title: Some("GPT-6.2 Sol".into()),
                description: None,

                tags: vec![],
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
    fn resolve_dispatch_routes_effort_variants() {
        let known: HashSet<String> = ["gpt-6-2", "gpt-6-2-instant", "gpt-6-2-thinking"]
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(
            resolve_dispatch_model_and_effort("gpt-6-2", Some("high"), &known),
            ("gpt-6-2-thinking".to_owned(), Some("high".to_owned()))
        );
        assert_eq!(
            resolve_dispatch_model_and_effort("gpt-6-2", Some("none"), &known),
            ("gpt-6-2-instant".to_owned(), None)
        );
    }

    #[test]
    fn utility_detection_excludes_compaction_and_normal_turns() {
        let compact = json!({
            "instructions": "Produce a summary of its thinking process and compact the conversation.",
            "input": [{"role": "user", "content": "hello"}]
        });
        assert!(!is_background_utility_request(None, &compact));

        let title = json!({
            "instructions": "Generate a concise, single-line task title.",
            "input": [{"role": "user", "content": "fix bug"}]
        });
        assert!(is_background_utility_request(None, &title));
        assert!(is_background_utility_request(
            Some(&json!({"request_kind":"turn", "thread_source":"thread_title"})),
            &json!({"input":"Structured title fixture"})
        ));
        assert!(!is_background_utility_request(
            Some(&json!({"request_kind":"compaction"})),
            &title
        ));

        // Codex CLI may attach session tools and generic request_kind=turn on title_gen.
        let title_with_tools = json!({
            "tools": [{"type": "function", "name": "exec_command"}],
            "input": [
                {"role": "developer", "content": "<permissions instructions>...</permissions instructions>"},
                {"role": "user", "content": "Generate a concise, single-line task title of at most 36 characters."}
            ]
        });
        assert!(is_background_utility_request(
            Some(&json!({"request_kind": "turn"})),
            &title_with_tools
        ));

        // Multi-turn conversations (prior assistant message) must never be diverted.
        let multi_turn = json!({
            "input": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "hi"},
                {"role": "user", "content": "Please generate a concise title for this conversation"}
            ]
        });
        assert!(!is_background_utility_request(None, &multi_turn));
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
        let active = vec!["TermuxShell".to_owned(), "TermuxChatGPT".to_owned()];
        let plan = TurnPlan::prepare(
            &body,
            None,
            "resp_1",
            TurnStrategy::McpSingleTurn,
            cwd.as_deref(),
            &active,
            &McpConfig::default(),
            None,
        )
        .unwrap();
        assert_eq!(plan.messages.len(), 3);
        assert_eq!(plan.messages[0]["hidden"], true);
        assert!(plan.messages[1].get("hidden").is_none());
        let dev = plan.messages[2]["parts"][0].as_str().unwrap();
        assert!(dev.contains("You are Codex."));
        assert!(dev.contains("[Termux MCP Single-Turn Execution Mode]"));
        assert!(dev.contains("TermuxShell, TermuxChatGPT"));
        assert!(dev.contains("/home/u/prj/codex"));
        assert_eq!(plan.messages[2]["one_turn"], true);
    }

    #[test]
    fn turn_plan_rejects_input_image_and_retired_tool_outputs() {
        let img = json!({"input": [{"role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,AA=="}]}]});
        let err = TurnPlan::prepare(
            &img,
            None,
            "resp_img",
            TurnStrategy::McpSingleTurn,
            None,
            &[],
            &McpConfig::default(),
            None,
        )
        .err()
        .unwrap();
        assert_eq!(err.code, "native_content_unsupported");

        let tool_out =
            json!({"input": [{"type": "function_call_output", "call_id": "c1", "output": "ok"}]});
        let err = TurnPlan::prepare(
            &tool_out,
            None,
            "resp_tool",
            TurnStrategy::McpSingleTurn,
            None,
            &[],
            &McpConfig::default(),
            None,
        )
        .err()
        .unwrap();
        assert_eq!(err.code, "local_tools_retired");
    }

    #[test]
    fn mcp_bridge_directive_respects_disabled_flag_and_preferred_list() {
        let disabled = McpConfig {
            bridge_guidance: false,
            preferred_connectors: vec![],
        };
        assert!(format_mcp_bridge_directive(Some("/tmp"), &[], &disabled).is_none());

        let pref = McpConfig {
            bridge_guidance: true,
            preferred_connectors: vec!["TermuxShell".into(), "TermuxCodex".into()],
        };
        let text = format_mcp_bridge_directive(Some("/repo"), &[], &pref).unwrap();
        assert!(text.contains("TermuxShell, TermuxCodex"));
        assert!(text.contains("/repo"));
    }

    #[test]
    fn stream_encoder_streams_append_only_reasoning_and_answer_with_usage() {
        let mut assembly = TurnAssembly::default();
        let mut enc = ResponsesEncoder::new("resp_s1".into(), "gpt-6-2".into());
        enc.input_tokens = 20;
        let _ = enc.start();

        assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "r1".into(),
            item_kind: StreamItemKind::ReasoningSummary,
            text: "Running TermuxShell".into(),
            committed: false,
            streamable: true,
        });
        let f1 = enc.flush_ready(&mut assembly).unwrap();
        assert!(f1
            .iter()
            .any(|f| f["type"] == "response.reasoning_summary_text.delta"));

        assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "r1".into(),
            item_kind: StreamItemKind::ReasoningSummary,
            text: "Running TermuxShell: git status".into(),
            committed: true,
            streamable: true,
        });
        let f2 = enc.flush_ready(&mut assembly).unwrap();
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
        let (_, final_resp) = enc
            .finish(
                &mut assembly,
                &json!({"usage": {"input_tokens": 100, "output_tokens": 25}}),
            )
            .unwrap();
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
            assembly.upsert_text(
                "a".into(),
                StreamItemKind::Answer,
                raw[..end].to_owned(),
                ContentState::Streaming,
            );
            frames.extend(enc.flush_ready(&mut assembly).unwrap());
        }
        assert!(frames
            .iter()
            .any(|f| f["type"] == "response.output_text.delta"));
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled).unwrap();
        frames.extend(tail);
        let delta: String = frames
            .iter()
            .filter(|f| f["type"] == "response.output_text.delta")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(delta, expected);
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame["sequence_number"], i);
            match frame["type"].as_str().unwrap() {
                "response.output_text.done" => assert_eq!(frame["text"], expected),
                "response.content_part.done" => assert_eq!(frame["part"]["text"], expected),
                "response.output_item.done" => {
                    assert_eq!(frame["item"]["content"][0]["text"], expected)
                }
                "response.completed" => assert_eq!(frame["response"], response),
                _ => {}
            }
        }
        for event in [
            "response.output_text.done",
            "response.content_part.done",
            "response.output_item.done",
            "response.completed",
        ] {
            assert_eq!(frames.iter().filter(|f| f["type"] == event).count(), 1);
        }
        assert_eq!(response["output"][0]["content"][0]["text"], expected);
        let mut nonstream = TurnAssembly::default();
        nonstream.reconcile_settled(&settled).unwrap();
        let (_, nonstream_response) =
            ResponsesEncoder::new("resp_projection".into(), "gpt-6-2".into())
                .finish(&mut nonstream, &settled)
                .unwrap();
        assert_eq!(response, nonstream_response);
    }

    #[test]
    fn answer_drafts_are_held_until_settlement_and_emitted_last() {
        let mut enc = ResponsesEncoder::new("resp_held".into(), "gpt-6-2".into());
        let mut assembly = TurnAssembly::default();
        assembly.upsert_text(
            "a".into(),
            StreamItemKind::Answer,
            "Draft".into(),
            ContentState::Mutable,
        );
        let live_frames = enc.flush_ready(&mut assembly).unwrap();
        assert!(live_frames.is_empty());

        let settled = json!({
            "state": "settled",
            "items": [
                {"id": "c1", "kind": "commentary", "text": "Checking..."},
                {"id": "a", "kind": "answer", "text": "Start <bold>Done</bold>"}
            ]
        });
        assembly.reconcile_settled(&settled).unwrap();
        let (frames, response) = enc.finish(&mut assembly, &settled).unwrap();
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
    fn revised_live_answer_keeps_emitted_prefix_and_commits_corrected_text() {
        let mut enc = ResponsesEncoder::new("resp_revised".into(), "model".into());
        let mut assembly = TurnAssembly::default();
        let mut frames = enc.start();
        for text in ["Original", "Original text", "Different"] {
            assembly.apply_event(StreamEvent::ItemUpsert {
                item_id: "answer:live".into(),
                item_kind: StreamItemKind::Answer,
                text: text.into(),
                committed: false,
                streamable: true,
            });
            frames.extend(enc.flush_ready(&mut assembly).unwrap());
        }
        assert!(frames.iter().any(|f| f["delta"] == "Original"));
        assert!(frames.iter().any(|f| f["delta"] == " text"));
        assert!(!frames.iter().any(|f| f["delta"] == "Different"));
        assembly.apply_event(StreamEvent::ItemRemove {
            item_id: "answer:live".into(),
        });
        assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
        let settled = json!({"state":"settled","items":[{"id":"new-final","kind":"answer","text":"Correct <bold>answer</bold>"}]});
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc.finish(&mut assembly, &settled).unwrap();
        frames.extend(tail);
        let emitted: String = frames
            .iter()
            .filter(|f| f["type"] == "response.output_text.delta")
            .map(|f| f["delta"].as_str().unwrap())
            .collect();
        assert_eq!(emitted, "Original text\n\n[Remote reply was revised; corrected answer follows.]\n\nCorrect **answer**");
        assert_eq!(response["output"][0]["content"][0]["text"], emitted);
        assert!(frames
            .iter()
            .any(|f| f["type"] == "response.output_text.done" && f["text"] == emitted));
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["type"] == "response.output_item.done")
                .count(),
            1
        );
        for (i, frame) in frames.iter().enumerate() {
            assert_eq!(frame["sequence_number"], i);
        }
    }

    #[test]
    fn late_progress_is_live_and_the_settled_answer_is_last() {
        let mut enc = ResponsesEncoder::new("resp_late".into(), "model".into());
        let mut assembly = TurnAssembly::default();
        let _ = enc.start();
        let answer = |text: &str| StreamEvent::ItemUpsert {
            item_id: "answer:live".into(),
            item_kind: StreamItemKind::Answer,
            text: text.into(),
            committed: false,
            streamable: true,
        };
        assembly.apply_event(answer("Provisional"));
        assert!(enc
            .flush_ready(&mut assembly)
            .unwrap()
            .iter()
            .any(|f| f["delta"] == "Provisional"));
        assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "late".into(),
            item_kind: StreamItemKind::Commentary,
            text: "More work".into(),
            committed: true,
            streamable: false,
        });
        let frames = enc.flush_ready(&mut assembly).unwrap();
        assert!(frames.iter().any(|f| f["delta"] == "More work"));
        assert!(frames.iter().any(
            |f| f["type"] == "response.output_item.done" && f["item"]["phase"] == "commentary"
        ));
        assembly.apply_event(answer("Provisional extended"));
        assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
        let settled = json!({"state":"settled","items":[
            {"id":"late","kind":"commentary","text":"More work"},
            {"id":"final","kind":"answer","text":"Authoritative final"}
        ]});
        assembly.reconcile_settled(&settled).unwrap();
        let (_, response) = enc.finish(&mut assembly, &settled).unwrap();
        let items = response["output"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[1]["content"][0]["text"], "More work");
        assert_eq!(items[2]["content"][0]["text"], "Authoritative final");
    }

    #[test]
    fn exact_output_does_not_stream_provisional_text() {
        let mut enc = ResponsesEncoder::new("resp_exact".into(), "model".into());
        let mut assembly = TurnAssembly::new(true);
        assembly.apply_event(StreamEvent::ItemUpsert {
            item_id: "answer:live".into(),
            item_kind: StreamItemKind::Answer,
            text: "draft".into(),
            committed: false,
            streamable: true,
        });
        assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
        let raw = "{\"value\":\"<bold>literal</bold>\"}";
        let settled =
            json!({"state":"settled","items":[{"id":"final","kind":"answer","text":raw}]});
        assembly.reconcile_settled(&settled).unwrap();
        let (_, response) = enc.finish(&mut assembly, &settled).unwrap();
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
        ] {
            let mut assembly = TurnAssembly::default();
            let err = assembly.reconcile_settled(&settled).unwrap_err();
            assert_eq!(err.code, "chatgpt_output_unavailable");
        }
    }

    #[test]
    fn per_row_store_isolates_corrupt_rows_persists_pending_and_blocks_duplicate_writer() {
        use crate::session::{
            sha256_hex, PendingSend, ThreadBinding, ThreadEntry, THREAD_SCHEMA_VERSION,
        };
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("cgp-sess-v4-{}", random_hex(6).unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let store = ResponseThreadMap::open(&dir).unwrap();
        // Second writer on the same root must fail via flock.
        assert!(ResponseThreadMap::open(&dir).is_err());

        // Write healthy session B and pending session P.
        let entry_b = ThreadEntry {
            chat_id: "chat-b".into(),
            account_id: Some("acct-1".into()),
            project_id: Some("proj-1".into()),
            input_len: 2,
            prefix_sha256: [1u8; 32],
            native: Some(ThreadBinding {
                response_id: "resp_b".into(),
                remote_head: Some("msg_b".into()),
                request_input_len: 1,
                request_input_sha256: [1u8; 32],
                output_unavailable: false,
            }),
            ..ThreadEntry::default()
        };
        store.record([("session:s_b".into(), entry_b)]).unwrap();
        store
            .mark_sending(
                "session:s_pending",
                PendingSend {
                    lane_id: "resp_p1".into(),
                    user_message_id: Some("u1".into()),
                    parent: Some("p0".into()),
                    chat_id: Some("chat-p".into()),
                    input_len: 1,
                    input_sha256: [2u8; 32],
                    handoff_window: None,
                },
            )
            .unwrap();
        drop(store);

        // Corrupt session C row file on disk.
        let bindings = dir.join("bindings");
        let corrupt_path = bindings.join(format!("{}.json", sha256_hex(b"session:s_corrupt")));
        std::fs::write(&corrupt_path, b"{not-valid-json").unwrap();
        std::fs::set_permissions(&corrupt_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Write a valid v4 row directly to verify exact schema round-trip.
        let direct_path = bindings.join(format!("{}.json", sha256_hex(b"session:s_direct")));
        let direct = json!({
            "schema_version": THREAD_SCHEMA_VERSION,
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

        let reopened = ResponseThreadMap::open(&dir).unwrap();
        assert_eq!(reopened.corrupt_row_count(), 1);
        assert!(reopened.check_key_health("session:s_corrupt").is_err());
        assert!(reopened.check_key_health("session:s_b").is_ok());

        let b = reopened.get("session:s_b").unwrap();
        assert_eq!(b.chat_id, "chat-b");
        assert_eq!(b.native.unwrap().remote_head.as_deref(), Some("msg_b"));

        let d = reopened.get("session:s_direct").unwrap();
        assert_eq!(d.chat_id, "chat-d");

        let p = reopened.get("session:s_pending").unwrap();
        assert_eq!(p.sending.unwrap().lane_id, "resp_p1");

        // Directory fsync failure must propagate without mutating in-memory map.
        let err = reopened.update_key(
            "session:s_b",
            |_| {
                Ok(Some(ThreadEntry {
                    chat_id: "chat-b-new".into(),
                    ..ThreadEntry::default()
                }))
            },
            |_| Err(std::io::Error::other("injected fsync failure")),
        );
        assert!(err.is_err());
        assert_eq!(reopened.get("session:s_b").unwrap().chat_id, "chat-b");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_model_config_avoids_hardcoded_versions_and_bridge_includes_orch() {
        let cfg = ModelConfig::default();
        assert_eq!(cfg.available, vec!["auto"]);
        let guide = crate::turn::format_mcp_bridge_directive(
            Some("/data/data/com.termux/files/home/prj/codex"),
            &[],
            &McpConfig::default(),
        )
        .unwrap();
        assert!(guide.contains("TermuxShell"));
        assert!(guide.contains("TermuxChatGPT"));
        assert!(guide.contains("TermuxCodex"));
        assert!(guide.contains("TermuxOrch"));
    }
}
