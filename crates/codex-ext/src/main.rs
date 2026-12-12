mod chat;
mod connector;
mod daemon;
#[path = "../../../crates/loopback_http.rs"]
mod http_client;
mod launcher;
mod notify;
mod paths;
mod profiles;
mod session;

use crate::launcher::{run_launcher, run_provider_command, run_switch_command};
use crate::notify::{
    apply_notify_config, config_toml_has_stop_notify, deliver_notification, format_notification,
    list_configured_hooks_json_events, load_notify_config, read_event_payload, validate_backend,
    validate_event_name,
};
use crate::paths::ExtPaths;
use crate::profiles::{
    create_profile, delete_profile, effective_current_profile, list_profiles, read_default_profile,
    rename_profile, resolve_default_target, resolve_profile, write_default_profile, ProfileTarget,
};
use crate::session::inspect_live_sessions;
use serde_json::json;
use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};

fn print_usage() {
    println!(
        "codex-ext (cdx) {} — standalone Termux companion for Codex\n\n\
         Usage:\n\
         \x20 cdx [CODEX_ARGS...]                       Launch Codex in default profile (non-PTY)\n\
         \x20 cdx use <ACCOUNT> [TID] [--wait] [--session PID]\n\
         \x20                                           Switch to or launch account (works inside TUI via !cdx use)\n\
         \x20 cdx use <ACCOUNT> [CODEX_ARGS...]         Launch Codex with args in named OpenAI OAuth profile\n\
         \x20 cdx use <ACCOUNT> -- [CODEX_ARGS...]      Open a separate Codex session\n\
         \x20 cdx provider <openai|NAME> [--session PID]\n\
         \x20                                           Switch provider on ~/.codex (new thread; works via !cdx provider)\n\
         \x20 cdx chat <CHAT_ID> [--prompt TEXT] [--model M] [--effort E] [--no-launch]\n\
         \x20                                           Attach/resume a ChatGPT chat in Codex TUI\n\
         \x20                                           --no-launch skips the TUI. --prompt can bind and start a turn.\n\
         \x20 cdx profile <list|current|create|rename|delete|default> [...]\n\
         \x20                                           Manage OpenAI OAuth account profiles\n\
         \x20 cdx connector <list|register|refresh|delete> [...]\n\
         \x20                                           Manage ChatGPT MCP connectors via AppHost\n\
         \x20 cdx daemon <status|start|stop|restart|interrupt|unload> [...]\n\
         \x20                                           Inspect and manage Codex app-server daemons\n\
         \x20 cdx notify <show|set|test|emit> [...]     Configure/emit Termux:API notifications\n\
         \x20 cdx status [--json]                       Show profiles, daemons, sessions, and notify state\n\
         \x20 cdx --version | --help                    Show version or this help",
        env!("CARGO_PKG_VERSION")
    );
}

fn run_profile_cli(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err("usage: cdx profile <list|current|create|rename|delete|default>".to_owned());
    };
    let rest = &args[1..];
    match sub {
        "list" | "ls" => {
            let mut as_json = false;
            let mut fast = false;
            for a in rest {
                match a.as_str() {
                    "--json" => as_json = true,
                    "--no-daemon-check" => fast = true,
                    other => return Err(format!("unknown option for profile list: {other}")),
                }
            }
            let items = list_profiles(paths, !fast)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items)
                        .map_err(|e| format!("json error: {e}"))?
                );
            } else {
                for p in &items {
                    let star = if p.is_default { "*" } else { " " };
                    let auth = if p.has_auth { "present" } else { "absent" };
                    let daemon = match p.daemon_pid {
                        Some(pid) => format!("{} (pid {})", p.daemon_status, pid),
                        None => p.daemon_status.clone(),
                    };
                    println!("{star} {:<16} auth.json={auth:<7} daemon={daemon}", p.name);
                }
            }
            Ok(0)
        }
        "current" => {
            if !rest.is_empty() {
                return Err("usage: cdx profile current".to_owned());
            }
            println!("{}", effective_current_profile(paths)?);
            Ok(0)
        }
        "create" => {
            let [name] = rest else {
                return Err("usage: cdx profile create <NAME>".to_owned());
            };
            let target = create_profile(paths, name)?;
            println!(
                "created profile '{}' at {}",
                target.name(),
                target.codex_home(paths).display()
            );
            Ok(0)
        }
        "rename" => {
            let [old_name, new_name] = rest else {
                return Err("usage: cdx profile rename <OLD> <NEW>".to_owned());
            };
            rename_profile(paths, old_name, new_name)?;
            println!("renamed profile '{old_name}' -> '{new_name}'");
            Ok(0)
        }
        "delete" | "rm" => {
            let mut name: Option<&str> = None;
            let mut yes = false;
            for a in rest {
                if a == "--yes" || a == "-y" {
                    yes = true;
                } else if name.is_none() && !a.starts_with('-') {
                    name = Some(a.as_str());
                } else {
                    return Err("usage: cdx profile delete <NAME> [--yes]".to_owned());
                }
            }
            let Some(name) = name else {
                return Err("usage: cdx profile delete <NAME> [--yes]".to_owned());
            };
            if !yes {
                let target = resolve_profile(paths, name)?;
                if target == ProfileTarget::Default {
                    return Err("cannot delete the built-in 'default' profile".to_owned());
                }
                if !io::stdin().is_terminal() {
                    return Err(format!(
                        "refusing non-interactive delete of '{name}' without --yes"
                    ));
                }
                eprint!(
                    "Permanently delete profile '{}' and all files in {}? [y/N]: ",
                    target.name(),
                    paths.profiles_dir.join(target.name()).display()
                );
                let _ = io::stderr().flush();
                let mut answer = String::new();
                let _ = io::stdin().read_line(&mut answer);
                if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
                    println!("cancelled");
                    return Ok(1);
                }
            }
            delete_profile(paths, name)?;
            println!("deleted profile '{name}'");
            Ok(0)
        }
        "default" => match rest {
            [] => {
                println!(
                    "{}",
                    read_default_profile(paths)?.unwrap_or_else(|| "default".to_owned())
                );
                Ok(0)
            }
            [arg] if arg == "clear" || arg == "default" || arg == "home" => {
                write_default_profile(paths, None)?;
                println!("default profile set to 'default'");
                Ok(0)
            }
            [name] => {
                write_default_profile(paths, Some(name))?;
                println!("default profile set to '{name}'");
                Ok(0)
            }
            _ => Err("usage: cdx profile default [<NAME>|clear]".to_owned()),
        },
        other => Err(format!(
            "unknown profile subcommand '{other}' (expected list|current|create|rename|delete|default)"
        )),
    }
}

fn parse_optional_flag(args: &[String], flag: &str, command: &str) -> Result<bool, String> {
    if let Some(unknown) = args.iter().find(|arg| arg.as_str() != flag) {
        return Err(format!("unknown argument for {command}: {unknown}"));
    }
    Ok(!args.is_empty())
}

fn run_notify_cli(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err("usage: cdx notify <show|set|test|emit>".to_owned());
    };
    let rest = &args[1..];
    let config_toml = paths.shared_home.join("config.toml");
    let hooks_json = paths.shared_home.join("hooks.json");

    match sub {
        "show" => {
            let as_json = parse_optional_flag(rest, "--json", "notify show")?;
            let cfg = load_notify_config(paths)?;
            let stop_configured = config_toml_has_stop_notify(&config_toml)?;
            let hook_events = list_configured_hooks_json_events(&hooks_json)?;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "enabled": cfg.enabled,
                        "backend": cfg.backend,
                        "group": cfg.group,
                        "events": cfg.events,
                        "config_toml_stop_notify": stop_configured,
                        "hooks_json_events": hook_events,
                    }))
                    .map_err(|e| format!("json error: {e}"))?
                );
            } else {
                println!("enabled: {}", cfg.enabled);
                println!("backend: {}", cfg.backend);
                println!("group: {}", cfg.group);
                println!("events: {}", cfg.events.join(", "));
                println!("config.toml Stop notify: {stop_configured}");
                println!(
                    "hooks.json extra events: {}",
                    if hook_events.is_empty() {
                        "-".to_owned()
                    } else {
                        hook_events.join(", ")
                    }
                );
            }
            Ok(0)
        }
        "set" => {
            let mut cfg = load_notify_config(paths)?;
            let mut idx = 0usize;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--enable" => {
                        cfg.enabled = true;
                        idx += 1;
                    }
                    "--disable" => {
                        cfg.enabled = false;
                        idx += 1;
                    }
                    "--backend" => {
                        let val = rest
                            .get(idx + 1)
                            .ok_or_else(|| "--backend requires a value".to_owned())?;
                        validate_backend(val)?;
                        cfg.backend = val.clone();
                        idx += 2;
                    }
                    "--group" => {
                        let val = rest
                            .get(idx + 1)
                            .ok_or_else(|| "--group requires a value".to_owned())?;
                        if val.is_empty() || val.len() > 64 {
                            return Err("invalid --group value".to_owned());
                        }
                        cfg.group = val.clone();
                        idx += 2;
                    }
                    "--events" => {
                        let val = rest
                            .get(idx + 1)
                            .ok_or_else(|| "--events requires comma-separated names".to_owned())?;
                        let mut parsed = Vec::new();
                        for ev in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            validate_event_name(ev)?;
                            if !parsed.iter().any(|x| x == ev) {
                                parsed.push(ev.to_owned());
                            }
                        }
                        cfg.events = parsed;
                        idx += 2;
                    }
                    other => return Err(format!("unknown option for notify set: {other}")),
                }
            }
            let extra_hooks_enabled = apply_notify_config(paths, &cfg)?;
            println!(
                "notify updated (enabled={}, backend={}, events={})",
                cfg.enabled,
                cfg.backend,
                if cfg.events.is_empty() {
                    "-".to_owned()
                } else {
                    cfg.events.join(",")
                }
            );
            if extra_hooks_enabled {
                println!("Review the notification hooks in Codex if a trust prompt appears.");
            }
            Ok(0)
        }
        "test" => {
            let dry_run = parse_optional_flag(rest, "--dry-run", "notify test")?;
            let cfg = load_notify_config(paths)?;
            deliver_notification(
                paths,
                &cfg.backend,
                &cfg.group,
                "Test",
                "Codex — Test",
                "This is a test notification.",
                dry_run,
            )?;
            Ok(0)
        }
        "emit" => {
            let mut event: Option<&str> = None;
            let mut payload_arg: Option<&str> = None;
            let mut dry_run = false;
            for a in rest {
                if a == "--dry-run" {
                    dry_run = true;
                } else if a.starts_with("--") {
                    return Err(format!("unknown option for notify emit: {a}"));
                } else if event.is_none() {
                    event = Some(a.as_str());
                } else if payload_arg.is_none() {
                    payload_arg = Some(a.as_str());
                } else {
                    return Err("usage: cdx notify emit [EVENT] [JSON] [--dry-run]".to_owned());
                }
            }
            let event = event.unwrap_or("Stop");
            let cfg = load_notify_config(paths)?;
            if !cfg.enabled && !dry_run {
                return Ok(0);
            }
            let payload = read_event_payload(payload_arg);
            let (title, body) = format_notification(event, payload.as_ref());
            if let Err(err) = deliver_notification(
                paths,
                &cfg.backend,
                &cfg.group,
                event,
                &title,
                &body,
                dry_run,
            ) {
                // Never fail upstream Codex on notification delivery error; log bounded stderr.
                eprintln!("codex-ext notify emit: {err}");
            }
            Ok(0)
        }
        other => Err(format!(
            "unknown notify subcommand '{other}' (expected show|set|test|emit)"
        )),
    }
}

fn run_status_cli(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let as_json = parse_optional_flag(args, "--json", "status")?;
    let profiles = list_profiles(paths, true)?;
    let sessions = inspect_live_sessions(paths)?;
    let notify = load_notify_config(paths)?;
    let stop_configured = config_toml_has_stop_notify(&paths.shared_home.join("config.toml"))?;
    let hooks_events = list_configured_hooks_json_events(&paths.shared_home.join("hooks.json"))?;

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "version": env!("CARGO_PKG_VERSION"),
                "codex_bin": paths.codex_bin.display().to_string(),
                "profiles": profiles,
                "live_sessions": sessions,
                "notify": {
                    "enabled": notify.enabled,
                    "backend": notify.backend,
                    "config_toml_stop": stop_configured,
                    "hooks_json_events": hooks_events,
                }
            }))
            .map_err(|e| format!("json error: {e}"))?
        );
    } else {
        println!("codex-ext {}", env!("CARGO_PKG_VERSION"));
        println!("codex_bin: {}", paths.codex_bin.display());
        println!("profiles ({}):", profiles.len());
        for p in &profiles {
            let star = if p.is_default { "*" } else { " " };
            let auth = if p.has_auth { "present" } else { "absent" };
            println!(
                "  {star} {:<16} auth.json={auth:<7} daemon={}",
                p.name, p.daemon_status
            );
        }
        println!("live cdx sessions ({}):", sessions.len());
        for s in &sessions {
            println!("  pid={} account={} cwd={}", s.pid, s.account, s.cwd);
        }
        println!(
            "notify: enabled={} backend={} stop={} hooks=[{}]",
            notify.enabled,
            notify.backend,
            stop_configured,
            hooks_events.join(",")
        );
    }
    Ok(0)
}

struct SwitchArgs<'a> {
    target: &'a str,
    tid: Option<String>,
    wait: bool,
    session_pid: Option<u32>,
}

fn parse_switch_target_and_flags<'a>(
    args: &'a [String],
    usage: &str,
) -> Result<SwitchArgs<'a>, String> {
    let mut target: Option<&'a str> = None;
    let mut tid: Option<String> = None;
    let mut wait = false;
    let mut session_pid: Option<u32> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--wait" => {
                wait = true;
                idx += 1;
            }
            "--session" => {
                let raw = args
                    .get(idx + 1)
                    .ok_or_else(|| "--session requires a numeric PID".to_owned())?;
                let pid = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --session PID: '{raw}'"))?;
                session_pid = Some(pid);
                idx += 2;
            }
            arg if arg.starts_with("--session=") => {
                let raw = &arg["--session=".len()..];
                let pid = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --session PID: '{raw}'"))?;
                session_pid = Some(pid);
                idx += 1;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for use: {other}"));
            }
            pos => {
                if target.is_none() {
                    target = Some(pos);
                } else if tid.is_none() {
                    tid = Some(pos.to_owned());
                } else {
                    return Err(usage.to_owned());
                }
                idx += 1;
            }
        }
    }
    let Some(target) = target else {
        return Err(usage.to_owned());
    };
    Ok(SwitchArgs {
        target,
        tid,
        wait,
        session_pid,
    })
}

fn looks_like_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_codex_subcommand(s: &str) -> bool {
    matches!(
        s,
        "exec"
            | "e"
            | "review"
            | "login"
            | "logout"
            | "mcp"
            | "mcp-server"
            | "app-server"
            | "app"
            | "completion"
            | "sandbox"
            | "debug"
            | "apply"
            | "a"
            | "resume"
            | "fork"
            | "cloud"
            | "features"
            | "help"
            | "doctor"
            | "update"
    )
}

fn has_switch_flag(args: &[&str]) -> bool {
    args.iter()
        .any(|&s| s == "--wait" || s == "--session" || s.starts_with("--session="))
}

#[derive(Debug, PartialEq, Eq)]
enum UseInvocation {
    Switch,
    Launch { strip_double_dash: bool },
}

fn classify_use_args(args_after_use: &[OsString], in_tui: bool) -> UseInvocation {
    if args_after_use.len() >= 2 && args_after_use[1].to_str() == Some("--") {
        return UseInvocation::Launch {
            strip_double_dash: true,
        };
    }
    let mut strs = Vec::with_capacity(args_after_use.len());
    for arg in args_after_use {
        let Some(s) = arg.to_str() else {
            return UseInvocation::Launch {
                strip_double_dash: false,
            };
        };
        if s == "--" {
            break;
        }
        strs.push(s);
    }
    // `strs[0]` is `<ACCOUNT>` (or a leading switch flag like `--wait`).
    if strs.len() <= 1 || has_switch_flag(&strs) {
        return UseInvocation::Switch;
    }
    if strs.len() == 2 {
        let second = strs[1];
        if !second.starts_with('-')
            && (looks_like_uuid(second) || (in_tui && !is_codex_subcommand(second)))
        {
            return UseInvocation::Switch;
        }
    }
    UseInvocation::Launch {
        strip_double_dash: false,
    }
}

fn parse_use_and_run(paths: &ExtPaths, raw_args: Vec<OsString>) -> Result<i32, String> {
    let usage = "usage: cdx use <ACCOUNT> [TID] [--wait] [--session PID] | cdx use <ACCOUNT> [CODEX_ARGS...]";
    let args_after_use = &raw_args[1..];
    if args_after_use.is_empty() {
        return Err(usage.to_owned());
    }
    if args_after_use.len() == 1 && matches!(args_after_use[0].to_str(), Some("-h" | "--help")) {
        print_usage();
        return Ok(0);
    }
    let in_tui = env::var("CODEX_THREAD_ID").is_ok_and(|v| !v.is_empty());
    match classify_use_args(args_after_use, in_tui) {
        UseInvocation::Switch => {
            let str_args: Vec<String> = args_after_use
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect();
            let parsed = parse_switch_target_and_flags(&str_args, usage)?;
            run_switch_command(
                paths,
                parsed.target,
                parsed.tid,
                parsed.wait,
                parsed.session_pid,
            )
        }
        UseInvocation::Launch { strip_double_dash } => {
            let acct = raw_args[1].to_str().ok_or_else(|| usage.to_owned())?;
            let target = resolve_profile(paths, acct)?;
            let skip = if strip_double_dash { 3 } else { 2 };
            let rest: Vec<OsString> = raw_args.into_iter().skip(skip).collect();
            let provider = detect_profile_flag(&rest);
            run_launcher(paths, target, provider, rest)
        }
    }
}

fn parse_provider_and_run(paths: &ExtPaths, args: &[String]) -> Result<i32, String> {
    let mut name: Option<&str> = None;
    let mut session_pid: Option<u32> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--session" => {
                let raw = args
                    .get(idx + 1)
                    .ok_or_else(|| "--session requires a numeric PID".to_owned())?;
                let pid = raw
                    .parse::<u32>()
                    .map_err(|_| format!("invalid --session PID: '{raw}'"))?;
                session_pid = Some(pid);
                idx += 2;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for provider: {other}"));
            }
            pos => {
                if name.is_none() {
                    name = Some(pos);
                } else {
                    return Err("usage: cdx provider <openai|NAME> [--session PID]".to_owned());
                }
                idx += 1;
            }
        }
    }
    let Some(name) = name else {
        return Err("usage: cdx provider <openai|NAME> [--session PID]".to_owned());
    };
    run_provider_command(paths, name, session_pid)
}

fn detect_profile_flag(args: &[OsString]) -> Option<String> {
    let mut idx = 0usize;
    while idx < args.len() {
        let Some(s) = args[idx].to_str() else {
            idx += 1;
            continue;
        };
        if s == "--" {
            break;
        }
        if s == "-p" || s == "--profile" {
            return args
                .get(idx + 1)
                .and_then(|v| v.to_str())
                .and_then(|v| crate::profiles::normalize_provider_name(Some(v)));
        }
        if let Some(rest) = s.strip_prefix("--profile=") {
            return crate::profiles::normalize_provider_name(Some(rest));
        }
        idx += 1;
    }
    None
}

fn run_main(raw_args: Vec<OsString>) -> Result<i32, String> {
    let first = raw_args.first().and_then(|s| s.to_str());
    match first {
        Some("-h" | "--help" | "help") if raw_args.len() == 1 => {
            print_usage();
            return Ok(0);
        }
        Some("-V" | "--version") if raw_args.len() == 1 => {
            println!("codex-ext {}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        _ => {}
    }

    let paths = ExtPaths::from_env()?;
    let str_args: Vec<String> = raw_args
        .iter()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect();

    match first {
        None => {
            let target = resolve_default_target(&paths)?;
            run_launcher(&paths, target, None, Vec::new())
        }
        Some("--") => {
            let target = resolve_default_target(&paths)?;
            let rest: Vec<OsString> = raw_args.into_iter().skip(1).collect();
            let provider = detect_profile_flag(&rest);
            run_launcher(&paths, target, provider, rest)
        }
        Some("use") => parse_use_and_run(&paths, raw_args),
        Some("provider") => parse_provider_and_run(&paths, &str_args),
        Some("chat") => chat::run_chat_cli(&paths, &str_args),
        Some("connector") => connector::run_connector_cli(&paths, &str_args),
        Some("daemon") => daemon::run_daemon_cli(&paths, &str_args),
        Some("profile") => run_profile_cli(&paths, &str_args),
        Some("notify") => run_notify_cli(&paths, &str_args),
        Some("status") => run_status_cli(&paths, &str_args),
        _ => {
            // Passthrough unknown top-level flags/args directly to default Codex profile!
            let target = resolve_default_target(&paths)?;
            let provider = detect_profile_flag(&raw_args);
            run_launcher(&paths, target, provider, raw_args)
        }
    }
}

fn main() {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    match run_main(args) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("codex-ext: {err}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os_vec(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn classify_use_args_distinguishes_switch_and_launch() {
        let uuid = "0194a1b2-c3d4-7e5f-8901-23456789abcd";
        assert_eq!(
            classify_use_args(&os_vec(&["szob"]), false),
            UseInvocation::Switch
        );
        assert_eq!(
            classify_use_args(&os_vec(&["szob", "--wait"]), false),
            UseInvocation::Switch
        );
        assert_eq!(
            classify_use_args(&os_vec(&["--wait", "szob"]), false),
            UseInvocation::Switch
        );
        assert_eq!(
            classify_use_args(&os_vec(&["szob", "--session", "1234"]), false),
            UseInvocation::Switch
        );
        assert_eq!(
            classify_use_args(&os_vec(&["szob", "--session=1234"]), false),
            UseInvocation::Switch
        );
        assert_eq!(
            classify_use_args(&os_vec(&["szob", uuid]), false),
            UseInvocation::Switch
        );
        assert_eq!(
            classify_use_args(&os_vec(&["szob", "tid-1"]), true),
            UseInvocation::Switch
        );

        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "login"]), false),
            UseInvocation::Launch {
                strip_double_dash: false,
                ..
            }
        ));
        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "login"]), true),
            UseInvocation::Launch {
                strip_double_dash: false,
                ..
            }
        ));
        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "login", "--device-auth"]), false),
            UseInvocation::Launch {
                strip_double_dash: false,
                ..
            }
        ));
        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "-p", "chatgpt"]), false),
            UseInvocation::Launch {
                strip_double_dash: false,
                ..
            }
        ));
        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "resume", uuid]), false),
            UseInvocation::Launch {
                strip_double_dash: false,
                ..
            }
        ));
        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "--"]), false),
            UseInvocation::Launch {
                strip_double_dash: true,
                ..
            }
        ));
        assert!(matches!(
            classify_use_args(&os_vec(&["szob", "--", "--wait"]), false),
            UseInvocation::Launch {
                strip_double_dash: true,
                ..
            }
        ));
    }

    #[test]
    fn parse_switch_target_and_flags_accepts_flexible_flag_order() {
        let args = vec![
            "--wait".to_owned(),
            "szob".to_owned(),
            "--session=42".to_owned(),
            "tid-1".to_owned(),
        ];
        let parsed = parse_switch_target_and_flags(&args, "usage").unwrap();
        assert_eq!(parsed.target, "szob");
        assert_eq!(parsed.tid.as_deref(), Some("tid-1"));
        assert!(parsed.wait);
        assert_eq!(parsed.session_pid, Some(42));
    }
}
