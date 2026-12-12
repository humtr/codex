//! `chatgpt-provider` — ChatGPT Desktop Provider.
//!
//! Single CDP pipe owner + clean-room `page_driver.js` + `/v1/responses` (for
//! `codex -p chatgpt`) + authenticated local `/control/*` (for `@TermuxChatGPT`).
//! Zero DDPE, zero MCP server, zero `shared_server`, zero Wrapper coupling.

mod chatgpt_control;

mod catalog;
mod cdp;
mod compaction;
mod config;
mod control;
mod driver;
mod error;
mod host;
mod maintenance;
mod presentation;
mod responses;
mod server;
mod session;
mod stream;
mod supervisor;
mod turn;
mod viewer;

use crate::config::{load_or_create_control_token, user_home, ProviderConfig};
use crate::driver::{CdpDriver, DriverBackend};
use crate::error::Result;
#[cfg(test)]
use crate::server::build_router;
use crate::server::build_router_with_threads;
use crate::viewer::ViewerSlot;
use serde_json::json;
use std::env;
use std::future::IntoFuture;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::signal::unix::{signal, SignalKind};

fn print_help() {
    println!(
        "chatgpt-provider {} — ChatGPT Desktop Provider\n\n\
         Usage:\n\
         \x20 chatgpt-provider serve [--config <path>] [--bind 127.0.0.1:<port>] [--state <dir>] [--rootfs <dir>] [--eager-host]\n\
         \x20 chatgpt-provider status [--config <path>]\n\
         \x20 chatgpt-provider print-codex-profile [--config <path>] [--state <dir>] [--bind 127.0.0.1:4319] [--model auto]\n\
         \x20 chatgpt-provider --version | --help",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = if args.first().is_some_and(|arg| arg == "host-supervisor") {
        supervisor::run(&args[1..])
    } else {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                crate::error::ProviderError::internal("runtime_start_failed", error.to_string())
            })
            .and_then(|runtime| runtime.block_on(run()))
    };
    if let Err(err) = result {
        eprintln!("chatgpt-provider: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            print_help();
            Ok(())
        }
        Some("-V" | "--version") => {
            println!("chatgpt-provider {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("binding-reader-level") => {
            println!("{}", session::BINDING_READER_LEVEL);
            Ok(())
        }
        Some("print-codex-profile") => {
            let home = user_home()?;
            let mut cfg_path: Option<PathBuf> = None;
            let mut state_override: Option<PathBuf> = None;
            let mut bind = "127.0.0.1:4319".to_owned();
            let mut model = "auto".to_owned();
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--config" if i + 1 < args.len() => {
                        cfg_path = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--state" if i + 1 < args.len() => {
                        state_override = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--bind" if i + 1 < args.len() => {
                        bind = args[i + 1].clone();
                        i += 2;
                    }
                    "--model" if i + 1 < args.len() => {
                        model = args[i + 1].clone();
                        i += 2;
                    }
                    // Existing installers already pass this option.
                    "--standalone" => i += 1,
                    other => {
                        eprintln!("chatgpt-provider: unknown flag '{other}'");
                        std::process::exit(2);
                    }
                }
            }
            let cfg = ProviderConfig::load_or_default(cfg_path.as_deref(), &home)?;
            let state_dir = state_override.unwrap_or_else(|| cfg.state_dir(&home));
            let catalog_path = state_dir.join("model-catalog.json");
            print!("{}", format_codex_profile(&bind, &model, &catalog_path));
            if cfg.model.compaction.is_some() {
                let key = "hooks";
                let executable = std::env::var("PREFIX")
                    .map(|prefix| format!("{prefix}/bin/chatgpt-provider"))
                    .unwrap_or_else(|_| "chatgpt-provider".to_owned());
                let config_path = cfg_path.unwrap_or_else(|| ProviderConfig::default_path(&home));
                let quote = |arg: &str| format!("'{}'", arg.replace('\'', "'\\''"));
                let command = format!(
                    "{} post-compact --config {} --state {} --bind {}",
                    quote(&executable),
                    quote(&config_path.to_string_lossy()),
                    quote(&state_dir.to_string_lossy()),
                    quote(&bind)
                );
                println!("\n[[{key}.PostCompact]]\nmatcher = \"manual\"\n[[{key}.PostCompact.hooks]]\ntype = \"command\"\ntimeout = 160\ncommand = {}", json!(command));
            }
            Ok(())
        }
        Some("post-compact") => {
            let home = user_home()?;
            let rest = &args[1..];
            let path = parse_opt_path(rest, "--config");
            let mut cfg = ProviderConfig::load_or_default(path.as_deref(), &home)?;
            if let Some(bind) = rest.windows(2).find(|pair| pair[0] == "--bind") {
                cfg.server.bind = bind[1].clone();
            }
            let state = parse_opt_path(rest, "--state").unwrap_or_else(|| cfg.state_dir(&home));
            compaction::post_compact(&cfg, &state)
        }
        Some("status") => {
            let home = user_home()?;
            let cfg_path = parse_opt_path(&args[1..], "--config");
            let cfg = ProviderConfig::load_or_default(cfg_path.as_deref(), &home)?;
            let rootfs = cfg.resolved_rootfs(&home);
            let profile = cfg.profile_dir(&home);
            let state_dir = cfg.state_dir(&home);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "bind": cfg.server.bind,
                    "rootfs": rootfs.display().to_string(),
                    "rootfs_ready": rootfs.join("usr/bin/chatgpt").is_file() && rootfs.join("usr/lib/chatgpt/resources/app.asar").is_file(),
                    "profile_dir": profile.display().to_string(),
                    "profile_exists": profile.is_dir(),
                    "state_dir": state_dir.display().to_string(),
                    "control_token_exists": state_dir.join("control.token").is_file(),
                    "default_model": cfg.model.default,
                }))
                .unwrap()
            );
            Ok(())
        }
        Some("serve") => {
            let home = user_home()?;
            let mut cfg_path: Option<PathBuf> = None;
            let mut bind_override: Option<String> = None;
            let mut state_override: Option<PathBuf> = None;
            let mut rootfs_override: Option<PathBuf> = None;
            let mut eager_override = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--config" if i + 1 < args.len() => {
                        cfg_path = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--bind" if i + 1 < args.len() => {
                        bind_override = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--state" if i + 1 < args.len() => {
                        state_override = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--rootfs" if i + 1 < args.len() => {
                        rootfs_override = Some(PathBuf::from(&args[i + 1]));
                        i += 2;
                    }
                    "--eager-host" => {
                        eager_override = true;
                        i += 1;
                    }
                    other => {
                        eprintln!("chatgpt-provider: unknown serve argument '{other}'");
                        std::process::exit(2);
                    }
                }
            }
            let mut cfg = ProviderConfig::load_or_default(cfg_path.as_deref(), &home)?;
            if let Some(b) = bind_override {
                cfg.server.bind = b;
            }
            if let Some(s) = state_override {
                cfg.server.state_dir = Some(s);
            }
            if let Some(r) = rootfs_override {
                cfg.host.rootfs = Some(r);
            }
            if eager_override {
                cfg.host.eager_start = true;
            }
            cfg.validate()?;

            let state_dir = cfg.state_dir(&home);
            let catalog_path = state_dir.join("model-catalog.json");
            let parallel_tool_calls = false;
            if !catalog_path.exists() {
                let fallback = crate::responses::build_codex_model_catalog(
                    &crate::responses::fallback_catalog_models(&cfg.model),
                    &cfg.model,
                    parallel_tool_calls,
                );
                if let Err(err) =
                    crate::responses::sync_model_catalog_file(&catalog_path, &fallback)
                {
                    eprintln!(
                        "chatgpt-provider: warning: failed to seed {}: {err}",
                        catalog_path.display()
                    );
                }
            } else if let Ok(mut catalog) = std::fs::read(&catalog_path).and_then(|bytes| {
                serde_json::from_slice::<serde_json::Value>(&bytes).map_err(std::io::Error::other)
            }) {
                crate::responses::normalize_catalog(&mut catalog, parallel_tool_calls);
                if let Err(err) = crate::responses::sync_model_catalog_file(&catalog_path, &catalog)
                {
                    eprintln!(
                        "chatgpt-provider: warning: failed to update {}: {err}",
                        catalog_path.display()
                    );
                }
            }
            let (token_path, token) = load_or_create_control_token(&state_dir)?;
            let response_state = cfg.response_state_dir(&home);
            config::ensure_private_dir(&response_state)?;
            let threads = crate::responses::ResponseThreadMap::open(&response_state)?;
            if threads.corrupt_row_count() > 0 {
                eprintln!(
                    "chatgpt-provider: warning: isolated {} corrupt session binding row(s) under {}",
                    threads.corrupt_row_count(),
                    response_state.display()
                );
            }
            let listener = TcpListener::bind(&cfg.server.bind).await.map_err(|e| {
                crate::error::ProviderError::unavailable(
                    "bind_failed",
                    format!("failed to bind {}: {e}", cfg.server.bind),
                )
            })?;
            let local_addr = listener.local_addr().map_err(|e| {
                crate::error::ProviderError::internal("local_addr_failed", e.to_string())
            })?;
            let viewer_slot: ViewerSlot = Arc::new(RwLock::new(None));
            let driver = CdpDriver::new(
                cfg.clone(),
                home,
                local_addr.port(),
                Arc::clone(&viewer_slot),
            );

            let register = |kind| {
                signal(kind).map_err(|error| {
                    crate::error::ProviderError::internal(
                        "shutdown_signal_failed",
                        error.to_string(),
                    )
                })
            };
            let (mut terminate, mut interrupt) = (
                register(SignalKind::terminate())?,
                register(SignalKind::interrupt())?,
            );
            let stopping = async {
                tokio::select! {
                    _ = terminate.recv() => {}
                    _ = interrupt.recv() => {}
                }
            };
            tokio::pin!(stopping);

            if cfg.host.eager_start {
                tokio::select! {
                    biased;
                    _ = &mut stopping => return driver.shutdown().await,
                    result = driver.restart_host() => { result?; }
                }
                if let Ok(st) = driver.catalog_status().await {
                    crate::responses::sync_catalog_from_status(
                        Some(&catalog_path),
                        &st,
                        &cfg.model,
                        parallel_tool_calls,
                    );
                }
            }

            let driver_dyn: Arc<dyn DriverBackend> = driver.clone();
            let sse_idle = cfg.server.sse_idle_timeout();
            let app = build_router_with_threads(
                driver_dyn,
                cfg.model,
                cfg.history,
                cfg.mcp,
                token,
                viewer_slot,
                threads,
                Some(catalog_path),
                sse_idle,
            );
            eprintln!(
                "chatgpt-provider {} listening on http://{} (control token: {})",
                env!("CARGO_PKG_VERSION"),
                local_addr,
                token_path.display()
            );
            let (close, closed) = tokio::sync::oneshot::channel();
            let server = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = closed.await;
                })
                .into_future();
            tokio::pin!(server);
            let serve_res = tokio::select! {
                result = &mut server => {
                    driver.shutdown().await?;
                    result
                }
                _ = &mut stopping => {
                    driver.begin_shutdown();
                    let _ = close.send(());
                    let (http, host) = tokio::join!(
                        tokio::time::timeout(Duration::from_secs(2), &mut server),
                        driver.shutdown(),
                    );
                    host?;
                    http.unwrap_or(Ok(()))
                }
            };
            serve_res.map_err(|e| {
                crate::error::ProviderError::internal("server_error", e.to_string())
            })?;
            Ok(())
        }
        Some(other) => {
            eprintln!("chatgpt-provider: unknown subcommand '{other}' (try --help)");
            std::process::exit(2);
        }
    }
}

fn parse_opt_path(args: &[String], flag: &str) -> Option<PathBuf> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(PathBuf::from(&args[i + 1]));
        }
        i += 1;
    }
    None
}

fn format_codex_profile(bind: &str, model: &str, catalog_path: &Path) -> String {
    let cat = json!(catalog_path.to_string_lossy());
    format!(
        "# Standalone Codex provider config (`~/.codex/chatgpt.config.toml`) for `!cdx provider chatgpt`\n\
         model = \"{model}\"\n\
         model_provider = \"chatgpt_desktop\"\n\
         model_catalog_json = {cat}\n\
         model_reasoning_summary = \"auto\"\n\n\
         [model_providers.chatgpt_desktop]\n\
         name = \"ChatGPT Desktop\"\n\
         base_url = \"http://{bind}/v1\"\n\
         wire_api = \"responses\"\n\
         requires_openai_auth = false\n\
         supports_websockets = false\n\
         request_max_retries = 0\n\
         stream_max_retries = 0\n\n\
         [model_providers.chatgpt_desktop.capabilities]\n\
         remote_compaction = \"unsupported\"\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::BoxFuture;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use serde_json::{json, Value};
    use std::sync::Mutex;
    use std::time::Duration;
    use tower_like::oneshot;

    struct MockDriver {
        last_send: Mutex<Option<Value>>,
        last_observe: Mutex<Option<Value>>,
        reply: Value,
        host_is_running: bool,
        catalog_status_calls: std::sync::atomic::AtomicUsize,
        catalog_status_override: Option<Value>,
        project_list_calls: std::sync::atomic::AtomicUsize,
        project_create_calls: std::sync::atomic::AtomicUsize,
        native_fixture_calls: std::sync::atomic::AtomicUsize,
        test_hold: Option<Arc<tokio::sync::Semaphore>>,
    }

    impl MockDriver {
        fn new(reply: Value) -> Arc<Self> {
            Arc::new(Self {
                last_send: Mutex::new(None),
                last_observe: Mutex::new(None),
                reply,
                host_is_running: true,
                catalog_status_calls: std::sync::atomic::AtomicUsize::new(0),
                catalog_status_override: None,
                project_list_calls: std::sync::atomic::AtomicUsize::new(0),
                project_create_calls: std::sync::atomic::AtomicUsize::new(0),
                native_fixture_calls: std::sync::atomic::AtomicUsize::new(0),
                test_hold: None,
            })
        }

        fn model_route(host_is_running: bool, status: Value) -> Arc<Self> {
            Arc::new(Self {
                last_send: Mutex::new(None),
                last_observe: Mutex::new(None),
                reply: json!({"state":"settled"}),
                host_is_running,
                catalog_status_calls: std::sync::atomic::AtomicUsize::new(0),
                catalog_status_override: Some(status),
                project_list_calls: std::sync::atomic::AtomicUsize::new(0),
                project_create_calls: std::sync::atomic::AtomicUsize::new(0),
                native_fixture_calls: std::sync::atomic::AtomicUsize::new(0),
                test_hold: None,
            })
        }
    }

    // The substituted native owner must traverse the actual row admission
    // boundary as well. Fixture IDs are synthetic; production never derives
    // missing remote identity from a reply string.
    fn fixture_dispatch(
        params: &Value,
        binding: Option<&crate::session::ThreadLease>,
        mut reply: Value,
    ) -> Result<Value> {
        // Synthetic owners in the older transport fixtures supply literal
        // answers/summaries. Give those literals explicit public source IDs.
        if reply["state"] == "settled" && reply.get("items").is_none() {
            let mut items = Vec::new();
            for (field, id, kind) in [
                ("reasoning_summary", "fixture-summary", "reasoning_summary"),
                ("assistant_text", "fixture-answer", "answer"),
            ] {
                if let Some(text) = reply[field].as_str().filter(|s| !s.is_empty()) {
                    items.push(json!({"id":id,"kind":kind,"text":text}));
                }
            }
            reply["items"] = json!(items);
        }
        let Some(binding) = binding else {
            return Ok(reply);
        };
        let lane = params["lane_id"].as_str().unwrap();
        reply["lane_id"] = json!(lane);
        if !matches!(
            reply["state"].as_str(),
            Some("settled" | "stopped" | "failed")
        ) {
            return Ok(reply);
        }
        let row = binding.entry().unwrap();
        let pending = row.sending.as_ref().unwrap();
        let initial_chat = params["chat_id"].as_str().map(str::to_owned);
        let mut identity = crate::session::DispatchIdentity {
            account_id: reply["account_id"]
                .as_str()
                .or(params["expected_account_id"].as_str())
                .unwrap_or("fixture-account")
                .to_owned(),
            project_id: params["project_id"].as_str().map(str::to_owned),
            chat_id: initial_chat.clone(),
            user_message_id: params["native_candidate"]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "user" && m["hidden"] != true)
                .unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned(),
            parent_message_id: params["native_candidate"]["parent_message_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        };
        assert_eq!(
            pending.user_message_id.as_deref(),
            Some(identity.user_message_id.as_str())
        );
        binding.refine_identity(lane, &identity)?;
        let mut chat = initial_chat
            .clone()
            .or_else(|| reply["chat_id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("fixture-{lane}"));
        // Fixture compaction really opens a new conversation.
        if initial_chat.is_none() && !row.chat_id.is_empty() && row.chat_id == chat {
            chat = format!("{chat}-{lane}");
        }
        identity.chat_id = Some(chat.clone());
        binding.refine_identity(lane, &identity)?;
        reply["chat_id"] = json!(chat);
        reply["account_id"] = json!(identity.account_id);
        reply["project_id"] = json!(identity.project_id);
        reply["user_message_id"] = json!(identity.user_message_id);
        reply["parent_message_id"] = json!(identity.parent_message_id);
        Ok(reply)
    }

    impl DriverBackend for MockDriver {
        fn host_running(&self) -> BoxFuture<'_, bool> {
            let running = self.host_is_running;
            Box::pin(async move { running })
        }
        fn status(&self) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async {
                Ok(json!({"state":"ok","auth_state":"authenticated","host_running":true}))
            })
        }
        fn catalog_status(&self) -> BoxFuture<'_, Result<Value>> {
            if !self.host_is_running {
                return Box::pin(async {
                    Ok(
                        json!({"state":"ok","host_running":false,"auth_state":"host_stopped","models":[]}),
                    )
                });
            }
            self.catalog_status_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(status) = self.catalog_status_override.clone() {
                return Box::pin(async move { Ok(status) });
            }
            self.status()
        }
        fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async {
                Ok(json!({"state":"ok","chats":[{"id":"c1","title":"Demo"}],"next_cursor":null}))
            })
        }
        fn read_chat(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move { Ok(json!({"state":"ok","chat_id":p["chat_id"],"messages":[]})) })
        }
        fn rename_chat(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(
                async move { Ok(json!({"state":"ok","chat_id":p["chat_id"],"title":p["title"]})) },
            )
        }
        fn list_projects(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
            self.project_list_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async {
                Ok(
                    json!({"state":"ok","account_id":self.reply["account_id"].as_str().unwrap_or("fixture-account"),"projects":[{"id":"p1","name":"Work"}],"next_cursor":null}),
                )
            })
        }
        fn read_project(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(
                async move { Ok(json!({"state":"ok","project_id":p["project_id"],"chats":[]})) },
            )
        }
        fn create_project(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            self.project_create_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                Ok(
                    json!({"state":"ok","account_id":self.reply["account_id"].as_str().unwrap_or("fixture-account"),"project_id":"p2","name":p["name"]}),
                )
            })
        }
        fn send_message<'a>(
            &'a self,
            p: Value,
            events: Option<crate::cdp::LaneSender>,
            binding: Option<&'a crate::session::ThreadLease>,
            stop: Option<tokio::sync::watch::Receiver<bool>>,
        ) -> BoxFuture<'a, Result<Value>> {
            use crate::cdp::{StreamEvent, StreamItemKind};
            *self.last_send.lock().unwrap() = Some(p.clone());
            let reply = self.reply.clone();
            Box::pin(async move {
                if let Some(hold) = &self.test_hold {
                    hold.acquire().await.unwrap().forget();
                }
                if reply["test_deadline_identity"] == true {
                    return crate::driver::fixture_identity_at_delivery_deadline(
                        &p,
                        binding.unwrap(),
                        stop,
                    )
                    .await;
                }
                if let Some(mode) = reply["test_native_fixture"].as_str() {
                    self.native_fixture_calls
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    return crate::driver::fixture_page_driver_stream(
                        &p,
                        mode,
                        events,
                        binding,
                        stop,
                        Duration::from_millis(reply["test_gap_ms"].as_u64().unwrap_or(0)),
                    )
                    .await;
                }
                let reply = fixture_dispatch(&p, binding, reply)?;
                if let (Some(tx), Some(snapshots)) = (events, reply["test_snapshots"].as_array()) {
                    for (idx, snapshot) in snapshots.iter().enumerate() {
                        let event = if let Some(raw_ev) = snapshot.get("event") {
                            serde_json::from_value::<StreamEvent>(raw_ev.clone()).unwrap()
                        } else {
                            let kind_str = snapshot["kind"].as_str().unwrap_or("answer");
                            let text = snapshot["text"].as_str().unwrap_or("").to_owned();
                            let committed = snapshot
                                .get("committed")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            let item_id = snapshot
                                .get("item_id")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned)
                                .unwrap_or_else(|| format!("{kind_str}_{idx}"));
                            let item_kind = match kind_str {
                                "reasoning" | "reasoning_summary" => {
                                    StreamItemKind::ReasoningSummary
                                }
                                "commentary" => StreamItemKind::Commentary,
                                "partial_answer" => StreamItemKind::PartialAnswer,
                                _ => StreamItemKind::Answer,
                            };
                            StreamEvent::ItemUpsert {
                                item_id,
                                item_kind,
                                text,
                                committed,
                                streamable: snapshot["streamable"].as_bool().unwrap_or(false),
                                order: serde_json::from_value(snapshot["order"].clone()).unwrap(),
                            }
                        };
                        tx.send_nonblocking(event);
                        let delay_ms = snapshot
                            .get("delay_ms")
                            .and_then(Value::as_u64)
                            .unwrap_or_else(|| reply["test_delay_ms"].as_u64().unwrap_or(125_000));
                        if delay_ms > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                        }
                    }
                }
                Ok(reply)
            })
        }

        fn observe_chat(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            *self.last_observe.lock().unwrap() = Some(p.clone());
            let observation = self.reply.get("test_observation").cloned();
            let graph_fixture = self.reply["test_control_graph"] == true;
            Box::pin(async move {
                if graph_fixture {
                    let output = std::process::Command::new("node")
                        .current_dir(env!("CARGO_MANIFEST_DIR"))
                        .args(["--test", "--test-reporter=tap",
                            "--test-name-pattern=^plain Control cold graph recovery requires the original lane anchor$",
                            "tests/page_driver.test.mjs"])
                        .env("TERMUX_TEST_CONTROL_OBSERVE_QUERY", p.to_string())
                        .output().expect("Node.js page driver fixture");
                    let stdout = String::from_utf8(output.stdout).unwrap();
                    assert!(output.status.success(), "{stdout}");
                    let proof: Value = serde_json::from_str(
                        stdout
                            .lines()
                            .find_map(|line| line.strip_prefix("# CONTROL_GRAPH_RESULT="))
                            .expect("page driver fixture result"),
                    )
                    .unwrap();
                    assert_eq!(proof["sends"], 0);
                    if proof["result"]["state"] == "settled" {
                        assert_eq!(proof["graphReads"], 1);
                        assert_eq!(proof["statusReads"], 1);
                    } else {
                        assert_eq!(proof["reads"], 0);
                    }
                    eprintln!("actual HTTP observe params={p} page driver proof={proof}");
                    return Ok(proof["result"].clone());
                }
                Ok(observation.unwrap_or_else(
                    || json!({"state":"settled","chat_id":p["chat_id"],"generating":false}),
                ))
            })
        }
        fn stop_generation(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move {
                Ok(json!({
                    "state":"stopped",
                    "stopped":true,
                    "chat_id":p["chat_id"],
                    "lane_id":p["lane_id"]
                }))
            })
        }
        fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async { Ok(json!({"state":"ok","available":false,"url":null})) })
        }
        fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async { Ok(json!({"state":"ok","restarted":true})) })
        }
        fn list_connectors(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move {
                assert!(
                    p.get("include_details").is_some(),
                    "normal model execution must not discover connectors"
                );
                Ok(json!({"state":"ok","account_id":p["account_id"],"tunnels":[],"connectors":[]}))
            })
        }
        fn register_connector(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move {
                Ok(json!({
                    "state":"ok",
                    "connector_id":"connector_mock1",
                    "name":p["name"],
                    "tunnel_id":p["tunnel_id"],
                    "created":true,
                    "linked":true,
                    "schema_agreement":true
                }))
            })
        }
        fn refresh_connector(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move {
                Ok(json!({
                    "state":"ok",
                    "connector_id":p["connector_id"],
                    "schema_agreement":true
                }))
            })
        }
    }

    mod tower_like {
        use axum::{body::Body, http::Request, response::Response, Router};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        /// Drive the real axum Router over a real ephemeral loopback TCP socket (zero extra dev-deps).
        pub async fn oneshot(router: Router, req: Request<Body>) -> Response {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let srv = tokio::spawn(async move {
                let _ = axum::serve(listener, router).await;
            });

            let method = req.method().as_str().to_owned();
            let uri = req.uri().to_string();
            let mut headers = String::new();
            for (k, v) in req.headers() {
                headers.push_str(&format!("{}: {}\r\n", k, v.to_str().unwrap()));
            }
            let body_bytes = axum::body::to_bytes(
                req.into_body(),
                crate::server::MAX_RESPONSES_BODY_BYTES + 1024 * 1024,
            )
            .await
            .unwrap();
            let raw_req = format!(
                "{method} {uri} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n",
                body_bytes.len()
            );

            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            stream.write_all(raw_req.as_bytes()).await.unwrap();
            stream.write_all(&body_bytes).await.unwrap();
            let mut resp_bytes = Vec::new();
            stream.read_to_end(&mut resp_bytes).await.unwrap();
            srv.abort();

            let split = resp_bytes
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .unwrap();
            let head = String::from_utf8_lossy(&resp_bytes[..split]);
            let status_code: u16 = head
                .lines()
                .next()
                .unwrap()
                .split_whitespace()
                .nth(1)
                .unwrap()
                .parse()
                .unwrap();
            let raw_body = resp_bytes[split + 4..].to_vec();
            let mut is_chunked = false;
            let mut builder = Response::builder().status(status_code);
            for line in head.lines().skip(1) {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("transfer-encoding")
                        && v.to_ascii_lowercase().contains("chunked")
                    {
                        is_chunked = true;
                    }
                    builder = builder.header(k.trim(), v.trim());
                }
            }
            let body = if is_chunked {
                let mut out = Vec::new();
                let mut pos = 0;
                while pos < raw_body.len() {
                    let Some(rel) = raw_body[pos..].windows(2).position(|w| w == b"\r\n") else {
                        break;
                    };
                    let sz_line = std::str::from_utf8(&raw_body[pos..pos + rel]).unwrap();
                    let sz = usize::from_str_radix(sz_line.split(';').next().unwrap().trim(), 16)
                        .unwrap();
                    pos += rel + 2;
                    if sz == 0 {
                        break;
                    }
                    out.extend_from_slice(&raw_body[pos..pos + sz]);
                    pos += sz + 2;
                }
                out
            } else {
                raw_body
            };
            builder.body(Body::from(body)).unwrap()
        }
    }

    #[tokio::test]
    async fn control_plane_requires_bearer_token_and_routes_cleanly() {
        let driver =
            MockDriver::new(json!({"state":"settled","assistant_text":"hi","tool_calls":[]}));
        let router = build_router(
            driver,
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            "secret-token-0123456789abcdef0123456789".to_owned(),
            Arc::new(RwLock::new(None)),
        );

        // Missing token -> 401
        let r_unauth = oneshot(
            router.clone(),
            Request::builder()
                .uri("/control/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

        // Wrong token -> 401
        let r_wrong = oneshot(
            router.clone(),
            Request::builder()
                .uri("/control/status")
                .header("authorization", "Bearer wrong")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r_wrong.status(), StatusCode::UNAUTHORIZED);

        // Valid token -> 200
        let r_ok = oneshot(
            router.clone(),
            Request::builder()
                .uri("/control/status")
                .header(
                    "authorization",
                    "Bearer secret-token-0123456789abcdef0123456789",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r_ok.status(), StatusCode::OK);
        let body = to_bytes(r_ok.into_body(), 65536).await.unwrap();
        let val: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(val["auth_state"], "authenticated");
    }

    #[tokio::test]
    async fn responses_sse_emits_monotonic_events_and_in_app_tool_callbacks() {
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-sse-tool",
            "remote_head": "head-sse-tool",
            "assistant_text": "Checking files",
            "test_snapshots": [{
                "item_id": "mcp:termux-shell-exec",
                "order":"tail","kind": "reasoning_summary",
                "text": "Running TermuxShell.exec",
                "committed": true,
                "streamable": false,
                "delay_ms": 0
            }]
        }));
        let router = build_router(
            driver.clone(),
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            "tok-0123456789abcdef0123456789abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );

        let req_body = json!({
            "model": "gpt-5.4",
            "stream": true,
            "instructions": "Be concise",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "Where am I?"}]}],
            "tools": [{"type": "function", "name": "exec_command", "parameters": {"type": "object"}}]
        });
        let resp = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .body(Body::from(req_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let sse = String::from_utf8(
            to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(sse.contains("event: response.created\n"));
        assert!(sse.contains("event: response.output_text.delta\n"));
        assert!(!sse.contains("event: response.function_call_arguments.done\n"));
        assert!(sse.contains("event: response.completed\n"));

        let events: Vec<Value> = sse
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|raw| serde_json::from_str::<Value>(raw).unwrap())
            .collect();
        for (i, event) in events.iter().enumerate() {
            assert_eq!(event["sequence_number"], i);
        }
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event["type"] == "response.reasoning_summary_text.delta"
                        && event["delta"] == "Running TermuxShell.exec"
                })
                .count(),
            1,
            "one normalized MCP progress observation from the native dispatch"
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event["type"]
                        .as_str()
                        .is_some_and(|t| t.contains("function_call"))
                        || event["item"]["type"] == "function_call"
                })
                .count(),
            0
        );

        // Native dispatch preserves caller instructions and omits local function signatures.
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert!(sent.get("local_function_signatures").is_none());
        let msgs = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "developer");
        assert_eq!(msgs[1]["one_turn"], true);
        let dev = msgs[1]["parts"][0].as_str().unwrap();
        assert!(dev.contains("Be concise"));
        assert!(dev.contains("Use available connected tools for Termux host work."));
        assert!(dev.contains("Do not target the currently generating chat."));
        assert!(!dev.contains("Single-Turn Execution Mode"));
    }

    #[test]
    fn config_rejects_non_loopback_bind_address() {
        let mut cfg = ProviderConfig::default();
        cfg.server.bind = "0.0.0.0:4319".to_owned();
        assert!(cfg.validate().is_err());
    }

    #[tokio::test]
    async fn responses_mcp_single_turn_keeps_the_bound_conversation() {
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-fixture-1",
            "account_id": "acct-fixture-1",
            "remote_head": "head-fixture-1",
            "assistant_text": "All host commands completed in one turn via TermuxShell."
        }));
        let history = config::HistoryConfig {
            project_id: Some("g-p-test-proj".to_owned()),
            ..config::HistoryConfig::default()
        };
        let router = build_router(
            driver.clone(),
            config::ModelConfig::default(),
            history,
            "tok-0123456789abcdef0123456789abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );

        let r1_body = json!({
            "model": "gpt-6-2",
            "stream": true,
            "prompt_cache_key": "sess-fixture-1",
            "reasoning": {"effort": "high"},
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context><cwd>/home/u/prj/codex</cwd></environment_context>"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Inspect the repo"}]}
            ]
        });
        let resp1 = oneshot(
            router.clone(),
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("thread-id", "thread-fixture-1")
                .body(Body::from(r1_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(resp1.status(), StatusCode::OK);
        let sse1 = String::from_utf8(
            to_bytes(resp1.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(sse1.contains("All host commands completed in one turn via TermuxShell."));

        let sent1 = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent1["project_id"], "g-p-test-proj");
        assert_eq!(sent1["reasoning_effort"], "high");
        assert!(sent1.get("local_function_signatures").is_none());
        let msgs1 = sent1["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(msgs1[0]["hidden"], true);
        assert_eq!(msgs1[1]["role"], "user");
        assert_eq!(msgs1[2]["role"], "developer");
        assert!(msgs1[2]["parts"][0]
            .as_str()
            .unwrap()
            .contains("/home/u/prj/codex"));

        // Round 2 with same thread-id reuses conv-fixture-1 and forwards only the new user delta.
        let mut r2_body = r1_body.clone();
        r2_body["input"].as_array_mut().unwrap().push(json!({
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "Now run tests"}]
        }));
        let resp2 = oneshot(
            router.clone(),
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("thread-id", "thread-fixture-1")
                .body(Body::from(r2_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(resp2.status(), StatusCode::OK);
        let sse2 = String::from_utf8(
            to_bytes(resp2.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(sse2.contains("response.completed"));
        let sent2 = driver.last_send.lock().unwrap().take().unwrap();
        assert_eq!(sent2["chat_id"], "conv-fixture-1");
        let msgs2 = sent2["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(msgs2[0]["role"], "user");
        assert_eq!(msgs2[0]["parts"][0], "Now run tests");
        assert!(!msgs2.iter().any(|m| m["parts"][0]
            .as_str()
            .unwrap_or("")
            .contains("Inspect the repo")));

        // Arbitrary mismatched prefix without verified compaction digest or explicit reset MUST fail closed (409, 0 POST).
        let r3_unverified = json!({
            "model": "gpt-6-2",
            "stream": true,
            "prompt_cache_key": "sess-fixture-1",
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Compacted summary of prior work"}]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Continue after compaction"}]}
            ]
        });
        let resp3_err = oneshot(
            router.clone(),
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("thread-id", "thread-fixture-1")
                .body(Body::from(r3_unverified.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(resp3_err.status(), StatusCode::CONFLICT);
        assert!(driver.last_send.lock().unwrap().is_none());

        let mut large_compaction = r3_unverified.clone();
        for (trigger, input_bytes, expected) in [
            ("auto", 0, StatusCode::BAD_REQUEST),
            ("manual", 2 * 1024 * 1024, StatusCode::SERVICE_UNAVAILABLE),
            (
                "manual",
                crate::server::MAX_RESPONSES_BODY_BYTES,
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
        ] {
            large_compaction["input"][0]["content"][0]["text"] = json!("x".repeat(input_bytes));
            let response = oneshot(
                router.clone(),
                Request::builder().method("POST").uri("/v1/responses")
                    .header("content-type", "application/json")
                    .header("thread-id", "thread-fixture-1")
                    .header("x-codex-turn-metadata", json!({"request_kind":"compaction",
                        "turn_id":"fixture-compact","compaction":{"trigger":trigger,"phase":"standalone_turn"}}).to_string())
                    .body(Body::from(large_compaction.to_string())).unwrap()
            ).await;
            assert_eq!(response.status(), expected);
            assert!(driver.last_send.lock().unwrap().is_none());
        }

        // Invalid reasoning.effort is rejected cleanly before dispatch.
        let bad_effort = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "gpt-6-2", "reasoning": {"effort": "bogus_tier"}, "input": "hi"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(bad_effort.status(), StatusCode::BAD_REQUEST);
        assert!(driver.last_send.lock().unwrap().is_none());

        // B1: the very same title-like prompt is ordinary unless explicitly
        // typed as a background producer. Preserve both positive controls.
        let title_body = json!({
            "model": "gpt-6-sol-wm",
            "stream": false,
            "instructions": "Transcript Title Generation: generate a concise title for this conversation.",
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "Hello"}]}]
        });
        for typed in [false, true] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json");
            if typed {
                request = request.header(
                    "x-codex-turn-metadata",
                    r#"{"request_kind":"turn","thread_source":"thread_title"}"#,
                );
            }
            let resp_title = oneshot(
                build_router(
                    driver.clone(),
                    config::ModelConfig::default(),
                    config::HistoryConfig {
                        project_id: Some("g-p-test-proj".to_owned()),
                        ..config::HistoryConfig::default()
                    },
                    "tok-0123456789abcdef0123456789abcdef".to_owned(),
                    Arc::new(RwLock::new(None)),
                ),
                request.body(Body::from(title_body.to_string())).unwrap(),
            )
            .await;
            assert_eq!(resp_title.status(), StatusCode::OK);
            let sent_title = driver.last_send.lock().unwrap().clone().unwrap();
            if typed {
                assert!(sent_title["project_id"].is_null());
                assert_eq!(sent_title["temporary"], true);
            } else {
                assert_eq!(sent_title["project_id"], "g-p-test-proj");
                assert_ne!(sent_title["utility"], true);
                assert_ne!(sent_title["temporary"], true);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn responses_flush_live_items_before_long_turn_settles() {
        use futures_util::StreamExt;
        use std::time::Duration;
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "chat-flush-1",
            "reasoning_summary": "Visible summary",
            "assistant_text": "Final answer",
            "items": [{"id":"r","kind":"reasoning_summary","text":"Visible summary"}, {"id":"a","kind":"answer","text":"Final answer"}],
            "test_snapshots": [
                {"item_id":"r","order":"tail","kind":"reasoning","text":"Visible","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"r","order":"tail","kind":"reasoning","text":"Visible summary","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"r","order":"keep","kind":"reasoning","text":"Visible summary","committed":true,"delay_ms":1000},
                {"item_id":"a","order":"tail","kind":"answer","text":"Final","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"a","order":"tail","kind":"answer","text":"Final answer","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"a","order":"tail","kind":"answer","text":"Final answer","committed":true,"delay_ms":250000}
            ]
        }));
        let start = tokio::time::Instant::now();
        let response = crate::responses::handle_responses(
            driver,
            &Default::default(),
            &Default::default(),
            Arc::new(Default::default()),
            Some("test".to_owned()),
            json!({"input":"test","stream":true}),
        )
        .await
        .unwrap();
        let mut stream = response.into_body().into_data_stream();
        let mut observed = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            let text = std::str::from_utf8(&chunk).unwrap();
            if let Some(data) = text.lines().find_map(|line| line.strip_prefix("data: ")) {
                let event: Value = serde_json::from_str(data).unwrap();
                observed.push((start.elapsed(), event));
            }
        }
        let time = |kind| {
            observed
                .iter()
                .find(|(_, event)| event["type"] == kind)
                .unwrap()
                .0
        };
        assert!(time("response.reasoning_summary_text.delta") < time("response.completed"));
        assert!(time("response.completed") >= Duration::from_secs(250));
        let rs_deltas: Vec<_> = observed
            .iter()
            .filter(|(_, e)| e["type"] == "response.reasoning_summary_text.delta")
            .collect();
        assert_eq!(rs_deltas.len(), 2);
        assert!(rs_deltas[1].0 < time("response.completed"));
        // Both answer increments must arrive before remote completion.
        let out_deltas: Vec<_> = observed
            .iter()
            .filter(|(_, e)| e["type"] == "response.output_text.delta")
            .collect();
        assert_eq!(out_deltas.len(), 2);
        assert_eq!(out_deltas[0].1["delta"], "Final");
        assert_eq!(out_deltas[1].1["delta"], " answer");
        assert!(out_deltas[1].0 < time("response.completed"));
        assert_eq!(
            observed.last().unwrap().1["response"]["output"][1]["phase"],
            "final_answer"
        );
        assert_eq!(
            observed.last().unwrap().1["response"]["output"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let response = &observed.last().unwrap().1["response"];
        assert!(response["usage"]["input_tokens"].as_u64().unwrap() > 0);
        assert!(response["usage"]["output_tokens"].as_u64().unwrap() > 0);
        assert_eq!(response["usage"]["estimated"], true);
        for (index, (_, event)) in observed.iter().enumerate() {
            assert_eq!(event["sequence_number"], index);
        }
    }

    #[tokio::test]
    async fn manual_handoff_sends_summary_only_and_recovers_original_lane() {
        use crate::compaction::{local_response_id, Handoff};
        use crate::session::{prefix_extend, DispatchIdentity, PendingSend};
        use crate::turn::canonical_input;

        let transcript = json!({"input":[
            {"role":"user","content":"Historical command already executed"},
            {"role":"user","content":"Saved handoff summary"}
        ]});
        let prefix = canonical_input(&transcript).unwrap();
        for recover in [false, true] {
            let summary = "Only the verified handoff summary";
            let request = Handoff {
                thread_id: "compact-core".into(),
                turn_id: "compact-turn".into(),
                window: 1,
                response_id: local_response_id("compact-turn", summary),
                summary: summary.into(),
                input_len: prefix.len(),
                input_sha256: prefix_extend([0; 32], &prefix),
                model: "gpt-6-2".into(),
                reasoning_effort: Some("high".into()),
            };
            let lane = request.lane();
            let dir = std::env::temp_dir()
                .join(format!("handoff-test-{}", config::random_hex(8).unwrap()));
            std::fs::create_dir(&dir).unwrap();
            let map = Arc::new(crate::session::ResponseThreadMap::open(&dir).unwrap());
            map.bind_chat_conditional(
                "old-chat",
                Some("fixture-account"),
                Some("fixture-project"),
                Some("old-head"),
                Some("fixture-account"),
                Some("fixture-project"),
                Some("old-head"),
                None,
                "compact-core",
            )
            .unwrap();
            let key = map.core_key("compact-core").unwrap();
            let identity = DispatchIdentity {
                account_id: "fixture-account".into(),
                project_id: Some("fixture-project".into()),
                chat_id: None,
                user_message_id: "original-user".into(),
                parent_message_id: "original-parent".into(),
            };
            if recover {
                let lease = map.lease(&key).unwrap();
                lease
                    .mark_sending(PendingSend {
                        lane_id: lane.clone(),
                        user_message_id: Some(identity.user_message_id.clone()),
                        account_id: Some(identity.account_id.clone()),
                        project_id: identity.project_id.clone(),
                        core_thread_id: Some("compact-core".into()),
                        input_len: prefix.len(),
                        input_sha256: request.input_sha256,
                        handoff_window: Some(1),
                        ..Default::default()
                    })
                    .unwrap();
                lease.refine_identity(&lane, &identity).unwrap();
                lease
                    .refine_identity(
                        &lane,
                        &DispatchIdentity {
                            chat_id: Some("new-chat".into()),
                            ..identity.clone()
                        },
                    )
                    .unwrap();
            }
            let map = Arc::try_unwrap(map).ok().unwrap();
            let map = if recover {
                drop(map);
                crate::session::ResponseThreadMap::open(&dir).unwrap()
            } else {
                map
            };
            let driver = MockDriver::new(
                json!({"state":"settled","chat_id":"new-chat","account_id":"fixture-account",
                "remote_head":"new-head","assistant_text":"remote acknowledgement",
                "test_observation":{"state":"settled","lane_id":lane,"chat_id":"new-chat",
                   "account_id":"fixture-account","project_id":"fixture-project",
                   "user_message_id":identity.user_message_id,"parent_message_id":identity.parent_message_id,"remote_head":"new-head"}}),
            );
            let cfg = config::ModelConfig {
                compaction: Some(config::CompactionModel {
                    codex_home: "/fixture".into(),
                    model: "fixture".into(),
                    reasoning_effort: "low".into(),
                }),
                ..Default::default()
            };
            let router = crate::server::build_router_with_threads(
                driver.clone(),
                cfg,
                Default::default(),
                Default::default(),
                "fixture-token".into(),
                Arc::new(RwLock::new(None)),
                map,
                None,
                crate::stream::SSE_IDLE,
            );
            for round in 0..2 {
                let result = oneshot(
                    router.clone(),
                    Request::builder()
                        .method("POST")
                        .uri("/control/handoff")
                        .header("content-type", "application/json")
                        .header("authorization", "Bearer fixture-token")
                        .body(Body::from(serde_json::to_vec(&request).unwrap()))
                        .unwrap(),
                )
                .await;
                assert_eq!(result.status(), StatusCode::OK);
                let body: Value =
                    serde_json::from_slice(&to_bytes(result.into_body(), 8192).await.unwrap())
                        .unwrap();
                assert_eq!(body["chat_id"], "new-chat");
                assert_eq!(body["lane_id"], lane);
                let sent = driver.last_send.lock().unwrap().take();
                if round == 0 && !recover {
                    let sent = sent.unwrap();
                    assert!(sent["chat_id"].is_null());
                    assert_eq!(sent["project_id"], "fixture-project");
                    assert_eq!(sent["expected_account_id"], "fixture-account");
                    assert_eq!(
                        sent["native_candidate"]["messages"]
                            .as_array()
                            .unwrap()
                            .len(),
                        1
                    );
                    assert_eq!(
                        sent["native_candidate"]["messages"][0]["parts"],
                        json!([summary])
                    );
                } else {
                    assert!(sent.is_none(), "original effect was submitted twice");
                }
            }
            let mut follow = transcript.clone();
            follow["input"]
                .as_array_mut()
                .unwrap()
                .push(json!({"role":"user","content":"First prompt after compaction"}));
            let result = oneshot(
                router.clone(),
                Request::builder()
                    .method("POST")
                    .uri("/v1/responses")
                    .header("content-type", "application/json")
                    .header("thread-id", "compact-core")
                    .body(Body::from(follow.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(result.status(), StatusCode::OK);
            let _ = to_bytes(result.into_body(), 16384).await.unwrap();
            let sent = driver.last_send.lock().unwrap().take().unwrap();
            assert_eq!(sent["chat_id"], "new-chat");
            assert_eq!(
                sent["native_candidate"]["messages"][0]["parts"],
                json!(["First prompt after compaction"])
            );
            drop(router);
            let row: Value = serde_json::from_slice(
                &std::fs::read(dir.join("bindings").join(format!(
                    "{}.json",
                    crate::session::sha256_hex(key.as_bytes())
                )))
                .unwrap(),
            )
            .unwrap();
            assert!(row["entry"]["sending"].is_null());
            assert_eq!(row["entry"]["handoff"]["lane"], lane);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn responses_restart_reuses_pinned_chat_and_preserves_summary_and_answer() {
        use axum::body::to_bytes;
        let state =
            std::env::temp_dir().join(format!("provider-map-{}", config::random_hex(8).unwrap()));
        std::fs::create_dir(&state).unwrap();
        let driver = MockDriver::new(json!({
            "state":"settled","chat_id":"conv-one","account_id":"acct-one","remote_head":"head-one",
            "reasoning_summary":"Only summary", "assistant_text":"Final answer"
        }));
        let first = json!({"input":[{"role":"user","content":"First"}],"stream":true});
        let mut second = first.clone();
        second["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"Second"}));
        let mut compacted = second.clone();
        compacted["input"][0]["content"] = json!("Compressed history");
        for (round, body) in [first, second.clone(), compacted].into_iter().enumerate() {
            let map = Arc::new(crate::responses::ResponseThreadMap::open(&state).unwrap());
            if round == 2 {
                let unverified = crate::responses::handle_responses(
                    driver.clone(),
                    &Default::default(),
                    &Default::default(),
                    Arc::clone(&map),
                    Some("test-session".to_owned()),
                    body,
                )
                .await
                .unwrap_err();
                assert_eq!(unverified.code, "native_context_mismatch");
                break;
            }
            let response = crate::responses::handle_responses_with_metadata(
                driver.clone(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                Arc::clone(&map),
                Some("test-session".to_owned()),
                None,
                crate::stream::SSE_IDLE,
                body,
            )
            .await
            .unwrap();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let sse = std::str::from_utf8(&bytes).unwrap();
            assert!(sse.contains("response.completed"));
            assert!(sse.contains("Only summary"));
            assert!(sse.contains("response.reasoning_summary_text.delta"));
            assert!(sse.contains("response.output_text.delta"));
            let sent = driver.last_send.lock().unwrap().clone();
            if round == 0 {
                assert!(sent.as_ref().unwrap()["chat_id"].is_null());
            } else {
                assert_eq!(sent.as_ref().unwrap()["chat_id"], "conv-one");
                assert_eq!(sent.as_ref().unwrap()["expected_account_id"], "acct-one");
                let msgs = sent.as_ref().unwrap()["native_candidate"]["messages"]
                    .as_array()
                    .unwrap();
                assert!(!msgs
                    .iter()
                    .any(|m| m["parts"][0].as_str().unwrap_or("").contains("First")));
            }
            if round == 1 {
                let duplicate = crate::responses::handle_responses(
                    driver.clone(),
                    &Default::default(),
                    &Default::default(),
                    Arc::clone(&map),
                    Some("test-session".to_owned()),
                    second.clone(),
                )
                .await
                .unwrap_err();
                assert_eq!(duplicate.code, "response_input_already_sent");
            }
            // The HTTP producer holds the map (and its lease) until EOF.
            drop(map);
        }
        std::fs::remove_dir_all(state).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires an installed official Termux Codex CLI"]
    async fn native_codex_reads_provider_summary_and_answer_items() {
        native_codex_fixture(&[
            "final",
            "normal",
            "revised",
            "uninterrupted",
            "late-partial",
            "interrupted-final",
            "empty",
            "partial",
            "exact",
            "stopped",
            "policy",
            "unknown",
        ])
        .await;
    }

    #[tokio::test]
    #[ignore = "requires an installed official Termux Codex CLI"]
    async fn a62_native_progress_committed() {
        native_codex_fixture(&["progress-committed", "review-inline-committed"]).await;
    }

    #[tokio::test]
    #[ignore = "requires an installed official Termux Codex CLI"]
    async fn a62_native_progress_mutable() {
        native_codex_fixture(&[
            "progress-mutable",
            "review-inline-mutable",
            "review-inline-currency",
            "review-inline-revision",
        ])
        .await;
    }

    #[tokio::test]
    #[ignore = "requires an installed official Termux Codex CLI"]
    async fn a62_native_progress_missing_status() {
        native_codex_fixture(&[
            "progress-missing-status",
            "review-inline-missing",
            "review-inline-wholly-held",
            "review-inline-answer",
        ])
        .await;
    }

    #[tokio::test]
    #[ignore = "R2 independent local synthetic official CLI fixture"]
    async fn r2_independent_cli() {
        native_codex_fixture(&["r2-order", "r2-withdraw"]).await;
    }

    #[tokio::test]
    #[ignore = "R2 independent local JS/CDP/Responses regression"]
    async fn r2_independent_wire() {
        use futures_util::StreamExt;
        let history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        for mode in ["r2-order", "r2-withdraw"] {
            let driver = MockDriver::new(json!({"test_native_fixture":mode,"test_gap_ms":180}));
            let threads = Arc::new(crate::session::ResponseThreadMap::default());
            let request = json!({"input":"synthetic R2 public progress","stream":true});
            let response = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("r2-order".into()),
                request.clone(),
            )
            .await
            .unwrap();
            let mut stream = response.into_body().into_data_stream();
            let mut frames = vec![];
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.unwrap();
                for raw in std::str::from_utf8(&chunk)
                    .unwrap()
                    .lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                {
                    frames.push(serde_json::from_str::<Value>(raw).unwrap());
                }
            }
            let mut active = None;
            let mut done = vec![];
            for (seq, f) in frames.iter().enumerate() {
                assert_eq!(f["sequence_number"], seq);
                assert!(!f.to_string().contains("FIXTURE_PRIVATE_"));
                match f["type"].as_str().unwrap() {
                    "response.output_item.added" => {
                        assert!(active.is_none());
                        assert_eq!(f["output_index"], done.len());
                        active = Some(f["item"]["id"].clone());
                    }
                    "response.output_item.done" => {
                        assert_eq!(active.take().unwrap(), f["item"]["id"]);
                        assert_eq!(f["output_index"], done.len());
                        done.push(f["item"].clone());
                    }
                    _ if f.get("item_id").is_some() => {
                        assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                        assert_eq!(f["output_index"], done.len());
                    }
                    _ => {}
                }
            }
            assert!(active.is_none());
            let terminal = frames.last().unwrap();
            assert_eq!(terminal["type"], "response.completed");
            assert_eq!(terminal["response"]["output"], json!(done));
            let actual = done
                .iter()
                .filter(|i| i["type"] == "message")
                .map(|i| {
                    (
                        i["phase"].as_str().unwrap(),
                        i["content"][0]["text"].as_str().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            eprintln!("R2 INDEPENDENT {mode} messages={actual:?} output={done:?}");
            let expected = if mode == "r2-order" {
                vec![
                    ("partial_answer", "Draft"),
                    ("commentary", "`held`"),
                    ("commentary", "$6"),
                    ("final_answer", "Draft"),
                    ("commentary", "Actual late $7"),
                    ("commentary", "Actual late $8"),
                ]
            } else {
                vec![
                    ("commentary", "Check `a`"),
                    ("commentary", "$5"),
                    ("commentary", "$5"),
                    ("commentary", "Working"),
                    ("commentary", "Revised "),
                    ("commentary", "Revised `d`"),
                    ("final_answer", "Final"),
                ]
            };
            assert_eq!(actual, expected, "{mode}");
            if mode == "r2-order" {
                let reasons = done
                    .iter()
                    .filter(|i| i["type"] == "reasoning")
                    .collect::<Vec<_>>();
                assert_eq!(reasons.len(), 1);
                assert_eq!(
                    reasons[0]["summary"],
                    json!([{"type":"summary_text","text":"Running MCP tool"},{"type":"summary_text","text":"Completed MCP tool"}])
                );
            }
            let canon = done
                .iter()
                .map(|i| crate::turn::canonical_item(i).unwrap().unwrap())
                .collect::<Vec<_>>();
            let row = threads.get("session:r2-order").unwrap();
            let input = crate::turn::canonical_input(&request).unwrap();
            assert_eq!(row.input_len, input.len() + canon.len());
            assert_eq!(
                row.prefix_sha256,
                crate::session::prefix_extend(
                    crate::session::prefix_extend([0; 32], &input),
                    &canon
                )
            );
            assert!(row.sending.is_none());
            assert_eq!(
                driver
                    .native_fixture_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                1
            );
        }
    }

    #[tokio::test]
    #[ignore = "R2 independent terminal phase CLI fixture"]
    async fn r2_terminal_phase_cli() {
        native_codex_fixture(&["r2-phase-held", "r2-phase-visible"]).await;
    }

    #[tokio::test]
    #[ignore = "R2 independent terminal phase wire fixture"]
    async fn r2_terminal_phase_wire() {
        for mode in ["r2-phase-held", "r2-phase-visible"] {
            for gap in [180, 0] {
                assert_r2_terminal_phase_wire(mode, gap).await;
            }
        }
    }

    async fn assert_r2_terminal_phase_wire(mode: &str, gap: u64) {
        use futures_util::StreamExt;
        let first = if mode == "r2-phase-held" {
            "$5"
        } else {
            "First"
        };
        let history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        let driver = MockDriver::new(json!({"test_native_fixture":mode,"test_gap_ms":gap}));
        let threads = Arc::new(crate::session::ResponseThreadMap::default());
        let request = json!({"input":"synthetic R2 terminal phase","stream":true});
        let response = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("r2-phase".into()),
            request.clone(),
        )
        .await
        .unwrap();
        let mut stream = response.into_body().into_data_stream();
        let mut frames = vec![];
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            for raw in std::str::from_utf8(&chunk)
                .unwrap()
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
            {
                frames.push(serde_json::from_str::<Value>(raw).unwrap());
            }
        }
        let mut active = None;
        let mut done = vec![];
        for (seq, f) in frames.iter().enumerate() {
            assert_eq!(f["sequence_number"], seq);
            assert!(!f.to_string().contains("FIXTURE_PRIVATE_"));
            match f["type"].as_str().unwrap() {
                "response.output_item.added" => {
                    assert!(active.is_none());
                    assert_eq!(f["output_index"], done.len());
                    active = Some(f["item"]["id"].clone());
                }
                "response.output_item.done" => {
                    assert_eq!(active.take().unwrap(), f["item"]["id"]);
                    assert_eq!(f["output_index"], done.len());
                    done.push(f["item"].clone());
                }
                _ if f.get("item_id").is_some() => {
                    assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                    assert_eq!(f["output_index"], done.len());
                }
                _ => {}
            }
        }
        assert!(active.is_none());
        let terminal = frames.last().unwrap();
        assert_eq!(terminal["type"], "response.completed");
        assert_eq!(terminal["response"]["end_turn"], true);
        assert_eq!(terminal["response"]["output"], json!(done));
        let output = terminal["response"]["output"].as_array().unwrap();
        let actual = output
            .iter()
            .map(|i| {
                (
                    i["phase"].as_str().unwrap(),
                    i["content"][0]["text"].as_str().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let deltas = frames
            .iter()
            .filter(|f| f["type"] == "response.output_text.delta")
            .map(|f| f["delta"].as_str().unwrap())
            .collect::<Vec<_>>();
        let canon = output
            .iter()
            .map(|i| crate::turn::canonical_item(i).unwrap().unwrap())
            .collect::<Vec<_>>();
        let row = threads.get("session:r2-phase").unwrap();
        let input = crate::turn::canonical_input(&request).unwrap();
        assert_eq!(row.input_len, input.len() + canon.len());
        assert_eq!(
            row.prefix_sha256,
            crate::session::prefix_extend(crate::session::prefix_extend([0; 32], &input), &canon)
        );
        assert!(row.sending.is_none());
        assert_eq!(
            driver
                .native_fixture_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        eprintln!("R2 PHASE {mode} gap={gap}: output={actual:?} deltas={deltas:?} canonical={canon:?} input_len={}",row.input_len);
        assert_eq!(
            actual,
            vec![("partial_answer", first), ("final_answer", "$6")],
            "{mode}"
        );
        assert_eq!(deltas, vec![first, "$6"], "{mode}");
        let expected_canonical = vec![
            json!({"type":"message","role":"assistant","phase":"partial_answer","parts":[first]}),
            json!({"type":"message","role":"assistant","phase":"final_answer","parts":["$6"]}),
        ];
        assert_eq!(canon, expected_canonical);
        assert_eq!(row.input_len, 3);
        assert!(!row.native.unwrap().output_unavailable);
    }

    // R3 independent oracle: explicit earlier partial closure and later
    // actual observation/qualification, through the production JS and CDP lane.
    fn r3_expected(mode: &str, stream: bool) -> Vec<(&'static str, &'static str)> {
        match mode {
            "r3-explicit-visible" => vec![("partial_answer", "First"), ("final_answer", "$6")],
            "r3-explicit-equal" => vec![("partial_answer", "$5"), ("final_answer", "$5")],
            "r3-explicit-revision" if stream => vec![
                ("partial_answer", "$5"),
                ("partial_answer", "$6"),
                ("commentary", "Checking `fixture`"),
                ("final_answer", "$6"),
            ],
            "r3-explicit-revision" => vec![
                ("partial_answer", "$5"),
                ("commentary", "Checking `fixture`"),
                ("final_answer", "$6"),
            ],
            "r3-explicit-hint-final" => vec![
                ("partial_answer", "$6"),
                ("partial_answer", "$5"),
                ("final_answer", "Final"),
            ],
            "r3-explicit-hint" if stream => vec![
                ("partial_answer", "$6"),
                ("partial_answer", "$5"),
                ("final_answer", "$6"),
            ],
            "r3-explicit-hint" => vec![("final_answer", "$6"), ("partial_answer", "$5")],
            "r3-explicit-committed-phase" if stream => vec![
                ("partial_answer", "$5"),
                ("partial_answer", "$6"),
                ("final_answer", "$5"),
            ],
            "r3-explicit-committed-phase" => vec![("partial_answer", "$6"), ("final_answer", "$5")],
            _ => unreachable!(),
        }
    }

    #[tokio::test]
    #[ignore = "R3 independent synthetic producer-wire and JSON fixture"]
    async fn r3_independent_explicit_wire() {
        let history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        let chosen = std::env::var("R3_EXPLICIT_MODE").ok();
        let chosen_gap = std::env::var("R3_EXPLICIT_GAP").ok();
        for mode in [
            "r3-explicit-visible",
            "r3-explicit-equal",
            "r3-explicit-revision",
            "r3-explicit-hint",
            "r3-explicit-committed-phase",
            "r3-explicit-hint-final",
        ] {
            if chosen.as_deref().is_some_and(|m| m != mode) {
                continue;
            }
            for (stream, gap) in [(true, 180), (true, 0), (false, 0)] {
                if chosen_gap.as_deref().is_some_and(|g| {
                    g != if !stream {
                        "json"
                    } else if gap == 0 {
                        "0"
                    } else {
                        "180"
                    }
                }) {
                    continue;
                }
                let driver = MockDriver::new(json!({"test_native_fixture":mode,"test_gap_ms":gap}));
                let threads = Arc::new(crate::session::ResponseThreadMap::default());
                let request =
                    json!({"input":"synthetic R3 explicit partial closure","stream":stream});
                let response = crate::responses::handle_responses(
                    driver.clone(),
                    &Default::default(),
                    &history,
                    threads.clone(),
                    Some("r3-explicit".into()),
                    request.clone(),
                )
                .await
                .unwrap();
                let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
                let raw = std::str::from_utf8(&bytes).unwrap();
                assert!(!raw.contains("FIXTURE_PRIVATE_"));
                let output = if stream {
                    let frames = raw
                        .lines()
                        .filter_map(|line| line.strip_prefix("data: "))
                        .map(|raw| serde_json::from_str::<Value>(raw).unwrap())
                        .collect::<Vec<_>>();
                    let mut active = None;
                    let mut done = vec![];
                    for (seq, f) in frames.iter().enumerate() {
                        assert_eq!(f["sequence_number"], seq);
                        match f["type"].as_str().unwrap() {
                            "response.output_item.added" => {
                                assert!(active.is_none());
                                assert_eq!(f["output_index"], done.len());
                                active = Some(f["item"]["id"].clone());
                            }
                            "response.output_item.done" => {
                                assert_eq!(active.take().unwrap(), f["item"]["id"]);
                                assert_eq!(f["output_index"], done.len());
                                done.push(f["item"].clone());
                            }
                            _ if f.get("item_id").is_some() => {
                                assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                                assert_eq!(f["output_index"], done.len());
                            }
                            _ => {}
                        }
                    }
                    assert!(active.is_none());
                    let end = frames.last().unwrap();
                    assert_eq!(end["type"], "response.completed");
                    assert_eq!(end["response"]["end_turn"], true);
                    assert_eq!(end["response"]["output"], json!(done));
                    done
                } else {
                    let val: Value = serde_json::from_str(raw).unwrap();
                    assert_eq!(val["status"], "completed");
                    val["output"].as_array().unwrap().clone()
                };
                let actual = output
                    .iter()
                    .map(|i| {
                        (
                            i["phase"].as_str().unwrap(),
                            i["content"][0]["text"].as_str().unwrap(),
                        )
                    })
                    .collect::<Vec<_>>();
                let expected = r3_expected(mode, stream);
                let canon = output
                    .iter()
                    .map(|i| crate::turn::canonical_item(i).unwrap().unwrap())
                    .collect::<Vec<_>>();
                let expected_canon=expected.iter().map(|(phase,text)|json!({"type":"message","role":"assistant","phase":phase,"parts":[text]})).collect::<Vec<_>>();
                let row = threads.get("session:r3-explicit").unwrap();
                let input = crate::turn::canonical_input(&request).unwrap();
                eprintln!("R3 INDEPENDENT mode={mode} stream={stream} gap={gap} actual={actual:?} canonical={canon:?} input_len={}",row.input_len);
                assert_eq!(row.input_len, input.len() + canon.len());
                let input_digest = crate::session::prefix_extend([0; 32], &input);
                let actual_digest = crate::session::prefix_extend(input_digest, &canon);
                let expected_digest = crate::session::prefix_extend(input_digest, &expected_canon);
                assert_eq!(row.prefix_sha256, actual_digest);
                assert!(row.sending.is_none());
                assert_eq!(
                    driver
                        .native_fixture_calls
                        .load(std::sync::atomic::Ordering::SeqCst),
                    1
                );
                eprintln!("R3 canonical committed digest={:02x?} expected={:02x?}; actual digest verified, pending clear, Native sends=1",row.prefix_sha256,expected_digest);
                assert_eq!(actual, expected, "{mode} stream={stream} gap={gap}");
                assert_eq!(canon, expected_canon);
                assert_eq!(row.prefix_sha256, expected_digest);
            }
        }
    }

    // Explicit W2 cross-language oracles. These call real producer callbacks,
    // the real CDP pipe, the public Responses handler and canonical binding.
    #[tokio::test]
    #[ignore = "requires Node.js for real revision, withdrawal and exact wire fixtures"]
    async fn w2_actual_revision_overbound_and_exact_wire_matrix() {
        let history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        let cases = [
            ("w2-active-append", "Initial", "Initial again $6"),
            ("w2-active-incompatible", "Check ", "Revised `new`"),
            ("w2-active-same-prefix", "Check ", "Check `new`"),
            ("w2-active-held", "Initial", "`new`"),
            ("w2-overbound-reappear", "Check ", "New"),
            ("w2-overbound-terminal", "Check ", ""),
            ("r2-phase-held", "$5", "$6"),
            ("r2-phase-visible", "First", "$6"),
            ("r3-explicit-hint-final", "", "Final"),
            ("r3-explicit-revision", "", "$6"),
        ];
        let mut outcomes = std::collections::BTreeMap::new();
        for (mode, old, changed) in cases {
            for (stream, gap, exact) in [
                (true, 180, false),
                (true, 0, false),
                (false, 0, false),
                (true, 180, true),
                (true, 0, true),
                (false, 0, true),
            ] {
                // R2 phase already exercises both live schedules. Its additional
                // JSON oracle here proves canonical output without synthetic events.
                if mode.starts_with("r2-phase-") && (stream || exact) {
                    continue;
                }
                // R3 normal wire schedules are preserved in the independent test.
                if mode.starts_with("r3-") && !exact {
                    continue;
                }
                let failure = mode == "w2-overbound-terminal";
                let mut request =
                    json!({"input":"synthetic W2 ordered public projection","stream":stream});
                if exact {
                    request["text"] = json!({"format":{"type":"json_object"}});
                }
                let driver = MockDriver::new(json!({"test_native_fixture":mode,"test_gap_ms":gap}));
                let threads = Arc::new(crate::session::ResponseThreadMap::default());
                let result = crate::responses::handle_responses(
                    driver.clone(),
                    &Default::default(),
                    &history,
                    threads.clone(),
                    Some("w2-wire".into()),
                    request.clone(),
                )
                .await;
                let mut done = vec![];
                if !stream && failure {
                    let err = result.expect_err("expected terminal bound error");
                    assert_eq!(err.code, "chatgpt_driver_failed", "{mode} exact={exact}");
                    assert!(err.detail.contains("native_content_bound"));
                } else {
                    let bytes = to_bytes(result.unwrap().into_body(), 1024 * 1024)
                        .await
                        .unwrap();
                    let raw = std::str::from_utf8(&bytes).unwrap();
                    assert!(!raw.contains("FIXTURE_PRIVATE_"));
                    if stream {
                        let frames = raw
                            .lines()
                            .filter_map(|l| l.strip_prefix("data: "))
                            .map(|l| serde_json::from_str::<Value>(l).unwrap())
                            .collect::<Vec<_>>();
                        let mut active = None;
                        let mut part = None;
                        let mut phase = Value::Null;
                        let mut emitted = String::new();
                        for (seq, f) in frames.iter().enumerate() {
                            assert_eq!(f["sequence_number"], seq);
                            match f["type"].as_str().unwrap() {
                                "response.output_item.added" => {
                                    assert!(active.is_none());
                                    assert!(part.is_none());
                                    assert_eq!(f["output_index"], done.len());
                                    active = Some(f["item"]["id"].clone());
                                    phase = f["item"]["phase"].clone();
                                    if exact {
                                        assert!(matches!(
                                            phase.as_str(),
                                            Some("commentary" | "final_answer")
                                        ));
                                    }
                                }
                                "response.content_part.added" => {
                                    assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                                    assert_eq!(f["output_index"], done.len());
                                    assert_eq!(f["content_index"], 0);
                                    assert!(part.replace(f["content_index"].clone()).is_none());
                                    emitted.clear();
                                }
                                "response.output_text.delta" => {
                                    assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                                    assert_eq!(part.as_ref().unwrap(), &f["content_index"]);
                                    assert_eq!(f["output_index"], done.len());
                                    let delta = f["delta"].as_str().unwrap();
                                    assert!(!delta.is_empty());
                                    emitted.push_str(delta);
                                }
                                "response.output_text.done" => {
                                    assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                                    assert_eq!(part.as_ref().unwrap(), &f["content_index"]);
                                    assert_eq!(f["text"], emitted);
                                }
                                "response.content_part.done" => {
                                    assert_eq!(active.as_ref().unwrap(), &f["item_id"]);
                                    assert_eq!(part.take().unwrap(), f["content_index"]);
                                    assert_eq!(f["part"]["text"], emitted);
                                }
                                "response.output_item.done" => {
                                    assert_eq!(active.take().unwrap(), f["item"]["id"]);
                                    assert!(part.is_none());
                                    assert_eq!(f["output_index"], done.len());
                                    assert_eq!(f["item"]["content"][0]["text"], emitted);
                                    if phase.is_null() {
                                        assert!(matches!(
                                            f["item"]["phase"].as_str(),
                                            Some("partial_answer" | "final_answer")
                                        ));
                                    } else {
                                        assert_eq!(f["item"]["phase"], phase);
                                    }
                                    done.push(f["item"].clone());
                                }
                                _ => {}
                            }
                        }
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
                        let end = frames.last().unwrap();
                        if failure {
                            assert_eq!(end["type"], "response.failed");
                            assert_eq!(end["response"]["output"], json!([]));
                            assert_eq!(end["response"]["error"]["code"], "chatgpt_driver_failed");
                            assert!(end["response"]["error"]["message"]
                                .as_str()
                                .unwrap()
                                .contains("native_content_bound"));
                            assert!(!frames.iter().any(|f| f["type"] == "response.completed"));
                            assert!(!raw.contains("Check `old`"));
                            assert!(!raw.contains(&"x".repeat(1024)));
                        } else {
                            assert!(active.is_none());
                            assert!(part.is_none());
                            assert_eq!(end["type"], "response.completed");
                            assert_eq!(end["response"]["end_turn"], true);
                            assert_eq!(end["response"]["output"], json!(done));
                            assert_eq!(
                                frames
                                    .iter()
                                    .filter(|f| f["type"] == "response.completed")
                                    .count(),
                                1
                            );
                        }
                    } else {
                        let val: Value = serde_json::from_str(raw).unwrap();
                        assert_eq!(val["status"], "completed");
                        done = val["output"].as_array().unwrap().clone();
                    }
                }
                let row = threads.get("session:w2-wire").unwrap();
                assert!(row.sending.is_none(), "{mode}");
                assert_eq!(row.chat_id, "chat-native-1");
                assert_eq!(
                    driver
                        .native_fixture_calls
                        .load(std::sync::atomic::Ordering::SeqCst),
                    1
                );
                let input = crate::turn::canonical_input(&request).unwrap();
                let input_digest = crate::session::prefix_extend([0; 32], &input);
                if failure {
                    let binding = row.native.unwrap();
                    assert!(binding.output_unavailable);
                    assert_eq!(row.input_len, input.len());
                    assert_eq!(row.prefix_sha256, input_digest);
                    // No graph head was supplied by this Native callback fixture.
                    assert!(binding.remote_head.is_none());
                    assert!(binding.user_message_id.is_some());
                    assert!(binding.parent_message_id.is_some());
                    assert!(outcomes.insert((mode, stream, gap, exact), false).is_none());
                    eprintln!("W2 bound failure {mode} stream={stream} gap={gap} exact={exact}: remote settled, pending clear, no canonical output");
                    continue;
                }
                let expected = if mode.starts_with("w2-active-") {
                    let mut items = vec![];
                    // Independent raw-mode oracle: exact preserves public commentary
                    // verbatim, including otherwise held backticks/currency. The
                    // distinct b/c observations close a before its revision.
                    if stream {
                        let original = if exact
                            && matches!(mode, "w2-active-incompatible" | "w2-active-same-prefix")
                        {
                            "Check `old`"
                        } else {
                            old
                        };
                        items.push(("commentary", original));
                    }
                    items.extend([
                        ("commentary", "$5"),
                        ("commentary", "`held`"),
                        ("commentary", changed),
                        ("final_answer", "Final"),
                    ]);
                    items
                } else if mode == "w2-overbound-reappear" {
                    let mut items = vec![];
                    if stream && !exact {
                        items.push(("partial_answer", old));
                    }
                    items.push(("commentary", "$5"));
                    if !exact {
                        items.push(("partial_answer", changed));
                    }
                    items.push(("final_answer", "Final"));
                    items
                } else if mode.starts_with("r2-phase-") {
                    vec![("partial_answer", old), ("final_answer", changed)]
                } else if mode == "r3-explicit-revision" {
                    vec![
                        ("commentary", "Checking `fixture`"),
                        ("final_answer", changed),
                    ]
                } else {
                    vec![("final_answer", changed)]
                };
                let actual = done
                    .iter()
                    .map(|i| {
                        (
                            i["phase"].as_str().unwrap(),
                            i["content"][0]["text"].as_str().unwrap(),
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    actual, expected,
                    "{mode} stream={stream} gap={gap} exact={exact}"
                );
                let canon = done
                    .iter()
                    .map(|i| crate::turn::canonical_item(i).unwrap().unwrap())
                    .collect::<Vec<_>>();
                let expected_canon=expected.iter().map(|(phase,text)|json!({"type":"message","role":"assistant","phase":phase,"parts":[text]})).collect::<Vec<_>>();
                assert_eq!(canon, expected_canon);
                assert_eq!(row.input_len, input.len() + expected_canon.len());
                let expected_digest = crate::session::prefix_extend(input_digest, &expected_canon);
                assert_eq!(row.prefix_sha256, expected_digest);
                let binding = row.native.unwrap();
                assert!(!binding.output_unavailable);
                assert!(binding.user_message_id.is_some());
                assert!(binding.parent_message_id.is_some());
                assert!(binding.remote_head.is_none());
                assert!(outcomes.insert((mode, stream, gap, exact), true).is_none());
                eprintln!("W2 actual {mode} stream={stream} gap={gap} exact={exact}: {actual:?} digest={expected_digest:02x?}");
            }
        }
        assert_eq!(outcomes.len(), 44);
        assert_eq!(outcomes.values().filter(|&&ok| ok).count(), 38);
        assert_eq!(
            outcomes
                .iter()
                .filter(|((mode, _, _, exact), ok)| mode.starts_with("w2-active-")
                    && *exact
                    && **ok)
                .count(),
            12
        );
    }

    #[tokio::test]
    #[ignore = "R3 independent synthetic official CLI fixture"]
    async fn r3_independent_explicit_cli() {
        let chosen = std::env::var("R3_EXPLICIT_MODE").ok();
        if let Some(mode) = chosen.as_deref() {
            native_codex_fixture(&[mode]).await;
        } else {
            native_codex_fixture(&[
                "r3-explicit-visible",
                "r3-explicit-equal",
                "r3-explicit-revision",
                "r3-explicit-hint",
                "r3-explicit-committed-phase",
                "r3-explicit-hint-final",
            ])
            .await;
        }
    }

    async fn native_codex_fixture(modes: &[&str]) {
        use std::time::Duration;
        let version = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("codex")
                .arg("--version")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("native fixture Codex version deadline")
        .expect("read native fixture Codex version");
        assert!(
            version.status.success(),
            "native fixture Codex version failed"
        );
        let version = String::from_utf8(version.stdout).expect("native fixture Codex version");
        let version = version.trim();
        assert!(
            version.starts_with("codex-cli "),
            "unexpected fixture CLI: {version}"
        );
        let root = std::env::temp_dir().join(format!(
            "provider-native-{}",
            config::random_hex(8).unwrap()
        ));
        for &mode in modes {
            let root = root.join(mode);
            let home = root.join("codex");
            let cwd = root.join("work");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&cwd).unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let raw = "VISIBLE_FIXTURE_ANSWER <badge color=\"success\">Ready</badge> `Vec<T>`";
            let out_file = root.join("last-message.txt");
            let driver = MockDriver::new(
                json!({"test_native_fixture":mode,"test_gap_ms":if mode.starts_with("r3-") && std::env::var("R3_EXPLICIT_GAP").as_deref()==Ok("0"){0}else if mode=="final"{18000}else if mode.starts_with("progress-") || mode.starts_with("review-inline-"){1200}else if mode.starts_with("r2-") || mode.starts_with("r3-"){180}else{0}}),
            );
            let router = build_router(
                driver.clone(),
                Default::default(),
                Default::default(),
                "fixture-control-token".to_owned(),
                Arc::new(RwLock::new(None)),
            );
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            std::fs::write(
                home.join("config.toml"),
                format!(
                    r#"
model = "fixture-model-thinking"
model_provider = "chatgpt_desktop"
approval_policy = "never"
sandbox_mode = "danger-full-access"
check_for_update_on_startup = false
web_search = "disabled"
[features]
memories = false
[analytics]
enabled = false
[feedback]
enabled = false
[model_providers.chatgpt_desktop]
name = "Isolated Provider fixture"
base_url = "http://{addr}/v1"
requires_openai_auth = false
wire_api = "responses"
stream_idle_timeout_ms = 15000
request_max_retries = 0
stream_max_retries = 0
"#
                ),
            )
            .unwrap();
            let mut command = tokio::process::Command::new("codex");
            command.args([
                "--no-daemon",
                "exec",
                "--json",
                "-o",
                out_file.to_str().unwrap(),
                "--skip-git-repo-check",
                "-s",
                "danger-full-access",
            ]);
            if mode == "exact" {
                let schema = root.join("output-schema.json");
                std::fs::write(&schema,json!({"type":"object","properties":{"literal":{"type":"string"}},"required":["literal"],"additionalProperties":false}).to_string()).unwrap();
                command.arg("--output-schema").arg(schema);
            }
            let output = tokio::time::timeout(
                Duration::from_secs(35),
                command
                    .arg("Run the streaming fixture")
                    .current_dir(&cwd)
                    .env("CODEX_HOME", &home)
                    .env("CODEX_DISABLE_UPDATE_PROMPT", "1")
                    .env_remove("CODEX_SHARED_HOME")
                    .env_remove("CODEX_SQLITE_HOME")
                    .env_remove("CODEX_THREAD_ID")
                    .env_remove("CODEX_SHARED_EXTRA_FILES")
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .unwrap()
            .unwrap();
            server.abort();
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            let success = matches!(
                mode,
                "final"
                    | "normal"
                    | "revised"
                    | "uninterrupted"
                    | "late-partial"
                    | "interrupted-final"
                    | "empty"
                    | "partial"
                    | "exact"
                    | "progress-committed"
                    | "progress-mutable"
                    | "progress-missing-status"
                    | "review-inline-committed"
                    | "review-inline-mutable"
                    | "review-inline-missing"
                    | "review-inline-currency"
                    | "review-inline-wholly-held"
                    | "review-inline-revision"
                    | "review-inline-answer"
                    | "r2-order"
                    | "r2-withdraw"
                    | "r2-phase-held"
                    | "r2-phase-visible"
            ) || mode.starts_with("r3-explicit-");
            assert_eq!(
                output.status.success(),
                success,
                "{mode}: {stderr}\n{stdout}"
            );
            let items: Vec<Value> = stdout
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            assert_eq!(
                driver
                    .native_fixture_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                1,
                "{mode}: {stdout}"
            );
            assert!(
                !stdout.contains("FIXTURE_PRIVATE_")
                    && !stdout.contains("FIXTURE_MALFORMED_PRIVATE")
                    && !stdout.contains("DRAFT_NOT_EXACT")
            );
            let expected_rendered = crate::presentation::render_for_codex_tui(raw);
            let agent_messages: Vec<_> = items
                .iter()
                .filter(|v| v["type"] == "item.completed" && v["item"]["type"] == "agent_message")
                .filter_map(|v| v["item"]["text"].as_str())
                .collect();
            let expected = match mode {
                "final" => vec![
                    "VISIBLE_FIXTURE_DRAFT",
                    "LATE_PUBLIC_PROGRESS",
                    "LATE_PUBLIC_PROGRESS",
                    expected_rendered.as_str(),
                ],
                "normal" | "revised" => vec![
                    "VISIBLE_FIXTURE_DRAFT",
                    "LATE_PUBLIC_PROGRESS",
                    "LATE_PUBLIC_PROGRESS",
                    expected_rendered.as_str(),
                    "TRAILING_PUBLIC_PROGRESS",
                ],
                "progress-committed" | "progress-mutable" | "progress-missing-status" => {
                    vec!["PROBE_PUBLIC_PREAMBLE", "PROBE_FINAL"]
                }
                "review-inline-committed"
                | "review-inline-mutable"
                | "review-inline-missing"
                | "review-inline-answer" => vec!["Checking the `fixture`", "PROBE_FINAL"],
                "review-inline-currency" => vec!["Checking: $5", "PROBE_FINAL"],
                "review-inline-wholly-held" => vec!["`fixture`", "PROBE_FINAL"],
                "review-inline-revision" => {
                    vec!["Checking the `fixture`", "Revised: $6", "PROBE_FINAL"]
                }
                m if m.starts_with("r3-explicit-") => r3_expected(m, true)
                    .into_iter()
                    .map(|(_, text)| text)
                    .collect(),
                "r2-phase-held" => vec!["$5", "$6"],
                "r2-phase-visible" => vec!["First", "$6"],
                "r2-order" => vec![
                    "Draft",
                    "`held`",
                    "$6",
                    "Draft",
                    "Actual late $7",
                    "Actual late $8",
                ],
                "r2-withdraw" => vec![
                    "Check `a`",
                    "$5",
                    "$5",
                    "Working",
                    "Revised ",
                    "Revised `d`",
                    "Final",
                ],
                "uninterrupted" => vec!["SINGLE_SOURCE_BEGIN END"],
                "late-partial" => vec!["Draft", "Working", "Final"],
                "interrupted-final" => vec!["Draft", "Working", "Draft"],
                "partial" => vec!["PARTIAL_ONLY"],
                "exact" => vec![
                    "EXACT_PUBLIC_PROGRESS",
                    r#"{"literal":"<badge>exact</badge>"}"#,
                ],
                _ => vec![],
            };
            if mode.starts_with("progress-")
                || mode.starts_with("review-inline-")
                || mode.starts_with("r2-")
                || mode.starts_with("r3-")
            {
                eprintln!(
                    "progress CLI mode={mode} agent_messages={agent_messages:?} last_output={:?}",
                    std::fs::read_to_string(&out_file).unwrap().trim_end()
                );
            }
            assert_eq!(agent_messages, expected, "{mode}: {stdout}");
            if success {
                assert!(
                    items.iter().any(|v| v["type"] == "turn.completed"),
                    "{mode}: {stdout}"
                );
                // Official 0.174 exec chooses the last agent message from the
                // completed turn, not necessarily the final-answer phase.
                let cli_out = std::fs::read_to_string(&out_file).unwrap();
                assert_eq!(
                    cli_out.strip_suffix('\n').unwrap_or(&cli_out),
                    expected.last().copied().unwrap_or(""),
                    "{mode}: native -o bytes"
                );
            } else {
                assert!(
                    items.iter().any(|v| v["type"] == "turn.failed"),
                    "{mode}: {stdout}"
                );
                let code = match mode {
                    "stopped" => "ChatGPT generation was stopped",
                    "policy" => "Synthetic native refusal",
                    _ => "completion_outcome_unknown",
                };
                assert!(stdout.contains(code), "{mode}: {stdout}");
            }
            if matches!(mode, "normal" | "final" | "revised") {
                let reasons: Vec<_> = items
                    .iter()
                    .filter(|v| v["type"] == "item.completed" && v["item"]["type"] == "reasoning")
                    .filter_map(|v| v["item"]["text"].as_str())
                    .collect();
                assert_eq!(
                    reasons,
                    [
                        "VISIBLE_FIXTURE_SUMMARY",
                        "Running TermuxFixture.no_effect\nFailed TermuxFixture.no_effect"
                    ],
                    "{stdout}"
                );
                let sessions = std::process::Command::new("rg")
                    .args(["-l", "VISIBLE_FIXTURE_SUMMARY"])
                    .arg(home.join("sessions"))
                    .output()
                    .unwrap();
                let logs = String::from_utf8(sessions.stdout).unwrap();
                assert!(logs.lines().any(|path| std::fs::read_to_string(path)
                    .is_ok_and(|log| log.contains("VISIBLE_FIXTURE_ANSWER")
                        && log.contains("VISIBLE_FIXTURE_SUMMARY"))));
            }
            eprintln!("{version} local fixture mode={mode}: status={} Native sends=1 agent_messages={} terminal={}",output.status,agent_messages.len(),if success{"completed"}else{"failed"});
            std::fs::remove_dir_all(&root).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires Node.js for the actual Page Driver producer fixture"]
    async fn a62_progress_visible_before_later_callback() {
        assert_progress_wire(&[
            "progress-committed",
            "progress-mutable",
            "progress-missing-status",
        ])
        .await;
    }

    #[tokio::test]
    #[ignore = "requires Node.js for the actual Page Driver producer fixture"]
    async fn a62_inline_progress_closes_before_later_callback() {
        assert_progress_wire(&[
            "review-inline-committed",
            "review-inline-mutable",
            "review-inline-missing",
        ])
        .await;
    }

    #[tokio::test]
    #[ignore = "requires Node.js for the actual Page Driver producer fixture"]
    async fn a62_held_progress_and_answer_revisions() {
        assert_progress_wire(&[
            "review-inline-currency",
            "review-inline-wholly-held",
            "review-inline-revision",
            "review-inline-answer",
        ])
        .await;
    }

    async fn assert_progress_wire(modes: &[&str]) {
        use futures_util::StreamExt;
        let history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        for &mode in modes {
            let (preamble, safe, phase, revised) = match mode {
                "review-inline-committed" => (
                    "Checking the `fixture`",
                    "Checking the `fixture`",
                    "commentary",
                    false,
                ),
                "review-inline-mutable" | "review-inline-missing" => (
                    "Checking the `fixture`",
                    "Checking the ",
                    "commentary",
                    false,
                ),
                "review-inline-currency" => ("Checking: $5", "Checking: ", "commentary", false),
                "review-inline-wholly-held" => ("`fixture`", "", "commentary", false),
                "review-inline-revision" => (
                    "Checking the `fixture`",
                    "Checking the ",
                    "commentary",
                    true,
                ),
                "review-inline-answer" => (
                    "Checking the `fixture`",
                    "Checking the ",
                    "partial_answer",
                    false,
                ),
                _ => (
                    "PROBE_PUBLIC_PREAMBLE",
                    "PROBE_PUBLIC_PREAMBLE",
                    "commentary",
                    false,
                ),
            };
            let driver = MockDriver::new(json!({"test_native_fixture":mode,"test_gap_ms":1200}));
            let threads = Arc::new(crate::session::ResponseThreadMap::default());
            let request = json!({"input":"synthetic public progress","stream":true});
            let response = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("progress-timing".into()),
                request.clone(),
            )
            .await
            .unwrap();
            let start = tokio::time::Instant::now();
            let mut stream = response.into_body().into_data_stream();
            let mut timeline = vec![];
            let mut all = vec![];
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.unwrap();
                for raw in std::str::from_utf8(&chunk)
                    .unwrap()
                    .lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                {
                    let event: Value = serde_json::from_str(raw).unwrap();
                    if matches!(
                        event["type"].as_str(),
                        Some(
                            "response.output_text.delta" | "response.reasoning_summary_text.delta"
                        )
                    ) {
                        timeline.push((
                            start.elapsed().as_millis(),
                            event["delta"].as_str().unwrap().to_owned(),
                        ));
                    }
                    all.push(event);
                }
            }
            eprintln!("progress wire mode={mode}: {timeline:?}");
            let mut expected = vec![];
            if !safe.is_empty() {
                expected.push(safe);
            }
            if let Some(suffix) = preamble
                .strip_prefix(safe)
                .filter(|suffix| !suffix.is_empty())
            {
                expected.push(suffix);
            }
            expected.extend(["Running MCP tool", "Completed MCP tool"]);
            if revised {
                expected.extend(["Revised: ", "$6"]);
            }
            expected.push("PROBE_FINAL");
            let labels = timeline
                .iter()
                .map(|entry| entry.1.as_str())
                .collect::<Vec<_>>();
            assert_eq!(labels, expected, "{mode}");
            let timestamp = |label| timeline.iter().find(|entry| entry.1 == label).unwrap().0;
            assert!(
                timestamp("Completed MCP tool") - timestamp("Running MCP tool") >= 1000,
                "{mode}"
            );
            assert!(
                timestamp("PROBE_FINAL") - timestamp("Completed MCP tool") >= 1000,
                "{mode}"
            );
            if mode.starts_with("review-inline-") && !safe.is_empty() {
                assert!(
                    timestamp("Running MCP tool") - timeline[0].0 >= 1000,
                    "{mode}: initial safe bytes not early"
                );
            }
            let mut active = None;
            let mut done = vec![];
            for (seq, event) in all.iter().enumerate() {
                assert_eq!(event["sequence_number"], seq, "{mode}");
                assert!(!event.to_string().contains("FIXTURE_PRIVATE_"), "{mode}");
                match event["type"].as_str().unwrap() {
                    "response.output_item.added" => {
                        assert!(active.is_none());
                        assert_eq!(event["output_index"], done.len());
                        active = Some(event["item"]["id"].clone());
                    }
                    "response.output_item.done" => {
                        assert_eq!(active.take().unwrap(), event["item"]["id"]);
                        assert_eq!(event["output_index"], done.len());
                        done.push(event["item"].clone());
                    }
                    _ if event.get("item_id").is_some() => {
                        assert_eq!(active.as_ref().unwrap(), &event["item_id"]);
                        assert_eq!(event["output_index"], done.len());
                    }
                    _ => {}
                }
            }
            assert!(active.is_none());
            let terminal = all.last().unwrap();
            assert_eq!(terminal["type"], "response.completed");
            assert_eq!(terminal["response"]["end_turn"], true);
            assert_eq!(terminal["response"]["output"], json!(done));
            let message = |phase, text| json!({"type":"message","role":"assistant","parts":[text],"phase":phase});
            let mut canonical = vec![
                message(phase, preamble),
                json!({"type":"reasoning","summary":[{"type":"summary_text","text":"Running MCP tool"},{"type":"summary_text","text":"Completed MCP tool"}]}),
            ];
            if revised {
                canonical.push(message("commentary", "Revised: $6"));
            }
            canonical.push(message("final_answer", "PROBE_FINAL"));
            assert_eq!(
                done.iter()
                    .map(|item| crate::turn::canonical_item(item).unwrap().unwrap())
                    .collect::<Vec<_>>(),
                canonical,
                "{mode}"
            );
            let row = threads.get("session:progress-timing").unwrap();
            let input = crate::turn::canonical_input(&request).unwrap();
            assert!(row.sending.is_none());
            assert_eq!(row.input_len, input.len() + canonical.len());
            assert_eq!(
                row.prefix_sha256,
                crate::session::prefix_extend(
                    crate::session::prefix_extend([0; 32], &input),
                    &canonical
                ),
                "{mode}"
            );
            assert!(!row.native.unwrap().output_unavailable);
            assert_eq!(
                driver
                    .native_fixture_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                1
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires Node.js for the actual Page Driver producer fixture"]
    async fn a5_page_driver_cdp_responses_wire_contract() {
        use std::sync::atomic::Ordering;
        let history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        let fixture = |mode| MockDriver::new(json!({"test_native_fixture":mode}));
        let body = |stream| json!({"input":[{"role":"user","content":"First fixture input"}],"stream":stream});
        let parse = |bytes: &[u8]| -> Vec<Value> {
            std::str::from_utf8(bytes)
                .unwrap()
                .lines()
                .filter_map(|line| {
                    line.strip_prefix("data: ")
                        .map(|data| serde_json::from_str(data).unwrap())
                })
                .collect()
        };
        for mode in [
            "normal",
            "revised",
            "uninterrupted",
            "late-partial",
            "interrupted-final",
            "exact",
        ] {
            let driver = fixture(mode);
            let request = |stream| {
                let mut request = body(stream);
                if mode == "exact" {
                    request["text"] = json!({"format":{"type":"json_object"}});
                }
                request
            };
            let response = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                Arc::new(Default::default()),
                Some("wire-sse".into()),
                request(true),
            )
            .await
            .unwrap();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let events = parse(&bytes);
            let mut active: Option<Value> = None;
            let mut done = vec![];
            for (seq, event) in events.iter().enumerate() {
                assert_eq!(event["sequence_number"], seq, "{event}");
                match event["type"].as_str().unwrap() {
                    "response.output_item.added" => {
                        assert!(active.is_none(), "{event}");
                        assert_eq!(event["output_index"], done.len());
                        active = Some(event["item"].clone());
                    }
                    "response.output_item.done" => {
                        let start = active.take().unwrap();
                        assert_eq!(event["output_index"], done.len());
                        for field in ["id", "type"] {
                            assert_eq!(event["item"][field], start[field]);
                        }
                        if start["type"] == "message" && start.get("phase").is_none() {
                            assert!(matches!(
                                event["item"]["phase"].as_str(),
                                Some("partial_answer" | "final_answer")
                            ));
                        } else {
                            assert_eq!(event["item"]["phase"], start["phase"]);
                        }
                        done.push(event["item"].clone());
                    }
                    _ if event.get("item_id").is_some() => {
                        assert_eq!(event["item_id"], active.as_ref().unwrap()["id"]);
                        assert_eq!(event["output_index"], done.len());
                    }
                    _ => {}
                }
            }
            assert!(active.is_none());
            let last = events.last().unwrap();
            assert_eq!(last["type"], "response.completed");
            assert_eq!(last["response"]["end_turn"], true);
            assert_eq!(last["response"]["output"], json!(done));
            if mode == "exact" {
                assert_eq!(done.len(), 2);
                for (item, (phase, text)) in done.iter().zip([
                    ("commentary", "EXACT_PUBLIC_PROGRESS"),
                    ("final_answer", r#"{"literal":"<badge>exact</badge>"}"#),
                ]) {
                    assert_eq!(item["phase"], phase);
                    assert_eq!(item["content"][0]["text"], text);
                }
                assert!(!String::from_utf8_lossy(&bytes).contains("DRAFT_NOT_EXACT"));
            } else if matches!(mode, "uninterrupted" | "late-partial" | "interrupted-final") {
                let expected = match mode {
                    "uninterrupted" => vec![("final_answer", "SINGLE_SOURCE_BEGIN END")],
                    "late-partial" => vec![
                        ("partial_answer", "Draft"),
                        ("commentary", "Working"),
                        ("final_answer", "Final"),
                    ],
                    _ => vec![
                        ("partial_answer", "Draft"),
                        ("commentary", "Working"),
                        ("final_answer", "Draft"),
                    ],
                };
                assert_eq!(
                    done.iter()
                        .map(|item| (
                            item["phase"].as_str().unwrap(),
                            item["content"][0]["text"].as_str().unwrap()
                        ))
                        .collect::<Vec<_>>(),
                    expected
                );
            } else {
                assert_eq!(
                    done.iter()
                        .map(|v| (
                            v["type"].as_str().unwrap(),
                            v["phase"].as_str().unwrap_or("")
                        ))
                        .collect::<Vec<_>>(),
                    [
                        ("reasoning", ""),
                        ("message", "partial_answer"),
                        ("reasoning", ""),
                        ("message", "commentary"),
                        ("message", "commentary"),
                        ("message", "final_answer"),
                        ("message", "commentary")
                    ]
                );
                assert_eq!(done[1]["content"][0]["text"], "VISIBLE_FIXTURE_DRAFT");
                assert_eq!(done[3]["content"][0]["text"], "LATE_PUBLIC_PROGRESS");
                assert_eq!(done[3]["content"], done[4]["content"]);
                assert_ne!(done[3]["id"], done[4]["id"]);
                assert_eq!(
                    done[5]["content"][0]["text"],
                    crate::presentation::render_for_codex_tui(
                        "VISIBLE_FIXTURE_ANSWER <badge color=\"success\">Ready</badge> `Vec<T>`"
                    )
                );
                assert_eq!(done[6]["content"][0]["text"], "TRAILING_PUBLIC_PROGRESS");
            }
            assert!(!String::from_utf8_lossy(&bytes).contains("FIXTURE_PRIVATE_"));
            let response = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                Arc::new(Default::default()),
                Some("wire-json".into()),
                request(false),
            )
            .await
            .unwrap();
            let val: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            let items = val["output"].as_array().unwrap();
            // The same-source revision has already emitted a live partial item;
            // the terminal snapshot retains only its later final projection.
            let mut surviving = done;
            if mode == "revised" {
                // Without the superseded partial, the two adjacent reasoning
                // items share one wire item, preserving every summary part.
                let tool_progress = surviving.remove(2);
                surviving.remove(1);
                surviving[0]["summary"]
                    .as_array_mut()
                    .unwrap()
                    .extend(tool_progress["summary"].as_array().unwrap().iter().cloned());
            }
            if mode == "interrupted-final" {
                surviving.remove(0);
            }
            assert_eq!(items.len(), surviving.len(), "{mode}: {items:?}");
            for (a, b) in items.iter().zip(surviving) {
                for field in ["type", "phase", "content", "summary"] {
                    assert_eq!(a[field], b[field], "{mode}: {field}");
                }
            }
            assert_eq!(driver.native_fixture_calls.load(Ordering::SeqCst), 2);
        }
        for (mode, code, pending) in [
            ("stopped", "chatgpt_generation_stopped", false),
            ("policy", "content_policy_violation", true),
            ("unknown", "chatgpt_driver_failed", true),
            ("conflict", "chatgpt_driver_failed", true),
        ] {
            let driver = fixture(mode);
            let threads = Arc::new(crate::session::ResponseThreadMap::default());
            let response = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("wire-error".into()),
                body(true),
            )
            .await
            .unwrap();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let events = parse(&bytes);
            let terminal = events.last().unwrap();
            assert_eq!(terminal["type"], "response.failed", "{mode}: {terminal}");
            assert_eq!(
                terminal["response"]["error"]["code"], code,
                "{mode}: {terminal}"
            );
            assert!(!events.iter().any(|v| v["type"] == "response.completed"));
            assert!(!String::from_utf8_lossy(&bytes).contains("FIXTURE_PRIVATE_"));
            let row = threads.get("session:wire-error").unwrap();
            assert_eq!(row.sending.is_some(), pending, "{mode}");
            if let Some(send) = row.sending {
                assert!(send.admitted);
                assert_eq!(send.chat_id.as_deref(), Some("chat-native-1"));
            } else {
                assert!(row.native.unwrap().output_unavailable);
            }
            assert_eq!(driver.native_fixture_calls.load(Ordering::SeqCst), 1);
        }
        let driver = fixture("empty");
        let threads = Arc::new(crate::session::ResponseThreadMap::default());
        let response = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("wire-empty".into()),
            body(false),
        )
        .await
        .unwrap();
        let val: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(val["output"], json!([]));
        let entry = threads.get("session:wire-empty").unwrap();
        assert!(entry.sending.is_none());
        let binding = entry.native.unwrap();
        assert!(binding.remote_head.is_none());
        let replay = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("wire-empty".into()),
            body(false),
        )
        .await
        .unwrap_err();
        assert_eq!(replay.code, "response_input_already_sent");
        assert_eq!(driver.native_fixture_calls.load(Ordering::SeqCst), 1);
        let mut next = body(false);
        next["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"Second fixture input"}));
        let response = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("wire-empty".into()),
            next,
        )
        .await
        .unwrap();
        let val: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(val["output"], json!([]));
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(
            sent["native_candidate"]["previous_origin"]["user_message_id"],
            json!(binding.user_message_id)
        );
        assert_eq!(
            sent["native_candidate"]["previous_origin"]["parent_message_id"],
            json!(binding.parent_message_id)
        );
        let messages = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(messages.iter().filter(|m| m["role"] == "user").count(), 1);
        assert!(messages
            .iter()
            .any(|m| m["parts"][0] == "Second fixture input"));
        assert_eq!(driver.native_fixture_calls.load(Ordering::SeqCst), 2);
        assert!(threads.get("session:wire-empty").unwrap().sending.is_none());
    }

    #[tokio::test]
    async fn control_plane_rejects_dotdot_and_control_char_ids() {
        let driver =
            MockDriver::new(json!({"state":"settled","assistant_text":"hi","tool_calls":[]}));
        let tok = "secret-token-0123456789abcdef0123456789";
        let router = build_router(
            driver,
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            tok.to_owned(),
            Arc::new(RwLock::new(None)),
        );
        for uri in [
            "/control/projects/..",
            "/control/chats/..",
            "/control/chats/.",
        ] {
            let r = oneshot(
                router.clone(),
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::BAD_REQUEST, "uri={uri}");
        }
    }

    #[tokio::test]
    async fn responses_stream_client_disconnect_triggers_stop_generation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        struct SlowDriver {
            stopped: Arc<AtomicBool>,
            started: Arc<tokio::sync::Notify>,
        }
        impl DriverBackend for SlowDriver {
            fn host_running(&self) -> BoxFuture<'_, bool> {
                Box::pin(async { true })
            }
            fn status(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn read_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn rename_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_projects(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(
                        json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":null}),
                    )
                })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(json!({"state":"ok","account_id":"fixture-account","project_id":"p-slow"}))
                })
            }
            fn send_message<'a>(
                &'a self,
                p: Value,
                _events: Option<crate::cdp::LaneSender>,
                _binding: Option<&'a crate::session::ThreadLease>,
                mut stop: Option<tokio::sync::watch::Receiver<bool>>,
            ) -> BoxFuture<'a, Result<Value>> {
                let started = Arc::clone(&self.started);
                Box::pin(async move {
                    started.notify_one();
                    let wait = async {
                        if let Some(stop) = &mut stop {
                            let _ = stop.wait_for(|v| *v).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    };
                    tokio::select! {
                        _ = wait => self.stop_generation(json!({"lane_id":p["lane_id"]})).await,
                        _ = tokio::time::sleep(Duration::from_secs(30)) =>
                            Ok(json!({"state":"settled","assistant_text":"late","tool_calls":[]})),
                    }
                })
            }
            fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"in_progress"})) })
            }
            fn stop_generation(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
                let stopped = Arc::clone(&self.stopped);
                Box::pin(async move {
                    if p.get("lane_id")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.starts_with("resp_"))
                    {
                        stopped.store(true, Ordering::Release);
                    }
                    Ok(json!({"state":"stopped","stopped":true}))
                })
            }
            fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","available":false})) })
            }
            fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_connectors(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","tunnels":[],"connectors":[]})) })
            }
            fn register_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn refresh_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
        }

        let stopped = Arc::new(AtomicBool::new(false));
        let started = Arc::new(tokio::sync::Notify::new());
        let driver: Arc<dyn DriverBackend> = Arc::new(SlowDriver {
            stopped: Arc::clone(&stopped),
            started: Arc::clone(&started),
        });
        let router = build_router(
            driver,
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            "tok-0123456789abcdef0123456789abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body = json!({"model":"auto","stream":true,"input":"long task"}).to_string();
        let req = format!(
            "POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut early = Vec::new();
        let admission = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                biased;
                _ = started.notified() => Ok(()),
                result = stream.read_to_end(&mut early) => Err(format!(
                    "response ended before fixture start: {result:?}: {}",
                    String::from_utf8_lossy(&early)
                )),
            }
        })
        .await;
        if !matches!(admission, Ok(Ok(()))) {
            drop(stream);
            srv.abort();
            let _ = srv.await;
            panic!("fixture never started: {admission:?}");
        }
        // Drop the client TCP stream mid-turn!
        drop(stream);

        // Wait briefly for Axum stream drop -> stop_generation() cancellation
        for _ in 0..40 {
            if stopped.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        srv.abort();
        let _ = srv.await;
        assert!(
            stopped.load(Ordering::Acquire),
            "disconnecting mid-stream must invoke stop_generation()"
        );
    }

    #[tokio::test]
    async fn control_connectors_auth_and_validation() {
        let token = "tok-0123456789abcdef0123456789abcdef";
        let driver: Arc<dyn DriverBackend> = Arc::new(MockDriver {
            reply: json!({"state":"settled","assistant_text":"ok","tool_calls":[]}),
            last_send: std::sync::Mutex::new(None),
            last_observe: std::sync::Mutex::new(None),
            host_is_running: true,
            catalog_status_calls: std::sync::atomic::AtomicUsize::new(0),
            catalog_status_override: None,
            project_list_calls: std::sync::atomic::AtomicUsize::new(0),
            project_create_calls: std::sync::atomic::AtomicUsize::new(0),
            native_fixture_calls: std::sync::atomic::AtomicUsize::new(0),
            test_hold: None,
        });
        let router = build_router(
            driver,
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            token.to_owned(),
            Arc::new(RwLock::new(None)),
        );

        // Unauthorized GET /control/connectors -> 401
        let unauth = tower_like::oneshot(
            router.clone(),
            axum::http::Request::builder()
                .method("GET")
                .uri("/control/connectors")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(unauth.status(), 401);

        // Authorized GET /control/connectors -> 200
        let listed = tower_like::oneshot(
            router.clone(),
            axum::http::Request::builder()
                .method("GET")
                .uri("/control/connectors")
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(listed.status(), 200);

        // Invalid tunnel_id -> 400
        let bad_tid = tower_like::oneshot(
            router.clone(),
            axum::http::Request::builder()
                .method("POST")
                .uri("/control/connectors")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"name":"TermuxShell","tunnel_id":"not-a-tunnel"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(bad_tid.status(), 400);

        // Valid register -> 200
        let ok_reg = tower_like::oneshot(
            router.clone(),
            axum::http::Request::builder()
                .method("POST")
                .uri("/control/connectors")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "name":"TermuxShell",
                        "tunnel_id":"tunnel_6b03b77cf8bc8191b405430734cc50f7",
                        "description":"Termux shell MCP"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(ok_reg.status(), 200);

        // Valid refresh -> 200
        let ok_ref = tower_like::oneshot(
            router,
            axum::http::Request::builder()
                .method("POST")
                .uri("/control/connectors/connector_mock1/refresh")
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(ok_ref.status(), 200);
    }

    #[tokio::test]
    async fn b3_v1_models_uses_fallback_when_stopped_and_one_catalog_status_when_running() {
        let token = "tok-b3-models-1234567890abcdef";
        let cfg = config::ModelConfig::default();
        let fallback = cfg.available.clone();
        for (host_is_running, expected_catalog_status_calls) in [(false, 0), (true, 1)] {
            let driver = MockDriver::model_route(
                host_is_running,
                json!({"state":"ok","host_running":true,"models":[]}),
            );
            let router = build_router(
                driver.clone(),
                cfg.clone(),
                config::HistoryConfig::default(),
                token.to_owned(),
                Arc::new(RwLock::new(None)),
            );
            let response = oneshot(
                router,
                Request::builder()
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(
                body["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|model| model["id"].as_str().unwrap().to_owned())
                    .collect::<Vec<_>>(),
                fallback,
                "host_running={host_is_running}"
            );
            assert_eq!(
                driver
                    .catalog_status_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                expected_catalog_status_calls,
                "host_running={host_is_running}: stopped uses configured fallback with zero driver calls"
            );
        }
    }

    #[tokio::test]
    async fn model_catalog_json_syncs_from_v1_models_and_control_status() {
        use std::os::unix::fs::MetadataExt;
        struct ModelsMockDriver(Value);
        impl DriverBackend for ModelsMockDriver {
            fn host_running(&self) -> BoxFuture<'_, bool> {
                Box::pin(async { true })
            }
            fn status(&self) -> BoxFuture<'_, Result<Value>> {
                let v = self.0.clone();
                Box::pin(async move { Ok(v) })
            }
            fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn read_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn rename_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn list_projects(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn send_message<'a>(
                &'a self,
                _: Value,
                _events: Option<crate::cdp::LaneSender>,
                _binding: Option<&'a crate::session::ThreadLease>,
                _stop: Option<tokio::sync::watch::Receiver<bool>>,
            ) -> BoxFuture<'a, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn stop_generation(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","available":false,"url":null})) })
            }
            fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","restarted":true})) })
            }
            fn list_connectors(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn register_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn refresh_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
        }

        let dir = env::temp_dir().join(format!(
            "cgp-catalog-{}-{}",
            std::process::id(),
            config::random_hex(4).unwrap()
        ));
        let catalog_path = dir.join("model-catalog.json");
        let driver = Arc::new(ModelsMockDriver(json!({
            "state": "ok",
            "auth_state": "authenticated",
            "models": [
                { "slug": "gpt-5-6", "title": "GPT-5.6 Sol", "description": "Older", "max_tokens": 52815 },
                { "slug": "gpt-5-6-instant", "title": "GPT-5.6 Sol", "max_tokens": 52815 },
                { "slug": "gpt-5-6-thinking", "title": "GPT-5.6 Sol", "max_tokens": 262144 },
                { "slug": "gpt-5-6-pro", "title": "GPT-5.6 Pro", "max_tokens": 410000 },
                { "slug": "gpt-5-6-mini", "title": "GPT-5.6 Luna", "max_tokens": 137000 },
                { "slug": "gpt-5-6-t-mini", "title": "GPT-5.6 Luna", "max_tokens": 262144 },
                { "slug": "gpt-6-sol-wm", "title": "GPT-6 Sol", "max_tokens": 262144 },
                { "slug": "research", "title": "Deep Research", "max_tokens": 34815 },
                { "slug": "gpt-6", "title": "GPT-6", "max_tokens": 52815 },
                { "slug": "gpt-6-instant", "title": "GPT-6", "max_tokens": 52815 },
                { "slug": "gpt-6-thinking", "title": "GPT-6", "max_tokens": 262144 },
                { "slug": "gpt-6-pro", "title": "GPT-6 Pro", "max_tokens": 410000 },
                { "slug": "gpt-6-mini", "title": "GPT-6", "max_tokens": 137000 },
                { "slug": "gpt-6-t-mini", "title": "GPT-6", "max_tokens": 262144 },
                { "slug": "gpt-6-2", "title": "GPT-6.2", "max_tokens": 52815 },
                { "slug": "gpt-6-2-instant", "title": "GPT-6.2", "max_tokens": 52815 },
                { "slug": "gpt-6-2-thinking", "title": "GPT-6.2", "description": "Latest flagship", "max_tokens": 262144 },
                { "slug": "chatgpt_alpha_model_external_access_reserved_gate_13", "title": "Gate", "tags": ["hidden"] }
            ]
        })));
        let token = "tok-cat-1234567890abcdef";
        let model_cfg = config::ModelConfig {
            compaction: None,
            reasoning_effort: "xhigh".to_owned(),
            ..Default::default()
        };
        let router = build_router_with_threads(
            driver,
            model_cfg,
            config::HistoryConfig::default(),
            config::McpConfig::default(),
            token.to_owned(),
            Arc::new(RwLock::new(None)),
            crate::responses::ResponseThreadMap::default(),
            Some(catalog_path.clone()),
            crate::stream::SSE_IDLE,
        );

        let res = oneshot(
            router.clone(),
            Request::builder()
                .method("GET")
                .uri("/v1/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let v1_body: Value =
            serde_json::from_slice(&to_bytes(res.into_body(), 1024 * 1024).await.unwrap()).unwrap();
        let v1_ids: Vec<&str> = v1_body["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x["id"].as_str())
            .collect();
        assert!(!v1_ids.contains(&"gpt-6-sol-wm"));
        assert!(!v1_ids.contains(&"chatgpt_alpha_model_external_access_reserved_gate_13"));

        let raw = std::fs::read_to_string(&catalog_path).unwrap();
        let cat: Value = serde_json::from_str(&raw).unwrap();
        let models = cat["models"].as_array().unwrap();
        let visible: Vec<&Value> = models
            .iter()
            .filter(|m| m["visibility"] == "list")
            .collect();
        let visible_pairs: Vec<(&str, &str, i64)> = visible
            .iter()
            .map(|m| {
                (
                    m["slug"].as_str().unwrap(),
                    m["display_name"].as_str().unwrap(),
                    m["priority"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            visible_pairs,
            vec![
                ("gpt-6-2", "GPT-6.2", 1),
                ("gpt-6", "GPT-6", 2),
                ("gpt-6-pro", "GPT-6 Pro", 3),
                ("gpt-6-mini", "GPT-6 Mini", 4),
                ("gpt-5-6", "GPT-5.6", 5),
                ("gpt-5-6-pro", "GPT-5.6 Pro", 6),
                ("gpt-5-6-mini", "GPT-5.6 Mini", 7),
                ("research", "Deep Research", 8),
            ]
        );
        assert_eq!(visible[0]["default_reasoning_level"], "xhigh");
        assert!(visible[0].get("context_window").is_none());
        assert!(visible[0].get("auto_compact_token_limit").is_none());
        assert!(visible[0].get("effective_context_window_percent").is_none());
        assert_eq!(visible[0]["supports_reasoning_summaries"], json!(true));
        assert_eq!(
            visible[0]["supports_reasoning_summary_parameter"],
            json!(true)
        );
        assert_eq!(
            visible[0]["supported_reasoning_levels"]
                .as_array()
                .unwrap()
                .len(),
            6
        );
        // Pro has no "none" option
        assert_eq!(
            visible[2]["supported_reasoning_levels"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
        // Research has empty efforts and default none
        assert_eq!(visible[7]["default_reasoning_level"], "none");
        assert_eq!(visible[7]["supported_reasoning_levels"], json!([]));
        // Hidden entries preserve variants and exclude *-wm and reserved gates from picker
        assert!(models
            .iter()
            .filter(|m| m["slug"] == "gpt-6-sol-wm" || m["slug"] == "gpt-6-2-thinking")
            .all(|m| m["visibility"] == "hide"));

        // Picker-proven supported_efforts narrow Codex levels and clamp unsupported config default ("xhigh").
        let picker_catalog = crate::catalog::catalog_from_status(
            None,
            &json!({
                "state": "ok",
                "host_running": true,
                "models": [
                    {
                        "slug": "gpt-6-2",
                        "title": "GPT-6.2",
                        "supported_efforts": ["none", "medium", "high", "max"],
                        "default_effort": "high"
                    },
                    {
                        "slug": "gpt-6-2-thinking",
                        "title": "GPT-6.2",
                        "supported_efforts": ["none", "medium", "high", "max"],
                        "default_effort": "high"
                    },
                    {
                        "slug": "gpt-6-pro",
                        "title": "GPT-6 Pro",
                        "supported_efforts": ["none", "high", "max"],
                        "default_effort": "max"
                    }
                ]
            }),
            &config::ModelConfig {
                reasoning_effort: "xhigh".to_owned(),
                ..Default::default()
            },
            false,
        )
        .expect("picker catalog");
        let pmodels = picker_catalog["models"].as_array().unwrap();
        let g62 = pmodels.iter().find(|m| m["slug"] == "gpt-6-2").unwrap();
        let g62_effs: Vec<&str> = g62["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["effort"].as_str())
            .collect();
        assert_eq!(g62_effs, vec!["none", "medium", "high", "max"]);
        assert_eq!(g62["default_reasoning_level"], "high");
        let g62_thinking = pmodels
            .iter()
            .find(|m| m["slug"] == "gpt-6-2-thinking")
            .unwrap();
        let g62_thinking_effs: Vec<&str> = g62_thinking["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["effort"].as_str())
            .collect();
        assert_eq!(g62_thinking_effs, vec!["medium", "high", "max"]);
        let g6pro = pmodels.iter().find(|m| m["slug"] == "gpt-6-pro").unwrap();
        let g6pro_effs: Vec<&str> = g6pro["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["effort"].as_str())
            .collect();
        assert_eq!(g6pro_effs, vec!["high", "max"]);
        assert_eq!(g6pro["default_reasoning_level"], "max");

        // Second sync via /control/status leaves identical inode untouched (no rewrite).
        let ino1 = std::fs::metadata(&catalog_path).unwrap().ino();
        let st_res = oneshot(
            router,
            Request::builder()
                .method("GET")
                .uri("/control/status")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st_res.status(), StatusCode::OK);
        assert_eq!(std::fs::metadata(&catalog_path).unwrap().ino(), ino1);

        // host_running: false fallback status must never clobber the persisted live catalog.
        let before_raw = std::fs::read_to_string(&catalog_path).unwrap();
        crate::responses::sync_catalog_from_status(
            Some(&catalog_path),
            &json!({
                "state": "ok",
                "host_running": false,
                "auth_state": "host_stopped",
                "models": ["gpt-5-6"]
            }),
            &config::ModelConfig::default(),
            true,
        );
        assert_eq!(std::fs::metadata(&catalog_path).unwrap().ino(), ino1);
        assert_eq!(std::fs::read_to_string(&catalog_path).unwrap(), before_raw);

        for status in [
            json!({"state":"ok","auth_state":"authenticated","ui_state":"ready","backend_error":"backend_http_503: catalog unavailable","models":[{"slug":"must-not-replace"}]}),
            json!({"state":"ok","auth_state":"authenticated","ui_state":"ready","backend_error":"backend_http_429: rate limited","retry_after":"17","models":[]}),
            json!({"state":"ok","auth_state":"authenticated","ui_state":"ready","backend_error":"model_catalog_invalid","models":[]}),
        ] {
            let driver = Arc::new(ModelsMockDriver(status.clone()));
            let cfg = config::ModelConfig::default();
            let fallback = cfg.available.clone();
            let router = build_router_with_threads(
                driver,
                cfg,
                config::HistoryConfig::default(),
                config::McpConfig::default(),
                token.to_owned(),
                Arc::new(RwLock::new(None)),
                crate::responses::ResponseThreadMap::default(),
                Some(catalog_path.clone()),
                crate::stream::SSE_IDLE,
            );
            let reply = oneshot(
                router.clone(),
                Request::builder()
                    .uri("/control/status")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(reply.status(), StatusCode::OK);
            let actual: Value =
                serde_json::from_slice(&to_bytes(reply.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(actual, status);
            let reply = oneshot(
                router,
                Request::builder()
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            let actual: Value =
                serde_json::from_slice(&to_bytes(reply.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(
                actual["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["id"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                fallback
            );
            assert_eq!(std::fs::metadata(&catalog_path).unwrap().ino(), ino1);
            assert_eq!(std::fs::read_to_string(&catalog_path).unwrap(), before_raw);
        }

        // Compare exact serialized ABI and visible list through the real router
        // for persisted, stopped, pathless and write-failure display paths.
        let live = json!({"state":"ok","models":[
            {"slug":"gpt-6-2-thinking","description":"variant"},
            {"slug":"gpt-6-2","description":"bare description"},
            {"slug":"hidden-fixture","tags":["hidden"]}
        ]});
        let cfg = config::ModelConfig::default();
        let expected = crate::catalog::build_codex_model_catalog(
            &crate::catalog::catalog_models_from_status(&live),
            &cfg,
            false,
        );
        assert_eq!(expected["models"][0]["description"], "bare description");
        let mut expected_bytes = serde_json::to_vec_pretty(&expected).unwrap();
        expected_bytes.push(b'\n');
        let new_path = dir.join("w9-catalog.json");
        let bad_path = dir.join("not-a-directory");
        std::fs::write(&bad_path, b"unchanged").unwrap();
        for (state, path, expected_ids) in [
            (
                live.clone(),
                Some(new_path.clone()),
                vec!["gpt-6-2".to_owned()],
            ),
            (live.clone(), None, vec!["gpt-6-2".to_owned()]),
            (
                live.clone(),
                Some(bad_path.join("catalog.json")),
                vec!["gpt-6-2".to_owned()],
            ),
            (
                json!({"state":"ok","host_running":false,"models":["stopped-display"]}),
                Some(new_path.clone()),
                vec!["stopped-display".to_owned()],
            ),
            (
                json!({"state":"ok","models":[]}),
                Some(new_path.clone()),
                cfg.available.clone(),
            ),
            (
                json!({"state":"ok","models":[null,{}, {"slug":" "}]}),
                Some(new_path.clone()),
                cfg.available.clone(),
            ),
            (
                json!({"state":"error","models":["invalid-state"]}),
                Some(new_path.clone()),
                cfg.available.clone(),
            ),
            (
                live.clone(),
                Some(new_path.clone()),
                vec!["gpt-6-2".to_owned()],
            ),
        ] {
            let prior_inode = std::fs::metadata(&new_path).ok().map(|m| m.ino());
            let router = build_router_with_threads(
                Arc::new(ModelsMockDriver(state)),
                cfg.clone(),
                config::HistoryConfig::default(),
                config::McpConfig::default(),
                token.to_owned(),
                Arc::new(RwLock::new(None)),
                crate::responses::ResponseThreadMap::default(),
                path,
                crate::stream::SSE_IDLE,
            );
            let response = oneshot(
                router,
                Request::builder()
                    .uri("/v1/models")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(
                body["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["id"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                expected_ids
            );
            assert_eq!(std::fs::read(&new_path).unwrap(), expected_bytes);
            if let Some(ino) = prior_inode {
                assert_eq!(std::fs::metadata(&new_path).unwrap().ino(), ino);
            }
            assert_eq!(std::fs::read(&bad_path).unwrap(), b"unchanged");
        }

        let profile = format_codex_profile("127.0.0.1:4319", "gpt-6-2", &catalog_path);
        assert!(!profile.contains("[profiles.chatgpt]"));
        assert!(profile.contains("model_catalog_json = "));
        assert!(profile.contains("model-catalog.json"));
        assert!(profile.contains("model_reasoning_summary = \"auto\""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stage2_w9_driver_retry_after_survives_http_and_sse_projection() {
        let mut actual = Vec::new();
        for (code, status) in [
            ("insufficient_quota", StatusCode::SERVICE_UNAVAILABLE),
            ("invalid_prompt", StatusCode::BAD_REQUEST),
        ] {
            for header in [Some("17"), None] {
                for stream in [false, true] {
                    let mut reply = json!({"state":"rejected","executed":false,"error":code,"detail":"current backend failure"});
                    if let Some(header) = header {
                        reply["retry_after"] = json!(header);
                    }
                    let driver = MockDriver::new(reply);
                    let router = build_router(
                        driver.clone(),
                        config::ModelConfig::default(),
                        config::HistoryConfig::default(),
                        "tok-0123456789abcdef0123456789abcdef".to_owned(),
                        Arc::new(RwLock::new(None)),
                    );
                    let response = oneshot(router, Request::builder().method("POST").uri("/v1/responses")
                        .header("content-type", "application/json").header("thread-id", "w9-rejected")
                        .body(Body::from(json!({"model":"auto","stream":stream,"input":"ordinary first user turn"}).to_string())).unwrap()).await;
                    assert!(driver.last_send.lock().unwrap().is_some());
                    assert_eq!(
                        response.status(),
                        if stream { StatusCode::OK } else { status }
                    );
                    let http_header = response
                        .headers()
                        .get("retry-after")
                        .map(|v| v.to_str().unwrap().to_owned());
                    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
                    let error = if stream {
                        String::from_utf8(bytes.to_vec())
                            .unwrap()
                            .lines()
                            .filter_map(|line| line.strip_prefix("data: "))
                            .map(|raw| serde_json::from_str::<Value>(raw).unwrap())
                            .find(|ev| ev["type"] == "response.failed")
                            .unwrap()["response"]["error"]
                            .clone()
                    } else {
                        serde_json::from_slice::<Value>(&bytes).unwrap()
                    };
                    assert_eq!(
                        if stream {
                            &error["code"]
                        } else {
                            &error["error"]
                        },
                        code
                    );
                    let detail = if stream {
                        &error["message"]
                    } else {
                        &error["detail"]
                    };
                    assert_eq!(detail, &json!(format!("{code}: current backend failure")));
                    let projected = if stream {
                        error["headers"]["retry-after"].as_str().map(str::to_owned)
                    } else {
                        http_header
                    };
                    actual.push((code, stream, header.map(str::to_owned), projected));
                }
            }
        }
        eprintln!("actual HTTP/SSE header projections: {actual:?}");
        for (code, stream, expected, projected) in actual {
            assert_eq!(projected, expected, "{code}, stream={stream}");
        }
    }

    #[tokio::test]
    async fn responses_mutable_revisions_and_stream_nonstream_equivalence() {
        use axum::body::to_bytes;
        let settled_items = json!([
            {"id": "thought:m1:1", "kind": "reasoning_summary", "text": "Checking files"},
            {"id": "thought:m1:2", "kind": "reasoning_summary", "text": "Inspecting 한국어 🚀 diff"},
            {"id": "commentary:m2", "kind": "commentary", "text": "Looking at src/main.rs now."},
            {"id": "answer:m3", "kind": "answer", "text": "  Preserved spaces\n다음 줄 OK  "},
            {"id": "mcp:termux-shell-exec", "kind": "reasoning_summary", "text": "Running TermuxShell.exec"}
        ]);
        let reply = json!({
            "state": "settled",
            "chat_id": "conv-norm-1",
            "remote_head": "head-norm-1",
            "account_id": "acct-norm",
            "items": settled_items,
            "assistant_text": "  Preserved spaces\n다음 줄 OK  ",
            "reasoning_summary": "Checking files\n\nInspecting 한국어 🚀 diff",
            "test_delay_ms": 0,
            "test_snapshots": [
                {"item_id": "thought:m1:1", "order":"tail","kind": "reasoning_summary", "text": "Wrong draft heading", "committed": false},
                {"item_id": "thought:m1:1", "order":"tail","kind": "reasoning_summary", "text": "Checking files", "committed": true},
                {"item_id": "answer:m3", "order":"tail","kind": "answer", "text": "Initial draft that gets completely replaced", "committed": false},
                {"item_id": "thought:m1:2", "order":"tail","kind": "reasoning_summary", "text": "Inspecting 한국어 🚀 diff", "committed": true},
                {"item_id": "commentary:m2", "order":"tail","kind": "commentary", "text": "Looking at src/main.rs now.", "committed": true},
                {"event":{"kind":"item_remove","item_id":"answer:m3"}},
                {"item_id": "answer:m3", "order":"tail","kind": "answer", "text": "  Preserved spaces\n다음 줄 OK  ", "committed": true},
                {"item_id": "mcp:termux-shell-exec", "order":"tail","kind": "reasoning_summary", "text": "Running TermuxShell.exec", "committed": true, "streamable": false}
            ]
        });
        assert!(serde_json::from_str::<crate::cdp::StreamEvent>(
            r#"{"kind":"tool_call","call_id":"call_1","name":"exec_command","arguments":"{\"cmd\":\"pwd\"}"}"#
        )
        .is_err());
        let driver = MockDriver::new(reply);
        let sigs_input =
            json!([{"type": "function", "name": "exec_command", "parameters": {"type": "object"}}]);

        let stream_resp = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            Arc::new(Default::default()),
            None,
            json!({"model": "gpt-6-2", "input": "hello", "stream": true, "tools": sigs_input}),
        )
        .await
        .unwrap();
        let sse = String::from_utf8(
            to_bytes(stream_resp.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(!sse.contains("chatgpt_stream_revised"));
        assert!(!sse.contains("Wrong draft heading"));
        assert!(!sse.contains("Initial draft"));

        let events: Vec<Value> = sse
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|raw| serde_json::from_str::<Value>(raw).unwrap())
            .collect();
        for (i, ev) in events.iter().enumerate() {
            assert_eq!(ev["sequence_number"], i);
        }
        let completed = events
            .iter()
            .find(|ev| ev["type"] == "response.completed")
            .unwrap()["response"]
            .clone();

        // Check SSE delta concatenation includes normalized remote MCP progress.
        let rs_deltas: Vec<String> = events
            .iter()
            .filter(|ev| ev["type"] == "response.reasoning_summary_text.delta")
            .map(|ev| ev["delta"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            rs_deltas,
            vec![
                "Checking files".to_owned(),
                "Inspecting 한국어 🚀 diff".to_owned(),
                "Running TermuxShell.exec".to_owned()
            ]
        );
        let msg_deltas: Vec<String> = events
            .iter()
            .filter(|ev| ev["type"] == "response.output_text.delta")
            .map(|ev| ev["delta"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            msg_deltas,
            vec![
                "Looking at src/main.rs now.".to_owned(),
                "  Preserved spaces\n다음 줄 OK  ".to_owned()
            ]
        );
        let fc_count = events
            .iter()
            .filter(|ev| {
                ev["type"]
                    .as_str()
                    .is_some_and(|t| t.contains("function_call"))
                    || ev["item"]["type"] == "function_call"
            })
            .count();
        assert_eq!(
            fc_count, 0,
            "native Responses dispatch never emits client function_calls"
        );

        // Compare stream=true output vs stream=false output structurally (modulo unique item IDs).
        let json_resp = crate::responses::handle_responses(
            driver,
            &Default::default(),
            &Default::default(),
            Arc::new(Default::default()),
            None,
            json!({"model": "gpt-6-2", "input": "hello", "stream": false, "tools": sigs_input}),
        )
        .await
        .unwrap();
        let non_stream: Value =
            serde_json::from_slice(&to_bytes(json_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        let norm_output = |out: &Value| -> Vec<Value> {
            out.as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    let mut c = item.clone();
                    c.as_object_mut().unwrap().remove("id");
                    c
                })
                .collect()
        };
        assert_eq!(
            norm_output(&completed["output"]),
            norm_output(&non_stream["output"])
        );
        assert_eq!(completed["usage"], non_stream["usage"]);
    }

    #[tokio::test]
    async fn responses_blocks_string_replay_and_never_stops_after_settlement() {
        use axum::body::to_bytes;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct SettledDriver {
            stopped: Arc<AtomicBool>,
        }
        impl DriverBackend for SettledDriver {
            fn host_running(&self) -> BoxFuture<'_, bool> {
                Box::pin(async { true })
            }
            fn status(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn read_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn rename_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_projects(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(json!({"state":"ok","account_id":"acct-1","projects":[],"next_cursor":null}))
                })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(json!({"state":"ok","account_id":"acct-1","project_id":"p-slow"}))
                })
            }
            fn send_message<'a>(
                &'a self,
                p: Value,
                _events: Option<crate::cdp::LaneSender>,
                _binding: Option<&'a crate::session::ThreadLease>,
                _stop: Option<tokio::sync::watch::Receiver<bool>>,
            ) -> BoxFuture<'a, Result<Value>> {
                Box::pin(async move {
                    fixture_dispatch(
                        &p,
                        _binding,
                        json!({
                            "state": "settled",
                            "chat_id": "conv-settled-1",
                            "account_id": "acct-1",
                            "remote_head": "head-settled-1",
                            "assistant_text": "Done",
                            "tool_calls": []
                        }),
                    )
                })
            }
            fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"settled"})) })
            }
            fn stop_generation(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                self.stopped.store(true, Ordering::Release);
                Box::pin(async { Ok(json!({"state":"stopped","stopped":true})) })
            }
            fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","available":false})) })
            }
            fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_connectors(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","tunnels":[],"connectors":[]})) })
            }
            fn register_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn refresh_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
        }

        let stopped = Arc::new(AtomicBool::new(false));
        let driver: Arc<dyn DriverBackend> = Arc::new(SettledDriver {
            stopped: Arc::clone(&stopped),
        });
        let map = Arc::new(crate::responses::ResponseThreadMap::default());
        let resp = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            Arc::clone(&map),
            Some("str-sess".to_owned()),
            json!({"input": "Same string prompt", "stream": true}),
        )
        .await
        .unwrap();
        let _ = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !stopped.load(Ordering::Acquire),
            "settled response must not send a stop"
        );
        let replay_err = crate::responses::handle_responses(
            driver,
            &Default::default(),
            &Default::default(),
            map,
            Some("str-sess".to_owned()),
            json!({"input": "Same string prompt", "stream": true}),
        )
        .await
        .unwrap_err();
        assert_eq!(replay_err.code, "response_input_already_sent");
    }

    #[tokio::test]
    async fn memory_utility_call_bypasses_session_lease_project_and_unknown_slug() {
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-mem-1",
            "account_id": "acct-1",
            "assistant_text": "Memory saved"
        }));
        let router = build_router(
            driver.clone(),
            config::ModelConfig {
                compaction: None,
                default: "gpt-6-2".to_owned(),
                available: vec![
                    "gpt-6-2".to_owned(),
                    "gpt-6-2-instant".to_owned(),
                    "gpt-6-2-thinking".to_owned(),
                ],
                ..config::ModelConfig::default()
            },
            config::HistoryConfig {
                project_id: Some("g-p-user-proj".to_owned()),
                ..config::HistoryConfig::default()
            },
            "tok-0123456789abcdef0123456789abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );

        let mem_body = json!({
            "model": "gpt-6-luna",
            "stream": true,
            "prompt_cache_key": "sess-shared-1",
            "input": [
                {"role": "developer", "content": [{"type": "input_text", "text": "## Memory Writing Agent: Phase 1"}]},
                {"role": "user", "content": [{"type": "input_text", "text": "Memory extraction fixture"}]}
            ]
        });
        for metadata in [
            r#"{"request_kind":"memory","thread_source":"memory_consolidation","turn_trigger":"memory_consolidation"}"#,
            r#"{"request_kind":"memories","thread_source":"memories"}"#,
            r#"{"request_kind":"title_gen","thread_source":"title_gen"}"#,
        ] {
            let resp_mem = oneshot(
                router.clone(),
                Request::builder()
                    .method("POST")
                    .uri("/v1/responses")
                    .header("content-type", "application/json")
                    .header("x-codex-turn-metadata", metadata)
                    .body(Body::from(mem_body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(resp_mem.status(), StatusCode::OK);
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert!(sent["project_id"].is_null());
            assert!(sent["chat_id"].is_null());
            assert_eq!(sent["temporary"], true);
            assert_eq!(sent["model"], "gpt-6-luna");
            assert_eq!(sent["utility"], true);
            assert!(sent["reasoning_effort"].is_null());
            assert!(sent.get("local_function_signatures").is_none());
            let _ = to_bytes(resp_mem.into_body(), 65536).await.unwrap();
        }

        // Real user turn with the exact same prompt_cache_key must NOT see any stale thread
        // entry from the utility memory call and must still pin the configured project.
        let user_body = json!({
            "model": "gpt-6-2",
            "stream": false,
            "prompt_cache_key": "sess-shared-1",
            "reasoning": {"effort": "high"},
            "tools": [{"type": "function", "name": "exec_command", "parameters": {"type": "object"}}],
            "input": [{"role": "user", "content": [{"type": "input_text", "text": "Hello"}]}]
        });
        let resp_user = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header(
                    "x-codex-turn-metadata",
                    r#"{"request_kind":"turn","thread_source":"user","turn_trigger":"exec"}"#,
                )
                .body(Body::from(user_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(resp_user.status(), StatusCode::OK);
        let sent_user = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent_user["project_id"], "g-p-user-proj");
        assert!(sent_user["chat_id"].is_null());
        assert_eq!(sent_user["model"], "gpt-6-2");
        assert_eq!(sent_user["reasoning_effort"], "high");
    }

    #[tokio::test]
    async fn b3_utility_project_name_uses_one_pinned_lookup_and_one_verified_create() {
        let driver = MockDriver::new(json!({
            "state":"settled",
            "chat_id":"utility-name-chat",
            "account_id":"acct-1",
            "assistant_text":"Utility complete"
        }));
        let router = build_router(
            driver.clone(),
            config::ModelConfig::default(),
            config::HistoryConfig {
                utility_project_name: Some("Requested".to_owned()),
                ..config::HistoryConfig::default()
            },
            "tok-b3-utility-1234567890abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let response = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("x-codex-turn-metadata", r#"{"request_kind":"guardian"}"#)
                .body(Body::from(
                    json!({"model":"utility","stream":false,"input":"fixture"}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = to_bytes(response.into_body(), 65536).await.unwrap();
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(
            driver
                .project_list_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            driver
                .project_create_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(sent["project_id"], "p2");
        assert_eq!(sent["expected_account_id"], "acct-1");
        assert_eq!(sent["utility"], true);
        assert_eq!(sent["temporary"], false);
        assert!(sent["chat_id"].is_null());
        assert!(sent["reasoning_effort"].is_null());
    }

    #[tokio::test]
    async fn utility_projection_bypass_is_exact_for_title_memory_guardian() {
        let raw = "  <badge color=\"success\">literal</badge> {metric.value}\n끝 ✅  ";
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-utility",
            "items": [{"id": "a", "kind": "answer", "text": raw}],
            "test_delay_ms": 0,
            "test_snapshots": [
                {"item_id":"a","order":"tail","kind":"answer","text":"  <badge", "committed":false,"streamable":true},
                {"item_id":"a","order":"tail","kind":"answer","text":raw,"committed":true}
            ]
        }));
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        for metadata in [
            json!({"request_kind":"title_gen"}),
            json!({"request_kind":"turn", "thread_source":"thread_title"}),
            json!({"request_kind":"memory"}),
            json!({"request_kind":"guardian"}),
        ] {
            for stream in [true, false] {
                let response = crate::responses::handle_responses_with_metadata(
                    driver.clone(),
                    &Default::default(),
                    &Default::default(),
                    &Default::default(),
                    threads.clone(),
                    Some("utility-fixture".into()),
                    Some(metadata.clone()),
                    std::time::Duration::from_secs(30),
                    json!({"input":"Utility fixture", "stream":stream}),
                )
                .await
                .unwrap();
                let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
                let output: Value = if stream {
                    let sse = std::str::from_utf8(&bytes).unwrap();
                    let events: Vec<Value> = sse
                        .lines()
                        .filter_map(|line| line.strip_prefix("data: "))
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect();
                    let delta: String = events
                        .iter()
                        .filter(|ev| ev["type"] == "response.output_text.delta")
                        .map(|ev| ev["delta"].as_str().unwrap())
                        .collect();
                    assert_eq!(delta, raw, "{metadata}");
                    events
                        .iter()
                        .find(|ev| ev["type"] == "response.completed")
                        .unwrap()["response"]
                        .clone()
                } else {
                    serde_json::from_slice(&bytes).unwrap()
                };
                assert_eq!(output["output"][0]["content"][0]["text"], raw, "{metadata}");
                let sent = driver.last_send.lock().unwrap().clone().unwrap();
                assert!(sent["chat_id"].is_null());
                assert_eq!(sent["temporary"], true);
            }
        }
        assert!(threads.get("session:utility-fixture").is_none());
    }

    #[tokio::test]
    async fn upstream_body_metadata_protects_structured_title() {
        let raw = r#"{"title":"<badge>literal</badge>"}"#;
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"conv-title", "assistant_text":raw,
        }));
        let router = build_router(
            driver.clone(),
            Default::default(),
            Default::default(),
            "fixture-control-token".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let body = json!({
            "stream":false,
            "input":[{"role":"user","content":"Structured title fixture"}],
            "client_metadata":{
                "x-codex-turn-metadata":json!({"request_kind":"turn","thread_source":"thread_title"}).to_string()
            }
        });
        let response = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("x-codex-turn-metadata", r#"{"request_kind":"turn"}"#)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let output: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(output["output"][0]["content"][0]["text"], raw);
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["temporary"], true);
        assert!(sent["chat_id"].is_null());
    }

    #[tokio::test]
    async fn failed_projection_persists_remote_settlement_and_rejects_replay() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("cgp-projection-{}", config::random_hex(6).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"conv-revised", "account_id":"acct-revised",
            "remote_head":"head-revised",
            "output_unavailable":true,
            "items":[{"id":"c1","kind":"commentary","text":"Progress only"}],
            "test_delay_ms":5,
            "test_snapshots":[
                {"item_id":"a","order":"tail","kind":"answer","text":"Original","committed":false,"streamable":true}
            ]
        }));
        let history = config::HistoryConfig {
            project_id: Some("g-p-revised".into()),
            ..Default::default()
        };
        let body = json!({"stream":true,"text":{"format":{"type":"json_object"}},"input":[{"role":"user","content":"Submit once"}]});
        let response = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("projection-fixture".into()),
            body.clone(),
        )
        .await
        .unwrap();
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        let events: Vec<Value> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(!events.iter().any(|e| e["delta"] == "Original"));
        assert!(!events.iter().any(|e| e["type"] == "response.completed"));
        let failed: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "response.failed")
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(
            failed[0]["response"]["error"]["code"],
            "chatgpt_output_unavailable"
        );
        let failed_id = failed[0]["response"]["id"].as_str().unwrap();
        let entry = threads.get("session:projection-fixture").unwrap();
        assert_eq!(entry.chat_id, "conv-revised");
        assert_eq!(entry.account_id.as_deref(), Some("acct-revised"));
        assert_eq!(entry.project_id.as_deref(), Some("g-p-revised"));
        let binding = entry.native.unwrap();
        assert_eq!(binding.response_id, failed_id);
        assert_eq!(binding.remote_head.as_deref(), Some("head-revised"));
        assert!(binding.output_unavailable);
        assert_eq!(entry.input_len, binding.request_input_len);
        assert_eq!(entry.prefix_sha256, binding.request_input_sha256);
        drop(threads);
        let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
        assert!(
            threads
                .get("session:projection-fixture")
                .unwrap()
                .native
                .unwrap()
                .output_unavailable
        );
        for (request, code) in [
            (body.clone(), "response_input_already_sent"),
            (
                json!({"stream":false,"input":"Changed context"}),
                "native_reconciliation_required",
            ),
            (
                json!({"stream":false,"previous_response_id":failed_id,"input":"Retry by failed ID"}),
                "native_reconciliation_required",
            ),
        ] {
            *driver.last_send.lock().unwrap() = None;
            let err = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("projection-fixture".into()),
                request,
            )
            .await
            .expect_err("must reject before dispatch");
            assert_eq!(err.code, code);
            assert!(driver.last_send.lock().unwrap().is_none());
        }
        let driver = MockDriver::new(json!({
            "state":"settled",
            "chat_id":"conv-revised",
            "account_id":"acct-revised",
            "remote_head":"head-next",
            "items":[{"id":"a2","kind":"answer","text":"Recovered answer"}]
        }));
        let mut next = body;
        next["stream"] = json!(false);
        next["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"Continue after inspecting remote turn"}));
        let response = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("projection-fixture".into()),
            next,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["chat_id"], "conv-revised");
        assert_eq!(sent["expected_account_id"], "acct-revised");
        assert_eq!(sent["project_id"], "g-p-revised");
        assert_eq!(
            sent["native_candidate"]["parent_message_id"],
            "head-revised"
        );
        assert_eq!(
            sent["native_candidate"]["messages"][0]["parts"][0],
            "Continue after inspecting remote turn"
        );
        assert!(
            !threads
                .get("session:projection-fixture")
                .unwrap()
                .native
                .unwrap()
                .output_unavailable
        );
        drop(threads);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn machine_output_preserves_bytes_without_diverting_session() {
        let raw = "{\n\"summary\":\"<badge>literal</badge> {item.value}\", \"next_action\":null}";
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"conv-machine", "account_id":"acct-machine",
            "remote_head":"head-machine", "items":[
                {"id":"c","kind":"commentary","text":"{"},
                {"id":"a","kind":"answer","text":raw}
            ],
            "test_delay_ms":0,
            "test_snapshots":[
                {"item_id":"c","order":"tail","kind":"commentary","text":"{","committed":true},
                {"item_id":"a","order":"tail","kind":"answer","text":"{\n\"summary\":\"<badge","committed":false,"streamable":true},
                {"item_id":"a","order":"tail","kind":"answer","text":raw,"committed":true}
            ]
        }));
        let history = config::HistoryConfig {
            project_id: Some("g-p-machine".into()),
            ..Default::default()
        };
        for (metadata, format) in [
            (
                json!({"request_kind":"turn"}),
                json!({"type":"json_schema","name":"fixture","schema":{"type":"object"}}),
            ),
            (
                json!({"request_kind":"turn"}),
                json!({"type":"json_object"}),
            ),
        ] {
            for stream in [true, false] {
                let threads = Arc::new(crate::responses::ResponseThreadMap::default());
                let mut body = json!({"input":[{"role":"user","content":"Summarize the supplied context"}], "stream":stream});
                if !format.is_null() {
                    body["text"] = json!({"format":format});
                }
                let resp = crate::responses::handle_responses_with_metadata(
                    driver.clone(),
                    &Default::default(),
                    &history,
                    &Default::default(),
                    threads.clone(),
                    Some("machine-fixture".into()),
                    Some(metadata.clone()),
                    Duration::from_secs(30),
                    body,
                )
                .await
                .unwrap();
                let bytes = to_bytes(resp.into_body(), 65536).await.unwrap();
                let response: Value = if stream {
                    let events: Vec<Value> = std::str::from_utf8(&bytes)
                        .unwrap()
                        .lines()
                        .filter_map(|line| line.strip_prefix("data: "))
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect();
                    let joined: String = events
                        .iter()
                        .filter(|ev| {
                            ev["type"] == "response.output_text.delta" && ev["output_index"] == 1
                        })
                        .map(|ev| ev["delta"].as_str().unwrap())
                        .collect();
                    assert_eq!(joined, raw);
                    events
                        .iter()
                        .find(|ev| ev["type"] == "response.completed")
                        .unwrap()["response"]
                        .clone()
                } else {
                    serde_json::from_slice(&bytes).unwrap()
                };
                assert_eq!(response["output"][0]["content"][0]["text"], "{");
                assert_eq!(response["output"][1]["content"][0]["text"], raw);
                let entry = threads
                    .get("session:machine-fixture")
                    .expect("normal session remains committed");
                assert_eq!(entry.chat_id, "conv-machine");
                assert_eq!(entry.project_id.as_deref(), Some("g-p-machine"));
                assert_eq!(entry.account_id.as_deref(), Some("acct-machine"));
                let sent = driver.last_send.lock().unwrap().clone().unwrap();
                assert_eq!(sent["project_id"], "g-p-machine");
                assert_ne!(sent["temporary"], true);
            }
        }
    }

    #[tokio::test]
    async fn presentation_resume_accepts_exact_emitted_prefix() {
        let raw = "Result: <badge color=\"success\">Ready</badge>";
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"conv-projected", "account_id":"acct-projected",
            "remote_head":"head-projected", "assistant_text":raw, "test_delay_ms":5,
            "test_snapshots":[{"item_id":"answer:live","order":"tail","kind":"answer","text":"Provisional result","committed":false,"streamable":true}]
        }));
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        let history = config::HistoryConfig {
            project_id: Some("g-p-projected".into()),
            ..Default::default()
        };
        let user = json!({"type":"message","role":"user","content":[{"type":"input_text","text":"Check"}]});
        let first = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            None,
            json!({"input":[user.clone()],"stream":true}),
        )
        .await
        .unwrap();
        let bytes = to_bytes(first.into_body(), 65536).await.unwrap();
        let response = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|ev| ev["type"] == "response.completed")
            .unwrap()["response"]
            .clone();
        let output = response["output"].as_array().unwrap();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0]["phase"], "partial_answer");
        assert_eq!(output[0]["content"][0]["text"], "Provisional result");
        assert_eq!(output[1]["phase"], "final_answer");
        let projected = output[1]["content"][0]["text"].as_str().unwrap();
        assert_eq!(projected, crate::presentation::render_for_codex_tui(raw));
        assert!(projected.contains("Ready") && !projected.contains("<badge"));
        assert_ne!(projected, raw);
        let mut input = vec![user];
        input.extend(response["output"].as_array().unwrap().iter().cloned());
        input.push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":"Continue"}]}));
        let _ = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &history,
            threads,
            None,
            json!({"previous_response_id":response["id"], "input":input,"stream":false}),
        )
        .await
        .unwrap();
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["chat_id"], "conv-projected");
        assert_eq!(sent["expected_account_id"], "acct-projected");
        assert_eq!(sent["project_id"], "g-p-projected");
        assert_eq!(
            sent["native_candidate"]["parent_message_id"],
            "head-projected"
        );
        let messages = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(messages.iter().filter(|m| m["role"] == "user").count(), 1);
        assert_eq!(messages[0]["parts"][0], "Continue");
    }

    #[tokio::test]
    async fn projection_fallback_and_omission_commit_the_delivered_core_prefix() {
        for (raw, snapshot, partial, final_text, stream) in [
            (
                "<MemoryCite id='private'/>",
                "Original",
                "Original",
                "",
                true,
            ),
            ("<MemoryCite id='private'/>", "", "", "", false),
            ("<MemoryCite id='private'/>", "", "", "", true),
            ("Draft continues", "Draft", "", "Draft continues", true),
            (
                "Stable <box audit-panic><text>한국어 {user.secret}</text></box><MemoryCite>private citation</MemoryCite><FileCite>private file</FileCite><Cite>private source</Cite><FollowUp>private followup</FollowUp> after",
                "Stable ",
                "",
                "Stable 한국어  after",
                true,
            ),
            (
                "Stable <box audit-panic><b\0adge>OK</badge> <Chart content={{\n\nFollowing prose.",
                "Stable ",
                "",
                "Stable OK \n\nFollowing prose.",
                true,
            ),
        ] {
            let mut snapshots = vec![json!({"item_id":"draft","order":"tail","kind":"answer","text":snapshot,
                "committed":false,"streamable":true})];
            if snapshot == "Draft" {
                snapshots.push(json!({"item_id":"citation","order":"tail","kind":"commentary","text":"<MemoryCite id='private'/>"}));
                snapshots.push(json!({"item_id":"draft","order":"tail","kind":"answer","text":raw,"committed":false,"streamable":true}));
            }
            let driver = MockDriver::new(json!({
                "state":"settled", "chat_id":"conv-projected", "account_id":"acct-projected",
                "remote_head":"head-projected", "assistant_text":raw, "test_delay_ms":5,
                "test_snapshots":snapshots,
                "items":[{"id":"draft","kind":"answer","text":raw}]
            }));
            let threads = Arc::new(crate::responses::ResponseThreadMap::default());
            let response = crate::responses::handle_responses_with_metadata(
                driver,
                &Default::default(),
                &config::HistoryConfig {
                    auto_project: false,
                    ..Default::default()
                },
                &Default::default(),
                threads.clone(),
                Some("empty-projection".into()),
                None,
                Duration::from_secs(30),
                json!({"input":"Check","stream":stream}),
            )
            .await
            .unwrap();
            let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
            let body = std::str::from_utf8(&bytes).unwrap();
            assert!(
                !body.contains("private")
                    && !body.contains("MemoryCite")
                    && !body.contains("user.secret")
                    && !body.contains("audit-panic")
                    && !body.contains("<badge")
                    && !body.contains("<Chart")
            );
            let completed: Value = if stream {
                assert!(!body.contains("response.failed"));
                let events: Vec<Value> = body
                    .lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .map(|event| serde_json::from_str(event).unwrap())
                    .collect();
                let completed = events
                    .iter()
                    .find(|event| event["type"] == "response.completed")
                    .unwrap();
                let done: Vec<_> = events
                    .iter()
                    .filter(|event| event["type"] == "response.output_item.done")
                    .map(|event| event["item"].clone())
                    .collect();
                assert_eq!(completed["response"]["output"], json!(done));
                if snapshot == "Draft" {
                    let added: Vec<_> = events.iter().filter(|event| event["type"] == "response.output_item.added").collect();
                    assert_eq!(added.len(), 1);
                    assert!(added[0]["item"].get("phase").is_none());
                    assert_eq!(done[0]["phase"], "final_answer");
                    let deltas: Vec<_> = events.iter().filter(|event| event["type"] == "response.output_text.delta").map(|event| event["delta"].as_str().unwrap()).collect();
                    assert_eq!(deltas, ["Draft", " continues"]);
                }
                completed["response"].clone()
            } else {
                serde_json::from_str(body).unwrap()
            };
            let delivered = completed["output"].as_array().unwrap();
            let expected: Vec<_> = [("partial_answer",partial),("final_answer",final_text)]
                .into_iter().filter(|(_,text)| !text.is_empty())
                .map(|(phase,text)| json!({"type":"message","role":"assistant","phase":phase,"parts":[text]})).collect();
            assert_eq!(delivered.len(), expected.len(), "{body}");
            for (item,want) in delivered.iter().zip(&expected) {
                assert_eq!(item["phase"],want["phase"],"{body}");
                assert_eq!(item["content"][0]["text"],want["parts"][0],"{body}");
            }
            let entry = threads.get("session:empty-projection").unwrap();
            assert!(entry.sending.is_none());
            assert_eq!(entry.chat_id, "conv-projected");
            let binding = entry.native.unwrap();
            assert_eq!(binding.remote_head.as_deref(), Some("head-projected"));
            assert!(!binding.output_unavailable);
            assert_eq!(entry.input_len, binding.request_input_len + expected.len());
            assert_eq!(
                entry.prefix_sha256,
                crate::session::prefix_extend(binding.request_input_sha256, &expected)
            );
        }
    }

    #[tokio::test]
    async fn responses_preserve_equal_text_source_items_across_stream_and_json() {
        let dil_commentary = "## 저장소 상태\n\n<row align=\"center\" gap={2}>\n  <badge color=\"success\">정상</badge>\n  <text color=\"secondary\" size=\"sm\">실제 조회 기준</text>\n</row>";
        let answer = format!(
            "{dil_commentary}\n\nGitHub: <Link url=\"https://github.com/humtr/codex\" title=\"humtr/codex\"/>"
        );
        let reply = json!({
            "state": "settled",
            "chat_id": "conv-dil-1",
            "account_id": "acct-1",
            "test_delay_ms": 0,
            "items": [
                {"id": "commentary:m1", "kind": "commentary", "text": dil_commentary},
                {"id": "commentary:m2", "kind": "commentary", "text": dil_commentary},
                {"id": "answer:m3", "kind": "answer", "text": answer}
            ],
            "test_snapshots": [
                {"item_id": "commentary:m1", "order":"tail","kind": "commentary", "text": dil_commentary, "committed": true},
                {"item_id": "commentary:m2", "order":"tail","kind": "commentary", "text": dil_commentary, "committed": true},
                {"item_id": "answer:m3", "order":"tail","kind": "answer", "text": answer, "committed": true}
            ]
        });
        let driver = MockDriver::new(reply);
        let stream_resp = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            Arc::new(Default::default()),
            None,
            json!({"input": "Check", "stream": true}),
        )
        .await
        .unwrap();
        let sse = String::from_utf8(
            to_bytes(stream_resp.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        let completed_data = sse
            .split("\n\n")
            .find_map(|block| {
                let mut ev = "";
                let mut data = "";
                for line in block.lines() {
                    if let Some(v) = line.strip_prefix("event: ") {
                        ev = v;
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data = v;
                    }
                }
                (ev == "response.completed").then(|| serde_json::from_str::<Value>(data).unwrap())
            })
            .expect("completed event");

        let json_resp = crate::responses::handle_responses(
            driver,
            &Default::default(),
            &Default::default(),
            Arc::new(Default::default()),
            None,
            json!({"input": "Check", "stream": false}),
        )
        .await
        .unwrap();
        let json_val: Value =
            serde_json::from_slice(&to_bytes(json_resp.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();

        let stream_out = completed_data["response"]["output"].as_array().unwrap();
        let json_out = json_val["output"].as_array().unwrap();
        assert_eq!(stream_out.len(), 3);
        assert_eq!(json_out.len(), 3);
        assert_eq!(stream_out[0]["phase"], "commentary");
        assert_eq!(stream_out[1]["phase"], "commentary");
        assert_eq!(stream_out[2]["phase"], "final_answer");
        let c_text = stream_out[0]["content"][0]["text"].as_str().unwrap();
        let a_text = stream_out[2]["content"][0]["text"].as_str().unwrap();
        assert!(c_text.contains("**✓ 정상** · *실제 조회 기준*"));
        assert!(!c_text.contains("<row"));
        assert_eq!(stream_out[1]["content"][0]["text"], c_text);
        assert!(a_text.starts_with(c_text));
        assert!(a_text.ends_with("GitHub: [humtr/codex](https://github.com/humtr/codex)"));
        for (sse, json) in stream_out.iter().zip(json_out) {
            assert_eq!(sse["content"], json["content"]);
            assert_eq!(sse["phase"], json["phase"]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn delivery_deadline_preserves_cdp_identity_for_recovery_after_timeout() {
        let root = std::env::temp_dir().join(format!(
            "deadline-identity-{}",
            config::random_hex(8).unwrap()
        ));
        config::ensure_private_dir(&root).unwrap();
        let threads = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        let driver = MockDriver::new(json!({"test_deadline_identity":true}));
        let response = crate::responses::handle_responses_with_metadata(
            driver,
            &Default::default(),
            &config::HistoryConfig {
                auto_project: false,
                ..Default::default()
            },
            &Default::default(),
            threads.clone(),
            Some("deadline-cdp".into()),
            None,
            crate::stream::SSE_LIMIT + Duration::from_secs(1),
            json!({"input":"synthetic identity test","stream":true}),
        )
        .await
        .unwrap();
        let received = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        assert!(std::str::from_utf8(&received)
            .unwrap()
            .contains("chatgpt_stream_limit"));
        let key = "session:deadline-cdp";
        tokio::time::timeout(Duration::from_secs(35), async {
            while threads.lease(key).is_err() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
        .await
        .unwrap();
        drop(threads);
        let reopened = crate::session::ResponseThreadMap::open(&root).unwrap();
        let pending = reopened.get(key).unwrap().sending.unwrap();
        assert!(pending.admitted);
        assert_eq!(pending.parent.as_deref(), Some("actual-parent"));
        assert_eq!(pending.chat_id.as_deref(), Some("exact-deadline-chat"));
        let origin = json!({
            "lane_id":pending.lane_id, "chat_id":"exact-deadline-chat", "account_id":"fixture-account",
            "project_id":null, "user_message_id":pending.user_message_id, "parent_message_id":"actual-parent",
            "fresh_chat":true
        });
        let mut proof = origin.clone();
        proof["state"] = json!("settled");
        proof["remote_head"] = json!("recovered-head");
        proof["assistant_text"] = json!("original result");
        let driver = MockDriver::new(json!({"test_observation":proof}));
        let reopened = Arc::new(reopened);
        let replay = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            reopened.clone(),
            Some("deadline-cdp".into()),
            json!({"input":"synthetic identity test","stream":false}),
        )
        .await
        .unwrap_err();
        assert_eq!(replay.code, "response_input_already_sent");
        assert_eq!(driver.last_observe.lock().unwrap().as_ref(), Some(&origin));
        assert!(driver.last_send.lock().unwrap().is_none());
        drop(reopened);
        let reopened = crate::session::ResponseThreadMap::open(&root).unwrap();
        let row = reopened.get(key).unwrap();
        assert!(row.sending.is_none());
        let binding = row.native.unwrap();
        assert_eq!(binding.response_id, pending.lane_id);
        assert_eq!(binding.remote_head.as_deref(), Some("recovered-head"));
        assert!(binding.output_unavailable);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn delivery_deadlines_detach_without_stopping_lane() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct HangingDriver {
            stopped: Arc<AtomicBool>,
            completion_after: Duration,
        }
        impl DriverBackend for HangingDriver {
            fn host_running(&self) -> BoxFuture<'_, bool> {
                Box::pin(async { true })
            }
            fn status(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","chats":[]})) })
            }
            fn read_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","messages":[]})) })
            }
            fn rename_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_projects(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(
                        json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":null}),
                    )
                })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(json!({"state":"ok","account_id":"fixture-account","project_id":"p-slow"}))
                })
            }
            fn send_message<'a>(
                &'a self,
                p: Value,
                _events: Option<crate::cdp::LaneSender>,
                binding: Option<&'a crate::session::ThreadLease>,
                _stop: Option<tokio::sync::watch::Receiver<bool>>,
            ) -> BoxFuture<'a, Result<Value>> {
                Box::pin(async move {
                    tokio::time::sleep(self.completion_after).await;
                    fixture_dispatch(
                        &p,
                        binding,
                        json!({"state":"settled",
                        "chat_id":"idle-chat","assistant_text":"LATE",
                        "remote_head":"fixture-head"}),
                    )
                })
            }
            fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"settled"})) })
            }
            fn stop_generation(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                self.stopped.store(true, Ordering::Release);
                Box::pin(async { Ok(json!({"state":"stopped","stopped":true})) })
            }
            fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","available":false})) })
            }
            fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_connectors(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","tunnels":[],"connectors":[]})) })
            }
            fn register_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn refresh_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
        }

        let stopped = Arc::new(AtomicBool::new(false));
        for (deadline, idle, code) in [
            (
                Duration::from_millis(80),
                Duration::from_millis(80),
                "chatgpt_stream_idle",
            ),
            (
                Duration::from_secs(25),
                Duration::from_secs(25),
                "chatgpt_stream_idle",
            ),
            (
                crate::stream::SSE_LIMIT,
                crate::stream::SSE_LIMIT + Duration::from_secs(1),
                "chatgpt_stream_limit",
            ),
        ] {
            let driver: Arc<dyn DriverBackend> = Arc::new(HangingDriver {
                stopped: Arc::clone(&stopped),
                completion_after: deadline + Duration::from_millis(100),
            });
            let threads = Arc::new(crate::session::ResponseThreadMap::default());
            let resp = crate::responses::handle_responses_with_metadata(
                driver,
                &Default::default(),
                &Default::default(),
                &Default::default(),
                threads.clone(),
                Some("idle-fixture".to_owned()),
                None,
                idle,
                json!({"input": "Wait forever", "stream": true}),
            )
            .await
            .unwrap();
            let raw = String::from_utf8(
                to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap();
            assert!(raw.contains("response.failed"), "got: {raw}");
            assert!(raw.contains(code), "got: {raw}");
            if deadline == Duration::from_secs(25) {
                let frames: Vec<Value> = raw
                    .lines()
                    .filter_map(|line| line.strip_prefix("data: "))
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert_eq!(frames.len(), 5);
                for (index, frame) in frames.iter().enumerate() {
                    assert_eq!(frame["sequence_number"], index);
                    assert_eq!(frame["response"]["id"], frames[0]["response"]["id"]);
                    assert_eq!(frame["response"]["output"], json!([]));
                    assert_eq!(
                        frame["type"],
                        match index {
                            0 => "response.created",
                            4 => "response.failed",
                            _ => "response.in_progress",
                        }
                    );
                }
            }
            assert!(threads
                .get("session:idle-fixture")
                .unwrap()
                .sending
                .is_some());
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let row = threads.get("session:idle-fixture").unwrap();
                    if row.sending.is_none() {
                        assert_eq!(row.chat_id, "idle-chat");
                        assert!(row.native.unwrap().output_unavailable);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(
                !stopped.load(Ordering::Acquire),
                "delivery deadline must not cancel stalled upstream lane"
            );
        }
    }

    #[tokio::test]
    async fn pending_send_blocks_duplicate_dispatch_and_pre_dispatch_error_clears_marker() {
        use crate::session::sha256_hex;
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "cgp-phase3-{}",
            crate::config::random_hex(6).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        // Corrupt row for session A does not break healthy session B.
        let bindings = dir.join("bindings");
        std::fs::create_dir_all(&bindings).unwrap();
        std::fs::set_permissions(&bindings, std::fs::Permissions::from_mode(0o700)).unwrap();
        let corrupt = bindings.join(format!("{}.json", sha256_hex(b"session:sess-corrupt")));
        std::fs::write(&corrupt, b"{broken").unwrap();
        std::fs::set_permissions(&corrupt, std::fs::Permissions::from_mode(0o600)).unwrap();

        let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
        assert_eq!(threads.corrupt_row_count(), 1);

        // Session A fails closed before any send.
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "chat-ok",
            "account_id": "acct-1",
            "message_id": "m-1",
            "assistant_text": "hello"
        }));
        let err = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            Arc::clone(&threads),
            Some("sess-corrupt".into()),
            json!({"input": "hi", "stream": false}),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, "response_thread_corrupt");
        assert!(driver.last_send.lock().unwrap().is_none());

        // Session B succeeds normally alongside corrupt session A.
        let ok = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            Arc::clone(&threads),
            Some("sess-healthy".into()),
            json!({"input": "hi", "stream": false}),
        )
        .await
        .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert!(driver.last_send.lock().unwrap().take().is_some());

        // Proven pre-dispatch error (`executed: false`) clears pending marker so a retry works.
        let pre_err_driver = MockDriver::new(json!({
            "state": "rejected",
            "executed": false,
            "error": "local_rate_limit",
            "detail": "cooldown"
        }));
        let _ = crate::responses::handle_responses(
            pre_err_driver,
            &Default::default(),
            &Default::default(),
            Arc::clone(&threads),
            Some("sess-preerr".into()),
            json!({"input": "try", "stream": false}),
        )
        .await
        .unwrap_err();
        assert!(threads.get("session:sess-preerr").is_none());

        // Uncertain error (without `executed: false`) preserves pending marker and blocks replay.
        let uncertain_driver = MockDriver::new(json!({
            "state": "unknown",
            "remote_settled": true,
            "assistant_text": "A draft cannot prove settlement.",
            "error": "backend_http_502",
            "detail": "gateway reset after send"
        }));
        let _ = crate::responses::handle_responses(
            uncertain_driver,
            &Default::default(),
            &Default::default(),
            Arc::clone(&threads),
            Some("sess-uncertain".into()),
            json!({"input": "once", "stream": false}),
        )
        .await
        .unwrap_err();
        assert!(threads
            .get("session:sess-uncertain")
            .and_then(|e| e.sending)
            .is_some());

        // Next request on sess-uncertain must fail closed without dispatching a second POST.
        let err2 = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            Arc::clone(&threads),
            Some("sess-uncertain".into()),
            json!({"input": "once", "stream": false}),
        )
        .await
        .unwrap_err();
        assert_eq!(err2.code, "response_pending_unknown");
        assert!(driver.last_send.lock().unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn control_chat_binding_roundtrip_idempotency_conflict_and_first_core_turn() {
        let token = "tok-0123456789abcdef0123456789abcdef";
        let auth = format!("Bearer {token}");
        struct BindDriver {
            last_send: Mutex<Option<Value>>,
        }
        impl DriverBackend for BindDriver {
            fn host_running(&self) -> BoxFuture<'_, bool> {
                Box::pin(async { true })
            }
            fn status(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","chats":[]})) })
            }
            fn read_chat(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async move {
                    assert_eq!(p["verify_account"], true);
                    if p.get("limit").is_none() {
                        assert_eq!(p["binding_only"], true);
                    } else {
                        assert!(p.get("binding_only").is_none());
                        assert_eq!(p["limit"], 50);
                    }
                    Ok(json!({
                        "state": "ok",
                        "chat_id": p["chat_id"],
                        "account_id": "acct-dual",
                        "gizmo_id": "proj-dual",
                        "current_node": "node-app-1",
                        "messages": [{"role":"user","text":"From app"}]
                    }))
                })
            }
            fn rename_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_projects(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(
                        json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":null}),
                    )
                })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(
                        json!({"state":"ok","account_id":"fixture-account","project_id":"proj-dual"}),
                    )
                })
            }
            fn send_message<'a>(
                &'a self,
                p: Value,
                _events: Option<crate::cdp::LaneSender>,
                _binding: Option<&'a crate::session::ThreadLease>,
                _stop: Option<tokio::sync::watch::Receiver<bool>>,
            ) -> BoxFuture<'a, Result<Value>> {
                *self.last_send.lock().unwrap() = Some(p.clone());
                Box::pin(async move {
                    fixture_dispatch(
                        &p,
                        _binding,
                        json!({
                            "state": "settled",
                            "chat_id": "chat-app-1",
                            "account_id": "acct-dual",
                            "remote_head": "node-core-2",
                            "assistant_text": "Continued cleanly"
                        }),
                    )
                })
            }
            fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"settled"})) })
            }
            fn stop_generation(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"stopped"})) })
            }
            fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","available":false})) })
            }
            fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_connectors(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","connectors":[]})) })
            }
            fn register_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn refresh_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
        }

        let driver = Arc::new(BindDriver {
            last_send: Mutex::new(None),
        });
        let router = build_router(
            driver.clone(),
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            token.to_owned(),
            Arc::new(RwLock::new(None)),
        );

        // 1. GET /control/chats/chat-app-1 returns binding with core=null.
        let r_get = oneshot(
            router.clone(),
            Request::builder()
                .method("GET")
                .uri("/control/chats/chat-app-1")
                .header("authorization", &auth)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r_get.status(), StatusCode::OK);
        let get_doc: Value =
            serde_json::from_slice(&to_bytes(r_get.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(get_doc["binding"]["account"], "acct-dual");
        assert_eq!(get_doc["binding"]["project"], "proj-dual");
        assert_eq!(get_doc["binding"]["current_node"], "node-app-1");
        assert!(get_doc["binding"]["core"].is_null());

        // 2. PUT /control/chats/chat-app-1/binding binds core UUID conditionally.
        let put_body = json!({
            "expected": {
                "account": "acct-dual",
                "project": "proj-dual",
                "head": "node-app-1",
                "core": null,
                "choice": null
            },
            "core": "core-uuid-1"
        });
        let r_put = oneshot(
            router.clone(),
            Request::builder()
                .method("PUT")
                .uri("/control/chats/chat-app-1/binding")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(put_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(r_put.status(), StatusCode::OK);
        let put_doc: Value =
            serde_json::from_slice(&to_bytes(r_put.into_body(), 1024 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(put_doc["binding"]["core"], "core-uuid-1");

        // 3. Idempotent PUT returns 200; conflicting Core UUID returns 409.
        let r_idem = oneshot(
            router.clone(),
            Request::builder()
                .method("PUT")
                .uri("/control/chats/chat-app-1/binding")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(put_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(r_idem.status(), StatusCode::OK);

        let conflict_body = json!({
            "expected": {
                "account": "acct-dual",
                "project": "proj-dual",
                "head": "node-app-1",
                "core": null,
                "choice": null
            },
            "core": "core-uuid-other"
        });
        let r_conf = oneshot(
            router.clone(),
            Request::builder()
                .method("PUT")
                .uri("/control/chats/chat-app-1/binding")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .body(Body::from(conflict_body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(r_conf.status(), StatusCode::CONFLICT);

        // 4. First Core turn on thread-id=core-uuid-1 continues chat-app-1 from node-app-1!
        let r_turn = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("thread-id", "core-uuid-1")
                .body(Body::from(
                    json!({"model": "auto", "stream": false, "input": "Follow up from TUI"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(r_turn.status(), StatusCode::OK);
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["chat_id"], "chat-app-1");
        assert_eq!(sent["project_id"], "proj-dual");
        assert_eq!(sent["native_candidate"]["parent_message_id"], "node-app-1");
    }

    #[tokio::test]
    async fn project_name_lookup_prefers_unique_exact_case_before_ci_ambiguity() {
        static PROJECT_LOOKUP_ROUTES: std::sync::OnceLock<Mutex<Vec<Value>>> =
            std::sync::OnceLock::new();
        fn project_routes() -> &'static Mutex<Vec<Value>> {
            PROJECT_LOOKUP_ROUTES.get_or_init(|| Mutex::new(Vec::new()))
        }
        fn take_project_routes() -> Vec<Value> {
            std::mem::take(&mut *project_routes().lock().unwrap())
        }
        fn project_read(cursor: Option<&str>) -> Value {
            let cursor = cursor.map(|c| format!("&cursor={c}")).unwrap_or_default();
            json!({"request":format!("GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50{cursor}"),
                "headers":[["X-OpenAI-Expected-Account-Id","fixture-account"]]})
        }
        fn project_create() -> Value {
            json!({"request":"POST /backend-api/projects",
                "headers":[["X-OpenAI-Expected-Account-Id","fixture-account"]]})
        }
        struct CaseProjectsDriver {
            pages: Vec<Value>,
            creation: std::sync::Mutex<Option<Value>>,
        }
        impl DriverBackend for CaseProjectsDriver {
            fn host_running(&self) -> BoxFuture<'_, bool> {
                Box::pin(async { true })
            }
            fn status(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_chats(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok","chats":[]})) })
            }
            fn read_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn rename_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_projects(&self, req: Value) -> BoxFuture<'_, Result<Value>> {
                let cursor = req["cursor"].as_str().map(str::to_owned);
                let path_cursor = cursor
                    .as_deref()
                    .map(|c| format!("&cursor={c}"))
                    .unwrap_or_default();
                project_routes().lock().unwrap().push(json!({
                    "request":format!("GET /backend-api/gizmos/snorlax/sidebar?conversations_per_gizmo=0&limit=50{path_cursor}"),
                    "headers":[["X-OpenAI-Expected-Account-Id",req["expected_account_id"].as_str().unwrap_or("fixture-account")]]
                }));
                Box::pin(async move {
                    let index = cursor
                        .as_deref()
                        .map(|s| s.parse::<usize>().unwrap())
                        .unwrap_or(0);
                    let page = &self.pages[index];
                    Ok(if req["expected_account_id"].is_string() {
                        page.get("observed").unwrap_or(page).clone()
                    } else {
                        page.clone()
                    })
                })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, req: Value) -> BoxFuture<'_, Result<Value>> {
                project_routes().lock().unwrap().push(json!({
                    "request":"POST /backend-api/projects",
                    "headers":[["X-OpenAI-Expected-Account-Id",req["expected_account_id"].as_str().unwrap_or("fixture-account")]]
                }));
                Box::pin(async move {
                    assert_eq!(req["name"], "Requested");
                    assert_eq!(req["expected_account_id"], "fixture-account");
                    Ok(self
                        .creation
                        .lock()
                        .unwrap()
                        .take()
                        .expect("unexpected or repeated creation"))
                })
            }
            fn send_message<'a>(
                &'a self,
                _: Value,
                _events: Option<crate::cdp::LaneSender>,
                _binding: Option<&'a crate::session::ThreadLease>,
                _stop: Option<tokio::sync::watch::Receiver<bool>>,
            ) -> BoxFuture<'a, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"settled"})) })
            }
            fn observe_chat(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"settled"})) })
            }
            fn stop_generation(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"stopped"})) })
            }
            fn viewer_info(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn restart_host(&self) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn list_connectors(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn register_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn refresh_connector(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
        }

        let map = crate::responses::ResponseThreadMap::default();
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            creation: std::sync::Mutex::new(None),
            pages: vec![
                json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"p-cap","name":"Codex"},{"id":"p-dup1","name":"Dup"}],"next_cursor":"1"}),
                json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"p-low","name":"codex"},{"id":"p-dup2","name":"Dup"}],"next_cursor":null}),
            ],
        });
        project_routes().lock().unwrap().clear();
        assert_eq!(
            map.resolve_project_by_name(&drv, "Codex", None)
                .await
                .unwrap()
                .0,
            "p-cap"
        );
        assert_eq!(
            take_project_routes(),
            vec![project_read(None), project_read(Some("1"))]
        );
        assert_eq!(
            map.resolve_project_by_name(&drv, "codex", None)
                .await
                .unwrap()
                .0,
            "p-low"
        );
        project_routes().lock().unwrap().clear();
        assert_eq!(
            map.resolve_project_by_name(&drv, "CODEX", None)
                .await
                .unwrap_err()
                .code,
            "project_name_ambiguous"
        );
        assert_eq!(
            take_project_routes(),
            vec![project_read(None), project_read(Some("1"))]
        );
        project_routes().lock().unwrap().clear();
        assert_eq!(
            map.resolve_project_by_name(&drv, "Dup", None)
                .await
                .unwrap_err()
                .code,
            "project_name_ambiguous"
        );
        assert_eq!(
            take_project_routes(),
            vec![project_read(None), project_read(Some("1"))]
        );

        project_routes().lock().unwrap().clear();
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            creation: std::sync::Mutex::new(None),
            pages: vec![
                json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"p-cap","name":"Codex"}],"next_cursor":"1"}),
                json!({"state":"error","error":"local_rate_limit","detail":"AppHost request budget exhausted","retry_after":"2"}),
            ],
        });
        let err = map
            .resolve_project_by_name(&drv, "Codex", None)
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err.retry_after.as_deref(), Some("2"));
        assert!(err.detail.contains("local_rate_limit"));
        let router = build_router(
            drv,
            config::ModelConfig::default(),
            config::HistoryConfig::default(),
            "tok-0123456789abcdef0123456789abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let response = oneshot(
            router,
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("thread-id", "fresh-project-error")
                .body(Body::from(
                    json!({"model":"auto","stream":true,"input":"ordinary first user turn"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()["retry-after"], "2");

        // A malformed current driver response can carry an explicit header at
        // the trust boundary; a valid page with a locally changed pin cannot.
        let mut actual_shapes = Vec::new();
        for (page, code) in [
            (
                json!({"state":"ok","account_id":"fixture-account","next_cursor":null}),
                "project_list_invalid",
            ),
            (
                json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":false}),
                "project_list_invalid",
            ),
            (
                json!({"state":"ok","projects":[],"next_cursor":null}),
                "pinned_account_unavailable",
            ),
        ] {
            for header in [Some("17"), None] {
                let mut page = page.clone();
                if let Some(header) = header {
                    page["retry_after"] = json!(header);
                }
                let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                    pages: vec![page],
                    creation: std::sync::Mutex::new(None),
                });
                let router = build_router(
                    drv,
                    config::ModelConfig::default(),
                    config::HistoryConfig::default(),
                    "tok-0123456789abcdef0123456789abcdef".to_owned(),
                    Arc::new(RwLock::new(None)),
                );
                let response = oneshot(router, Request::builder().method("POST").uri("/v1/responses")
                    .header("content-type", "application/json").header("thread-id", "w9-project-shape")
                    .body(Body::from(json!({"model":"auto","stream":true,"input":"ordinary first user turn"}).to_string())).unwrap()).await;
                assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
                let projected = response
                    .headers()
                    .get("retry-after")
                    .map(|v| v.to_str().unwrap().to_owned());
                let body: Value = serde_json::from_slice(
                    &to_bytes(response.into_body(), 1024 * 1024).await.unwrap(),
                )
                .unwrap();
                assert_eq!(body["error"], code);
                actual_shapes.push((code, header.map(str::to_owned), projected));
            }
        }
        eprintln!("actual malformed project driver projections: {actual_shapes:?}");
        for (code, expected, projected) in actual_shapes {
            assert_eq!(projected, expected, "{code}");
        }

        // PageDriver can report a rejected, malformed scoped account identity
        // with an actual current header; the project owner must preserve it.
        for header in [Some("17"), None] {
            let mut page = json!({"state":"error","error":"pinned_account_unavailable","detail":"scoped account identity is missing or inconsistent"});
            if let Some(header) = header {
                page["retry_after"] = json!(header);
            }
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                pages: vec![page],
                creation: std::sync::Mutex::new(None),
            });
            let router = build_router(
                drv,
                config::ModelConfig::default(),
                config::HistoryConfig::default(),
                "tok-0123456789abcdef0123456789abcdef".to_owned(),
                Arc::new(RwLock::new(None)),
            );
            let response = oneshot(
                router,
                Request::builder()
                    .method("POST")
                    .uri("/v1/responses")
                    .header("content-type", "application/json")
                    .header("thread-id", "w9-project-error")
                    .body(Body::from(
                        json!({"model":"auto","stream":true,"input":"ordinary first user turn"})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let projected = response
                .headers()
                .get("retry-after")
                .map(|v| v.to_str().unwrap());
            assert_eq!(projected, header);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap())
                    .unwrap();
            assert_eq!(body["error"], "pinned_account_unavailable");
            assert_eq!(
                body["detail"],
                "scoped account identity is missing or inconsistent"
            );
        }

        project_routes().lock().unwrap().clear();
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            creation: std::sync::Mutex::new(None),
            pages: vec![
                json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"p-cap","name":"Codex"}],"next_cursor":"1"}),
                json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":"1"}),
            ],
        });
        assert_eq!(
            map.resolve_project_by_name(&drv, "Codex", None)
                .await
                .unwrap_err()
                .code,
            "project_list_invalid"
        );
        assert_eq!(
            take_project_routes(),
            vec![project_read(None), project_read(Some("1"))]
        );

        for (account, name, error) in [
            ("other-account", "Codex", "pinned_account_mismatch"),
            ("fixture-account", "Different", "project_list_invalid"),
        ] {
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                creation: std::sync::Mutex::new(None),
                pages: vec![
                    json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"p1","name":"Codex"}],"next_cursor":"1"}),
                    json!({"state":"ok","account_id":account,"projects":[{"id":"p1","name":name}],"next_cursor":null,"retry_after":"99"}),
                ],
            });
            let err = map
                .resolve_project_by_name(&drv, "Codex", None)
                .await
                .unwrap_err();
            assert_eq!(err.code, error);
            assert_eq!(err.retry_after, None);
        }

        project_routes().lock().unwrap().clear();
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            creation: std::sync::Mutex::new(None), pages: (0..8).map(|i|
            json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"p-cap","name":"Codex"}],"next_cursor":(i+1).to_string()})
        ).collect() });
        assert_eq!(
            map.resolve_project_by_name(&drv, "Codex", None)
                .await
                .unwrap_err()
                .code,
            "project_list_truncated"
        );
        let mut truncated_routes = vec![project_read(None)];
        for cursor in 1..8 {
            truncated_routes.push(project_read(Some(&cursor.to_string())));
        }
        assert_eq!(
            take_project_routes(),
            truncated_routes,
            "a truncated lookup is bounded at eight sidebar reads and never creates"
        );

        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            creation: std::sync::Mutex::new(None),
            pages: vec![json!({"state":"ok","account_id":"fixture-account","next_cursor":null})],
        });
        assert_eq!(
            map.resolve_project_by_name(&drv, "Codex", None)
                .await
                .unwrap_err()
                .code,
            "project_list_invalid"
        );

        for (pid, returned_name) in [
            ("unrelated-project", "Unrelated"),
            ("unrelated-project", "Requested"),
            (" unrelated-project ", "Requested"),
            ("bad/project", "Requested"),
            ("..", "Requested"),
            ("bad\u{0085}project", "Requested"),
            ("new-project", "Unrelated"),
            ("new-project", "requested"),
            ("new-project", ""),
        ] {
            let map = crate::responses::ResponseThreadMap::default();
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                pages: vec![
                    json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"unrelated-project","name":"Unrelated"}],"next_cursor":null}),
                ],
                creation: std::sync::Mutex::new(Some(
                    json!({"state":"ok","account_id":"fixture-account","project_id":pid,"name":returned_name,"retry_after":"17"}),
                )),
            });
            let err = map
                .resolve_project_by_name(&drv, "Requested", None)
                .await
                .unwrap_err();
            assert_eq!(err.code, "project_create_unknown");
            assert_eq!(err.retry_after.as_deref(), Some("17"));
        }
        project_routes().lock().unwrap().clear();
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            pages: vec![
                json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"unrelated-project","name":"Unrelated"}],"next_cursor":null}),
            ],
            creation: std::sync::Mutex::new(Some(
                json!({"state":"ok","account_id":"fixture-account","project_id":"new-project","name":"Requested"}),
            )),
        });
        assert_eq!(
            map.resolve_project_by_name(&drv, "Requested", None)
                .await
                .unwrap(),
            ("new-project".into(), "fixture-account".into())
        );
        assert_eq!(
            take_project_routes(),
            vec![project_read(None), project_create()]
        );
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            pages: vec![
                json!({"state":"ok","account_id":"fixture-account","projects":[{"id":"unrelated-project","name":"Unrelated"}],"next_cursor":null}),
            ],
            creation: std::sync::Mutex::new(Some(
                json!({"state":"ok","account_id":"fixture-account","project_id":"new-project"}),
            )),
        });
        assert_eq!(
            map.resolve_project_by_name(&drv, "Requested", None)
                .await
                .unwrap(),
            ("new-project".into(), "fixture-account".into())
        );
        for returned_account in [json!("other-account"), Value::Null] {
            let map = crate::responses::ResponseThreadMap::default();
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                pages: vec![
                    json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":null}),
                ],
                creation: std::sync::Mutex::new(Some(
                    json!({"state":"ok","account_id":returned_account,"project_id":"new-project","retry_after":"17"}),
                )),
            });
            let err = map
                .resolve_project_by_name(&drv, "Requested", None)
                .await
                .unwrap_err();
            assert_eq!(err.code, "project_create_unknown");
            assert_eq!(err.retry_after.as_deref(), Some("17"));
            assert!(err.detail.contains(if returned_account.is_null() {
                "pinned_account_unavailable"
            } else {
                "pinned_account_mismatch"
            }));
        }
        for pid in ["bad/project", "..", "bad\u{0085}project"] {
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                pages: vec![
                    json!({"state":"ok","account_id":"fixture-account","projects":[{"id":pid,"name":"Unrelated"}],"next_cursor":null,"retry_after":"17"}),
                ],
                creation: std::sync::Mutex::new(None),
            });
            let err = map
                .resolve_project_by_name(&drv, "Requested", None)
                .await
                .unwrap_err();
            assert_eq!(err.code, "project_list_invalid");
            assert_eq!(err.retry_after.as_deref(), Some("17"));
        }
        for (observed, expected) in [
            (json!([]), None),
            (
                json!([{"id":"original-effect","name":"Requested"}]),
                Some("original-effect"),
            ),
            (
                json!([{"id":"original-effect","name":"Requested"},{"id":"ambiguous","name":"Requested"}]),
                None,
            ),
        ] {
            let map = crate::responses::ResponseThreadMap::default();
            take_project_routes();
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                pages: vec![
                    json!({"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":null,
                        "observed":{"state":"ok","account_id":"fixture-account","projects":[],"next_cursor":"1"}}),
                    json!({"state":"ok","account_id":"fixture-account","projects":observed,"next_cursor":null}),
                ],
                creation: std::sync::Mutex::new(Some(json!({
                    "state":"error","error":"cdp_read_timeout","detail":"Runtime.evaluate reply timed out",
                    "phase":"cdp_reply","creation_outcome":"unknown","retry_after":"17"
                }))),
            });
            let result = map.resolve_project_by_name(&drv, "Requested", None).await;
            if let Some(expected) = expected {
                assert_eq!(result.unwrap(), (expected.into(), "fixture-account".into()));
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.code, "project_create_unknown");
                assert_eq!(error.retry_after.as_deref(), Some("17"));
                assert!(error.detail.contains("cdp_read_timeout"));
            }
            assert_eq!(
                take_project_routes(),
                vec![
                    project_read(None),
                    project_create(),
                    project_read(None),
                    project_read(Some("1"))
                ]
            );
        }
        // An independent request after a negative observation must still
        // resolve the original effect. A renamed pre-existing ID is insufficient.
        let root =
            std::env::temp_dir().join(format!("cgp-project-{}", config::random_hex(6).unwrap()));
        std::fs::create_dir(&root).unwrap();
        let map = crate::responses::ResponseThreadMap::open(&root).unwrap();
        let page = |id: &str, name: &str| {
            json!({"state":"ok","account_id":"fixture-account",
            "projects":[{"id":id,"name":name}],"next_cursor":null})
        };
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            pages: vec![page("prior", "Other")],
            creation: Mutex::new(Some(json!({"state":"error","error":"cdp_read_timeout",
                "creation_outcome":"unknown","phase":"cdp_reply"}))),
        });
        let (first, waiting) = tokio::join!(
            map.resolve_project_by_name(&drv, "Requested", None),
            map.resolve_project_by_name(&drv, "Requested", None),
        );
        for result in [first, waiting] {
            assert_eq!(result.unwrap_err().code, "project_create_unknown");
        }
        assert_eq!(
            take_project_routes(),
            vec![
                project_read(None),
                project_create(),
                project_read(None),
                project_read(None),
            ]
        );
        drop(map);
        let map = crate::responses::ResponseThreadMap::open(&root).unwrap();
        for (projects, accepted) in [
            (json!([]), false),
            (page("prior", "Requested")["projects"].clone(), false),
            (
                page("original-effect", "Requested")["projects"].clone(),
                true,
            ),
        ] {
            let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
                pages: vec![
                    json!({"state":"ok","account_id":"fixture-account","projects":projects,"next_cursor":null}),
                ],
                creation: Mutex::new(None),
            });
            let result = map.resolve_project_by_name(&drv, "Requested", None).await;
            if accepted {
                assert_eq!(result.unwrap().0, "original-effect");
            } else {
                assert_eq!(result.unwrap_err().code, "project_create_unknown");
            }
            assert_eq!(take_project_routes(), vec![project_read(None)]);
        }
        assert_eq!(std::fs::read_dir(root.join("bindings")).unwrap().count(), 0);
        // Explicit Control create remains unconditional: no listing, no reuse.
        let drv: Arc<dyn DriverBackend> = Arc::new(CaseProjectsDriver {
            pages: vec![],
            creation: std::sync::Mutex::new(Some(
                json!({"state":"ok","account_id":"fixture-account","project_id":"new-project","name":"Requested"}),
            )),
        });
        assert_eq!(
            map.create_project(
                &drv,
                json!({"name":"Requested","expected_account_id":"fixture-account"})
            )
            .await
            .unwrap()["project_id"],
            "new-project"
        );
        drop(map);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bind_chat_conditional_is_write_once_and_idempotent() {
        let map = crate::responses::ResponseThreadMap::default();
        let bound = map
            .bind_chat_conditional(
                "chat-1",
                Some("acc-1"),
                Some("proj-1"),
                Some("head-1"),
                Some("acc-1"),
                Some("proj-1"),
                Some("head-1"),
                None,
                "core-uuid-1",
            )
            .unwrap();
        assert_eq!(bound.core_thread_id.as_deref(), Some("core-uuid-1"));

        // Idempotent reuse of same UUID succeeds.
        let again = map
            .bind_chat_conditional(
                "chat-1",
                Some("acc-1"),
                Some("proj-1"),
                Some("head-1"),
                Some("acc-1"),
                Some("proj-1"),
                Some("head-1"),
                Some("core-uuid-1"),
                "core-uuid-1",
            )
            .unwrap();
        assert_eq!(again.core_thread_id.as_deref(), Some("core-uuid-1"));

        // Rebinding an already-bound chat to a different Core UUID is rejected with 409.
        let err = map
            .bind_chat_conditional(
                "chat-1",
                Some("acc-1"),
                Some("proj-1"),
                Some("head-1"),
                Some("acc-1"),
                Some("proj-1"),
                Some("head-1"),
                Some("core-uuid-1"),
                "core-uuid-2",
            )
            .unwrap_err();
        assert_eq!(err.code, "binding_conflict");
        assert_eq!(err.status, StatusCode::CONFLICT);
    }

    async fn maintenance_http(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let resp = oneshot(
            app.clone(),
            Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        let status = resp.status();
        let body = to_bytes(resp.into_body(), 512 * 1024).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn maintenance_profiles_fence_new_work_without_retroactive_cancellation() {
        let mut owner = MockDriver::new(json!({"state":"settled","assistant_text":"owned-final",
            "test_observation":{"state":"settled","lane_id":"exact-old","chat_id":"chat-old",
                "project_id":null,"account_id":"acct-old","user_message_id":"user-old",
                "parent_message_id":"parent-old","assistant_text":"original-not-replayed"}}));
        let hold = Arc::new(tokio::sync::Semaphore::new(0));
        Arc::get_mut(&mut owner).unwrap().test_hold = Some(hold.clone());
        let driver_b = MockDriver::new(json!({"state":"settled","assistant_text":"B"}));
        let driver_c = MockDriver::new(json!({"state":"settled","assistant_text":"C"}));
        let make = |driver, tok: &str| {
            build_router(
                driver,
                ProviderConfig::default().model,
                ProviderConfig::default().history,
                tok.into(),
                Arc::new(RwLock::new(None)),
            )
        };
        let a = make(owner.clone(), "a");
        let b = make(driver_b.clone(), "b");
        let c = make(driver_c.clone(), "c");
        let status = "/control/admission";
        let (http, opening) = maintenance_http(&a, "GET", status, "a", Value::Null).await;
        assert_eq!(http, StatusCode::OK);
        assert_eq!(opening["scope"], "this_provider_http");
        assert_eq!(opening["apphost_external_quiescence"], "unverified");
        assert_eq!(
            maintenance_http(&a, "GET", status, "b", Value::Null)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        let original = {
            let a = a.clone();
            tokio::spawn(async move {
                maintenance_http(
                    &a,
                    "POST",
                    "/v1/responses",
                    "a",
                    json!({"input":"hello", "stream":false}),
                )
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while owner.last_send.lock().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();

        let change = json!({"epoch":opening["admission"]["epoch"],"paused":true});
        let (http, frozen) = maintenance_http(&a, "POST", status, "a", change.clone()).await;
        assert_eq!(http, StatusCode::OK);
        assert_eq!(frozen["admission"]["paused"], true);
        assert_eq!(frozen["admission"]["active"], 1);
        assert_eq!(frozen["bindings"]["pending_sends"], 1);
        assert_eq!(
            maintenance_http(&b, "POST", status, "b", change.clone())
                .await
                .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            maintenance_http(&a, "POST", status, "a", change).await.0,
            StatusCode::CONFLICT
        );
        let (http, declined) = maintenance_http(
            &a,
            "POST",
            "/control/send",
            "a",
            json!({"prompt":"never-dispatched","lane_id":"blocked-lane"}),
        )
        .await;
        assert_eq!(http, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(declined["lane_id"], "blocked-lane");
        assert_eq!(
            crate::driver::parse_turn_outcome(&declined).unwrap(),
            crate::driver::TurnOutcome::Rejected
        );
        assert_eq!(
            maintenance_http(
                &a,
                "POST",
                "/v1/responses",
                "a",
                json!({"input":"too late", "stream":false})
            )
            .await
            .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            maintenance_http(&a, "POST", "/control/host/restart", "a", Value::Null)
                .await
                .0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            maintenance_http(
                &b,
                "POST",
                "/v1/responses",
                "b",
                json!({"input":"other profile", "stream":false})
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            maintenance_http(&c, "GET", status, "c", Value::Null)
                .await
                .1["admission"]["paused"],
            false
        );
        assert!(driver_b.last_send.lock().unwrap().is_some());
        assert!(driver_c.last_send.lock().unwrap().is_none());
        let (http, recovered) = maintenance_http(
            &a,
            "POST",
            "/control/observe",
            "a",
            json!({"lane_id":"exact-old","chat_id":"chat-old","local_only":true,
                "project_id":null,"account_id":"acct-old","user_message_id":"user-old",
                "parent_message_id":"parent-old"}),
        )
        .await;
        assert_eq!(http, StatusCode::OK);
        assert_eq!(recovered["assistant_text"], "original-not-replayed");
        assert_eq!(
            owner.last_observe.lock().unwrap().as_ref().unwrap()["lane_id"],
            "exact-old"
        );
        assert_ne!(
            owner.last_send.lock().unwrap().as_ref().unwrap()["lane_id"],
            "blocked-lane"
        );

        // Drop the original TCP client before its terminal delivery. The owner
        // task (and its durable lease) must still be active until settlement.
        original.abort();
        assert!(original.await.unwrap_err().is_cancelled());
        assert_eq!(
            maintenance_http(&a, "GET", status, "a", Value::Null)
                .await
                .1["admission"]["active"],
            1
        );
        hold.add_permits(1);
        let terminal = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = maintenance_http(&a, "GET", status, "a", Value::Null)
                    .await
                    .1;
                if s["admission"]["active"] == 0 {
                    break s;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(terminal["admission"]["unproved_completion"], false);
        assert_eq!(terminal["bindings"]["pending_sends"], 0);
        let (http, reopened) = maintenance_http(
            &a,
            "POST",
            status,
            "a",
            json!({"epoch":terminal["admission"]["epoch"],"paused":false}),
        )
        .await;
        assert_eq!(http, StatusCode::OK);
        assert_eq!(reopened["admission"]["paused"], false);
        assert_ne!(
            reopened["admission"]["epoch"],
            terminal["admission"]["epoch"]
        );
    }

    #[tokio::test]
    async fn maintenance_unproved_native_outcome_preserves_reopened_binding() {
        use crate::session::{PendingSend, ResponseThreadMap};
        let dir =
            env::temp_dir().join(format!("provship-state-{}", config::random_hex(8).unwrap()));
        crate::config::ensure_private_dir(&dir).unwrap();
        let first = Arc::new(ResponseThreadMap::open(&dir).unwrap());
        let lease = first.lease("session:synthetic-original").unwrap();
        lease
            .mark_sending(PendingSend {
                lane_id: "original".into(),
                user_message_id: Some("user-first".into()),
                ..PendingSend::default()
            })
            .unwrap();
        drop(lease);
        drop(first);
        let bytes_path = std::fs::read_dir(dir.join("bindings"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let bytes = std::fs::read(&bytes_path).unwrap();
        let mk = |store| {
            let driver = MockDriver::new(json!({"state":"unknown","error":"synthetic_lost",
                "test_observation":{"state":"unknown","lane_id":"original","executed":"unknown"}}));
            let cfg = ProviderConfig::default();
            build_router_with_threads(
                driver,
                cfg.model,
                cfg.history,
                cfg.mcp,
                "test-local".into(),
                Arc::new(RwLock::new(None)),
                store,
                None,
                crate::stream::SSE_IDLE,
            )
        };
        let operator = "/control/admission";
        let app = mk(ResponseThreadMap::open(&dir).unwrap());
        assert!(ResponseThreadMap::open(&dir).is_err());
        let status = maintenance_http(&app, "GET", operator, "test-local", Value::Null)
            .await
            .1;
        let held = maintenance_http(
            &app,
            "POST",
            operator,
            "test-local",
            json!({"epoch":status["admission"]["epoch"],"paused":true}),
        )
        .await
        .1;
        assert_eq!(held["bindings"]["pending_sends"], 1);
        assert_eq!(held["admission"]["active"], 0);
        assert_eq!(held["mcp_receipt_quiescence"], "unverified");
        let (_, unknown) = maintenance_http(
            &app,
            "POST",
            "/control/observe",
            "test-local",
            json!({"lane_id":"original","local_only":true}),
        )
        .await;
        assert_eq!(unknown["state"], "unknown");
        assert_eq!(std::fs::read(&bytes_path).unwrap(), bytes);
        // Simulate reopening the old persisted row under a replacement process.
        drop(app);
        let recovered_store = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match ResponseThreadMap::open(&dir) {
                    Ok(threads) => break threads,
                    Err(err)
                        if err.code == "response_thread_map_open"
                            && err.detail.contains("os error 11") =>
                    {
                        // Accepted HTTP connections release their original Router
                        // clones asynchronously after the harness closes.
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Err(err) => panic!("unqualified persisted state: {err}"),
                }
            }
        })
        .await
        .unwrap();
        let second = mk(recovered_store);
        let stale = maintenance_http(
            &second,
            "POST",
            operator,
            "test-local",
            json!({"epoch":held["admission"]["epoch"],"paused":false}),
        )
        .await;
        assert_eq!(stale.0, StatusCode::CONFLICT);
        let current = maintenance_http(&second, "GET", operator, "test-local", Value::Null)
            .await
            .1;
        assert_eq!(current["bindings"]["pending_sends"], 1);
        assert_eq!(std::fs::read(&bytes_path).unwrap(), bytes);
        drop(second);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    const CONTROL_LANE: &str = "fixture-control-lane";
    const CONTROL_ANCHOR: &str = "2d801d13-93e9-429a-8923-d8ee9a8295f1";
    const FOREIGN_ANCHOR: &str = "11111111-2222-4333-8444-555555555555";

    fn control_fixture_router(driver: Arc<MockDriver>) -> axum::Router {
        crate::control::control_router(crate::control::ControlState {
            admission: Arc::new(crate::maintenance::Admission::default()),
            driver,
            token: Arc::from("tok-123"),
            threads: Arc::new(crate::responses::ResponseThreadMap::default()),
            catalog_path: None,
            model_cfg: Arc::new(crate::config::ModelConfig::default()),

            parallel_tool_calls: false,
        })
    }

    async fn control_fixture_post(app: &axum::Router, path: &str, body: Value) -> Value {
        let response = oneshot(
            app.clone(),
            Request::builder()
                .method("POST")
                .uri(path)
                .header("authorization", "Bearer tok-123")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn control_observe_anchor_is_derived_not_caller_authority() {
        let driver = MockDriver::new(json!({"state":"settled"}));
        let app = control_fixture_router(driver.clone());
        control_fixture_post(
            &app,
            "/control/send",
            json!({"lane_id":CONTROL_LANE,"chat_id":"expected-chat","prompt":"fixture"}),
        )
        .await;
        let dispatch = driver.last_send.lock().unwrap().take().unwrap();
        assert_eq!(dispatch["user_message_id"], CONTROL_ANCHOR);
        control_fixture_post(
            &app,
            "/control/observe",
            json!({
                "lane_id":CONTROL_LANE,"chat_id":"other-chat","account_id":"account",
                "project_id":null,"parent_message_id":"root","user_message_id":FOREIGN_ANCHOR,
                "control_user_message_id":FOREIGN_ANCHOR
            }),
        )
        .await;
        let observation = driver.last_observe.lock().unwrap().take().unwrap();
        assert_eq!(observation["control_user_message_id"], CONTROL_ANCHOR);
        assert_eq!(observation["user_message_id"], FOREIGN_ANCHOR);
    }

    #[tokio::test]
    #[ignore = "cross-language loopback HTTP + real Page Driver fixture requires Node.js"]
    async fn control_observe_http_to_page_driver_exact_graph() {
        let driver = MockDriver::new(json!({"test_control_graph":true}));
        let app = control_fixture_router(driver);
        let mut origin = json!({"lane_id":CONTROL_LANE,"chat_id":"expected-chat","account_id":"account",
            "project_id":null,"parent_message_id":"root","user_message_id":CONTROL_ANCHOR});
        let mut foreign = origin.clone();
        foreign["chat_id"] = json!("other-chat");
        foreign["user_message_id"] = json!(FOREIGN_ANCHOR);
        foreign["control_user_message_id"] = json!(FOREIGN_ANCHOR);
        let bad = control_fixture_post(&app, "/control/observe", foreign.clone()).await;
        assert_eq!(bad["state"], "unknown");
        assert_eq!(bad["error"], "dispatch_identity_changed");
        assert!(bad.get("assistant_text").is_none());
        foreign["local_only"] = json!(true);
        let missing = control_fixture_post(&app, "/control/observe", foreign).await;
        assert_eq!(missing["state"], "not_found");
        assert!(missing.get("assistant_text").is_none());
        for _ in 0..2 {
            let recovered = control_fixture_post(&app, "/control/observe", origin.clone()).await;
            assert_eq!(recovered["state"], "settled");
            assert_eq!(recovered["chat_id"], "expected-chat");
            assert_eq!(recovered["user_message_id"], CONTROL_ANCHOR);
            assert_eq!(recovered["assistant_text"], "ORIGINAL_RESULT");
            origin.as_object_mut().unwrap().remove("user_message_id");
        }
    }

    #[tokio::test]
    async fn control_send_validation_errors_report_executed_false() {
        let state = crate::control::ControlState {
            admission: Arc::new(crate::maintenance::Admission::default()),
            driver: MockDriver::new(json!({"state": "ok"})),
            token: Arc::from("tok-123"),
            threads: Arc::new(crate::responses::ResponseThreadMap::default()),
            catalog_path: None,
            model_cfg: Arc::new(crate::config::ModelConfig::default()),

            parallel_tool_calls: false,
        };
        let app = crate::control::control_router(state);
        let resp = oneshot(
            app,
            Request::builder()
                .method("POST")
                .uri("/control/send")
                .header("authorization", "Bearer tok-123")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({ "prompt": "   " })).unwrap(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["state"], "rejected");
        assert_eq!(body["executed"], json!(false));
        assert_eq!(body["error"], json!("prompt_invalid"));
    }

    // O2RV3 independent literal user/utility oracle; real Responses route
    // and maintained MockDriver's existing admission/commit boundary.
    async fn o2rv3_route(prompt: &str, metadata: Option<Value>, utility: bool, key: &str) {
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"o2v3-remote-chat",
            "account_id":"fixture-account", "remote_head":"o2v3-head",
            "assistant_text":"ANSWER"
        }));
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        let body = json!({
            "model":"gpt-6-2-thinking", "reasoning":{"effort":"high"},
            "stream":false, "input":[{"role":"user","content":prompt}]
        });
        let classified = crate::turn::request_route(metadata.as_ref()).unwrap()
            == crate::turn::RequestRoute::Utility;
        let history = config::HistoryConfig {
            project_id: Some("g-p-ordinary".to_owned()),
            auto_project: false,
            ..Default::default()
        };
        let response = crate::responses::handle_responses_with_metadata(
            driver.clone(),
            &Default::default(),
            &history,
            &Default::default(),
            threads.clone(),
            Some(key.to_owned()),
            metadata,
            Duration::from_secs(5),
            body,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let _ = to_bytes(response.into_body(), 65536).await.unwrap();
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        let bound = threads.get(&format!("session:{key}")).is_some();
        let actual = json!({"classified":classified,
            "utility":sent["utility"].as_bool().unwrap_or(false),
            "temporary":sent["temporary"].as_bool().unwrap_or(false),
            "project":sent["project_id"],"model":sent["model"],
            "effort":sent["reasoning_effort"],"bound":bound});
        println!("O2RV3_UTILITY {key} {actual}");
        let expected = if utility {
            json!({"classified":true,"utility":true,"temporary":true,
                "project":null,"model":"gpt-6-2-thinking","effort":null,"bound":false})
        } else {
            json!({"classified":false,"utility":false,"temporary":false,
                "project":"g-p-ordinary","model":"gpt-6-2-thinking","effort":"high","bound":true})
        };
        assert_eq!(actual, expected);
    }
    #[tokio::test]
    async fn o2rv3_ordinary_title_is_not_background_utility() {
        o2rv3_route(
            "Please generate a short title for my essay.",
            Some(json!({"request_kind":"turn","thread_source":"user","turn_trigger":"exec"})),
            false,
            "o2v3-ordinary-title",
        )
        .await;
    }
    #[tokio::test]
    async fn o2rv3_ordinary_memory_question_is_not_background_utility() {
        o2rv3_route(
            "What does memory consolidation mean in psychology?",
            None,
            false,
            "o2v3-ordinary-memory",
        )
        .await;
    }
    #[tokio::test]
    async fn o2rv3_typed_utility_and_ordinary_controls() {
        o2rv3_route(
            "Summarize the supplied fixture.",
            Some(json!({"request_kind":"title_gen","thread_source":"title_gen"})),
            true,
            "o2v3-typed-title",
        )
        .await;
        o2rv3_route(
            "Summarize the supplied fixture.",
            Some(json!({"request_kind":"memory","thread_source":"memory_consolidation"})),
            true,
            "o2v3-typed-memory",
        )
        .await;
        o2rv3_route(
            "Explain the water cycle.",
            Some(json!({"request_kind":"turn","thread_source":"user","turn_trigger":"exec"})),
            false,
            "o2v3-ordinary-control",
        )
        .await;
    }

    async fn l3d_input_route(
        metadata: Value,
        input: Value,
    ) -> (Option<String>, Option<Value>, bool) {
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"FIXTURE"}));
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        let result = crate::responses::handle_responses_with_metadata(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            threads.clone(),
            Some("l3d-fixture".into()),
            Some(metadata),
            Duration::from_secs(5),
            json!({"input":input,"stream":false}),
        )
        .await;
        let err = match result {
            Ok(response) => {
                let _ = to_bytes(response.into_body(), 65536).await.unwrap();
                None
            }
            Err(err) => Some(err.code.to_owned()),
        };
        let sent = driver.last_send.lock().unwrap().take();
        (err, sent, threads.get("session:l3d-fixture").is_some())
    }

    #[tokio::test]
    async fn l3d_utility_input_valid_and_ordinary_rejection_controls() {
        let input = json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"FIRST"},{"type":"input_image","image_url":"https://invalid.example/fixture"}]}]);
        let (err, sent, bound) =
            l3d_input_route(json!({"request_kind":"turn","thread_source":"user"}), input).await;
        assert_eq!(err.as_deref(), Some("native_content_unsupported"));
        assert!(sent.is_none());
        assert!(!bound);
        let (err,sent,bound) = l3d_input_route(json!({"request_kind":"title_gen"}),json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"FIRST"}]}])).await;
        assert!(err.is_none());
        assert!(!bound);
        let sent = sent.unwrap();
        assert_eq!(sent["utility"], true);
        assert_eq!(
            sent["native_candidate"]["messages"][0]["parts"],
            json!(["FIRST"])
        );
    }

    #[tokio::test]
    async fn l3d_explicit_utility_unsupported_content_must_not_disappear() {
        let input = json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"FIRST"},{"type":"input_image","image_url":"https://invalid.example/fixture"}]}]);
        let (err, sent, bound) = l3d_input_route(json!({"request_kind":"title_gen"}), input).await;
        println!(
            "typed utility: error={err:?}, owner_reached={}, bound={bound}, owner_parts={}",
            sent.is_some(),
            sent.as_ref()
                .map(|s| s["native_candidate"]["messages"][0]["parts"].to_string())
                .unwrap_or_default()
        );
        assert!(err.as_deref()==Some("native_content_unsupported") && sent.is_none() && !bound, "unsupported typed content must fail before dispatch rather than silently send FIRST only");
    }
    #[tokio::test]
    async fn l3d_guardian_canonical_producer_route() {
        let input = json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"Review the proposed action. Return strict JSON."}]}]);
        for (kind, source, expected) in [
            ("turn", "thread_title", true),
            ("memory", "memory", true),
            ("turn", "user", false),
            ("turn", "guardian_review", true),
        ] {
            let (err, sent, bound) = l3d_input_route(
                json!({"request_kind":kind,"thread_source":source}),
                input.clone(),
            )
            .await;
            let actual = sent.as_ref().is_some_and(|s| s["utility"] == true);
            println!("producer {kind}/{source}: utility={actual}, bound={bound}, error={err:?}");
            assert!(err.is_none() && sent.is_some());
            assert_eq!(
                actual, expected,
                "canonical upstream producer metadata must select proper route"
            );
            assert_eq!(bound, !expected);
        }
    }
    #[tokio::test]
    async fn utility_canonical_full_context_and_preproject_refusal() {
        let raw = r#"{"answer":"<badge>literal</badge>"}"#;
        let driver = MockDriver::new(
            json!({"state":"settled","chat_id":"utility-fixture","assistant_text":raw}),
        );
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        let history = config::HistoryConfig {
            utility_project_name: Some("Requested".into()),
            ..Default::default()
        };
        let app = build_router(
            driver.clone(),
            Default::default(),
            history.clone(),
            "fixture-control-token".into(),
            Arc::new(RwLock::new(None)),
        );
        // Invalid inputs must not trigger the configured project lookup/create.
        let canonical =
            json!({"request_kind":"turn","thread_source":"guardian_review","thread_id":"fixture"});
        for (input, prior, meta, header) in [
            (
                json!("valid"),
                json!("resp-old"),
                json!(canonical.to_string()),
                None,
            ),
            (
                json!("valid"),
                json!(17),
                json!(canonical.to_string()),
                None,
            ),
            (
                json!([{"role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions"},{"type":"input_image","image_url":"fixture"}]}]),
                Value::Null,
                json!(canonical.to_string()),
                None,
            ),
            (
                json!([{"role":"assistant","content":"old"}]),
                Value::Null,
                json!(canonical.to_string()),
                None,
            ),
            (
                json!("valid"),
                Value::Null,
                json!(canonical.to_string()),
                Some(r#"{"thread_source":"user"}"#),
            ),
            (
                json!("valid"),
                Value::Null,
                json!(17),
                Some(r#"{"thread_source":"guardian_review"}"#),
            ),
        ] {
            let body = json!({"input":input,"previous_response_id":prior,"client_metadata":{"x-codex-turn-metadata":meta},"stream":false});
            let mut req = Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json");
            if let Some(h) = header {
                req = req.header("x-codex-turn-metadata", h);
            }
            let result =
                oneshot(app.clone(), req.body(Body::from(body.to_string())).unwrap()).await;
            assert_eq!(result.status(), StatusCode::BAD_REQUEST, "{body}");
            assert!(driver.last_send.lock().unwrap().is_none());
        }
        assert_eq!(
            driver
                .project_list_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            driver
                .project_create_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        // Canonical HTTP producers: cloud/TUI title, memory V1/V2,
        // phase2 initial text, Guardian first and supplied history.
        for (meta, input) in [
            (
                json!({"request_kind":"turn","thread_source":"thread_title"}),
                json!([{"role":"user","content":"title request"}]),
            ),
            (
                json!({"request_kind":"memory","thread_source":"memory_consolidation","turn_trigger":"memory_consolidation"}),
                json!([{"role":"developer","content":"memory instructions"},{"role":"user","content":"extract"}]),
            ),
            (
                json!({"request_kind":"memory","thread_source":"memory_consolidation","turn_trigger":"memory_consolidation"}),
                json!([{"role":"developer","content":"memory instructions"},{"role":"user","content":[{"type":"input_text","text":"first"},{"type":"input_text","text":"second"}]}]),
            ),
            (
                json!({"request_kind":"turn","thread_source":"memory_consolidation","turn_trigger":"memory_consolidation"}),
                json!([{"role":"user","content":"consolidate supplied text"}]),
            ),
            (
                canonical.clone(),
                json!([{"role":"developer","content":"review instructions"},{"role":"user","content":"current evidence"}]),
            ),
            (
                canonical.clone(),
                json!([{"role":"developer","content":"review instructions"},{"role":"user","content":"U1"},{"role":"assistant","content":[{"type":"output_text","text":" A \n "}]},{"role":"user","content":[{"type":"input_text","text":"U2"},{"type":"input_text","text":"끝"}]}]),
            ),
        ] {
            let response=crate::responses::handle_responses_with_metadata(
                driver.clone(),&Default::default(),&Default::default(),&Default::default(),
                threads.clone(),Some("canonical-fixture".into()),Some(meta.clone()),Duration::from_secs(5),
                json!({"input":input,"stream":false,"model":"gpt-6-2-thinking","reasoning":{"effort":"max"},"tools":[{"type":"function","name":"exec_command"}],"text":{"format":{"type":"json_schema","name":"fixture","schema":{"type":"object"}}}}),
            ).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK, "{meta}");
            let value: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert_eq!(value["output"][0]["content"][0]["text"], raw);
            let sent = driver.last_send.lock().unwrap().take().unwrap();
            assert_eq!(sent["utility"], true);
            assert_eq!(sent["temporary"], true);
            assert!(sent["reasoning_effort"].is_null());
            assert!(sent["chat_id"].is_null());
            assert!(threads.get("session:canonical-fixture").is_none());
            let messages = sent["native_candidate"]["messages"].as_array().unwrap();
            if input
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "assistant")
            {
                assert_eq!(messages[3]["hidden"], true);
                let quote: Value =
                    serde_json::from_str(messages[3]["parts"][0].as_str().unwrap()).unwrap();
                assert_eq!(quote["parts"], json!([" A \n "]));
                assert_eq!(messages[4]["parts"], json!(["U2", "끝"]));
                assert_eq!(messages[4]["role"], "user");
                assert!(messages[4].get("hidden").is_none());
            }
        }
        assert_eq!(
            driver
                .project_list_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            driver
                .project_create_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
    }
    #[tokio::test]
    async fn utility_namespace_declarations_reject_before_project_and_preserve_ordinary() {
        let driver = MockDriver::new(
            json!({"state":"settled","chat_id":"declaration-fixture","assistant_text":"FIXTURE"}),
        );
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        let history = config::HistoryConfig {
            utility_project_name: Some("Requested".into()),
            project_id: Some("g-p-ordinary".into()),
            ..Default::default()
        };
        let metadata = json!({"request_kind":"turn","thread_source":"thread_title"});
        let nested = json!({"type":"namespace","name":"fixture-namespace","description":"","tools":[{"type":"function_call_output","call_id":"fixture-call","output":"fixture-result"}]});
        let malformed =
            json!({"type":"namespace","name":"fixture-namespace","description":"","tools":17});
        let valid = json!({"type":"namespace","name":"functions","description":"","tools":[
            {"type":"function","name":"lookup","description":"fixture","strict":false,"parameters":{"type":"object","properties":{"type":{"enum":["function_call_output"]}}}},
            {"type":"custom","name":"patch","description":"fixture","format":{"type":"grammar","syntax":"lark","definition":"start: fixture"}}
        ]});
        let request = |inventory: &Value, in_band: bool| {
            let user = json!({"role":"user","content":"fixture"});
            let mut b =
                json!({"stream":false,"model":"gpt-6-2-thinking","reasoning":{"effort":"max"}});
            if in_band {
                b["input"] = json!([{"type":"additional_tools","role":"developer","tools":[inventory]},user]);
            } else {
                b["input"] = json!([user]);
                b["tools"] = json!([inventory]);
            }
            b
        };
        for in_band in [false, true] {
            for bad in [&nested, &malformed] {
                let result = crate::responses::handle_responses_with_metadata(
                    driver.clone(),
                    &Default::default(),
                    &history,
                    &Default::default(),
                    threads.clone(),
                    Some("declaration-fixture".into()),
                    Some(metadata.clone()),
                    Duration::from_secs(5),
                    request(bad, in_band),
                )
                .await;
                assert_eq!(result.err().unwrap().code, "native_content_unsupported");
                assert!(driver.last_send.lock().unwrap().is_none());
                assert!(threads.get("session:declaration-fixture").is_none());
            }
        }
        assert_eq!(
            driver
                .project_list_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        assert_eq!(
            driver
                .project_create_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        for in_band in [false, true] {
            let response = crate::responses::handle_responses_with_metadata(
                driver.clone(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                threads.clone(),
                Some("declaration-fixture".into()),
                Some(metadata.clone()),
                Duration::from_secs(5),
                request(&valid, in_band),
            )
            .await
            .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let _ = to_bytes(response.into_body(), 65536).await.unwrap();
            let sent = driver.last_send.lock().unwrap().take().unwrap();
            assert_eq!(sent["utility"], true);
            assert_eq!(sent["temporary"], true);
            assert!(sent["reasoning_effort"].is_null());
            assert_eq!(
                sent["native_candidate"]["messages"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                sent["native_candidate"]["messages"][0]["parts"],
                json!(["fixture"])
            );
            assert!(threads.get("session:declaration-fixture").is_none());
        }
        // This validator is utility-only; ordinary existing declaration
        // treatment and binding still apply to the same input.
        let response = crate::responses::handle_responses_with_metadata(
            driver.clone(),
            &Default::default(),
            &history,
            &Default::default(),
            threads.clone(),
            Some("ordinary-declaration".into()),
            Some(json!({"request_kind":"turn","thread_source":"user"})),
            Duration::from_secs(5),
            request(&valid, false),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let _ = to_bytes(response.into_body(), 65536).await.unwrap();
        let sent = driver.last_send.lock().unwrap().take().unwrap();
        assert_ne!(sent["utility"], true);
        assert_eq!(sent["project_id"], "g-p-ordinary");
        assert_eq!(sent["reasoning_effort"], "max");
        assert!(threads.get("session:ordinary-declaration").is_some());
    }

    async fn l3d_control_send(body: Value) -> (StatusCode, Value, Option<Value>) {
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"FIXTURE"}));
        let response = oneshot(
            control_fixture_router(driver.clone()),
            Request::builder()
                .method("POST")
                .uri("/control/send")
                .header("authorization", "Bearer tok-123")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        let status = response.status();
        let value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        let sent = driver.last_send.lock().unwrap().take();
        (status, value, sent)
    }

    #[tokio::test]
    async fn l3d_control_valid_pin_and_lane_controls() {
        let valid = json!({"chat_id":"fixture-chat","prompt":"  exact fixture\n","lane_id":"fixture-lane","expected_head":"fixture-head","model":"gpt-6-2-thinking","reasoning_effort":"max"});
        let (status, _, sent) = l3d_control_send(valid.clone()).await;
        assert_eq!(status, StatusCode::OK);
        let sent = sent.unwrap();
        for key in [
            "chat_id",
            "prompt",
            "lane_id",
            "expected_head",
            "model",
            "reasoning_effort",
        ] {
            assert_eq!(sent[key], valid[key]);
        }
        for key in ["expected_head", "lane_id"] {
            let mut invalid = valid.clone();
            invalid[key] = json!("../invalid");
            let (status, outcome, sent) = l3d_control_send(invalid).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(outcome["executed"], false);
            assert!(sent.is_none());
        }
    }

    #[tokio::test]
    async fn l3d_control_typed_head_must_not_disappear() {
        let (status, outcome, sent) = l3d_control_send(json!({"chat_id":"fixture-chat","prompt":"FIXTURE","lane_id":"fixture-lane","expected_head":17})).await;
        println!(
            "head: status={status}, state={}, owner_reached={}, owner_has_pin={}",
            outcome["state"],
            sent.is_some(),
            sent.as_ref()
                .is_some_and(|s| s.get("expected_head").is_some())
        );
        assert!(
            status == StatusCode::BAD_REQUEST && outcome["executed"] == false && sent.is_none(),
            "malformed explicitly supplied head must fail before owner"
        );
    }

    #[tokio::test]
    async fn l3d_control_typed_lane_must_not_be_replaced() {
        let (status, outcome, sent) = l3d_control_send(json!({"chat_id":"fixture-chat","prompt":"FIXTURE","expected_head":"fixture-head","lane_id":17})).await;
        println!(
            "lane: status={status}, state={}, owner_reached={}, owner_generated_lane={}",
            outcome["state"],
            sent.is_some(),
            sent.as_ref().is_some_and(|s| s["lane_id"]
                .as_str()
                .is_some_and(|s| s.starts_with("lane_")))
        );
        assert!(
            status == StatusCode::BAD_REQUEST && outcome["executed"] == false && sent.is_none(),
            "malformed explicitly supplied lane must fail before owner"
        );
    }

    #[tokio::test]
    async fn control_optional_ids_preserve_absence_and_reject_every_malformed_type() {
        let valid = json!({"chat_id":"chat","project_id":"g-p-project","lane_id":"exact-lane","expected_account_id":"acct","expected_head":"head","prompt":"  exact prompt\n","model":"gpt-6-2-thinking","reasoning_effort":"max"});
        let (status, _, sent) = l3d_control_send(valid.clone()).await;
        assert_eq!(status, StatusCode::OK);
        let sent = sent.unwrap();
        for field in [
            "chat_id",
            "project_id",
            "lane_id",
            "expected_account_id",
            "expected_head",
            "prompt",
            "model",
            "reasoning_effort",
        ] {
            assert_eq!(sent[field], valid[field], "{field}");
        }
        for (field, code) in [
            ("chat_id", "invalid_chat_id"),
            ("project_id", "invalid_project_id"),
            ("lane_id", "invalid_lane_id"),
            ("expected_account_id", "invalid_expected_account_id"),
            ("expected_head", "invalid_expected_head"),
        ] {
            for value in [
                json!(17),
                json!(false),
                json!([]),
                json!({}),
                json!(""),
                json!("../bad"),
                json!(" a "),
                json!("x".repeat(129)),
            ] {
                let mut body = valid.clone();
                body[field] = value;
                let (status, outcome, sent) = l3d_control_send(body).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
                assert_eq!(outcome["state"], "rejected");
                assert_eq!(outcome["executed"], false);
                assert_eq!(outcome["error"], code);
                assert!(sent.is_none());
            }
            for omit in [true, false] {
                let mut body = valid.clone();
                if omit {
                    body.as_object_mut().unwrap().remove(field);
                } else {
                    body[field] = Value::Null;
                }
                let (status, _, sent) = l3d_control_send(body).await;
                assert_eq!(status, StatusCode::OK, "{field}");
                let sent = sent.unwrap();
                if field == "lane_id" {
                    assert!(sent[field].as_str().is_some_and(|v| v.starts_with("lane_")));
                } else {
                    assert!(sent[field].is_null(), "{field}");
                }
                assert_eq!(sent["prompt"], valid["prompt"]);
            }
        }
    }
}
