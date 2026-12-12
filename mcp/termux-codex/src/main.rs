//! `@TermuxCodex` — stateless thin MCP bridge over the official `codex app-server daemon`.
//!
//! Built on `crates/codex-daemon-client` (direct RFC 6455 WebSocket-over-UDS with
//! Termux FD 35 resolution) and `crates/mcp-kit` (uniform MCP annotations,
//! bounded `call_id` transport deduplication receipts, and disjoint `codex_catalog` /
//! `codex_call` extension slots). Zero shadow task DB; independently retirable once
//! official `codex remote-control` matures.

use codex_daemon_client::{extract_item_text, DaemonClient, DaemonError, ThreadSourceKind};
use mcp_kit::{
    serve_concurrent_stdio, serve_unix_http, sha256_hex, validate_call_id, ExtensionRegistry,
    ExtensionSpec, McpHandler, ReceiptClaim, ReceiptStore, ToolDef,
};
use serde_json::{json, Map, Value};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

mod native;
mod observe;

const RECEIPT_SCHEMA: &str = "termux-codex-mcp-receipt";
const STATIC_TOOL_NAMES: &[&str] = &[
    "codex_status",
    "codex_threads",
    "codex_turn",
    "codex_catalog",
    "codex_call",
];
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_ASSISTANT_TEXT_CHARS: usize = 32 * 1024;
const DEFAULT_WAIT_MS: u64 = 15_000;
const MAX_WAIT_MS: u64 = 120_000;
const DAEMON_RPC_TIMEOUT: Duration = Duration::from_secs(10);

fn static_tools() -> Vec<ToolDef> {
    vec![
        ToolDef::new(
            "codex_status",
            "Read-only status of the official codex app-server daemon: running state, loaded threads, model providers, and redacted config summary.",
            json!({
                "type": "object",
                "properties": {
                    "profile": { "type": "string", "description": "Optional account profile name (default: current CODEX_HOME or 'default')" }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "codex_threads",
            "Read-only Codex thread inspection: list threads (paginated), read a thread summary/turns, or list paginated thread items.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "read", "items"] },
                    "profile": { "type": "string" },
                    "thread_id": { "type": "string", "description": "Required for action=read or action=items" },
                    "turn_id": { "type": "string", "description": "Optional turn filter for action=items" },
                    "include_turns": { "type": "boolean", "description": "Include turn details on action=read (default false)" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string" },
                    "source_kinds": { "type": "array", "maxItems": ThreadSourceKind::ALL.len(), "items": { "type": "string", "enum": ThreadSourceKind::ALL }, "description": "List only. Repeat the filter on every page. Omission uses the daemon's interactive default." },
                    "all_model_providers": { "type": "boolean", "description": "List only. Include threads from every model provider. Repeat on every page." }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "codex_turn",
            "Drive a Codex turn via official app-server daemon JSON-RPC: start (1-shot new thread + first turn when thread_id is omitted, or resume existing thread), steer an active turn, or interrupt an active turn. wait observes an exact original thread_id and turn_id until completion, approval/user input, or wait_ms; zero requests one snapshot. Set status_only=true to omit all message reads. No call_id or intent. Use intent=fresh only for newly authorized effects. For uncertain delivery use intent=recovery with the exact original call_id and effect arguments; absence is UNKNOWN, never execution.",
            json!({
                "type": "object",
                "properties": {
                     "action": { "type": "string", "enum": ["start", "steer", "interrupt", "wait"] },
                    "call_id": { "type": "string", "minLength": 1, "maxLength": 160 },
                    "intent": { "type":"string", "enum":["fresh","recovery"] },
                    "profile": { "type": "string" },
                    "thread_id": { "type": "string", "description": "Existing thread UUID; omit on action=start to create a new thread and run its first turn in 1 shot" },
                    "prompt": { "type": "string", "minLength": 1, "maxLength": 65536, "description": "Required for start and steer" },
                    "cwd": { "type": "string", "description": "Optional absolute working directory for new thread or turn" },
                    "model": { "type": "string" },
                    "model_provider": { "type": "string" },
                    "reasoning_effort": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "approval_policy": { "type": "string", "enum": ["untrusted", "on-failure", "on-request", "never"] },
                    "expected_turn_id": { "type": "string", "description": "Optional active turn ID for steer (auto-resolved if omitted)" },
                    "turn_id": { "type": "string", "description": "Optional active turn ID for interrupt (auto-resolved if omitted)" },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": 120000, "description": "Bounded wait for turn settlement on start/steer (default 15000ms)" },
                    "status_only": { "type": "boolean", "description": "Wait only. Observe exact turn status and thread flags without requesting or returning message content." }
                },
                "required": ["action"],
                "allOf": [{
                    "if":{"properties":{"action":{"const":"wait"}}},
                    "then":{"required":["thread_id","turn_id"],"not":{"anyOf":[{"required":["call_id"]},{"required":["intent"]}]}},
                    "else":{"required":["call_id","intent"],"not":{"required":["status_only"]}}
                }],
                "additionalProperties": false
            }),
            false,
        ),
        ToolDef::new(
            "codex_catalog",
            "List all allowlisted extension actions callable via codex_call with their exact JSON input schemas (strictly disjoint from static tools).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "codex_call",
            r#"Read an approved Termux file when codex_catalog lists fs/readFile: use action="fs/readFile" with arguments={"path":"<approved reference>"}. No Shell, model turn, or read receipt; omit call_id and intent. Optional format="text" returns UTF-8 (default Base64). For other actions see codex_catalog. Effects require call_id and intent=fresh or recovery; recovery never dispatches. Validation errors include the expected schema."#,
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "profile": { "type": "string" },
                    "arguments": { "type": "object" },
                    "format": { "type":"string","enum":["base64","text"],"description":"Optional MCP presentation for fs/readFile only; not part of the official arguments." },
                    "call_id": { "type":"string","minLength":1,"maxLength":160 },
                    "intent": { "type":"string","enum":["fresh","recovery"] }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            false,
        ),
    ]
}

fn extension_mutates(action: &str) -> bool {
    matches!(
        action,
        "thread_fork"
            | "thread_archive"
            | "thread_unarchive"
            | "thread_rename"
            | "thread_compact"
            | "review_start"
            | "goal_clear"
    )
}

fn build_extension_registry() -> ExtensionRegistry {
    let mut reg = ExtensionRegistry::new(STATIC_TOOL_NAMES.iter().copied());
    let specs = [
        ExtensionSpec::new(
            "thread_fork",
            "Fork an existing Codex thread into a new thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 },
                    "last_turn_id": { "type": "string" },
                    "cwd": { "type": "string" },
                    "model": { "type": "string" }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "thread_archive",
            "Archive a Codex thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "thread_unarchive",
            "Unarchive a previously archived Codex thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "thread_rename",
            "Set a human-readable name on a Codex thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 },
                    "name": { "type": "string", "minLength": 1, "maxLength": 200 }
                },
                "required": ["thread_id", "name"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "thread_compact",
            "Trigger history compaction on a Codex thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "review_start",
            "Start a Codex code review on a thread (target: uncommittedChanges | baseBranch | commit | custom).",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 },
                    "target": { "type": "object" },
                    "delivery": { "type": "string", "enum": ["inline"] }
                },
                "required": ["thread_id", "target"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "account_usage",
            "Read account rate limits and usage status from the daemon (secrets redacted).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "goal_get",
            "Read the active goal attached to a thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "goal_clear",
            "Clear the active goal attached to a thread.",
            json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "minLength": 1 }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "models_list",
            "List available models reported by the Codex daemon.",
            json!({
                "type": "object",
                "properties": {
                    "model_provider": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string" }
                },
                "additionalProperties": false
            }),
            true,
        ),
    ];
    for mut spec in specs {
        if extension_mutates(&spec.action) {
            spec.idempotent = false;
            spec.description.push_str(" Outer codex_call requires call_id and intent=fresh or recovery; never retry fresh after uncertainty.");
        }
        reg.register(spec)
            .expect("static and extension names must be disjoint");
    }
    reg
}

const MAX_READ_RESPONSE_BYTES: usize = 512 * 1024;
const DEFAULT_ITEMS_LIMIT: u64 = 20;

fn check_allowed_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unsupported argument key '{key}'"));
        }
    }
    Ok(())
}

fn optional_nonempty_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) if !s.is_empty() && !s.contains('\0') => Ok(Some(s)),
            _ => Err(format!("'{key}' must be a non-empty string without NUL")),
        },
    }
}

fn optional_bool(obj: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => match v.as_bool() {
            Some(b) => Ok(Some(b)),
            None => Err(format!("'{key}' must be a boolean")),
        },
    }
}

fn optional_bounded_u64(
    obj: &Map<String, Value>,
    key: &str,
    min: u64,
    max: u64,
) -> Result<Option<u64>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (min..=max).contains(&n) => Ok(Some(n)),
            _ => Err(format!("'{key}' must be an integer in {min}..={max}")),
        },
    }
}

fn validate_cwd_dir(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    if !p.is_absolute() || path.contains('\0') || !p.is_dir() {
        return Err("cwd must be an existing absolute directory".to_owned());
    }
    Ok(())
}

fn validate_review_target(target: &Value) -> Result<(), String> {
    let Some(obj) = target.as_object() else {
        return Err("target must be a JSON object".to_owned());
    };
    let Some(kind) = obj.get("type").and_then(Value::as_str) else {
        return Err(
            "target.type must be uncommittedChanges, baseBranch, commit, or custom".to_owned(),
        );
    };
    match kind {
        "uncommittedChanges" => check_allowed_keys(obj, &["type"]),
        "baseBranch" => {
            check_allowed_keys(obj, &["type", "branch"])?;
            if optional_nonempty_str(obj, "branch")?.is_none() {
                return Err("target.branch is required for baseBranch".to_owned());
            }
            Ok(())
        }
        "commit" => {
            check_allowed_keys(obj, &["type", "sha", "title"])?;
            if optional_nonempty_str(obj, "sha")?.is_none() {
                return Err("target.sha is required for commit".to_owned());
            }
            if let Some(title) = obj.get("title") {
                if !title.is_null() && !title.is_string() {
                    return Err("target.title must be a string or null".to_owned());
                }
            }
            Ok(())
        }
        "custom" => {
            check_allowed_keys(obj, &["type", "instructions"])?;
            if optional_nonempty_str(obj, "instructions")?.is_none() {
                return Err("target.instructions is required for custom".to_owned());
            }
            Ok(())
        }
        other => Err(format!("unsupported target.type '{other}'")),
    }
}

fn is_fatal_daemon_transport(err: &DaemonError) -> bool {
    matches!(
        err,
        DaemonError::Io(_)
            | DaemonError::SocketNotFound(_)
            | DaemonError::Handshake(_)
            | DaemonError::Protocol(_)
    )
}

fn validate_profile_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 64
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || matches!(name, "wrapper" | "termux")
    {
        return Err(format!("invalid profile name: '{name}'"));
    }
    Ok(())
}

fn resolve_codex_home(home: &Path, profile: Option<&str>) -> Result<(String, PathBuf), String> {
    match profile {
        None => {
            if let Some(env_home) = env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
                return Ok(("env".to_owned(), PathBuf::from(env_home)));
            }
            Ok(("default".to_owned(), home.join(".codex")))
        }
        Some("default") | Some("home") => Ok(("default".to_owned(), home.join(".codex"))),
        Some(name) => {
            validate_profile_name(name)?;
            let profile_root = home.join(".local/share/codex/manager/profiles").join(name);
            let root_meta = fs::symlink_metadata(&profile_root)
                .map_err(|_| format!("profile '{name}' not found: {}", profile_root.display()))?;
            if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
                return Err(format!(
                    "unsafe profile directory: {}",
                    profile_root.display()
                ));
            }
            let dir = profile_root.join("home");
            let meta = fs::symlink_metadata(&dir)
                .map_err(|_| format!("profile '{name}' home not found: {}", dir.display()))?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!("unsafe profile directory: {}", dir.display()));
            }
            Ok((name.to_owned(), dir))
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            return (out, true);
        }
        out.push(ch);
    }
    (out, false)
}

fn extract_turn_assistant_text(turn: &Value) -> String {
    turn["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            matches!(
                item["type"].as_str(),
                Some("agentMessage" | "assistantMessage" | "message")
            )
        })
        .filter_map(|item| extract_item_text(item, |_| true, |text| !text.is_empty()))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
#[test]
fn assistant_text_retains_chronological_and_empty_direct_policy() {
    let turn = json!({"items":[
        {"type":"agentMessage","text":"first"},
        {"type":"message","text":"","content":[{"text":"ignored"}]},
        {"type":"assistantMessage","content":[{"text":""},{"text":" "},{"text":"second"}]},
        {"type":"userMessage","text":"ignored"},
        {"type":"message","text":"third"}
    ]});
    assert_eq!(
        extract_turn_assistant_text(&turn),
        "first\n \nsecond\nthird"
    );
}

fn find_active_turn_id(
    thread_val: &Value,
    expected_thread_id: &str,
) -> Result<Option<String>, &'static str> {
    if thread_val["id"].as_str() != Some(expected_thread_id) {
        return Err("thread/read did not identify the requested thread");
    }
    let turns = thread_val["turns"]
        .as_array()
        .ok_or("thread/read did not return turns")?;
    for turn in turns.iter().rev() {
        if turn["status"] == "inProgress" {
            return turn["id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(|id| Some(id.to_owned()))
                .ok_or("active turn did not have an identity");
        }
    }
    Ok(None)
}

fn find_turn_by_id<'a>(thread_val: &'a Value, turn_id: &str) -> Option<&'a Value> {
    let turns = thread_val.get("turns").and_then(Value::as_array)?;
    turns
        .iter()
        .rev()
        .find(|t| t.get("id").and_then(Value::as_str) == Some(turn_id))
}

fn redact_config_summary(cfg_resp: &Value) -> Value {
    let cfg = cfg_resp.get("config").unwrap_or(cfg_resp);
    json!({
        "model": cfg.get("model").cloned().unwrap_or(Value::Null),
        "model_provider": cfg.get("model_provider").or_else(|| cfg.get("modelProvider")).cloned().unwrap_or(Value::Null),
        "approval_policy": cfg.get("approval_policy").or_else(|| cfg.get("approvalPolicy")).cloned().unwrap_or(Value::Null),
        "sandbox_mode": cfg.get("sandbox_mode").or_else(|| cfg.get("sandboxMode")).cloned().unwrap_or(Value::Null),
    })
}

fn redact_providers_summary(resp: &Value) -> (Value, Value) {
    let default_provider = resp
        .get("defaultProviderId")
        .or_else(|| resp.get("default_provider_id"))
        .cloned()
        .unwrap_or(Value::Null);
    let providers = resp
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|p| {
                    json!({
                        "id": p.get("id").cloned().unwrap_or(Value::Null),
                        "name": p.get("name").cloned().unwrap_or(Value::Null),
                        "base_url": p.get("baseUrl").or_else(|| p.get("base_url")).cloned().unwrap_or(Value::Null),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    (default_provider, Value::Array(providers))
}

fn check_bounded_response(raw: &Value, hint: &str) -> Result<(), (Value, bool)> {
    let encoded_len = serde_json::to_string(raw).map(|s| s.len()).unwrap_or(0);
    if encoded_len > MAX_READ_RESPONSE_BYTES {
        return Err(err_payload(
            "codex_response_too_large",
            format!("response ({encoded_len} bytes) exceeds {MAX_READ_RESPONSE_BYTES} byte limit; {hint}"),
        ));
    }
    Ok(())
}

fn err_payload(code: &str, detail: impl Into<String>) -> (Value, bool) {
    (
        json!({
            "state": "error",
            "error": code,
            "detail": detail.into()
        }),
        true,
    )
}

fn reject_payload(code: &str, detail: impl Into<String>) -> (Value, bool) {
    (
        json!({
            "state": "rejected",
            "executed": false,
            "error": code,
            "detail": detail.into()
        }),
        true,
    )
}

fn effect_profile_home(
    home: &Path,
    profile: Option<&str>,
    recovery: bool,
) -> Result<PathBuf, (Value, bool)> {
    if let Some(name) = profile {
        validate_profile_name(name).map_err(|e| reject_payload("codex_profile_invalid", e))?;
    }
    resolve_codex_home(home, profile)
        .map(|(_, path)| path)
        .map_err(|e| {
            if recovery {
                let mut unknown = mcp_kit::recovery_unavailable("codex_profile_invalid");
                unknown["detail"] = json!(e);
                (unknown, true)
            } else {
                reject_payload("codex_profile_invalid", e)
            }
        })
}

fn turn_anchor(thread_id: &str, turn_id: Option<&str>, acknowledged: bool) -> Value {
    let mut outcome = json!({"state":"delivery_unknown", "executed":if acknowledged { json!(true) } else { json!("unknown") },
        "thread_id":thread_id, "error":"original_effect_unsettled_check_before_new_call", "replay_safe":true});
    if let Some(turn_id) = turn_id {
        outcome["turn_id"] = json!(turn_id);
    }
    outcome
}

/// The same original-anchor transition is applied under the receipt CAS for
/// checkpoint and final writes. Missing identity is not evidence of change;
/// conflicting identity or a regression of execution evidence is refused.
fn save_turn_outcome(
    store: &ReceiptStore,
    key: &mcp_kit::ReceiptIdentity,
    outcome: &Value,
    terminal: bool,
) -> Result<Value, &'static str> {
    store
        .update_started(key, |current| {
            let mut next = outcome.clone();
            let fields = next.as_object_mut()?;
            if let Some(old) = current {
                if old["executed"] == true && fields.get("executed") != Some(&Value::Bool(true)) {
                    return None;
                }
                for field in ["thread_id", "turn_id", "target_thread_id"] {
                    if let Some(known) = old.get(field).filter(|v| !v.is_null()) {
                        match fields.get(field) {
                            None | Some(Value::Null) => {
                                fields.insert(field.to_owned(), known.clone());
                            }
                            Some(value) if value == known => {}
                            _ => return None,
                        }
                    }
                }
            }
            Some((next, terminal))
        })?
        .ok_or("receipt_original_changed")
}

/// A checkpoint must be durable before a subsequent effect or poll.
/// An authoritative settled result stops the checkpoint caller.
fn retain_turn_anchor(
    store: &ReceiptStore,
    key: &mcp_kit::ReceiptIdentity,
    anchor: &Value,
) -> Result<(), Value> {
    match save_turn_outcome(store, key, anchor, false) {
        Ok(value) if value["replayed_from_receipt"] != true => Ok(()),
        Ok(authoritative) => Err(authoritative),
        Err(error) => Err(mcp_kit::receipt_write_failed(anchor.clone(), error)),
    }
}

fn anchor_failure_result(outcome: Value) -> (Value, bool) {
    let is_error = matches!(
        outcome["state"].as_str(),
        Some("error" | "rejected" | "delivery_unknown" | "output_unavailable")
    );
    (outcome, is_error)
}

#[derive(Clone)]
pub struct CodexMcpServer {
    home: PathBuf,
    tmpdir: PathBuf,
    receipt_root: PathBuf,
    registry: ExtensionRegistry,
    native: native::Candidate,
}

impl CodexMcpServer {
    pub fn from_env() -> Result<Self, String> {
        let home = env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "HOME is unset".to_owned())?;
        let prefix = env::var_os("PREFIX")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/data/data/com.termux/files/usr"));
        let tmpdir = env::var_os("TMPDIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| prefix.join("tmp"));
        let receipt_root = env::var_os("TERMUX_CODEX_RECEIPT_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| prefix.join("var/tmp/termux-codex-mcp-receipts"));

        let mode = match env::var("TERMUX_CODEX_NATIVE_MODE") {
            Ok(value) => native::Mode::parse(Some(&value))?,
            Err(env::VarError::NotPresent) => native::Mode::parse(None)?,
            Err(_) => return Err("invalid TERMUX_CODEX_NATIVE_MODE".to_owned()),
        };
        let (_, scope) = resolve_codex_home(&home, None)?;
        let native = native::Candidate::from_operator_env(mode, scope)?;
        Ok(Self {
            home,
            tmpdir,
            receipt_root,
            registry: build_extension_registry(),
            native,
        })
    }

    #[cfg(test)]
    fn for_test(home: PathBuf, tmpdir: PathBuf, receipt_root: PathBuf) -> Self {
        Self {
            home,
            tmpdir,
            receipt_root,
            registry: build_extension_registry(),
            native: native::Candidate::closed(native::Mode::ProdCurated),
        }
    }

    fn connect(&self, codex_home: &Path) -> Result<DaemonClient, DaemonError> {
        DaemonClient::connect(
            codex_home,
            &self.tmpdir,
            DAEMON_RPC_TIMEOUT,
            "termux-codex-mcp",
            env!("CARGO_PKG_VERSION"),
        )
    }

    fn handle_status(&self, args: &Value) -> (Value, bool) {
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_status_arguments_invalid",
                "arguments must be a JSON object",
            );
        };
        if let Err(e) = check_allowed_keys(obj, &["profile"]) {
            return reject_payload("codex_status_arguments_invalid", e);
        }
        let profile = match optional_nonempty_str(obj, "profile") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let (profile_label, codex_home) = match resolve_codex_home(&self.home, profile) {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let mut client = match self.connect(&codex_home) {
            Ok(c) => c,
            Err(DaemonError::SocketNotFound(_)) => {
                return (
                    json!({
                        "state": "ok",
                        "profile": profile_label,
                        "codex_home": codex_home.display().to_string(),
                        "daemon_running": false,
                        "loaded_threads": [],
                        "default_provider": null,
                        "providers": [],
                        "config": null,
                        "warnings": []
                    }),
                    false,
                );
            }
            Err(err) => return err_payload("codex_daemon_unreachable", err.to_string()),
        };

        let mut warnings: Vec<String> = Vec::new();
        let loaded_ids = match client.loaded_threads() {
            Ok(ids) => ids,
            Err(err) if is_fatal_daemon_transport(&err) => {
                client.close();
                return err_payload("codex_daemon_unreachable", err.to_string());
            }
            Err(err) => {
                warnings.push(format!("thread/loaded/list failed: {err}"));
                Vec::new()
            }
        };
        let mut loaded = Vec::new();
        for id in &loaded_ids {
            match client.read_thread(id, false) {
                Ok(summary) => loaded.push(json!({
                    "id": summary.id,
                    "status": summary.status_type,
                    "active_flags": summary.active_flags,
                    "cwd": summary.cwd,
                    "name": summary.name,
                    "model_provider": summary.model_provider,
                })),
                Err(err) => warnings.push(format!("thread/read({id}) failed: {err}")),
            }
        }
        let (default_provider, providers) = match client.list_model_providers() {
            Ok(v) => redact_providers_summary(&v),
            Err(err) => {
                warnings.push(format!("modelProvider/list failed: {err}"));
                (Value::Null, json!([]))
            }
        };
        let config = match client.call("config/read", json!({})) {
            Ok(v) => redact_config_summary(&v),
            Err(err) => {
                warnings.push(format!("config/read failed: {err}"));
                Value::Null
            }
        };
        client.close();

        (
            json!({
                "state": "ok",
                "profile": profile_label,
                "codex_home": codex_home.display().to_string(),
                "daemon_running": true,
                "loaded_threads": loaded,
                "default_provider": default_provider,
                "providers": providers,
                "config": config,
                "warnings": warnings
            }),
            false,
        )
    }

    fn handle_threads(&self, args: &Value) -> (Value, bool) {
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_threads_arguments_invalid",
                "arguments must be a JSON object",
            );
        };
        if let Err(e) = check_allowed_keys(
            obj,
            &[
                "action",
                "profile",
                "thread_id",
                "turn_id",
                "include_turns",
                "limit",
                "cursor",
                "source_kinds",
                "all_model_providers",
            ],
        ) {
            return reject_payload("codex_threads_arguments_invalid", e);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return reject_payload(
                "codex_threads_action_required",
                "action must be list, read, or items",
            );
        };
        if !matches!(action, "list" | "read" | "items") {
            return reject_payload(
                "codex_threads_action_invalid",
                format!("unsupported action '{action}'; expected list, read, or items"),
            );
        }
        let profile = match optional_nonempty_str(obj, "profile") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let thread_id = match optional_nonempty_str(obj, "thread_id") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_thread_id_invalid", e),
        };
        let turn_id = match optional_nonempty_str(obj, "turn_id") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_turn_id_invalid", e),
        };
        let include_turns = match optional_bool(obj, "include_turns") {
            Ok(v) => v.unwrap_or(false),
            Err(e) => return reject_payload("codex_threads_arguments_invalid", e),
        };
        let limit = match optional_bounded_u64(obj, "limit", 1, 100) {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_threads_arguments_invalid", e),
        };
        let cursor = match optional_nonempty_str(obj, "cursor") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_threads_arguments_invalid", e),
        };
        let source_kinds = match obj.get("source_kinds") {
            None => Vec::new(),
            Some(Value::Array(kinds))
                if action == "list" && kinds.len() <= ThreadSourceKind::ALL.len() =>
            {
                match serde_json::from_value::<Vec<ThreadSourceKind>>(Value::Array(kinds.clone())) {
                    Ok(kinds) => kinds,
                    Err(e) => {
                        return reject_payload("codex_threads_arguments_invalid", e.to_string())
                    }
                }
            }
            Some(_) => {
                return reject_payload(
                    "codex_threads_arguments_invalid",
                    "source_kinds is a bounded array accepted only on list",
                )
            }
        };
        let all_model_providers = match optional_bool(obj, "all_model_providers") {
            Ok(None) => false,
            Ok(Some(value)) if action == "list" => value,
            _ => {
                return reject_payload(
                    "codex_threads_arguments_invalid",
                    "all_model_providers is a boolean accepted only on list",
                )
            }
        };
        if matches!(action, "read" | "items") && thread_id.is_none() {
            return reject_payload(
                "codex_thread_id_required",
                format!("thread_id is required for action={action}"),
            );
        }

        let (_, codex_home) = match resolve_codex_home(&self.home, profile) {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let mut client = match self.connect(&codex_home) {
            Ok(c) => c,
            Err(DaemonError::SocketNotFound(_)) => {
                return err_payload(
                    "codex_daemon_not_running",
                    "codex app-server daemon is not running",
                );
            }
            Err(err) => return err_payload("codex_daemon_unreachable", err.to_string()),
        };

        let result = match action {
            "list" => {
                match client.list_threads(
                    limit.unwrap_or(20) as u32,
                    cursor,
                    &source_kinds,
                    all_model_providers,
                ) {
                    Ok(page) => (
                        json!({
                            "state": "ok",
                            "threads": page.threads,
                            "next_cursor": page.next_cursor
                        }),
                        false,
                    ),
                    Err(e) => err_payload("codex_rpc_failed", e.to_string()),
                }
            }
            "read" => {
                let tid = thread_id.unwrap();
                match client.read_thread_raw(tid, include_turns) {
                    Ok(raw) => match check_bounded_response(
                        &raw,
                        "retry with include_turns=false and paginate via action=items",
                    ) {
                        Ok(()) => (json!({"state": "ok", "data": raw}), false),
                        Err(e) => e,
                    },
                    Err(e) => err_payload("codex_rpc_failed", e.to_string()),
                }
            }
            "items" => {
                let tid = thread_id.unwrap();
                let mut params = json!({
                    "threadId": tid,
                    "limit": limit.unwrap_or(DEFAULT_ITEMS_LIMIT)
                });
                if let Some(turn_id) = turn_id {
                    params["turnId"] = json!(turn_id);
                }
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                match client.call("thread/items/list", params) {
                    Ok(raw) => match check_bounded_response(&raw, "retry with a smaller limit") {
                        Ok(()) => (json!({"state": "ok", "data": raw}), false),
                        Err(e) => e,
                    },
                    Err(e) => err_payload("codex_rpc_failed", e.to_string()),
                }
            }
            _ => unreachable!(),
        };
        client.close();
        result
    }

    fn poll_turn_completion(
        client: &mut DaemonClient,
        thread_id: &str,
        turn_id: &str,
        wait_ms: u64,
    ) -> Value {
        let started = Instant::now();
        let deadline = started + Duration::from_millis(wait_ms);
        let mut last_status = "inProgress".to_owned();
        let mut last_text = String::new();
        let mut settled = false;
        let mut poll_error: Option<String> = None;

        loop {
            match client.read_thread_raw(thread_id, true) {
                Ok(raw) => {
                    if let Err((payload, _)) = check_bounded_response(&raw, "turn polling") {
                        poll_error = Some(
                            payload["detail"]
                                .as_str()
                                .unwrap_or("turn polling response too large")
                                .to_owned(),
                        );
                        break;
                    }
                    let thread = raw.get("thread").unwrap_or(&raw);
                    if thread.get("id").and_then(Value::as_str) != Some(thread_id) {
                        poll_error = Some(
                            "turn polling response did not identify the requested thread"
                                .to_owned(),
                        );
                    } else if let Some(turn) = find_turn_by_id(thread, turn_id) {
                        match turn.get("status").and_then(Value::as_str) {
                            Some(st @ ("inProgress" | "completed" | "failed" | "interrupted")) => {
                                poll_error = None;
                                last_status = st.to_owned();
                                last_text = extract_turn_assistant_text(turn);
                                if st != "inProgress" {
                                    settled = true;
                                    break;
                                }
                            }
                            _ => poll_error = Some(
                                "turn polling response did not provide a recognized turn status"
                                    .to_owned(),
                            ),
                        }
                    } else {
                        poll_error.get_or_insert_with(|| {
                            "turn polling response did not identify the original turn".to_owned()
                        });
                    }
                }
                Err(err) if is_fatal_daemon_transport(&err) => {
                    poll_error = Some(err.to_string());
                    break;
                }
                Err(err) => {
                    poll_error = Some(err.to_string());
                }
            }
            if wait_ms == 0 || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(120));
        }

        let (text, truncated) = truncate_chars(&last_text, MAX_ASSISTANT_TEXT_CHARS);
        let state = if settled {
            "settled"
        } else if poll_error.is_some() {
            "delivery_unknown"
        } else {
            "in_progress"
        };
        let mut out = json!({
            "state": state,
            "executed": true,
            "thread_id": thread_id,
            "turn_id": turn_id,
            "turn_status": if poll_error.is_some() && !settled { "unknown" } else { last_status.as_str() },
            "assistant_text": text,
            "assistant_text_truncated": truncated,
            "waited_ms": started.elapsed().as_millis() as u64
        });
        if let Some(err) = poll_error {
            out["poll_error"] = json!(err);
        }
        out
    }

    /// Non-effecting observation: no turn admission, no receipt creation,
    /// and never a substitute for the original mutation recovery endpoint.
    fn handle_turn_wait(&self, args: &Value) -> (Value, bool) {
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_wait_arguments_invalid",
                "arguments must be an object",
            );
        };
        if let Err(e) = check_allowed_keys(
            obj,
            &[
                "action",
                "profile",
                "thread_id",
                "turn_id",
                "wait_ms",
                "status_only",
            ],
        ) {
            return reject_payload("codex_wait_arguments_invalid", e);
        }
        let profile = match optional_nonempty_str(obj, "profile") {
            Ok(profile) => profile,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let (Some(thread_id), Some(turn_id)) =
            (args["thread_id"].as_str(), args["turn_id"].as_str())
        else {
            return reject_payload(
                "codex_wait_identifiers_required",
                "exact thread_id and turn_id are required",
            );
        };
        if thread_id.is_empty() || turn_id.is_empty() {
            return reject_payload(
                "codex_wait_identifiers_required",
                "exact thread_id and turn_id are required",
            );
        }
        let (_, home) = match resolve_codex_home(&self.home, profile) {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let wait_ms = match optional_bounded_u64(obj, "wait_ms", 0, MAX_WAIT_MS) {
            Ok(v) => v.unwrap_or(DEFAULT_WAIT_MS),
            Err(e) => return reject_payload("codex_wait_ms_invalid", e),
        };
        let status_only = match optional_bool(obj, "status_only") {
            Ok(v) => v.unwrap_or(false),
            Err(e) => return reject_payload("codex_wait_arguments_invalid", e),
        };
        let started = Instant::now();
        let budget = Duration::from_millis(wait_ms);
        let deadline = started + budget;
        let connected = if wait_ms == 0 {
            DaemonClient::connect(
                &home,
                &self.tmpdir,
                DAEMON_RPC_TIMEOUT,
                "termux-codex-mcp",
                env!("CARGO_PKG_VERSION"),
            )
        } else {
            DaemonClient::connect_observer_until(
                &home,
                &self.tmpdir,
                deadline,
                DAEMON_RPC_TIMEOUT,
                "termux-codex-mcp",
                env!("CARGO_PKG_VERSION"),
            )
        };
        let mut client = match connected {
            Ok(client) => client,
            Err(DaemonError::SocketNotFound(_)) => {
                return err_payload(
                    "codex_daemon_not_running",
                    "codex app-server daemon is not running",
                )
            }
            Err(e) => return err_payload("codex_daemon_unreachable", e.to_string()),
        };
        let result = if wait_ms == 0 {
            observe::snapshot(&mut client, thread_id, turn_id, status_only)
        } else {
            observe::wait(&mut client, thread_id, turn_id, deadline, status_only)
        };
        if wait_ms == 0 {
            client.close();
        }
        // The dedicated bounded observer owns no effects. Drop its socket
        // rather than starting a new blocking write after the shared limit.
        drop(client);
        match result {
            Ok(mut result) => {
                result["waited_ms"] = json!(started.elapsed().as_millis() as u64);
                (result, false)
            }
            Err(e) => (
                json!({"state":"delivery_unknown","executed":false,"thread_id":thread_id,
                "turn_id":turn_id,"error":"codex_turn_observation_incomplete","detail":e}),
                true,
            ),
        }
    }

    fn handle_turn(&self, args: &Value) -> (Value, bool) {
        if args["action"] == "wait" {
            return self.handle_turn_wait(args);
        }
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_turn_arguments_invalid",
                "arguments must be a JSON object",
            );
        };
        if let Err(e) = check_allowed_keys(
            obj,
            &[
                "action",
                "call_id",
                "intent",
                "profile",
                "thread_id",
                "prompt",
                "cwd",
                "model",
                "model_provider",
                "reasoning_effort",
                "approval_policy",
                "expected_turn_id",
                "turn_id",
                "wait_ms",
            ],
        ) {
            return reject_payload("codex_turn_arguments_invalid", e);
        }
        let call_id = match validate_call_id(args) {
            Ok(id) => id,
            Err(_) => {
                return reject_payload(
                    "codex_call_id_invalid",
                    "call_id must be 1..=160 bytes without NUL",
                )
            }
        };
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return reject_payload(
                "codex_turn_action_required",
                "action must be start, steer, or interrupt",
            );
        };
        if !matches!(action, "start" | "steer" | "interrupt") {
            return reject_payload(
                "codex_turn_action_invalid",
                format!("unsupported action '{action}'"),
            );
        }

        let recovery = match obj.get("intent").and_then(Value::as_str) {
            Some("fresh") => false,
            Some("recovery") => true,
            _ => {
                return reject_payload("codex_intent_required", "intent must be fresh or recovery")
            }
        };

        let prompt = match optional_nonempty_str(obj, "prompt") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_prompt_invalid", e),
        };
        if matches!(action, "start" | "steer") {
            match prompt {
                Some(p) if !p.trim().is_empty() && p.len() <= MAX_PROMPT_BYTES => {}
                _ => {
                    return reject_payload(
                        "codex_prompt_invalid",
                        "prompt must be non-empty <= 64 KiB",
                    )
                }
            }
        }
        let profile = match optional_nonempty_str(obj, "profile") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let thread_id_arg = match optional_nonempty_str(obj, "thread_id") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_thread_id_invalid", e),
        };
        if matches!(action, "steer" | "interrupt") && thread_id_arg.is_none() {
            return reject_payload(
                "codex_thread_id_required",
                format!("thread_id is required for action={action}"),
            );
        }
        let cwd_arg = match optional_nonempty_str(obj, "cwd") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_cwd_invalid", e),
        };
        if cwd_arg.is_some_and(|c| !Path::new(c).is_absolute()) {
            return reject_payload("codex_cwd_invalid", "cwd must be an absolute directory");
        }
        let model_arg = match optional_nonempty_str(obj, "model") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_turn_arguments_invalid", e),
        };
        let model_provider_arg = match optional_nonempty_str(obj, "model_provider") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_turn_arguments_invalid", e),
        };
        let reasoning_effort_arg = match optional_nonempty_str(obj, "reasoning_effort") {
            Ok(Some(eff)) if eff.len() <= 64 => Some(eff),
            Ok(Some(_)) => {
                return reject_payload(
                    "codex_turn_arguments_invalid",
                    "reasoning_effort must be <= 64 bytes",
                )
            }
            Ok(None) => None,
            Err(e) => return reject_payload("codex_turn_arguments_invalid", e),
        };
        let approval_policy_arg = match optional_nonempty_str(obj, "approval_policy") {
            Ok(Some(ap))
                if matches!(ap, "untrusted" | "on-failure" | "on-request" | "never") =>
            {
                Some(ap)
            }
            Ok(None) => None,
            Ok(Some(other)) => {
                return reject_payload(
                    "codex_approval_policy_invalid",
                    format!(
                        "unsupported approval_policy '{other}'; expected untrusted, on-failure, on-request, or never"
                    ),
                )
            }
            Err(e) => return reject_payload("codex_approval_policy_invalid", e),
        };
        let expected_turn_id_arg = match optional_nonempty_str(obj, "expected_turn_id") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_turn_arguments_invalid", e),
        };
        let turn_id_arg = match optional_nonempty_str(obj, "turn_id") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_turn_arguments_invalid", e),
        };
        let wait_ms = match optional_bounded_u64(obj, "wait_ms", 0, MAX_WAIT_MS) {
            Ok(v) => v.unwrap_or(DEFAULT_WAIT_MS),
            Err(e) => return reject_payload("codex_wait_ms_invalid", e),
        };

        let codex_home = match effect_profile_home(&self.home, profile, recovery) {
            Ok(v) => v,
            Err(e) => return e,
        };

        let store = match ReceiptStore::open(
            self.receipt_root.clone(),
            RECEIPT_SCHEMA,
            "codex_call_id_payload_conflict",
        ) {
            Ok(s) => s,
            Err(e) if recovery => return (mcp_kit::recovery_unavailable(e), true),
            Err(e) => return reject_payload(e, "receipt store unavailable"),
        };
        let mut fp_items = vec![
            json!("termux-codex-turn"),
            json!(codex_home.display().to_string()),
            json!(action),
            json!(profile),
            json!(thread_id_arg),
            json!(prompt),
            json!(cwd_arg),
            json!(model_arg),
            json!(model_provider_arg),
            json!(approval_policy_arg),
            json!(expected_turn_id_arg),
            json!(turn_id_arg),
        ];
        if let Some(eff) = reasoning_effort_arg {
            fp_items.push(json!(["reasoning_effort", eff]));
        }
        let fp = sha256_hex(Value::Array(fp_items).to_string().as_bytes());

        // 1) Inspect existing receipt first so replays/conflicts succeed even if daemon is down.
        let Some(scope_path) = codex_home.to_str() else {
            return if recovery {
                (mcp_kit::recovery_unavailable("codex_profile_invalid"), true)
            } else {
                reject_payload("codex_profile_invalid", "profile path must be UTF-8")
            };
        };
        let scope = sha256_hex(json!(["termux-codex", scope_path]).to_string().as_bytes());
        if recovery {
            let outcome = store.recover_exact(call_id, &fp, &scope);
            let is_err = matches!(
                outcome["state"].as_str(),
                Some("rejected" | "delivery_unknown" | "error")
            );
            return (outcome, is_err);
        }
        let inspected = store.inspect_exact(call_id, &fp, &scope);
        if inspected["state"].as_str() != Some("not_found") {
            let is_err = matches!(
                inspected["state"].as_str(),
                Some("rejected" | "delivery_unknown" | "error")
            );
            return (inspected, is_err);
        }

        if let Some(c) = cwd_arg {
            if let Err(e) = validate_cwd_dir(c) {
                return reject_payload("codex_cwd_invalid", e);
            }
        }

        // 2) Connect to the daemon BEFORE claiming a brand-new call_id so daemon-stopped
        //    never poisons a call_id when zero mutating RPC was sent.
        let mut client = match self.connect(&codex_home) {
            Ok(c) => c,
            Err(DaemonError::SocketNotFound(_)) => {
                return err_payload(
                    "codex_daemon_not_running",
                    "codex app-server daemon is not running",
                );
            }
            Err(err) => return err_payload("codex_daemon_unreachable", err.to_string()),
        };

        // 3) Read-only pre-flight target resolution for steer/interrupt before claiming receipt.
        let control_target = if matches!(action, "steer" | "interrupt") {
            let tid = thread_id_arg.unwrap();
            let explicit = if action == "steer" {
                expected_turn_id_arg
            } else {
                turn_id_arg
            };
            let target = match explicit {
                Some(id) => Some(id.to_owned()),
                None => match client.read_thread_raw(tid, true) {
                    Ok(r) => match find_active_turn_id(r.get("thread").unwrap_or(&r), tid) {
                        Ok(target) => target,
                        Err(detail) => {
                            client.close();
                            return reject_payload("codex_control_target_unconfirmed", detail);
                        }
                    },
                    Err(err) => {
                        client.close();
                        return reject_payload("codex_control_target_unconfirmed", err.to_string());
                    }
                },
            };
            if target.is_none() {
                client.close();
                return if action == "steer" {
                    (
                        json!({"state":"rejected","executed":false,"thread_id":tid,
                        "error":"codex_no_active_turn_to_steer"}),
                        true,
                    )
                } else {
                    (
                        json!({"state":"idle","executed":false,"thread_id":tid,
                        "detail":"no active turn in progress"}),
                        false,
                    )
                };
            }
            target
        } else {
            None
        };

        // 4) Atomically claim `call_id` receipt strictly BEFORE any mutating RPC!
        let receipt_path = match store.claim_scoped(call_id, &fp, &scope) {
            ReceiptClaim::Acquired(p) => p,
            ReceiptClaim::Existing(v) => {
                client.close();
                let is_err = matches!(
                    v["state"].as_str(),
                    Some("rejected" | "delivery_unknown" | "error")
                );
                return (v, is_err);
            }
            ReceiptClaim::Rejected(e) => {
                client.close();
                return reject_payload(e, "could not acquire call_id receipt");
            }
        };

        // Caller-supplied existing thread and resolved control targets are
        // known before mutation. A new thread is checkpointed by before_turn.
        let initial_anchor =
            thread_id_arg.map(|tid| turn_anchor(tid, control_target.as_deref(), false));
        if let Some(anchor) = &initial_anchor {
            if let Err(failure) = retain_turn_anchor(&store, &receipt_path, anchor) {
                client.close();
                return anchor_failure_result(failure);
            }
        }
        let mut outcome = match action {
            "start" => {
                let default_cwd = self.home.display().to_string();
                let req = codex_daemon_client::DispatchTurnRequest {
                    thread_id: thread_id_arg,
                    default_cwd: &default_cwd,
                    cwd: cwd_arg,
                    prompt: prompt.unwrap(),
                    model: model_arg,
                    model_provider: model_provider_arg,
                    reasoning_effort: reasoning_effort_arg,
                    approval_policy: approval_policy_arg,
                    config: None,
                };
                let mut checkpoint_failure = None;
                let dispatched = client.dispatch_turn(&req, |tid| {
                    match retain_turn_anchor(&store, &receipt_path, &turn_anchor(tid, None, false))
                    {
                        Ok(()) => Ok(()),
                        Err(failure) => {
                            checkpoint_failure = Some(failure);
                            Err("original thread receipt checkpoint unconfirmed".to_owned())
                        }
                    }
                });
                if let Some(failure) = checkpoint_failure {
                    client.close();
                    return anchor_failure_result(failure);
                }
                match dispatched {
                    Ok(dispatched) => {
                        let anchor =
                            turn_anchor(&dispatched.thread_id, Some(&dispatched.turn_id), true);
                        if let Err(failure) = retain_turn_anchor(&store, &receipt_path, &anchor) {
                            client.close();
                            return anchor_failure_result(failure);
                        }
                        Self::poll_turn_completion(
                            &mut client,
                            &dispatched.thread_id,
                            &dispatched.turn_id,
                            wait_ms,
                        )
                    }
                    Err(codex_daemon_client::DispatchTurnError::PreDispatch { code, detail }) => {
                        if matches!(
                            code,
                            "codex_thread_read_failed" | "codex_model_provider_conflict"
                        ) {
                            client.close();
                            let out = json!({"state":"error","executed":false,"error":code,"detail":detail});
                            return match store
                                .release_intent_matching(&receipt_path, initial_anchor.as_ref())
                            {
                                Ok(()) => (out, true),
                                Err(err) => (mcp_kit::receipt_write_failed(out, err), true),
                            };
                        }
                        // A failed thread/resume RPC is already past possible submission.
                        json!({"state":"delivery_unknown","executed":"unknown","error":code,
                            "detail":detail,"thread_id":thread_id_arg})
                    }
                    Err(codex_daemon_client::DispatchTurnError::ThreadStartRpcFailed(detail)) => {
                        json!({"state":"delivery_unknown","executed":"unknown",
                            "error":"codex_thread_start_failed","detail":detail})
                    }
                    Err(codex_daemon_client::DispatchTurnError::TurnStartRpcFailed {
                        thread_id,
                        detail,
                    }) => {
                        json!({"state":"delivery_unknown","executed":"unknown","thread_id":thread_id,
                            "error":"codex_turn_start_failed","detail":detail})
                    }
                    Err(codex_daemon_client::DispatchTurnError::Uncertain {
                        thread_id,
                        code,
                        detail,
                    }) => {
                        json!({"state":"delivery_unknown","executed":"unknown","error":code,
                            "detail":detail,"thread_id":thread_id})
                    }
                    Err(codex_daemon_client::DispatchTurnError::BeforeTurnFailed {
                        thread_id,
                        detail,
                    }) => {
                        json!({"state":"delivery_unknown","executed":"unknown","thread_id":thread_id,
                            "error":"codex_before_turn_failed","detail":detail})
                    }
                }
            }
            "steer" => {
                let tid = thread_id_arg.unwrap();
                let expected_turn_id = control_target.unwrap();
                match client.call(
                    "turn/steer",
                    json!({
                        "threadId": tid,
                        "expectedTurnId": expected_turn_id,
                        "input": [{ "type": "text", "text": prompt.unwrap() }]
                    }),
                ) {
                    Ok(result) if result["turnId"].as_str() == Some(expected_turn_id.as_str()) => {
                        if let Err(failure) = retain_turn_anchor(
                            &store,
                            &receipt_path,
                            &turn_anchor(tid, Some(&expected_turn_id), true),
                        ) {
                            client.close();
                            return anchor_failure_result(failure);
                        }
                        Self::poll_turn_completion(&mut client, tid, &expected_turn_id, wait_ms)
                    }
                    Ok(_) => json!({"state":"delivery_unknown","executed":"unknown",
                        "thread_id":tid,"turn_id":expected_turn_id,"error":"codex_turn_steer_anchor_unconfirmed"}),
                    Err(err) => json!({"state":"delivery_unknown","executed":"unknown",
                        "thread_id":tid,"turn_id":expected_turn_id,"error":"codex_turn_steer_failed",
                        "detail":err.to_string()}),
                }
            }
            "interrupt" => {
                let tid = thread_id_arg.unwrap();
                let active_id = control_target.unwrap();
                match client.call(
                    "turn/interrupt",
                    json!({ "threadId": tid, "turnId": active_id }),
                ) {
                    Ok(_) => json!({
                        "state": "interrupted",
                        "executed": true,
                        "thread_id": tid,
                        "turn_id": active_id,
                        "quiescence": "unverified"
                    }),
                    Err(err) => json!({"state":"delivery_unknown","executed":"unknown",
                        "thread_id":tid,"turn_id":active_id,"error":"codex_turn_interrupt_failed",
                        "detail":err.to_string()}),
                }
            }
            _ => unreachable!(),
        };

        client.close();
        outcome["replay_safe"] = json!(true);
        let terminal = !matches!(
            outcome["state"].as_str(),
            Some("in_progress" | "delivery_unknown" | "interrupted")
        );
        outcome = match save_turn_outcome(&store, &receipt_path, &outcome, terminal) {
            Ok(saved) => {
                store.prune_settled(512);
                saved
            }
            Err(err) => mcp_kit::receipt_write_failed(outcome, err),
        };
        let is_err = matches!(
            outcome["state"].as_str(),
            Some("error" | "rejected" | "delivery_unknown" | "output_unavailable")
        );
        (outcome, is_err)
    }

    fn handle_catalog(&self, args: &Value) -> (Value, bool) {
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_catalog_arguments_invalid",
                "arguments must be an empty JSON object",
            );
        };
        if !obj.is_empty() {
            return reject_payload(
                "codex_catalog_arguments_invalid",
                "codex_catalog takes no arguments",
            );
        }
        let mut catalog = self.registry.catalog_json();
        let actions = catalog["actions"].as_array_mut().expect("static catalog");
        actions.extend(self.native.catalog_entries());
        catalog["count"] = json!(actions.len());
        (catalog, false)
    }

    fn handle_call_extension(&self, args: &Value) -> (Value, bool) {
        if args["action"]
            .as_str()
            .and_then(native::Action::find)
            .is_some()
        {
            return self.handle_native("codex_call", args);
        }
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_call_arguments_invalid",
                "arguments must be a JSON object",
            );
        };
        if let Err(e) = check_allowed_keys(
            obj,
            &["action", "profile", "arguments", "call_id", "intent"],
        ) {
            return reject_payload("codex_call_arguments_invalid", e);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return reject_payload("codex_call_action_required", "action is required");
        };
        if self.registry.get(action).is_none() {
            return (
                self.registry
                    .validation_error(action, "unknown_extension_action"),
                true,
            );
        }
        let profile = match optional_nonempty_str(obj, "profile") {
            Ok(v) => v,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        let empty = Value::Object(Map::new());
        let ext_args = obj.get("arguments").unwrap_or(&empty);
        let Some(ext_obj) = ext_args.as_object() else {
            return (
                self.registry
                    .validation_error(action, "arguments must be a JSON object"),
                true,
            );
        };

        // Strictly validate keys, types, enums, and bounds BEFORE opening daemon RPC!
        let (rpc_method, rpc_params) = match action {
            "thread_fork" => {
                if let Err(e) =
                    check_allowed_keys(ext_obj, &["thread_id", "last_turn_id", "cwd", "model"])
                {
                    return (self.registry.validation_error(action, &e), true);
                }
                let tid = match optional_nonempty_str(ext_obj, "thread_id") {
                    Ok(Some(v)) => v,
                    _ => {
                        return (
                            self.registry
                                .validation_error(action, "missing required string 'thread_id'"),
                            true,
                        );
                    }
                };
                let mut p = json!({ "threadId": tid });
                match optional_nonempty_str(ext_obj, "last_turn_id") {
                    Ok(Some(v)) => p["lastTurnId"] = json!(v),
                    Ok(None) => {}
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                match optional_nonempty_str(ext_obj, "cwd") {
                    Ok(Some(v)) => {
                        if !Path::new(v).is_absolute() {
                            return (
                                self.registry
                                    .validation_error(action, "cwd must be absolute"),
                                true,
                            );
                        }
                        p["cwd"] = json!(v);
                    }
                    Ok(None) => {}
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                match optional_nonempty_str(ext_obj, "model") {
                    Ok(Some(v)) => p["model"] = json!(v),
                    Ok(None) => {}
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                ("thread/fork", p)
            }
            "thread_archive" | "thread_unarchive" | "thread_compact" | "goal_get"
            | "goal_clear" => {
                if let Err(e) = check_allowed_keys(ext_obj, &["thread_id"]) {
                    return (self.registry.validation_error(action, &e), true);
                }
                let tid = match optional_nonempty_str(ext_obj, "thread_id") {
                    Ok(Some(v)) => v,
                    _ => {
                        return (
                            self.registry
                                .validation_error(action, "missing required string 'thread_id'"),
                            true,
                        );
                    }
                };
                let method = match action {
                    "thread_archive" => "thread/archive",
                    "thread_unarchive" => "thread/unarchive",
                    "thread_compact" => "thread/compact/start",
                    "goal_get" => "thread/goal/get",
                    "goal_clear" => "thread/goal/clear",
                    _ => unreachable!(),
                };
                (method, json!({ "threadId": tid }))
            }
            "thread_rename" => {
                if let Err(e) = check_allowed_keys(ext_obj, &["thread_id", "name"]) {
                    return (self.registry.validation_error(action, &e), true);
                }
                let tid = match optional_nonempty_str(ext_obj, "thread_id") {
                    Ok(Some(v)) => v,
                    _ => {
                        return (
                            self.registry.validation_error(
                                action,
                                "requires non-empty 'thread_id' and 'name'",
                            ),
                            true,
                        );
                    }
                };
                let name = match optional_nonempty_str(ext_obj, "name") {
                    Ok(Some(v)) if v.len() <= 200 => v,
                    _ => {
                        return (
                            self.registry
                                .validation_error(action, "requires non-empty 'name' <= 200 bytes"),
                            true,
                        );
                    }
                };
                ("thread/name/set", json!({ "threadId": tid, "name": name }))
            }
            "review_start" => {
                if let Err(e) = check_allowed_keys(ext_obj, &["thread_id", "target", "delivery"]) {
                    return (self.registry.validation_error(action, &e), true);
                }
                let tid = match optional_nonempty_str(ext_obj, "thread_id") {
                    Ok(Some(v)) => v,
                    _ => {
                        return (
                            self.registry.validation_error(
                                action,
                                "requires 'thread_id' and object 'target'",
                            ),
                            true,
                        );
                    }
                };
                let Some(target) = ext_obj.get("target") else {
                    return (
                        self.registry
                            .validation_error(action, "requires 'thread_id' and object 'target'"),
                        true,
                    );
                };
                if let Err(e) = validate_review_target(target) {
                    return (self.registry.validation_error(action, &e), true);
                }
                let mut p = json!({ "threadId": tid, "target": target });
                match optional_nonempty_str(ext_obj, "delivery") {
                    Ok(Some("inline")) => p["delivery"] = json!("inline"),
                    Ok(None) => {}
                    Ok(Some(other)) => {
                        return (
                            self.registry.validation_error(
                                action,
                                &format!("unsupported delivery '{other}'; expected 'inline'"),
                            ),
                            true,
                        );
                    }
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                ("review/start", p)
            }
            "account_usage" => {
                if let Err(e) = check_allowed_keys(ext_obj, &[]) {
                    return (self.registry.validation_error(action, &e), true);
                }
                ("account/rateLimits/read", json!({}))
            }
            "models_list" => {
                if let Err(e) = check_allowed_keys(ext_obj, &["model_provider", "limit", "cursor"])
                {
                    return (self.registry.validation_error(action, &e), true);
                }
                let mut p = json!({});
                match optional_nonempty_str(ext_obj, "model_provider") {
                    Ok(Some(mp)) => p["modelProvider"] = json!(mp),
                    Ok(None) => {}
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                match optional_bounded_u64(ext_obj, "limit", 1, 100) {
                    Ok(Some(l)) => p["limit"] = json!(l),
                    Ok(None) => {}
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                match optional_nonempty_str(ext_obj, "cursor") {
                    Ok(Some(c)) => p["cursor"] = json!(c),
                    Ok(None) => {}
                    Err(e) => return (self.registry.validation_error(action, &e), true),
                }
                ("model/list", p)
            }
            _ => unreachable!(),
        };

        let effect = extension_mutates(action);
        let intent = if effect {
            let call_id = match validate_call_id(args) {
                Ok(id) => id,
                Err(_) => {
                    return reject_payload(
                        "codex_call_id_invalid",
                        "mutating extension requires call_id",
                    )
                }
            };
            let recovery = match obj.get("intent").and_then(Value::as_str) {
                Some("fresh") => false,
                Some("recovery") => true,
                _ => {
                    return reject_payload(
                        "codex_intent_required",
                        "mutating extension requires intent=fresh or recovery",
                    )
                }
            };
            Some((call_id, recovery))
        } else {
            if obj.contains_key("call_id") || obj.contains_key("intent") {
                return reject_payload(
                    "codex_read_only_no_receipt",
                    "read-only extension does not accept call_id or intent",
                );
            }
            None
        };
        let recovery = intent.is_some_and(|(_, recovery)| recovery);
        let codex_home = match effect_profile_home(&self.home, profile, recovery) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let receipt = if let Some((call_id, recovery)) = intent {
            let store = match ReceiptStore::open(
                self.receipt_root.clone(),
                RECEIPT_SCHEMA,
                "codex_call_id_payload_conflict",
            ) {
                Ok(store) => store,
                Err(e) if recovery => return (mcp_kit::recovery_unavailable(e), true),
                Err(e) => return reject_payload(e, "receipt store unavailable"),
            };
            let Some(scope_path) = codex_home.to_str() else {
                return if recovery {
                    (mcp_kit::recovery_unavailable("codex_profile_invalid"), true)
                } else {
                    reject_payload("codex_profile_invalid", "profile path must be UTF-8")
                };
            };
            let scope = sha256_hex(json!(["termux-codex", scope_path]).to_string().as_bytes());
            let fp = sha256_hex(
                json!([
                    "termux-codex-extension",
                    scope_path,
                    profile,
                    action,
                    ext_args
                ])
                .to_string()
                .as_bytes(),
            );
            let original = if recovery {
                store.recover_exact(call_id, &fp, &scope)
            } else {
                store.inspect_exact(call_id, &fp, &scope)
            };
            if recovery || original["state"] != "not_found" {
                let is_err = matches!(
                    original["state"].as_str(),
                    Some("error" | "rejected" | "delivery_unknown" | "output_unavailable")
                );
                return (original, is_err);
            }
            if action == "thread_fork" {
                if let Some(cwd) = rpc_params["cwd"].as_str() {
                    if let Err(e) = validate_cwd_dir(cwd) {
                        return (self.registry.validation_error(action, &e), true);
                    }
                }
            }
            Some((store, call_id, fp, scope))
        } else {
            None
        };

        let mut client = match self.connect(&codex_home) {
            Ok(c) => c,
            Err(DaemonError::SocketNotFound(_)) => {
                return err_payload(
                    "codex_daemon_not_running",
                    "codex app-server daemon is not running",
                );
            }
            Err(err) => return err_payload("codex_daemon_unreachable", err.to_string()),
        };
        let acquired = if let Some((store, call_id, fp, scope)) = receipt {
            match store.claim_scoped(call_id, &fp, &scope) {
                ReceiptClaim::Acquired(key) => Some((store, key, fp)),
                ReceiptClaim::Existing(v) => {
                    client.close();
                    let is_err = matches!(
                        v["state"].as_str(),
                        Some("error" | "rejected" | "delivery_unknown" | "output_unavailable")
                    );
                    return (v, is_err);
                }
                ReceiptClaim::Rejected(e) => {
                    client.close();
                    return reject_payload(e, "could not acquire call_id receipt");
                }
            }
        } else {
            None
        };
        let target_thread = rpc_params["threadId"].as_str().map(str::to_owned);
        let (mut result, mut is_err) = match client.call(rpc_method, rpc_params) {
            Ok(data) => (json!({"state":"ok","action":action,"data":data}), false),
            Err(err) if effect => (
                json!({"state":"delivery_unknown","executed":"unknown",
                "action":action,"error":"codex_rpc_failed","detail":err.to_string()}),
                true,
            ),
            Err(err) => err_payload("codex_rpc_failed", err.to_string()),
        };
        client.close();
        if let Some((store, key, fp)) = acquired {
            result["replay_safe"] = json!(true);
            let terminal = !is_err && !matches!(action, "thread_compact" | "review_start");
            if !is_err && !terminal {
                result["quiescence"] = json!("unverified");
            }
            // Oversized result is unavailable, not permission to repeat.
            if !is_err && result.to_string().len() > MAX_READ_RESPONSE_BYTES {
                let mut projection = json!({"state":"output_unavailable","action":action,
                    "rpc_acknowledged":true,"executed":"unknown","output_unavailable":true,
                    "error":"codex_response_too_large","replay_safe":true});
                if let Some(target) = &target_thread {
                    projection["target_thread_id"] = json!(target);
                }
                if let Some(thread) = result["data"]["thread"]["id"]
                    .as_str()
                    .or_else(|| result["data"]["reviewThreadId"].as_str())
                    .filter(|v| !v.is_empty())
                {
                    projection["thread_id"] = json!(thread);
                }
                if let Some(turn) = result["data"]["turn"]["id"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                {
                    projection["turn_id"] = json!(turn);
                }
                if !terminal {
                    projection["quiescence"] = json!("unverified");
                }
                result = projection;
            }
            let saved = if terminal {
                store.commit(&key, &fp, &result).map(Some)
            } else {
                store.update_started(&key, |_| Some((result.clone(), false)))
            };
            result = match saved {
                Ok(Some(v)) => {
                    store.prune_settled(512);
                    v
                }
                Ok(None) => mcp_kit::receipt_write_failed(result, "receipt_outcome_missing"),
                Err(e) => mcp_kit::receipt_write_failed(result, e),
            };
            is_err = matches!(
                result["state"].as_str(),
                Some("error" | "rejected" | "delivery_unknown" | "output_unavailable")
            );
        }
        (result, is_err)
    }
}

impl CodexMcpServer {
    fn handle_native(&self, name: &str, args: &Value) -> (Value, bool) {
        let Some(obj) = args.as_object() else {
            return reject_payload(
                "codex_native_arguments_invalid",
                "arguments must be an object",
            );
        };
        let Some(action) = obj
            .get("action")
            .and_then(Value::as_str)
            .and_then(native::Action::find)
        else {
            return reject_payload("codex_native_action_invalid", "unknown native action");
        };
        if action.route() != name {
            return reject_payload(
                "codex_native_route_denied",
                "native effects require the dedicated route",
            );
        }
        let Some(authority) = self.native.authority(action) else {
            return reject_payload(
                "codex_native_not_qualified",
                "this local runtime has no admitted native authority",
            );
        };
        let keys: &[&str] = if action.mutates() {
            &[
                "action",
                "arguments",
                "profile",
                "call_id",
                "original_call_id",
                "intent",
            ]
        } else if action == native::Action::ReadFile {
            &["action", "arguments", "profile", "format"]
        } else {
            &["action", "arguments", "profile"]
        };
        if let Err(e) = check_allowed_keys(obj, keys) {
            return reject_payload("codex_native_arguments_invalid", e);
        }
        let text = match obj.get("format") {
            None => false,
            Some(Value::String(v)) if v == "base64" => false,
            Some(Value::String(v)) if v == "text" => true,
            _ => {
                return reject_payload(
                    "codex_native_arguments_invalid",
                    "fs/readFile format must be base64 or text",
                )
            }
        };
        let profile = match optional_nonempty_str(obj, "profile") {
            Ok(profile) => profile,
            Err(e) => return reject_payload("codex_profile_invalid", e),
        };
        // Only the separately admitted scoped backend accepts the optional
        // MCP digest. Keep normal official argument validation unchanged.
        let mut scoped_args = None;
        let expected_sha256 = if action == native::Action::ReadFile
            && authority.supports_expected_sha256()
            && args["arguments"].get("expected_sha256").is_some()
        {
            let mut original = args["arguments"].clone();
            let opt = original
                .as_object_mut()
                .and_then(|o| o.remove("expected_sha256"));
            match opt {
                Some(Value::String(digest))
                    if digest.len() == 64
                        && digest
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
                {
                    scoped_args = Some(original);
                    Some(digest)
                }
                _ => {
                    return reject_payload(
                        "codex_native_arguments_invalid",
                        "expected_sha256 must be exactly 64 lowercase hex characters",
                    )
                }
            }
        } else {
            None
        };
        let params = match action.check(scoped_args.as_ref().unwrap_or(&args["arguments"])) {
            Ok(params) => params,
            Err(e) => return reject_payload("codex_native_arguments_invalid", e),
        };
        let (call_id, recovery, original_call_id) = if action.mutates() {
            let id = match validate_call_id(args) {
                Ok(id) => id,
                Err(_) => {
                    return reject_payload(
                        "codex_call_id_invalid",
                        "native mutation requires call_id",
                    )
                }
            };
            let recovery = match obj.get("intent").and_then(Value::as_str) {
                Some("fresh") => false,
                Some("recovery") => true,
                _ => {
                    return reject_payload(
                        "codex_intent_required",
                        "native mutation requires fresh or recovery",
                    )
                }
            };
            let original_id = match (action, obj.get("original_call_id")) {
                (native::Action::Terminate, Some(Value::String(id)))
                    if !id.is_empty() && id.len() <= 160 && !id.contains(' ') =>
                {
                    Some(id.as_str())
                }
                (native::Action::Terminate, _) | (_, Some(_)) => {
                    return reject_payload(
                        "codex_native_origin_invalid",
                        "terminate alone requires the original exec call ID",
                    )
                }
                (_, None) => None,
            };
            (Some(id), recovery, original_id)
        } else {
            (None, false, None)
        };
        let home = match effect_profile_home(&self.home, profile, recovery) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let caller = native::Caller {
            scope: &home,
            call_id,
            original_call_id,
        };
        // Admission and invocation are owned by the same boundary. This worker
        // does not turn a filter/annotation into a capability.
        let Some(call_id) = caller.call_id else {
            if let Err(e) = authority.admit(action, &params, &caller) {
                return reject_payload("codex_native_authority_denied", e);
            }
            let data = authority.invoke_read(
                action,
                params,
                &caller,
                native::ReadOptions {
                    text,
                    expected_sha256: expected_sha256.as_deref(),
                },
            );
            return match data {
                Ok(data) => {
                    if !text {
                        if let Err(e) = check_bounded_response(&data, "native read") {
                            return e;
                        }
                    }
                    let outcome = json!({"state":"ok","action":action.name(),"data":data});
                    if text {
                        // Check the actual MCP double-escaped response, not raw UTF-8.
                        // The client supplies the request ID; it is not file output.
                        let envelope = mcp_kit::tool_result_response(Value::Null, &outcome, false);
                        if let Err(e) = check_bounded_response(&envelope, "native UTF-8 read") {
                            return e;
                        }
                    }
                    (outcome, false)
                }
                Err(e) => err_payload("codex_native_read_failed", e),
            };
        };
        let Some(scope_path) = caller.scope.to_str() else {
            return reject_payload("codex_profile_invalid", "profile path must be UTF-8");
        };
        // Same durable owner/schema and per-profile scope as existing effects.
        let scope = sha256_hex(json!(["termux-codex", scope_path]).to_string().as_bytes());
        let fp = sha256_hex(
            json!([
                "termux-codex-native",
                scope_path,
                action.name(),
                params,
                caller.original_call_id
            ])
            .to_string()
            .as_bytes(),
        );
        if !recovery {
            if let Err(e) = authority.admit(action, &params, &caller) {
                return reject_payload("codex_native_authority_denied", e);
            }
        }
        let store = if recovery {
            match ReceiptStore::open_existing(
                self.receipt_root.clone(),
                RECEIPT_SCHEMA,
                "codex_call_id_payload_conflict",
            ) {
                Ok(Some(store)) => store,
                Ok(None) => return (mcp_kit::recovery_missing(), true),
                Err(e) => return (mcp_kit::recovery_unavailable(e), true),
            }
        } else {
            match ReceiptStore::open(
                self.receipt_root.clone(),
                RECEIPT_SCHEMA,
                "codex_call_id_payload_conflict",
            ) {
                Ok(store) => store,
                Err(e) => return reject_payload(e, "receipt store unavailable"),
            }
        };
        let outcome_error = |v: &Value| {
            matches!(
                v["state"].as_str(),
                Some(
                    "error" | "rejected" | "delivery_unknown" | "output_unavailable" | "not_found"
                )
            )
        };
        if recovery {
            let v = store.recover_exact(call_id, &fp, &scope);
            return (v.clone(), outcome_error(&v));
        }
        let existing = store.inspect_exact(call_id, &fp, &scope);
        if existing["state"] != "not_found" {
            let is_error = outcome_error(&existing);
            return (existing, is_error);
        }
        let claim = match store.claim_scoped(call_id, &fp, &scope) {
            ReceiptClaim::Acquired(key) => key,
            ReceiptClaim::Existing(v) => return (v.clone(), outcome_error(&v)),
            ReceiptClaim::Rejected(e) => {
                return reject_payload(e, "could not acquire call_id receipt")
            }
        };
        let (response, terminal) = match authority.invoke(action, params, &caller) {
            Ok(data) if data.to_string().len() <= MAX_READ_RESPONSE_BYTES => {
                let mut response =
                    json!({"state":"ok","action":action.name(),"data":data,"replay_safe":true});
                let terminal = action != native::Action::Terminate;
                if !terminal {
                    response["quiescence"] = json!("unverified");
                }
                (response, terminal)
            }
            Ok(_) => (
                json!({"state":"output_unavailable","executed":"unknown",
                "rpc_acknowledged":true,"output_unavailable":true,"action":action.name(),
                "error":"codex_native_response_too_large","replay_safe":true}),
                false,
            ),
            Err(e) => (
                json!({"state":"delivery_unknown","executed":"unknown","action":action.name(),
                "detail":e,"error":"codex_native_delivery_unknown","replay_safe":true}),
                false,
            ),
        };
        let saved = if terminal {
            store.commit(&claim, &fp, &response).map(Some)
        } else {
            store.update_started(&claim, |_| Some((response.clone(), false)))
        };
        let result = match saved {
            Ok(Some(v)) => {
                store.prune_settled(512);
                v
            }
            Ok(None) => mcp_kit::receipt_write_failed(response, "receipt_outcome_missing"),
            Err(e) => mcp_kit::receipt_write_failed(response, e),
        };
        (result.clone(), outcome_error(&result))
    }
}
impl McpHandler for CodexMcpServer {
    fn server_name(&self) -> &str {
        "TermuxCodex"
    }

    fn server_version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn tools(&self) -> Vec<ToolDef> {
        let mut tools = static_tools();
        if self.native.has_effects() {
            tools.push(native::tool(|action| {
                self.native.authority(action).is_some()
            }));
        }
        tools
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> (Value, bool) {
        match name {
            "codex_status" => self.handle_status(arguments),
            "codex_threads" => self.handle_threads(arguments),
            "codex_turn" => self.handle_turn(arguments),
            "codex_catalog" => self.handle_catalog(arguments),
            "codex_call" => self.handle_call_extension(arguments),
            native::TOOL => self.handle_native(native::TOOL, arguments),
            _ => reject_payload("codex_tool_unknown", format!("unknown tool '{name}'")),
        }
    }
}

fn print_help() {
    println!(
        "termux-codex-mcp {} — stateless @TermuxCodex MCP stdio worker\n\n\
         Usage:\n\
         \x20 termux-codex-mcp                   Run MCP stdio JSON-RPC 2.0 server\n\
         \x20 termux-codex-mcp --describe-tools  Print static 5-tool tools/list JSON and exit\n\
         \x20 termux-codex-mcp --version         Print version and exit\n\
         \x20 termux-codex-mcp --help            Show this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help") if args.len() == 1 => {
            print_help();
            return;
        }
        Some("-V" | "--version") if args.len() == 1 => {
            println!("termux-codex-mcp {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--describe-tools") if args.len() == 1 => {
            let tools: Vec<Value> = static_tools().iter().map(ToolDef::to_mcp_json).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "tools": tools })).unwrap()
            );
            return;
        }
        None => {}
        Some("--unix-socket") if args.len() == 2 => {
            let server = match CodexMcpServer::from_env() {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("termux-codex-mcp: startup error: {err}");
                    std::process::exit(1);
                }
            };
            if let Err(err) = serve_unix_http(server, Path::new(&args[1]), 10) {
                eprintln!("termux-codex-mcp: unix http loop error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some(other) => {
            eprintln!("termux-codex-mcp: unknown argument '{other}' (try --help)");
            std::process::exit(2);
        }
    }

    let server = match CodexMcpServer::from_env() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("termux-codex-mcp: startup error: {err}");
            std::process::exit(1);
        }
    };
    if let Err(err) = serve_concurrent_stdio(server) {
        eprintln!("termux-codex-mcp: stdio loop error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_turn_save_preserves_identity_rejects_regression_and_returns_authoritative() {
        let dir = env::temp_dir().join(format!("turn-save-{}", std::process::id()));
        let store =
            ReceiptStore::open(dir.clone(), "termux-codex-mcp-receipt", "conflict").unwrap();
        let ReceiptClaim::Acquired(key) = store.claim_scoped("id", "fp", "scope") else {
            panic!("claim")
        };
        let pre = turn_anchor("thread", None, false);
        retain_turn_anchor(&store, &key, &pre).unwrap();
        let missing = json!({"state":"delivery_unknown","executed":"unknown","error":"fixture"});
        assert_eq!(
            save_turn_outcome(&store, &key, &missing, false).unwrap()["thread_id"],
            "thread"
        );
        let ack = turn_anchor("thread", Some("turn"), true);
        retain_turn_anchor(&store, &key, &ack).unwrap();
        let absent = json!({"state":"delivery_unknown","executed":true,"error":"fixture"});
        let saved = save_turn_outcome(&store, &key, &absent, false).unwrap();
        assert_eq!(saved["thread_id"], "thread");
        assert_eq!(saved["turn_id"], "turn");
        for invalid in [
            missing,
            turn_anchor("foreign", Some("turn"), true),
            turn_anchor("thread", Some("foreign"), true),
        ] {
            assert_eq!(
                save_turn_outcome(&store, &key, &invalid, false),
                Err("receipt_original_changed")
            );
        }
        assert_eq!(store.recover_exact("id", "fp", "scope")["turn_id"], "turn");
        let terminal = json!({"state":"settled","executed":true,"thread_id":"thread","turn_id":"turn",
            "turn_status":"completed","assistant_text":"exact","assistant_text_truncated":false,"waited_ms":1});
        assert_eq!(
            save_turn_outcome(&store, &key, &terminal, true).unwrap(),
            terminal
        );
        let replay = save_turn_outcome(&store, &key, &ack, false).unwrap();
        assert_eq!(replay["assistant_text"], "exact");
        assert_eq!(replay["replayed_from_receipt"], true);
        assert_eq!(retain_turn_anchor(&store, &key, &ack), Err(replay));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn inferred_control_target_requires_exact_thread_and_active_turn() {
        let raw = json!({"id":"thread","turns":[{"id":"turn","status":"inProgress"}]});
        assert_eq!(
            find_active_turn_id(&raw, "thread"),
            Ok(Some("turn".to_owned()))
        );
        assert!(find_active_turn_id(&raw, "foreign").is_err());
        assert!(find_active_turn_id(&json!({"id":"thread"}), "thread").is_err());
        assert!(find_active_turn_id(
            &json!({"id":"thread","turns":[{"id":"","status":"inProgress"}]}),
            "thread"
        )
        .is_err());
        assert_eq!(
            find_active_turn_id(&json!({"id":"thread","turns":[]}), "thread"),
            Ok(None)
        );
    }

    #[test]
    fn exposes_exactly_five_static_tools_with_uniform_annotations_and_disjoint_extensions() {
        let tools = static_tools();
        assert_eq!(tools.len(), 5);
        let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, STATIC_TOOL_NAMES);

        for tool in &tools {
            let j = tool.to_mcp_json();
            assert_eq!(j["annotations"]["readOnlyHint"], true);
            assert_eq!(j["annotations"]["destructiveHint"], false);
            assert_eq!(j["annotations"]["openWorldHint"], false);
        }
        assert!(tools[0].idempotent); // codex_status
        assert!(tools[1].idempotent); // codex_threads
        assert!(!tools[2].idempotent); // bounded fresh intent is not forever idempotent
        assert!(tools[3].idempotent); // codex_catalog
        assert!(!tools[4].idempotent); // codex_call

        let reg = build_extension_registry();
        let cat = reg.catalog_json();
        let actions = cat["actions"].as_array().unwrap();
        assert!(actions.len() >= 9);
        for a in actions {
            let act_name = a["action"].as_str().unwrap();
            assert!(!STATIC_TOOL_NAMES.contains(&act_name));
        }
    }

    #[test]
    fn recovery_only_misses_never_reach_native_and_read_only_has_no_receipt() {
        let dir = env::temp_dir().join(format!("termux-codex-w2-recovery-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut srv = CodexMcpServer::for_test(dir.clone(), dir.clone(), dir.join("rcpt"));
        let (missing, err) = srv.call_tool(
            "codex_turn",
            &json!({"action":"start","call_id":"missing","intent":"recovery","prompt":"test"}),
        );
        assert!(err);
        assert_eq!(missing, mcp_kit::recovery_missing());
        let (ext, err) = srv.call_tool(
            "codex_call",
            &json!({"action":"thread_rename","call_id":"ext-missing","intent":"recovery",
                "arguments":{"thread_id":"fixture","name":"fixture"}}),
        );
        assert!(err);
        assert_eq!(ext, mcp_kit::recovery_missing());
        let (ro, err) = srv.call_tool(
            "codex_call",
            &json!({"action":"models_list","call_id":"read","intent":"fresh"}),
        );
        assert!(err);
        assert_eq!(ro["error"], "codex_read_only_no_receipt");
        let (missing_intent, err) = srv.call_tool(
            "codex_turn",
            &json!({"action":"start","call_id":"no-intent","prompt":"test"}),
        );
        assert!(err);
        assert_eq!(missing_intent["error"], "codex_intent_required");
        assert_eq!(fs::read_dir(dir.join("rcpt")).unwrap().count(), 0);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stopped_daemon_returns_structured_status_and_schema_errors_self_correct() {
        let dir = env::temp_dir().join(format!("termux-codex-unit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut srv = CodexMcpServer::for_test(dir.clone(), dir.clone(), dir.join("rcpt"));

        let (st, is_err) = srv.call_tool("codex_status", &json!({}));
        assert!(!is_err);
        assert_eq!(st["daemon_running"], false);

        // Missing thread_id on extension action returns exact expected_schema!
        let (bad, is_err2) = srv.call_tool(
            "codex_call",
            &json!({"action": "thread_rename", "arguments": {}}),
        );
        assert!(is_err2);
        assert_eq!(
            bad["expected_schema"]["required"],
            json!(["thread_id", "name"])
        );

        // Unknown extension action lists available_actions
        let (unk, is_err3) = srv.call_tool("codex_call", &json!({"action": "not_a_real_action"}));
        assert!(is_err3);
        assert!(unk["available_actions"].as_array().unwrap().len() >= 9);

        let _ = fs::remove_dir_all(&dir);
    }
}
