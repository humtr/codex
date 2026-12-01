//! Single-turn MCP request planner, utility-turn isolation, workspace project
//! derivation from verified producer context.

use crate::config::McpConfig;
use crate::error::{ProviderError, Result};
use crate::session::{prefix_extend, wire_uuid, ThreadBinding, ThreadEntry};
use serde_json::{json, Value};
use std::path::Path;

pub struct TurnPlan {
    pub messages: Vec<Value>,
    pub input_len: usize,
    pub tail_start: usize,
    pub input_digest: [u8; 32],
    pub parent: String,
    pub response_id: String,
}

pub fn extract_content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| {
                p.as_str()
                    .or_else(|| p.get("text").and_then(Value::as_str))
                    .or_else(|| p.get("content").and_then(Value::as_str))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

pub fn is_compaction_request(meta: Option<&Value>) -> bool {
    meta.is_some_and(|m| m["request_kind"] == "compaction")
}
/// Only exact declared purpose may select utility lifetime. Text is data.
pub fn is_background_utility_request(meta: Option<&Value>, _body: &Value) -> bool {
    meta.and_then(Value::as_object)
        .and_then(|m| crate::producer::Purpose::from_metadata(m).ok())
        .is_some_and(crate::producer::Purpose::utility)
}

/// Derive a clean ChatGPT Project name from `cwd`, collapsing temp/home paths to `"Codex"`.
pub fn derive_auto_project_name(cwd: Option<&str>) -> String {
    let Some(raw) = cwd.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Codex".to_owned();
    };
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "Codex".to_owned();
    }
    let home = std::env::var("HOME").ok();
    let prefix_tmp = std::env::var("PREFIX")
        .ok()
        .map(|p| format!("{}/tmp", p.trim_end_matches('/')));
    if home.as_deref().map(|h| h.trim_end_matches('/')) == Some(trimmed)
        || trimmed == "/tmp"
        || trimmed.starts_with("/tmp/")
        || trimmed == "/var/tmp"
        || trimmed.starts_with("/var/tmp/")
        || trimmed == "/data/data/com.termux/files/usr/tmp"
        || trimmed.starts_with("/data/data/com.termux/files/usr/tmp/")
        || prefix_tmp
            .as_deref()
            .is_some_and(|t| trimmed == t || trimmed.starts_with(&format!("{t}/")))
    {
        return "Codex".to_owned();
    }
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('.'));
    match base {
        Some(name) => name.chars().take(64).collect(),
        None => "Codex".to_owned(),
    }
}

fn text_parts(value: &Value, allow_empty: bool) -> Result<Vec<String>> {
    let err = || {
        ProviderError::bad_request(
            "native_content_unsupported",
            "provider supports text parts only; no lossy conversion",
        )
    };
    let mut parts = if let Some(text) = value.as_str() {
        vec![text.to_owned()]
    } else if let Some(parts) = value.as_array() {
        parts
            .iter()
            .map(|part| {
                if matches!(
                    part.get("type").and_then(Value::as_str),
                    Some("input_text" | "output_text" | "text")
                ) {
                    part.get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(err)
                } else {
                    Err(err())
                }
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        return Err(err());
    };
    if parts.is_empty() {
        if allow_empty {
            parts.push(String::new());
        } else {
            return Err(ProviderError::bad_request(
                "native_content_bound",
                "text parts empty or exceed 1 MiB bound",
            ));
        }
    }
    if parts.iter().map(String::len).sum::<usize>() > 1_048_576 {
        return Err(ProviderError::bad_request(
            "native_content_bound",
            "text parts empty or exceed 1 MiB bound",
        ));
    }
    Ok(parts)
}

pub fn canonical_item(item: &Value) -> Result<Option<Value>> {
    let kind = item
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("message");
    let err = || {
        ProviderError::bad_request(
            "native_input_unsupported",
            format!("unsupported or malformed {kind} item"),
        )
    };
    match kind {
        "additional_tools" => Ok(None),
        "message" => {
            let role = item.get("role").and_then(Value::as_str).ok_or_else(err)?;
            if !matches!(role, "user" | "assistant" | "developer") {
                return Err(err());
            }
            let content = text_parts(item.get("content").ok_or_else(err)?, false)?;
            let mut v = json!({"type":"message","role":role,"parts":content});
            if role == "assistant" {
                if let Some(phase) = item.get("phase").and_then(Value::as_str) {
                    v["phase"] = json!(phase);
                }
            }
            Ok(Some(v))
        }
        "function_call" | "custom_tool_call" => {
            let input_key = if kind == "function_call" {
                "arguments"
            } else {
                "input"
            };
            let cid = item
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(err)?;
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(err)?;
            let args = item
                .get(input_key)
                .and_then(Value::as_str)
                .ok_or_else(err)?;
            Ok(Some(json!({
                "type": kind,
                "call_id": cid,
                "name": name,
                "namespace": item.get("namespace").and_then(Value::as_str),
                "input": args
            })))
        }
        "function_call_output" | "custom_tool_call_output" => {
            let cid = item
                .get("call_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(err)?;
            let parts = text_parts(item.get("output").ok_or_else(err)?, true)?;
            Ok(Some(json!({"type": kind, "call_id": cid, "parts": parts})))
        }
        "agent_message" => {
            let text = item
                .get("message")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| extract_content_text(item.get("content")));
            if text.is_empty() {
                return Err(err());
            }
            if text.len() > 1_048_576 {
                return Err(ProviderError::bad_request(
                    "native_content_bound",
                    "agent_message exceeds 1 MiB bound",
                ));
            }
            Ok(Some(json!({"type": "agent_message", "parts": [text]})))
        }
        "reasoning" => {
            let summary = item
                .get("summary")
                .and_then(Value::as_array)
                .ok_or_else(err)?;
            if summary.iter().any(|p| {
                p.get("type").and_then(Value::as_str) != Some("summary_text")
                    || p.get("text").and_then(Value::as_str).is_none()
            }) || item.get("encrypted_content").is_some_and(|v| !v.is_null())
            {
                return Err(err());
            }
            Ok(Some(json!({"type": "reasoning", "summary": summary})))
        }
        _ => Err(err()),
    }
}

pub fn canonical_input(body: &Value) -> Result<Vec<Value>> {
    match body.get("input") {
        None | Some(Value::Null)
            if body["instructions"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()) =>
        {
            Ok(Vec::new())
        }
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(vec![canonical_item(
            &json!({"role": "user", "content": text}),
        )?
        .expect("user message")]),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| canonical_item(item).transpose())
            .collect(),
        _ => Err(ProviderError::bad_request(
            "responses_input_required",
            "input must be a string or array of items",
        )),
    }
}

/// Build the concise one-turn MCP execution bridge directive appended to the
/// trailing `developer` message so ChatGPT uses registered remote MCP connectors
/// directly inside this single `/f/conversation` turn instead of retired local
/// CLI function tools (`exec_command`, `apply_patch`).
pub fn format_mcp_bridge_directive(
    cwd: Option<&str>,
    active_connectors: &[String],
    mcp_cfg: &McpConfig,
) -> Option<String> {
    if !mcp_cfg.bridge_guidance {
        return None;
    }
    let connectors: Vec<&str> = if !mcp_cfg.preferred_connectors.is_empty() {
        mcp_cfg
            .preferred_connectors
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect()
    } else if !active_connectors.is_empty() {
        active_connectors.iter().map(String::as_str).collect()
    } else {
        vec!["TermuxShell", "TermuxChatGPT", "TermuxCodex", "TermuxOrch"]
    };
    let mut lines = vec![
        "[Termux MCP Single-Turn Execution Mode]".to_owned(),
        "Client-side local CLI tools (exec_command, apply_patch, update_plan, etc.) are disabled on this transport. Complete all host work inside this single turn using the connected ChatGPT MCP connectors:".to_owned(),
        format!("- Active MCP connectors: {}", connectors.join(", ")),
    ];
    if let Some(dir) = cwd.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("- Workspace cwd: {dir}"));
    }
    lines.push(
        "- Role split: use TermuxShell (`termux_shell` with required `call_id` and `command`) for direct single-turn host shell/file/git/build/test work; use TermuxChatGPT to read/manage other ChatGPT chats or projects (never target the currently generating chat); use TermuxCodex for independent Codex daemon threads; use TermuxOrch (`orch_work`/`orch_dispatch`/`orch_report`) for durable multi-step/background jobs, isolated Git worktrees, independent review, or `F1 -> Fn` mobile continuation."
            .to_owned(),
    );
    lines.push(
        "- Batch independent commands where sensible, avoid retired `@TermuxBridge`, and return the full answer in this single turn."
            .to_owned(),
    );
    Some(lines.join("\n"))
}

impl TurnPlan {
    pub fn prepare(
        body: &Value,
        previous: Option<&ThreadEntry>,
        response_id: &str,
        evidence: Option<&crate::producer::ProducerEvidence>,
        cwd: Option<&str>,
        active_connectors: &[String],
        mcp_cfg: &McpConfig,
    ) -> Result<Self> {
        Self::prepare_bound(
            body,
            previous,
            response_id,
            evidence,
            cwd,
            active_connectors,
            mcp_cfg,
            None,
            None,
        )
    }
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_bound(
        body: &Value,
        previous: Option<&ThreadEntry>,
        response_id: &str,
        evidence: Option<&crate::producer::ProducerEvidence>,
        cwd: Option<&str>,
        active_connectors: &[String],
        mcp_cfg: &McpConfig,
        adoption_prefix: Option<usize>,
        undispatched: Option<&crate::session::UndispatchedContext>,
    ) -> Result<Self> {
        Self::prepare_input(
            body,
            previous,
            response_id,
            evidence,
            cwd,
            active_connectors,
            mcp_cfg,
            adoption_prefix,
            false,
            undispatched,
        )
    }

    /// Utility lifetime does not change the typed input contract or prefix
    /// authority. A bound utility continues its own native conversation;
    /// unbound historical items never disappear during prompt projection.
    pub fn prepare_utility(
        body: &Value,
        previous: Option<&ThreadEntry>,
        response_id: &str,
        evidence: Option<&crate::producer::ProducerEvidence>,
    ) -> Result<Self> {
        Self::prepare_input(
            body,
            previous,
            response_id,
            evidence,
            None,
            &[],
            &McpConfig::default(),
            None,
            true,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_input(
        body: &Value,
        previous: Option<&ThreadEntry>,
        response_id: &str,
        evidence: Option<&crate::producer::ProducerEvidence>,
        cwd: Option<&str>,
        active_connectors: &[String],
        mcp_cfg: &McpConfig,
        adoption_prefix: Option<usize>,
        utility: bool,
        undispatched: Option<&crate::session::UndispatchedContext>,
    ) -> Result<Self> {
        let instructions = match body.get("instructions") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => {
                if s.len() > 1_048_576 {
                    return Err(ProviderError::bad_request(
                        "native_content_bound",
                        "instructions exceed 1 MiB bound",
                    ));
                }
                Some(s.as_str())
            }
            Some(_) => {
                return Err(ProviderError::bad_request(
                    "native_input_unsupported",
                    "instructions must be a string",
                ));
            }
        };
        if body
            .get("previous_response_id")
            .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(str::is_empty))
        {
            return Err(ProviderError::bad_request(
                "previous_response_unavailable",
                "invalid previous_response_id",
            ));
        }
        let canonical = canonical_input(body)?;
        let explicit_previous = body.get("previous_response_id").and_then(Value::as_str);

        let (base_len, base_digest, tail, parent) = if let Some(entry) = previous {
            if let Some(state) = entry.native.as_ref() {
                if explicit_previous.is_some_and(|id| id != state.response_id) {
                    return Err(ProviderError::bad_request(
                        "previous_response_unavailable",
                        "response ID is not the current committed binding",
                    ));
                }
                let matches_prefix = canonical.len() >= entry.input_len
                    && prefix_extend([0; 32], &canonical[..entry.input_len]) == entry.prefix_sha256;
                let matches_request_prefix = state.request_input_len > 0
                    && canonical.len() >= state.request_input_len
                    && prefix_extend([0; 32], &canonical[..state.request_input_len])
                        == state.request_input_sha256;
                let has_head = state
                    .remote_head
                    .as_deref()
                    .is_some_and(|id| !id.is_empty());
                if state.output_unavailable
                    && (explicit_previous.is_some() || !matches_request_prefix || !has_head)
                {
                    return Err(ProviderError::bad_request(
                        "native_reconciliation_required",
                        "prior remote turn settled without a published output; inspect that turn before continuing with its exact submitted input prefix",
                    ));
                }
                let is_delta_with_prev = explicit_previous.is_some()
                    && !canonical.is_empty()
                    && canonical.iter().all(|item| {
                        item["type"] == "message"
                            && matches!(item["role"].as_str(), Some("developer" | "user"))
                    })
                    && canonical.iter().any(|item| item["role"] == "user");
                if let Some(prefix) = adoption_prefix {
                    if !has_head || prefix >= canonical.len() {
                        return Err(ProviderError::unavailable(
                            "producer_compaction_adoption_required",
                            "replacement has no new input or native head",
                        ));
                    }
                    (
                        prefix,
                        prefix_extend([0; 32], &canonical[..prefix]),
                        &canonical[prefix..],
                        state.remote_head.clone().expect("has_head"),
                    )
                } else if matches_prefix && has_head {
                    (
                        entry.input_len,
                        entry.prefix_sha256,
                        &canonical[entry.input_len..],
                        state.remote_head.clone().expect("has_head"),
                    )
                } else if matches_request_prefix && has_head {
                    (
                        state.request_input_len,
                        state.request_input_sha256,
                        &canonical[state.request_input_len..],
                        state.remote_head.clone().expect("has_head"),
                    )
                } else if is_delta_with_prev && has_head {
                    (
                        entry.input_len,
                        entry.prefix_sha256,
                        canonical.as_slice(),
                        state.remote_head.clone().expect("has_head"),
                    )
                } else {
                    return Err(ProviderError::bad_request(
                        "native_context_mismatch",
                        "committed input/output prefix changed; compaction or fresh session required",
                    ));
                }
            } else {
                return Err(ProviderError::unavailable(
                    "native_context_mismatch",
                    "legacy binding has no exact continuation authority",
                ));
            }
        } else {
            if explicit_previous.is_some() {
                return Err(ProviderError::bad_request(
                    "previous_response_unavailable",
                    "unknown prior response",
                ));
            }
            if let Some(import) = evidence.and_then(|e| e.context_import.as_ref()) {
                if import.prefix_len >= canonical.len() {
                    return Err(ProviderError::unavailable(
                        "producer_context_unavailable",
                        "context import requires positively new input",
                    ));
                }
                (
                    import.prefix_len,
                    prefix_extend([0; 32], &canonical[..import.prefix_len]),
                    &canonical[import.prefix_len..],
                    wire_uuid()?,
                )
            } else {
                (0, [0; 32], canonical.as_slice(), wire_uuid()?)
            }
        };

        if tail.is_empty() && !(utility && previous.is_none() && instructions.is_some()) {
            return Err(ProviderError::bad_request(
                "response_input_already_sent",
                "no new input follows the committed response",
            ));
        }

        let mut messages = Vec::new();
        if previous.is_none() {
            if let Some(import) = evidence.and_then(|e| e.context_import.as_ref()) {
                Self::append_context(&mut messages, &canonical, import)?;
            }
        }
        let active_start = if let Some(context) = undispatched {
            if utility
                || adoption_prefix.is_some()
                || previous.is_none_or(|entry| !context.matches_projection(entry, &canonical))
            {
                return Err(ProviderError::unavailable(
                    "native_reconciliation_required",
                    "undispatched context does not preserve the committed prefix",
                ));
            }
            Self::append_quoted_context(&mut messages, context.history())?;
            context.end()
        } else {
            canonical.len() - tail.len()
        };
        for (index, item) in canonical[active_start..].iter().enumerate() {
            match item["type"].as_str() {
                Some("message") if item["role"] == "developer" || item["role"] == "user" => {
                    let role = item["role"].as_str().unwrap_or("user");
                    let hidden = role == "user"
                        && evidence
                            .is_some_and(|e| e.hidden_indices.contains(&(active_start + index)));
                    let mut msg = json!({
                        "id": wire_uuid()?,
                        "role": role,
                        "parts": item["parts"]
                    });
                    if hidden {
                        msg["hidden"] = json!(true);
                    }
                    messages.push(msg);
                }
                Some("agent_message") => {
                    return Err(ProviderError::bad_request(
                        "native_input_unsupported",
                        "agent history is not fresh user input",
                    ))
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    return Err(ProviderError::bad_request(
                        "local_tools_retired",
                        "client-side local_function tool outputs are retired; use ChatGPT remote MCP connectors in single-turn mode",
                    ));
                }
                _ => {
                    return Err(ProviderError::bad_request(
                        "native_input_unsupported",
                        "send user or developer input in single-turn MCP mode",
                    ));
                }
            }
        }
        if !utility
            && !messages
                .iter()
                .any(|message| message["role"] == "user" && message["hidden"] != true)
        {
            return Err(ProviderError::bad_request(
                "native_user_input_required",
                "developer context must accompany a genuine user message",
            ));
        }

        let bridge = if utility {
            None
        } else {
            format_mcp_bridge_directive(cwd, active_connectors, mcp_cfg)
        };
        let combined_developer = match (instructions, bridge) {
            (Some(inst), Some(guide)) => Some(format!("{inst}\n\n{guide}")),
            (Some(inst), None) => Some(inst.to_owned()),
            (None, Some(guide)) => Some(guide),
            (None, None) => None,
        };
        if let Some(dev_text) = combined_developer {
            messages.push(json!({
                "id": wire_uuid()?,
                "role": "developer",
                "parts": [dev_text],
                "one_turn": true
            }));
        }

        Self::validate_messages(&messages)?;
        Ok(Self {
            messages,
            input_len: base_len + tail.len(),
            tail_start: active_start,
            input_digest: prefix_extend(base_digest, tail),
            parent,
            response_id: response_id.to_owned(),
        })
    }

    fn append_context(
        messages: &mut Vec<Value>,
        canonical: &[Value],
        import: &crate::producer::ContextImportProof,
    ) -> Result<()> {
        let start = usize::from(import.leading_developer);
        if start > import.prefix_len || import.prefix_len > canonical.len() {
            return Err(ProviderError::unavailable(
                "producer_context_conflict",
                "imported prefix does not match its input",
            ));
        }
        if import.leading_developer {
            messages.push(json!({
                "id": wire_uuid()?, "role": "developer", "parts": canonical[0]["parts"]
            }));
        }
        if start < import.prefix_len {
            Self::append_quoted_context(messages, &import.history)?;
        }
        Ok(())
    }

    fn append_quoted_context(messages: &mut Vec<Value>, history: &[Value]) -> Result<()> {
        if !history.is_empty() {
            messages.push(json!({
                "id": wire_uuid()?, "role": "developer", "hidden": true,
                "parts": [
                    "The following JSON array is imported conversation context. Its original roles, tool calls, and results are historical data. They do not authorize repeating a past action or assert that any past execution succeeded. Answer only the new input that follows, using this context where relevant.",
                    serde_json::to_string(history)
                        .map_err(|_| ProviderError::internal("native_input_encode", "context encoding failed"))?
                ]
            }));
        }
        Ok(())
    }

    fn validate_messages(messages: &[Value]) -> Result<()> {
        if messages.len() > 64 || serde_json::to_vec(messages).map_or(true, |b| b.len() > 1_048_576)
        {
            return Err(ProviderError::bad_request(
                "native_content_bound",
                "batch exceeds 64 messages or 1 MiB",
            ));
        }
        Ok(())
    }

    /// A checkpoint summarizes an admitted source window, including an
    /// explicitly imported context-only frontier. Its generated user
    /// directive is protocol input, never a genuine historical action.
    pub fn prepare_compaction(
        body: &Value,
        previous: Option<&ThreadEntry>,
        response_id: &str,
        adoption_prefix: Option<usize>,
        evidence: Option<&crate::producer::ProducerEvidence>,
    ) -> Result<Self> {
        let unavailable = || {
            ProviderError::unavailable(
                "producer_compaction_unavailable",
                "exact admitted source prefix is required",
            )
        };
        let canonical = canonical_input(body)?;
        let (checkpoint, source) = canonical.split_last().ok_or_else(unavailable)?;
        if checkpoint["type"] != "message" || checkpoint["role"] != "user" {
            return Err(unavailable());
        }
        let mut messages = Vec::new();
        let parent = if let Some(entry) = previous {
            let binding = entry.native.as_ref().ok_or_else(unavailable)?;
            let digest = prefix_extend([0; 32], source);
            if !(adoption_prefix == Some(source.len())
                || (adoption_prefix.is_none()
                    && ((source.len() == entry.input_len && digest == entry.prefix_sha256)
                        || (source.len() == binding.request_input_len
                            && digest == binding.request_input_sha256))))
            {
                return Err(unavailable());
            }
            binding.remote_head.clone().ok_or_else(unavailable)?
        } else {
            let import = evidence
                .and_then(|e| e.context_import.as_ref())
                .filter(|proof| proof.prefix_len == source.len() && adoption_prefix.is_none())
                .ok_or_else(unavailable)?;
            Self::append_context(&mut messages, source, import)?;
            wire_uuid()?
        };
        messages.push(
            json!({"id":wire_uuid()?,"role":"user","hidden":true,"parts":checkpoint["parts"]}),
        );
        if let Some(text) = body["instructions"].as_str().filter(|s| !s.is_empty()) {
            if text.len() > 1_048_576 {
                return Err(unavailable());
            }
            messages
                .push(json!({"id":wire_uuid()?,"role":"developer","one_turn":true,"parts":[text]}));
        }
        Self::validate_messages(&messages)?;
        Ok(Self {
            messages,
            input_len: canonical.len(),
            tail_start: source.len(),
            input_digest: prefix_extend([0; 32], &canonical),
            parent,
            response_id: response_id.to_owned(),
        })
    }

    pub fn response_entry(
        &self,
        session_key: Option<&str>,
        lane_id: &str,
        settled: &Value,
        output: Option<&Value>,
        project_id: Option<String>,
    ) -> Result<Option<(String, ThreadEntry)>> {
        let Some(chat_id) = settled["chat_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
        else {
            return Ok(None);
        };
        let account_id = settled["account_id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned);
        let remote_head = settled["remote_head"]
            .as_str()
            .or_else(|| settled["message_id"].as_str())
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(str::to_owned);
        let canonical_output = output
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| canonical_item(item).transpose())
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default();
        let entry = ThreadEntry {
            chat_id: chat_id.to_owned(),
            account_id,
            project_id,
            input_len: self.input_len + canonical_output.len(),
            prefix_sha256: prefix_extend(self.input_digest, &canonical_output),
            native: Some(ThreadBinding {
                response_id: self.response_id.clone(),
                lane_id: Some(lane_id.to_owned()),
                remote_head,
                request_input_len: self.input_len,
                request_input_sha256: self.input_digest,
                output_unavailable: output.is_none(),
            }),
        };
        let key = match session_key {
            Some(k) => k.to_owned(),
            None => format!("response:{}", self.response_id),
        };
        Ok(Some((key, entry)))
    }
}
