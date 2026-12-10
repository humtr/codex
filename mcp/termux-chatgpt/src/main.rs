//! `@TermuxChatGPT` — stateless thin MCP bridge over `chatgpt-provider`'s local `/control/*` plane.
//!
//! Built on `crates/mcp-kit` (uniform MCP annotations, bounded `call_id` transport
//! deduplication receipts, and strictly disjoint `chatgpt_catalog` / `chatgpt_call` extension
//! slots). Owns zero local code execution privilege, zero shadow task DB, zero CDP connection,
//! and zero `crates/wrapper` coupling.

#[path = "../../../providers/chatgpt/src/chatgpt_control.rs"]
mod chatgpt_control;

#[path = "../../../crates/loopback_http.rs"]
mod http_client;

use chatgpt_control::{DispatchIdentity, TurnOutcome};
use http_client::{
    check_healthz, parse_loopback_base_url, read_control_token, request_json, url_encode,
    HttpClientError, LoopbackEndpoint,
};
use mcp_kit::{
    serve_concurrent_stdio, serve_unix_http, sha256_hex, validate_call_id, ExtensionRegistry,
    ExtensionSpec, McpHandler, ReceiptClaim, ReceiptStore, ToolDef,
};
use serde_json::{json, Map, Value};
use std::env;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::Duration;

const RECEIPT_SCHEMA: &str = "termux-chatgpt-mcp-receipt";
const DEFAULT_PROVIDER_URL: &str = "http://127.0.0.1:4319";
const STATIC_TOOL_NAMES: &[&str] = &[
    "chatgpt_status",
    "chatgpt_chats",
    "chatgpt_projects",
    "chatgpt_send",
    "chatgpt_catalog",
    "chatgpt_call",
];
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const DEFAULT_WAIT_MS: u64 = 30_000;
const MAX_WAIT_MS: u64 = 300_000;
/// Strictly exceeds CdpDriver's worst-case cold-boot (45s) + read RPC (20..30s) budget.
const CONTROL_READ_TIMEOUT: Duration = Duration::from_secs(75);
const CONTROL_RESTART_TIMEOUT: Duration = Duration::from_secs(90);
const DEFAULT_TERMUX_PREFIX: &str = "/data/data/com.termux/files/usr";

fn static_tools() -> Vec<ToolDef> {
    let mut tools = vec![
        ToolDef::new(
            "chatgpt_status",
            "Read-only status of chatgpt-provider and the owned Linux ChatGPT Desktop AppHost: host_running, auth_state, ui_state, completion_ready, account summary, active_chat_id, generating flag, and available models. Never exposes tokens or cookies.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "chatgpt_chats",
            "Pure read-only ChatGPT conversation inspection: list conversations (paginated, optional archived filter) or read a conversation's linear message branch (private thoughts excluded).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "read"] },
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Required for action=read" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200, "description": "Page size (1..=100 for list, 1..=200 for read)" },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 256, "description": "Pagination cursor for action=list" },
                    "archived": { "type": "boolean", "description": "List archived chats when true (action=list only)" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "chatgpt_projects",
            "Pure read-only ChatGPT Project inspection: list projects or read conversations inside a specific project.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "read"] },
                    "project_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Required for action=read" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "expected_account_id": { "type":"string", "minLength":1, "maxLength":128, "description":"Account ID returned by the first project page. Required with cursor." }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "chatgpt_send",
            "Drive a ChatGPT Desktop turn via chatgpt-provider: send a prompt (new chat, existing chat_id, or project_id with call_id deduplication and bounded wait_ms), observe an active/settled chat, or stop an in-flight generation. Action=send is a fresh authorized intent. After uncertain delivery use action=observe with the original call_id; never blindly resend. Missing receipt is UNKNOWN.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["send", "observe", "stop"] },
                    "call_id": { "type": "string", "minLength": 1, "maxLength": 160, "description": "Required for action=send; on uncertainty use action=observe with the original call_id" },
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Target conversation ID (optional for send/observe/stop)" },
                    "lane_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Exact original lane ID for observe/stop; call_id also resolves its own lane" },
                    "expected_account_id": { "type":"string", "minLength":1, "maxLength":128, "description":"Required account ID for a pinned send." },
                    "expected_head": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Optional expected conversation current_node guard for action=send" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Original verified account from a send receipt (observe)" },
                    "user_message_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Original submitted user anchor (observe)" },
                    "parent_message_id": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Actual original submitted parent from the send receipt (observe)" },
                    "project_id": { "type": ["string", "null"], "minLength": 1, "maxLength": 128, "description": "Target project for fresh send, or exact original project identity for observe (null means unscoped)" },
                    "prompt": { "type": "string", "minLength": 1, "maxLength": 65536, "description": "Required for action=send" },
                    "model": { "type": "string", "minLength": 1, "maxLength": 128, "description": "Optional model slug (e.g. gpt-6-sol-wm, gpt-5-6-thinking, auto)" },
                    "reasoning_effort": { "type": "string", "minLength": 1, "maxLength": 64, "description": "Optional reasoning effort forwarded to chatgpt-provider" },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": 300000, "description": "Bounded wait for response settlement on action=send (default 30000ms, max 300000ms)" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            false,
        ).effectful(),
        ToolDef::new(
            "chatgpt_catalog",
            "List all allowlisted extension actions callable via chatgpt_call with their exact JSON input schemas (strictly disjoint from static tools).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            true,
        ),
        ToolDef::new(
            "chatgpt_call",
            "Invoke an allowlisted extension action discovered via chatgpt_catalog (zero local code execution privilege). Validation failures return the exact expected JSON schema in the error body.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "arguments": { "type": "object" }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            false,
        ),
    ];
    for tool in &mut tools {
        if tool.name != "chatgpt_catalog" {
            tool.input_schema["properties"]["profile"] = json!({
                "type":"string","minLength":1,"maxLength":64,
                "description":"Explicit locally authorized Linux AppHost profile. Omit for the default or the original call_id route."
            });
        }
    }
    tools
}

fn build_extension_registry() -> ExtensionRegistry {
    let mut reg = ExtensionRegistry::new(STATIC_TOOL_NAMES.iter().copied());
    let specs = [
        ExtensionSpec::new(
            "project_create",
            "Create a new ChatGPT Project with a name and optional custom instructions.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "minLength": 1, "maxLength": 120 },
                    "instructions": { "type": "string", "maxLength": 16384 }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "chat_rename",
            "Rename an existing ChatGPT conversation.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "title": { "type": "string", "minLength": 1, "maxLength": 200 }
                },
                "required": ["chat_id", "title"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "viewer_url",
            "Inspect whether the capability-scoped localhost noVNC viewer is active and return its URL if available.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "viewer_open",
            "Request opening the capability-scoped noVNC viewer in the local Android browser (for interactive login or visual inspection).",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "host_restart",
            "Restart the provider-owned Linux ChatGPT Desktop AppHost (Xvnc + PRoot + Electron) while preserving the separated persistent login profile.",
            json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
            false,
        ),
    ];
    for spec in specs {
        reg.register(spec)
            .expect("static and extension names must be disjoint");
    }
    reg
}

fn control_lane(call_id: &str) -> String {
    format!(
        "mcp-{}",
        &sha256_hex(format!("chatgpt-lane\0{call_id}").as_bytes())[..24]
    )
}

fn fail(code: &str, detail: impl Into<String>) -> Value {
    json!({
        "state": "rejected",
        "error": code,
        "detail": detail.into()
    })
}

fn check_allowed_keys(obj: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unsupported argument key '{key}'"));
        }
    }
    Ok(())
}

fn validate_safe_id<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    required: bool,
) -> Result<Option<&'a str>, String> {
    match obj.get(key) {
        None => {
            if required {
                Err(format!("missing required string '{key}'"))
            } else {
                Ok(None)
            }
        }
        Some(v) => match v.as_str() {
            Some(s)
                if !s.is_empty()
                    && s.len() <= 128
                    && s != "."
                    && s != ".."
                    && !s.chars().any(|c| {
                        c.is_control()
                            || c.is_whitespace()
                            || matches!(c, '/' | '\\' | '?' | '#')
                    }) =>
            {
                Ok(Some(s))
            }
            _ => Err(format!(
                "'{key}' must be a 1..=128 byte identifier (not '.'/'..') without '/', '\\', '?', '#', whitespace, or control chars"
            )),
        },
    }
}

fn optional_nonempty_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<&'a str>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) if !s.trim().is_empty() && s.len() <= max_len && !s.contains('\0') => {
                Ok(Some(s))
            }
            _ => Err(format!(
                "'{key}' must be a non-empty string <= {max_len} bytes without NUL"
            )),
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

fn default_provider_url() -> String {
    env::var("CHATGPT_PROVIDER_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PROVIDER_URL.to_owned())
}

fn default_token_path() -> Result<PathBuf, &'static str> {
    if let Some(custom) = env::var_os("CHATGPT_PROVIDER_TOKEN_FILE").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(custom));
    }
    let home = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or("home_unavailable")?;
    Ok(PathBuf::from(home).join(".local/state/codex/providers/chatgpt/control.token"))
}

fn default_receipt_root() -> Result<PathBuf, &'static str> {
    if let Some(custom) = env::var_os("TERMUX_CHATGPT_RECEIPT_DIR").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(custom));
    }
    let prefix = env::var_os("PREFIX")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_TERMUX_PREFIX));
    Ok(prefix.join("var/tmp/termux-chatgpt-mcp-receipts"))
}

#[derive(Clone)]
struct TermuxChatGptServer {
    provider_url: Option<String>,
    token_path: Option<PathBuf>,
    receipt_root: Option<PathBuf>,
    registry: ExtensionRegistry,
    profile: Option<String>,
}

impl TermuxChatGptServer {
    fn new() -> Self {
        Self {
            provider_url: None,
            token_path: None,
            receipt_root: None,
            registry: build_extension_registry(),
            profile: None,
        }
    }

    fn for_profile(&self, profile: &str) -> Result<Self, &'static str> {
        if profile == "default" {
            return Ok(self.clone());
        }
        let mut selected = self.clone();
        let home = env::var_os("HOME").ok_or("home_unavailable")?;
        let config = PathBuf::from(home).join(".config/codex/mcp-chatgpt-profiles.json");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(config)
            .map_err(|_| "chatgpt_profile_unavailable")?;
        let metadata = file.metadata().map_err(|_| "chatgpt_profile_unavailable")?;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
            || metadata.len() > 16 * 1024
        {
            return Err("chatgpt_profile_config_invalid");
        }
        let mut raw = Vec::new();
        file.take(16 * 1024 + 1)
            .read_to_end(&mut raw)
            .map_err(|_| "chatgpt_profile_unavailable")?;
        if raw.len() > 16 * 1024 {
            return Err("chatgpt_profile_config_invalid");
        }
        let routes: Value =
            serde_json::from_slice(&raw).map_err(|_| "chatgpt_profile_config_invalid")?;
        let route = routes
            .as_object()
            .and_then(|obj| obj.get(profile))
            .ok_or("chatgpt_profile_not_allowed")?;
        let endpoint = route["url"]
            .as_str()
            .ok_or("chatgpt_profile_config_invalid")?;
        parse_loopback_base_url(endpoint).map_err(|_| "chatgpt_profile_config_invalid")?;
        let token = route["token_file"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or("chatgpt_profile_config_invalid")?;
        selected.provider_url = Some(endpoint.to_owned());
        selected.token_path = Some(token);
        selected.profile = Some(profile.to_owned());
        Ok(selected)
    }

    fn receipt_scope(&self, endpoint: &LoopbackEndpoint) -> Result<String, &'static str> {
        let path = match &self.token_path {
            Some(path) => path.clone(),
            None => default_token_path()?,
        };
        let identity = json!([endpoint.canonical_url, path]);
        Ok(format!(
            "{}:{}",
            self.profile.as_deref().unwrap_or("default"),
            sha256_hex(identity.to_string().as_bytes())
        ))
    }

    fn requested_profile(value: Option<&Value>) -> Result<Option<&str>, &'static str> {
        value
            .map(|profile| {
                profile
                    .as_str()
                    .filter(|name| {
                        !name.is_empty()
                            && name.len() <= 64
                            && name
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                    })
                    .ok_or("chatgpt_profile_invalid")
            })
            .transpose()
    }

    fn for_operation(
        &self,
        explicit: Option<&str>,
        original_scope: Option<&str>,
    ) -> Result<Self, &'static str> {
        let original_profile = original_scope
            .and_then(|scope| scope.split_once(':'))
            .map(|(profile, _)| profile);
        if explicit
            .zip(original_profile)
            .is_some_and(|(name, original)| name != original)
        {
            return Err("chatgpt_call_id_payload_conflict");
        }
        let selected = self.for_profile(explicit.or(original_profile).unwrap_or("default"))?;
        if let Some(scope) = original_scope {
            let endpoint = selected
                .resolve_endpoint()
                .map_err(|_| "chatgpt_profile_config_invalid")?;
            if selected.receipt_scope(&endpoint)? != scope {
                return Err("chatgpt_original_provider_changed");
            }
        }
        Ok(selected)
    }

    fn resolve_endpoint(&self) -> Result<LoopbackEndpoint, HttpClientError> {
        let raw = self
            .provider_url
            .clone()
            .unwrap_or_else(default_provider_url);
        parse_loopback_base_url(&raw)
    }

    fn resolve_token(&self) -> Result<String, HttpClientError> {
        let path = match &self.token_path {
            Some(p) => p.clone(),
            None => default_token_path().map_err(|code| {
                HttpClientError::Config(code, "cannot determine control.token path".to_owned())
            })?,
        };
        read_control_token(&path)
    }

    fn open_receipt_store(&self) -> Result<ReceiptStore, &'static str> {
        let root = match &self.receipt_root {
            Some(p) => p.clone(),
            None => default_receipt_root()?,
        };
        ReceiptStore::open(root, RECEIPT_SCHEMA, "chatgpt_call_id_payload_conflict")
    }

    fn carry_retry_after(result: &mut Value, retry_after: Option<&str>) {
        if let (Some(result), Some(retry_after)) = (result.as_object_mut(), retry_after) {
            if result.get("retry_after").is_none_or(Value::is_null) {
                result.insert("retry_after".to_owned(), json!(retry_after));
            }
        }
    }

    fn control_call(
        &self,
        method: &str,
        path_and_query: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, HttpClientError> {
        let ep = self.resolve_endpoint()?;
        let token = self.resolve_token()?;
        let resp = request_json(&ep, method, path_and_query, Some(&token), body, timeout)?;
        if resp.status >= 200 && resp.status < 300 {
            if let Some(val) = resp.json {
                return Ok(val);
            }
            return Err(HttpClientError::TransportLost(
                "provider returned non-JSON 2xx response".to_owned(),
            ));
        }
        if let Some(mut err_json) = resp.json {
            Self::carry_retry_after(&mut err_json, resp.retry_after.as_deref());
            if let Some(obj) = err_json.as_object_mut() {
                obj.entry("state").or_insert_with(|| json!("error"));
                obj.entry("http_status")
                    .or_insert_with(|| json!(resp.status));
                return Ok(err_json);
            }
        }
        let code = match resp.status {
            401 | 403 => "chatgpt_control_unauthorized",
            400 => "chatgpt_control_bad_request",
            404 => "chatgpt_control_not_found",
            503 => "chatgpt_provider_unavailable",
            _ => "chatgpt_provider_http_error",
        };
        Ok(json!({
            "state": "error",
            "error": code,
            "http_status": resp.status,
            "detail": resp.raw_text.chars().take(512).collect::<String>(),
            "retry_after": resp.retry_after
        }))
    }

    fn handle_status(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(msg) = check_allowed_keys(obj, &[]) {
            return fail("invalid_arguments", msg);
        }
        let ep = match self.resolve_endpoint() {
            Ok(ep) => ep,
            Err(err) => return fail(err.code(), err.detail()),
        };
        let token = match self.resolve_token() {
            Ok(t) => t,
            Err(HttpClientError::Unavailable(code, detail)) => {
                // Distinguish a stopped provider from a running provider with a missing/unreadable token.
                if check_healthz(&ep).is_ok() {
                    return json!({
                        "state": "error",
                        "provider_reachable": true,
                        "error": code,
                        "detail": detail
                    });
                }
                return json!({
                    "state": "ok",
                    "provider_reachable": false,
                    "host_running": false,
                    "auth_state": "provider_stopped",
                    "error": code,
                    "detail": detail
                });
            }
            Err(err) => return fail(err.code(), err.detail()),
        };
        match request_json(
            &ep,
            "GET",
            "/control/status",
            Some(&token),
            None,
            CONTROL_READ_TIMEOUT,
        ) {
            Ok(resp) => {
                if resp.status >= 200 && resp.status < 300 {
                    if let Some(mut v) = resp.json {
                        if let Some(o) = v.as_object_mut() {
                            o.entry("provider_reachable").or_insert_with(|| json!(true));
                            return v;
                        }
                    }
                    return fail(
                        "chatgpt_provider_transport_lost",
                        "provider returned non-object 2xx status response",
                    );
                }
                if let Some(mut err_json) = resp.json {
                    Self::carry_retry_after(&mut err_json, resp.retry_after.as_deref());
                    if let Some(obj) = err_json.as_object_mut() {
                        obj.entry("state").or_insert_with(|| json!("error"));
                        obj.entry("provider_reachable")
                            .or_insert_with(|| json!(true));
                        obj.entry("http_status")
                            .or_insert_with(|| json!(resp.status));
                        return err_json;
                    }
                }
                json!({
                        "state": "error",
                        "provider_reachable": true,
                        "error": match resp.status {
                            401 | 403 => "chatgpt_control_unauthorized",
                            400 => "chatgpt_control_bad_request",
                            404 => "chatgpt_control_not_found",
                            503 => "chatgpt_provider_unavailable",
                            _ => "chatgpt_provider_http_error",
                        },
                        "http_status": resp.status,
                        "detail": resp.raw_text.chars().take(512).collect::<String>(),
                "retry_after": resp.retry_after
                    })
            }
            Err(HttpClientError::Unavailable(code, detail)) => json!({
                "state": "ok",
                "provider_reachable": false,
                "host_running": false,
                "auth_state": "provider_stopped",
                "error": code,
                "detail": detail
            }),
            Err(err) => fail(err.code(), err.detail()),
        }
    }

    fn handle_chats(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(msg) =
            check_allowed_keys(obj, &["action", "chat_id", "limit", "cursor", "archived"])
        {
            return fail("invalid_arguments", msg);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return fail("invalid_arguments", "'action' must be 'list' or 'read'");
        };
        match action {
            "list" => {
                if obj.contains_key("chat_id") {
                    return fail(
                        "invalid_arguments",
                        "'chat_id' is only valid for action=read",
                    );
                }
                let limit = match optional_bounded_u64(obj, "limit", 1, 100) {
                    Ok(v) => v.unwrap_or(20),
                    Err(e) => return fail("invalid_arguments", e),
                };
                let cursor = match optional_nonempty_str(obj, "cursor", 256) {
                    Ok(v) => v,
                    Err(e) => return fail("invalid_arguments", e),
                };
                let archived = match optional_bool(obj, "archived") {
                    Ok(v) => v.unwrap_or(false),
                    Err(e) => return fail("invalid_arguments", e),
                };
                let mut qs = format!("/control/chats?limit={limit}&archived={archived}");
                if let Some(c) = cursor {
                    qs.push_str("&cursor=");
                    qs.push_str(&url_encode(c));
                }
                self.finish_control(self.control_call("GET", &qs, None, CONTROL_READ_TIMEOUT))
            }
            "read" => {
                if obj.contains_key("cursor") || obj.contains_key("archived") {
                    return fail(
                        "invalid_arguments",
                        "'cursor' and 'archived' are only valid for action=list",
                    );
                }
                let chat_id = match validate_safe_id(obj, "chat_id", true) {
                    Ok(Some(id)) => id,
                    Ok(None) => return fail("invalid_arguments", "'chat_id' is required"),
                    Err(e) => return fail("invalid_arguments", e),
                };
                let limit = match optional_bounded_u64(obj, "limit", 1, 200) {
                    Ok(v) => v.unwrap_or(50),
                    Err(e) => return fail("invalid_arguments", e),
                };
                let path = format!("/control/chats/{}?limit={limit}", url_encode(chat_id));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            other => fail(
                "invalid_arguments",
                format!("unsupported chatgpt_chats action '{other}' (expected list|read)"),
            ),
        }
    }

    fn handle_projects(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(msg) = check_allowed_keys(
            obj,
            &[
                "action",
                "project_id",
                "limit",
                "cursor",
                "expected_account_id",
            ],
        ) {
            return fail("invalid_arguments", msg);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return fail("invalid_arguments", "'action' must be 'list' or 'read'");
        };
        let limit = match optional_bounded_u64(obj, "limit", 1, 100) {
            Ok(v) => v.unwrap_or(20),
            Err(e) => return fail("invalid_arguments", e),
        };
        let cursor = match optional_nonempty_str(obj, "cursor", 4096) {
            Ok(v) => v,
            Err(e) => return fail("invalid_arguments", e),
        };
        let account = match validate_safe_id(obj, "expected_account_id", false) {
            Ok(account) => account,
            Err(error) => return fail("invalid_arguments", error),
        };
        if cursor.is_some() && account.is_none() {
            return fail(
                "project_account_pin_required",
                "use the account_id from the first page",
            );
        }
        let mut query = format!("?limit={limit}");
        if let Some(account) = account {
            query.push_str("&expected_account_id=");
            query.push_str(&url_encode(account));
        }
        if let Some(cursor) = cursor {
            query.push_str("&cursor=");
            query.push_str(&url_encode(cursor));
        }
        match action {
            "list" => {
                if obj.contains_key("project_id") {
                    return fail(
                        "invalid_arguments",
                        "'project_id' is only valid for action=read",
                    );
                }
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/projects{query}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "read" => {
                let project_id = match validate_safe_id(obj, "project_id", true) {
                    Ok(Some(id)) => id,
                    Ok(None) => return fail("invalid_arguments", "'project_id' is required"),
                    Err(e) => return fail("invalid_arguments", e),
                };
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/projects/{}{query}", url_encode(project_id)),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            other => fail(
                "invalid_arguments",
                format!("unsupported chatgpt_projects action '{other}' (expected list|read)"),
            ),
        }
    }

    fn handle_send(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(msg) = check_allowed_keys(
            obj,
            &[
                "action",
                "profile",
                "call_id",
                "chat_id",
                "lane_id",
                "account_id",
                "user_message_id",
                "parent_message_id",
                "expected_head",
                "expected_account_id",
                "project_id",
                "prompt",
                "model",
                "reasoning_effort",
                "wait_ms",
            ],
        ) {
            return fail("invalid_arguments", msg);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return fail(
                "invalid_arguments",
                "'action' must be 'send', 'observe', or 'stop'",
            );
        };

        let profile = match Self::requested_profile(obj.get("profile")) {
            Ok(profile) => profile,
            Err(code) => return fail(code, "invalid Linux AppHost profile"),
        };
        match action {
            action @ ("observe" | "stop") => {
                let call_id = if obj.contains_key("call_id") {
                    match validate_call_id(args) {
                        Ok(id) => Some(id),
                        Err(_) => {
                            return fail("chatgpt_call_id_invalid", "invalid original call_id")
                        }
                    }
                } else {
                    None
                };
                for key in [
                    "prompt",
                    "expected_head",
                    "expected_account_id",
                    "model",
                    "reasoning_effort",
                    "wait_ms",
                ] {
                    if obj.contains_key(key) {
                        return fail(
                            "invalid_arguments",
                            format!("'{key}' is not accepted for {action}"),
                        );
                    }
                }
                let mut body = json!({});
                for key in [
                    "chat_id",
                    "lane_id",
                    "account_id",
                    "project_id",
                    "user_message_id",
                    "parent_message_id",
                ] {
                    if action == "stop"
                        && !matches!(key, "chat_id" | "lane_id")
                        && obj.contains_key(key)
                    {
                        return fail(
                            "invalid_arguments",
                            format!("'{key}' is not accepted for stop"),
                        );
                    }
                    if action == "observe"
                        && key == "project_id"
                        && obj.get(key) == Some(&Value::Null)
                    {
                        body[key] = Value::Null;
                        continue;
                    }
                    match validate_safe_id(obj, key, false) {
                        Ok(Some(id)) => body[key] = json!(id),
                        Ok(None) => {}
                        Err(e) => return fail("invalid_arguments", e),
                    }
                }
                let mut receipt = None;
                let route = if let Some(id) = call_id {
                    let lane = control_lane(id);
                    if body["lane_id"].as_str().is_some_and(|given| given != lane) {
                        return fail(
                            "invalid_arguments",
                            "call_id and lane_id identify different operations",
                        );
                    }
                    body["lane_id"] = json!(lane);
                    let store = match self.open_receipt_store() {
                        Ok(store) => store,
                        Err(code) => return mcp_kit::recovery_unavailable(code),
                    };
                    let (saved, original) = store.inspect_original(id, None);
                    let Some(original) = original else {
                        return if saved["state"] == "not_found" {
                            mcp_kit::recovery_missing()
                        } else {
                            saved
                        };
                    };
                    let route = match self.for_operation(profile, Some(original.scope())) {
                        Ok(route) => route,
                        Err(code) if code == "chatgpt_call_id_payload_conflict" => {
                            return fail(
                                code,
                                "original Linux AppHost profile conflicts with request",
                            )
                        }
                        Err(code) => return mcp_kit::recovery_unavailable(code),
                    };
                    receipt = Some((store, original, saved));
                    route
                } else {
                    match self.for_profile(profile.unwrap_or("default")) {
                        Ok(route) => route,
                        Err(code) => {
                            return fail(code, "requested Linux AppHost profile is unavailable")
                        }
                    }
                };
                if !body["lane_id"].is_string() && !body["chat_id"].is_string() {
                    return fail(
                        "invalid_arguments",
                        "provide an original lane/call_id or explicit chat_id",
                    );
                }
                if action == "observe" {
                    let receipt = receipt
                        .as_ref()
                        .map(|(store, original, saved)| (store, original, saved));
                    return route.observe_operation(body, receipt);
                }
                route.finish_control(route.control_call(
                    "POST",
                    "/control/stop",
                    Some(&body),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "send" => self.handle_send_dispatch(args, obj, profile),
            other => fail(
                "invalid_arguments",
                format!("unsupported chatgpt_send action '{other}' (expected send|observe|stop)"),
            ),
        }
    }

    fn observation_matches(result: &Value, expected: &Value) -> bool {
        [
            "account_id",
            "project_id",
            "chat_id",
            "user_message_id",
            "parent_message_id",
        ]
        .into_iter()
        .all(|key| {
            expected
                .get(key)
                .is_none_or(|id| (key == "chat_id" && id.is_null()) || result[key] == *id)
        })
    }

    fn observe_operation(
        &self,
        mut query: Value,
        receipt: Option<(&ReceiptStore, &mcp_kit::ReceiptIdentity, &Value)>,
    ) -> Value {
        if let Some((_, _, saved)) = receipt {
            if let Some(identity) = query["lane_id"]
                .as_str()
                .and_then(|lane| DispatchIdentity::from_result(saved, lane))
            {
                for (key, value) in serde_json::to_value(identity).unwrap().as_object().unwrap() {
                    match query.get(key) {
                        Some(given) if given != value && !(key == "chat_id" && value.is_null()) => {
                            return fail(
                                "invalid_arguments",
                                "observe identity differs from original receipt",
                            );
                        }
                        None => query[key] = value.clone(),
                        _ => {}
                    }
                }
            } else {
                // Only the original local lane may supply the first admission
                // identity. A caller's graph coordinates cannot establish it.
                query["local_only"] = json!(true);
            }
            if TurnOutcome::parse(saved).is_ok_and(TurnOutcome::terminal)
                && query["lane_id"]
                    .as_str()
                    .and_then(|lane| DispatchIdentity::from_result(saved, lane))
                    .is_some()
            {
                return saved.clone();
            }
        }
        let result = self.finish_control(self.control_call(
            "POST",
            "/control/observe",
            Some(&query),
            CONTROL_READ_TIMEOUT,
        ));
        let Some(lane) = query["lane_id"].as_str() else {
            return result;
        };
        if let Some(identity) = DispatchIdentity::from_result(&result, lane) {
            if !Self::observation_matches(&result, &query) {
                return json!({"state":"unknown","lane_id":lane,"error":"dispatch_identity_unconfirmed"});
            }
            return match receipt {
                Some((store, original, _)) => {
                    Self::retain_outcome(store, original, lane, identity, result)
                }
                None => result,
            };
        }
        if receipt.is_some() {
            return json!({"state":"delivery_unknown","executed":"unknown","lane_id":lane,
                "error":result["error"].as_str().unwrap_or("original_effect_unsettled_check_before_new_call"),
                "retry_after":result["retry_after"]});
        }
        if matches!(
            result["state"].as_str(),
            Some("not_found" | "unknown" | "error")
        ) || (TurnOutcome::parse(&result) == Ok(TurnOutcome::Rejected)
            && result["lane_id"] == lane)
        {
            return result;
        }
        json!({"state":"unknown","lane_id":lane,"error":"dispatch_identity_unconfirmed"})
    }

    fn retain_outcome(
        store: &ReceiptStore,
        original: &mcp_kit::ReceiptIdentity,
        lane: &str,
        identity: DispatchIdentity,
        mut outcome: Value,
    ) -> Value {
        outcome["replay_safe"] = json!(true);
        let terminal = TurnOutcome::parse(&outcome).is_ok_and(TurnOutcome::terminal);
        match store.update_started(original, |current| {
            let agrees = current
                .and_then(|result| DispatchIdentity::from_result(result, lane))
                .is_none_or(|original| identity.agrees_with(&original));
            agrees.then(|| (outcome.clone(), terminal))
        }) {
            Ok(Some(saved)) => {
                if DispatchIdentity::from_result(&saved, lane).is_none() {
                    return json!({"state":"delivery_unknown","executed":"unknown","lane_id":lane,
                        "error":"dispatch_identity_unconfirmed"});
                }
                if terminal {
                    store.prune_settled(512);
                }
                saved
            }
            Ok(None) => {
                json!({"state":"unknown","lane_id":lane,"error":"dispatch_identity_unconfirmed"})
            }
            Err(err) => mcp_kit::receipt_write_failed(outcome, err),
        }
    }

    fn handle_send_dispatch(
        &self,
        args: &Value,
        obj: &Map<String, Value>,
        profile: Option<&str>,
    ) -> Value {
        if ["account_id", "user_message_id", "parent_message_id"]
            .iter()
            .any(|k| obj.contains_key(*k))
        {
            return fail(
                "invalid_arguments",
                "original operation identity is accepted only for observe",
            );
        }
        let call_id = match validate_call_id(args) {
            Ok(id) => id,
            Err(_) => {
                return fail(
                    "chatgpt_call_id_invalid",
                    "action=send requires non-empty call_id <= 160 bytes without NUL",
                )
            }
        };
        let prompt = match optional_nonempty_str(obj, "prompt", MAX_PROMPT_BYTES) {
            Ok(Some(p)) => p,
            Ok(None) => return fail("chatgpt_prompt_required", "action=send requires prompt"),
            Err(e) => return fail("invalid_arguments", e),
        };
        let chat_id = match validate_safe_id(obj, "chat_id", false) {
            Ok(v) => v,
            Err(e) => return fail("invalid_arguments", e),
        };
        let project_id = match if obj.get("project_id") == Some(&Value::Null) {
            Ok(None)
        } else {
            validate_safe_id(obj, "project_id", false)
        } {
            Ok(v) => v,
            Err(e) => return fail("invalid_arguments", e),
        };
        if chat_id.is_some() && project_id.is_some() {
            return fail(
                "invalid_arguments",
                "specify either 'chat_id' (continue existing chat) or 'project_id' (new chat in project), not both",
            );
        }
        if obj.contains_key("lane_id") {
            return fail(
                "invalid_arguments",
                "'lane_id' is derived deterministically from call_id on action=send",
            );
        }
        let expected_head = match validate_safe_id(obj, "expected_head", false) {
            Ok(v) => v,
            Err(e) => return fail("invalid_arguments", e),
        };
        let expected_account = match validate_safe_id(obj, "expected_account_id", false) {
            Ok(account) => account,
            Err(error) => return fail("invalid_arguments", error),
        };
        let model = match optional_nonempty_str(obj, "model", 128) {
            Ok(v) => v,
            Err(e) => return fail("invalid_arguments", e),
        };
        let reasoning_effort = match optional_nonempty_str(obj, "reasoning_effort", 64) {
            Ok(v) => v,
            Err(e) => return fail("invalid_arguments", e),
        };
        let wait_ms = match optional_bounded_u64(obj, "wait_ms", 0, MAX_WAIT_MS) {
            Ok(v) => v.unwrap_or(DEFAULT_WAIT_MS),
            Err(e) => return fail("invalid_arguments", e),
        };

        let store = match self.open_receipt_store() {
            Ok(s) => s,
            Err(code) => return fail(code, "cannot open chatgpt-send receipt directory"),
        };
        let (existing, original) = store.inspect_original(call_id, None);
        if original.is_none() && existing["state"] != "not_found" {
            return existing;
        }
        let original_scope = original.as_ref().map(|key| key.scope());
        let route = match self.for_operation(profile, original_scope) {
            Ok(route) => route,
            Err(code) if original.is_some() && code != "chatgpt_call_id_payload_conflict" => {
                return mcp_kit::recovery_unavailable(code)
            }
            Err(code) => {
                return fail(
                    code,
                    "requested or original Linux AppHost profile is unavailable",
                )
            }
        };
        let endpoint = match route.resolve_endpoint() {
            Ok(ep) => ep,
            Err(err) if original.is_some() => return mcp_kit::recovery_unavailable(err.code()),
            Err(err) => return fail(err.code(), err.detail()),
        };

        // Exclude `wait_ms` from the payload fingerprint (matching `@TermuxCodex`) so retrying
        // the identical turn with a different wait budget replays the receipt cleanly.
        let mut fp_items = vec![
            json!("chatgpt-send"),
            json!(endpoint.canonical_url),
            json!(chat_id),
            json!(project_id),
            json!(prompt),
            json!(model),
            json!(reasoning_effort),
        ];
        if let Some(eh) = expected_head {
            fp_items.push(json!(["expected_head", eh]));
        }
        if let Some(account) = expected_account {
            fp_items.push(json!(["expected_account_id", account]));
        }
        let fp = sha256_hex(Value::Array(fp_items).to_string().as_bytes());
        let lane_id = control_lane(call_id);

        // 1. Inspect existing receipt FIRST so replays and payload conflicts work even while provider is down.
        let scope = match route.receipt_scope(&endpoint) {
            Ok(scope) => scope,
            Err(code) if original.is_some() => return mcp_kit::recovery_unavailable(code),
            Err(code) => return fail(code, "cannot identify original Provider"),
        };
        if let Some(original) = original.as_ref() {
            if original.fingerprint() != fp {
                return json!({"state":"rejected","executed":false,"error":"chatgpt_call_id_payload_conflict"});
            }
            if TurnOutcome::parse(&existing).is_ok_and(TurnOutcome::terminal)
                && DispatchIdentity::from_result(&existing, &lane_id).is_some()
            {
                return existing;
            }
            // Exact retry is readback of the original lane, never another send.
            let mut query = json!({"lane_id":lane_id});
            if let Some(chat) = chat_id {
                query["chat_id"] = json!(chat);
            }
            if let Some(project) = project_id {
                query["project_id"] = json!(project);
            }
            if let Some(account) = expected_account {
                query["account_id"] = json!(account);
            }
            let mut observed = route.observe_operation(query, Some((&store, original, &existing)));
            if DispatchIdentity::from_result(&observed, &lane_id).is_some() {
                observed["replayed_from_receipt"] = json!(true);
                return observed;
            }
            if observed["state"] == "delivery_unknown" {
                return observed;
            }
            return json!({"state":"delivery_unknown","executed":"unknown","lane_id":lane_id,
                "error":"original_effect_unsettled_check_before_new_call"});
        }

        // 2. Verify provider reachability & token BEFORE claiming a brand-new call_id so a stopped
        //    provider never poisons the caller's call_id.
        if let Err(err) = check_healthz(&endpoint) {
            return json!({
                "state": "rejected",
                "executed": false,
                "error": err.code(),
                "detail": err.detail()
            });
        }
        let token = match route.resolve_token() {
            Ok(t) => t,
            Err(err) => {
                return json!({
                    "state": "rejected",
                    "executed": false,
                    "error": err.code(),
                    "detail": err.detail()
                })
            }
        };

        // 3. Atomically claim durable `started` receipt strictly before dispatching POST /control/send.
        let receipt_path = match store.claim_scoped(call_id, &fp, &scope) {
            ReceiptClaim::Acquired(p) => p,
            ReceiptClaim::Existing(v)
                if v["state"] == "rejected"
                    || DispatchIdentity::from_result(&v, &lane_id).is_some() =>
            {
                return v
            }
            ReceiptClaim::Existing(_) => {
                return json!({"state":"delivery_unknown","executed":"unknown",
                "lane_id":lane_id,"error":"original_effect_unsettled_check_before_new_call"})
            }
            ReceiptClaim::Rejected(code) => {
                return json!({
                    "state": "rejected",
                    "executed": false,
                    "error": code
                })
            }
        };

        let mut payload = json!({
            "lane_id": lane_id,
            "chat_id": chat_id,
            "project_id": project_id,
            "prompt": prompt,
            "model": model,
            "reasoning_effort": reasoning_effort,
            "wait_ms": wait_ms
        });
        if let Some(eh) = expected_head {
            payload["expected_head"] = json!(eh);
        }
        if let Some(account) = expected_account {
            payload["expected_account_id"] = json!(account);
        }
        // Exceed CdpDriver worst-case cold boot (45s) + sendMessage (wait_ms + 45s) with headroom.
        let timeout = Duration::from_millis(wait_ms.saturating_add(105_000));
        match request_json(
            &endpoint,
            "POST",
            "/control/send",
            Some(&token),
            Some(&payload),
            timeout,
        ) {
            Ok(resp) => {
                let mut outcome = if resp.status >= 200 && resp.status < 300 {
                    match resp.json {
                        Some(v) if v.is_object() => v,
                        _ => {
                            return json!({
                                "state": "delivery_unknown",
                                "executed": "unknown",
                                "error": "chatgpt_provider_non_object_reply",
                                "detail": "provider returned non-object JSON body; call chatgpt_send(action='observe') before retrying"
                            });
                        }
                    }
                } else if let Some(mut err_v) = resp.json.filter(Value::is_object) {
                    if let Some(o) = err_v.as_object_mut() {
                        o.entry("state").or_insert_with(|| json!("error"));
                        o.entry("http_status").or_insert_with(|| json!(resp.status));
                    }
                    err_v
                } else {
                    json!({
                                "state": "error",
                                "error": match resp.status {
                                    401 | 403 => "chatgpt_control_unauthorized",
                                    400 => "chatgpt_control_bad_request",
                                    503 => "chatgpt_provider_unavailable",
                                    _ => "chatgpt_provider_http_error",
                                },
                                "http_status": resp.status,
                                "detail": resp.raw_text.chars().take(512).collect::<String>(),
                    "retry_after": resp.retry_after
                            })
                };

                if resp.status >= 400 {
                    Self::carry_retry_after(&mut outcome, resp.retry_after.as_deref());
                }

                // The Provider must explicitly prove pre-dispatch rejection.
                // Control bearer rejection is the known pre-handler boundary.
                let rejected = TurnOutcome::parse(&outcome) == Ok(TurnOutcome::Rejected)
                    && outcome["lane_id"]
                        .as_str()
                        .is_none_or(|lane| lane == lane_id);
                let auth_rejected = resp.status == 401
                    && matches!(
                        outcome["error"].as_str(),
                        Some(
                            "control_auth_required"
                                | "control_auth_invalid"
                                | "control_auth_rejected"
                        )
                    );
                if rejected || auth_rejected {
                    outcome["state"] = json!("rejected");
                    outcome["executed"] = json!(false);
                    return match store.release_intent(&receipt_path) {
                        Ok(()) => outcome,
                        Err(error) => mcp_kit::receipt_write_failed(outcome, error),
                    };
                }
                let Some(identity) =
                    DispatchIdentity::from_result(&outcome, &lane_id).filter(|identity| {
                        expected_account.is_none_or(|account| identity.account_id == account)
                            && chat_id.is_none_or(|chat| identity.chat_id.as_deref() == Some(chat))
                            && project_id.is_none_or(|project| {
                                identity.project_id.as_deref() == Some(project)
                            })
                    })
                else {
                    return json!({"state":"delivery_unknown","executed":"unknown","lane_id":lane_id,
                        "error":outcome["error"].as_str().unwrap_or("dispatch_identity_unconfirmed"),
                        "detail":outcome["detail"],"retry_after":outcome["retry_after"]});
                };
                Self::retain_outcome(&store, &receipt_path, &lane_id, identity, outcome)
            }
            Err(HttpClientError::TransportLost(detail)) => {
                // Leave the `started` receipt unsettled so exact retry returns delivery_unknown
                // instead of re-sending a potentially accepted ChatGPT turn.
                json!({
                    "state": "delivery_unknown",
                    "executed": "unknown",
                    "lane_id": lane_id,
                    "error": "chatgpt_provider_transport_lost",
                    "detail": detail
                })
            }
            Err(err @ (HttpClientError::Unavailable(_, _) | HttpClientError::Config(_, _))) => {
                // Guaranteed pre-dispatch failure (zero bytes written to provider): release the
                // freshly claimed intent (with parent fsync) so the caller's call_id is never poisoned.
                let outcome = json!({
                    "state": "rejected",
                    "executed": false,
                    "error": err.code(),
                    "detail": err.detail()
                });
                match store.release_intent(&receipt_path) {
                    Ok(()) => outcome,
                    Err(error) => mcp_kit::receipt_write_failed(outcome, error),
                }
            }
        }
    }

    fn handle_catalog(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(msg) = check_allowed_keys(obj, &[]) {
            return fail("invalid_arguments", msg);
        }
        let mut catalog = self.registry.catalog_json();
        catalog["state"] = json!("ok");
        catalog
    }

    fn handle_call(&self, args: &Value) -> Value {
        let Some(obj) = args.as_object() else {
            return fail("invalid_arguments", "arguments must be a JSON object");
        };
        if let Err(msg) = check_allowed_keys(obj, &["action", "arguments"]) {
            return fail("invalid_arguments", msg);
        }
        let Some(action) = obj.get("action").and_then(Value::as_str) else {
            return self
                .registry
                .validation_error("", "missing_required_action");
        };
        if self.registry.get(action).is_none() {
            return self
                .registry
                .validation_error(action, "unknown_extension_action");
        }
        let empty_map = Map::new();
        let act_args = match obj.get("arguments") {
            None | Some(Value::Null) => &empty_map,
            Some(Value::Object(m)) => m,
            Some(_) => {
                return self
                    .registry
                    .validation_error(action, "arguments_must_be_object")
            }
        };

        match action {
            "project_create" => {
                if check_allowed_keys(act_args, &["name", "instructions"]).is_err() {
                    return self
                        .registry
                        .validation_error(action, "unsupported_argument_key");
                }
                let Ok(Some(name)) = optional_nonempty_str(act_args, "name", 120) else {
                    return self.registry.validation_error(action, "name_invalid");
                };
                let instructions = match act_args.get("instructions") {
                    None => None,
                    Some(v) => match v.as_str() {
                        Some(s) if s.len() <= 16_384 && !s.contains('\0') => Some(s),
                        _ => {
                            return self
                                .registry
                                .validation_error(action, "instructions_invalid")
                        }
                    },
                };
                let body = json!({ "name": name.trim(), "instructions": instructions });
                self.finish_control(self.control_call(
                    "POST",
                    "/control/projects",
                    Some(&body),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "chat_rename" => {
                if check_allowed_keys(act_args, &["chat_id", "title"]).is_err() {
                    return self
                        .registry
                        .validation_error(action, "unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return self.registry.validation_error(action, "chat_id_invalid");
                };
                let Ok(Some(title)) = optional_nonempty_str(act_args, "title", 200) else {
                    return self.registry.validation_error(action, "title_invalid");
                };
                let path = format!("/control/chats/{}/rename", url_encode(chat_id));
                let body = json!({ "title": title.trim() });
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&body),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "viewer_url" => {
                if check_allowed_keys(act_args, &[]).is_err() {
                    return self
                        .registry
                        .validation_error(action, "unsupported_argument_key");
                }
                self.finish_control(self.control_call(
                    "GET",
                    "/control/viewer",
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "viewer_open" => {
                if check_allowed_keys(act_args, &[]).is_err() {
                    return self
                        .registry
                        .validation_error(action, "unsupported_argument_key");
                }
                self.finish_control(self.control_call(
                    "POST",
                    "/control/viewer/open",
                    Some(&json!({})),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "host_restart" => {
                if check_allowed_keys(act_args, &[]).is_err() {
                    return self
                        .registry
                        .validation_error(action, "unsupported_argument_key");
                }
                self.finish_control(self.control_call(
                    "POST",
                    "/control/host/restart",
                    Some(&json!({})),
                    CONTROL_RESTART_TIMEOUT,
                ))
            }
            _ => self
                .registry
                .validation_error(action, "unknown_extension_action"),
        }
    }

    fn finish_control(&self, res: Result<Value, HttpClientError>) -> Value {
        match res {
            Ok(v) => v,
            Err(err) => json!({
                "state": "error",
                "error": err.code(),
                "detail": err.detail()
            }),
        }
    }
}

impl McpHandler for TermuxChatGptServer {
    fn server_name(&self) -> &str {
        "TermuxChatGPT"
    }

    fn server_version(&self) -> &str {
        env!("CARGO_PKG_VERSION")
    }

    fn tools(&self) -> Vec<ToolDef> {
        static_tools()
    }

    fn call_tool(&mut self, name: &str, arguments: &Value) -> (Value, bool) {
        let mut args = arguments.clone();
        let route = if matches!(
            name,
            "chatgpt_status" | "chatgpt_chats" | "chatgpt_projects" | "chatgpt_call"
        ) {
            let requested = args.as_object_mut().and_then(|obj| obj.remove("profile"));
            match Self::requested_profile(requested.as_ref())
                .and_then(|profile| self.for_profile(profile.unwrap_or("default")))
            {
                Ok(route) => route,
                Err(code) => {
                    return (
                        fail(code, "requested Linux AppHost profile is unavailable"),
                        true,
                    )
                }
            }
        } else {
            self.clone()
        };
        let result = match name {
            "chatgpt_status" => route.handle_status(&args),
            "chatgpt_chats" => route.handle_chats(&args),
            "chatgpt_projects" => route.handle_projects(&args),
            "chatgpt_send" => route.handle_send(&args),
            "chatgpt_catalog" => route.handle_catalog(&args),
            "chatgpt_call" => route.handle_call(&args),
            _ => fail(
                "termux_chatgpt_tool_unknown",
                format!("unknown tool '{name}'"),
            ),
        };
        // Fail closed: only explicit non-error terminal/active states clear `isError`.
        let is_error = !matches!(
            result.get("state").and_then(Value::as_str),
            Some("ok" | "settled" | "in_progress" | "stopped" | "ready" | "busy")
        );
        (result, is_error)
    }
}

fn print_help() {
    println!(
        "termux-chatgpt-mcp {} — stateless @TermuxChatGPT MCP stdio bridge\n\n\
         Usage:\n\
         \x20 termux-chatgpt-mcp                   Run MCP stdio JSON-RPC 2.0 server\n\
         \x20 termux-chatgpt-mcp --describe-tools  Print static tools/list JSON and exit\n\
         \x20 termux-chatgpt-mcp --version         Print version and exit\n\
         \x20 termux-chatgpt-mcp --help            Show this help\n\n\
         Environment:\n\
         \x20 CHATGPT_PROVIDER_URL         Loopback provider URL (default http://127.0.0.1:4319)\n\
         \x20 CHATGPT_PROVIDER_TOKEN_FILE  Path to 0600 control.token (default ~/.local/state/codex/providers/chatgpt/control.token)\n\
         \x20 TERMUX_CHATGPT_RECEIPT_DIR   Private call_id receipt directory",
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
            println!("termux-chatgpt-mcp {}", env!("CARGO_PKG_VERSION"));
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
            let server = TermuxChatGptServer::new();
            if let Err(err) = serve_unix_http(server, std::path::Path::new(&args[1]), 10) {
                eprintln!("termux-chatgpt-mcp: unix http loop error: {err}");
                std::process::exit(1);
            }
            return;
        }
        Some(other) => {
            eprintln!("termux-chatgpt-mcp: unknown argument '{other}' (try --help)");
            std::process::exit(2);
        }
    }

    let server = TermuxChatGptServer::new();
    if let Err(err) = serve_concurrent_stdio(server) {
        eprintln!("termux-chatgpt-mcp: stdio loop error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mcp_kit::handle_message;
    use std::collections::HashSet;

    #[test]
    fn exposes_exactly_six_static_tools_with_uniform_annotations_and_disjoint_extensions() {
        let mut srv = TermuxChatGptServer::new();
        let list_resp = handle_message(
            &mut srv,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
        )
        .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 6);

        let mut static_names = HashSet::new();
        for t in tools {
            let name = t["name"].as_str().unwrap();
            static_names.insert(name.to_owned());
            let effect = name == "chatgpt_send";
            assert_eq!(t["annotations"]["readOnlyHint"], !effect);
            assert_eq!(t["annotations"]["destructiveHint"], effect);
            assert_eq!(t["annotations"]["openWorldHint"], effect);
            if name == "chatgpt_call" || effect {
                assert_eq!(t["annotations"]["idempotentHint"], false);
            } else {
                assert_eq!(t["annotations"]["idempotentHint"], true);
            }
        }
        assert_eq!(
            static_names,
            STATIC_TOOL_NAMES
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<HashSet<_>>()
        );

        let (cat, is_err) = srv.call_tool("chatgpt_catalog", &json!({}));
        assert!(!is_err);
        let actions = cat["actions"].as_array().unwrap();
        assert_eq!(actions.len(), 5);
        for a in actions {
            let act_name = a["action"].as_str().unwrap();
            assert!(!static_names.contains(act_name));
            assert!(a["inputSchema"].is_object());
        }
    }

    #[test]
    fn absent_or_invalid_original_does_not_fall_through_to_provider() {
        let root = std::env::temp_dir().join(format!("cg-w2-miss-{}", std::process::id()));
        let mut srv = TermuxChatGptServer::new();
        srv.receipt_root = Some(root.clone());
        for action in ["observe", "stop"] {
            let result = srv.handle_send(&json!({"action":action,"call_id":"missing"}));
            assert_eq!(result, mcp_kit::recovery_missing());
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        srv.provider_url = Some("http://127.0.0.1:1".to_owned());
        let store = srv.open_receipt_store().unwrap();
        let ReceiptClaim::Acquired(_) = store.claim_scoped("malformed", "fp", "default:fixture")
        else {
            panic!("fixture claim failed");
        };
        let path = store.receipt_path("malformed");
        let current: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for field in ["scope", "claim_nonce"] {
            let mut malformed = current.clone();
            malformed.as_object_mut().unwrap().remove(field);
            let bytes = serde_json::to_vec(&malformed).unwrap();
            std::fs::write(&path, &bytes).unwrap();
            for action in ["send", "observe", "stop"] {
                let mut request = json!({"action": action, "call_id": "malformed"});
                if action == "send" {
                    request["prompt"] = json!("fixture");
                }
                let result = srv.handle_send(&request);
                assert_eq!(result["state"], "delivery_unknown", "{action}: {result}");
                assert_eq!(result["error"], "receipt_invalid", "{action}: {result}");
                assert_eq!(std::fs::read(&path).unwrap(), bytes);
            }
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn strict_validation_self_corrects_and_stopped_provider_status_is_graceful() {
        let mut srv = TermuxChatGptServer::new();
        srv.provider_url = Some("http://127.0.0.1:1".to_owned());

        // Unknown extension action returns available_actions
        let (unk, is_err) = srv.call_tool("chatgpt_call", &json!({"action": "shell_exec"}));
        assert!(is_err);
        assert_eq!(unk["error"], "unknown_extension_action");
        assert!(unk["available_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("project_create")));

        // Invalid extension payload returns exact expected_schema
        let (bad, is_err) = srv.call_tool(
            "chatgpt_call",
            &json!({"action": "chat_rename", "arguments": {"chat_id": "bad/id", "title": "x"}}),
        );
        assert!(is_err);
        assert_eq!(bad["error"], "chat_id_invalid");
        assert_eq!(
            bad["expected_schema"]["required"],
            json!(["chat_id", "title"])
        );

        // Non-loopback URL rejected fail-closed without external DNS
        srv.provider_url = Some("http://example.com:4319".to_owned());
        let (non_lb, is_err) = srv.call_tool("chatgpt_status", &json!({}));
        assert!(is_err);
        assert_eq!(non_lb["error"], "chatgpt_provider_non_loopback_rejected");

        // Traversal IDs ('.', '..', control chars, whitespace) rejected fail-closed
        for bad_id in [".", "..", "a\tb", "a b", "x\x1by"] {
            let (_, is_err) = srv.call_tool(
                "chatgpt_projects",
                &json!({"action": "read", "project_id": bad_id}),
            );
            assert!(is_err, "project_id={bad_id:?} must be rejected");
        }

        // Specifying both chat_id and project_id on send must be rejected
        let (both, is_err) = srv.call_tool(
            "chatgpt_send",
            &json!({"action": "send", "call_id": "c1", "chat_id": "ch1", "project_id": "p1", "prompt": "hi"}),
        );
        assert!(is_err);
        assert_eq!(both["error"], "invalid_arguments");

        // Null `arguments` on zero-arg tools and chatgpt_call accepted cleanly
        let null_resp = handle_message(
            &mut srv,
            &json!({"jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": {"name": "chatgpt_catalog", "arguments": null}}),
        )
        .unwrap();
        assert_eq!(null_resp["result"]["isError"], false);
    }
}
