use crate::http_client::{
    parse_loopback_base_url, read_control_token, request_json, url_encode, LoopbackEndpoint,
};
use crate::paths::ExtPaths;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_PROVIDER_URL: &str = "http://127.0.0.1:4319";
const CONNECTOR_READ_TIMEOUT: Duration = Duration::from_secs(45);
const CONNECTOR_WRITE_TIMEOUT: Duration = Duration::from_secs(95);

struct ProviderTarget {
    endpoint: LoopbackEndpoint,
    token: String,
    label: String,
}

#[derive(Default)]
struct ProviderFlags {
    profile: Option<String>,
    url: Option<String>,
    token_file: Option<PathBuf>,
    as_json: bool,
}

fn home_dir(paths: &ExtPaths) -> Result<PathBuf, String> {
    paths
        .shared_home
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve HOME from shared_home".to_owned())
}

fn is_valid_tunnel_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("tunnel_") else {
        return false;
    };
    let is_lower_alnum = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    if rest.len() == 32 && is_lower_alnum(rest) {
        return true;
    }
    if let Some((prefix, suffix)) = rest.split_once('_') {
        return prefix.len() == 4
            && suffix.len() == 32
            && is_lower_alnum(prefix)
            && is_lower_alnum(suffix);
    }
    false
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && !id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
}

fn resolve_provider_target(
    paths: &ExtPaths,
    flags: &ProviderFlags,
) -> Result<ProviderTarget, String> {
    let home = home_dir(paths)?;
    if let Some(ref url) = flags.url {
        let endpoint = parse_loopback_base_url(url).map_err(|e| e.detail().to_owned())?;
        let token_path = flags.token_file.clone().unwrap_or_else(|| {
            env::var_os("CHATGPT_PROVIDER_STATE_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/state/codex/providers/chatgpt"))
                .join("control.token")
        });
        let token = read_control_token(&token_path).map_err(|e| e.detail().to_owned())?;
        return Ok(ProviderTarget {
            endpoint,
            token,
            label: url.clone(),
        });
    }

    if let Some(ref profile) = flags.profile {
        if !is_safe_id(profile) {
            return Err(format!("invalid provider profile name '{profile}'"));
        }
        let cfg_path = home.join(".config/codex/mcp-chatgpt-profiles.json");
        let raw = fs::read_to_string(&cfg_path)
            .map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
        let doc: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid JSON in {}: {e}", cfg_path.display()))?;
        let entry = doc.get(profile).and_then(Value::as_object).ok_or_else(|| {
            format!(
                "provider profile '{profile}' not found in {}",
                cfg_path.display()
            )
        })?;
        let url = entry
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("profile '{profile}' missing string 'url'"))?;
        let token_path = if let Some(ref explicit) = flags.token_file {
            explicit.clone()
        } else {
            let tf = entry
                .get("token_file")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("profile '{profile}' missing string 'token_file'"))?;
            PathBuf::from(tf)
        };
        let endpoint = parse_loopback_base_url(url).map_err(|e| e.detail().to_owned())?;
        let token = read_control_token(&token_path).map_err(|e| e.detail().to_owned())?;
        return Ok(ProviderTarget {
            endpoint,
            token,
            label: format!("{profile} ({url})"),
        });
    }

    let url = env::var("CHATGPT_PROVIDER_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PROVIDER_URL.to_owned());
    let endpoint = parse_loopback_base_url(&url).map_err(|e| e.detail().to_owned())?;
    let token_path = flags.token_file.clone().unwrap_or_else(|| {
        env::var_os("CHATGPT_PROVIDER_STATE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state/codex/providers/chatgpt"))
            .join("control.token")
    });
    let token = read_control_token(&token_path).map_err(|e| e.detail().to_owned())?;
    Ok(ProviderTarget {
        endpoint,
        token,
        label: url,
    })
}

fn parse_tunnel_id_from_yaml(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("tunnel_id:") {
            let value = rest
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim();
            if is_valid_tunnel_id(value) {
                return Some(value.to_owned());
            }
        }
    }
    None
}

fn load_local_tunnels(paths: &ExtPaths) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(home) = home_dir(paths) else {
        return map;
    };
    let dir = home.join(".config/codex/tunnels");
    let Ok(entries) = fs::read_dir(&dir) else {
        return map;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if ext != "yaml" && ext != "yml" {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Some(tid) = parse_tunnel_id_from_yaml(&raw) {
                map.insert(stem.to_owned(), tid);
            }
        }
    }
    map
}

fn fetch_connectors(
    target: &ProviderTarget,
    tunnel_id: Option<&str>,
    tunnel_only: bool,
    include_actions: bool,
) -> Result<Value, String> {
    let mut query =
        format!("/control/connectors?include_details=true&include_actions={include_actions}");
    if let Some(tid) = tunnel_id {
        query.push_str("&tunnel_id=");
        query.push_str(&url_encode(tid));
    } else if tunnel_only {
        query.push_str("&tunnel_only=true");
    }
    let resp = request_json(
        &target.endpoint,
        "GET",
        &query,
        Some(&target.token),
        None,
        CONNECTOR_READ_TIMEOUT,
    )
    .map_err(|e| format!("GET {query} failed: {}", e.detail()))?;
    if resp.status != 200 {
        return Err(format!(
            "GET {query} returned HTTP {}: {}",
            resp.status,
            resp.raw_text.chars().take(256).collect::<String>()
        ));
    }
    let doc = resp
        .json
        .ok_or_else(|| "GET /control/connectors returned non-JSON response".to_owned())?;
    if doc.get("state").and_then(Value::as_str) != Some("ok") {
        return Err(format!(
            "connector listing failed: {}",
            doc.get("detail")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
        ));
    }
    Ok(doc)
}

fn looks_like_direct_connector_id(q: &str) -> bool {
    is_safe_id(q) && (q.starts_with("asdk_app_") || q.starts_with("connector_"))
}

fn resolve_target_minimal(
    provider: &ProviderTarget,
    query: &str,
    local_tunnels: &BTreeMap<String, String>,
) -> Result<ResolvedConnector, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("connector target cannot be empty".to_owned());
    }
    // Fast-path: explicit connector_id requires zero connector-listing reads.
    if looks_like_direct_connector_id(q) {
        return Ok(ResolvedConnector {
            connector_id: q.to_owned(),
            name: q.to_owned(),
            tunnel_id: None,
            local_tunnel: None,
        });
    }
    // Targeted lookup: resolve local tunnel stem or tunnel_id with early-exit filter.
    let desired_tunnel_id = if is_valid_tunnel_id(q) {
        Some((q.to_owned(), None))
    } else {
        local_tunnels
            .get(q)
            .map(|tid| (tid.clone(), Some(q.to_owned())))
    };
    if let Some((tid, stem)) = desired_tunnel_id {
        let doc = fetch_connectors(provider, Some(&tid), false, false)?;
        let connectors = doc["connectors"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut resolved = resolve_connector_target(&tid, connectors, local_tunnels)?;
        if resolved.local_tunnel.is_none() {
            resolved.local_tunnel = stem;
        }
        return Ok(resolved);
    }
    Err(format!(
        "target '{q}' did not match any connector_id (asdk_app_*/connector_*), tunnel_id, or local tunnel config in ~/.config/codex/tunnels/"
    ))
}

#[derive(Debug, Clone)]
struct ResolvedConnector {
    connector_id: String,
    name: String,
    tunnel_id: Option<String>,
    local_tunnel: Option<String>,
}

fn resolve_connector_target(
    query: &str,
    connectors: &[Value],
    local_tunnels: &BTreeMap<String, String>,
) -> Result<ResolvedConnector, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("connector target cannot be empty".to_owned());
    }
    // 1. Exact connector_id match
    for c in connectors {
        if c["id"].as_str() == Some(q) {
            let tid = c["tunnel_id"].as_str().map(ToOwned::to_owned);
            let local_tunnel = tid.as_deref().and_then(|t| {
                local_tunnels
                    .iter()
                    .find(|(_, v)| v.as_str() == t)
                    .map(|(k, _)| k.clone())
            });
            return Ok(ResolvedConnector {
                connector_id: q.to_owned(),
                name: c["name"].as_str().unwrap_or("").to_owned(),
                tunnel_id: tid,
                local_tunnel,
            });
        }
    }
    // 2. Exact tunnel_id match or local tunnel config stem -> deterministic tunnel_id match
    let desired_tunnel_id = if is_valid_tunnel_id(q) {
        Some((q.to_owned(), None))
    } else {
        local_tunnels
            .get(q)
            .map(|tid| (tid.clone(), Some(q.to_owned())))
    };
    if let Some((tid, stem)) = desired_tunnel_id {
        let matches: Vec<&Value> = connectors
            .iter()
            .filter(|c| c["tunnel_id"].as_str() == Some(tid.as_str()))
            .collect();
        if matches.len() == 1 {
            let c = matches[0];
            let cid = c["id"]
                .as_str()
                .ok_or_else(|| "matched connector missing id".to_owned())?;
            return Ok(ResolvedConnector {
                connector_id: cid.to_owned(),
                name: c["name"].as_str().unwrap_or("").to_owned(),
                tunnel_id: Some(tid),
                local_tunnel: stem,
            });
        }
        if matches.is_empty() {
            return Err(format!(
                "no registered connector matched tunnel_id '{tid}' (from '{q}')"
            ));
        }
        return Err(format!(
            "multiple connectors matched tunnel_id '{tid}'; pass an explicit connector_id"
        ));
    }
    Err(format!(
        "target '{q}' did not match any connector_id, tunnel_id, or local tunnel config in ~/.config/codex/tunnels/"
    ))
}

fn connector_usage() -> &'static str {
    "usage:\n  \
     cdx connector list [--tunnels-only] [--profile NAME] [--url URL] [--token-file PATH] [--json]\n  \
     cdx connector register --name NAME (--tunnel CONFIG | --tunnel-id ID) [--description TEXT] [--no-refresh] [--profile NAME] [--json]\n  \
     cdx connector refresh (<TARGET> | --all) [--link-if-missing] [--profile NAME] [--json]\n  \
     cdx connector delete <TARGET> [--unlink-only] [--yes] [--profile NAME] [--json]"
}

pub fn run_connector_cli(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(connector_usage().to_owned());
    };
    let rest = &args[1..];
    match sub {
        "list" | "ls" => run_list(paths, rest),
        "register" => run_register(paths, rest),
        "refresh" => run_refresh(paths, rest),
        "delete" | "rm" => run_delete(paths, rest),
        "--help" | "-h" | "help" => {
            println!("{}", connector_usage());
            Ok(0)
        }
        other => Err(format!(
            "unknown connector subcommand '{other}'\n{}",
            connector_usage()
        )),
    }
}

fn parse_common_flag(
    args: &[String],
    idx: &mut usize,
    flags: &mut ProviderFlags,
) -> Result<bool, String> {
    match args[*idx].as_str() {
        "--profile" => {
            let val = args
                .get(*idx + 1)
                .ok_or_else(|| "--profile requires a value".to_owned())?;
            flags.profile = Some(val.clone());
            *idx += 2;
            Ok(true)
        }
        "--url" => {
            let val = args
                .get(*idx + 1)
                .ok_or_else(|| "--url requires a value".to_owned())?;
            flags.url = Some(val.clone());
            *idx += 2;
            Ok(true)
        }
        "--token-file" => {
            let val = args
                .get(*idx + 1)
                .ok_or_else(|| "--token-file requires a value".to_owned())?;
            flags.token_file = Some(PathBuf::from(val));
            *idx += 2;
            Ok(true)
        }
        "--json" => {
            flags.as_json = true;
            *idx += 1;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn run_list(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut flags = ProviderFlags::default();
    let mut tunnels_only = false;
    let mut i = 0;
    while i < args.len() {
        if parse_common_flag(args, &mut i, &mut flags)? {
            continue;
        }
        if args[i] == "--tunnels-only" {
            tunnels_only = true;
            i += 1;
            continue;
        }
        return Err(format!("unknown option for connector list: {}", args[i]));
    }
    let target = resolve_provider_target(paths, &flags)?;
    let doc = fetch_connectors(&target, None, tunnels_only, true)?;
    let local_tunnels = load_local_tunnels(paths);

    if flags.as_json {
        let out = json!({
            "provider": target.label,
            "local_tunnels": local_tunnels,
            "result": doc,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| format!("json error: {e}"))?
        );
        return Ok(0);
    }

    println!("Provider: {}", target.label);
    let connectors = doc["connectors"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if connectors.is_empty() {
        println!("No connectors registered.");
    } else {
        for c in connectors {
            let id = c["id"].as_str().unwrap_or("-");
            let name = c["name"].as_str().unwrap_or("-");
            let tid = c["tunnel_id"].as_str().unwrap_or("-");
            let auth = c["auth_status"].as_str().unwrap_or("-");
            let actions = c["actions"].as_array().map(Vec::len).unwrap_or(0);
            let local_name = local_tunnels
                .iter()
                .find(|(_, v)| v.as_str() == tid)
                .map(|(k, _)| format!(" [local:{k}]"))
                .unwrap_or_default();
            println!(
                "{id}  {name:<18} auth={auth:<8} actions={actions:<2} tunnel={tid}{local_name}"
            );
        }
    }
    Ok(0)
}

fn run_register(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut flags = ProviderFlags::default();
    let mut name: Option<String> = None;
    let mut tunnel_cfg: Option<String> = None;
    let mut tunnel_id: Option<String> = None;
    let mut description = String::new();
    let mut refresh = true;

    let mut i = 0;
    while i < args.len() {
        if parse_common_flag(args, &mut i, &mut flags)? {
            continue;
        }
        match args[i].as_str() {
            "--name" => {
                name = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--name requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--tunnel" => {
                tunnel_cfg = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--tunnel requires a config name".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--tunnel-id" => {
                tunnel_id = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--tunnel-id requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--description" => {
                description = args
                    .get(i + 1)
                    .ok_or_else(|| "--description requires a value".to_owned())?
                    .clone();
                i += 2;
            }
            "--no-refresh" => {
                refresh = false;
                i += 1;
            }
            other => {
                return Err(format!("unknown option for connector register: {other}"));
            }
        }
    }
    let Some(name) = name.filter(|s| !s.trim().is_empty()) else {
        return Err("connector register requires --name <NAME>".to_owned());
    };
    let resolved_tid = match (tunnel_cfg, tunnel_id) {
        (Some(cfg), None) => {
            let local = load_local_tunnels(paths);
            local.get(&cfg).cloned().ok_or_else(|| {
                format!(
                    "tunnel config '{cfg}' not found or missing valid tunnel_id in ~/.config/codex/tunnels/"
                )
            })?
        }
        (None, Some(tid)) => {
            if !is_valid_tunnel_id(&tid) {
                return Err(format!("invalid tunnel_id '{tid}'"));
            }
            tid
        }
        _ => {
            return Err(
                "connector register requires exactly one of --tunnel <CONFIG> or --tunnel-id <ID>"
                    .to_owned(),
            );
        }
    };

    let target = resolve_provider_target(paths, &flags)?;
    let body = json!({
        "name": name.trim(),
        "tunnel_id": resolved_tid,
        "description": description,
        "refresh": refresh,
    });
    let resp = request_json(
        &target.endpoint,
        "POST",
        "/control/connectors",
        Some(&target.token),
        Some(&body),
        CONNECTOR_WRITE_TIMEOUT,
    )
    .map_err(|e| format!("POST /control/connectors failed: {}", e.detail()))?;
    let doc = resp
        .json
        .unwrap_or_else(|| json!({ "state": "error", "raw": resp.raw_text }));
    if flags.as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).map_err(|e| format!("json error: {e}"))?
        );
    } else {
        let state = doc["state"].as_str().unwrap_or("unknown");
        let cid = doc["connector_id"].as_str().unwrap_or("-");
        println!("register {name} ({resolved_tid}) -> state={state} connector_id={cid}");
        if refresh {
            print_verification_line(&doc);
        }
    }
    let ok = resp.status == 200 && doc["state"].as_str() == Some("ok");
    Ok(if ok { 0 } else { 1 })
}

fn is_refresh_verified(doc: &Value) -> bool {
    doc["state"].as_str() == Some("ok")
        && doc["refresh_ok"] == json!(true)
        && doc["probe_ok"] == json!(true)
        && doc["schema_agreement"] == json!(true)
        && doc["cache_invalidated"] == json!(true)
}

fn print_verification_line(doc: &Value) {
    let refresh_ok = doc["refresh_ok"].as_bool().unwrap_or(false);
    let probe_ok = doc["probe_ok"].as_bool().unwrap_or(false);
    let schema_ok = doc["schema_agreement"].as_bool().unwrap_or(false);
    let cache_ok = doc["cache_invalidated"].as_bool().unwrap_or(false);
    let tools: Vec<&str> = doc["live_tools"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|t| t["name"].as_str()).collect())
        .unwrap_or_default();
    println!(
        "  refresh_ok={refresh_ok} probe_ok={probe_ok} schema_agreement={schema_ok} cache_invalidated={cache_ok} tools=[{}]",
        tools.join(", ")
    );
}

fn run_refresh(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut flags = ProviderFlags::default();
    let mut all = false;
    let mut link_if_missing = false;
    let mut targets_raw = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if parse_common_flag(args, &mut i, &mut flags)? {
            continue;
        }
        match args[i].as_str() {
            "--all" => {
                all = true;
                i += 1;
            }
            "--link-if-missing" => {
                link_if_missing = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for connector refresh: {other}"));
            }
            val => {
                targets_raw.push(val.to_owned());
                i += 1;
            }
        }
    }
    if all && !targets_raw.is_empty() {
        return Err("cannot combine --all with explicit targets".to_owned());
    }
    if !all && targets_raw.is_empty() {
        return Err("connector refresh requires <TARGET> or --all".to_owned());
    }

    let provider = resolve_provider_target(paths, &flags)?;
    let local_tunnels = load_local_tunnels(paths);

    let resolved: Vec<ResolvedConnector> = if all {
        let list_doc = fetch_connectors(&provider, None, true, false)?;
        let connectors = list_doc["connectors"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut items = Vec::new();
        for (stem, tid) in &local_tunnels {
            if let Ok(found) = resolve_connector_target(tid, connectors, &local_tunnels) {
                items.push(ResolvedConnector {
                    local_tunnel: Some(stem.clone()),
                    ..found
                });
            }
        }
        if items.is_empty() {
            return Err(
                "no registered connectors matched any local tunnel in ~/.config/codex/tunnels/"
                    .to_owned(),
            );
        }
        items
    } else {
        let mut items = Vec::new();
        for q in &targets_raw {
            items.push(resolve_target_minimal(&provider, q, &local_tunnels)?);
        }
        items
    };

    let mut results = Vec::new();
    let mut all_ok = true;
    for item in &resolved {
        let path = format!(
            "/control/connectors/{}/refresh",
            url_encode(&item.connector_id)
        );
        let body = json!({ "link_if_missing": link_if_missing });
        let resp = request_json(
            &provider.endpoint,
            "POST",
            &path,
            Some(&provider.token),
            Some(&body),
            CONNECTOR_WRITE_TIMEOUT,
        )
        .map_err(|e| format!("POST {path} failed: {}", e.detail()))?;
        let doc = resp
            .json
            .unwrap_or_else(|| json!({ "state": "error", "raw": resp.raw_text }));
        let verified = resp.status == 200 && is_refresh_verified(&doc);
        if !verified {
            all_ok = false;
        }
        if !flags.as_json {
            let label = item
                .local_tunnel
                .as_deref()
                .map(|s| format!(" [local:{s}]"))
                .unwrap_or_default();
            println!(
                "{} ({}){} -> {}",
                item.name,
                item.connector_id,
                label,
                if verified { "VERIFIED" } else { "FAILED" }
            );
            print_verification_line(&doc);
        }
        results.push(json!({
            "connector_id": item.connector_id,
            "name": item.name,
            "tunnel_id": item.tunnel_id,
            "local_tunnel": item.local_tunnel,
            "verified": verified,
            "http_status": resp.status,
            "result": doc,
        }));
    }

    if flags.as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "all_verified": all_ok,
                "results": results,
            }))
            .map_err(|e| format!("json error: {e}"))?
        );
    }
    Ok(if all_ok { 0 } else { 1 })
}

fn run_delete(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut flags = ProviderFlags::default();
    let mut unlink_only = false;
    let mut yes = false;
    let mut target_raw: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        if parse_common_flag(args, &mut i, &mut flags)? {
            continue;
        }
        match args[i].as_str() {
            "--unlink-only" => {
                unlink_only = true;
                i += 1;
            }
            "--yes" | "-y" => {
                yes = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for connector delete: {other}"));
            }
            val if target_raw.is_none() => {
                target_raw = Some(val.to_owned());
                i += 1;
            }
            other => {
                return Err(format!("unexpected argument for connector delete: {other}"));
            }
        }
    }
    let Some(target_raw) = target_raw else {
        return Err("connector delete requires <TARGET>".to_owned());
    };

    let provider = resolve_provider_target(paths, &flags)?;
    let local_tunnels = load_local_tunnels(paths);
    let item = resolve_target_minimal(&provider, &target_raw, &local_tunnels)?;

    if !yes {
        if !io::stdin().is_terminal() {
            return Err(format!(
                "refusing non-interactive connector {} of '{}' without --yes",
                if unlink_only { "unlink" } else { "delete" },
                item.connector_id
            ));
        }
        eprint!(
            "{} connector '{}' ({})? [y/N]: ",
            if unlink_only {
                "Unlink"
            } else {
                "Permanently delete"
            },
            item.name,
            item.connector_id
        );
        let _ = io::stderr().flush();
        let mut answer = String::new();
        let _ = io::stdin().read_line(&mut answer);
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
            println!("cancelled");
            return Ok(1);
        }
    }

    let path = format!(
        "/control/connectors/{}?unlink_only={}",
        url_encode(&item.connector_id),
        unlink_only
    );
    let resp = request_json(
        &provider.endpoint,
        "DELETE",
        &path,
        Some(&provider.token),
        None,
        CONNECTOR_READ_TIMEOUT,
    )
    .map_err(|e| format!("DELETE {path} failed: {}", e.detail()))?;
    let doc = resp
        .json
        .unwrap_or_else(|| json!({ "state": "error", "raw": resp.raw_text }));
    if flags.as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).map_err(|e| format!("json error: {e}"))?
        );
    } else {
        let mode = doc["mode"].as_str().unwrap_or("-");
        let state = doc["state"].as_str().unwrap_or("unknown");
        println!(
            "{} ({}) -> state={state} mode={mode} cache_invalidated={}",
            item.name,
            item.connector_id,
            doc["cache_invalidated"].as_bool().unwrap_or(false)
        );
    }
    Ok(
        if resp.status == 200 && doc["state"].as_str() == Some("ok") {
            0
        } else {
            1
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tunnel_id_without_touching_secrets() {
        let yaml = r#"
config_version: 1
control_plane:
  base_url: "https://api.openai.com"
  tunnel_id: "tunnel_6b03b79df8d48191979de888b107f116"
  api_key: "secret"
"#;
        assert_eq!(
            parse_tunnel_id_from_yaml(yaml).as_deref(),
            Some("tunnel_6b03b79df8d48191979de888b107f116")
        );
    }

    #[test]
    fn resolves_connector_deterministically_by_id_tunnel_id_and_local_name() {
        let connectors = vec![
            json!({
                "id": "asdk_app_codex",
                "name": "TermuxCodex",
                "tunnel_id": "tunnel_6b03b79df8d48191979de888b107f116"
            }),
            json!({
                "id": "asdk_app_shell",
                "name": "TermuxShell",
                "tunnel_id": "tunnel_6b03b77cf8bc8191b405430734cc50f7"
            }),
        ];
        let mut local = BTreeMap::new();
        local.insert(
            "termux-codex".to_owned(),
            "tunnel_6b03b79df8d48191979de888b107f116".to_owned(),
        );

        let by_stem = resolve_connector_target("termux-codex", &connectors, &local).unwrap();
        assert_eq!(by_stem.connector_id, "asdk_app_codex");
        assert_eq!(by_stem.local_tunnel.as_deref(), Some("termux-codex"));

        let by_tid = resolve_connector_target(
            "tunnel_6b03b77cf8bc8191b405430734cc50f7",
            &connectors,
            &local,
        )
        .unwrap();
        assert_eq!(by_tid.connector_id, "asdk_app_shell");

        let by_cid = resolve_connector_target("asdk_app_codex", &connectors, &local).unwrap();
        assert_eq!(by_cid.connector_id, "asdk_app_codex");

        assert!(resolve_connector_target("TermuxCodex", &connectors, &local).is_err());
    }

    #[test]
    fn refresh_verification_requires_all_four_checks() {
        assert!(is_refresh_verified(&json!({
            "state": "ok",
            "refresh_ok": true,
            "probe_ok": true,
            "schema_agreement": true,
            "cache_invalidated": true
        })));
        assert!(!is_refresh_verified(&json!({
            "state": "ok",
            "refresh_ok": true,
            "probe_ok": true,
            "schema_agreement": true,
            "cache_invalidated": false
        })));
    }

    #[test]
    fn identifies_direct_connector_ids_without_matching_tunnel_names() {
        assert!(looks_like_direct_connector_id(
            "asdk_app_6b03bd3144208191ad58446469b02bbf"
        ));
        assert!(looks_like_direct_connector_id(
            "connector_openai_plugin_creator"
        ));
        assert!(!looks_like_direct_connector_id("termux-chatgpt"));
        assert!(!looks_like_direct_connector_id(
            "tunnel_6b03b79fb46c8191b907d4391d0a4f06"
        ));
    }
}
