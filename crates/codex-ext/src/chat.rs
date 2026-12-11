use crate::http_client::{
    parse_loopback_base_url, read_control_token, request_json, LoopbackEndpoint,
};
use crate::launcher::run_launcher;
use crate::paths::{ensure_private_dir, ExtPaths};
use crate::profiles::ProfileTarget;
use codex_daemon_client::{DaemonClient, DispatchTurnError, DispatchTurnRequest};
use serde_json::{json, Map, Value};
use std::env;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_PROVIDER_URL: &str = "http://127.0.0.1:4319";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.contains("..")
        && !id
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#'))
}

fn resolve_provider(paths: &ExtPaths) -> Result<(LoopbackEndpoint, String), String> {
    let url = env::var("CHATGPT_PROVIDER_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PROVIDER_URL.to_owned());
    let endpoint = parse_loopback_base_url(&url).map_err(|e| e.detail().to_owned())?;
    let home = paths
        .shared_home
        .parent()
        .ok_or_else(|| "cannot resolve HOME from shared_home".to_owned())?;
    let state_dir = env::var_os("CHATGPT_PROVIDER_STATE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/codex/providers/chatgpt"));
    let token =
        read_control_token(&state_dir.join("control.token")).map_err(|e| e.detail().to_owned())?;
    Ok((endpoint, token))
}

fn fetch_chat_binding(
    endpoint: &LoopbackEndpoint,
    token: &str,
    chat_id: &str,
    limit: u64,
) -> Result<Value, String> {
    let resp = request_json(
        endpoint,
        "GET",
        &format!("/control/chats/{chat_id}?limit={limit}"),
        Some(token),
        None,
        CONTROL_TIMEOUT,
    )
    .map_err(|e| {
        format!(
            "chatgpt-provider GET /control/chats/{chat_id}: {}",
            e.detail()
        )
    })?;
    if resp.status != 200 {
        return Err(format!(
            "chatgpt-provider returned HTTP {} for chat {chat_id}: {}",
            resp.status,
            resp.raw_text.chars().take(256).collect::<String>()
        ));
    }
    let doc = resp
        .json
        .ok_or_else(|| "chatgpt-provider returned non-JSON chat response".to_owned())?;
    if doc.get("state").and_then(Value::as_str) != Some("ok") {
        return Err(format!(
            "chat {chat_id} unavailable: {}",
            doc.get("detail")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
        ));
    }
    Ok(doc)
}

fn put_chat_binding(
    endpoint: &LoopbackEndpoint,
    token: &str,
    chat_id: &str,
    expected: &Value,
    core_thread_id: &str,
) -> Result<Value, String> {
    let body = json!({
        "expected": {
            "account": expected["account"],
            "project": expected["project"],
            "head": expected["current_node"],
            "core": expected["core"],
        },
        "core": core_thread_id,
    });
    let resp = request_json(
        endpoint,
        "PUT",
        &format!("/control/chats/{chat_id}/binding"),
        Some(token),
        Some(&body),
        CONTROL_TIMEOUT,
    )
    .map_err(|e| {
        format!(
            "chatgpt-provider PUT /control/chats/{chat_id}/binding: {}",
            e.detail()
        )
    })?;
    if resp.status == 409 {
        return Err(format!(
            "binding conflict (HTTP 409) for chat {chat_id}: {}",
            resp.json
                .as_ref()
                .and_then(|v| v.get("detail"))
                .and_then(Value::as_str)
                .unwrap_or(&resp.raw_text)
        ));
    }
    if resp.status != 200 {
        return Err(format!(
            "binding update failed (HTTP {}): {}",
            resp.status,
            resp.raw_text.chars().take(256).collect::<String>()
        ));
    }
    let doc = resp
        .json
        .ok_or_else(|| "binding update returned non-JSON response".to_owned())?;
    if doc["binding"]["core"].as_str() != Some(core_thread_id) {
        return Err("binding readback mismatch after PUT".to_owned());
    }
    Ok(doc)
}

fn acquire_chat_attach_lock(
    paths: &ExtPaths,
    account: &str,
    chat_id: &str,
) -> Result<File, String> {
    let lock_dir = paths
        .sessions_dir
        .parent()
        .unwrap_or(&paths.sessions_dir)
        .join("chat-locks");
    ensure_private_dir(&lock_dir)?;
    let safe_name: String = format!("{account}_{chat_id}")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let lock_path = lock_dir.join(format!("{safe_name}.lock"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|e| format!("cannot open chat attach lock {}: {e}", lock_path.display()))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "another cdx chat attach is already in progress for chat {chat_id}"
        ));
    }
    Ok(file)
}

fn toml_item_to_json(item: &toml_edit::Item) -> Option<Value> {
    match item {
        toml_edit::Item::Value(v) => toml_val_to_json(v),
        toml_edit::Item::Table(t) => {
            let mut map = Map::new();
            for (k, v) in t.iter() {
                if let Some(jv) = toml_item_to_json(v) {
                    map.insert(k.to_owned(), jv);
                }
            }
            Some(Value::Object(map))
        }
        toml_edit::Item::ArrayOfTables(arr) => {
            let items: Vec<Value> = arr
                .iter()
                .filter_map(|t| toml_item_to_json(&toml_edit::Item::Table(t.clone())))
                .collect();
            Some(Value::Array(items))
        }
        toml_edit::Item::None => None,
    }
}

fn toml_val_to_json(val: &toml_edit::Value) -> Option<Value> {
    match val {
        toml_edit::Value::String(s) => Some(Value::String(s.value().clone())),
        toml_edit::Value::Integer(i) => Some(json!(*i.value())),
        toml_edit::Value::Float(f) => Some(json!(*f.value())),
        toml_edit::Value::Boolean(b) => Some(Value::Bool(*b.value())),
        toml_edit::Value::Datetime(d) => Some(Value::String(d.to_string())),
        toml_edit::Value::Array(a) => Some(Value::Array(
            a.iter().filter_map(toml_val_to_json).collect(),
        )),
        toml_edit::Value::InlineTable(t) => {
            let mut map = Map::new();
            for (k, v) in t.iter() {
                if let Some(jv) = toml_val_to_json(v) {
                    map.insert(k.to_owned(), jv);
                }
            }
            Some(Value::Object(map))
        }
    }
}

fn read_chatgpt_profile(codex_home: &Path) -> Result<toml_edit::DocumentMut, String> {
    let cfg_path = codex_home.join("chatgpt.config.toml");
    let raw = fs::read_to_string(&cfg_path).map_err(|e| {
        format!(
            "cannot read chatgpt launch/dispatch profile {}: {e}",
            cfg_path.display()
        )
    })?;
    raw.parse()
        .map_err(|e| format!("invalid TOML in {}: {e}", cfg_path.display()))
}

// When the daemon does not register this provider in its native config,
// ThreadStartParams.config needs the standalone profile's provider definition.
fn thread_config_from_profile(doc: &toml_edit::DocumentMut) -> Result<Value, String> {
    let provider_item = doc
        .get("model_providers")
        .and_then(|mp| mp.get("chatgpt_desktop"))
        .ok_or_else(|| {
            "missing [model_providers.chatgpt_desktop] in chatgpt.config.toml".to_owned()
        })?;
    let provider_json = toml_item_to_json(provider_item)
        .ok_or_else(|| "cannot serialize [model_providers.chatgpt_desktop]".to_owned())?;
    let mut cfg = Map::new();
    cfg.insert(
        "model_providers".to_owned(),
        json!({ "chatgpt_desktop": provider_json }),
    );
    if let Some(cat) = doc.get("model_catalog_json").and_then(toml_item_to_json) {
        cfg.insert("model_catalog_json".to_owned(), cat);
    }
    Ok(Value::Object(cfg))
}

/// The attach binds a chat through the Control plane, so its Responses route
/// must point to the same listener rather than just sharing a provider id.
fn verify_response_route(url: Option<&str>, endpoint: &LoopbackEndpoint) -> Result<(), String> {
    let matches = url
        .map(|url| url.trim_end_matches('/'))
        .and_then(|url| url.strip_suffix("/v1"))
        .and_then(|origin| origin.strip_prefix("http://"))
        .and_then(|address| address.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|addr| addr == endpoint.addr);
    if !matches {
        return Err(
            "chatgpt_desktop Responses route does not match the selected Control endpoint"
                .to_owned(),
        );
    }
    Ok(())
}

fn verify_launch_route(
    doc: &toml_edit::DocumentMut,
    native_default: Option<&str>,
    native_default_locked: bool,
    native_url: Option<&str>,
    endpoint: &LoopbackEndpoint,
) -> Result<(), String> {
    // Only explicit profile leaves override the daemon's native base values.
    // Do not parse config.toml or reconstruct Codex's configuration stack.
    let selected = match doc.get("model_provider") {
        Some(value) => value.as_str(),
        None => native_default,
    };
    // A required native selection takes precedence even over an otherwise
    // valid user overlay; a non-user-editable default cannot attest a switch.
    if selected != Some("chatgpt_desktop") || (native_default_locked && native_default != selected)
    {
        return Err("cannot verify model_provider in the chatgpt launch profile".to_owned());
    }
    let mut item = doc.as_item();
    for key in ["model_providers", "chatgpt_desktop", "base_url"] {
        match item.get(key) {
            Some(next) => item = next,
            None if item.is_table_like() => return verify_response_route(native_url, endpoint),
            None => return verify_response_route(None, endpoint),
        }
    }
    verify_response_route(item.as_str(), endpoint)
}

fn resolve_dispatch_route(
    client: &mut DaemonClient,
    codex_home: &Path,
    endpoint: &LoopbackEndpoint,
    for_launch: bool,
) -> Result<Option<Value>, String> {
    let listed = client
        .list_model_providers()
        .map_err(|_| "cannot verify model providers on the selected daemon".to_owned())?;
    resolve_listed_route(&listed, codex_home, endpoint, for_launch)
}

fn resolve_listed_route(
    listed: &Value,
    codex_home: &Path,
    endpoint: &LoopbackEndpoint,
    for_launch: bool,
) -> Result<Option<Value>, String> {
    let rows = listed
        .get("data")
        .or_else(|| listed.get("providers"))
        .and_then(Value::as_array)
        .ok_or_else(|| "invalid model provider list for the selected daemon".to_owned())?;
    let mut providers = rows.iter().filter(|row| {
        row.as_str()
            .or_else(|| row.get("id").and_then(Value::as_str))
            == Some("chatgpt_desktop")
    });
    let listed_provider = providers.next();
    let native_url = listed_provider.and_then(|row| row.get("baseUrl").and_then(Value::as_str));
    if listed_provider.is_some() {
        if providers.next().is_some() {
            return Err("selected daemon reports ambiguous chatgpt_desktop providers".to_owned());
        }
        verify_response_route(native_url, endpoint)?;
        if !for_launch {
            return Ok(None);
        }
    }
    let doc = read_chatgpt_profile(codex_home)?;
    if for_launch {
        verify_launch_route(
            &doc,
            listed.get("defaultProviderId").and_then(Value::as_str),
            listed.get("canChangeDefault").and_then(Value::as_bool) == Some(false),
            native_url,
            endpoint,
        )?;
    }
    if listed_provider.is_some() {
        return Ok(None);
    }
    let config = thread_config_from_profile(&doc)?;
    verify_response_route(
        config["model_providers"]["chatgpt_desktop"]["base_url"].as_str(),
        endpoint,
    )?;
    Ok(Some(config))
}

fn verify_binding_attachable(binding: &Value, chat_id: &str) -> Result<(), String> {
    if let Some(pending) = binding["pending_lane"].as_str() {
        return Err(format!(
            "chat {chat_id} has unresolved pending lane '{pending}'; observe before attaching"
        ));
    }
    Ok(())
}

fn connect_daemon(codex_home: &Path, tmpdir: &Path) -> Result<DaemonClient, String> {
    DaemonClient::connect(
        codex_home,
        tmpdir,
        Duration::from_secs(30),
        "codex-ext",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|e| {
        format!(
            "official codex app-server daemon not available for {}: {e}",
            codex_home.display()
        )
    })
}

fn verify_core_thread(
    client: &mut DaemonClient,
    thread_id: &str,
    codex_home: &Path,
) -> Result<(), String> {
    let raw = client.read_thread_raw(thread_id, false).map_err(|e| {
        format!(
            "cannot verify bound Core thread {thread_id} in {}: {e}",
            codex_home.display()
        )
    })?;
    verify_readback(&raw, thread_id)
}

fn verify_readback(raw: &Value, thread_id: &str) -> Result<(), String> {
    let thread = raw.get("thread").unwrap_or(raw);
    if thread.get("id").and_then(Value::as_str) != Some(thread_id) {
        return Err("bound Core thread identity could not be confirmed".to_owned());
    }
    let mp = thread
        .get("modelProvider")
        .or_else(|| thread.get("model_provider"))
        .and_then(Value::as_str);
    if mp != Some("chatgpt_desktop") {
        return Err(
            "bound Core thread provider could not be confirmed as chatgpt_desktop".to_owned(),
        );
    }
    Ok(())
}

fn resume_bound_chat(
    paths: &ExtPaths,
    endpoint: &LoopbackEndpoint,
    chat_id: &str,
    core_thread_id: &str,
    binding: &Value,
    no_launch: bool,
) -> Result<i32, String> {
    let mut client = connect_daemon(&paths.shared_home, &paths.tmpdir)?;
    verify_core_thread(&mut client, core_thread_id, &paths.shared_home)?;
    if !no_launch {
        resolve_dispatch_route(&mut client, &paths.shared_home, endpoint, true)?;
    }
    client.close();
    if no_launch {
        println!(
            "{}",
            json!({
                "state": "bound",
                "chat_id": chat_id,
                "core_thread_id": core_thread_id,
                "binding": binding
            })
        );
        return Ok(0);
    }
    run_launcher(
        paths,
        ProfileTarget::Default,
        Some("chatgpt".to_owned()),
        vec![
            OsString::from("-p"),
            OsString::from("chatgpt"),
            OsString::from("resume"),
            OsString::from(core_thread_id),
        ],
    )
}

pub fn run_chat_cli(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let Some(chat_id) = args.first().map(String::as_str) else {
        return Err(
            "usage: cdx chat <CHAT_ID> [--prompt <TEXT>] [--model <MODEL>] [--effort <EFFORT>] [--no-launch]"
                .to_owned(),
        );
    };
    if !is_safe_id(chat_id) {
        return Err(format!("invalid chat_id '{chat_id}'"));
    }
    let mut prompt: Option<String> = None;
    let mut model: Option<String> = None;
    let mut effort: Option<String> = None;
    let mut no_launch = false;
    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--prompt" | "-m" => {
                i += 1;
                prompt = Some(
                    args.get(i)
                        .ok_or_else(|| "--prompt requires a value".to_owned())?
                        .clone(),
                );
            }
            "--model" => {
                i += 1;
                model = Some(
                    args.get(i)
                        .ok_or_else(|| "--model requires a value".to_owned())?
                        .clone(),
                );
            }
            "--effort" => {
                i += 1;
                effort = Some(
                    args.get(i)
                        .ok_or_else(|| "--effort requires a value".to_owned())?
                        .clone(),
                );
            }
            "--no-launch" => no_launch = true,
            other => return Err(format!("unknown option for cdx chat: {other}")),
        }
        i += 1;
    }

    let codex_home = paths.shared_home.clone();
    let (endpoint, token) = resolve_provider(paths)?;
    let doc = fetch_chat_binding(&endpoint, &token, chat_id, 5)?;
    let binding = &doc["binding"];
    verify_binding_attachable(binding, chat_id)?;

    if let Some(existing_core) = binding["core"].as_str().filter(|s| !s.is_empty()) {
        return resume_bound_chat(paths, &endpoint, chat_id, existing_core, binding, no_launch);
    }

    let account = binding["account"].as_str().unwrap_or("default");
    let _lock = acquire_chat_attach_lock(paths, account, chat_id)?;

    // Re-read inside lock to prevent concurrent duplicate thread/start.
    let doc = fetch_chat_binding(&endpoint, &token, chat_id, 1)?;
    let binding = &doc["binding"];
    verify_binding_attachable(binding, chat_id)?;
    if binding["account"].as_str().unwrap_or("default") != account {
        return Err(format!("chat {chat_id} account changed during attach"));
    }
    if let Some(existing_core) = binding["core"].as_str().filter(|s| !s.is_empty()) {
        return resume_bound_chat(paths, &endpoint, chat_id, existing_core, binding, no_launch);
    }

    let first_prompt = prompt
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "chat {chat_id} is not yet bound to a Codex thread; pass --prompt <TEXT> to bind and send the first follow-up turn"
            )
        })?;

    let mut client = connect_daemon(&codex_home, &paths.tmpdir)?;
    let extra_config = resolve_dispatch_route(&mut client, &codex_home, &endpoint, !no_launch)?;
    let cwd = env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| codex_home.display().to_string());
    let req = DispatchTurnRequest {
        thread_id: None,
        default_cwd: &cwd,
        cwd: Some(&cwd),
        prompt: &first_prompt,
        model: model.as_deref(),
        model_provider: Some("chatgpt_desktop"),
        reasoning_effort: effort.as_deref(),
        approval_policy: None,
        config: extra_config.as_ref(),
    };
    let outcome = client.dispatch_turn(&req, |new_tid| {
        put_chat_binding(&endpoint, &token, chat_id, binding, new_tid).map(|_| ())
    });
    client.close();
    let outcome = match outcome {
        Ok(out) => out,
        Err(DispatchTurnError::BeforeTurnFailed { thread_id, detail }) => {
            return Err(format!(
                "created Core thread {thread_id}, but binding could not be confirmed. No follow-up was submitted. Check the binding before retrying. {detail}"
            ));
        }
        Err(DispatchTurnError::TurnStartRpcFailed { thread_id, detail }) => {
            return Err(format!(
                "chat {chat_id} is bound to Core thread {thread_id}. Codex rejected the follow-up: {detail}"
            ));
        }
        Err(DispatchTurnError::Uncertain {
            thread_id: Some(thread_id),
            code,
            detail,
        }) => {
            return Err(format!(
                "chat {chat_id} is bound to Core thread {thread_id}. Follow-up acceptance is unknown. Check that conversation before resending. {code}: {detail}"
            ));
        }
        Err(DispatchTurnError::Uncertain {
            thread_id: None,
            code,
            detail,
        }) => {
            return Err(format!(
                "Core thread creation could not be confirmed for chat {chat_id}. Check Codex for the new thread before retrying. {code}: {detail}"
            ));
        }
        Err(DispatchTurnError::PreDispatch { code, detail }) => {
            return Err(format!(
                "could not start attachment for chat {chat_id}: {code}: {detail}"
            ));
        }
        Err(DispatchTurnError::ThreadStartRpcFailed(detail)) => {
            return Err(format!(
                "Codex rejected thread creation for chat {chat_id}: {detail}"
            ));
        }
    };

    if no_launch {
        println!(
            "{}",
            json!({
                "state": "started",
                "chat_id": chat_id,
                "core_thread_id": outcome.thread_id,
                "turn_id": outcome.turn_id
            })
        );
        return Ok(0);
    }
    run_launcher(
        paths,
        ProfileTarget::Default,
        Some("chatgpt".to_owned()),
        vec![
            OsString::from("-p"),
            OsString::from("chatgpt"),
            OsString::from("resume"),
            OsString::from(&outcome.thread_id),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn responses_route_is_the_same_literal_listener_with_v1_path() {
        let endpoint = parse_loopback_base_url("http://127.0.0.1:4319").unwrap();
        assert!(verify_response_route(Some("http://127.0.0.1:4319/v1"), &endpoint).is_ok());
        assert!(verify_response_route(Some("http://127.0.0.1:4319/v1/"), &endpoint).is_ok());
        assert!(verify_response_route(Some("http://127.0.0.1:4320/v1"), &endpoint).is_err());
        assert!(verify_response_route(Some("http://127.0.0.1:4319"), &endpoint).is_err());
        assert!(verify_response_route(None, &endpoint).is_err());
    }

    #[test]
    fn unsettled_binding_is_not_attachable_even_when_it_has_a_core_thread() {
        let settled = json!({"core": "test-thread", "pending_lane": null});
        let pending = json!({"core": "test-thread", "pending_lane": "ordinary-test-lane"});
        assert!(verify_binding_attachable(&settled, "chat").is_ok());
        assert!(verify_binding_attachable(&pending, "chat").is_err());
    }

    #[test]
    fn launch_checks_the_selected_profile_even_when_the_daemon_lists_the_provider() {
        let dir = env::temp_dir().join(format!("cdx-attach-profile-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let endpoint = parse_loopback_base_url("http://127.0.0.1:4319").unwrap();
        let listed =
            json!({"data":[{"id":"chatgpt_desktop","baseUrl":"http://127.0.0.1:4319/v1"}]});
        let absent = json!({"data":[]});
        for (id, port, allowed) in [
            ("chatgpt_desktop", 4319, true),
            ("chatgpt_desktop", 4320, false),
            ("other_fixture", 4319, false),
        ] {
            fs::write(dir.join("chatgpt.config.toml"),format!(
                "model_provider='{id}'\n[model_providers.chatgpt_desktop]\nbase_url='http://127.0.0.1:{port}/v1'\n")).unwrap();
            for (catalog, fallback) in [(&listed, false), (&absent, true)] {
                let actual = resolve_listed_route(catalog, &dir, &endpoint, true);
                assert_eq!(actual.is_ok(), allowed);
                if let Ok(config) = actual {
                    assert_eq!(config.is_some(), fallback);
                }
            }
            // The CLI-only overlay is irrelevant when no TUI will be launched.
            assert!(resolve_listed_route(&listed, &dir, &endpoint, false)
                .unwrap()
                .is_none());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn omitted_profile_leaves_inherit_the_native_daemon_route() {
        let origin = "http://127.0.0.1:4319";
        let endpoint = parse_loopback_base_url(origin).unwrap();
        for (overlay, native_default, locked, allowed) in [
            ("model='fixture'", Some("chatgpt_desktop"), false, true),
            (
                "model_provider='chatgpt_desktop'",
                Some("openai"),
                false,
                true,
            ),
            (
                "model_provider='chatgpt_desktop'",
                Some("openai"),
                true,
                false,
            ),
            ("model='fixture'", Some("openai"), false, false),
            (
                "model_provider=false",
                Some("chatgpt_desktop"),
                false,
                false,
            ),
            (
                "model_providers=false",
                Some("chatgpt_desktop"),
                false,
                false,
            ),
            (
                "model_providers.chatgpt_desktop.base_url=false",
                Some("chatgpt_desktop"),
                false,
                false,
            ),
        ] {
            let doc: toml_edit::DocumentMut = overlay.parse().unwrap();
            assert_eq!(
                verify_launch_route(
                    &doc,
                    native_default,
                    locked,
                    Some("http://127.0.0.1:4319/v1"),
                    &endpoint
                )
                .is_ok(),
                allowed,
                "{overlay}"
            );
            assert!(
                verify_launch_route(&doc, native_default, locked, None, &endpoint).is_err(),
                "{overlay}"
            );
        }
    }

    #[test]
    fn bound_readback_requires_the_original_thread_and_its_provider() {
        let original = json!({"thread":{"id":"fixture-a","modelProvider":"chatgpt_desktop"}});
        assert!(verify_readback(&original, "fixture-a").is_ok());
        assert!(verify_readback(&original, "fixture-b").is_err());
        assert!(verify_readback(&json!({"thread":{"id":"fixture-a"}}), "fixture-a").is_err());
        assert!(verify_readback(
            &json!({"thread":{"id":"fixture-a","modelProvider":"other"}}),
            "fixture-a"
        )
        .is_err());
    }

    #[test]
    fn loads_chatgpt_desktop_config_from_chatgpt_config_toml() {
        let dir = env::temp_dir().join(format!("cdx-chat-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            dir.join("chatgpt.config.toml"),
            r#"
model_catalog_json = "/tmp/model-catalog.json"

[model_providers.chatgpt_desktop]
name = "ChatGPT Desktop"
base_url = "http://127.0.0.1:4319/v1"
wire_api = "responses"
"#,
        )
        .unwrap();
        let cfg = thread_config_from_profile(&read_chatgpt_profile(&dir).unwrap()).unwrap();
        assert_eq!(
            cfg["model_providers"]["chatgpt_desktop"]["base_url"],
            "http://127.0.0.1:4319/v1"
        );
        assert_eq!(cfg["model_catalog_json"], "/tmp/model-catalog.json");
        let _ = fs::remove_dir_all(&dir);
    }
}
