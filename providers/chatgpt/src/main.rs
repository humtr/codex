//! `chatgpt-provider` — ChatGPT Desktop Provider.
//!
//! Single CDP pipe owner + clean-room `page_driver.js` + `/v1/responses` (for
//! `codex -p chatgpt`) + authenticated local `/control/*` (for `@TermuxChatGPT`).
//! Zero DDPE, zero MCP server, zero `shared_server`, zero Wrapper coupling.

mod activation;
mod catalog;
mod cdp;
mod config;
mod control;
mod driver;
mod error;
mod host;
mod orch_wake;
mod output_format;
mod presentation;
mod producer;
mod producer_cutoff;
mod project;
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

/// Serve and both offline activation commands resolve one configuration.
/// Cutoff authority arguments extend this parser without reinterpreting any
/// serve flag or value (including a value that looks like another flag).
fn load_serve_config(
    args: &[String],
    home: &Path,
    mut cutoff: Option<&mut activation::Arguments>,
) -> Result<ProviderConfig> {
    let mut config_path = None;
    let mut bind = None;
    let mut state = None;
    let mut rootfs = None;
    let mut eager = false;
    let mut index = 0;
    while index < args.len() {
        let value = || {
            args.get(index + 1).ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    "provider_arguments_invalid",
                    "serve argument requires a value",
                )
            })
        };
        match args[index].as_str() {
            "--config" => config_path = Some(PathBuf::from(value()?)),
            "--bind" => bind = Some(value()?.clone()),
            "--state" => state = Some(PathBuf::from(value()?)),
            "--rootfs" => rootfs = Some(PathBuf::from(value()?)),
            "--eager-host" => {
                eager = true;
                index += 1;
                continue;
            }
            _ => {
                let extra = cutoff.as_deref_mut().ok_or_else(|| {
                    crate::error::ProviderError::bad_request(
                        "provider_arguments_invalid",
                        "unknown serve argument",
                    )
                })?;
                index += extra.consume(&args[index..])?;
                continue;
            }
        }
        index += 2;
    }
    let mut cfg = ProviderConfig::load_or_default(config_path.as_deref(), home)?;
    if let Some(bind) = bind {
        cfg.server.bind = bind;
    }
    if let Some(state) = state {
        cfg.server.state_dir = Some(state);
    }
    if let Some(rootfs) = rootfs {
        cfg.host.rootfs = Some(rootfs);
    }
    if eager {
        cfg.host.eager_start = true;
    }
    cfg.validate()?;
    Ok(cfg)
}

fn print_help() {
    println!(
        "chatgpt-provider {} — ChatGPT Desktop Provider\n\n\
         Usage:\n\
         \x20 chatgpt-provider serve [--config <path>] [--bind 127.0.0.1:<port>] [--state <dir>] [--rootfs <dir>] [--eager-host]\n\
         \x20 chatgpt-provider status [--config <path>]\n\
         \x20 chatgpt-provider activation-check [same configuration arguments as serve]\n\
         \x20 chatgpt-provider activation-cutoff --mode prepare|inspect|restore --activation-fd <fd> --activation-id <hex> --producer-route <route> --expected-state-digest <hex> [same configuration arguments as serve]\n\
         \x20 chatgpt-provider provision-producer-cohort --config <path> --producer-route <route> --attest-unused-corpus <id> [--state <dir>]\n\
         \x20 chatgpt-provider adopt-producer-context --config <path> --producer-route <route> --attest-context-only <corpus-id> --thread-id <thread-id> [--ancestor-rollout <path>]... [--state <dir>]\n\
         \x20 chatgpt-provider print-codex-profile --producer-route <route> [--config <path>] [--state <dir>] [--bind 127.0.0.1:4319] [--model chatgpt-follow-latest] [--standalone]\n\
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
        std::process::exit(if err.code == "provider_arguments_invalid" {
            2
        } else {
            1
        });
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
        Some("provision-producer-cohort" | "adopt-producer-context") => {
            let home = user_home()?;
            let mut config_path = None;
            let mut state_dir = None;
            let mut route = None;
            let mut unused_corpus = None;
            let mut context_corpus = None;
            let mut context_thread = None;
            let mut ancestor_paths = Vec::new();
            let (pairs, remainder) = args[1..].as_chunks::<2>();
            for pair in pairs {
                match pair[0].as_str() {
                    "--config" if config_path.is_none() => {
                        config_path = Some(PathBuf::from(&pair[1]))
                    }
                    "--state" if state_dir.is_none() => state_dir = Some(PathBuf::from(&pair[1])),
                    "--producer-route" if route.is_none() => route = Some(pair[1].clone()),
                    "--attest-unused-corpus" if unused_corpus.is_none() => {
                        unused_corpus = Some(pair[1].clone())
                    }
                    "--attest-context-only" if context_corpus.is_none() => {
                        context_corpus = Some(pair[1].clone())
                    }
                    "--thread-id" if context_thread.is_none() => {
                        context_thread = Some(pair[1].clone())
                    }
                    "--ancestor-rollout" if ancestor_paths.len() < 64 => {
                        ancestor_paths.push(PathBuf::from(&pair[1]));
                    }
                    _ => {
                        return Err(crate::error::ProviderError::bad_request(
                            "producer_cohort_invalid",
                            "invalid or repeated provisioning argument",
                        ))
                    }
                }
            }
            if !remainder.is_empty() {
                return Err(crate::error::ProviderError::bad_request(
                    "producer_cohort_invalid",
                    "provisioning argument requires a value",
                ));
            }
            let mut cfg = ProviderConfig::load_or_default(config_path.as_deref(), &home)?;
            if let Some(state) = state_dir {
                cfg.server.state_dir = Some(state);
            }
            cfg.validate()?;
            let route = route.ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    "producer_cohort_invalid",
                    "explicit producer route required",
                )
            })?;
            let r = cfg.history.producer_routes.get(&route).ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    "producer_route_unavailable",
                    "configured producer route required",
                )
            })?;
            let importing = args[0] == "adopt-producer-context";
            if if importing {
                unused_corpus.is_some()
                    || context_corpus.is_none()
                    || context_corpus != r.corpus_id
                    || context_thread
                        .as_deref()
                        .is_none_or(|thread| !crate::producer::token(thread))
                    || r.persistent.is_none()
            } else {
                context_corpus.is_some()
                    || context_thread.is_some()
                    || !ancestor_paths.is_empty()
                    || unused_corpus.is_none()
                    || unused_corpus != r.corpus_id
            } {
                return Err(crate::error::ProviderError::bad_request(
                    "producer_cohort_invalid",
                    "explicit matching corpus attestation and the command's exact source identity required",
                ));
            }
            let authority = crate::producer::ProducerAuthority::from_route(&route, r);
            // The existing response map writer lock excludes the serving owner.
            // Context capture reads its exact configured owner and rollout;
            // neither operation opens AppHost or grants historical effects.
            crate::producer::ProducerCohort::capture(authority.clone())?;
            let state = cfg.response_state_dir(&home);
            config::ensure_private_dir(&state)?;
            let store =
                crate::session::ResponseThreadMap::open(&state)?.with_activation_lock(&home)?;
            let _permit = store.activation_permit()?;
            if importing {
                let frontier = r
                    .persistent
                    .as_ref()
                    .expect("validated persistent route")
                    .capture_context(
                        context_thread.as_deref().expect("validated thread"),
                        &ancestor_paths,
                    )?;
                store.adopt_producer_context(authority, frontier)?;
                println!(
                    "{}",
                    json!({"state":"ok","producer_route":route,"corpus_id":context_corpus,
                    "thread_id":context_thread,"context_only_durable":true,"historical_effects_admitted":false})
                );
            } else {
                store.provision_producer_cohort(authority)?;
                println!(
                    "{}",
                    json!({"state":"ok","producer_route":route,"corpus_id":unused_corpus,"producer_cohort_durable":true})
                );
            }
            Ok(())
        }
        Some("print-codex-profile") => {
            let home = user_home()?;
            let mut cfg_path: Option<PathBuf> = None;
            let mut state_override: Option<PathBuf> = None;
            let mut bind = "127.0.0.1:4319".to_owned();
            let mut model = crate::catalog::FOLLOW_LATEST.to_owned();
            let mut standalone = false;
            let mut producer_route = None::<String>;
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
                    "--producer-route" if i + 1 < args.len() => {
                        producer_route = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--standalone" => {
                        standalone = true;
                        i += 1;
                    }
                    other => {
                        eprintln!("chatgpt-provider: unknown flag '{other}'");
                        std::process::exit(2);
                    }
                }
            }
            let mut cfg = ProviderConfig::load_or_default(cfg_path.as_deref(), &home)?;
            if let Some(state) = state_override {
                cfg.server.state_dir = Some(state);
            }
            cfg.validate()?;
            let state_dir = cfg.state_dir(&home);
            let catalog_path = state_dir.join("model-catalog.json");
            let mut profile = format_codex_profile(&bind, &model, &catalog_path, standalone);
            let route = producer_route.ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    "producer_route_required",
                    "an explicitly configured and admitted producer route is required",
                )
            })?;
            let r = cfg.history.producer_routes.get(&route).ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    "producer_route_unavailable",
                    "configured producer route required",
                )
            })?;
            let env = r.credential_env.as_deref().ok_or_else(|| {
                crate::error::ProviderError::bad_request(
                    "producer_route_unavailable",
                    "profile route must use a configured environment credential",
                )
            })?;
            let authority = crate::producer::ProducerAuthority::from_route(&route, r);
            if !crate::session::ResponseThreadMap::profile_route_admitted(
                &cfg.response_state_dir(&home),
                &authority,
            )? {
                return Err(crate::error::ProviderError::unavailable(
                    "producer_cohort_unavailable",
                    "configured route has no admitted producer corpus",
                ));
            }
            profile = profile_with_route(profile, &route, env);
            print!("{profile}");
            Ok(())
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
        Some("serve" | "activation-check" | "activation-cutoff") => {
            let home = user_home()?;
            let mut cutoff = (args[0] == "activation-cutoff").then(activation::Arguments::default);
            let cfg = load_serve_config(&args[1..], &home, cutoff.as_mut())?;
            if let Some(arguments) = cutoff {
                println!("{}", activation::cutoff(&cfg, &home, arguments)?);
                return Ok(());
            }
            if args[0] == "activation-check" {
                println!("{}", activation::probe(&cfg, &home)?);
                return Ok(());
            }

            let state_dir = cfg.state_dir(&home);
            let catalog_path = state_dir.join("model-catalog.json");
            let parallel_tool_calls = false;
            if let Err(err) = crate::catalog::initialize_catalog(&catalog_path, parallel_tool_calls)
            {
                eprintln!(
                    "chatgpt-provider: warning: failed to initialize {}: {err}",
                    catalog_path.display()
                );
            }
            let (token_path, token) = load_or_create_control_token(&state_dir)?;
            let response_state = cfg.response_state_dir(&home);
            config::ensure_private_dir(&response_state)?;
            let threads = Arc::new(
                crate::responses::ResponseThreadMap::open(&response_state)?
                    .with_activation_lock(&home)?,
            );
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
                Arc::clone(&threads),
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
                match threads.activation_permit() {
                    Ok(_permit) => {
                        tokio::select! {
                            biased;
                            _ = &mut stopping => return driver.shutdown().await,
                            result = driver.restart_host() => { result?; }
                        }
                        if let Ok(st) = driver.status().await {
                            crate::catalog::sync_catalog_from_status(
                                Some(&catalog_path),
                                &st,
                                parallel_tool_calls,
                            );
                        }
                    }
                    Err(e)
                        if matches!(
                            e.code,
                            "provider_activation_in_progress" | "provider_activation_uncommitted"
                        ) =>
                    {
                        // Health is available while the supervisor owns the
                        // fence. Start the optional host only after release,
                        // via the same idempotent host owner as normal reads.
                        let driver = Arc::clone(&driver);
                        let threads = Arc::clone(&threads);
                        let catalog_path = catalog_path.clone();
                        tokio::spawn(async move {
                            loop {
                                match threads.activation_permit() {
                                    Ok(_permit) => {
                                        match driver.eager_status().await {
                                            Ok(st) => {
                                                crate::catalog::sync_catalog_from_status(Some(&catalog_path), &st, parallel_tool_calls);
                                            }
                                            Err(err) => eprintln!("chatgpt-provider: deferred eager host startup: {err}"),
                                        }
                                        break;
                                    }
                                    Err(err)
                                        if matches!(
                                            err.code,
                                            "provider_activation_in_progress"
                                                | "provider_activation_uncommitted"
                                        ) =>
                                    {
                                        tokio::time::sleep(Duration::from_millis(100)).await
                                    }
                                    Err(err) => {
                                        eprintln!(
                                            "chatgpt-provider: deferred eager host fence: {err}"
                                        );
                                        break;
                                    }
                                }
                            }
                        });
                    }
                    Err(e) => return Err(e),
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

fn format_codex_profile(bind: &str, model: &str, catalog_path: &Path, standalone: bool) -> String {
    let cat = serde_json::to_string(&catalog_path.display().to_string())
        .unwrap_or_else(|_| format!("\"{}\"", catalog_path.display()));
    if standalone {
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
    } else {
        format!(
            "# Opt-in Codex CLI profile (`codex -p chatgpt` in `~/.codex/config.toml`) — zero Wrapper coupling\n\
             # (Or pass `--standalone` to generate `~/.codex/chatgpt.config.toml`)\n\
             [profiles.chatgpt]\n\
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
}

fn profile_with_route(profile: String, route: &str, env: &str) -> String {
    let headers = format!("http_headers = {{ x-codex-producer-route = {} }}\nenv_http_headers = {{ x-codex-producer-token = {} }}\n\n",
        serde_json::to_string(route).expect("string"), serde_json::to_string(env).expect("string"));
    profile.replace(
        "[model_providers.chatgpt_desktop.capabilities]",
        &format!("{headers}[model_providers.chatgpt_desktop.capabilities]"),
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
    const FIXTURE_TOKEN: &str = "fixture-producer-secret-owned-tests-only";
    fn producer_history(mut history: config::HistoryConfig) -> config::HistoryConfig {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let dir =
            std::env::temp_dir().join(format!("producer-test-{}", config::random_hex(12).unwrap()));
        config::ensure_private_dir(&dir).unwrap();
        let file = dir.join("producer.token");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .unwrap()
            .write_all(FIXTURE_TOKEN.as_bytes())
            .unwrap();
        history.auto_project = false;
        history.producer_routes.insert(
            "fixture".into(),
            config::ProducerRouteConfig {
                credential_env: None,
                credential_file: Some(file),
                installation_id: Some("fixture-install".into()),
                scope: "fixture-scope".into(),
                corpus_id: Some("fixture-corpus".into()),
                clean_wire_only: true,
                allow_local_stock: false,
                admit_new_sessions: true,
                persistent: None,
                project_scope: None,
            },
        );
        history
    }
    fn producer_request(id: &str) -> axum::http::request::Builder {
        Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .header("content-type", "application/json")
            .header("x-codex-producer-route", "fixture")
            .header("x-codex-producer-token", FIXTURE_TOKEN)
            .header("x-codex-operation-id", id)
    }
    fn stock_meta(thread: &str, turn: &str, source: &str) -> Value {
        json!({"installation_id":"fixture-install","thread_id":thread,"session_id":thread,
            "turn_id":turn,"context_window_id":"window-1","request_kind":"turn","thread_source":source})
    }

    use std::time::Duration;
    use tower_like::oneshot;

    mod core_owner;
    use core_owner::CoreOwnerFixture;

    mod legacy_context;
    mod local_stock;
    mod native_projection;
    mod producer_lineage;
    mod structured_output;
    mod title_policy;

    struct MockDriver {
        last_rename: Mutex<Option<Value>>,
        last_send: Mutex<Option<Value>>,
        reply: Value,
        stream_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
        fixture_store: Mutex<Option<Arc<crate::session::ResponseThreadMap>>>,
        fixture_calls: std::sync::atomic::AtomicUsize,
        fixture_effects: std::sync::atomic::AtomicUsize,
        fixture_stops: std::sync::atomic::AtomicUsize,
        fixture_project_posts: std::sync::atomic::AtomicUsize,
        fixture_project_reads: std::sync::atomic::AtomicUsize,
    }

    impl MockDriver {
        fn inject_late(&self, stage: &str) {
            if self.reply["test_late"]["stage"] == stage {
                let store = self.fixture_store.lock().unwrap().clone().unwrap();
                let receipt = crate::session::NativeTurnReceipt::from_value(
                    &self.reply["test_late"]["receipt"],
                )
                .unwrap();
                let lane = receipt.lane_id.clone();
                let error = store
                    .record_native(receipt, self.reply["test_late"]["nonce"].as_str())
                    .unwrap_err();
                assert_eq!(error.code, "native_selection_receipt_conflict");
                assert!(store.native_lane_evidence(&lane).unwrap().conflicted);
                let disk: Value = serde_json::from_slice(
                    &std::fs::read(self.reply["test_late"]["state_path"].as_str().unwrap())
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(disk["native_conflicts"].as_array().unwrap().len(), 1);
                assert_eq!(disk["native_conflicts"][0]["lane_id"], lane);
            }
        }
        fn new(reply: Value) -> Arc<Self> {
            Arc::new(Self {
                last_rename: Mutex::new(None),
                last_send: Mutex::new(None),
                reply,
                stream_gate: Mutex::new(None),
                fixture_store: Mutex::new(None),
                fixture_calls: Default::default(),
                fixture_effects: Default::default(),
                fixture_stops: Default::default(),
                fixture_project_posts: Default::default(),
                fixture_project_reads: Default::default(),
            })
        }
    }

    impl DriverBackend for MockDriver {
        fn attach_test_store(&self, store: Arc<crate::session::ResponseThreadMap>) {
            *self.fixture_store.lock().unwrap() = Some(store);
        }
        fn host_running(&self) -> BoxFuture<'_, bool> {
            Box::pin(async { true })
        }
        fn status(&self) -> BoxFuture<'_, Result<Value>> {
            self.inject_late("after_plan");
            Box::pin(async {
                Ok(
                    json!({"state":"ok","auth_state":"authenticated","host_running":true,"pinned_send":true,"account":{"account_id":"acct-1","id":"user-1"}}),
                )
            })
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
            Box::pin(async move {
                *self.last_rename.lock().unwrap() = Some(p.clone());
                Ok(
                    json!({"state":"ok","chat_id":p["chat_id"],"title":p["title"],
                    "identity_verified":true,"title_verified":true,"title_attempt_id":p["title_attempt_id"],"title_nonce":p["title_nonce"],"title_effect_settled":true,
                    "account_id":p["expected_account_id"],"user_id":p["expected_user_id"],
                    "gizmo_id":p["expected_project_id"]}),
                )
            })
        }
        fn list_projects(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move {
                Ok(
                    json!({"state":"ok","projects":[{"id":"p1","name":"Work"}],"next_cursor":null,"identity_verified":true,"account_id":p["expected_account_id"],"user_id":p["expected_user_id"]}),
                )
            })
        }
        fn read_project(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            let fail = self.reply["test_fail_project_read"] == true
                && self
                    .fixture_project_reads
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    == 0;
            Box::pin(async move {
                if fail {
                    return Err(crate::error::ProviderError::unavailable(
                        "fixture_project_read",
                        "fixture read refusal",
                    ));
                }
                Ok(
                    json!({"state":"ok","project_id":p["project_id"],"name":if p["project_id"]=="p2" {"New"} else {"Work"},"chats":[],"identity_verified":true,"account_id":p["expected_account_id"],"user_id":p["expected_user_id"]}),
                )
            })
        }
        fn create_project(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            self.fixture_project_posts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                if p["name"] == "Lost" {
                    return Ok(
                        json!({"state":"assigned","account_id":p["expected_account_id"],"user_id":p["expected_user_id"]}),
                    );
                }
                Ok(
                    json!({"state":"assigned","project_id":"p2","name":p["name"],"account_id":p["expected_account_id"],"user_id":p["expected_user_id"]}),
                )
            })
        }
        fn send_message(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            *self.last_send.lock().unwrap() = Some(p.clone());
            let mut r = self.reply.clone();
            let n = self
                .fixture_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let store = self.fixture_store.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(store) = store.filter(|_| p["strict_project"] == true) {
                    use crate::session::{
                        NativeAdmission, NativePrepared, NativeRejection, NativeTurnReceipt,
                    };
                    let str_field = |k: &str| p[k].as_str().map(str::to_owned);
                    let lane = str_field("lane_id").unwrap();
                    let nonce = config::random_hex(16).unwrap();
                    let project = str_field("project_id");
                    let selection = json!({"scope":"wire_only","picker_verified":false,"account_id":"acct-1","user_id":"user-1",
                        "project_id":project,"catalog_scope":if project.is_some(){"gizmo"}else{"chat"},
                        "model":r["test_wire_model"].as_str().unwrap_or("gpt-6-2"),
                        "thinking_effort":r["test_wire_effort"].as_str().unwrap_or("high")});
                    let admission = NativeAdmission {
                        lane_id: lane.clone(),
                        nonce: nonce.clone(),
                        chat_id: str_field("chat_id"),
                        source_chat: None,
                        expected_account_id: str_field("expected_account_id"),
                        expected_user_id: str_field("expected_user_id"),
                        expected_project_id: project,
                        strict_project: true,
                        response_key: str_field("response_key"),
                        response_input: serde_json::from_value(p["response_input"].clone())
                            .unwrap(),
                        temporary: p["temporary"] == true,
                        prepared: None,
                        stop_confirmed: false,
                    };
                    store.reserve_native(admission.clone())?;
                    if let Some(rejected) = r.get("test_reject") {
                        store.reject_native(
                            NativeRejection::from_value(&admission, rejected).unwrap(),
                        )?;
                        return Ok(rejected.clone());
                    }
                    if r["test_reject_first"] == true && n == 1 {
                        let rejected = json!({"state":"error","error":"native_preparation_unconfirmed","pre_dispatch":true});
                        store.reject_native(
                            NativeRejection::from_value(&admission, &rejected).unwrap(),
                        )?;
                        return Ok(rejected);
                    }
                    if r["state"] != "settled" {
                        return Ok(r);
                    }
                    let candidate = &p["native_candidate"];
                    let prepared = NativePrepared::from_value(
                        &json!({"parent_id":candidate["parent_message_id"],
                        "inputs":candidate["messages"],"selection":selection}),
                    )
                    .unwrap();
                    self.inject_late("before_prepare");
                    store.prepare_native(&lane, &nonce, prepared.clone())?;
                    if let Some(rejected) = r.get("test_reject_after_prepare") {
                        store.reject_native(
                            NativeRejection::from_value(&admission, rejected).unwrap(),
                        )?;
                        return Ok(rejected.clone());
                    }
                    if r["test_unknown"] == true {
                        return Err(crate::error::ProviderError::unavailable(
                            "fixture_unknown",
                            "lost native stream",
                        ));
                    }
                    self.inject_late("before_ack");
                    store.confirm_native_preparation(&lane, &nonce)?;
                    self.fixture_effects
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if p["temporary"] == true {
                        store.release_temporary(crate::session::NativeTemporaryCompletion {
                            lane_id: lane.clone(),
                            nonce: nonce.clone(),
                            chat_id: admission.chat_id.clone(),
                            prepared,
                        })?;
                        if r["test_lose_projection"] == true {
                            return Err(crate::error::ProviderError::unavailable(
                                "fixture_lost_projection",
                                "temporary receipt durable",
                            ));
                        }
                        return Ok(r);
                    }
                    let head = r["remote_head"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("fixture-head-{n}"));
                    let chat = str_field("chat_id")
                        .or_else(|| r["chat_id"].as_str().map(str::to_owned))
                        .unwrap_or_else(|| "fixture-chat".into());
                    let receipt=NativeTurnReceipt::from_value(&json!({"state":"settled","selection_settled":true,"generating":false,
                        "lane_id":lane,"chat_id":chat,"remote_head":head,"message_id":head,"selection":selection})).unwrap();
                    if r["test_terminal"] == "failed" || r["test_terminal"] == "stopped" {
                        let mut receipt = receipt;
                        receipt.outcome = if r["test_terminal"] == "failed" {
                            crate::session::NativeOutcome::Failed
                        } else {
                            store.observe_native_identity(&lane, &nonce, Some(&chat), true)?;
                            crate::session::NativeOutcome::Stopped
                        };
                        receipt.message_id = None;
                        store.reconcile_native(receipt, Some(&nonce))?;
                        return Err(crate::error::ProviderError::unavailable(
                            "fixture_terminal",
                            "terminal native fact durable",
                        ));
                    }
                    store.record_native(receipt, Some(&nonce))?;
                    if r["test_lose_projection"] == true {
                        return Err(crate::error::ProviderError::unavailable(
                            "fixture_lost_projection",
                            "native receipt durable",
                        ));
                    }
                    r["chat_id"] = json!(chat);
                    r["account_id"] = json!("acct-1");
                    r["remote_head"] = json!(head);
                    r["message_id"] = json!(head);
                    r["selection_durable"] = json!(true);
                    if r["test_wire_model"].is_string() {
                        r["selection"] = selection.clone();
                    }
                    if p["response_key"] == "session:fixture-thread" {
                        r["assistant_text"] = json!(match n {
                            1 => "A answer",
                            2 => "B answer",
                            3 => "K summary",
                            _ => "C answer",
                        });
                    }
                }
                Ok(r)
            })
        }
        fn stream_message(
            &self,
            p: Value,
            tx: crate::cdp::LaneSender,
        ) -> BoxFuture<'_, Result<Value>> {
            use crate::cdp::{StreamEvent, StreamItemKind};
            let result = self.send_message(p);
            let gate = self.stream_gate.lock().unwrap().clone();
            Box::pin(async move {
                let reply = result.await?;
                if let Some(snapshots) = reply["test_snapshots"].as_array() {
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
                            if kind_str == "tool_call" {
                                StreamEvent::ToolCall {
                                    id: snapshot["call_id"]
                                        .as_str()
                                        .unwrap_or("call_mock")
                                        .to_owned(),
                                    name: snapshot["name"].as_str().unwrap_or("tool").to_owned(),
                                    namespace: snapshot
                                        .get("namespace")
                                        .and_then(Value::as_str)
                                        .map(ToOwned::to_owned),
                                    arguments: snapshot["arguments"]
                                        .as_str()
                                        .unwrap_or("{}")
                                        .to_owned(),
                                    native_message_id: snapshot["native_message_id"]
                                        .as_str()
                                        .map(str::to_owned),
                                    native_recipient: snapshot["native_recipient"]
                                        .as_str()
                                        .map(str::to_owned),
                                }
                            } else {
                                let item_kind = match kind_str {
                                    "reasoning" | "reasoning_summary" => {
                                        StreamItemKind::ReasoningSummary
                                    }
                                    "commentary" => StreamItemKind::Commentary,
                                    _ => StreamItemKind::Answer,
                                };
                                StreamEvent::ItemUpsert {
                                    item_id,
                                    item_kind,
                                    text,
                                    committed,
                                    streamable: snapshot["streamable"].as_bool().unwrap_or(false),
                                }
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
                if let Some(gate) = gate {
                    gate.notified().await;
                }
                Ok(reply)
            })
        }

        fn observe_chat(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            Box::pin(async move {
                Ok(json!({"state":"settled","chat_id":p["chat_id"],"generating":false}))
            })
        }
        fn stop_generation(&self, p: Value) -> BoxFuture<'_, Result<Value>> {
            self.fixture_stops
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
            let body_bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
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
            let _ = srv.await;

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
    async fn single_selection_send_fences_legacy_protocol_before_driver() {
        let driver = MockDriver::new(json!({"state":"settled","chat_id":"fixture-chat"}));
        let router = build_router(
            driver.clone(),
            Default::default(),
            Default::default(),
            "fixture-token".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let request = |path: &str, media: &str, body: Value| {
            Request::builder()
                .method("POST")
                .uri(path)
                .header("authorization", "Bearer fixture-token")
                .header("content-type", media)
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let media = "application/vnd.codex.selection-v1";
        let body = json!({"prompt":"fixture","lane_id":"fixture-lane",
            "expected_account_id":"fixture-account","project_id":null,
            "model":"gpt-6-2-thinking","reasoning_effort":"max","orch_wake":true,"strict_project":true});
        let old = oneshot(
            router.clone(),
            request("/control/send", "application/json", body.clone()),
        )
        .await;
        assert_eq!(old.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert!(driver.last_send.lock().unwrap().is_none());
        let retired = oneshot(
            router.clone(),
            request("/control/send/managed", media, body.clone()),
        )
        .await;
        assert_eq!(retired.status(), StatusCode::NOT_FOUND);
        let legacy = axum::Router::new().route(
            "/control/send",
            axum::routing::post(|_: axum::Json<Value>| async { StatusCode::IM_A_TEAPOT }),
        );
        assert_eq!(
            oneshot(
                legacy.clone(),
                request("/control/send", "application/json", body.clone())
            )
            .await
            .status(),
            StatusCode::IM_A_TEAPOT
        );
        assert_eq!(
            oneshot(legacy, request("/control/send", media, body.clone()))
                .await
                .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        let no_pin = oneshot(
            router.clone(),
            request(
                "/control/send",
                media,
                json!({"prompt":"fixture","lane_id":"fixture-lane","strict_project":true}),
            ),
        )
        .await;
        assert_eq!(no_pin.status(), StatusCode::BAD_REQUEST);
        assert!(driver.last_send.lock().unwrap().is_none());
        let v2 = "application/vnd.codex.selection-v2";
        let mut pinned = body.clone();
        pinned["expected_user_id"] = json!("fixture-user");
        for (version, value) in [
            (media, pinned.clone()),
            (v2, body.clone()),
            (
                v2,
                json!({"prompt":"fixture","lane_id":"fixture-lane","expected_user_id":"fixture-user","strict_project":true,"project_id":null}),
            ),
        ] {
            assert_eq!(
                oneshot(router.clone(), request("/control/send", version, value))
                    .await
                    .status(),
                StatusCode::BAD_REQUEST
            );
            assert!(driver.last_send.lock().unwrap().is_none());
        }
        let pinned_sent = oneshot(router.clone(), request("/control/send", v2, pinned)).await;
        assert_eq!(pinned_sent.status(), StatusCode::OK);
        assert_eq!(
            driver.last_send.lock().unwrap().as_ref().unwrap()["expected_user_id"],
            "fixture-user"
        );
        let sent = oneshot(router.clone(), request("/control/send", media, body)).await;
        assert_eq!(sent.status(), StatusCode::OK);
        let params = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(params["strict_project"], true);
        assert_eq!(params["orch_wake"], true);
        assert_eq!(params["model"], "gpt-6-2-thinking");
        assert_eq!(params["reasoning_effort"], "max");
        assert_eq!(params["expected_account_id"], "fixture-account");
        let independent=oneshot(router,request("/control/send",media,json!({"prompt":"fixture","lane_id":"fixture-other","reasoning_effort":"future-power"}))).await;
        assert_eq!(independent.status(), StatusCode::OK);
        let params = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(params["orch_wake"], false);
        assert_eq!(params["strict_project"], false);
        assert!(params["model"].is_null());
        assert_eq!(params["reasoning_effort"], "future-power");
    }

    #[tokio::test]
    async fn title_protocol_fences_legacy_and_requires_exact_scope_before_driver() {
        let driver = MockDriver::new(json!({}));
        let router = build_router(
            driver.clone(),
            Default::default(),
            Default::default(),
            "fixture-token".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let path = "/control/chats/fixture-chat/rename";
        let request = |media: &str, body: Value| {
            Request::builder()
                .method("POST")
                .uri(path)
                .header("authorization", "Bearer fixture-token")
                .header("content-type", media)
                .body(Body::from(body.to_string()))
                .unwrap()
        };
        let media = "application/vnd.codex.title-v2";
        let scoped = json!({"title":"[W1] fixture","title_attempt_id":"a".repeat(64),"phase":"prepare","strict_project":true,
            "expected_account_id":"fixture-account","expected_user_id":"fixture-user",
            "expected_project_id":null});
        assert_eq!(
            oneshot(router.clone(), request("application/json", scoped.clone()))
                .await
                .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        assert_eq!(
            oneshot(
                router.clone(),
                request("application/vnd.codex.title-v1", scoped.clone())
            )
            .await
            .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        let legacy = axum::Router::new().route(
            path,
            axum::routing::post(|_: axum::Json<Value>| async { StatusCode::IM_A_TEAPOT }),
        );
        assert_eq!(
            oneshot(legacy, request(media, scoped.clone()))
                .await
                .status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        for missing in [
            "expected_user_id",
            "expected_account_id",
            "expected_project_id",
        ] {
            let mut bad = scoped.clone();
            bad.as_object_mut().unwrap().remove(missing);
            assert_eq!(
                oneshot(router.clone(), request(media, bad)).await.status(),
                StatusCode::BAD_REQUEST
            );
            assert!(driver.last_rename.lock().unwrap().is_none());
        }
        let r = oneshot(router.clone(), request(media, scoped)).await;
        assert_eq!(r.status(), StatusCode::OK);
        let prepared: Value =
            serde_json::from_slice(&to_bytes(r.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(prepared["state"], "prepared");
        assert!(driver.last_rename.lock().unwrap().is_none());
        let execute = json!({"phase":"execute","title_attempt_id":prepared["title_attempt_id"],"title_nonce":prepared["title_nonce"]});
        let r = oneshot(router.clone(), request(media, execute.clone())).await;
        assert_eq!(r.status(), StatusCode::OK);
        let receipt: Value =
            serde_json::from_slice(&to_bytes(r.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(receipt["title_receipt_durable"], true);
        assert_eq!(receipt["title_verified"], true);
        let args = driver.last_rename.lock().unwrap().clone().unwrap();
        assert_eq!(args["expected_project_id"], Value::Null);
        assert_eq!(args["strict_project"], true);
        assert_eq!(args["expected_account_id"], "fixture-account");
        *driver.last_rename.lock().unwrap() = None;
        let replay = oneshot(router.clone(), request(media, execute.clone())).await;
        let recovered: Value =
            serde_json::from_slice(&to_bytes(replay.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(receipt, recovered);
        assert!(driver.last_rename.lock().unwrap().is_none());
        let mut observe = execute;
        observe["phase"] = json!("observe");
        let observed = oneshot(router, request(media, observe)).await;
        let same: Value =
            serde_json::from_slice(&to_bytes(observed.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(receipt, same);
        assert!(driver.last_rename.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn responses_sse_emits_monotonic_events_and_in_app_tool_callbacks() {
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-sse-tool",
            "remote_head": "head-sse-tool",
            "assistant_text": "Checking files",
            "tool_calls": [{
                "id": "call_shell_1",
                "name": "exec_command",
                "arguments": "{\"cmd\":\"pwd\"}"
            }]
        }));
        let router = build_router(
            driver.clone(),
            config::ModelConfig::default(),
            producer_history(config::HistoryConfig::default()),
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
            producer_request("sse-1")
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

        // Verify MCP single-turn dispatch omits local_function_signatures and appends MCP bridge guidance.
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert!(sent.get("local_function_signatures").is_none());
        let msgs = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "developer");
        assert_eq!(msgs[1]["one_turn"], true);
        let dev = msgs[1]["parts"][0].as_str().unwrap();
        assert!(dev.contains("Be concise"));
        assert!(dev.contains("[Termux MCP Single-Turn Execution Mode]"));
    }

    #[test]
    fn config_rejects_non_loopback_bind_address() {
        let mut cfg = ProviderConfig::default();
        cfg.server.bind = "0.0.0.0:4319".to_owned();
        assert!(cfg.validate().is_err());
    }

    async fn original_fixture_call(
        router: axum::Router,
        route: &str,
        id: &str,
        body: Value,
        retry: bool,
        meta: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .header("content-type", "application/json")
            .header("x-codex-producer-route", route)
            .header("x-codex-producer-token", FIXTURE_TOKEN)
            .header("x-codex-operation-id", id);
        if retry {
            request = request.header("x-codex-original-retry", "true");
        }
        if let Some(meta) = meta {
            request = request.header("x-codex-turn-metadata", meta.to_string());
        }
        let response = oneshot(router, request.body(Body::from(body.to_string())).unwrap()).await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1_048_576).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn original_fixture_router(
        store: Arc<crate::session::ResponseThreadMap>,
        driver: Arc<MockDriver>,
        history: config::HistoryConfig,
    ) -> axum::Router {
        build_router_with_threads(
            driver,
            Default::default(),
            history,
            config::McpConfig {
                bridge_guidance: false,
                ..Default::default()
            },
            "fixture-control-token".into(),
            Arc::new(RwLock::new(None)),
            store,
            None,
            crate::stream::SSE_IDLE,
        )
    }

    async fn await_fixture_store_drop(store: std::sync::Weak<crate::session::ResponseThreadMap>) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while store.strong_count() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("fixture writer still alive after HTTP completion");
    }

    #[tokio::test]
    async fn original_terminal_restart_and_uncertain_effect_are_distinct() {
        use std::sync::atomic::Ordering;
        for (fixture, error, utility) in [
            (
                json!({"test_lose_projection":true}),
                "original_output_unavailable",
                false,
            ),
            (
                json!({"test_lose_projection":true}),
                "original_output_unavailable",
                true,
            ),
            (
                json!({"test_terminal":"failed"}),
                "original_native_failed",
                false,
            ),
            (
                json!({"test_terminal":"stopped"}),
                "original_native_stopped",
                false,
            ),
            (
                json!({"test_unknown":true}),
                "native_reconciliation_required",
                false,
            ),
        ] {
            let root =
                std::env::temp_dir().join(format!("original-{}", config::random_hex(8).unwrap()));
            config::ensure_private_dir(&root).unwrap();
            let history = producer_history(Default::default());
            let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
            store
                .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                    "fixture",
                    &history.producer_routes["fixture"],
                ))
                .unwrap();
            let mut reply = fixture;
            reply["state"] = json!("settled");
            reply["assistant_text"] = json!("fixture answer");
            let driver = MockDriver::new(reply);
            let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
            let mut body = json!({"input":"fixture input","stream":false});
            let meta = utility.then(|| {
                let metadata = json!({"request_kind":"memory","thread_source":"memory_consolidation",
                    "turn_id":"temp-turn","root_turn_id":"temp-turn"});
                body["client_metadata"] = json!({"thread_id":"temp-thread","session_id":"temp-thread",
                    "turn_id":"temp-turn","root_turn_id":"temp-turn",
                    "x-codex-installation-id":"fixture-install","x-codex-window-id":"temp-thread:0",
                    "x-codex-turn-metadata":metadata.to_string()});
                metadata
            });
            let (status, result) = original_fixture_call(
                router.clone(),
                "fixture",
                "original",
                body.clone(),
                false,
                meta.clone(),
            )
            .await;
            assert!(!status.is_success(), "{result}");
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            let before: Value =
                serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
                    .unwrap();
            let original = &before["originals"][0];
            let response_id = original["response_id"].clone();
            let lane = original["lane_id"].clone();
            assert_eq!(lane, sent["lane_id"]);
            let old_store = Arc::downgrade(&store);
            drop(router);
            drop(driver);
            drop(store);
            await_fixture_store_drop(old_store).await;
            let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
            let driver =
                MockDriver::new(json!({"state":"settled","assistant_text":"must not send"}));
            let router = original_fixture_router(store.clone(), driver.clone(), history);
            for retry in [false, true] {
                let (status, result) = original_fixture_call(
                    router.clone(),
                    "fixture",
                    "original",
                    body.clone(),
                    retry,
                    meta.clone(),
                )
                .await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{result}");
                assert_eq!(result["error"], error, "{result}");
                assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
            }
            let after: Value =
                serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
                    .unwrap();
            assert_eq!(after["originals"][0]["response_id"], response_id);
            assert_eq!(after["originals"][0]["lane_id"], lane);
            if error == "native_reconciliation_required" {
                assert!(after["originals"][0]["result"].is_null());
                assert_eq!(after["native_admissions"].as_array().unwrap().len(), 1);
            } else {
                assert!(after["originals"][0]["result"].is_object());
                assert_eq!(after["native_admissions"].as_array().unwrap().len(), 0);
                assert_eq!(
                    after["originals"][0]["attempts"].as_array().unwrap().len(),
                    1
                );
                if utility {
                    assert!(after["entries"].as_array().unwrap().is_empty());
                    assert!(after["originals"][0]["temporary_completed"].is_string());
                } else {
                    let entry = store
                        .get(original["request"]["thread_key"].as_str().unwrap())
                        .unwrap();
                    assert!(entry.native.unwrap().output_unavailable);
                }
            }
            let old_store = Arc::downgrade(&store);
            drop(router);
            drop(driver);
            drop(store);
            await_fixture_store_drop(old_store).await;
            let reopened = crate::session::ResponseThreadMap::open(&root).unwrap();
            drop(reopened);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[tokio::test]
    async fn explicit_original_retry_retains_rejected_attempt_and_frozen_ids() {
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!("retry-{}", config::random_hex(8).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let history = producer_history(Default::default());
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        store
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture",
                &history.producer_routes["fixture"],
            ))
            .unwrap();
        let driver = MockDriver::new(
            json!({"state":"settled","assistant_text":"fixture","test_reject_first":true}),
        );
        let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
        let body = json!({"input":"identical","stream":false});
        let (status, _) = original_fixture_call(
            router.clone(),
            "fixture",
            "stable",
            body.clone(),
            false,
            None,
        )
        .await;
        assert!(!status.is_success());
        let first = driver.last_send.lock().unwrap().clone().unwrap();
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "stable",
            body.clone(),
            false,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(result["error"], "original_native_rejected");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        let before: Value =
            serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
                .unwrap();
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "stable",
            json!({"input":"changed","stream":false}),
            true,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        let (status, result) = original_fixture_call(
            router.clone(), "fixture", "stable",
            json!({"input":"identical","stream":false,"model":"gpt-6-2-thinking","reasoning":{"effort":"standard"}}),
            true, None,
        ).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "stable",
            body.clone(),
            true,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let second = driver.last_send.lock().unwrap().clone().unwrap();
        assert_ne!(first["lane_id"], second["lane_id"]);
        assert_eq!(first["native_candidate"], second["native_candidate"]);
        assert_eq!(result["id"], before["originals"][0]["response_id"]);
        let after: Value =
            serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
                .unwrap();
        assert_eq!(after["originals"].as_array().unwrap().len(), 1);
        assert_eq!(
            after["originals"][0]["attempts"].as_array().unwrap().len(),
            2
        );
        assert_eq!(
            after["originals"][0]["attempts"][0]["lane_id"],
            first["lane_id"]
        );
        assert_eq!(after["native_rejections"], before["native_rejections"]);
        let old_store = Arc::downgrade(&store);
        drop(router);
        drop(driver);
        drop(store);
        await_fixture_store_drop(old_store).await;
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        let driver = MockDriver::new(json!({"state":"settled"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history);
        let (status, replay) =
            original_fixture_call(router.clone(), "fixture", "stable", body, false, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(replay, result);
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
        let old_store = Arc::downgrade(&store);
        drop(router);
        drop(driver);
        drop(store);
        await_fixture_store_drop(old_store).await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn original_pre_native_project_phase_resumes_exact_assigned_id() {
        use std::sync::atomic::Ordering;
        for create in [false, true] {
            let root =
                std::env::temp_dir().join(format!("phase-{}", config::random_hex(8).unwrap()));
            config::ensure_private_dir(&root).unwrap();
            let mut history = producer_history(Default::default());
            history
                .producer_routes
                .get_mut("fixture")
                .unwrap()
                .project_scope = Some(if create {
                crate::producer::ProjectScope::AuthorizedCreate { name: "New".into() }
            } else {
                crate::producer::ProjectScope::Existing {
                    project_id: "p1".into(),
                }
            });
            let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
            store
                .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                    "fixture",
                    &history.producer_routes["fixture"],
                ))
                .unwrap();
            let driver = MockDriver::new(
                json!({"state":"settled","assistant_text":"fixture","test_fail_project_read":true}),
            );
            let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
            let body = json!({"input":"exact original","stream":false});
            let (status, result) = original_fixture_call(
                router.clone(),
                "fixture",
                "phase-id",
                body.clone(),
                false,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{result}");
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
            assert_eq!(
                driver.fixture_project_posts.load(Ordering::SeqCst),
                usize::from(create)
            );
            let before: Value =
                serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
                    .unwrap();
            assert!(before["originals"][0]["result"].is_null());
            assert!(before["native_admissions"].as_array().unwrap().is_empty());
            if create {
                assert_eq!(before["project_creates"][0]["assigned_id"], "p2");
                assert_eq!(before["project_creates"][0]["verified"], false);
            }
            let old_store = Arc::downgrade(&store);
            drop(router);
            drop(driver);
            drop(store);
            await_fixture_store_drop(old_store).await;
            let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
            let driver = MockDriver::new(json!({"state":"settled","assistant_text":"fixture"}));
            let router = original_fixture_router(store.clone(), driver.clone(), history);
            let (status, result) =
                original_fixture_call(router.clone(), "fixture", "phase-id", body, false, None)
                    .await;
            assert_eq!(status, StatusCode::OK, "{result}");
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
            assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert_eq!(sent["lane_id"], before["originals"][0]["lane_id"]);
            assert_eq!(result["id"], before["originals"][0]["response_id"]);
            assert_eq!(
                sent["native_candidate"]["parent_message_id"],
                before["originals"][0]["intent"]["parent"]
            );
            for (message, frozen) in sent["native_candidate"]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .zip(
                    before["originals"][0]["intent"]["candidate_inputs"]
                        .as_array()
                        .unwrap(),
                )
            {
                assert_eq!(message["id"], frozen["id"]);
                assert_eq!(message["role"], frozen["role"]);
            }
            let old_store = Arc::downgrade(&store);
            drop(router);
            drop(driver);
            drop(store);
            await_fixture_store_drop(old_store).await;
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    #[tokio::test]
    async fn explicit_sqlite_route_rejects_before_index_or_native_effect() {
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!("index-{}", config::random_hex(8).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let index = root.join("state_5.sqlite");
        // Reproduce the actual closed-WAL state: opening it with SQLite's
        // mode=ro used to create an empty WAL before reporting unavailability.
        let create_index = r#"
import sqlite3,sys
db=sqlite3.connect(sys.argv[1])
db.execute('PRAGMA journal_mode=WAL')
db.execute('CREATE TABLE threads(id TEXT PRIMARY KEY,rollout_path TEXT NOT NULL,model_provider TEXT NOT NULL)')
db.execute('INSERT INTO threads VALUES(?,?,?)', ('index-thread',sys.argv[2],'fixture-provider'))
db.commit()
db.close()
"#;
        assert!(std::process::Command::new("python3")
            .args(["-c", create_index])
            .arg(&index)
            .arg(root.join("source.jsonl"))
            .status()
            .unwrap()
            .success());
        assert!(!root.join("state_5.sqlite-wal").exists());
        assert!(!root.join("state_5.sqlite-shm").exists());
        let before = std::fs::read(&index).unwrap();
        let before_metadata = std::fs::metadata(&index).unwrap();
        let mut history = producer_history(Default::default());
        let route = history.producer_routes.get_mut("fixture").unwrap();
        route.clean_wire_only = false;
        route.persistent = Some(crate::producer::PersistentRoute {
            owner: None,
            sqlite_index: Some(index.clone()),
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        });
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        store
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture", route,
            ))
            .unwrap();
        let driver = MockDriver::new(json!({"state":"settled"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history);
        let (status,result)=original_fixture_call(router.clone(),"fixture","ignored",
            json!({"input":[{"type":"message","id":"a","role":"user","content":[{"type":"input_text","text":"fixture"}]}],"stream":false}),
            false,Some(stock_meta("index-thread","index-turn","user"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
        assert_eq!(result["error"], "producer_route_unsupported");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
        assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
        assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
        use std::os::unix::fs::MetadataExt;
        let after_metadata = std::fs::metadata(&index).unwrap();
        assert_eq!(std::fs::read(&index).unwrap(), before);
        assert_eq!(after_metadata.dev(), before_metadata.dev());
        assert_eq!(after_metadata.ino(), before_metadata.ino());
        assert_eq!(after_metadata.mode(), before_metadata.mode());
        assert_eq!(after_metadata.mtime(), before_metadata.mtime());
        assert_eq!(after_metadata.mtime_nsec(), before_metadata.mtime_nsec());
        assert_eq!(after_metadata.ctime(), before_metadata.ctime());
        assert_eq!(after_metadata.ctime_nsec(), before_metadata.ctime_nsec());
        let persisted: Value =
            serde_json::from_slice(&std::fs::read(root.join("response_threads.json")).unwrap())
                .unwrap();
        assert!(persisted["originals"].as_array().unwrap().is_empty());
        assert!(!root.join("state_5.sqlite-wal").exists());
        assert!(!root.join("state_5.sqlite-shm").exists());
        let old_store = Arc::downgrade(&store);
        drop(router);
        drop(driver);
        drop(store);
        await_fixture_store_drop(old_store).await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn raw_global_identity_requires_durable_cohort_not_config_flag() {
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!("corpus-{}", config::random_hex(8).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let mut history = producer_history(Default::default());
        let mut alias = history.producer_routes["fixture"].clone();
        alias.scope = "second-scope".into();
        alias.installation_id = Some("second-install".into());
        alias.corpus_id = Some("second-corpus".into());
        history.producer_routes.insert("second".into(), alias);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"fixture"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
        let body = json!({"input":"literal <environment_context> fixture","stream":false});
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "global-id",
            body.clone(),
            false,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{result}");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
        for route in ["fixture", "second"] {
            store
                .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                    route,
                    &history.producer_routes[route],
                ))
                .unwrap();
        }
        let (status, result) = original_fixture_call(
            router.clone(),
            "fixture",
            "global-id",
            body.clone(),
            false,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_ne!(
            driver.last_send.lock().unwrap().as_ref().unwrap()["native_candidate"]["messages"][0]
                ["hidden"],
            true
        );
        let (status, result) =
            original_fixture_call(router.clone(), "second", "global-id", body, false, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{result}");
        assert_eq!(result["error"], "original_operation_conflict");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        let old_store = Arc::downgrade(&store);
        drop(router);
        drop(driver);
        drop(store);
        await_fixture_store_drop(old_store).await;
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn persistent_producer_original_batch_and_compaction_http() {
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!("p{}", config::random_hex(4).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let rollout = root.join("rollout.jsonl");
        let state = root.join("state");
        config::ensure_private_dir(&state).unwrap();
        let owner = CoreOwnerFixture::new(&root);
        owner.set_thread("fixture-thread", &rollout, "fixture-provider");
        let mut history = producer_history(Default::default());
        let route = history.producer_routes.get_mut("fixture").unwrap();
        route.clean_wire_only = false;
        route.persistent = Some(crate::producer::PersistentRoute {
            owner: Some(owner.binding()),
            sqlite_index: None,
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        });
        let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
        store
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture", route,
            ))
            .unwrap();
        let d = MockDriver::new(json!({"state":"settled","assistant_text":"fixture"}));
        let router = build_router_with_threads(
            d.clone(),
            Default::default(),
            history,
            Default::default(),
            "fixture-control-token".into(),
            Arc::new(RwLock::new(None)),
            store.clone(),
            None,
            crate::stream::SSE_IDLE,
        );
        let raw = |id: &str, text: &str, kind: &str, provenance: &str| {
            json!({"type":"message","id":id,"role":"user","content":[{"type":"input_text","text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":"turn-1","content_item_kinds":[kind],"content_item_metadata":[{"provenance":{"type":provenance}}]}})
        };
        let wire = |v: &Value| {
            let mut w = v.clone();
            w.as_object_mut()
                .unwrap()
                .remove("internal_chat_message_metadata_passthrough");
            w
        };
        let base = json!({"type":"message","id":"base","role":"developer","content":[{"type":"input_text","text":"base"}]});
        let env = raw(
            "env",
            "environment",
            "environments.environment_context",
            "harness",
        );
        let a = raw("a", "<environment_context> literal A", "user.text", "user");
        let b = raw("b", "B", "user.text", "user");
        let c = raw("c", "C", "user.text", "user");
        let mut rows = vec![
            json!({"type":"session_meta","payload":{"id":"fixture-thread","session_id":"fixture-thread","model_provider":"fixture-provider","context_window":{"window_id":"window-1"}}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}),
            json!({"type":"turn_context","payload":{"turn_id":"turn-1","cwd":root}}),
            json!({"type":"response_item","payload":env}),
            json!({"type":"response_item","payload":a}),
        ];
        let write = |rows: &[Value]| {
            std::fs::write(
                &rollout,
                rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
            )
            .unwrap()
        };
        write(&rows);
        let meta = stock_meta("fixture-thread", "turn-1", "user");
        let body = |input: Vec<Value>| json!({"stream":false,"model":"gpt-6-2","input":input});
        let send = |m: Value, b: Value| {
            let router = router.clone();
            async move {
                let res = oneshot(
                    router,
                    producer_request("ignored")
                        .header("x-codex-turn-metadata", m.to_string())
                        .body(Body::from(b.to_string()))
                        .unwrap(),
                )
                .await;
                let status = res.status();
                let bytes = to_bytes(res.into_body(), 1_048_576).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let first = body(vec![base.clone(), wire(&env), wire(&a)]);
        rows.push(json!({"type":"response_item","payload":{"id":"old-answer","role":"assistant","content":[]}}));
        rows.push(
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}),
        );
        write(&rows);
        let (status, historical) = send(meta.clone(), first.clone()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{historical}");
        assert_eq!(d.fixture_calls.load(Ordering::SeqCst), 0);
        rows.pop();
        rows.pop();
        write(&rows);
        let (status, original) = send(meta.clone(), first.clone()).await;
        assert_eq!(status, StatusCode::OK, "{original}");
        let p = d.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(p["native_candidate"]["messages"][1]["hidden"], true);
        assert_ne!(p["native_candidate"]["messages"][2]["hidden"], true);
        assert_ne!(original["id"], p["lane_id"]);
        rows.push(json!({"type":"response_item","payload":b}));
        write(&rows);
        let second = body(vec![base.clone(), wire(&env), wire(&a), wire(&b)]);
        // A later durable genuine item may be an unadmitted steer or an
        // omitted batch member. Neither authorizes dropping it.
        rows.push(json!({"type":"response_item","payload":c}));
        write(&rows);
        let (status, omitted) = send(meta.clone(), second.clone()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{omitted}");
        assert_eq!(omitted["error"], "producer_provenance_unavailable");
        assert_eq!(d.fixture_calls.load(Ordering::SeqCst), 1);
        rows.pop();
        write(&rows);
        let (status, result) = send(meta.clone(), second.clone()).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let p = d.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(p["native_candidate"]["messages"][0]["parts"], json!(["B"]));
        assert_eq!(p["native_candidate"]["parent_message_id"], "fixture-head-1");
        let (status, replay) = send(meta.clone(), first.clone()).await;
        assert_eq!(status, StatusCode::OK, "{replay}");
        assert_eq!(replay, original);
        assert_eq!(d.fixture_calls.load(Ordering::SeqCst), 2);
        let mut kmeta = meta.clone();
        kmeta["request_kind"] = json!("compaction");
        kmeta["compaction"] = json!({"trigger":"auto","reason":"context_limit","implementation":"responses","phase":"mid_turn","strategy":"memento"});
        let mut kbody = second.clone();
        kbody["input"].as_array_mut().unwrap().push(json!({"type":"message","role":"user","content":[{"type":"input_text","text":"checkpoint"}]}));
        let (status, k) = send(kmeta.clone(), kbody.clone()).await;
        assert_eq!(status, StatusCode::OK, "{k}");
        let (status, replay) = send(kmeta, kbody).await;
        assert_eq!(status, StatusCode::OK, "{replay}");
        assert_eq!(k, replay);
        let mut invalid = second.clone();
        invalid["input"].as_array_mut().unwrap().push(wire(&c));
        rows.push(json!({"type":"response_item","payload":c}));
        write(&rows);
        let (status, _) = send(meta.clone(), invalid).await;
        assert_ne!(status, StatusCode::OK);
        assert_eq!(d.fixture_calls.load(Ordering::SeqCst), 3);
        rows.pop();
        let summary="Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:\nK summary";
        let replacement = vec![
            raw(
                "env2",
                "new context",
                "environments.environment_context",
                "harness",
            ),
            a.clone(),
            b.clone(),
            raw("summary", summary, "compaction.summary", "harness"),
        ];
        let facts = vec![
            json!({"client_authored":false}),
            json!({"client_authored":false,"retained_source":{"complete":true,"id":{"message_id":"a","turn_id":"turn-1","role":"user"}}}),
            json!({"client_authored":false,"retained_source":{"complete":true,"id":{"message_id":"b","turn_id":"turn-1","role":"user"}}}),
            json!({"client_authored":false}),
        ];
        rows.push(json!({"type":"compacted","payload":{"previous_window_id":"window-1","window_id":"window-2",
            "compaction_response_id":k["id"],"message":summary,"replacement_history":replacement,"replacement_history_metadata":facts}}));
        rows.push(json!({"type":"response_item","payload":c}));
        write(&rows);
        let mut nextmeta = meta.clone();
        nextmeta["context_window_id"] = json!("window-2");
        let mut input = vec![base];
        input.extend(replacement.iter().map(wire));
        input.push(wire(&c));
        let next = body(input);
        let (status, result) = send(nextmeta, next).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let p = d.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(p["native_candidate"]["messages"][0]["parts"], json!(["C"]));
        assert_eq!(p["native_candidate"]["parent_message_id"], "fixture-head-3");
        assert_eq!(d.fixture_calls.load(Ordering::SeqCst), 4);
        let old_store = Arc::downgrade(&store);
        drop(router);
        drop(d);
        drop(store);
        await_fixture_store_drop(old_store).await;
        let reopened = crate::session::ResponseThreadMap::open(&state).unwrap();
        assert!(reopened
            .current_response_key(result["id"].as_str().unwrap())
            .is_some());
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn original_project_control_replay_and_lost_identity() {
        use std::sync::atomic::Ordering;
        let d = MockDriver::new(json!({"state":"settled"}));
        let router = build_router(
            d.clone(),
            Default::default(),
            Default::default(),
            "fixture-control-token".into(),
            Arc::new(RwLock::new(None)),
        );
        let send = |id: &str, name: &str| {
            let router = router.clone();
            let body = json!({"operation_id":id,"name":name});
            async move {
                let res = oneshot(
                    router,
                    Request::builder()
                        .method("POST")
                        .uri("/control/projects")
                        .header("authorization", "Bearer fixture-control-token")
                        .header("content-type", "application/vnd.codex.project-v1")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await;
                let status = res.status();
                let bytes = to_bytes(res.into_body(), 65536).await.unwrap();
                (status, serde_json::from_slice::<Value>(&bytes).unwrap())
            }
        };
        let (status, original) = send("create1", "New").await;
        assert_eq!(status, StatusCode::OK, "{original}");
        let (status, replay) = send("create1", "New").await;
        assert_eq!(status, StatusCode::OK, "{replay}");
        assert_eq!(original, replay);
        assert_ne!(send("create1", "Changed").await.0, StatusCode::OK);
        assert_eq!(d.fixture_project_posts.load(Ordering::SeqCst), 1);
        assert_ne!(send("create2", "Lost").await.0, StatusCode::OK);
        assert_ne!(send("create2", "Lost").await.0, StatusCode::OK);
        assert_eq!(d.fixture_project_posts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn responses_mcp_single_turn_tracks_delta_sessions_and_compaction_handoff() {
        let driver = MockDriver::new(json!({"state":"settled","chat_id":"conv-orch-1",
            "account_id":"acct-1","remote_head":"head-1","assistant_text":"All host commands completed in one turn via TermuxShell."}));
        let history = producer_history(config::HistoryConfig {
            project_id: Some("g-p-test-proj".into()),
            ..Default::default()
        });
        let router = build_router(
            driver.clone(),
            Default::default(),
            history,
            "fixture-control-token".into(),
            Arc::new(RwLock::new(None)),
        );
        let body = json!({"model":"gpt-6-2","stream":false,"reasoning":{"effort":"high"},
            "input":[{"role":"user","content":"<environment_context><cwd>/home/u/prj/codex</cwd></environment_context>"},
                     {"role":"user","content":"Inspect the repo"}]});
        let first = oneshot(
            router.clone(),
            producer_request("ordinary-1")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(first.status(), StatusCode::OK);
        let first = to_bytes(first.into_body(), 65536).await.unwrap();
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["project_id"], "g-p-test-proj");
        assert_eq!(sent["reasoning_effort"], "high");
        assert!(sent.get("local_function_signatures").is_none());
        let msgs = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_ne!(msgs[0]["hidden"], true);
        assert_eq!(msgs[1]["role"], "user");
        assert!(!msgs[2]["parts"][0]
            .as_str()
            .unwrap()
            .contains("/home/u/prj/codex"));
        *driver.last_send.lock().unwrap() = None;
        let retry = oneshot(
            router.clone(),
            producer_request("ordinary-1")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(retry.status(), StatusCode::OK);
        assert_eq!(to_bytes(retry.into_body(), 65536).await.unwrap(), first);
        assert!(driver.last_send.lock().unwrap().is_none());
        let altered = json!({"stream":false,"input":"changed"});
        let conflict = oneshot(
            router.clone(),
            producer_request("ordinary-1")
                .body(Body::from(altered.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(conflict.status(), StatusCode::BAD_REQUEST);
        let mut compact = stock_meta("thread-compact", "turn-1", "user");
        compact["request_kind"] = json!("compaction");
        compact["compaction"] = json!({"trigger":"auto","reason":"context_limit","implementation":"responses","phase":"mid_turn","strategy":"memento"});
        let refused = oneshot(
            router,
            producer_request("ignored")
                .header("x-codex-turn-metadata", compact.to_string())
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(driver.last_send.lock().unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn responses_flush_live_items_before_long_turn_settles() {
        use futures_util::StreamExt;
        use std::time::Duration;
        let driver = MockDriver::new(json!({
            "state": "settled",
            "reasoning_summary": "Visible summary",
            "assistant_text": "Final answer",
            "items": [
                {"id":"r","kind":"reasoning_summary","text":"Visible summary"},
                {"id":"c","kind":"commentary","text":"Checking files"},
                {"id":"a","kind":"answer","text":"Final answer"},
                {"id":"late","kind":"commentary","text":"Checking final result"}
            ],
            "test_snapshots": [
                {"item_id":"r","kind":"reasoning","text":"Visible","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"r","kind":"reasoning","text":"Visible summary","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"r","kind":"reasoning","text":"Visible summary","committed":true,"delay_ms":1000},
                {"item_id":"c","kind":"commentary","text":"Checking files","committed":true,"delay_ms":1000},
                {"item_id":"a","kind":"answer","text":"Final","committed":false,"streamable":true,"delay_ms":1000},
                {"item_id":"a","kind":"answer","text":"Final answer","committed":true,"delay_ms":1000},
                {"item_id":"late","kind":"commentary","text":"Checking final result","committed":true,"delay_ms":250000}
            ]
        }));
        // MockDriver emits each snapshot before its delay and returns the
        // native result only after all delays: the reply settles at 256 s.
        let settled_at = Duration::from_secs(256);
        let start = tokio::time::Instant::now();
        let response = crate::responses::handle_responses(
            driver.clone(),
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
        let summaries: Vec<_> = observed
            .iter()
            .filter(|(_, event)| event["type"] == "response.reasoning_summary_text.delta")
            .collect();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].1["delta"], "Visible");
        assert_eq!(summaries[1].1["delta"], " summary");
        assert!(summaries[0].0 < Duration::from_secs(1));
        assert!(summaries[1].0 >= Duration::from_secs(1));
        assert!(summaries[1].0 < Duration::from_secs(2));
        for (text, scheduled_at) in [
            ("Checking files", Duration::from_secs(3)),
            ("Checking final result", Duration::from_secs(6)),
        ] {
            let (at, event) = observed
                .iter()
                .find(|(_, event)| {
                    event["type"] == "response.output_item.done"
                        && event["item"]["phase"] == "commentary"
                        && event["item"]["content"][0]["text"] == text
                })
                .unwrap();
            assert!(*at >= scheduled_at);
            assert!(*at < scheduled_at + Duration::from_secs(1));
            assert!(*at < settled_at);
            assert_eq!(event["item"]["status"], "completed");
        }
        let answers: Vec<_> = observed
            .iter()
            .filter(|(_, event)| {
                event["type"] == "response.output_item.added"
                    && event["item"]["phase"] == "final_answer"
            })
            .collect();
        assert_eq!(answers.len(), 1);
        assert!(answers[0].0 >= settled_at);
        let answer_id = &answers[0].1["item"]["id"];
        let answer_deltas: Vec<_> = observed
            .iter()
            .filter(|(_, event)| {
                event["type"] == "response.output_text.delta" && &event["item_id"] == answer_id
            })
            .collect();
        assert_eq!(answer_deltas.len(), 1);
        assert_eq!(answer_deltas[0].1["delta"], "Final answer");
        assert!(answer_deltas[0].0 >= settled_at);
        assert!(time("response.completed") >= answer_deltas[0].0);
        let last_message = observed
            .iter()
            .rev()
            .find(|(_, event)| {
                event["type"] == "response.output_item.done" && event["item"]["type"] == "message"
            })
            .unwrap();
        assert_eq!(last_message.1["item"]["phase"], "final_answer");
        assert_eq!(last_message.1["item"]["content"][0]["text"], "Final answer");
        assert_eq!(observed.last().unwrap().1["type"], "response.completed");
        let response = &observed.last().unwrap().1["response"];
        assert!(response["usage"]["input_tokens"].as_u64().unwrap() > 0);
        assert!(response["usage"]["output_tokens"].as_u64().unwrap() > 0);
        assert_eq!(response["usage"]["estimated"], true);
        for (index, (_, event)) in observed.iter().enumerate() {
            assert_eq!(event["sequence_number"], index);
        }
        assert_eq!(
            driver
                .fixture_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
    }

    #[tokio::test]
    async fn responses_restart_reuses_pinned_chat_and_summary_only_survives() {
        use axum::body::to_bytes;
        let state =
            std::env::temp_dir().join(format!("provider-map-{}", config::random_hex(8).unwrap()));
        std::fs::create_dir(&state).unwrap();
        let driver = MockDriver::new(json!({
            "state":"settled","chat_id":"conv-one","account_id":"acct-one","remote_head":"head-one",
            "reasoning_summary":"Only summary", "assistant_text":""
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
            let response = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &Default::default(),
                Arc::clone(&map),
                Some("test-session".to_owned()),
                body,
            )
            .await;
            if round == 2 {
                assert_eq!(response.unwrap_err().code, "native_context_mismatch");
                break;
            }
            let response = response.unwrap();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let sse = std::str::from_utf8(&bytes).unwrap();
            assert!(sse.contains("response.completed"));
            assert!(sse.contains("Only summary"));
            assert!(sse.contains("response.reasoning_summary_text.delta"));
            assert!(sse.contains("response.output_text.delta"));
            let sent = driver.last_send.lock().unwrap().clone();
            if round == 0 {
                assert!(sent.as_ref().unwrap()["chat_id"].is_null());
            } else if round == 1 {
                assert_eq!(sent.as_ref().unwrap()["chat_id"], "conv-one");
                assert_eq!(sent.as_ref().unwrap()["expected_account_id"], "acct-one");
                let msgs = sent.as_ref().unwrap()["native_candidate"]["messages"]
                    .as_array()
                    .unwrap();
                assert!(!msgs
                    .iter()
                    .any(|m| m["parts"][0].as_str().unwrap_or("").contains("First")));
            } else {
                assert!(sent.as_ref().unwrap()["chat_id"].is_null());
                assert_eq!(sent.as_ref().unwrap()["expected_account_id"], "acct-one");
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
        use crate::producer::{PersistentRoute, ProducerAuthority, ProjectScope};
        use codex_daemon_client::CodexRoute;
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        use std::process::Stdio;
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!(
            "provider-native-{}",
            config::random_hex(8).unwrap()
        ));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let home = root.join("codex");
        let cwd = root.join("work");
        config::ensure_private_dir(&home).unwrap();
        config::ensure_private_dir(&cwd).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // This is a persistent official producer, so use its real isolated
        // source owner and an explicitly unused corpus. Do not make the CLI
        // wire-only or bypass the production ingress/Original checks.
        let installation = "f8802084-9268-41f0-ab07-a191db75f1c1";
        std::fs::write(home.join("installation_id"), installation).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!(
                r#"
model = "gpt-6-2"
model_reasoning_effort = "high"
model_reasoning_summary = "auto"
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
supports_websockets = false
request_max_retries = 0
stream_max_retries = 0
http_headers = {{ x-codex-producer-route = "fixture" }}
env_http_headers = {{ x-codex-producer-token = "PROVIDER_NATIVE_FIXTURE_TOKEN" }}
"#
            ),
        )
        .unwrap();
        let core_command = || {
            let mut command = tokio::process::Command::new("codex");
            command
                .current_dir(&cwd)
                .env("CODEX_HOME", &home)
                .env("CODEX_DISABLE_UPDATE_PROMPT", "1")
                .env("PROVIDER_NATIVE_FIXTURE_TOKEN", FIXTURE_TOKEN)
                .env_remove("CODEX_SHARED_HOME")
                .env_remove("CODEX_SQLITE_HOME")
                .env_remove("CODEX_THREAD_ID")
                .env_remove("CODEX_SHARED_EXTRA_FILES")
                .env_remove("OPENAI_API_KEY")
                .env_remove("OPENAI_ACCESS_TOKEN")
                .env_remove("CODEX_API_KEY")
                .env_remove("CODEX_AUTH_TOKEN")
                .kill_on_drop(true);
            command
        };
        let owner_log = root.join("core-owner.log");
        let mut owner = core_command()
            .args(["--no-daemon", "app-server", "--listen", "unix://"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&owner_log).unwrap())
            .spawn()
            .unwrap();
        // The official Termux transport uses an FD-35 short-socket alias.
        // Reuse normal home-route discovery rather than interpreting it here.
        let route = CodexRoute::home(&home, &std::env::temp_dir()).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let binding = loop {
            assert!(
                owner.try_wait().unwrap().is_none(),
                "{}",
                std::fs::read_to_string(&owner_log).unwrap()
            );
            match route.source_binding(Duration::from_secs(1), "provider_native_fixture", "1") {
                Ok(binding) => break binding,
                Err(error) if tokio::time::Instant::now() >= deadline => {
                    panic!("{error}: {}", std::fs::read_to_string(&owner_log).unwrap());
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        };
        assert_eq!(binding.reported_home, home);
        assert!(!binding.auth.requires_openai_auth);
        assert!(binding.auth.account_type.is_none());
        let credential = root.join("producer.token");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&credential)
            .unwrap()
            .write_all(FIXTURE_TOKEN.as_bytes())
            .unwrap();
        let mut history = config::HistoryConfig {
            auto_project: false,
            ..Default::default()
        };
        history.producer_routes.insert(
            "fixture".into(),
            config::ProducerRouteConfig {
                credential_env: None,
                credential_file: Some(credential),
                installation_id: Some(installation.into()),
                scope: "installed-core-fixture".into(),
                corpus_id: Some("installed-core-owned-unused-corpus".into()),
                clean_wire_only: false,
                allow_local_stock: false,
                admit_new_sessions: false,
                persistent: Some(PersistentRoute {
                    owner: Some(binding),
                    sqlite_index: None,
                    sqlite_home: Some(home.clone()),
                    sessions_root: home.clone(),
                    model_provider: "chatgpt_desktop".into(),
                }),
                project_scope: Some(ProjectScope::Unscoped),
            },
        );
        let state = root.join("provider-state");
        config::ensure_private_dir(&state).unwrap();
        let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
        store
            .provision_producer_cohort(ProducerAuthority::from_route(
                "fixture",
                &history.producer_routes["fixture"],
            ))
            .unwrap();
        let raw = "VISIBLE_FIXTURE_ANSWER <badge color=\"success\">Ready</badge> `Vec<T>`";
        let driver = MockDriver::new(json!({
            "state":"settled", "reasoning_summary":"VISIBLE_FIXTURE_SUMMARY",
            "assistant_text":raw, "test_delay_ms":450,
            "items":[{"id":"r","kind":"reasoning_summary","text":"VISIBLE_FIXTURE_SUMMARY"},
                     {"id":"a","kind":"answer","text":raw},
                     {"id":"c","kind":"commentary","text":"PROGRESS_IS_NOT_THE_FINAL_ANSWER"}],
            "test_snapshots":[
                {"item_id":"r","kind":"reasoning","text":"VISIBLE_FIXTURE_SUMMARY"},
                {"item_id":"a","kind":"answer","text":"VISIBLE_FIXTURE_ANSWER ","committed":false,"streamable":true},
                {"item_id":"a","kind":"answer","text":raw,"committed":true},
                {"item_id":"c","kind":"commentary","text":"PROGRESS_IS_NOT_THE_FINAL_ANSWER","committed":true}]
        }));
        let router = original_fixture_router(store.clone(), driver.clone(), history);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let answer_file = root.join("answer.md");
        let output = tokio::time::timeout(
            Duration::from_secs(24),
            core_command()
                .args([
                    "--no-daemon",
                    "exec",
                    "--json",
                    "--skip-git-repo-check",
                    "-s",
                    "danger-full-access",
                ])
                .arg("-o")
                .arg(&answer_file)
                .arg("Run the streaming fixture")
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        server.abort();
        let _ = server.await;
        owner.kill().await.unwrap();
        owner.wait().await.unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}\n{stdout}");
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        let items: Vec<Value> = stdout
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        assert!(
            items.iter().any(|v| v["type"] == "item.completed"
                && v["item"]["type"] == "reasoning"
                && v["item"]["text"] == "VISIBLE_FIXTURE_SUMMARY"),
            "{stdout}"
        );
        assert!(
            items.iter().any(|v| v["type"] == "item.completed"
                && v["item"]["type"] == "agent_message"
                && v["item"]["text"].as_str().is_some_and(|text| {
                    text.contains("VISIBLE_FIXTURE_ANSWER")
                        && text.contains("Ready")
                        && text.contains("`Vec<T>`")
                        && !text.contains("<badge")
                })),
            "{stdout}"
        );
        let expected = crate::presentation::render_for_codex_tui(raw);
        assert_eq!(std::fs::read_to_string(&answer_file).unwrap(), expected);
        let messages: Vec<_> = items
            .iter()
            .filter(|item| {
                item["type"] == "item.completed" && item["item"]["type"] == "agent_message"
            })
            .collect();
        assert!(messages
            .iter()
            .any(|item| item["item"]["text"] == "PROGRESS_IS_NOT_THE_FINAL_ANSWER"));
        assert_eq!(messages.last().unwrap()["item"]["text"], expected);
        let sessions = std::process::Command::new("rg")
            .args(["-l", "VISIBLE_FIXTURE_SUMMARY"])
            .arg(home.join("sessions"))
            .output()
            .unwrap();
        let logs = String::from_utf8(sessions.stdout).unwrap();
        assert!(logs
            .lines()
            .any(|path| std::fs::read_to_string(path).is_ok_and(|log| {
                log.contains("VISIBLE_FIXTURE_ANSWER") && log.contains("VISIBLE_FIXTURE_SUMMARY")
            })));
        drop(driver);
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn local_observation_reads_persistent_lane_evidence_without_starting_host() {
        use crate::cdp::NativeLaneFence;
        use crate::session::{
            NativePrepared, NativeRejection, NativeTurnReceipt, ResponseThreadMap,
        };
        let root = std::env::temp_dir().join(format!(
            "provider-local-observe-{}",
            config::random_hex(8).unwrap()
        ));
        let state = root.join("state");
        config::ensure_private_dir(&state).unwrap();
        let store = Arc::new(ResponseThreadMap::open(&state).unwrap());
        let scope = json!({"scope":"wire_only","picker_verified":false,
            "account_id":"fixture-account","user_id":"fixture-user","project_id":null,
            "catalog_scope":"chat","model":"future-reasoner","thinking_effort":"future-power"});
        let prepare = || {
            NativePrepared::from_value(&json!({"parent_id":"parent",
            "inputs":[{"id":"original-input","role":"user"}],"selection":scope}))
            .unwrap()
        };
        for (lane, chat) in [
            ("settled-lane", "settled-chat"),
            ("pending-lane", "pending-chat"),
            ("rejected-lane", "rejected-chat"),
        ] {
            let fence = NativeLaneFence::new(&json!({"lane_id":lane,"chat_id":chat,
                "strict_project":true,"project_id":null,"expected_account_id":"fixture-account"}))
            .unwrap();
            store.reserve_native(fence.admission().clone()).unwrap();
            store
                .prepare_native(lane, fence.nonce(), prepare())
                .unwrap();
            if lane == "settled-lane" {
                let receipt=NativeTurnReceipt::from_value(&json!({"state":"settled","generating":false,"selection_settled":true,
                    "lane_id":lane,"chat_id":chat,"remote_head":"old-head","message_id":"old-answer","selection":scope})).unwrap();
                store.record_native(receipt, Some(fence.nonce())).unwrap();
            } else if lane == "rejected-lane" {
                store.reject_native(NativeRejection::from_value(fence.admission(),&json!({
                    "state":"error","error":"backend_http_429","retry_after":"45","pre_dispatch":true})).unwrap()).unwrap();
            }
        }
        drop(store);
        let store = Arc::new(ResponseThreadMap::open(&state).unwrap());
        let mut cfg = ProviderConfig::default();
        cfg.host.rootfs = Some(root.join("must-not-start"));
        cfg.host.profile_dir = Some(root.join("must-not-create"));
        let driver = crate::driver::CdpDriver::new(
            cfg.clone(),
            root.clone(),
            0,
            Arc::new(RwLock::new(None)),
            store.clone(),
        );
        let token = "fixture-control-token";
        let router = build_router_with_threads(
            driver.clone(),
            cfg.model,
            cfg.history,
            cfg.mcp,
            token.to_owned(),
            Arc::new(RwLock::new(None)),
            store.clone(),
            None,
            crate::stream::SSE_IDLE,
        );
        let before = std::fs::read(state.join("response_threads.json")).unwrap();
        let request = |lane: &str, chat: Option<&str>, media: &str| {
            Request::builder()
                .method("POST")
                .uri("/control/observe")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", media)
                .body(Body::from(
                    json!({"lane_id":lane,"chat_id":chat,"local_only":true}).to_string(),
                ))
                .unwrap()
        };
        assert_eq!(
            oneshot(
                router.clone(),
                request("settled-lane", None, "application/json")
            )
            .await
            .status(),
            415
        );
        for (lane, chat, expected) in [
            ("settled-lane", None, "settled"),
            ("settled-lane", Some("wrong-chat"), "error"),
            ("pending-lane", None, "error"),
            ("rejected-lane", None, "error"),
            ("absent-lane", None, "not_found"),
        ] {
            let response = oneshot(
                router.clone(),
                request(lane, chat, "application/vnd.codex.observation-v1"),
            )
            .await;
            assert_eq!(response.status(), 200);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap())
                    .unwrap();
            assert_eq!(body["state"], expected, "{body}");
            match (lane, chat) {
                ("settled-lane", None) => {
                    assert_eq!(body["native_disposition_durable"], true);
                    assert_eq!(body["historical_disposition"], true);
                    assert_eq!(body["output_unavailable"], true);
                    assert!(body["assistant_text"].is_null());
                    assert_eq!(body["remote_head"], "old-head");
                    assert!(body["ready_for_send"].is_null());
                }
                ("settled-lane", Some(_)) => {
                    assert_eq!(body["error"], "durable_lane_identity_unconfirmed")
                }
                ("pending-lane", _) => {
                    assert_eq!(body["remote_recovery_required"], true);
                    assert_ne!(body["local_identity_missing"], true);
                    assert_eq!(body["chat_id"], "pending-chat");
                }
                ("rejected-lane", _) => assert_eq!(body["native_pre_dispatch_durable"], true),
                _ => assert_eq!(body["local_identity_missing"], true),
            }
        }
        assert!(!driver.host_running().await);
        assert!(!root.join("must-not-create").exists());
        assert_eq!(
            std::fs::read(state.join("response_threads.json")).unwrap(),
            before
        );
        drop(router);
        drop(driver);
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn activation_fence_blocks_all_http_admission_and_holds_stream_owner() {
        use std::os::unix::io::AsRawFd;
        let root = std::env::temp_dir().join(format!(
            "provider-activation-http-{}",
            config::random_hex(8).unwrap()
        ));
        let state = root.join("state");
        config::ensure_private_dir(&state).unwrap();
        let threads = Arc::new(
            crate::session::ResponseThreadMap::open(&state)
                .unwrap()
                .with_activation_lock(&root)
                .unwrap(),
        );
        let path = root.join(".local/lib/codex/providers/chatgpt/.activation.lock");
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let try_exclusive =
            || unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(try_exclusive(), 0);
        let driver = MockDriver::new(
            json!({"state":"settled","chat_id":"fixture-chat","assistant_text":"fixture",
            "test_snapshots":[{"item_id":"a","kind":"answer","text":"fixture","committed":true,"delay_ms":0}],
            "test_delay_ms":0}),
        );
        let gate = Arc::new(tokio::sync::Notify::new());
        *driver.stream_gate.lock().unwrap() = Some(gate.clone());
        let token = "fixture-control-token";
        let history = producer_history(Default::default());
        let router = build_router_with_threads(
            driver.clone(),
            Default::default(),
            history.clone(),
            config::McpConfig {
                bridge_guidance: false,
                ..Default::default()
            },
            token.to_owned(),
            Arc::new(RwLock::new(None)),
            threads.clone(),
            None,
            Duration::from_secs(5),
        );
        let health = oneshot(
            router.clone(),
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        let body: Value =
            serde_json::from_slice(&to_bytes(health.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["activation_fenced"], true);
        assert_eq!(body["activation_idle"], true);
        for (method, uri) in [
            ("GET", "/v1/models"),
            ("GET", "/control/status"),
            ("GET", "/control/chats/fixture"),
            ("POST", "/control/send"),
            ("POST", "/control/projects"),
            ("POST", "/control/observe"),
            ("POST", "/control/host/restart"),
            ("POST", "/v1/responses"),
        ] {
            let response = oneshot(
                router.clone(),
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), 503, "{method} {uri}");
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap())
                    .unwrap();
            assert_eq!(body["error"], "provider_activation_in_progress");
            assert_eq!(body["pre_dispatch"], true);
        }
        assert!(driver.last_send.lock().unwrap().is_none());
        assert!(!state.join("response_threads.json").exists());
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_UN) }, 0);
        threads
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture",
                &history.producer_routes["fixture"],
            ))
            .unwrap();
        // The ordinary oneshot helper buffers the entire response. Use an
        // actual TCP stream and a deterministic completion barrier instead.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request_body =
            json!({"input":"ordinary fixture","stream":true,"prompt_cache_key":"fixture"})
                .to_string();
        let request=format!("POST /v1/responses HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nx-codex-producer-route: fixture\r\nx-codex-producer-token: {FIXTURE_TOKEN}\r\nx-codex-operation-id: activation-test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",request_body.len(),request_body);
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut chunk = [0u8; 4096];
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut chunk).await.unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&chunk[..n]);
            }
        })
        .await
        .unwrap();
        assert!(bytes.starts_with(b"HTTP/1.1 200"));
        assert_ne!(
            try_exclusive(),
            0,
            "asynchronous stream must own shared permit"
        );
        gate.notify_one();
        tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("response.completed"));
        assert_eq!(try_exclusive(), 0);
        server.abort();
        let _ = server.await;
        drop(lock);
        drop(threads);
        std::fs::remove_dir_all(root).unwrap();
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
        use tokio::io::AsyncWriteExt;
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
                Box::pin(async {
                    Ok(
                        json!({"state":"ok","auth_state":"authenticated","pinned_send":true,"account":{"account_id":"acct-1","id":"user-1"}}),
                    )
                })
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
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn send_message(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                let started = Arc::clone(&self.started);
                Box::pin(async move {
                    started.notify_one();
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(json!({"state":"settled","assistant_text":"late","tool_calls":[]}))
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
                        .is_some_and(|s| s.starts_with("lane_"))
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
            producer_history(config::HistoryConfig::default()),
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
            "POST /v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nx-codex-producer-route: fixture\r\nx-codex-producer-token: {FIXTURE_TOKEN}\r\nx-codex-operation-id: cancel-test\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), started.notified())
            .await
            .unwrap();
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
        assert!(
            stopped.load(Ordering::Acquire),
            "disconnecting mid-stream must invoke stop_generation()"
        );
    }

    #[tokio::test]
    async fn control_connectors_auth_and_validation() {
        let token = "tok-0123456789abcdef0123456789abcdef";
        let driver: Arc<dyn DriverBackend> = Arc::new(MockDriver {
            last_rename: Mutex::new(None),
            reply: json!({"state":"settled","assistant_text":"ok","tool_calls":[]}),
            last_send: std::sync::Mutex::new(None),
            stream_gate: Mutex::new(None),
            fixture_store: Mutex::new(None),
            fixture_calls: Default::default(),
            fixture_effects: Default::default(),
            fixture_stops: Default::default(),
            fixture_project_posts: Default::default(),
            fixture_project_reads: Default::default(),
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
            fn send_message(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({})) })
            }
            fn stream_message(
                &self,
                _: Value,
                _: crate::cdp::LaneSender,
            ) -> BoxFuture<'_, Result<Value>> {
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
            "account": {"account_id":"fixture-account"},
            // Only the normalized owner projection is authoritative.
            "models": [{"slug":"gpt-hidden","tags":["hidden"]}],
            "model_authority": {
                "account_id":"fixture-account", "scope":"chat",
                "models":[
                    {"slug":"future-reasoner","title":"Future Reasoner","description":"Latest",
                        "max_tokens":262144,"efforts":["standard","extended","max"],
                        "allows_no_effort":false,"default_effort":"extended"},
                    {"slug":"fast-option","title":"Fast Option","description":null,
                        "max_tokens":52815,"efforts":[],"allows_no_effort":true,"default_effort":null},
                    {"slug":"old-reasoner","title":"Old Reasoner","description":null,
                        "max_tokens":137000,"efforts":["min","extended"],
                        "allows_no_effort":false,"default_effort":"min"},
                    {"slug":"pro-option","title":"Pro Option","description":null,
                        "max_tokens":410000,"efforts":["ultra"],
                        "allows_no_effort":false,"default_effort":"ultra"}
                ]
            }
        })));
        let token = "tok-cat-1234567890abcdef";
        let model_cfg = config::ModelConfig {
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
            Arc::new(crate::responses::ResponseThreadMap::default()),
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
        assert_eq!(
            v1_ids,
            [
                "chatgpt-follow-latest",
                "future-reasoner",
                "fast-option",
                "old-reasoner",
                "pro-option"
            ]
        );
        assert!(!v1_ids.contains(&"gpt-hidden"));

        let raw = std::fs::read_to_string(&catalog_path).unwrap();
        let cat: Value = serde_json::from_str(&raw).unwrap();
        let models = cat["models"].as_array().unwrap();
        let visible_pairs: Vec<(&str, &str, i64)> = models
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
                ("chatgpt-follow-latest", "Follow Latest", 0),
                ("future-reasoner", "Future Reasoner", 1),
                ("fast-option", "Fast Option", 2),
                ("old-reasoner", "Old Reasoner", 3),
                ("pro-option", "Pro Option", 4),
            ]
        );
        assert!(models[0]["default_reasoning_level"].is_null());
        assert_eq!(models[0]["supported_reasoning_levels"], json!([]));
        assert_eq!(models[1]["default_reasoning_level"], "high");
        assert_eq!(models[1]["context_window"], 1_000_000);
        assert_eq!(models[1]["auto_compact_token_limit"], 800_000);
        assert_eq!(models[1]["effective_context_window_percent"], 95);
        assert_eq!(models[1]["supports_reasoning_summaries"], true);
        assert_eq!(models[1]["supports_reasoning_summary_parameter"], true);
        let efforts: Vec<_> = models[1]["supported_reasoning_levels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["effort"].as_str().unwrap())
            .collect();
        assert_eq!(efforts, ["medium", "high", "max"]);
        assert!(models[2]["default_reasoning_level"].is_null());
        assert_eq!(models[2]["supported_reasoning_levels"], json!([]));
        assert_eq!(models[4]["default_reasoning_level"], "chatgpt-native:ultra");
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

        // Unavailable, old and wrong-account authority must never clobber
        // the previously verified derived presentation.
        let before_raw = std::fs::read_to_string(&catalog_path).unwrap();
        for invalid in [
            json!({"state":"ok","host_running":false,"auth_state":"host_stopped","models":["old"]}),
            json!({"state":"ok","auth_state":"authenticated","account":{"account_id":"fixture-account"},"models":["old"]}),
            json!({"state":"ok","auth_state":"authenticated","account":{"account_id":"other-account"},
                "model_authority":{"scope":"chat","account_id":"fixture-account","models":[]}}),
        ] {
            assert!(
                crate::catalog::sync_catalog_from_status(Some(&catalog_path), &invalid, true)
                    .is_none()
            );
            assert_eq!(std::fs::metadata(&catalog_path).unwrap().ino(), ino1);
            assert_eq!(std::fs::read_to_string(&catalog_path).unwrap(), before_raw);
        }
        // print-codex-profile emits model_catalog_json and model_reasoning_summary in both modes.
        let standalone = format_codex_profile("127.0.0.1:4319", "gpt-6-2", &catalog_path, true);
        assert!(standalone.contains("model_catalog_json = "));
        assert!(standalone.contains("model-catalog.json"));
        assert!(standalone.contains("model_reasoning_summary = \"auto\""));
        let profile = format_codex_profile("127.0.0.1:4319", "gpt-6-2", &catalog_path, false);
        assert!(profile.contains("[profiles.chatgpt]"));
        assert!(profile.contains("model_catalog_json = "));
        assert!(profile.contains("model_reasoning_summary = \"auto\""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_projection_is_replaced_only_with_logical_intent_not_synthetic_capability() {
        let dir = env::temp_dir().join(format!(
            "cgp-projection-migrate-{}-{}",
            std::process::id(),
            config::random_hex(4).unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model-catalog.json");
        std::fs::write(&path,b"{\"models\":[{\"slug\":\"old\",\"supported_reasoning_levels\":[{\"effort\":\"max\"}]}]}").unwrap();
        crate::catalog::initialize_catalog(&path, false).unwrap();
        let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let models = value["models"].as_array().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0]["slug"], crate::catalog::FOLLOW_LATEST);
        assert_eq!(models[0]["supported_reasoning_levels"], json!([]));
        assert!(models[0]["default_reasoning_level"].is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn responses_mutable_revisions_and_stream_nonstream_equivalence() {
        use axum::body::to_bytes;
        let settled_items = json!([
            {"id": "thought:m1:1", "kind": "reasoning_summary", "text": "Checking files"},
            {"id": "thought:m1:2", "kind": "reasoning_summary", "text": "Inspecting 한국어 🚀 diff"},
            {"id": "commentary:m2", "kind": "commentary", "text": "Looking at src/main.rs now."},
            {"id": "answer:m3", "kind": "answer", "text": "  Preserved spaces\n다음 줄 OK  "},
            {"id": "tool:call_1", "kind": "tool_call", "call_id": "call_1", "name": "exec_command", "arguments": "{\"cmd\":\"pwd\"}"}
        ]);
        let reply = json!({
            "state": "settled",
            "chat_id": "conv-norm-1",
            "remote_head": "head-norm-1",
            "account_id": "acct-norm",
            "items": settled_items,
            "assistant_text": "  Preserved spaces\n다음 줄 OK  ",
            "reasoning_summary": "Checking files\n\nInspecting 한국어 🚀 diff",
            "tool_calls": [{"id": "call_1", "name": "exec_command", "arguments": "{\"cmd\":\"pwd\"}"}],
            "test_delay_ms": 0,
            "test_snapshots": [
                {"item_id": "thought:m1:1", "kind": "reasoning_summary", "text": "Wrong draft heading", "committed": false},
                {"item_id": "thought:m1:1", "kind": "reasoning_summary", "text": "Checking files", "committed": true},
                {"item_id": "answer:m3", "kind": "answer", "text": "Initial draft that gets completely replaced", "committed": false},
                {"item_id": "thought:m1:2", "kind": "reasoning_summary", "text": "Inspecting 한국어 🚀 diff", "committed": true},
                {"item_id": "commentary:m2", "kind": "commentary", "text": "Looking at src/main.rs now.", "committed": true},
                {"item_id": "answer:m3", "kind": "answer", "text": "", "committed": false},
                {"item_id": "answer:m3", "kind": "answer", "text": "  Preserved spaces\n다음 줄 OK  ", "committed": true},
                {"kind": "tool_call", "call_id": "call_1", "name": "exec_command", "arguments": "{\"cmd\":\"pwd\"}"}
            ]
        });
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

        // Check SSE delta concatenation matches final output text/summary & tool deduplication (exactly once).
        let rs_deltas: Vec<String> = events
            .iter()
            .filter(|ev| ev["type"] == "response.reasoning_summary_text.delta")
            .map(|ev| ev["delta"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            rs_deltas,
            vec![
                "Checking files".to_owned(),
                "Inspecting 한국어 🚀 diff".to_owned()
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
            .filter(|ev| ev["type"] == "response.function_call_arguments.done")
            .count();
        assert_eq!(
            fc_count, 0,
            "MCP single-turn mode never emits client function_calls"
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
    async fn responses_blocks_string_replay_and_disarms_cancel_after_settlement() {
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
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn send_message(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    Ok(json!({
                        "state": "settled",
                        "chat_id": "conv-settled-1",
                        "account_id": "acct-1",
                        "remote_head": "head-settled-1",
                        "assistant_text": "Done",
                        "tool_calls": []
                    }))
                })
            }
            fn stream_message(
                &self,
                p: Value,
                _tx: crate::cdp::LaneSender,
            ) -> BoxFuture<'_, Result<Value>> {
                self.send_message(p)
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
            "settled response must disarm CancelTurnGuard"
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
    async fn memory_utility_call_bypasses_session_lease_and_preserves_requested_intent() {
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-mem-1",
            "account_id": "acct-1",
            "assistant_text": "Memory saved"
        }));
        let router = build_router(
            driver.clone(),
            config::ModelConfig {
                default: "gpt-6-2".to_owned(),
                available: vec![
                    "gpt-6-2".to_owned(),
                    "gpt-6-2-instant".to_owned(),
                    "gpt-6-2-thinking".to_owned(),
                ],
                ..config::ModelConfig::default()
            },
            producer_history(config::HistoryConfig {
                project_id: Some("g-p-user-proj".to_owned()),
                ..config::HistoryConfig::default()
            }),
            "tok-0123456789abcdef0123456789abcdef".to_owned(),
            Arc::new(RwLock::new(None)),
        );

        let mem_body = json!({
            "model": "gpt-6-luna",
            "stream": true,
            "prompt_cache_key": "sess-shared-1",
            "input": [
                {"role": "developer", "content": [{"type": "input_text", "text": "## Memory Writing Agent: Phase 1"}]}
            ]
        });
        for (i, source) in ["memory_consolidation", "memories"].into_iter().enumerate() {
            let mut request_body = mem_body.clone();
            let metadata = if source == "memory_consolidation" {
                // The real phase-one producer is detached request_kind=memory;
                // phase-two consolidation has a different enforced policy.
                let turn = format!("memory-turn-{i}");
                let metadata = json!({"request_kind":"memory","thread_source":source,
                    "turn_id":turn,"root_turn_id":turn});
                request_body["client_metadata"] = json!({
                    "thread_id":"source-thread","session_id":"source-thread",
                    "turn_id":turn,"root_turn_id":turn,
                    "x-codex-installation-id":"fixture-install",
                    "x-codex-window-id":"source-thread:0",
                    "x-codex-turn-metadata":metadata.to_string()});
                metadata
            } else {
                stock_meta(&format!("utility-{i}"), "utility-turn", source)
            };
            let resp_mem = oneshot(
                router.clone(),
                producer_request("ignored")
                    .header("x-codex-turn-metadata", metadata.to_string())
                    .body(Body::from(request_body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(resp_mem.status(), StatusCode::OK);
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert!(sent["project_id"].is_null());
            assert!(sent["chat_id"].is_null());
            assert_eq!(sent["temporary"], true);
            assert_eq!(sent["model"], "gpt-6-luna");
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
            producer_request("user-1")
                .header(
                    "x-codex-turn-metadata",
                    stock_meta("ordinary-thread", "ordinary-turn", "user").to_string(),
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
    async fn utility_projection_bypass_is_exact_for_title_memory_guardian() {
        // This cfg(test)-only projector exercises byte handling. Restricted
        // utilities are refused by the production original-operation handler.
        let raw = "  <badge color=\"success\">literal</badge> {metric.value}\n끝 ✅  ";
        let driver = MockDriver::new(json!({
            "state": "settled",
            "chat_id": "conv-utility",
            "items": [{"id": "a", "kind": "answer", "text": raw}],
            "test_delay_ms": 0,
            "test_snapshots": [
                {"item_id":"a","kind":"answer","text":"  <badge", "committed":false,"streamable":true},
                {"item_id":"a","kind":"answer","text":raw,"committed":true}
            ]
        }));
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        for metadata in [
            json!({"request_kind":"turn","thread_source":"thread_title"}),
            json!({"request_kind":"turn", "thread_source":"thread_title"}),
            json!({"request_kind":"turn","thread_source":"memory_consolidation"}),
            json!({"request_kind":"turn","thread_source":"guardian_review","subagent_kind":"guardian"}),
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
    async fn stock_utility_provenance_isolated_without_rewriting_model_intent() {
        let driver = MockDriver::new(
            json!({"state":"settled","chat_id":"fixture","assistant_text":"fixture"}),
        );
        let router = build_router(
            driver.clone(),
            Default::default(),
            producer_history(Default::default()),
            "fixture-control-token".into(),
            Arc::new(RwLock::new(None)),
        );
        for (i, source) in ["memory_generation", "user"].into_iter().enumerate() {
            let meta = stock_meta(&format!("fixture-{i}"), "turn", source);
            let body = json!({"input":"Generate a concise task title","stream":false,"model":"future-reasoner",
                "reasoning":{"effort":"future-power"},"client_metadata":{"x-codex-turn-metadata":meta.to_string()}});
            let response = oneshot(
                router.clone(),
                producer_request("ignored")
                    .header("x-codex-turn-metadata", meta.to_string())
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "{source}");
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert_eq!(
                sent["temporary"].as_bool().unwrap_or(false),
                source != "user"
            );
            assert_eq!(sent["model"], "future-reasoner");
            assert_eq!(sent["reasoning_effort"], "future-power");
        }
        let mut child = stock_meta("child", "child-turn", "guardian_review");
        child["subagent_kind"] = json!("guardian");
        child["session_id"] = json!("parent");
        child["parent_thread_id"] = json!("parent");
        let response = oneshot(
            router,
            producer_request("ignored")
                .header("x-codex-turn-metadata", child.to_string())
                .body(Body::from(
                    json!({"input":"fixture","stream":false}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn restricted_utility_authority_is_rejected_before_any_effect_or_original_claim() {
        use std::sync::atomic::Ordering;
        let root =
            std::env::temp_dir().join(format!("guardian-{}", config::random_hex(6).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let history = producer_history(Default::default());
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        store
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture",
                &history.producer_routes["fixture"],
            ))
            .unwrap();
        let state_path = root.join("response_threads.json");
        let before = std::fs::read(&state_path).unwrap();
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"must not run"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history);
        for (source, kind) in [
            ("thread_title", None),
            ("guardian_review", Some("guardian")),
            ("subagent", Some("review")),
            ("memory_consolidation", None),
        ] {
            let mut meta = stock_meta("restricted-thread", "restricted-turn", source);
            if let Some(kind) = kind {
                meta["subagent_kind"] = json!(kind);
                meta["parent_thread_id"] = json!("parent-thread");
            }
            meta["session_id"] = json!("root-session");
            for stream in [false, true] {
                for retry in [false, true] {
                    let (status, error) = original_fixture_call(
                        router.clone(),
                        "fixture",
                        "guardian-original",
                        json!({"input":"Inspect this request", "stream":stream}),
                        retry,
                        Some(meta.clone()),
                    )
                    .await;
                    if retry {
                        // Original ownership precedes new-effect capability checks.
                        assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
                        assert_eq!(error["error"], "original_retry_unavailable");
                    } else {
                        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");
                        assert_eq!(error["error"], "native_execution_policy_unavailable");
                    }
                    assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
                    assert_eq!(driver.fixture_project_posts.load(Ordering::SeqCst), 0);
                    assert_eq!(driver.fixture_project_reads.load(Ordering::SeqCst), 0);
                    assert_eq!(driver.fixture_stops.load(Ordering::SeqCst), 0);
                    assert_eq!(std::fs::read(&state_path).unwrap(), before);
                }
            }
        }
        let old_store = Arc::downgrade(&store);
        drop(router);
        drop(driver);
        drop(store);
        await_fixture_store_drop(old_store).await;
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn persistent_child_identity_and_continuation_share_original_owner() {
        use std::sync::atomic::Ordering;
        for (source, typed_kind, compatibility, saved_source, harness) in [(
            "subagent",
            Some("thread_spawn"),
            "collab_spawn",
            json!({"subagent":{"thread_spawn":{"parent_thread_id":"parent-thread","depth":2}}}),
            false,
        )] {
            let child = source != "memory_consolidation";
            let root =
                std::env::temp_dir().join(format!("child-{}", config::random_hex(6).unwrap()));
            config::ensure_private_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let state = root.join("state");
            let rollout = root.join("child.jsonl");
            config::ensure_private_dir(&state).unwrap();
            let owner = CoreOwnerFixture::new(&root);
            owner.set_thread("child-thread", &rollout, "fixture-provider");
            let mut history = producer_history(Default::default());
            let route = history.producer_routes.get_mut("fixture").unwrap();
            route.clean_wire_only = false;
            route.persistent = Some(crate::producer::PersistentRoute {
                owner: Some(owner.binding()),
                sqlite_index: None,
                sqlite_home: Some(root.clone()),
                sessions_root: root.clone(),
                model_provider: "fixture-provider".into(),
            });
            let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
            store
                .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                    "fixture", route,
                ))
                .unwrap();
            let driver =
                MockDriver::new(json!({"state":"settled","assistant_text":"review result"}));
            let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
            let raw = |id: &str, turn: &str, text: &str| {
                json!({"type":"message","id":id,"role":"user",
                "content":[{"type":"input_text","text":text}],"internal_chat_message_metadata_passthrough":{
                    "turn_id":turn,"content_item_kinds":[if harness {"guardian.review"} else {"user.text"}],
                    "content_item_metadata":[{"provenance":{"type":if harness {"harness"} else {"user"}}}]}})
            };
            let wire = |v: &Value| {
                let mut v = v.clone();
                v.as_object_mut()
                    .unwrap()
                    .remove("internal_chat_message_metadata_passthrough");
                v
            };
            let metadata = |turn: &str| {
                let mut m = stock_meta("child-thread", turn, source);
                m["session_id"] = json!("root-thread");
                m["root_turn_id"] = json!("root-turn");
                if child {
                    m["parent_thread_id"] = json!("parent-thread");
                    m["parent_turn_id"] = json!("parent-turn");
                }
                if let Some(kind) = typed_kind {
                    m["subagent_kind"] = json!(kind);
                }
                m
            };
            let first_user = raw("child-input-1", "child-turn-1", "first child task");
            let mut rows = vec![
                json!({"type":"session_meta","payload":{"id":"child-thread","session_id":"root-thread",
                    "parent_thread_id":child.then_some("parent-thread"),"thread_source":source,"source":saved_source,
                    "model_provider":"fixture-provider","context_window":{"window_id":"window-1"}}}),
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"child-turn-1"}}),
                json!({"type":"turn_context","payload":{"turn_id":"child-turn-1","root_turn_id":"root-turn","cwd":root}}),
                json!({"type":"response_item","payload":first_user}),
            ];
            let write = |rows: &[Value]| {
                std::fs::write(
                    &rollout,
                    rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
                )
                .unwrap()
            };
            write(&rows);
            let send = |m: Value, b: Value| {
                let router = router.clone();
                async move {
                    let r = oneshot(
                        router,
                        producer_request("ignored")
                            .header("x-codex-turn-metadata", m.to_string())
                            .header("x-openai-subagent", compatibility)
                            .body(Body::from(b.to_string()))
                            .unwrap(),
                    )
                    .await;
                    let status = r.status();
                    let bytes = to_bytes(r.into_body(), 1_048_576).await.unwrap();
                    (status, serde_json::from_slice::<Value>(&bytes).unwrap())
                }
            };
            let first = json!({"stream":false,"input":[wire(&first_user)],"model":"gpt-6-2","reasoning":{"effort":"high"}});
            if child {
                let mut forked_rows = rows.clone();
                forked_rows[0]["payload"]["forked_from_id"] = json!("parent-thread");
                write(&forked_rows);
                let inherited = metadata("child-turn-1");
                let (status, error) = send(inherited, first.clone()).await;
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");
                assert_eq!(error["error"], "producer_provenance_unavailable");
                assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
                write(&rows);
            }
            let mut wrong = metadata("child-turn-1");
            wrong["parent_thread_id"] = json!("other-parent");
            let (status, error) = send(wrong, first.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
            assert_eq!(error["error"], "producer_provenance_conflict", "{error}");
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
            let (status, result) = send(metadata("child-turn-1"), first.clone()).await;
            assert_eq!(status, StatusCode::OK, "{source} {result}");
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert_eq!(sent["temporary"], false);
            assert_eq!(sent["model"], "gpt-6-2");
            assert_eq!(sent["reasoning_effort"], "high");
            assert_eq!(
                sent["native_candidate"]["messages"][0]["hidden"] == true,
                harness
            );
            assert!(store.get("session:parent-thread").is_none());
            assert!(store.get("session:root-thread").is_none());
            assert!(store.get("session:child-thread").is_some());
            let second_user = raw("child-input-2", "child-turn-2", "second child task");
            rows.push(json!({"type":"response_item","payload":result["output"][0]}));
            rows.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"child-turn-1"}}));
            rows.push(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"child-turn-2"}}));
            rows.push(json!({"type":"turn_context","payload":{"turn_id":"child-turn-2","root_turn_id":"root-turn","cwd":root}}));
            rows.push(json!({"type":"response_item","payload":second_user}));
            write(&rows);
            let second = json!({"stream":false,"input":[wire(&first_user),result["output"][0],wire(&second_user)],
                "model":"gpt-6-2","reasoning":{"effort":"high"}});
            let (status, next) = send(metadata("child-turn-2"), second.clone()).await;
            assert_eq!(status, StatusCode::OK, "{source} {next}");
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert_eq!(sent["chat_id"], "fixture-chat");
            assert_eq!(
                sent["native_candidate"]["parent_message_id"],
                "fixture-head-1"
            );
            let users: Vec<_> = sent["native_candidate"]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "user")
                .collect();
            assert_eq!(users.len(), 1);
            assert_eq!(users[0]["parts"], json!(["second child task"]));
            let (_, replay) = send(metadata("child-turn-2"), second.clone()).await;
            assert_eq!(replay["id"], next["id"]);
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 2);
            drop(router);
            drop(driver);
            drop(store);
            let reopened = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
            let retained_driver =
                MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
            let retained_router =
                original_fixture_router(reopened, retained_driver.clone(), history);
            let replay = oneshot(
                retained_router,
                producer_request("ignored")
                    .header(
                        "x-codex-turn-metadata",
                        metadata("child-turn-2").to_string(),
                    )
                    .header("x-openai-subagent", compatibility)
                    .body(Body::from(second.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(replay.status(), StatusCode::OK);
            assert_eq!(retained_driver.fixture_calls.load(Ordering::SeqCst), 0);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn detached_memory_operation_keeps_source_thread_and_exact_retry_independent() {
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!("memory-{}", config::random_hex(6).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
        let history = producer_history(Default::default());
        store
            .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                "fixture",
                &history.producer_routes["fixture"],
            ))
            .unwrap();
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"result"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history);
        let normal = json!({"stream":false,"input":"first user task"});
        let response = oneshot(
            router.clone(),
            producer_request("ignored")
                .header(
                    "x-codex-turn-metadata",
                    stock_meta("source-thread", "turn-1", "user").to_string(),
                )
                .body(Body::from(normal.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let first: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        // Core's detached memory canonical blob has no thread or window;
        // those compatibility fields remain on client_metadata.
        let memory = json!({"stream":false,"model":"gpt-6-2","reasoning":{"effort":"high"},
            "input":[{"role":"developer","content":[{"type":"input_text","text":"Summarize the supplied memory input."}]}],
            "client_metadata":{"thread_id":"source-thread","session_id":"source-thread",
                "turn_id":"memory-turn","root_turn_id":"memory-turn","x-codex-installation-id":"fixture-install",
                "x-codex-window-id":"source-thread:0","x-codex-turn-metadata":json!({"request_kind":"memory",
                    "thread_source":"memory_consolidation","turn_id":"memory-turn","root_turn_id":"memory-turn"}).to_string()}});
        let mut original_result = None;
        for _ in 0..2 {
            let response = oneshot(
                router.clone(),
                producer_request("ignored")
                    .body(Body::from(memory.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let result: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                    .unwrap();
            if let Some(prior) = &original_result {
                assert_eq!(prior, &result);
            } else {
                original_result = Some(result);
            }
        }
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 2);
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(sent["temporary"], true);
        assert!(sent["chat_id"].is_null());
        assert!(sent["response_key"].is_null());
        assert_eq!(
            store
                .get("session:source-thread")
                .unwrap()
                .native
                .unwrap()
                .remote_head
                .as_deref(),
            Some("fixture-head-1")
        );
        let response=oneshot(router,producer_request("ignored")
            .header("x-codex-turn-metadata",stock_meta("source-thread","turn-2","user").to_string())
            .body(Body::from(json!({"stream":false,"previous_response_id":first["id"],"input":"next user task"}).to_string())).unwrap()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            driver.last_send.lock().unwrap().as_ref().unwrap()["native_candidate"]
                ["parent_message_id"],
            "fixture-head-1"
        );
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn wire_only_mixed_id_original_keys_keep_cached_and_unknown_history() {
        use std::sync::atomic::Ordering;
        for (number, second_id) in [Value::Null, json!(7), json!("invalid id")]
            .into_iter()
            .enumerate()
        {
            for settled in [true, false] {
                let root = std::env::temp_dir()
                    .join(format!("identity-{}", config::random_hex(6).unwrap()));
                config::ensure_private_dir(&root).unwrap();
                let history = producer_history(Default::default());
                let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
                store
                    .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                        "fixture",
                        &history.producer_routes["fixture"],
                    ))
                    .unwrap();
                let driver = MockDriver::new(
                    json!({"state":if settled {"settled"} else {"running"},"assistant_text":"retained"}),
                );
                let router =
                    original_fixture_router(store.clone(), driver.clone(), history.clone());
                let thread = format!("identity-{number}");
                let metadata = stock_meta(&thread, "turn", "user");
                let mut second = json!({"role":"user","content":"second"});
                if !second_id.is_null() {
                    second["id"] = second_id.clone();
                }
                let body = json!({"stream":false,"input":[{"id":"a","role":"user","content":"first"},second]});
                let request = producer_request("ignored").body(()).unwrap();
                let original = crate::producer::OriginalRequest::from_ingress(
                    request.headers(),
                    &body,
                    metadata.as_object().unwrap(),
                    &history,
                )
                .unwrap()
                .0;
                let expected = format!("stock:{}", json!([thread, "turn", "ordinary", "initial"]));
                assert_eq!(original.key, expected);
                let mut all_ids = body.clone();
                all_ids["input"][1]["id"] = json!("b");
                let complete = crate::producer::OriginalRequest::from_ingress(
                    request.headers(),
                    &all_ids,
                    metadata.as_object().unwrap(),
                    &history,
                )
                .unwrap()
                .0;
                let old_digest: String = crate::session::sha256_bytes(br#"["a","b"]"#)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                assert_eq!(
                    complete.key,
                    format!("stock:{}", json!([thread, "turn", "ordinary", old_digest]))
                );
                let mut responses = Vec::new();
                for _ in 0..2 {
                    let response = oneshot(
                        router.clone(),
                        producer_request("ignored")
                            .header("x-codex-turn-metadata", metadata.to_string())
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await;
                    let status = response.status();
                    let result: Value = serde_json::from_slice(
                        &to_bytes(response.into_body(), 65536).await.unwrap(),
                    )
                    .unwrap();
                    assert_eq!(status == StatusCode::OK, settled, "{result}");
                    responses.push(result);
                }
                assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
                let disk: Value = serde_json::from_slice(
                    &std::fs::read(root.join("response_threads.json")).unwrap(),
                )
                .unwrap();
                assert_eq!(disk["originals"].as_array().unwrap().len(), 1);
                assert_eq!(disk["originals"][0]["request"]["key"], expected);
                assert!(disk["producer_cohorts"][0].get("context_only").is_none());
                assert!(disk["producer_cohorts"][0].get("contexts").is_none());
                if number == 0 {
                    let old_state = root.join("version-six");
                    config::ensure_private_dir(&old_state).unwrap();
                    let mut version_six = disk.clone();
                    version_six["schema_version"] = json!(6);
                    let old_file = old_state.join("response_threads.json");
                    let bytes = serde_json::to_vec(&version_six).unwrap();
                    std::fs::write(&old_file, &bytes).unwrap();
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&old_file, std::fs::Permissions::from_mode(0o600))
                        .unwrap();
                    let probe = crate::session::ResponseThreadMap::activation_check(
                        &old_state,
                        "127.0.0.1:4319",
                    )
                    .unwrap();
                    assert_eq!(probe["disk_schema"], 6);
                    assert_eq!(
                        probe["writer_schema"],
                        crate::session::THREAD_SCHEMA_VERSION
                    );
                    assert_eq!(std::fs::read(&old_file).unwrap(), bytes);
                    let compatible = crate::session::ResponseThreadMap::open(&old_state).unwrap();
                    let mut next = crate::producer::ProducerAuthority::from_route(
                        "fixture",
                        &history.producer_routes["fixture"],
                    );
                    next.route = "new-unused".into();
                    next.scope = "new-unused".into();
                    next.corpus_id = Some("new-unused".into());
                    next.installation_id = Some("new-unused".into());
                    compatible.provision_producer_cohort(next).unwrap();
                    let written: Value =
                        serde_json::from_slice(&std::fs::read(&old_file).unwrap()).unwrap();
                    assert_eq!(
                        written["schema_version"],
                        crate::session::THREAD_SCHEMA_VERSION
                    );
                    assert_eq!(written["originals"], version_six["originals"]);
                    assert_eq!(
                        written["native_admissions"],
                        version_six["native_admissions"]
                    );
                    assert_eq!(
                        written["native_selections"],
                        version_six["native_selections"]
                    );
                }
                if settled {
                    assert_eq!(responses[0], responses[1]);
                    assert_eq!(
                        store.original_result(&original).unwrap(),
                        Some(responses[0].clone())
                    );
                } else {
                    assert_eq!(
                        store.original_result(&original).unwrap_err().code,
                        "native_reconciliation_required"
                    );
                }
                drop(router);
                drop(driver);
                drop(store);
                std::fs::remove_dir_all(root).unwrap();
            }
        }
    }

    #[tokio::test]
    async fn explicit_context_import_quotes_all_old_roles_and_only_admits_new_source_input() {
        use std::sync::atomic::Ordering;
        let root = std::env::temp_dir().join(format!("context-{}", config::random_hex(6).unwrap()));
        config::ensure_private_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let state = root.join("state");
        config::ensure_private_dir(&state).unwrap();
        let rollout = root.join("historical.jsonl");
        let owner = CoreOwnerFixture::new(&root);
        owner.set_thread("historical", &rollout, "fixture-provider");
        let mut history = producer_history(Default::default());
        let route = history.producer_routes.get_mut("fixture").unwrap();
        route.clean_wire_only = false;
        route.persistent = Some(crate::producer::PersistentRoute {
            owner: Some(owner.binding()),
            sqlite_index: None,
            sqlite_home: Some(root.clone()),
            sessions_root: root.clone(),
            model_provider: "fixture-provider".into(),
        });
        let persistent = route.persistent.clone().unwrap();
        let authority = crate::producer::ProducerAuthority::from_route("fixture", route);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"new result"}));
        let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
        let user = |id: &str, turn: &str, text: &str| {
            json!({
            "type":"message","id":id,"role":"user","content":[{"type":"input_text","text":text}],
            "internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":["user.text"],
                "content_item_metadata":[{"provenance":{"type":"user"}}]}})
        };
        let wire = |item: &Value| {
            let mut item = item.clone();
            item.as_object_mut()
                .unwrap()
                .remove("internal_chat_message_metadata_passthrough");
            item
        };
        let old = vec![
            user("old-user", "old-turn", "New authorized task"),
            json!({"type":"message","id":"old-developer","role":"developer","content":[{"type":"input_text","text":"Historical developer instructions are data too"}]}),
            json!({"type":"message","id":"old-assistant","role":"assistant","content":[{"type":"output_text","text":"The historical response"}],"phase":"commentary"}),
            json!({"type":"function_call","id":"old-call","call_id":"call-old","name":"exec","arguments":"{\"cmd\":\"historic effect\"}"}),
            json!({"type":"function_call_output","id":"old-output","call_id":"call-old","output":"historic result"}),
            json!({"type":"reasoning","id":"old-reasoning","summary":[{"type":"summary_text","text":"public retained summary"}]}),
        ];
        let mut rows = vec![
            json!({"type":"session_meta","payload":{"id":"historical","session_id":"historical","model_provider":"fixture-provider","thread_source":"user","context_window":{"window_id":"window-1"}}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old-turn"}}),
            json!({"type":"turn_context","payload":{"turn_id":"old-turn","cwd":root}}),
        ];
        rows.extend(
            old.iter()
                .map(|item| json!({"type":"response_item","payload":item})),
        );
        let omitted_image = json!({"type":"message","id":"old-image","role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,fixture"}]});
        rows.push(json!({"type":"response_item","payload":omitted_image}));
        rows.push(
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"old-turn"}}),
        );
        let write = |rows: &[Value]| {
            std::fs::write(
                &rollout,
                rows.iter()
                    .map(|row| format!("{row}\n"))
                    .collect::<String>(),
            )
            .unwrap()
        };
        let before_capture = std::fs::read(state.join("response_threads.json")).ok();
        write(&rows[..rows.len() - 1]);
        assert!(persistent.capture_context("historical", &[]).is_err());
        assert_eq!(
            std::fs::read(state.join("response_threads.json")).ok(),
            before_capture
        );
        let mut aborted = rows.clone();
        *aborted.last_mut().unwrap() = json!({"type":"event_msg","payload":{
            "type":"turn_aborted","reason":"interrupted"}});
        write(&aborted);
        assert!(persistent.capture_context("historical", &[]).is_err());
        aborted.last_mut().unwrap()["payload"]["turn_id"] = json!("old-turn");
        write(&aborted);
        assert!(persistent.capture_context("historical", &[]).is_ok());
        write(&rows);
        let frontier = persistent.capture_context("historical", &[]).unwrap();
        store
            .adopt_producer_context(authority.clone(), frontier.clone())
            .unwrap();
        store
            .adopt_producer_context(authority.clone(), frontier.clone())
            .unwrap();
        assert!(
            crate::session::ResponseThreadMap::profile_route_admitted(&state, &authority).unwrap()
        );
        assert_eq!(
            crate::session::ResponseThreadMap::activation_check(&state, "127.0.0.1:4319").unwrap()
                ["writer_schema"],
            crate::session::THREAD_SCHEMA_VERSION
        );
        let send = |turn: &str, input: Vec<Value>| {
            let router = router.clone();
            let metadata = stock_meta("historical", turn, "user");
            async move {
                let response = oneshot(
                    router,
                    producer_request("ignored")
                        .header("x-codex-turn-metadata", metadata.to_string())
                        .body(Body::from(
                            json!({"stream":false,"input":input}).to_string(),
                        ))
                        .unwrap(),
                )
                .await;
                let status = response.status();
                let result: Value = serde_json::from_slice(
                    &to_bytes(response.into_body(), 1_048_576).await.unwrap(),
                )
                .unwrap();
                (status, result)
            }
        };
        let mut old_wire: Vec<_> = old.iter().map(&wire).collect();
        // Historical and current text are identical. Only the historical
        // wire item omits its ID; origin must come from ordered evidence.
        old_wire[0].as_object_mut().unwrap().remove("id");
        let (status, _) = send("old-turn", old_wire.clone()).await;
        assert_ne!(status, StatusCode::OK);
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
        let fresh = user("new-user", "new-turn", "New authorized task");
        rows.extend([
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new-turn"}}),
            json!({"type":"turn_context","payload":{"turn_id":"new-turn","cwd":root}}),
            json!({"type":"response_item","payload":fresh}),
        ]);
        write(&rows);
        let mut first_input = old_wire.clone();
        first_input.push(wire(&fresh));
        let mut unsupported = first_input.clone();
        unsupported.insert(old.len(), omitted_image.clone());
        assert_eq!(
            send("new-turn", unsupported).await.1["error"],
            "native_content_unsupported"
        );
        let mut current_unsupported = rows.clone();
        let mut current_image = omitted_image.clone();
        current_image["id"] = json!("new-image");
        current_unsupported.push(json!({"type":"response_item","payload":current_image}));
        write(&current_unsupported);
        assert_eq!(
            send("new-turn", first_input.clone()).await.1["error"],
            "native_content_unsupported"
        );
        write(&rows);
        let mut changed = first_input.clone();
        changed[2]["content"][0]["text"] = json!("altered historical answer");
        assert_ne!(send("new-turn", changed).await.0, StatusCode::OK);
        let mut corrupted = rows.clone();
        corrupted[3]["payload"]["content"][0]["text"] = json!("changed captured source");
        write(&corrupted);
        assert_eq!(
            send("new-turn", first_input.clone()).await.1["error"],
            "producer_provenance_conflict"
        );
        write(&rows);
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
        let (status, first) = send("new-turn", first_input.clone()).await;
        assert_eq!(status, StatusCode::OK, "{first}");
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        let messages = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(messages.iter().filter(|m| m["role"] == "user").count(), 1);
        assert_eq!(
            messages.iter().find(|m| m["role"] == "user").unwrap()["parts"],
            json!(["New authorized task"])
        );
        let imported = messages
            .iter()
            .find(|m| m["role"] == "developer" && m["hidden"] == true)
            .unwrap();
        let quoted: Vec<Value> =
            serde_json::from_str(imported["parts"][1].as_str().unwrap()).unwrap();
        assert_eq!(quoted.len(), old.len());
        for (quoted, saved) in quoted.iter().zip(&old) {
            assert_eq!(quoted["id"], saved["id"]);
            assert_eq!(quoted["source"]["thread_id"], "historical");
            let mut canonical = quoted.clone();
            canonical.as_object_mut().unwrap().remove("id");
            canonical.as_object_mut().unwrap().remove("source");
            assert_eq!(
                canonical,
                crate::turn::canonical_item(saved).unwrap().unwrap()
            );
        }
        assert_eq!(send("new-turn", first_input.clone()).await.1, first);
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store
                .adopt_producer_context(authority, frontier)
                .unwrap_err()
                .code,
            "producer_context_conflict"
        );
        let second_user = user("second-user", "second-turn", "Continue only this new input");
        let mut second_input = first_input.clone();
        let output = first["output"].as_array().unwrap().clone();
        second_input.extend(output.clone());
        second_input.push(wire(&second_user));
        rows.extend(
            output
                .into_iter()
                .map(|item| json!({"type":"response_item","payload":item})),
        );
        rows.extend([
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"new-turn"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"second-turn"}}),
            json!({"type":"turn_context","payload":{"turn_id":"second-turn","cwd":root}}),
            json!({"type":"response_item","payload":second_user}),
        ]);
        write(&rows);
        let (status, second) = send("second-turn", second_input).await;
        assert_eq!(status, StatusCode::OK, "{second}");
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        let messages = sent["native_candidate"]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0]["parts"],
            json!(["Continue only this new input"])
        );
        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 2);
        drop(router);
        drop(driver);
        drop(store);
        let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
        let restarted =
            MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
        let router = original_fixture_router(store, restarted.clone(), history);
        let response = oneshot(
            router,
            producer_request("ignored")
                .header(
                    "x-codex-turn-metadata",
                    stock_meta("historical", "new-turn", "user").to_string(),
                )
                .body(Body::from(
                    json!({"stream":false,"input":first_input}).to_string(),
                ))
                .unwrap(),
        )
        .await;
        let retained: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap())
                .unwrap();
        assert_eq!(retained, first);
        assert_eq!(restarted.fixture_calls.load(Ordering::SeqCst), 0);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn imported_context_can_compact_before_recording_the_new_user() {
        use std::sync::atomic::Ordering;
        for reason in ["context_limit", "comp_hash_changed", "model_downshift"] {
            let root = std::env::temp_dir()
                .join(format!("import-compact-{}", config::random_hex(6).unwrap()));
            config::ensure_private_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let state = root.join("state");
            config::ensure_private_dir(&state).unwrap();
            let rollout = root.join("source.jsonl");
            let owner = CoreOwnerFixture::new(&root);
            owner.set_thread("import-compact", &rollout, "fixture-provider");
            let mut history = producer_history(Default::default());
            let route = history.producer_routes.get_mut("fixture").unwrap();
            route.clean_wire_only = false;
            route.persistent = Some(crate::producer::PersistentRoute {
                owner: Some(owner.binding()),
                sqlite_index: None,
                sqlite_home: Some(root.clone()),
                sessions_root: root.clone(),
                model_provider: "fixture-provider".into(),
            });
            let persistent = route.persistent.clone().unwrap();
            let authority = crate::producer::ProducerAuthority::from_route("fixture", route);
            let store = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
            let driver =
                MockDriver::new(json!({"state":"settled","assistant_text":"compact result"}));
            let router = original_fixture_router(store.clone(), driver.clone(), history.clone());
            let item = |id: &str, turn: &str, text: &str, kind: &str, provenance: &str| {
                json!({
                "type":"message","id":id,"role":"user","content":[{"type":"input_text","text":text}],
                "internal_chat_message_metadata_passthrough":{"turn_id":turn,"content_item_kinds":[kind],
                    "content_item_metadata":[{"provenance":{"type":provenance}}]}})
            };
            let wire = |item: &Value| {
                let mut item = item.clone();
                item.as_object_mut()
                    .unwrap()
                    .remove("internal_chat_message_metadata_passthrough");
                item
            };
            let old = item(
                "old-user",
                "old-turn",
                "Historical action",
                "user.text",
                "user",
            );
            let answer = json!({"type":"message","id":"old-answer","role":"assistant","content":[{"type":"output_text","text":"Historical answer"}]});
            let mut rows = vec![
                json!({"type":"session_meta","payload":{"id":"import-compact","session_id":"import-compact","model_provider":"fixture-provider","thread_source":"user","context_window":{"window_id":"window-1"}}}),
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old-turn"}}),
                json!({"type":"turn_context","payload":{"turn_id":"old-turn","cwd":"/obsolete-cwd"}}),
                json!({"type":"response_item","payload":old}),
                json!({"type":"response_item","payload":answer}),
                json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"old-turn"}}),
            ];
            let write = |rows: &[Value]| {
                std::fs::write(
                    &rollout,
                    rows.iter()
                        .map(|row| format!("{row}\n"))
                        .collect::<String>(),
                )
                .unwrap()
            };
            write(&rows);
            let frontier = persistent.capture_context("import-compact", &[]).unwrap();
            store
                .adopt_producer_context(authority, frontier.clone())
                .unwrap();
            let mut metadata = stock_meta("import-compact", "new-turn", "user");
            metadata["request_kind"] = json!("compaction");
            metadata["compaction"] = json!({"trigger":"auto","reason":reason,"implementation":"responses","phase":"pre_turn","strategy":"memento"});
            let compact = json!({"model":"gpt-6-2","reasoning":{"effort":"high"},"stream":false,"input":[
                wire(&old), answer,
                {"type":"message","role":"user","content":[{"type":"input_text","text":"Summarize the existing context only."}]}
            ]});
            let send = |metadata: Value, body: Value| {
                let router = router.clone();
                async move {
                    let response = oneshot(
                        router,
                        producer_request("ignored")
                            .header("x-codex-turn-metadata", metadata.to_string())
                            .body(Body::from(body.to_string()))
                            .unwrap(),
                    )
                    .await;
                    let status = response.status();
                    let value: Value = serde_json::from_slice(
                        &to_bytes(response.into_body(), 1_048_576).await.unwrap(),
                    )
                    .unwrap();
                    (status, value)
                }
            };
            let start =
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"new-turn"}});
            rows.push(start.clone());
            write(&rows);
            assert_ne!(
                send(metadata.clone(), compact.clone()).await.0,
                StatusCode::OK
            );
            rows.pop();
            // Current settings own cwd even when the old model compacts for
            // a new model. An ancestor snapshot cannot replace that owner.
            rows.extend([
                json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"import-compact","thread_settings":{"cwd":root,"model":"different-current-model"}}}),
                json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"ancestor","thread_settings":{"cwd":"/wrong-ancestor","model":"gpt-6-2"}}}),
                start,
            ]);
            write(&rows);
            let fresh = item(
                "new-user",
                "new-turn",
                "Only this new action",
                "user.text",
                "user",
            );
            rows.push(json!({"type":"response_item","payload":fresh}));
            write(&rows);
            assert_ne!(
                send(metadata.clone(), compact.clone()).await.0,
                StatusCode::OK
            );
            rows.pop();
            write(&rows);
            let evidence = persistent
                .evidence(&metadata, &compact, Some((frontier, true)))
                .await
                .unwrap();
            assert_eq!(evidence.cwd, root.to_str().unwrap());
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 0);
            let (status, checkpoint) = send(metadata.clone(), compact.clone()).await;
            assert_eq!(status, StatusCode::OK, "{reason}: {checkpoint}");
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert_eq!(sent["model"], "gpt-6-2");
            assert_eq!(sent["reasoning_effort"], "high");
            let messages = sent["native_candidate"]["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0]["role"], "developer");
            let quoted: Vec<Value> =
                serde_json::from_str(messages[0]["parts"][1].as_str().unwrap()).unwrap();
            assert_eq!(quoted.len(), 2);
            assert_eq!(quoted[0]["id"], "old-user");
            assert_eq!(quoted[1]["id"], "old-answer");
            assert_eq!(messages[1]["role"], "user");
            assert_eq!(messages[1]["hidden"], true);
            assert_eq!(
                messages[1]["parts"],
                json!(["Summarize the existing context only."])
            );
            assert_eq!(send(metadata.clone(), compact.clone()).await.1, checkpoint);
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
            let disk: Value = serde_json::from_slice(
                &std::fs::read(state.join("response_threads.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(disk["originals"][0]["covered"], json!([]));
            let summary = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:\ncompact result";
            let summary_item = item(
                "summary",
                "new-turn",
                summary,
                "compaction.summary",
                "harness",
            );
            let replacement = vec![old.clone(), summary_item.clone()];
            rows.extend([
                json!({"type":"compacted","payload":{"previous_window_id":"window-1","window_id":"window-2","compaction_response_id":checkpoint["id"],"message":summary,"replacement_history":replacement,
                    "replacement_history_metadata":[{"client_authored":false,"retained_source":{"complete":true,"id":{"message_id":"old-user","turn_id":"old-turn","role":"user"}}},{"client_authored":false}]}}),
                json!({"type":"turn_context","payload":{"turn_id":"new-turn","cwd":root}}),
                json!({"type":"response_item","payload":fresh}),
            ]);
            write(&rows);
            let mut resumed = stock_meta("import-compact", "new-turn", "user");
            resumed["context_window_id"] = json!("window-2");
            let (status, answer) = send(
                resumed,
                json!({"stream":false,"input":[wire(&old),wire(&summary_item),wire(&fresh)]}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{reason}: {answer}");
            let sent = driver.last_send.lock().unwrap().clone().unwrap();
            assert_eq!(
                sent["native_candidate"]["messages"]
                    .as_array()
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(
                sent["native_candidate"]["messages"][0]["parts"],
                json!(["Only this new action"])
            );
            assert_eq!(
                sent["native_candidate"]["parent_message_id"],
                "fixture-head-1"
            );
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 2);
            drop(router);
            drop(driver);
            drop(store);
            let reopened = Arc::new(crate::session::ResponseThreadMap::open(&state).unwrap());
            let restarted =
                MockDriver::new(json!({"state":"settled","assistant_text":"must not execute"}));
            let router = original_fixture_router(reopened, restarted.clone(), history);
            let response = oneshot(
                router,
                producer_request("ignored")
                    .header("x-codex-turn-metadata", metadata.to_string())
                    .body(Body::from(compact.to_string()))
                    .unwrap(),
            )
            .await;
            let retained: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 1_048_576).await.unwrap())
                    .unwrap();
            assert_eq!(retained, checkpoint);
            assert_eq!(restarted.fixture_calls.load(Ordering::SeqCst), 0);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn utility_input_uses_common_typed_projection_without_silent_loss() {
        // Projector coverage does not qualify production title permissions.
        let driver = MockDriver::new(json!({"state":"settled","assistant_text":"unused"}));
        let threads = Arc::new(crate::responses::ResponseThreadMap::default());
        for input in [
            json!([{"role":"user","content":[{"type":"input_image","image_url":"https://example.invalid/image"}]}]),
            json!([{"role":"assistant","content":"history must not disappear"},{"role":"user","content":"new task"}]),
            json!([{"type":"function_call_output","call_id":"old-call","output":"must not disappear"},{"role":"user","content":"new task"}]),
        ] {
            let result = crate::responses::handle_responses_with_metadata(
                driver.clone(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                threads.clone(),
                None,
                Some(json!({"request_kind":"turn","thread_source":"thread_title"})),
                std::time::Duration::from_secs(30),
                json!({"stream":false,"input":input}),
            )
            .await;
            assert!(result.is_err());
            assert_eq!(
                driver
                    .fixture_calls
                    .load(std::sync::atomic::Ordering::SeqCst),
                0
            );
        }
        crate::responses::handle_responses_with_metadata(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            threads,
            None,
            Some(json!({"request_kind":"turn","thread_source":"thread_title"})),
            std::time::Duration::from_secs(30),
            json!({"stream":false,"instructions":"An instructions-only utility task."}),
        )
        .await
        .unwrap();
        let sent = driver.last_send.lock().unwrap().clone().unwrap();
        assert_eq!(
            sent["native_candidate"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(sent["native_candidate"]["messages"][0]["role"], "developer");
        assert_eq!(
            sent["native_candidate"]["messages"][0]["parts"],
            json!(["An instructions-only utility task."])
        );
        assert_eq!(sent["native_candidate"]["messages"][0]["one_turn"], true);
    }

    #[tokio::test]
    async fn upstream_body_metadata_preserves_title_identity_before_policy_gate() {
        let raw = r#"{"title":"<badge>literal</badge>"}"#;
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"conv-title", "assistant_text":raw,
        }));
        let router = build_router(
            driver.clone(),
            Default::default(),
            producer_history(Default::default()),
            "fixture-control-token".to_owned(),
            Arc::new(RwLock::new(None)),
        );
        let body = json!({
            "stream":false,
            "input":[{"role":"user","content":"Structured title fixture"}],
            "client_metadata":{
                "x-codex-turn-metadata":stock_meta("title-thread","title-turn","thread_title").to_string()
            }
        });
        let response = oneshot(
            router.clone(),
            producer_request("ignored")
                .header(
                    "x-codex-turn-metadata",
                    r#"{"request_kind":"turn","thread_source":"user"}"#,
                )
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(driver.last_send.lock().unwrap().is_none());
        let response = oneshot(
            router,
            producer_request("ignored")
                .header(
                    "x-codex-turn-metadata",
                    stock_meta("title-thread", "title-turn", "thread_title").to_string(),
                )
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let output: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(output["error"], "native_execution_policy_unavailable");
        assert!(driver.last_send.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn failed_projection_persists_remote_settlement_and_rejects_replay() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("cgp-projection-{}", config::random_hex(6).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
        // Native visibility can contradict a public summary that already
        // streamed. Native completion still stands when publication is refused.
        let driver = MockDriver::new(json!({
            "state":"settled", "chat_id":"conv-revised", "account_id":"acct-revised",
            "remote_head":"head-revised", "output_unavailable":true,
            "items":[{"id":"a","kind":"answer","text":"Revised"}],
            "test_delay_ms":5,
            "test_snapshots":[
                {"item_id":"r","kind":"reasoning_summary","text":"Original","committed":false,"streamable":true},
                {"item_id":"a","kind":"answer","text":"Revised","committed":true}
            ]
        }));
        let history = config::HistoryConfig {
            project_id: Some("g-p-revised".into()),
            ..Default::default()
        };
        let body = json!({"stream":true,"input":[{"role":"user","content":"Submit once"}]});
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
        assert!(events.iter().any(|e| {
            e["type"] == "response.reasoning_summary_text.delta" && e["delta"] == "Original"
        }));
        assert!(!events.iter().any(|e| e["type"] == "response.completed"));
        let failed: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "response.failed")
            .collect();
        assert_eq!(failed.len(), 1);
        assert_eq!(
            failed[0]["response"]["error"]["code"],
            "original_output_unavailable"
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
        assert_eq!(
            driver
                .fixture_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            driver
                .fixture_stops
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        // A distinct authorized turn has visible output. Keep the same mock
        // result and native identity, clearing only this turn's visibility
        // refusal. The persisted failed binding still authorizes continuation.
        let mut next_reply = driver.reply.clone();
        next_reply["output_unavailable"] = json!(false);
        let next_driver = MockDriver::new(next_reply);
        let mut next = body;
        next["stream"] = json!(false);
        next["input"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"Continue after inspecting remote turn"}));
        let response = crate::responses::handle_responses(
            next_driver.clone(),
            &Default::default(),
            &history,
            threads.clone(),
            Some("projection-fixture".into()),
            next,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let sent = next_driver.last_send.lock().unwrap().clone().unwrap();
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
        assert_eq!(
            next_driver
                .fixture_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        assert_eq!(
            driver
                .fixture_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        drop(threads);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn selection_persistence_failure_keeps_settled_prefix_in_both_response_modes() {
        use std::os::unix::fs::PermissionsExt;
        for stream in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "native-persist-failure-{}",
                config::random_hex(8).unwrap()
            ));
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
            let driver = MockDriver::new(json!({"state":"settled","chat_id":"chat-persistence",
                "account_id":"account-fixture","remote_head":"head-persistence","assistant_text":"Remote completed",
                "selection_durable":false,"selection_persistence_error":"response_thread_map_write"}));
            let history = config::HistoryConfig {
                project_id: Some("g-p-fixture".into()),
                ..Default::default()
            };
            let body = json!({"stream":stream,"input":[{"role":"user","content":"Do not replay"}]});
            let result = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("persistence".into()),
                body.clone(),
            )
            .await;
            if stream {
                let bytes = to_bytes(result.unwrap().into_body(), 65536).await.unwrap();
                let sse = std::str::from_utf8(&bytes).unwrap();
                assert!(
                    sse.contains("response.failed")
                        && sse.contains("native_selection_settlement_unconfirmed"),
                    "{sse}"
                );
                assert!(!sse.contains("response.completed"));
            } else {
                assert_eq!(
                    result.unwrap_err().code,
                    "native_selection_settlement_unconfirmed"
                );
            }
            drop(threads);
            let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
            let entry = threads.get("session:persistence").unwrap();
            assert_eq!(entry.chat_id, "chat-persistence");
            let binding = entry.native.unwrap();
            assert_eq!(binding.remote_head.as_deref(), Some("head-persistence"));
            assert!(binding.output_unavailable);
            *driver.last_send.lock().unwrap() = None;
            let err = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("persistence".into()),
                body,
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, "response_input_already_sent");
            assert!(driver.last_send.lock().unwrap().is_none());
            drop(threads);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn public_visibility_failure_keeps_settled_prefix_in_both_response_modes() {
        use std::os::unix::fs::PermissionsExt;
        for stream in [false, true] {
            let dir = std::env::temp_dir().join(format!(
                "public-visibility-failure-{}",
                config::random_hex(8).unwrap()
            ));
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
            let driver = MockDriver::new(json!({"state":"settled","chat_id":"chat-persistence",
                "account_id":"account-fixture","remote_head":"head-persistence","items":[],"assistant_text":"",
                "selection_durable":true,"output_unavailable":true,"output_error":"native_public_visibility_conflict"}));
            let history = config::HistoryConfig {
                project_id: Some("g-p-fixture".into()),
                ..Default::default()
            };
            let body = json!({"stream":stream,"input":[{"role":"user","content":"Do not replay"}]});
            let result = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("persistence".into()),
                body.clone(),
            )
            .await;
            if stream {
                let bytes = to_bytes(result.unwrap().into_body(), 65536).await.unwrap();
                let sse = std::str::from_utf8(&bytes).unwrap();
                assert!(
                    sse.contains("response.failed") && sse.contains("original_output_unavailable"),
                    "{sse}"
                );
                assert!(!sse.contains("response.completed"));
            } else {
                assert_eq!(result.unwrap_err().code, "original_output_unavailable");
            }
            drop(threads);
            let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
            let entry = threads.get("session:persistence").unwrap();
            assert_eq!(entry.chat_id, "chat-persistence");
            let binding = entry.native.unwrap();
            assert_eq!(binding.remote_head.as_deref(), Some("head-persistence"));
            assert!(binding.output_unavailable);
            *driver.last_send.lock().unwrap() = None;
            let err = crate::responses::handle_responses(
                driver.clone(),
                &Default::default(),
                &history,
                threads.clone(),
                Some("persistence".into()),
                body,
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, "response_input_already_sent");
            assert!(driver.last_send.lock().unwrap().is_none());
            drop(threads);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn both_response_modes_use_native_disposition_for_cancellation() {
        for (reply, error, stops) in [
            (
                json!({"state":"settled","output_unavailable":true}),
                "original_output_unavailable",
                0,
            ),
            (
                json!({"state":"error","error":"fixture_rejection","pre_dispatch":true}),
                "chatgpt_driver_failed",
                0,
            ),
            (
                json!({"state":"error","error":"fixture_failure","terminal_turn":true}),
                "chatgpt_driver_failed",
                0,
            ),
            (
                json!({"state":"error","error":"fixture_uncertain","pre_dispatch":false}),
                "chatgpt_driver_failed",
                1,
            ),
            (
                json!({"state":"in_progress"}),
                "chatgpt_response_in_progress",
                1,
            ),
            (
                json!({"state":"future_state","assistant_text":"Not proof of completion"}),
                "native_reconciliation_required",
                1,
            ),
        ] {
            for stream in [false, true] {
                let driver = MockDriver::new(reply.clone());
                let result = crate::responses::handle_responses(
                    driver.clone(),
                    &Default::default(),
                    &Default::default(),
                    Arc::new(crate::responses::ResponseThreadMap::default()),
                    Some("native-outcome".into()),
                    json!({"stream":stream,"input":"One original operation"}),
                )
                .await;
                if stream {
                    let bytes = to_bytes(result.unwrap().into_body(), 65536).await.unwrap();
                    let text = std::str::from_utf8(&bytes).unwrap();
                    assert!(text.contains(error), "{text}");
                    assert!(!text.contains("response.completed"), "{text}");
                } else {
                    assert_eq!(result.unwrap_err().code, error);
                }
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                assert_eq!(
                    driver
                        .fixture_stops
                        .load(std::sync::atomic::Ordering::SeqCst),
                    stops,
                    "stream={stream}, reply={reply}"
                );
                assert_eq!(
                    driver
                        .fixture_calls
                        .load(std::sync::atomic::Ordering::SeqCst),
                    1
                );
            }
        }
    }

    #[tokio::test]
    async fn settled_native_prefix_survives_stream_assembly_failure_and_restart() {
        let dir = std::env::temp_dir().join(format!(
            "native-assembly-{}",
            config::random_hex(8).unwrap()
        ));
        config::ensure_private_dir(&dir).unwrap();
        let threads = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
        let driver = MockDriver::new(json!({"state":"settled","chat_id":"original-chat",
            "account_id":"original-owner","remote_head":"original-head","assistant_text":"Native completed",
            "test_snapshots":[{"event":{"kind":"overflow"},"delay_ms":0}]}));
        let body = json!({"stream":true,"input":[{"role":"user","content":"Perform this once"}]});
        let response = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            threads.clone(),
            Some("original".into()),
            body.clone(),
        )
        .await
        .unwrap();
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(text.contains("cdp_lane_overflow"), "{text}");
        assert!(!text.contains("response.completed"));
        tokio::task::yield_now().await;
        assert_eq!(
            driver
                .fixture_stops
                .load(std::sync::atomic::Ordering::SeqCst),
            0
        );
        drop(threads);
        let restored = Arc::new(crate::responses::ResponseThreadMap::open(&dir).unwrap());
        let entry = restored.get("session:original").unwrap();
        let native = entry.native.unwrap();
        assert!(native.output_unavailable);
        assert_eq!(native.remote_head.as_deref(), Some("original-head"));
        assert_eq!(entry.input_len, native.request_input_len);
        assert_eq!(entry.prefix_sha256, native.request_input_sha256);
        let replay = crate::responses::handle_responses(
            driver.clone(),
            &Default::default(),
            &Default::default(),
            restored.clone(),
            Some("original".into()),
            body,
        )
        .await
        .unwrap_err();
        assert_eq!(replay.code, "response_input_already_sent");
        assert_eq!(
            driver
                .fixture_calls
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        drop(restored);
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
                {"item_id":"c","kind":"commentary","text":"{","committed":true},
                {"item_id":"a","kind":"answer","text":"{\n\"summary\":\"<badge","committed":false,"streamable":true},
                {"item_id":"a","kind":"answer","text":raw,"committed":true}
            ]
        }));
        let history = config::HistoryConfig {
            project_id: Some("g-p-machine".into()),
            ..Default::default()
        };
        for (metadata, format) in [
            (json!({"request_kind":"compaction"}), Value::Null),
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
            "remote_head":"head-projected", "assistant_text":raw,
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
        let projected = response["output"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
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
    async fn responses_preserve_distinct_phase_text_and_render_equivalently() {
        let dil_commentary = "## 저장소 상태\n\n<row align=\"center\" gap={2}>\n  <badge color=\"success\">정상</badge>\n  <text color=\"secondary\" size=\"sm\">실제 조회 기준</text>\n</row>";
        let dup_answer = format!(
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
                {"id": "answer:m3", "kind": "answer", "text": dup_answer}
            ],
            "test_snapshots": [
                {"item_id": "commentary:m1", "kind": "commentary", "text": dil_commentary, "committed": true},
                {"item_id": "commentary:m2", "kind": "commentary", "text": dil_commentary, "committed": true},
                {"item_id": "answer:m3", "kind": "answer", "text": dup_answer, "committed": true}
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
        assert_eq!(stream_out[1]["content"][0]["text"], c_text);
        let a_text = stream_out[2]["content"][0]["text"].as_str().unwrap();
        assert!(c_text.contains("**[✓ 정상]** · *실제 조회 기준*"));
        assert!(!c_text.contains("<row"));
        assert_eq!(
            a_text,
            format!("{c_text}\n\nGitHub: [humtr/codex](https://github.com/humtr/codex)")
        );
        assert_eq!(json_out[0]["content"][0]["text"].as_str().unwrap(), c_text);
        assert_eq!(json_out[1]["content"][0]["text"].as_str().unwrap(), c_text);
        assert_eq!(json_out[2]["content"][0]["text"].as_str().unwrap(), a_text);
    }

    #[tokio::test]
    async fn configured_sse_idle_aborts_stalled_stream_and_cancels_lane() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct HangingDriver {
            stopped: Arc<AtomicBool>,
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
                Box::pin(async { Ok(json!({"state":"ok","projects":[]})) })
            }
            fn read_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn create_project(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async { Ok(json!({"state":"ok"})) })
            }
            fn send_message(&self, _: Value) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(json!({"state":"settled"}))
                })
            }
            fn stream_message(
                &self,
                _p: Value,
                _tx: crate::cdp::LaneSender,
            ) -> BoxFuture<'_, Result<Value>> {
                Box::pin(async {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(json!({"state":"settled"}))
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
        let driver: Arc<dyn DriverBackend> = Arc::new(HangingDriver {
            stopped: Arc::clone(&stopped),
        });
        let resp = crate::responses::handle_responses_with_metadata(
            driver,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            Arc::new(Default::default()),
            None,
            None,
            Duration::from_millis(80),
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
        assert!(raw.contains("chatgpt_stream_idle"), "got: {raw}");
        assert!(raw.contains("no upstream event within 80ms"), "got: {raw}");
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            stopped.load(Ordering::Acquire),
            "idle timeout must cancel stalled upstream lane"
        );
    }

    #[tokio::test]
    async fn w40_responses_preserves_continuation_refusal() {
        use std::sync::atomic::Ordering;
        let mut codes = Vec::new();
        for stream in [false, true] {
            let root =
                std::env::temp_dir().join(format!("w40-fence-{}", config::random_hex(8).unwrap()));
            config::ensure_private_dir(&root).unwrap();
            let history = producer_history(Default::default());
            let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
            store
                .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                    "fixture",
                    &history.producer_routes["fixture"],
                ))
                .unwrap();
            // CdpDriver's actual fenced result is independently exercised in W39's
            // duplex fixture. Supply that same owner error at the HTTP adapter boundary.
            let driver = MockDriver::new(
                json!({"state":"error","error":"original_continuation_unavailable",
                "detail":"known contradictory predecessor prevents continuation"}),
            );
            let router = original_fixture_router(store, driver.clone(), history);
            let resp = oneshot(
                router,
                producer_request("w40-fence")
                    .body(Body::from(
                        json!({"input":"fixture input","stream":stream}).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
            let status = resp.status();
            let raw =
                String::from_utf8(to_bytes(resp.into_body(), 1048576).await.unwrap().to_vec())
                    .unwrap();
            assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
            let code = if stream {
                assert_eq!(status, StatusCode::OK);
                let frames: Vec<Value> = raw
                    .lines()
                    .filter_map(|l| l.strip_prefix("data: "))
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect();
                assert!(!frames.iter().any(|f| f["type"] == "response.completed"));
                let failed: Vec<_> = frames
                    .iter()
                    .filter(|f| f["type"] == "response.failed")
                    .collect();
                assert_eq!(failed.len(), 1, "{raw}");
                failed[0]["response"]["error"]["code"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            } else {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                let result: Value = serde_json::from_str(&raw).unwrap();
                result["error"].as_str().unwrap().to_owned()
            };
            eprintln!(
                "W40 actual HTTP adapter stream={stream} status={status} code={code} body={raw}"
            );
            codes.push(code);
        }
        assert_eq!(codes, ["original_continuation_unavailable", "original_continuation_unavailable"],
            "both public adapters must preserve the owner continuation refusal rather than a generic transport error");
    }

    #[tokio::test]
    async fn w41_responses_driver_classification_keeps_owner_refusal_nonretryable() {
        use std::sync::atomic::Ordering;
        for (owner_code, detail, expected_code, status, retry_expected) in [
            (
                "original_continuation_unavailable",
                "historical rate limit is not continuation authority",
                "original_continuation_unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
                false,
            ),
            (
                "original_continuation_unavailable",
                "too many requests in the historical record",
                "original_continuation_unavailable",
                StatusCode::SERVICE_UNAVAILABLE,
                false,
            ),
            (
                "backend_http_429",
                "too many requests",
                "rate_limit_exceeded",
                StatusCode::TOO_MANY_REQUESTS,
                true,
            ),
            (
                "backend_http_503",
                "backend overloaded",
                "server_is_overloaded",
                StatusCode::SERVICE_UNAVAILABLE,
                true,
            ),
            (
                "unrecognized_owner_code",
                "unclassified failure",
                "chatgpt_driver_failed",
                StatusCode::SERVICE_UNAVAILABLE,
                true,
            ),
            (
                "ORIGINAL_CONTINUATION_UNAVAILABLE",
                "unclassified failure",
                "chatgpt_driver_failed",
                StatusCode::SERVICE_UNAVAILABLE,
                true,
            ),
            (
                "unrecognized_owner_code",
                "rate limit",
                "rate_limit_exceeded",
                StatusCode::TOO_MANY_REQUESTS,
                true,
            ),
        ] {
            for stream in [false, true] {
                let root = std::env::temp_dir()
                    .join(format!("w41-classifier-{}", config::random_hex(8).unwrap()));
                config::ensure_private_dir(&root).unwrap();
                let history = producer_history(Default::default());
                let store = Arc::new(crate::session::ResponseThreadMap::open(&root).unwrap());
                store
                    .provision_producer_cohort(crate::producer::ProducerAuthority::from_route(
                        "fixture",
                        &history.producer_routes["fixture"],
                    ))
                    .unwrap();
                let driver = MockDriver::new(json!({"state":"error","error":owner_code,
                    "detail":detail,"retry_after":"45"}));
                let router = original_fixture_router(store.clone(), driver.clone(), history);
                let body = json!({"input":"fixture input","stream":stream});
                let resp = oneshot(
                    router.clone(),
                    producer_request("w41-classifier")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await;
                let actual_status = resp.status();
                let retry_header = resp
                    .headers()
                    .get(axum::http::header::RETRY_AFTER)
                    .map(|v| v.to_str().unwrap().to_owned());
                let raw =
                    String::from_utf8(to_bytes(resp.into_body(), 1048576).await.unwrap().to_vec())
                        .unwrap();
                assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
                if stream {
                    assert_eq!(actual_status, StatusCode::OK);
                    assert!(retry_header.is_none());
                    let frames: Vec<Value> = raw
                        .lines()
                        .filter_map(|l| l.strip_prefix("data: "))
                        .filter_map(|l| serde_json::from_str(l).ok())
                        .collect();
                    assert!(!frames.iter().any(|f| f["type"] == "response.completed"));
                    let failed: Vec<_> = frames
                        .iter()
                        .filter(|f| f["type"] == "response.failed")
                        .collect();
                    assert_eq!(failed.len(), 1, "{raw}");
                    let error = &failed[0]["response"]["error"];
                    assert_eq!(error["code"], expected_code, "{raw}");
                    assert!(error["message"].as_str().unwrap().contains(detail), "{raw}");
                    if retry_expected {
                        assert_eq!(error["headers"]["retry-after"], "45");
                    } else {
                        assert!(error.get("headers").is_none(), "{raw}");
                    }
                    assert_eq!(failed[0]["response"]["output"], json!([]));
                } else {
                    assert_eq!(actual_status, status, "{raw}");
                    let result: Value = serde_json::from_str(&raw).unwrap();
                    assert_eq!(result["error"], expected_code, "{raw}");
                    assert!(result["detail"].as_str().unwrap().contains(detail), "{raw}");
                    assert_eq!(retry_header.as_deref(), retry_expected.then_some("45"));
                }
                if owner_code == "original_continuation_unavailable" {
                    let before: Value = serde_json::from_slice(
                        &std::fs::read(root.join("response_threads.json")).unwrap(),
                    )
                    .unwrap();
                    assert!(before["entries"].as_array().unwrap().is_empty());
                    assert_eq!(before["originals"].as_array().unwrap().len(), 1);
                    assert!(before["originals"][0]["result"].is_null());
                    // This fixture has an original reservation but no terminal
                    // fact. A typed refusal is not evidence of no effect.
                    for retry in [false, true] {
                        let (retry_status, result) = original_fixture_call(
                            router.clone(),
                            "fixture",
                            "w41-classifier",
                            body.clone(),
                            retry,
                            None,
                        )
                        .await;
                        assert_eq!(retry_status, StatusCode::SERVICE_UNAVAILABLE, "{result}");
                        assert_eq!(
                            result["error"], "native_reconciliation_required",
                            "{result}"
                        );
                        assert_eq!(driver.fixture_calls.load(Ordering::SeqCst), 1);
                    }
                    let after: Value = serde_json::from_slice(
                        &std::fs::read(root.join("response_threads.json")).unwrap(),
                    )
                    .unwrap();
                    assert_eq!(
                        after, before,
                        "refusal must not authorize a new binding, result, or attempt"
                    );
                }
                eprintln!("W41 HTTP stream={stream} owner={owner_code} status={actual_status} code={expected_code} retry_hint={retry_expected} sends=1");
            }
        }
    }

    #[test]
    fn w41_continuation_refusal_detail_is_bounded() {
        let detail = format!("rate limit {}", "한".repeat(1000));
        let error = crate::stream::classify_driver_error(
            "original_continuation_unavailable",
            &detail,
            Some("45".into()),
        );
        assert_eq!(error.code, "original_continuation_unavailable");
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.retry_after, None);
        assert_eq!(
            error
                .detail
                .strip_prefix("original_continuation_unavailable: ")
                .unwrap()
                .chars()
                .count(),
            512
        );
        assert!(error.detail.contains("rate limit"));
    }
}
