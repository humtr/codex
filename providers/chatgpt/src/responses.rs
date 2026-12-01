//! Type 1 OpenAI-compatible `/v1/models` and `/v1/responses` HTTP handlers.
//!
//! Orchestrates `catalog`, `session`, `turn`, and `stream` so each user turn
//! dispatches one prompt-box-identical `POST /f/conversation` without
//! `local_function_names` while ChatGPT executes registered remote MCP
//! connectors server-side inside that single turn.

use crate::catalog::{build_codex_model_catalog, sync_catalog_from_status, FOLLOW_LATEST};
pub use crate::session::ResponseThreadMap;

use crate::cdp::lane_channel;
use crate::config::{random_hex, HistoryConfig, McpConfig, ModelConfig};
use crate::driver::DriverBackend;
use crate::error::{ProviderError, Result};
use crate::output_format::OutputFormat;
use crate::producer::{OriginalRequest, ProducerEvidence, ProjectScope, Purpose};
use crate::project::{self, OwnerIdentity};
use crate::session::{
    sha256_bytes, NativeInputIdentity, NativeResponseInput, OriginalHead, OriginalIntent,
    ThreadLease,
};
#[cfg(test)]
use crate::stream::SSE_IDLE;
use crate::stream::{
    estimate_tokens, format_sse_frame, send_chunk, send_frames, CancelTurnGuard, DriverCompletion,
    MpscSseStream, ResponsesEncoder, TurnAssembly, RESPONSES_WAIT_MS, SSE_KEEPALIVE_INTERVAL,
    SSE_LIMIT,
};
use crate::turn::{
    derive_auto_project_name, is_background_utility_request, is_compaction_request, TurnPlan,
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
    catalog_path: Option<&Path>,
    parallel_tool_calls: bool,
) -> Json<Value> {
    let catalog = match driver.status().await {
        Ok(st) => sync_catalog_from_status(catalog_path, &st, parallel_tool_calls),
        Err(_) => None,
    }
    .unwrap_or_else(|| build_codex_model_catalog(&[], parallel_tool_calls));
    let data: Vec<Value> = catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|model| {
            json!({
                "id": model["slug"], "object": "model", "created": 0,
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
    _model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    body: Value,
) -> Result<Response> {
    handle_responses_with_metadata(
        driver,
        _model_cfg,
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

/// HTTP producer entry point. After the selected source-access boundary,
/// historical resolution precedes current execution, conversation, project,
/// account and selection observations.
#[allow(clippy::too_many_arguments)]
pub async fn handle_original_responses(
    driver: Arc<dyn DriverBackend>,
    model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    mcp_cfg: &McpConfig,
    threads: Arc<ResponseThreadMap>,
    original: OriginalRequest,
    route: crate::config::ProducerRouteConfig,
    access: crate::producer::IngressAccess,
    metadata: Value,
    sse_idle: Duration,
    body: Value,
    retry: bool,
) -> Result<Response> {
    let output_format = OutputFormat::parse(&body)?;
    let local_source = if access == crate::producer::IngressAccess::LocalStock {
        Some(
            crate::producer::authorize_local_stock_access(&threads, &original, &route, &metadata)
                .await?,
        )
    } else {
        None
    };
    if let Some(result) = threads.inspect_original(&original, retry, local_source.as_ref())? {
        // Old successful publication is an immutable historical fact, not
        // proof that its bytes satisfy a newly enforced output contract.
        // Reject an invalid delivery without rewriting or redispatching it.
        output_format.validate_response(&result)?;
        if body.get("stream").and_then(Value::as_bool).unwrap_or(true) {
            return Ok((
                [
                    (header::CONTENT_TYPE, "text/event-stream"),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                crate::stream::replay_public_response(&result)?,
            )
                .into_response());
        }
        return Ok(Json(result).into_response());
    }
    // Producer title/review utilities impose tool/permission and approval limits.
    // The current native client proves send/cancel, not equivalent enforced
    // tool authority. Prompt omission or
    // filtering a later result cannot prevent a disallowed remote effect.
    // Existing settled originals above remain readable without new effects.
    // Phase-one detached memory shares this source label but does not carry
    // phase-two consolidation's enforced policy. Unverified legacy aliases
    // do not establish that policy either.
    let restricted_consolidation = original.purpose == Purpose::Memory
        && !original.detached_utility()
        && ["thread_source", "subagent_kind", "x-openai-subagent"]
            .iter()
            .any(|field| metadata[*field] == "memory_consolidation");
    if matches!(
        original.purpose,
        Purpose::Title | Purpose::Guardian | Purpose::Review
    ) || restricted_consolidation
    {
        return Err(ProviderError::unavailable(
            "native_execution_policy_unavailable",
            "native execution cannot enforce this utility's required tool and permission policy",
        ));
    }
    if original.purpose == Purpose::Compaction && route.persistent.is_none() {
        return Err(ProviderError::unavailable(
            "producer_compaction_unavailable",
            "exact compaction settlement/adoption not yet qualified",
        ));
    }
    if metadata.get("parent_thread_id").is_some() && route.persistent.is_none() {
        return Err(ProviderError::unavailable(
            "producer_child_context_unavailable",
            "child requests require their bound producer rollout and parent identity",
        ));
    }
    let evidence = match &route.persistent {
        Some(persistent) if !original.detached_utility() => {
            let context = threads.producer_context_frontier(&original)?;
            Some(persistent.evidence(&metadata, &body, context).await?)
        }
        _ => None,
    };
    if evidence.is_none() && !route.clean_wire_only && !original.detached_utility() {
        return Err(ProviderError::unavailable(
            "producer_context_unavailable",
            "explicit wire-only authorization or persistent producer evidence is required",
        ));
    }
    let clean = threads.producer_cohort_admitted(&original)?
        && (route.clean_wire_only
            || original.detached_utility()
            || evidence.as_ref().is_some_and(|e| e.first_turn));
    let session_hint = Some(original.thread_key.clone());
    handle_responses_inner(
        driver,
        model_cfg,
        history_cfg,
        mcp_cfg,
        threads,
        session_hint,
        Some(metadata),
        Some((original, clean, route, evidence)),
        sse_idle,
        body,
        output_format,
        retry,
    )
    .await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn handle_responses_with_metadata(
    driver: Arc<dyn DriverBackend>,
    _model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    mcp_cfg: &McpConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    turn_metadata: Option<Value>,
    sse_idle: Duration,
    body: Value,
) -> Result<Response> {
    let output_format = OutputFormat::parse(&body)?;
    handle_responses_inner(
        driver,
        _model_cfg,
        history_cfg,
        mcp_cfg,
        threads,
        session_hint,
        turn_metadata,
        None,
        sse_idle,
        body,
        output_format,
        false,
    )
    .await
}

fn configured_project(
    route: &crate::config::ProducerRouteConfig,
    history: &HistoryConfig,
    cwd: Option<&str>,
    utility: bool,
) -> Result<ProjectScope> {
    if utility {
        if let Some(id) = &history.utility_project_id {
            return Ok(ProjectScope::Existing {
                project_id: id.clone(),
            });
        }
        if let Some(name) = &history.utility_project_name {
            return Ok(ProjectScope::AuthorizedCreate { name: name.clone() });
        }
        return Ok(ProjectScope::Unscoped);
    }
    if let Some(scope) = &route.project_scope {
        return Ok(scope.clone());
    }
    if let Some(id) = &history.project_id {
        return Ok(ProjectScope::Existing {
            project_id: id.clone(),
        });
    }
    if let Some(name) = &history.project_name {
        return Ok(ProjectScope::AuthorizedCreate { name: name.clone() });
    }
    if history.auto_project {
        let cwd = cwd.ok_or_else(|| {
            ProviderError::unavailable(
                "automatic_project_scope_unavailable",
                "verified workspace or explicit project scope required",
            )
        })?;
        return Ok(ProjectScope::AuthorizedCreate {
            name: derive_auto_project_name(Some(cwd)),
        });
    }
    Ok(ProjectScope::Unscoped)
}
async fn resolve_project(
    store: &ResponseThreadMap,
    driver: &Arc<dyn DriverBackend>,
    owner: &OwnerIdentity,
    request: &OriginalRequest,
    scope: ProjectScope,
    utility: bool,
) -> Result<Option<String>> {
    if let Some(bound) = store.original_project(request)? {
        if let Some(id) = &bound {
            project::read_existing(driver, owner, id).await?;
        }
        return Ok(bound);
    }
    match scope {
        ProjectScope::Unscoped => Ok(None),
        ProjectScope::Existing { project_id } => {
            project::read_existing(driver, owner, &project_id).await?;
            Ok(Some(project_id))
        }
        ProjectScope::AuthorizedCreate { name } => {
            let create = project::CreateRequest {
                operation_id: project::automatic_operation_id(&request.key),
                name,
                instructions: None,
                memory_scope: utility.then(|| "project_v2".to_owned()),
                expected_account_id: Some(owner.account_id.clone()),
                expected_user_id: Some(owner.user_id.clone()),
            };
            if store.project_original(&create)?.is_none() {
                store.check_unresolved_project_scope(owner, &create.name)?;
                if let Some(id) = project::lookup_name(driver, owner, &create.name).await? {
                    project::read_existing(driver, owner, &id).await?;
                    return Ok(Some(id));
                }
            }
            let created = project::create_owned(store, driver, &create).await?;
            if created["state"] != "ok" || created["project_receipt_durable"] != true {
                return Err(ProviderError::unavailable(
                    "project_create_reconciliation_required",
                    "original project creation not settled",
                ));
            }
            Ok(Some(
                created["project_id"]
                    .as_str()
                    .ok_or_else(|| {
                        ProviderError::unavailable(
                            "project_create_reconciliation_required",
                            "assigned project identity unavailable",
                        )
                    })?
                    .to_owned(),
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_responses_inner(
    driver: Arc<dyn DriverBackend>,
    _model_cfg: &ModelConfig,
    history_cfg: &HistoryConfig,
    mcp_cfg: &McpConfig,
    threads: Arc<ResponseThreadMap>,
    session_hint: Option<String>,
    turn_metadata: Option<Value>,
    original: Option<(
        OriginalRequest,
        bool,
        crate::config::ProducerRouteConfig,
        Option<ProducerEvidence>,
    )>,
    sse_idle: Duration,
    body: Value,
    output_format: OutputFormat,
    retry: bool,
) -> Result<Response> {
    let planning_body = output_format.planning_body(&body)?;
    let requested_model = body.get("model").filter(|v| !v.is_null());
    let requested_effort = body
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .filter(|v| !v.is_null());
    for (name, value) in [
        ("model", requested_model),
        ("reasoning.effort", requested_effort),
    ] {
        if value.is_some_and(|v| {
            !v.as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 128)
        }) {
            return Err(crate::error::ProviderError::bad_request(
                "model_selection_invalid",
                format!("invalid {name}"),
            ));
        }
    }
    let model = requested_model.and_then(Value::as_str);
    let effort = requested_effort.and_then(Value::as_str);
    let utility = original
        .as_ref()
        .map(|(r, _, _, _)| r.purpose.utility())
        .unwrap_or_else(|| is_background_utility_request(turn_metadata.as_ref(), &body));
    let stream = body.get("stream").and_then(Value::as_bool).unwrap_or(true);
    let original_lease = original
        .as_ref()
        .map(|(r, _, _, _)| threads.lease(&r.thread_key))
        .transpose()?;
    let resume = match &original {
        Some((r, _, _, _)) => threads.original_resume_ids(r, retry)?,
        None => None,
    };
    let (resp_id, lane_id) = match &resume {
        Some(r) => (r.response_id.clone(), r.lane_id.clone()),
        None => (
            format!("resp_{}", random_hex(8)?),
            format!("lane_{}", random_hex(16)?),
        ),
    };

    // Local compaction consumes its assistant summary as future context;
    // structured output is parsed by the caller, not displayed as Markdown.
    // Neither condition changes the existing conversation routing.
    let preserve_text =
        utility || is_compaction_request(turn_metadata.as_ref()) || output_format.structured();
    let assembly = TurnAssembly::new(preserve_text);
    let mut encoder =
        ResponsesEncoder::new(resp_id.clone(), model.unwrap_or(FOLLOW_LATEST).to_owned());
    encoder.input_tokens = estimate_tokens(&json!([body["input"], body["instructions"]]));

    let mut session_key = session_hint
        .or_else(|| {
            body.get("prompt_cache_key")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty() && s.len() <= 512)
                .map(ToOwned::to_owned)
        })
        .filter(|key| key.len() <= 512)
        .map(|key| format!("session:{key}"));
    if let Some((request, _, _, _)) = &original {
        session_key = Some(request.thread_key.clone());
    }
    if session_key.is_none() {
        if let Some(prev_id) = body.get("previous_response_id").and_then(Value::as_str) {
            session_key = threads
                .current_response_key(prev_id)
                .or_else(|| Some(format!("response:{prev_id}")));
        }
    }
    let lease = if original.is_some() {
        original_lease
    } else {
        session_key
            .as_deref()
            .map(|key| threads.lease(key))
            .transpose()?
    };

    let prior = session_key.as_deref().and_then(|key| threads.get(key));
    if original
        .as_ref()
        .is_some_and(|(_, _, route, _)| route.clean_wire_only)
        && prior.is_none()
        && crate::turn::canonical_input(&body)?
            .iter()
            .any(|i| i["type"] != "message" || i["role"] == "assistant")
    {
        return Err(ProviderError::unavailable(
            "producer_context_unavailable",
            "wire-only first invocation cannot authorize historical effects",
        ));
    }
    let expected_account = prior.as_ref().and_then(|e| e.account_id.clone());
    let selection_continuation = prior.is_some();
    // The current continuation retains the actual previous owner and project.
    let bound_project = prior.as_ref().map(|e| e.project_id.clone());
    let evidence = original.as_ref().and_then(|(_, _, _, e)| e.as_ref());
    let cwd = evidence.map(|e| e.cwd.as_str());
    let active_connectors =
        if !utility && mcp_cfg.bridge_guidance && mcp_cfg.preferred_connectors.is_empty() {
            threads.active_mcp_connectors(&driver).await
        } else {
            Vec::new()
        };

    let adoption_prefix = match &original {
        Some((request, _, _, _)) => threads.compaction_adoption_prefix(request, evidence)?,
        None => None,
    };
    let canonical = crate::turn::canonical_input(&planning_body)?;
    let undispatched_context = match &original {
        Some((request, _, _, _)) => threads.undispatched_context(request, evidence, &canonical)?,
        None => None,
    };
    let mut plan = if utility {
        TurnPlan::prepare_utility(&planning_body, prior.as_ref(), &resp_id, evidence)?
    } else if original
        .as_ref()
        .is_some_and(|(r, _, _, _)| r.purpose == Purpose::Compaction)
    {
        TurnPlan::prepare_compaction(
            &planning_body,
            prior.as_ref(),
            &resp_id,
            adoption_prefix,
            evidence,
        )?
    } else if original.is_some() {
        TurnPlan::prepare_bound(
            &planning_body,
            prior.as_ref(),
            &resp_id,
            evidence,
            cwd,
            &active_connectors,
            mcp_cfg,
            adoption_prefix,
            undispatched_context.as_ref(),
        )?
    } else {
        TurnPlan::prepare(
            &planning_body,
            prior.as_ref(),
            &resp_id,
            evidence,
            cwd,
            &active_connectors,
            mcp_cfg,
        )?
    };
    if let Some(r) = &resume {
        if prior.is_none() {
            plan.parent = r.parent.clone();
        }
        restore_candidate_inputs(&mut plan.messages, &r.inputs)?;
    }
    let mut owner = None;
    let temporary;
    let effective_project_id = if let Some((request, clean, route, evidence)) = &original {
        // Request metadata cannot pick a new scope; explicit null is
        // checked against the admitted unscoped destination, not absence.
        let identity = OwnerIdentity::current(&driver).await?;
        let scope = if let Some(bound) = bound_project.clone() {
            threads.check_original_binding_owner(
                request,
                prior.as_ref().expect("bound"),
                evidence.as_ref().map(|e| (e, plan.tail_start)),
                &identity,
            )?;
            match route.project_scope.as_ref().filter(|_| !utility) {
                Some(ProjectScope::Unscoped) if bound.is_some() => {
                    return Err(ProviderError::unavailable(
                        "project_scope_transition_required",
                        "bound project cannot be silently changed",
                    ))
                }
                Some(ProjectScope::Existing { project_id })
                    if bound.as_deref() != Some(project_id) =>
                {
                    return Err(ProviderError::unavailable(
                        "project_scope_transition_required",
                        "bound project cannot be silently changed",
                    ))
                }
                _ => {}
            }
            match bound {
                Some(project_id) => ProjectScope::Existing { project_id },
                None => ProjectScope::Unscoped,
            }
        } else {
            configured_project(route, history_cfg, cwd, utility)?
        };
        if let Some(value) = turn_metadata.as_ref().and_then(|m| m.get("project_id")) {
            let matches = match &scope {
                ProjectScope::Unscoped => value.is_null(),
                ProjectScope::Existing { project_id } => value.as_str() == Some(project_id),
                _ => false,
            };
            if !matches {
                return Err(ProviderError::bad_request(
                    "project_scope_conflict",
                    "wire project intent differs from authorized scope",
                ));
            }
        }
        // An exact persistent producer owns a continuable thread. Detached
        // utility work has an original operation but no persistent binding.
        temporary = utility && scope == ProjectScope::Unscoped && evidence.is_none();
        threads.reserve_original(
            request,
            &resp_id,
            &lane_id,
            *clean,
            evidence.as_ref().map(|e| (e, plan.tail_start)),
            &identity,
            OriginalIntent {
                project_scope: scope.clone(),
                prior: prior.as_ref().map(OriginalHead::from_entry).transpose()?,
                input: (!temporary).then_some(NativeResponseInput {
                    len: plan.input_len,
                    digest: plan.input_digest,
                }),
                parent: plan.parent.clone(),
                candidate_digest: candidate_digest(&plan.messages),
                candidate_inputs: NativeInputIdentity::candidate_inputs(&plan.messages)?,
                evidence_digest: evidence.as_ref().map(ProducerEvidence::fingerprint),
                physical_rollout: evidence.as_ref().and_then(|e| e.physical.clone()),
                cwd: cwd.map(str::to_owned),
                model: model.map(str::to_owned),
                effort: effort.map(str::to_owned),
                temporary,
            },
            retry,
            undispatched_context
                .as_ref()
                .map(|proof| (proof, canonical.as_slice())),
        )?;
        // A verified bound conversation already owns its project, including
        // explicit unscoped. Native preparation rechecks that exact chat and
        // project at dispatch; project-name metadata is not continuation authority.
        let project = match bound_project {
            Some(project) => project,
            None => resolve_project(&threads, &driver, &identity, request, scope, utility).await?,
        };
        threads.bind_original_project(request, project.clone())?;
        owner = Some(identity);
        project
    } else {
        let project = bound_project.unwrap_or_else(|| {
            if utility {
                history_cfg.utility_project_id.clone()
            } else {
                history_cfg.project_id.clone()
            }
        });
        temporary = utility && project.is_none();
        project
    };
    let send_payload = json!({
        "lane_id": lane_id,
        "chat_id": prior.as_ref().map(|entry| &entry.chat_id),
        "expected_account_id": owner.as_ref().map(|o|o.account_id.clone()).or(expected_account),
        "expected_user_id":owner.as_ref().map(|o|&o.user_id),
        "strict_project":owner.is_some(),
            "frozen_original_parent": original.is_some(),
        "project_id": effective_project_id,
        "temporary": temporary,
        "prompt": "",
        "model": model,
        "reasoning_effort": effort,
        "is_continuation": prior.is_some(),
        "selection_continuation": selection_continuation,
        "response_key":(!temporary).then(||session_key.clone().unwrap_or_else(||format!("response:{resp_id}"))),
        "response_input":(!temporary).then(||json!({"len":plan.input_len,"digest":plan.input_digest})),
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
        if temporary { None } else { session_key },
        (!temporary).then_some(plan),
        effective_project_id,
        send_payload,
        lane_id,
        original.map(|(request, _, _, _)| request),
        assembly,
        encoder,
        output_format,
        stream,
        sse_idle,
    )
    .await
}

fn restore_candidate_inputs(messages: &mut [Value], inputs: &[NativeInputIdentity]) -> Result<()> {
    if messages.len() != inputs.len()
        || messages
            .iter()
            .zip(inputs)
            .any(|(m, i)| m["role"].as_str() != Some(&i.role))
    {
        return Err(ProviderError::unavailable(
            "native_reconciliation_required",
            "frozen candidate identities differ",
        ));
    }
    for (message, input) in messages.iter_mut().zip(inputs) {
        message["id"] = json!(input.id);
    }
    Ok(())
}

fn candidate_digest(messages: &[Value]) -> [u8; 32] {
    let mut semantic = messages.to_vec();
    for message in &mut semantic {
        if let Some(object) = message.as_object_mut() {
            object.remove("id");
        }
    }
    sha256_bytes(&serde_json::to_vec(&semantic).expect("JSON candidate"))
}

// One terminal path for both HTTP delivery modes. This holds existing
// request context only; durable effects and response bindings stay in the
// response-state owner. Publication cannot precede that owner's commit.
struct ResponseCompletion {
    threads: Arc<ResponseThreadMap>,
    original: Option<OriginalRequest>,
    plan: Option<TurnPlan>,
    session: Option<String>,
    lane: String,
    project: Option<String>,
    output_format: OutputFormat,
}

impl ResponseCompletion {
    fn finish(
        &self,
        cancel: &mut CancelTurnGuard,
        assembly: &mut TurnAssembly,
        encoder: &mut ResponsesEncoder,
        settled: &Value,
        projection_error: Option<ProviderError>,
    ) -> Result<(Vec<Value>, Value)> {
        match DriverCompletion::from_result(settled) {
            DriverCompletion::Settled => cancel.disarm(),
            DriverCompletion::Finished(error) => {
                cancel.disarm();
                return Err(error);
            }
            DriverCompletion::Unresolved(error) => return Err(error),
        }
        let finished = assembly
            .reconcile_output(settled)
            .and_then(|()| match projection_error {
                Some(error) => Err(error),
                None => encoder.finish(assembly, settled, &self.output_format),
            });
        let response = finished.as_ref().ok().map(|(_, response)| response);
        let entry = self
            .plan
            .as_ref()
            .map(|plan| {
                plan.response_entry(
                    self.session.as_deref(),
                    &self.lane,
                    settled,
                    response.map(|r| &r["output"]),
                    self.project.clone(),
                )
            })
            .transpose()?
            .flatten();
        if let Some(request) = &self.original {
            self.threads.settle_original(request, response, entry)?;
        } else if let Some(entry) = entry {
            self.threads.record([entry])?;
        }
        finished
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_responses_turn(
    driver: Arc<dyn DriverBackend>,
    threads: Arc<ResponseThreadMap>,
    lease: Option<ThreadLease>,
    session_key: Option<String>,
    plan: Option<TurnPlan>,
    effective_project_id: Option<String>,
    send_payload: Value,
    lane_id: String,
    original: Option<OriginalRequest>,
    mut assembly: TurnAssembly,
    mut encoder: ResponsesEncoder,
    output_format: OutputFormat,
    stream: bool,
    sse_idle: Duration,
) -> Result<Response> {
    let activation = threads.activation_permit()?;
    let completion = ResponseCompletion {
        threads,
        original,
        plan,
        session: session_key,
        lane: lane_id.clone(),
        project: effective_project_id,
        output_format,
    };
    if !stream {
        let _activation = activation;
        let _lease = lease;
        let mut cancel_guard = CancelTurnGuard::new(Arc::clone(&driver), lane_id.clone());
        let driver_res = driver.send_message(send_payload).await?;
        let (_, final_resp) = completion.finish(
            &mut cancel_guard,
            &mut assembly,
            &mut encoder,
            &driver_res,
            None,
        )?;
        return Ok((StatusCode::OK, Json(final_resp)).into_response());
    }

    let (tx, rx) = mpsc::channel::<String>(32);
    for frame in encoder.start() {
        let _ = tx.try_send(format_sse_frame(&frame));
    }
    tokio::spawn(async move {
        let _activation = activation;
        let _lease = lease;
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
                            // Machine output is published only after the exact
                            // completed final answer passes its request-local
                            // contract. Starts and keepalives still flow.
                            if projection_error.is_none() && !completion.output_format.structured() {
                                match encoder.flush_ready(&mut assembly) {
                                    Ok(frames) => {
                                        if !frames.is_empty() && !send_frames(&tx, frames).await {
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
                    if !send_chunk(&tx, ": keepalive\n\n".to_owned()).await {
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
            completion
                .finish(
                    &mut cancel,
                    &mut assembly,
                    &mut encoder,
                    &settled,
                    projection_error,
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
    use crate::catalog::CatalogModel;
    use crate::cdp::{StreamEvent, StreamItemKind};
    use crate::stream::ContentState;
    use crate::turn::{format_mcp_bridge_directive, TurnPlan};

    #[test]
    fn model_catalog_sets_1m_context_and_800k_auto_compact() {
        let models = vec![CatalogModel {
            slug: "future-reasoner".into(),
            title: "Future Reasoner".into(),
            description: Some("Flagship".into()),
            max_tokens: Some(52_815),
            efforts: vec!["standard".into(), "max".into(), "ultra".into()],
            allows_no_effort: false,
            default_effort: Some("standard".into()),
        }];
        let catalog = build_codex_model_catalog(&models, false);
        let list = catalog["models"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["slug"], FOLLOW_LATEST);
        assert!(list[0]["default_reasoning_level"].is_null());
        assert_eq!(list[0]["supported_reasoning_levels"], json!([]));
        let entry = &list[1];
        assert_eq!(entry["slug"], "future-reasoner");
        assert_eq!(entry["visibility"], "list");
        assert_eq!(entry["context_window"], 1_000_000);
        assert_eq!(entry["effective_context_window_percent"], 95);
        assert_eq!(entry["auto_compact_token_limit"], 800_000);
        assert_eq!(entry["supports_parallel_tool_calls"], false);
        assert_eq!(entry["supports_reasoning_summary_parameter"], true);
        assert_eq!(entry["default_reasoning_level"], "medium");
        let efforts: Vec<_> = entry["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["effort"].as_str().unwrap())
            .collect();
        assert_eq!(efforts, ["medium", "max", "chatgpt-native:ultra"]);
    }

    #[test]
    fn catalog_does_not_invent_family_or_effort_capabilities() {
        let models = vec![CatalogModel {
            slug: "nonstandard-fast".into(),
            title: "Fast".into(),
            description: None,
            max_tokens: None,
            efforts: vec![],
            allows_no_effort: true,
            default_effort: None,
        }];
        let catalog = build_codex_model_catalog(&models, false);
        let rows = catalog["models"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["slug"], "nonstandard-fast");
        assert_eq!(rows[1]["supported_reasoning_levels"], json!([]));
        assert!(rows[1]["default_reasoning_level"].is_null());
        assert_eq!(
            build_codex_model_catalog(&[], false)["models"]
                .as_array()
                .unwrap()
                .len(),
            1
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
        assert!(!is_background_utility_request(None, &title));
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
        assert!(!is_background_utility_request(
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
    fn turn_plan_injects_mcp_bridge_without_guessing_literal_preambles() {
        let body = json!({
            "instructions": "You are Codex.",
            "input": [
                {"role": "user", "content": "<environment_context><cwd>/home/u/prj/codex</cwd></environment_context>"},
                {"role": "user", "content": "Run git status"}
            ]
        });
        let cwd: Option<String> = None;
        assert_eq!(cwd.as_deref(), None);
        let active = vec!["TermuxShell".to_owned(), "TermuxChatGPT".to_owned()];
        let plan = TurnPlan::prepare(
            &body,
            None,
            "resp_1",
            None,
            cwd.as_deref(),
            &active,
            &McpConfig::default(),
        )
        .unwrap();
        assert_eq!(plan.messages.len(), 3);
        assert_ne!(plan.messages[0]["hidden"], true);
        assert!(plan.messages[1].get("hidden").is_none());
        let dev = plan.messages[2]["parts"][0].as_str().unwrap();
        assert!(dev.contains("You are Codex."));
        assert!(dev.contains("[Termux MCP Single-Turn Execution Mode]"));
        assert!(dev.contains("TermuxShell, TermuxChatGPT"));
        assert!(!dev.contains("/home/u/prj/codex"));
        assert_eq!(plan.messages[2]["one_turn"], true);
    }

    #[test]
    fn turn_plan_rejects_input_image_and_retired_tool_outputs() {
        let img = json!({"input": [{"role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,AA=="}]}]});
        let err = TurnPlan::prepare(
            &img,
            None,
            "resp_img",
            None,
            None,
            &[],
            &McpConfig::default(),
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
            None,
            None,
            &[],
            &McpConfig::default(),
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
                &OutputFormat::Text,
            )
            .unwrap();
        assert_eq!(final_resp["usage"]["total_tokens"], 125);
        assert_eq!(final_resp["parallel_tool_calls"], false);
        assert_eq!(final_resp["output"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn progress_streams_while_final_answer_waits_for_settlement() {
        let mut assembly = TurnAssembly::default();
        let mut enc = ResponsesEncoder::new("resp_interleaved".into(), "fixture".into());
        let mut frames = enc.start();
        let heading = "검토 결과";
        let answer = "검토 결과\n첫 번째 구현을 실제로 확인했습니다.";
        assembly.upsert_text(
            "intro".into(),
            StreamItemKind::Commentary,
            heading.into(),
            ContentState::Committed,
        );
        frames.extend(enc.flush_ready(&mut assembly).unwrap());
        assembly.upsert_text(
            "answer".into(),
            StreamItemKind::Answer,
            heading.into(),
            ContentState::Streaming,
        );
        let prefix = enc.flush_ready(&mut assembly).unwrap();
        assert!(
            prefix.is_empty(),
            "A revisable answer has no published prefix"
        );
        frames.extend(prefix);
        assembly.upsert_text(
            "answer".into(),
            StreamItemKind::Answer,
            answer.into(),
            ContentState::Committed,
        );
        let immutable = enc.flush_ready(&mut assembly).unwrap();
        assert!(
            immutable.is_empty(),
            "No Answer frames before turn settlement"
        );
        frames.extend(immutable);
        // A later callback must be delivered without taking ownership of the
        // buffered answer or becoming Core's final stored message.
        assembly.upsert_text(
            "late-progress".into(),
            StreamItemKind::Commentary,
            "후속 검증 중".into(),
            ContentState::Committed,
        );
        let progress = enc.flush_ready(&mut assembly).unwrap();
        assert!(progress
            .iter()
            .any(|frame| frame["type"] == "response.output_item.done"
                && frame["item"]["phase"] == "commentary"));
        frames.extend(progress);
        assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
        let (final_frames, response) = enc
            .finish(&mut assembly, &json!({}), &OutputFormat::Text)
            .unwrap();
        frames.extend(final_frames);
        let completed: Vec<_> = frames
            .iter()
            .filter(|frame| frame["type"] == "response.output_item.done")
            .collect();
        assert_eq!(completed.len(), 3);
        assert_eq!(completed.last().unwrap()["item"]["phase"], "final_answer");
        assert_eq!(
            completed.last().unwrap()["item"]["content"][0]["text"],
            answer
        );
        for frame in completed {
            let index = frame["output_index"].as_u64().unwrap() as usize;
            assert_eq!(frame["item"], response["output"][index]);
        }
        let replay = crate::stream::replay_public_response(&response).unwrap();
        let replay_frames: Vec<Value> = replay
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let replay_last = replay_frames
            .iter()
            .rev()
            .find(|frame| frame["type"] == "response.output_item.done")
            .unwrap();
        assert_eq!(replay_last["item"]["phase"], "final_answer");
        assert_eq!(replay_last["item"]["content"][0]["text"], answer);
        assert_eq!(replay_frames.last().unwrap()["response"], response);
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
        assembly.reconcile_settled(&settled).unwrap();
        let (tail, response) = enc
            .finish(&mut assembly, &settled, &OutputFormat::Text)
            .unwrap();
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
                .finish(&mut nonstream, &settled, &OutputFormat::Text)
                .unwrap();
        assert_eq!(response, nonstream_response);
    }

    #[test]
    fn legacy_settlement_publishes_the_complete_answer_once() {
        let mut enc = ResponsesEncoder::new("resp_legacy".into(), "gpt-6-2".into());
        let mut assembly = TurnAssembly::default();
        assembly.upsert_text(
            "a".into(),
            StreamItemKind::Answer,
            "Start".into(),
            ContentState::Streaming,
        );
        assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
        let settled = json!({"state": "settled", "assistant_text": "Start and finish."});
        assembly.reconcile_settled(&settled).unwrap();
        let (frames, response) = enc
            .finish(&mut assembly, &settled, &OutputFormat::Text)
            .unwrap();
        let deltas: Vec<_> = frames
            .iter()
            .filter(|frame| frame["type"] == "response.output_text.delta")
            .collect();
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0]["delta"], "Start and finish.");
        assert_eq!(
            response["output"][0]["content"][0]["text"],
            "Start and finish."
        );
    }

    #[test]
    fn settled_answer_revisions_replace_only_unpublished_drafts() {
        for (raw, settled_text, expected) in [
            ("Start <badge", "Start <bold>Done</bold>", "Start **Done**"),
            ("Original", "Revised", "Revised"),
            ("Original", "", ""),
        ] {
            let mut enc = ResponsesEncoder::new("resp_revised".into(), "gpt-6-2".into());
            let mut assembly = TurnAssembly::default();
            assembly.upsert_text(
                "a".into(),
                StreamItemKind::Answer,
                raw.into(),
                ContentState::Streaming,
            );
            assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
            assembly.upsert_text(
                "a".into(),
                StreamItemKind::Answer,
                settled_text.into(),
                ContentState::Mutable,
            );
            assert!(enc.flush_ready(&mut assembly).unwrap().is_empty());
            let items = if settled_text.is_empty() {
                json!([])
            } else {
                json!([{"id":"a","kind":"answer","text":settled_text}])
            };
            let settled = json!({"state":"settled","items":items});
            assembly.reconcile_settled(&settled).unwrap();
            let (frames, response) = enc
                .finish(&mut assembly, &settled, &OutputFormat::Text)
                .unwrap();
            assert_eq!(response["output"].as_array().unwrap().len(), 1);
            assert_eq!(response["output"][0]["phase"], "final_answer");
            assert_eq!(response["output"][0]["content"][0]["text"], expected);
            let text: String = frames
                .iter()
                .filter(|frame| frame["type"] == "response.output_text.delta")
                .map(|frame| frame["delta"].as_str().unwrap())
                .collect();
            assert_eq!(text, expected);
            assert_eq!(frames.last().unwrap()["response"], response);
        }
    }

    #[test]
    fn thread_store_accepts_legacy_v3_file_with_pending_calls() {
        let dir = std::env::temp_dir().join(format!("cgp-sess-{}", random_hex(6).unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.join("response_threads.json");
        let zero_hash = vec![0u8; 32];
        let one_hash = vec![1u8; 32];
        let legacy = json!({
            "schema_version": 3,
            "entries": [[
                "session:s1",
                {
                    "chat_id": "chat-1",
                    "account_id": "acct-1",
                    "project_id": "proj-1",
                    "input_len": 2,
                    "prefix_sha256": zero_hash,
                    "native": {
                        "response_id": "resp_old",
                        "remote_head": "msg_1",
                        "pending_calls": [{"call_id": "c1", "message_id": "m1", "recipient": "local.exec", "is_custom": false, "name": "exec"}],
                        "instructions_sha256": one_hash,
                        "request_input_len": 1,
                        "request_input_sha256": zero_hash
                    }
                }
            ]]
        });
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let store = ResponseThreadMap::open(&dir).unwrap();
        let entry = store.get("session:s1").unwrap();
        assert_eq!(entry.chat_id, "chat-1");
        assert_eq!(entry.native.unwrap().remote_head.as_deref(), Some("msg_1"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_model_config_avoids_hardcoded_versions_and_bridge_includes_orch() {
        let cfg = ModelConfig::default();
        assert!(
            cfg.available.is_empty(),
            "configuration is not model capability evidence"
        );
        assert_eq!(cfg.default, crate::catalog::FOLLOW_LATEST);
        assert!(
            cfg.reasoning_effort.is_empty(),
            "omission is not a deliberate effort"
        );
        let projection = crate::catalog::build_codex_model_catalog(&[], false);
        assert_eq!(projection["models"].as_array().unwrap().len(), 1);
        assert_eq!(
            projection["models"][0]["slug"],
            crate::catalog::FOLLOW_LATEST
        );
        assert_eq!(
            projection["models"][0]["supported_reasoning_levels"],
            json!([])
        );
        assert!(projection["models"][0]["default_reasoning_level"].is_null());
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
