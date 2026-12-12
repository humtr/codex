use crate::paths::ExtPaths;
use crate::profiles::{effective_current_profile, list_profiles, resolve_profile, ProfileTarget};
use codex_daemon_client::{
    daemon_restart_via_cli, daemon_start_via_cli, daemon_stop_via_cli, daemon_version_via_cli,
    DaemonClient, DaemonError, ThreadSummary,
};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

fn daemon_usage() -> &'static str {
    "usage:\n  \
     cdx daemon status [--profile NAME | --all] [--json]\n  \
     cdx daemon start [--profile NAME] [--json]\n  \
     cdx daemon stop [--profile NAME | --all] [--force] [--json]\n  \
     cdx daemon restart [--profile NAME] [--force] [--json]\n  \
     cdx daemon interrupt (<THREAD_ID> | --all-active) [--profile NAME] [--json]\n  \
     cdx daemon unload (<THREAD_ID> | --all-idle | --all) [--profile NAME] [--force] [--json]"
}

pub fn format_thread_summary_line(t: &ThreadSummary) -> String {
    let flags = if t.active_flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", t.active_flags.join(","))
    };
    let name = t
        .name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" \"{}\"", s.trim()))
        .unwrap_or_default();
    let cwd = t
        .cwd
        .as_deref()
        .map(|s| format!(" cwd={s}"))
        .unwrap_or_default();
    format!("{} ({}{flags}){name}{cwd}", t.id, t.status_type)
}

fn resolve_target_profiles(
    paths: &ExtPaths,
    profile_opt: Option<&str>,
    all: bool,
) -> Result<Vec<ProfileTarget>, String> {
    if all && profile_opt.is_some() {
        return Err("cannot combine --all with --profile".to_owned());
    }
    if all {
        let items = list_profiles(paths, false)?;
        let mut targets = Vec::with_capacity(items.len());
        for item in items {
            targets.push(resolve_profile(paths, &item.name)?);
        }
        return Ok(targets);
    }
    let name = match profile_opt {
        Some(p) => p.to_owned(),
        None => effective_current_profile(paths)?,
    };
    Ok(vec![resolve_profile(paths, &name)?])
}

fn inspect_loaded_threads(
    paths: &ExtPaths,
    codex_home: &Path,
) -> Result<Option<Vec<ThreadSummary>>, String> {
    let mut client = match DaemonClient::connect(
        codex_home,
        &paths.tmpdir,
        DAEMON_CONNECT_TIMEOUT,
        "codex-ext",
        env!("CARGO_PKG_VERSION"),
    ) {
        Ok(c) => c,
        Err(DaemonError::SocketNotFound(_)) => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    let ids = match client.loaded_threads() {
        Ok(ids) => ids,
        Err(err) => {
            client.close();
            return Err(format!("thread/loaded/list failed: {err}"));
        }
    };
    let mut threads = Vec::with_capacity(ids.len());
    for id in ids {
        match client.read_thread(&id, false) {
            Ok(summary) => threads.push(summary),
            Err(err) => {
                client.close();
                return Err(format!("thread/read({id}) failed: {err}"));
            }
        }
    }
    client.close();
    Ok(Some(threads))
}

fn extract_active_turn_id(thread_raw: &Value) -> Option<String> {
    let turns = thread_raw
        .get("thread")
        .and_then(|t| t.get("turns"))
        .or_else(|| thread_raw.get("turns"))
        .and_then(Value::as_array)?;
    for turn in turns.iter().rev() {
        let status = turn.get("status").and_then(Value::as_str).unwrap_or("");
        if matches!(status, "inProgress" | "in_progress") {
            if let Some(id) = turn.get("id").and_then(Value::as_str) {
                return Some(id.to_owned());
            }
        }
    }
    None
}

pub fn run_daemon_cli(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(daemon_usage().to_owned());
    };
    let rest = &args[1..];
    match sub {
        "status" => run_status(paths, rest),
        "start" => run_start(paths, rest),
        "stop" => run_stop(paths, rest),
        "restart" => run_restart(paths, rest),
        "interrupt" => run_interrupt(paths, rest),
        "unload" => run_unload(paths, rest),
        "--help" | "-h" | "help" => {
            println!("{}", daemon_usage());
            Ok(0)
        }
        other => Err(format!(
            "unknown daemon subcommand '{other}'\n{}",
            daemon_usage()
        )),
    }
}

fn run_status(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut profile: Option<String> = None;
    let mut all = false;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--profile requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--all" => {
                all = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => return Err(format!("unknown option for daemon status: {other}")),
        }
    }

    let targets = resolve_target_profiles(paths, profile.as_deref(), all)?;
    let mut reports = Vec::with_capacity(targets.len());
    for target in &targets {
        let codex_home = target.codex_home(paths);
        let shared = (target != &ProfileTarget::Default).then_some(paths.shared_home.as_path());
        let version_info = daemon_version_via_cli(&paths.codex_bin, &codex_home, shared).ok();
        let loaded = inspect_loaded_threads(paths, &codex_home);
        let (running, pid, cli_ver, daemon_ver) = match &version_info {
            Some(v) => (
                v.status == "running" || v.pid.is_some(),
                v.pid,
                v.cli_version.clone(),
                v.app_server_version.clone(),
            ),
            None => (false, None, None, None),
        };
        let (threads, inspect_err) = match loaded {
            Ok(Some(list)) => (list, None),
            Ok(None) => (Vec::new(), None),
            Err(e) => (Vec::new(), Some(e)),
        };
        let active_count = threads.iter().filter(|t| t.is_active()).count();
        reports.push(json!({
            "profile": target.name(),
            "codex_home": codex_home.display().to_string(),
            "running": running || !threads.is_empty(),
            "pid": pid,
            "cli_version": cli_ver,
            "daemon_version": daemon_ver,
            "loaded_threads": threads,
            "active_count": active_count,
            "inspect_error": inspect_err,
        }));
    }

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&reports).map_err(|e| format!("json error: {e}"))?
        );
        return Ok(0);
    }

    for r in &reports {
        let name = r["profile"].as_str().unwrap_or("-");
        let running = r["running"].as_bool().unwrap_or(false);
        let pid_str = r["pid"]
            .as_u64()
            .map(|p| format!(" (pid {p})"))
            .unwrap_or_default();
        let active = r["active_count"].as_u64().unwrap_or(0);
        let loaded = r["loaded_threads"].as_array().map(Vec::len).unwrap_or(0);
        println!(
            "{name:<16} state={}{pid_str}  loaded={loaded}  active={active}",
            if running { "running" } else { "stopped" }
        );
        if let Some(err) = r["inspect_error"].as_str() {
            println!("  inspect_error: {err}");
        }
        if let Some(arr) = r["loaded_threads"].as_array() {
            for item in arr {
                if let Ok(summary) = serde_json::from_value::<ThreadSummary>(item.clone()) {
                    println!("  - {}", format_thread_summary_line(&summary));
                }
            }
        }
    }
    Ok(0)
}

fn run_start(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut profile: Option<String> = None;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--profile requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => return Err(format!("unknown option for daemon start: {other}")),
        }
    }
    let targets = resolve_target_profiles(paths, profile.as_deref(), false)?;
    let target = &targets[0];
    let codex_home = target.codex_home(paths);
    let shared = (target != &ProfileTarget::Default).then_some(paths.shared_home.as_path());
    daemon_start_via_cli(&paths.codex_bin, &codex_home, shared).map_err(|e| e.to_string())?;
    let info = daemon_version_via_cli(&paths.codex_bin, &codex_home, shared).ok();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "state": "ok",
                "profile": target.name(),
                "pid": info.as_ref().and_then(|v| v.pid),
            }))
            .map_err(|e| format!("json error: {e}"))?
        );
    } else {
        let pid_str = info
            .as_ref()
            .and_then(|v| v.pid)
            .map(|p| format!(" (pid {p})"))
            .unwrap_or_default();
        println!("started daemon for '{}'{}", target.name(), pid_str);
    }
    Ok(0)
}

fn check_active_before_stop(
    paths: &ExtPaths,
    target: &ProfileTarget,
    force: bool,
) -> Result<bool, String> {
    let codex_home = target.codex_home(paths);
    match inspect_loaded_threads(paths, &codex_home) {
        Ok(None) => Ok(false),
        Ok(Some(threads)) => {
            let active: Vec<&ThreadSummary> = threads.iter().filter(|t| t.is_active()).collect();
            if !active.is_empty() && !force {
                let mut msg = format!(
                    "refusing to stop daemon for '{}' with {} active thread(s):\n",
                    target.name(),
                    active.len()
                );
                for t in &active {
                    msg.push_str(&format!("  - {}\n", format_thread_summary_line(t)));
                }
                msg.push_str(&format!(
                    "Run `cdx daemon interrupt --all-active --profile {}` or pass `--force`.",
                    target.name()
                ));
                return Err(msg);
            }
            Ok(true)
        }
        Err(_) if force => Ok(true),
        Err(e) => Err(format!(
            "cannot inspect daemon threads on '{}' before stop (pass --force to stop anyway): {e}",
            target.name()
        )),
    }
}

fn run_stop(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut profile: Option<String> = None;
    let mut all = false;
    let mut force = false;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--profile requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--all" => {
                all = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => return Err(format!("unknown option for daemon stop: {other}")),
        }
    }
    let targets = resolve_target_profiles(paths, profile.as_deref(), all)?;
    let mut results = Vec::new();
    for target in &targets {
        let running = check_active_before_stop(paths, target, force)?;
        let codex_home = target.codex_home(paths);
        let shared = (target != &ProfileTarget::Default).then_some(paths.shared_home.as_path());
        if !running {
            let status_stopped = daemon_version_via_cli(&paths.codex_bin, &codex_home, shared)
                .map(|v| v.status != "running" && v.pid.is_none())
                .unwrap_or(true);
            if status_stopped {
                results.push(
                    json!({ "profile": target.name(), "stopped": false, "already_stopped": true }),
                );
                if !as_json {
                    println!("daemon for '{}' is already stopped", target.name());
                }
                continue;
            }
        }
        daemon_stop_via_cli(&paths.codex_bin, &codex_home, shared).map_err(|e| e.to_string())?;
        results
            .push(json!({ "profile": target.name(), "stopped": true, "already_stopped": false }));
        if !as_json {
            println!("stopped daemon for '{}'", target.name());
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&results).map_err(|e| format!("json error: {e}"))?
        );
    }
    Ok(0)
}

fn run_restart(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut profile: Option<String> = None;
    let mut force = false;
    let mut as_json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--profile requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other => return Err(format!("unknown option for daemon restart: {other}")),
        }
    }
    let targets = resolve_target_profiles(paths, profile.as_deref(), false)?;
    let target = &targets[0];
    let _ = check_active_before_stop(paths, target, force)?;
    let codex_home = target.codex_home(paths);
    let shared = (target != &ProfileTarget::Default).then_some(paths.shared_home.as_path());
    daemon_restart_via_cli(&paths.codex_bin, &codex_home, shared).map_err(|e| e.to_string())?;
    let info = daemon_version_via_cli(&paths.codex_bin, &codex_home, shared).ok();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "state": "ok",
                "profile": target.name(),
                "restarted": true,
                "pid": info.as_ref().and_then(|v| v.pid),
            }))
            .map_err(|e| format!("json error: {e}"))?
        );
    } else {
        let pid_str = info
            .as_ref()
            .and_then(|v| v.pid)
            .map(|p| format!(" (pid {p})"))
            .unwrap_or_default();
        println!("restarted daemon for '{}'{}", target.name(), pid_str);
    }
    Ok(0)
}

fn run_interrupt(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut profile: Option<String> = None;
    let mut all_active = false;
    let mut as_json = false;
    let mut thread_ids = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--profile requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--all-active" => {
                all_active = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for daemon interrupt: {other}"));
            }
            tid => {
                thread_ids.push(tid.to_owned());
                i += 1;
            }
        }
    }
    if all_active && !thread_ids.is_empty() {
        return Err("cannot combine --all-active with explicit thread IDs".to_owned());
    }
    if !all_active && thread_ids.is_empty() {
        return Err("daemon interrupt requires <THREAD_ID> or --all-active".to_owned());
    }

    let targets = resolve_target_profiles(paths, profile.as_deref(), false)?;
    let target = &targets[0];
    let codex_home = target.codex_home(paths);
    let mut client = DaemonClient::connect(
        &codex_home,
        &paths.tmpdir,
        DAEMON_CONNECT_TIMEOUT,
        "codex-ext",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|e| format!("cannot connect to daemon for '{}': {e}", target.name()))?;

    let target_ids = if all_active {
        let ids = client
            .loaded_threads()
            .map_err(|e| format!("thread/loaded/list failed: {e}"))?;
        let mut active_ids = Vec::new();
        for id in ids {
            if let Ok(s) = client.read_thread(&id, false) {
                if s.is_active() {
                    active_ids.push(id);
                }
            }
        }
        active_ids
    } else {
        thread_ids
    };

    let mut results = Vec::new();
    for tid in &target_ids {
        let raw = client
            .read_thread_raw(tid, true)
            .map_err(|e| format!("thread/read({tid}) failed: {e}"))?;
        let Some(turn_id) = extract_active_turn_id(&raw) else {
            results.push(
                json!({ "thread_id": tid, "interrupted": false, "reason": "no_active_turn" }),
            );
            if !as_json {
                println!("thread {tid}: no active turn to interrupt");
            }
            continue;
        };
        client
            .call(
                "turn/interrupt",
                json!({ "threadId": tid, "turnId": turn_id }),
            )
            .map_err(|e| format!("turn/interrupt({tid}, {turn_id}) failed: {e}"))?;
        results.push(json!({ "thread_id": tid, "turn_id": turn_id, "interrupted": true }));
        if !as_json {
            println!("interrupted thread {tid} turn {turn_id}");
        }
    }
    client.close();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "profile": target.name(),
                "results": results,
            }))
            .map_err(|e| format!("json error: {e}"))?
        );
    }
    Ok(0)
}

fn run_unload(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut profile: Option<String> = None;
    let mut all_idle = false;
    let mut all = false;
    let mut force = false;
    let mut as_json = false;
    let mut thread_ids = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                profile = Some(
                    args.get(i + 1)
                        .ok_or_else(|| "--profile requires a value".to_owned())?
                        .clone(),
                );
                i += 2;
            }
            "--all-idle" => {
                all_idle = true;
                i += 1;
            }
            "--all" => {
                all = true;
                i += 1;
            }
            "--force" => {
                force = true;
                i += 1;
            }
            "--json" => {
                as_json = true;
                i += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for daemon unload: {other}"));
            }
            tid => {
                thread_ids.push(tid.to_owned());
                i += 1;
            }
        }
    }
    if (all || all_idle) && !thread_ids.is_empty() {
        return Err("cannot combine --all/--all-idle with explicit thread IDs".to_owned());
    }
    if !all && !all_idle && thread_ids.is_empty() {
        return Err("daemon unload requires <THREAD_ID>, --all-idle, or --all".to_owned());
    }

    let targets = resolve_target_profiles(paths, profile.as_deref(), false)?;
    let target = &targets[0];
    let codex_home = target.codex_home(paths);
    let mut client = DaemonClient::connect(
        &codex_home,
        &paths.tmpdir,
        DAEMON_CONNECT_TIMEOUT,
        "codex-ext",
        env!("CARGO_PKG_VERSION"),
    )
    .map_err(|e| format!("cannot connect to daemon for '{}': {e}", target.name()))?;

    let loaded_ids = client
        .loaded_threads()
        .map_err(|e| format!("thread/loaded/list failed: {e}"))?;
    let mut summaries = Vec::new();
    for id in &loaded_ids {
        if let Ok(s) = client.read_thread(id, false) {
            summaries.push(s);
        }
    }

    let selected: Vec<String> = if all {
        loaded_ids
    } else if all_idle {
        summaries
            .iter()
            .filter(|s| !s.is_active())
            .map(|s| s.id.clone())
            .collect()
    } else {
        thread_ids
    };

    let mut results = Vec::new();
    for tid in &selected {
        let is_active = summaries
            .iter()
            .find(|s| s.id == *tid)
            .is_some_and(ThreadSummary::is_active);
        if is_active && !force {
            client.close();
            return Err(format!(
                "refusing to unload active thread '{tid}' without --force (run `cdx daemon interrupt {tid} --profile {}` first)",
                target.name()
            ));
        }
        client
            .call("thread/unsubscribe", json!({ "threadId": tid }))
            .map_err(|e| format!("thread/unsubscribe({tid}) failed: {e}"))?;
        results.push(json!({ "thread_id": tid, "unloaded": true }));
        if !as_json {
            println!("unloaded thread {tid}");
        }
    }
    client.close();
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "profile": target.name(),
                "results": results,
            }))
            .map_err(|e| format!("json error: {e}"))?
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_latest_in_progress_turn_id() {
        let raw = json!({
            "thread": {
                "id": "tid-1",
                "turns": [
                    { "id": "turn-1", "status": "completed" },
                    { "id": "turn-2", "status": "inProgress" }
                ]
            }
        });
        assert_eq!(extract_active_turn_id(&raw).as_deref(), Some("turn-2"));
    }

    #[test]
    fn formats_thread_summary_with_active_flags() {
        let s = ThreadSummary {
            id: "tid-9".to_owned(),
            status_type: "active".to_owned(),
            active_flags: vec!["waitingOnApproval".to_owned()],
            cwd: Some("/tmp/work".to_owned()),
            name: Some("Audit".to_owned()),
            model_provider: None,
            updated_at: None,
        };
        let line = format_thread_summary_line(&s);
        assert!(line.contains("tid-9"));
        assert!(line.contains("waitingOnApproval"));
        assert!(line.contains("\"Audit\""));
    }
}
