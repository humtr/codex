//! Codex presentation of the Provider-owned, account-scoped native model
//! authority. No dispatch decisions, inferred model families, or fabricated
//! capability defaults live here.

use crate::config::{ensure_private_dir, random_hex};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub const FOLLOW_LATEST: &str = "chatgpt-follow-latest";
const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;
const AUTO_COMPACT_WINDOW_PERCENT: u64 = 80;
const PROJECTION_VERSION: u64 = 1;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct CatalogModel {
    pub slug: String,
    pub title: String,
    pub description: Option<String>,
    pub max_tokens: Option<u64>,
    pub efforts: Vec<String>,
    pub allows_no_effort: bool,
    pub default_effort: Option<String>,
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}

pub fn catalog_models_from_status(st: &Value) -> Option<Vec<CatalogModel>> {
    let authority = &st["model_authority"];
    if st["state"] != "ok"
        || st["auth_state"] != "authenticated"
        || st["host_running"] == false
        || authority["scope"] != "chat"
        || !authority["account_id"].as_str().is_some_and(token)
        || authority["account_id"] != st["account"]["account_id"]
    {
        return None;
    }
    let models: Vec<CatalogModel> = serde_json::from_value(authority["models"].clone()).ok()?;
    let mut slugs = HashSet::new();
    if models.is_empty()
        || models.iter().any(|m| {
            !token(&m.slug)
                || m.slug == FOLLOW_LATEST
                || !slugs.insert(&m.slug)
                || (!m.allows_no_effort && m.efforts.is_empty())
                || m.efforts.iter().any(|e| !token(e))
                || m.efforts.iter().collect::<HashSet<_>>().len() != m.efforts.len()
                || m.default_effort
                    .as_ref()
                    .is_some_and(|e| !m.efforts.contains(e))
        })
    {
        return None;
    }
    Some(models)
}

// Protocol spelling only. Codex 0.172.0 resolves Ultra/Persistent before
// serialization; Custom strings preserve the native spelling instead.
// Never add an effort that the owner did not advertise.
fn codex_effort(native: &str) -> String {
    match native {
        "zero" => "none".into(),
        "min" => "low".into(),
        "standard" => "medium".into(),
        "extended" => "high".into(),
        "none" | "low" | "medium" | "high" | "ultra" | "persistent" | "chatgpt-no-effort" => {
            format!("chatgpt-native:{native}")
        }
        other if other.starts_with("chatgpt-native:") => format!("chatgpt-native:{other}"),
        other => other.to_owned(),
    }
}

fn make_catalog_entry(
    slug: &str,
    title: &str,
    description: &str,
    default_effort: Option<String>,
    supported_efforts: Vec<Value>,
    priority: usize,
    max_tokens: Option<u64>,
) -> Value {
    // Existing local Codex context/compaction adapter contract, not backend
    // capacity or reasoning-capability evidence.
    let context_window = max_tokens.unwrap_or(0).max(DEFAULT_CONTEXT_WINDOW);
    let auto_compact_token_limit = context_window.saturating_mul(AUTO_COMPACT_WINDOW_PERCENT) / 100;
    json!({
        "slug": slug,
        "display_name": title,
        "description": description,
        "default_reasoning_level": default_effort,
        "supported_reasoning_levels": supported_efforts,
        "shell_type": "unified_exec",
        "visibility": "list",
        "supported_in_api": true,
        "priority": priority,
        "base_instructions": "",
        "supports_reasoning_summaries": true,
        "supports_reasoning_summary_parameter": true,
        "default_reasoning_summary": "auto",
        "support_verbosity": false,
        "truncation_policy": { "mode": "tokens", "limit": 10000 },
        "context_window": context_window,
        "effective_context_window_percent": 95,
        "auto_compact_token_limit": auto_compact_token_limit,
        "input_modalities": ["text", "image"],
        "experimental_supported_tools": []
    })
}

pub fn build_codex_model_catalog(models: &[CatalogModel], parallel_tool_calls: bool) -> Value {
    let mut entries = vec![make_catalog_entry(
        FOLLOW_LATEST,
        "Follow Latest",
        "Provider-resolved selection; preserves the bound pair on continuation",
        None,
        vec![],
        0,
        None,
    )];
    for model in models {
        let mut levels: Vec<Value> = model.efforts.iter().map(|effort| {
            json!({"effort": codex_effort(effort), "description": format!("ChatGPT {effort}")})
        }).collect();
        if model.allows_no_effort && !levels.is_empty() {
            let none = if model.efforts.iter().any(|e| e == "zero") {
                "chatgpt-no-effort"
            } else {
                "none"
            };
            levels.insert(
                0,
                json!({"effort":none,"description":"No explicit native effort"}),
            );
        }
        entries.push(make_catalog_entry(
            &model.slug,
            &model.title,
            model.description.as_deref().unwrap_or(""),
            model.default_effort.as_deref().map(codex_effort),
            levels,
            entries.len(),
            model.max_tokens,
        ));
    }
    let mut catalog = json!({"selection_projection_version":PROJECTION_VERSION,"models":entries});
    set_catalog_parallel_tool_calls(&mut catalog, parallel_tool_calls);
    catalog
}

pub fn set_catalog_parallel_tool_calls(catalog: &mut Value, supported: bool) {
    if let Some(models) = catalog.get_mut("models").and_then(Value::as_array_mut) {
        for model in models.iter_mut().filter_map(Value::as_object_mut) {
            model.insert("supports_parallel_tool_calls".into(), json!(supported));
        }
    }
}

/// A legacy generated projection has no authoritative capabilities. Seed
/// only the logical intent; retain a previously verified presentation on
/// unavailability, never authorize dispatch from persisted metadata.
pub fn initialize_catalog(path: &Path, parallel_tool_calls: bool) -> io::Result<()> {
    let mut catalog = fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .filter(|v| v["selection_projection_version"] == PROJECTION_VERSION)
        .unwrap_or_else(|| build_codex_model_catalog(&[], parallel_tool_calls));
    set_catalog_parallel_tool_calls(&mut catalog, parallel_tool_calls);
    sync_model_catalog_file(path, &catalog)
}

pub fn sync_model_catalog_file(path: &Path, catalog: &Value) -> io::Result<()> {
    let mut encoded = serde_json::to_vec_pretty(catalog)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    encoded.push(b'\n');
    if let Ok(existing) = fs::read(path) {
        if existing == encoded {
            return Ok(());
        }
    }
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent).map_err(|err| io::Error::other(err.to_string()))?;
    }
    let tmp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        random_hex(4).map_err(|err| io::Error::other(err.to_string()))?
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let write_res = file.write_all(&encoded).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn sync_catalog_from_status(
    catalog_path: Option<&Path>,
    st: &Value,
    parallel_tool_calls: bool,
) -> Option<Value> {
    let models = catalog_models_from_status(st)?;
    let catalog = build_codex_model_catalog(&models, parallel_tool_calls);
    if let Some(path) = catalog_path {
        if let Err(err) = sync_model_catalog_file(path, &catalog) {
            eprintln!(
                "chatgpt-provider: warning: failed to update {}: {err}",
                path.display()
            );
        }
    }
    Some(catalog)
}
