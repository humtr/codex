use crate::{
    check_allowed_keys, optional_bool, optional_bounded_u64, optional_nonempty_str, url_encode,
    validate_safe_id, TermuxChatGptServer, CONTROL_READ_TIMEOUT, CONTROL_RESTART_TIMEOUT,
};
use mcp_kit::ExtensionSpec;
use serde_json::{json, Map, Value};
use std::time::Duration;

const CONTROL_CONNECTOR_TIMEOUT: Duration = Duration::from_secs(95);

fn opt_str_allow_empty<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    max_len: usize,
) -> Result<Option<&'a str>, String> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) if s.len() <= max_len && !s.contains('\0') => Ok(Some(s)),
            _ => Err(format!("'{key}' must be a string <= {max_len} bytes")),
        },
    }
}

fn build_query(pairs: &[(&str, Option<String>)]) -> String {
    let mut parts = Vec::new();
    for (k, v) in pairs {
        if let Some(val) = v {
            parts.push(format!("{k}={}", url_encode(val)));
        }
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

pub(crate) fn extension_specs() -> Vec<ExtensionSpec> {
    vec![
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
        ExtensionSpec::new(
            "connectors_list",
            "List ChatGPT MCP connectors, active links, and tunnels registered on the AppHost account.",
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "sku": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "include_details": { "type": "boolean" },
                    "tunnel_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "tunnel_only": { "type": "boolean" },
                    "include_actions": { "type": "boolean" }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "connector_register",
            "Register or idempotently link a no-auth ChatGPT MCP connector for a tunnel_id and optionally refresh and probe its tool catalog.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "minLength": 1, "maxLength": 120 },
                    "tunnel_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "description": { "type": "string", "maxLength": 500 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "sku": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "refresh": { "type": "boolean" }
                },
                "required": ["name", "tunnel_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "connector_refresh",
            "Refresh an existing ChatGPT MCP connector's tool catalog, invalidate renderer query caches, and probe live MCP schema agreement.",
            json!({
                "type": "object",
                "properties": {
                    "connector_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "sku": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "link_if_missing": { "type": "boolean" }
                },
                "required": ["connector_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "connector_delete",
            "Delete a ChatGPT MCP connector completely, or unlink it without deleting when unlink_only is true.",
            json!({
                "type": "object",
                "properties": {
                    "connector_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "unlink_only": { "type": "boolean" },
                    "link_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "sku": { "type": "string", "minLength": 1, "maxLength": 64 }
                },
                "required": ["connector_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "connector_update",
            "Update a ChatGPT MCP connector's name, description, or link privacy control.",
            json!({
                "type": "object",
                "properties": {
                    "connector_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "name": { "type": "string", "minLength": 1, "maxLength": 120 },
                    "description": { "type": "string", "maxLength": 500 },
                    "apps_privacy_control": {},
                    "link_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "sku": { "type": "string", "minLength": 1, "maxLength": 64 }
                },
                "required": ["connector_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "connector_actions",
            "Discover and inspect the actions currently exposed by a ChatGPT MCP connector.",
            json!({
                "type": "object",
                "properties": {
                    "connector_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "link_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "sku": { "type": "string", "minLength": 1, "maxLength": 64 }
                },
                "required": ["connector_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "chat_search",
            "Search ChatGPT conversations by query text.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 }
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "chat_update",
            "Update a conversation's archived state, starred state, or project assignment (pass null project_id to unassign).",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "archived": { "type": "boolean" },
                    "starred": { "type": "boolean" },
                    "project_id": { "type": ["string", "null"], "minLength": 1, "maxLength": 128 },
                    "expected_project_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["chat_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "chat_delete",
            "Delete a ChatGPT conversation (optionally removing generated/uploaded artifacts).",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "delete_artifacts": { "type": "boolean" }
                },
                "required": ["chat_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "chat_branch",
            "Create a branched copy of a conversation starting from a specific message_id.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "message_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["chat_id", "message_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "chat_files",
            "List file metadata attached to a conversation (signed URLs omitted).",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["chat_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "chat_lock",
            "Lock or permanently unlock a conversation.",
            json!({
                "type": "object",
                "properties": {
                    "chat_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "locked": { "type": "boolean" }
                },
                "required": ["chat_id", "locked"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "project_update",
            "Update an existing ChatGPT Project's name, instructions, emoji, theme, or memory_scope.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "name": { "type": "string", "minLength": 1, "maxLength": 120 },
                    "instructions": { "type": "string", "maxLength": 16384 },
                    "emoji": { "type": "string", "maxLength": 32 },
                    "theme": { "type": "string", "maxLength": 64 },
                    "memory_scope": { "type": "string", "maxLength": 64 }
                },
                "required": ["project_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "project_delete",
            "Delete a ChatGPT Project.",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["project_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "project_memberships",
            "Look up project IDs for a batch of conversation IDs.",
            json!({
                "type": "object",
                "properties": {
                    "chat_ids": {
                        "type": "array",
                        "items": { "type": "string", "minLength": 1, "maxLength": 128 },
                        "minItems": 1,
                        "maxItems": 100
                    }
                },
                "required": ["chat_ids"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "project_files",
            "List file metadata attached to a ChatGPT Project (signed URLs omitted).",
            json!({
                "type": "object",
                "properties": {
                    "project_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["project_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "dot_primary",
            "Inspect the primary Dot profile and selection state for the authenticated ChatGPT account.",
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "dot_get",
            "Inspect a specific Dot by dot_id, optionally including environment status, computers, and root thread.",
            json!({
                "type": "object",
                "properties": {
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "include_status": { "type": "boolean" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["dot_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "dot_threads",
            "List threads and root thread ID associated with a Dot.",
            json!({
                "type": "object",
                "properties": {
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["dot_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "dot_activity",
            "List Dot activity topics, or inspect items inside a specific topic_id.",
            json!({
                "type": "object",
                "properties": {
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "topic_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["dot_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "dot_runtime",
            "Control a Dot's runtime/environment: wake, pause, or resume.",
            json!({
                "type": "object",
                "properties": {
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "action": { "type": "string", "enum": ["wake", "pause", "resume"] },
                    "clear_safety_flag": { "type": "boolean" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["dot_id", "action"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "dot_start_thread",
            "Start a thread for a prepared Dot.",
            json!({
                "type": "object",
                "properties": {
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["dot_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "dot_dm",
            "Open or resolve a Dot DM room, and optionally send an initial message.",
            json!({
                "type": "object",
                "properties": {
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "text": { "type": "string", "minLength": 1, "maxLength": 32768 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["dot_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "dot_room_messages",
            "List messages in a Dot messaging room (action=list) or post a text message (action=send).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "send"] },
                    "room_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "text": { "type": "string", "minLength": 1, "maxLength": 32768 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "before": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "after": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["action", "room_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "dot_automations",
            "List, create, toggle (set_status), or remove scheduled automations attached to a Dot.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "create", "set_status", "remove"] },
                    "dot_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "automation_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "title": { "type": "string", "minLength": 1, "maxLength": 120 },
                    "prompt": { "type": "string", "minLength": 1, "maxLength": 16384 },
                    "schedule": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "timezone": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "is_enabled": { "type": "boolean" },
                    "notifications_enabled": { "type": "boolean" },
                    "email_enabled": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["action", "dot_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "memories_list",
            "List saved ChatGPT memories for the authenticated account.",
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "memory_manage",
            "Delete a saved memory (action=delete) or update its status (action=set_status).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["delete", "set_status"] },
                    "memory_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "status": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["action", "memory_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "instructions_get",
            "Read the account's ChatGPT custom instructions (user_system_messages).",
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "instructions_update",
            "Update the account's ChatGPT custom instructions (user_system_messages).",
            json!({
                "type": "object",
                "properties": {
                    "about_user_message": { "type": "string", "maxLength": 8192 },
                    "about_model_message": { "type": "string", "maxLength": 8192 },
                    "name_user_message": { "type": "string", "maxLength": 8192 },
                    "role_user_message": { "type": "string", "maxLength": 8192 },
                    "traits_model_message": { "type": "string", "maxLength": 8192 },
                    "other_user_message": { "type": "string", "maxLength": 8192 },
                    "enabled": { "type": "boolean" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "automations_list",
            "List ChatGPT scheduled automations/tasks.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "filter": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "automation_manage",
            "Save, toggle (set_status), or remove a ChatGPT scheduled automation.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["save", "set_status", "remove"] },
                    "automation_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "title": { "type": "string", "minLength": 1, "maxLength": 120 },
                    "prompt": { "type": "string", "minLength": 1, "maxLength": 16384 },
                    "schedule": { "type": "string", "minLength": 1, "maxLength": 256 },
                    "is_enabled": { "type": "boolean" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "settings_get",
            "Read ChatGPT user settings (tokens and secrets stripped).",
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "settings_model",
            "Update the last-used ChatGPT model slug and optional thinking effort.",
            json!({
                "type": "object",
                "properties": {
                    "model_slug": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "thinking_effort": { "type": "string", "minLength": 1, "maxLength": 64 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["model_slug"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_list",
            "Browse directories and files in the ChatGPT Files Library (signed URLs omitted).",
            json!({
                "type": "object",
                "properties": {
                    "parent_directory_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "include_files": { "type": "boolean" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_recents",
            "List recently accessed items in the ChatGPT Files Library.",
            json!({
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_search",
            "Search items in the ChatGPT Files Library (native or shared).",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "maxLength": 256 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "shared_only": { "type": "boolean" },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_get",
            "Read metadata for a ChatGPT Files Library file by file_id (signed URLs omitted).",
            json!({
                "type": "object",
                "properties": {
                    "file_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["file_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_storage",
            "Inspect ChatGPT Files Library storage usage.",
            json!({
                "type": "object",
                "properties": {
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_mkdir",
            "Create a directory in the ChatGPT Files Library.",
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "parent_directory_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["name"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "library_write_inline",
            "Create an inline text or markdown document in the ChatGPT Files Library.",
            json!({
                "type": "object",
                "properties": {
                    "file_name": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "content": { "type": "string", "maxLength": 131072 },
                    "directory_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "create_key": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["file_name", "content"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "library_rename",
            "Rename a file or directory in the ChatGPT Files Library.",
            json!({
                "type": "object",
                "properties": {
                    "item_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "kind": { "type": "string", "enum": ["file", "directory"] },
                    "name": { "type": "string", "minLength": 1, "maxLength": 200 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["item_id", "kind", "name"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_move",
            "Move a file to another directory (or root when directory_id is omitted) in the ChatGPT Files Library.",
            json!({
                "type": "object",
                "properties": {
                    "file_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "directory_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["file_id"],
                "additionalProperties": false
            }),
            true,
        ),
        ExtensionSpec::new(
            "library_trash_restore",
            "Move a library file/directory to trash (action=trash) or restore a trashed file (action=restore).",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["trash", "restore"] },
                    "item_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "kind": { "type": "string", "enum": ["file", "directory"] },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["action", "item_id"],
                "additionalProperties": false
            }),
            false,
        ),
        ExtensionSpec::new(
            "library_favorites",
            "List, add, or remove favorite items in the ChatGPT Files Library.",
            json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "add", "remove"] },
                    "file_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "favorite_id": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                    "cursor": { "type": "string", "minLength": 1, "maxLength": 4096 },
                    "account_id": { "type": "string", "minLength": 1, "maxLength": 128 }
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            false,
        ),
    ]
}

impl TermuxChatGptServer {
    pub(crate) fn dispatch_extension(&self, action: &str, act_args: &Map<String, Value>) -> Value {
        let invalid = |code: &str| self.registry.validation_error(action, code);
        match action {
            "project_create" => {
                if check_allowed_keys(act_args, &["name", "instructions"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(name)) = optional_nonempty_str(act_args, "name", 120) else {
                    return invalid("name_invalid");
                };
                let Ok(instructions) = opt_str_allow_empty(act_args, "instructions", 16_384) else {
                    return invalid("instructions_invalid");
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
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return invalid("chat_id_invalid");
                };
                let Ok(Some(title)) = optional_nonempty_str(act_args, "title", 200) else {
                    return invalid("title_invalid");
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
                    return invalid("unsupported_argument_key");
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
                    return invalid("unsupported_argument_key");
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
                    return invalid("unsupported_argument_key");
                }
                self.finish_control(self.control_call(
                    "POST",
                    "/control/host/restart",
                    Some(&json!({})),
                    CONTROL_RESTART_TIMEOUT,
                ))
            }
            "connectors_list" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "account_id",
                        "sku",
                        "include_details",
                        "tunnel_id",
                        "tunnel_only",
                        "include_actions",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(sku) = optional_nonempty_str(act_args, "sku", 64) else {
                    return invalid("sku_invalid");
                };
                let Ok(include_details) = optional_bool(act_args, "include_details") else {
                    return invalid("include_details_invalid");
                };
                let Ok(tunnel_id) = validate_safe_id(act_args, "tunnel_id", false) else {
                    return invalid("tunnel_id_invalid");
                };
                let Ok(tunnel_only) = optional_bool(act_args, "tunnel_only") else {
                    return invalid("tunnel_only_invalid");
                };
                let Ok(include_actions) = optional_bool(act_args, "include_actions") else {
                    return invalid("include_actions_invalid");
                };
                let q = build_query(&[
                    ("account_id", account_id.map(ToOwned::to_owned)),
                    ("sku", sku.map(ToOwned::to_owned)),
                    ("include_details", include_details.map(|b| b.to_string())),
                    ("tunnel_id", tunnel_id.map(ToOwned::to_owned)),
                    ("tunnel_only", tunnel_only.map(|b| b.to_string())),
                    ("include_actions", include_actions.map(|b| b.to_string())),
                ]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/connectors{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "connector_register" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "name",
                        "tunnel_id",
                        "description",
                        "account_id",
                        "sku",
                        "refresh",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(name)) = optional_nonempty_str(act_args, "name", 120) else {
                    return invalid("name_invalid");
                };
                let Ok(Some(tunnel_id)) = validate_safe_id(act_args, "tunnel_id", true) else {
                    return invalid("tunnel_id_invalid");
                };
                let Ok(description) = opt_str_allow_empty(act_args, "description", 500) else {
                    return invalid("description_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(sku) = optional_nonempty_str(act_args, "sku", 64) else {
                    return invalid("sku_invalid");
                };
                let Ok(refresh) = optional_bool(act_args, "refresh") else {
                    return invalid("refresh_invalid");
                };
                let body = json!({
                    "name": name.trim(),
                    "tunnel_id": tunnel_id,
                    "description": description,
                    "account_id": account_id,
                    "sku": sku,
                    "refresh": refresh,
                });
                self.finish_control(self.control_call(
                    "POST",
                    "/control/connectors",
                    Some(&body),
                    CONTROL_CONNECTOR_TIMEOUT,
                ))
            }
            "connector_refresh" => {
                if check_allowed_keys(
                    act_args,
                    &["connector_id", "account_id", "sku", "link_if_missing"],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(cid)) = validate_safe_id(act_args, "connector_id", true) else {
                    return invalid("connector_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(sku) = optional_nonempty_str(act_args, "sku", 64) else {
                    return invalid("sku_invalid");
                };
                let Ok(link_if_missing) = optional_bool(act_args, "link_if_missing") else {
                    return invalid("link_if_missing_invalid");
                };
                let path = format!("/control/connectors/{}/refresh", url_encode(cid));
                let body = json!({
                    "account_id": account_id,
                    "sku": sku,
                    "link_if_missing": link_if_missing,
                });
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&body),
                    CONTROL_CONNECTOR_TIMEOUT,
                ))
            }
            "connector_delete" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "connector_id",
                        "unlink_only",
                        "link_id",
                        "account_id",
                        "sku",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(cid)) = validate_safe_id(act_args, "connector_id", true) else {
                    return invalid("connector_id_invalid");
                };
                let Ok(unlink_only) = optional_bool(act_args, "unlink_only") else {
                    return invalid("unlink_only_invalid");
                };
                let Ok(link_id) = validate_safe_id(act_args, "link_id", false) else {
                    return invalid("link_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(sku) = optional_nonempty_str(act_args, "sku", 64) else {
                    return invalid("sku_invalid");
                };
                let q = build_query(&[
                    ("unlink_only", unlink_only.map(|b| b.to_string())),
                    ("link_id", link_id.map(ToOwned::to_owned)),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                    ("sku", sku.map(ToOwned::to_owned)),
                ]);
                let path = format!("/control/connectors/{}{q}", url_encode(cid));
                self.finish_control(self.control_call("DELETE", &path, None, CONTROL_READ_TIMEOUT))
            }
            "connector_update" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "connector_id",
                        "name",
                        "description",
                        "apps_privacy_control",
                        "link_id",
                        "account_id",
                        "sku",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(cid)) = validate_safe_id(act_args, "connector_id", true) else {
                    return invalid("connector_id_invalid");
                };
                let Ok(name) = optional_nonempty_str(act_args, "name", 120) else {
                    return invalid("name_invalid");
                };
                let Ok(description) = opt_str_allow_empty(act_args, "description", 500) else {
                    return invalid("description_invalid");
                };
                let Ok(link_id) = validate_safe_id(act_args, "link_id", false) else {
                    return invalid("link_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(sku) = optional_nonempty_str(act_args, "sku", 64) else {
                    return invalid("sku_invalid");
                };
                let privacy = act_args.get("apps_privacy_control").cloned();
                if name.is_none() && description.is_none() && privacy.is_none() {
                    return invalid("update_field_required");
                }
                let path = format!("/control/connectors/{}", url_encode(cid));
                let body = json!({
                    "name": name,
                    "description": description,
                    "apps_privacy_control": privacy,
                    "link_id": link_id,
                    "account_id": account_id,
                    "sku": sku,
                });
                self.finish_control(self.control_call(
                    "PATCH",
                    &path,
                    Some(&body),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "connector_actions" => {
                if check_allowed_keys(act_args, &["connector_id", "link_id", "account_id", "sku"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(cid)) = validate_safe_id(act_args, "connector_id", true) else {
                    return invalid("connector_id_invalid");
                };
                let Ok(link_id) = validate_safe_id(act_args, "link_id", false) else {
                    return invalid("link_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(sku) = optional_nonempty_str(act_args, "sku", 64) else {
                    return invalid("sku_invalid");
                };
                let q = build_query(&[
                    ("link_id", link_id.map(ToOwned::to_owned)),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                    ("sku", sku.map(ToOwned::to_owned)),
                ]);
                let path = format!("/control/connectors/{}/actions{q}", url_encode(cid));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "chat_search" => {
                if check_allowed_keys(act_args, &["query", "cursor"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(query)) = optional_nonempty_str(act_args, "query", 256) else {
                    return invalid("query_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let q = build_query(&[
                    ("query", Some(query.trim().to_owned())),
                    ("cursor", cursor.map(ToOwned::to_owned)),
                ]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/chats/search{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "chat_update" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "chat_id",
                        "archived",
                        "starred",
                        "project_id",
                        "expected_project_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return invalid("chat_id_invalid");
                };
                let Ok(archived) = optional_bool(act_args, "archived") else {
                    return invalid("archived_invalid");
                };
                let Ok(starred) = optional_bool(act_args, "starred") else {
                    return invalid("starred_invalid");
                };
                let Ok(expected_project_id) =
                    validate_safe_id(act_args, "expected_project_id", false)
                else {
                    return invalid("expected_project_id_invalid");
                };
                let mut body = Map::new();
                if let Some(a) = archived {
                    body.insert("archived".into(), json!(a));
                }
                if let Some(s) = starred {
                    body.insert("starred".into(), json!(s));
                }
                if let Some(pv) = act_args.get("project_id") {
                    if pv.is_null() {
                        body.insert("project_id".into(), Value::Null);
                    } else if let Ok(Some(pid)) = validate_safe_id(act_args, "project_id", true) {
                        body.insert("project_id".into(), json!(pid));
                    } else {
                        return invalid("project_id_invalid");
                    }
                }
                if let Some(ep) = expected_project_id {
                    body.insert("expected_project_id".into(), json!(ep));
                }
                if !body.contains_key("archived")
                    && !body.contains_key("starred")
                    && !body.contains_key("project_id")
                {
                    return invalid("update_field_required");
                }
                let path = format!("/control/chats/{}", url_encode(chat_id));
                self.finish_control(self.control_call(
                    "PATCH",
                    &path,
                    Some(&Value::Object(body)),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "chat_delete" => {
                if check_allowed_keys(act_args, &["chat_id", "delete_artifacts"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return invalid("chat_id_invalid");
                };
                let Ok(delete_artifacts) = optional_bool(act_args, "delete_artifacts") else {
                    return invalid("delete_artifacts_invalid");
                };
                let q =
                    build_query(&[("delete_artifacts", delete_artifacts.map(|b| b.to_string()))]);
                let path = format!("/control/chats/{}{q}", url_encode(chat_id));
                self.finish_control(self.control_call("DELETE", &path, None, CONTROL_READ_TIMEOUT))
            }
            "chat_branch" => {
                if check_allowed_keys(act_args, &["chat_id", "message_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return invalid("chat_id_invalid");
                };
                let Ok(Some(message_id)) = validate_safe_id(act_args, "message_id", true) else {
                    return invalid("message_id_invalid");
                };
                let path = format!("/control/chats/{}/branch", url_encode(chat_id));
                let body = json!({ "message_id": message_id });
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&body),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "chat_files" => {
                if check_allowed_keys(act_args, &["chat_id", "limit", "cursor", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return invalid("chat_id_invalid");
                };
                let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 200) else {
                    return invalid("limit_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    ("limit", limit.map(|n| n.to_string())),
                    ("cursor", cursor.map(ToOwned::to_owned)),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                let path = format!("/control/chats/{}/files{q}", url_encode(chat_id));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "chat_lock" => {
                if check_allowed_keys(act_args, &["chat_id", "locked"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(chat_id)) = validate_safe_id(act_args, "chat_id", true) else {
                    return invalid("chat_id_invalid");
                };
                let Ok(Some(locked)) = optional_bool(act_args, "locked") else {
                    return invalid("locked_invalid");
                };
                let path = format!("/control/chats/{}/lock", url_encode(chat_id));
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&json!({ "locked": locked })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "project_update" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "project_id",
                        "name",
                        "instructions",
                        "emoji",
                        "theme",
                        "memory_scope",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(pid)) = validate_safe_id(act_args, "project_id", true) else {
                    return invalid("project_id_invalid");
                };
                let Ok(name) = optional_nonempty_str(act_args, "name", 120) else {
                    return invalid("name_invalid");
                };
                let Ok(instructions) = opt_str_allow_empty(act_args, "instructions", 16_384) else {
                    return invalid("instructions_invalid");
                };
                let Ok(emoji) = opt_str_allow_empty(act_args, "emoji", 32) else {
                    return invalid("emoji_invalid");
                };
                let Ok(theme) = opt_str_allow_empty(act_args, "theme", 64) else {
                    return invalid("theme_invalid");
                };
                let Ok(memory_scope) = opt_str_allow_empty(act_args, "memory_scope", 64) else {
                    return invalid("memory_scope_invalid");
                };
                if name.is_none()
                    && instructions.is_none()
                    && emoji.is_none()
                    && theme.is_none()
                    && memory_scope.is_none()
                {
                    return invalid("update_field_required");
                }
                let path = format!("/control/projects/{}", url_encode(pid));
                let body = json!({
                    "name": name,
                    "instructions": instructions,
                    "emoji": emoji,
                    "theme": theme,
                    "memory_scope": memory_scope,
                });
                self.finish_control(self.control_call(
                    "PATCH",
                    &path,
                    Some(&body),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "project_delete" => {
                if check_allowed_keys(act_args, &["project_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(pid)) = validate_safe_id(act_args, "project_id", true) else {
                    return invalid("project_id_invalid");
                };
                let path = format!("/control/projects/{}", url_encode(pid));
                self.finish_control(self.control_call("DELETE", &path, None, CONTROL_READ_TIMEOUT))
            }
            "project_memberships" => {
                if check_allowed_keys(act_args, &["chat_ids"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Some(arr) = act_args.get("chat_ids").and_then(Value::as_array) else {
                    return invalid("chat_ids_invalid");
                };
                if arr.is_empty() || arr.len() > 100 {
                    return invalid("chat_ids_invalid");
                }
                let mut ids = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return invalid("chat_ids_invalid");
                    };
                    if s.is_empty()
                        || s.len() > 128
                        || s.chars().any(|c| {
                            c.is_control()
                                || c.is_whitespace()
                                || matches!(c, '/' | '\\' | '?' | '#')
                        })
                    {
                        return invalid("chat_ids_invalid");
                    }
                    ids.push(s);
                }
                self.finish_control(self.control_call(
                    "POST",
                    "/control/projects/memberships",
                    Some(&json!({ "chat_ids": ids })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "project_files" => {
                if check_allowed_keys(act_args, &["project_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(pid)) = validate_safe_id(act_args, "project_id", true) else {
                    return invalid("project_id_invalid");
                };
                let path = format!("/control/projects/{}/files", url_encode(pid));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "dot_primary" => {
                if check_allowed_keys(act_args, &["account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/dots/primary{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "dot_get" => {
                if check_allowed_keys(act_args, &["dot_id", "include_status", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Ok(include_status) = optional_bool(act_args, "include_status") else {
                    return invalid("include_status_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    ("include_status", include_status.map(|b| b.to_string())),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                let path = format!("/control/dots/{}{q}", url_encode(dot_id));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "dot_threads" => {
                if check_allowed_keys(act_args, &["dot_id", "limit", "cursor", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                    return invalid("limit_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    ("limit", limit.map(|n| n.to_string())),
                    ("cursor", cursor.map(ToOwned::to_owned)),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                let path = format!("/control/dots/{}/threads{q}", url_encode(dot_id));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "dot_activity" => {
                if check_allowed_keys(
                    act_args,
                    &["dot_id", "topic_id", "limit", "cursor", "account_id"],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Ok(topic_id) = validate_safe_id(act_args, "topic_id", false) else {
                    return invalid("topic_id_invalid");
                };
                let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                    return invalid("limit_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    ("topic_id", topic_id.map(ToOwned::to_owned)),
                    ("limit", limit.map(|n| n.to_string())),
                    ("cursor", cursor.map(ToOwned::to_owned)),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                let path = format!("/control/dots/{}/activity{q}", url_encode(dot_id));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "dot_runtime" => {
                if check_allowed_keys(
                    act_args,
                    &["dot_id", "action", "clear_safety_flag", "account_id"],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Some(op) = act_args
                    .get("action")
                    .and_then(Value::as_str)
                    .filter(|s| matches!(*s, "wake" | "pause" | "resume"))
                else {
                    return invalid("action_invalid");
                };
                let Ok(clear_safety_flag) = optional_bool(act_args, "clear_safety_flag") else {
                    return invalid("clear_safety_flag_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let path = format!("/control/dots/{}/runtime", url_encode(dot_id));
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&json!({
                        "action": op,
                        "clear_safety_flag": clear_safety_flag,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "dot_start_thread" => {
                if check_allowed_keys(act_args, &["dot_id", "account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let path = format!("/control/dots/{}/thread", url_encode(dot_id));
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&json!({ "account_id": account_id })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "dot_dm" => {
                if check_allowed_keys(act_args, &["dot_id", "text", "account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Ok(text) = optional_nonempty_str(act_args, "text", 32_768) else {
                    return invalid("text_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let path = format!("/control/dots/{}/dm", url_encode(dot_id));
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&json!({ "text": text, "account_id": account_id })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "dot_room_messages" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "action",
                        "room_id",
                        "text",
                        "limit",
                        "before",
                        "after",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Some(op) = act_args.get("action").and_then(Value::as_str) else {
                    return invalid("action_invalid");
                };
                let Ok(Some(room_id)) = validate_safe_id(act_args, "room_id", true) else {
                    return invalid("room_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                match op {
                    "list" => {
                        let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                            return invalid("limit_invalid");
                        };
                        let Ok(before) = validate_safe_id(act_args, "before", false) else {
                            return invalid("before_invalid");
                        };
                        let Ok(after) = validate_safe_id(act_args, "after", false) else {
                            return invalid("after_invalid");
                        };
                        let q = build_query(&[
                            ("limit", limit.map(|n| n.to_string())),
                            ("before", before.map(ToOwned::to_owned)),
                            ("after", after.map(ToOwned::to_owned)),
                            ("account_id", account_id.map(ToOwned::to_owned)),
                        ]);
                        let path =
                            format!("/control/dots/rooms/{}/messages{q}", url_encode(room_id));
                        self.finish_control(self.control_call(
                            "GET",
                            &path,
                            None,
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    "send" => {
                        let Ok(Some(text)) = optional_nonempty_str(act_args, "text", 32_768) else {
                            return invalid("text_invalid");
                        };
                        let path = format!("/control/dots/rooms/{}/messages", url_encode(room_id));
                        self.finish_control(self.control_call(
                            "POST",
                            &path,
                            Some(&json!({ "text": text, "account_id": account_id })),
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    _ => invalid("action_invalid"),
                }
            }
            "dot_automations" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "action",
                        "dot_id",
                        "automation_id",
                        "title",
                        "prompt",
                        "schedule",
                        "timezone",
                        "is_enabled",
                        "notifications_enabled",
                        "email_enabled",
                        "limit",
                        "cursor",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Some(op) = act_args.get("action").and_then(Value::as_str) else {
                    return invalid("action_invalid");
                };
                let Ok(Some(dot_id)) = validate_safe_id(act_args, "dot_id", true) else {
                    return invalid("dot_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                if op == "list" {
                    let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                        return invalid("limit_invalid");
                    };
                    let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                        return invalid("cursor_invalid");
                    };
                    let q = build_query(&[
                        ("limit", limit.map(|n| n.to_string())),
                        ("cursor", cursor.map(ToOwned::to_owned)),
                        ("account_id", account_id.map(ToOwned::to_owned)),
                    ]);
                    let path = format!("/control/dots/{}/automations{q}", url_encode(dot_id));
                    return self.finish_control(self.control_call(
                        "GET",
                        &path,
                        None,
                        CONTROL_READ_TIMEOUT,
                    ));
                }
                if !matches!(op, "create" | "set_status" | "remove") {
                    return invalid("action_invalid");
                }
                let Ok(automation_id) = validate_safe_id(act_args, "automation_id", false) else {
                    return invalid("automation_id_invalid");
                };
                let Ok(title) = optional_nonempty_str(act_args, "title", 120) else {
                    return invalid("title_invalid");
                };
                let Ok(prompt) = optional_nonempty_str(act_args, "prompt", 16_384) else {
                    return invalid("prompt_invalid");
                };
                let Ok(schedule) = optional_nonempty_str(act_args, "schedule", 256) else {
                    return invalid("schedule_invalid");
                };
                let Ok(timezone) = optional_nonempty_str(act_args, "timezone", 64) else {
                    return invalid("timezone_invalid");
                };
                let Ok(is_enabled) = optional_bool(act_args, "is_enabled") else {
                    return invalid("is_enabled_invalid");
                };
                let Ok(notifications_enabled) = optional_bool(act_args, "notifications_enabled")
                else {
                    return invalid("notifications_enabled_invalid");
                };
                let Ok(email_enabled) = optional_bool(act_args, "email_enabled") else {
                    return invalid("email_enabled_invalid");
                };
                let path = format!("/control/dots/{}/automations", url_encode(dot_id));
                self.finish_control(self.control_call(
                    "POST",
                    &path,
                    Some(&json!({
                        "action": op,
                        "automation_id": automation_id,
                        "title": title,
                        "prompt": prompt,
                        "schedule": schedule,
                        "timezone": timezone,
                        "is_enabled": is_enabled,
                        "notifications_enabled": notifications_enabled,
                        "email_enabled": email_enabled,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "memories_list" => {
                if check_allowed_keys(act_args, &["account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/memories{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "memory_manage" => {
                if check_allowed_keys(act_args, &["action", "memory_id", "status", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Some(op) = act_args.get("action").and_then(Value::as_str) else {
                    return invalid("action_invalid");
                };
                let Ok(Some(mid)) = validate_safe_id(act_args, "memory_id", true) else {
                    return invalid("memory_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                match op {
                    "delete" => {
                        let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                        let path = format!("/control/memories/{}{q}", url_encode(mid));
                        self.finish_control(self.control_call(
                            "DELETE",
                            &path,
                            None,
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    "set_status" => {
                        let Ok(Some(status)) = optional_nonempty_str(act_args, "status", 64) else {
                            return invalid("status_invalid");
                        };
                        let path = format!("/control/memories/{}/status", url_encode(mid));
                        self.finish_control(self.control_call(
                            "PATCH",
                            &path,
                            Some(&json!({ "status": status, "account_id": account_id })),
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    _ => invalid("action_invalid"),
                }
            }
            "instructions_get" => {
                if check_allowed_keys(act_args, &["account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/instructions{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "instructions_update" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "about_user_message",
                        "about_model_message",
                        "name_user_message",
                        "role_user_message",
                        "traits_model_message",
                        "other_user_message",
                        "enabled",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let Ok(enabled) = optional_bool(act_args, "enabled") else {
                    return invalid("enabled_invalid");
                };
                let mut body = Map::new();
                if let Some(a) = account_id {
                    body.insert("account_id".into(), json!(a));
                }
                let mut fields = 0;
                if let Some(e) = enabled {
                    body.insert("enabled".into(), json!(e));
                    fields += 1;
                }
                for key in [
                    "about_user_message",
                    "about_model_message",
                    "name_user_message",
                    "role_user_message",
                    "traits_model_message",
                    "other_user_message",
                ] {
                    match opt_str_allow_empty(act_args, key, 8192) {
                        Ok(Some(v)) => {
                            body.insert(key.into(), json!(v));
                            fields += 1;
                        }
                        Ok(None) => {}
                        Err(_) => return invalid("instructions_invalid"),
                    }
                }
                if fields == 0 {
                    return invalid("update_field_required");
                }
                self.finish_control(self.control_call(
                    "PATCH",
                    "/control/instructions",
                    Some(&Value::Object(body)),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "automations_list" => {
                if check_allowed_keys(act_args, &["limit", "cursor", "filter", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                    return invalid("limit_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let Ok(filter) = optional_nonempty_str(act_args, "filter", 64) else {
                    return invalid("filter_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    ("limit", limit.map(|n| n.to_string())),
                    ("cursor", cursor.map(ToOwned::to_owned)),
                    ("filter", filter.map(ToOwned::to_owned)),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/automations{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "automation_manage" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "action",
                        "automation_id",
                        "title",
                        "prompt",
                        "schedule",
                        "is_enabled",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Some(op) = act_args
                    .get("action")
                    .and_then(Value::as_str)
                    .filter(|s| matches!(*s, "save" | "set_status" | "remove"))
                else {
                    return invalid("action_invalid");
                };
                let Ok(automation_id) = validate_safe_id(act_args, "automation_id", false) else {
                    return invalid("automation_id_invalid");
                };
                let Ok(title) = optional_nonempty_str(act_args, "title", 120) else {
                    return invalid("title_invalid");
                };
                let Ok(prompt) = optional_nonempty_str(act_args, "prompt", 16_384) else {
                    return invalid("prompt_invalid");
                };
                let Ok(schedule) = optional_nonempty_str(act_args, "schedule", 256) else {
                    return invalid("schedule_invalid");
                };
                let Ok(is_enabled) = optional_bool(act_args, "is_enabled") else {
                    return invalid("is_enabled_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                self.finish_control(self.control_call(
                    "POST",
                    "/control/automations",
                    Some(&json!({
                        "action": op,
                        "automation_id": automation_id,
                        "title": title,
                        "prompt": prompt,
                        "schedule": schedule,
                        "is_enabled": is_enabled,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "settings_get" => {
                if check_allowed_keys(act_args, &["account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/settings{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "settings_model" => {
                if check_allowed_keys(act_args, &["model_slug", "thinking_effort", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(model_slug)) = validate_safe_id(act_args, "model_slug", true) else {
                    return invalid("model_slug_invalid");
                };
                let Ok(thinking_effort) = optional_nonempty_str(act_args, "thinking_effort", 64)
                else {
                    return invalid("thinking_effort_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                self.finish_control(self.control_call(
                    "PATCH",
                    "/control/settings/model",
                    Some(&json!({
                        "model_slug": model_slug,
                        "thinking_effort": thinking_effort,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_list" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "parent_directory_id",
                        "cursor",
                        "include_files",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(parent_directory_id) =
                    validate_safe_id(act_args, "parent_directory_id", false)
                else {
                    return invalid("parent_directory_id_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let Ok(include_files) = optional_bool(act_args, "include_files") else {
                    return invalid("include_files_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    (
                        "parent_directory_id",
                        parent_directory_id.map(ToOwned::to_owned),
                    ),
                    ("cursor", cursor.map(ToOwned::to_owned)),
                    ("include_files", include_files.map(|b| b.to_string())),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/library/nodes{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_recents" => {
                if check_allowed_keys(act_args, &["limit", "account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                    return invalid("limit_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[
                    ("limit", limit.map(|n| n.to_string())),
                    ("account_id", account_id.map(ToOwned::to_owned)),
                ]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/library/recents{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_search" => {
                if check_allowed_keys(
                    act_args,
                    &["query", "cursor", "limit", "shared_only", "account_id"],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(query) = opt_str_allow_empty(act_args, "query", 256) else {
                    return invalid("query_invalid");
                };
                let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                    return invalid("cursor_invalid");
                };
                let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                    return invalid("limit_invalid");
                };
                let Ok(shared_only) = optional_bool(act_args, "shared_only") else {
                    return invalid("shared_only_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                self.finish_control(self.control_call(
                    "POST",
                    "/control/library/search",
                    Some(&json!({
                        "query": query,
                        "cursor": cursor,
                        "limit": limit,
                        "shared_only": shared_only,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_get" => {
                if check_allowed_keys(act_args, &["file_id", "account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(file_id)) = validate_safe_id(act_args, "file_id", true) else {
                    return invalid("file_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                let path = format!("/control/library/files/{}{q}", url_encode(file_id));
                self.finish_control(self.control_call("GET", &path, None, CONTROL_READ_TIMEOUT))
            }
            "library_storage" => {
                if check_allowed_keys(act_args, &["account_id"]).is_err() {
                    return invalid("unsupported_argument_key");
                }
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                self.finish_control(self.control_call(
                    "GET",
                    &format!("/control/library/storage{q}"),
                    None,
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_mkdir" => {
                if check_allowed_keys(act_args, &["name", "parent_directory_id", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(name)) = optional_nonempty_str(act_args, "name", 200) else {
                    return invalid("name_invalid");
                };
                let Ok(parent_directory_id) =
                    validate_safe_id(act_args, "parent_directory_id", false)
                else {
                    return invalid("parent_directory_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                self.finish_control(self.control_call(
                    "POST",
                    "/control/library/directories",
                    Some(&json!({
                        "name": name.trim(),
                        "parent_directory_id": parent_directory_id,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_write_inline" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "file_name",
                        "content",
                        "directory_id",
                        "create_key",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(file_name)) = optional_nonempty_str(act_args, "file_name", 200) else {
                    return invalid("file_name_invalid");
                };
                let Ok(Some(content)) = opt_str_allow_empty(act_args, "content", 131_072) else {
                    return invalid("content_invalid");
                };
                let Ok(directory_id) = validate_safe_id(act_args, "directory_id", false) else {
                    return invalid("directory_id_invalid");
                };
                let Ok(create_key) = validate_safe_id(act_args, "create_key", false) else {
                    return invalid("create_key_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                self.finish_control(self.control_call(
                    "POST",
                    "/control/library/files/inline",
                    Some(&json!({
                        "file_name": file_name.trim(),
                        "content": content,
                        "directory_id": directory_id,
                        "create_key": create_key,
                        "account_id": account_id,
                    })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_rename" => {
                if check_allowed_keys(act_args, &["item_id", "kind", "name", "account_id"]).is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(item_id)) = validate_safe_id(act_args, "item_id", true) else {
                    return invalid("item_id_invalid");
                };
                let Some(kind) = act_args
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|s| matches!(*s, "file" | "directory"))
                else {
                    return invalid("kind_invalid");
                };
                let Ok(Some(name)) = optional_nonempty_str(act_args, "name", 200) else {
                    return invalid("name_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let path = format!("/control/library/items/{}", url_encode(item_id));
                self.finish_control(self.control_call(
                    "PATCH",
                    &path,
                    Some(&json!({ "kind": kind, "name": name.trim(), "account_id": account_id })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_move" => {
                if check_allowed_keys(act_args, &["file_id", "directory_id", "account_id"]).is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Ok(Some(file_id)) = validate_safe_id(act_args, "file_id", true) else {
                    return invalid("file_id_invalid");
                };
                let Ok(directory_id) = validate_safe_id(act_args, "directory_id", false) else {
                    return invalid("directory_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                let path = format!("/control/library/files/{}/move", url_encode(file_id));
                self.finish_control(self.control_call(
                    "PATCH",
                    &path,
                    Some(&json!({ "directory_id": directory_id, "account_id": account_id })),
                    CONTROL_READ_TIMEOUT,
                ))
            }
            "library_trash_restore" => {
                if check_allowed_keys(act_args, &["action", "item_id", "kind", "account_id"])
                    .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Some(op) = act_args.get("action").and_then(Value::as_str) else {
                    return invalid("action_invalid");
                };
                let Ok(Some(item_id)) = validate_safe_id(act_args, "item_id", true) else {
                    return invalid("item_id_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                match op {
                    "trash" => {
                        let Some(kind) = act_args
                            .get("kind")
                            .and_then(Value::as_str)
                            .filter(|s| matches!(*s, "file" | "directory"))
                        else {
                            return invalid("kind_invalid");
                        };
                        let q = build_query(&[
                            ("kind", Some(kind.to_owned())),
                            ("account_id", account_id.map(ToOwned::to_owned)),
                        ]);
                        let path = format!("/control/library/items/{}{q}", url_encode(item_id));
                        self.finish_control(self.control_call(
                            "DELETE",
                            &path,
                            None,
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    "restore" => {
                        let path =
                            format!("/control/library/files/{}/restore", url_encode(item_id));
                        self.finish_control(self.control_call(
                            "POST",
                            &path,
                            Some(&json!({ "account_id": account_id })),
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    _ => invalid("action_invalid"),
                }
            }
            "library_favorites" => {
                if check_allowed_keys(
                    act_args,
                    &[
                        "action",
                        "file_id",
                        "favorite_id",
                        "limit",
                        "cursor",
                        "account_id",
                    ],
                )
                .is_err()
                {
                    return invalid("unsupported_argument_key");
                }
                let Some(op) = act_args.get("action").and_then(Value::as_str) else {
                    return invalid("action_invalid");
                };
                let Ok(account_id) = validate_safe_id(act_args, "account_id", false) else {
                    return invalid("account_id_invalid");
                };
                match op {
                    "list" => {
                        let Ok(limit) = optional_bounded_u64(act_args, "limit", 1, 100) else {
                            return invalid("limit_invalid");
                        };
                        let Ok(cursor) = optional_nonempty_str(act_args, "cursor", 4096) else {
                            return invalid("cursor_invalid");
                        };
                        let q = build_query(&[
                            ("limit", limit.map(|n| n.to_string())),
                            ("cursor", cursor.map(ToOwned::to_owned)),
                            ("account_id", account_id.map(ToOwned::to_owned)),
                        ]);
                        self.finish_control(self.control_call(
                            "GET",
                            &format!("/control/library/favorites{q}"),
                            None,
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    "add" => {
                        let Ok(Some(file_id)) = validate_safe_id(act_args, "file_id", true) else {
                            return invalid("file_id_invalid");
                        };
                        self.finish_control(self.control_call(
                            "POST",
                            "/control/library/favorites",
                            Some(&json!({ "file_id": file_id, "account_id": account_id })),
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    "remove" => {
                        let Ok(Some(fav_id)) = validate_safe_id(act_args, "favorite_id", true)
                        else {
                            return invalid("favorite_id_invalid");
                        };
                        let q = build_query(&[("account_id", account_id.map(ToOwned::to_owned))]);
                        let path = format!("/control/library/favorites/{}{q}", url_encode(fav_id));
                        self.finish_control(self.control_call(
                            "DELETE",
                            &path,
                            None,
                            CONTROL_READ_TIMEOUT,
                        ))
                    }
                    _ => invalid("action_invalid"),
                }
            }
            _ => invalid("unknown_extension_action"),
        }
    }
}
