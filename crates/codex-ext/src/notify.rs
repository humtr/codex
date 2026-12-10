use crate::paths::{atomic_write_private, require_owned_regular_file, ExtPaths};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::io::{self, IsTerminal, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(test)]
const STOP_NOTIFY_LINE: &str = r#"notify = ["codex-ext", "notify", "emit", "Stop"]"#;
const MAX_STDIN_PAYLOAD: u64 = 64 * 1024;
const KNOWN_HOOK_EVENTS: &[&str] = &[
    "Stop",
    "PermissionRequest",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "Interrupt",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyConfig {
    pub enabled: bool,
    pub backend: String,
    pub events: Vec<String>,
    pub group: String,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: "notification".to_owned(),
            events: vec!["Stop".to_owned()],
            group: "codex".to_owned(),
        }
    }
}

pub fn load_notify_config(paths: &ExtPaths) -> Result<NotifyConfig, String> {
    match fs::symlink_metadata(&paths.notify_config_file) {
        Ok(_) => require_owned_regular_file(&paths.notify_config_file, "notify config")?,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(NotifyConfig::default()),
        Err(err) => return Err(format!("cannot inspect notify config: {err}")),
    }
    let raw = fs::read_to_string(&paths.notify_config_file)
        .map_err(|e| format!("cannot read notify config: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid notify config JSON: {e}"))
}

pub fn apply_notify_config(paths: &ExtPaths, cfg: &NotifyConfig) -> Result<bool, String> {
    let stop_enabled = cfg.enabled && cfg.events.iter().any(|event| event == "Stop");
    let extra_events: Vec<_> = cfg
        .events
        .iter()
        .filter(|event| cfg.enabled && event.as_str() != "Stop")
        .cloned()
        .collect();
    let config_path = paths.shared_home.join("config.toml");
    let hooks_path = paths.shared_home.join("hooks.json");
    let config = prepare_stop_notify(&config_path, stop_enabled)?;
    let hooks = prepare_hooks_json(&hooks_path, &extra_events)?;
    let prefs = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("failed to serialize notify config: {e}"))?
        + "\n";
    let writes = [
        ("config.toml", config_path.as_path(), config),
        ("hooks.json", hooks_path.as_path(), hooks),
        (
            "notify.json",
            paths.notify_config_file.as_path(),
            Some(prefs),
        ),
    ];
    let mut written = Vec::new();
    for (name, path, content) in writes {
        let Some(content) = content else { continue };
        atomic_write_private(path, content.as_bytes(), 0o600).map_err(|err| {
            if written.is_empty() {
                err
            } else {
                format!(
                    "notification settings partially applied. Updated {}. {err}",
                    written.join(", ")
                )
            }
        })?;
        written.push(name);
    }
    Ok(!extra_events.is_empty())
}

pub fn validate_backend(backend: &str) -> Result<(), String> {
    if matches!(backend, "notification" | "toast" | "both") {
        Ok(())
    } else {
        Err(format!(
            "invalid notify backend '{backend}'; expected notification, toast, or both"
        ))
    }
}

pub fn validate_event_name(event: &str) -> Result<(), String> {
    if KNOWN_HOOK_EVENTS.contains(&event) {
        Ok(())
    } else {
        Err(format!(
            "unsupported notify event '{event}'; supported: {}",
            KNOWN_HOOK_EVENTS.join(", ")
        ))
    }
}

const STOP_NOTIFY_ARGV: &[&str] = &["codex-ext", "notify", "emit", "Stop"];

fn read_config_toml(path: &Path) -> Result<toml_edit::DocumentMut, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => require_owned_regular_file(path, "config.toml")?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(format!("cannot inspect {}: {e}", path.display())),
    }
    fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?
        .parse()
        .map_err(|e| format!("cannot parse {}: {e}", path.display()))
}

fn is_managed_stop_notify(config: &toml_edit::DocumentMut) -> bool {
    config
        .get("notify")
        .and_then(toml_edit::Item::as_array)
        .is_some_and(|argv| {
            argv.iter()
                .map(toml_edit::Value::as_str)
                .eq(STOP_NOTIFY_ARGV.iter().copied().map(Some))
        })
}

pub fn config_toml_has_stop_notify(config_path: &Path) -> Result<bool, String> {
    Ok(is_managed_stop_notify(&read_config_toml(config_path)?))
}

/// Prepare changes to the top-level notify argv while preserving unrelated TOML and user commands.
fn prepare_stop_notify(config_path: &Path, enable_stop: bool) -> Result<Option<String>, String> {
    let mut config = read_config_toml(config_path)?;
    let managed = is_managed_stop_notify(&config);
    if enable_stop == managed {
        return Ok(None);
    }
    if enable_stop {
        if config.contains_key("notify") {
            return Err("cannot enable Stop: config.toml already defines a different notify command; existing configuration preserved".to_owned());
        }
        let argv: toml_edit::Array = STOP_NOTIFY_ARGV.iter().copied().collect();
        config["notify"] = toml_edit::value(argv);
    } else {
        config.remove("notify");
    }
    Ok(Some(config.to_string()))
}

fn is_codex_ext_hook_group(group: &Value) -> bool {
    group
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            !arr.is_empty()
                && arr.iter().all(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.starts_with("codex-ext notify emit "))
                })
        })
}

/// Prepare non-`Stop` hook entries while preserving user hooks.
fn prepare_hooks_json(
    hooks_path: &Path,
    extra_events: &[String],
) -> Result<Option<String>, String> {
    let mut root: Value = match fs::symlink_metadata(hooks_path) {
        Ok(_) => {
            require_owned_regular_file(hooks_path, "hooks.json")?;
            let raw = fs::read_to_string(hooks_path)
                .map_err(|e| format!("cannot read {}: {e}", hooks_path.display()))?;
            if raw.trim().is_empty() {
                json!({"hooks": {}})
            } else {
                serde_json::from_str(&raw)
                    .map_err(|e| format!("cannot parse {}: {e}", hooks_path.display()))?
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if extra_events.is_empty() {
                return Ok(None);
            }
            json!({"hooks": {}})
        }
        Err(err) => return Err(format!("cannot inspect {}: {err}", hooks_path.display())),
    };

    let hooks_obj = root
        .as_object_mut()
        .ok_or_else(|| "hooks.json root must be a JSON object".to_owned())?
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "hooks.json 'hooks' field must be an object".to_owned())?;

    // Strip existing codex-ext managed hook groups while preserving user hooks.
    let mut empty_keys = Vec::new();
    for (k, v) in hooks_obj.iter_mut() {
        if let Some(arr) = v.as_array_mut() {
            arr.retain(|g| !is_codex_ext_hook_group(g));
            if arr.is_empty() {
                empty_keys.push(k.clone());
            }
        }
    }
    for k in empty_keys {
        hooks_obj.remove(&k);
    }

    for ev in extra_events {
        let entry = hooks_obj
            .entry(ev.clone())
            .or_insert_with(|| Value::Array(Vec::new()));
        let arr = entry
            .as_array_mut()
            .ok_or_else(|| format!("hooks.json event '{ev}' is not an array"))?;
        let mut group = Map::new();
        if matches!(
            ev.as_str(),
            "PermissionRequest" | "PreToolUse" | "PostToolUse"
        ) {
            group.insert("matcher".to_owned(), Value::String("*".to_owned()));
        }
        group.insert(
            "hooks".to_owned(),
            json!([{
                "type": "command",
                "command": format!("codex-ext notify emit {ev}")
            }]),
        );
        arr.push(Value::Object(group));
    }

    let rendered = serde_json::to_string_pretty(&root)
        .map_err(|e| format!("failed to serialize hooks.json: {e}"))?
        + "\n";
    Ok(Some(rendered))
}

pub fn list_configured_hooks_json_events(hooks_path: &Path) -> Result<Vec<String>, String> {
    if fs::symlink_metadata(hooks_path).is_err() {
        return Ok(Vec::new());
    }
    require_owned_regular_file(hooks_path, "hooks.json")?;
    let raw = fs::read_to_string(hooks_path)
        .map_err(|e| format!("cannot read {}: {e}", hooks_path.display()))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("cannot parse {}: {e}", hooks_path.display()))?;
    let mut events = Vec::new();
    if let Some(obj) = val.get("hooks").and_then(Value::as_object) {
        for (k, v) in obj {
            if v.as_array()
                .is_some_and(|arr| arr.iter().any(is_codex_ext_hook_group))
            {
                events.push(k.clone());
            }
        }
    }
    events.sort();
    Ok(events)
}

fn strip_ansi_csi_and_controls(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            while j < bytes.len() && (0x30..=0x3f).contains(&bytes[j]) {
                j += 1;
            }
            while j < bytes.len() && (0x21..=0x2f).contains(&bytes[j]) {
                j += 1;
            }
            if j < bytes.len() && (0x40..=0x7e).contains(&bytes[j]) {
                i = j + 1;
                continue;
            }
            // Unterminated CSI sequence: drop only ESC so trailing text is never swallowed.
            out.push(' ');
            i += 1;
            continue;
        }
        let ch = raw[i..].chars().next().unwrap();
        if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'=')
}

fn is_token_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric() && bytes[idx - 1] != b'_'
}

fn match_secret_len(bytes: &[u8], start: usize) -> Option<usize> {
    if !is_token_boundary(bytes, start) {
        return None;
    }
    let rest = &bytes[start..];
    if rest.len() > 7 && rest[..6].eq_ignore_ascii_case(b"bearer") && rest[6] == b' ' {
        let mut tok = 7;
        while tok < rest.len() && rest[tok] == b' ' {
            tok += 1;
        }
        let tok_start = tok;
        while tok < rest.len() && is_token_byte(rest[tok]) {
            tok += 1;
        }
        if tok > tok_start {
            return Some(tok);
        }
    }
    const PREFIXES: &[&[u8]] = &[
        b"github_pat_",
        b"ghp_",
        b"gho_",
        b"sk-",
        b"xoxb-",
        b"xoxa-",
        b"xoxp-",
        b"xoxr-",
        b"xoxs-",
    ];
    for prefix in PREFIXES {
        if rest.starts_with(prefix) {
            let mut end = prefix.len();
            while end < rest.len() && is_token_byte(rest[end]) {
                end += 1;
            }
            if end > prefix.len() {
                return Some(end);
            }
        }
    }
    None
}

fn redact_secrets(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(len) = match_secret_len(bytes, i) {
            out.push_str("[REDACTED]");
            i += len;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in text.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn sanitize_excerpt(raw: &str) -> String {
    let clean = strip_ansi_csi_and_controls(raw);
    let redacted = redact_secrets(&clean);
    truncate_chars(&redacted, 160)
}

pub fn format_notification(event: &str, payload: Option<&Value>) -> (String, String) {
    let cwd_base = payload
        .and_then(|v| v.get("cwd"))
        .and_then(Value::as_str)
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .map(strip_ansi_csi_and_controls)
        .filter(|s| !s.is_empty());

    let title = sanitize_excerpt(&match cwd_base {
        Some(dir) => format!("Codex ({dir}) — {event}"),
        None => format!("Codex — {event}"),
    });

    const DETAIL_KEYS: &[&str] = &[
        "last-assistant-message",
        "last_assistant_message",
        "message",
        "reason",
        "tool_name",
    ];
    let detail = payload.and_then(|v| {
        DETAIL_KEYS.iter().find_map(|key| {
            v.get(*key)
                .and_then(Value::as_str)
                .map(sanitize_excerpt)
                .filter(|s| !s.is_empty())
        })
    });

    let body = detail.unwrap_or_else(|| sanitize_excerpt(&format!("Event: {event}")));
    (title, body)
}

fn run_bounded(bin: &Path, args: &[&str], timeout: Duration) -> Result<(), String> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", bin.display()))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(format!("{} exited with {status}", bin.display()));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{} timed out", bin.display()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(err) => return Err(format!("wait failed for {}: {err}", bin.display())),
        }
    }
}

pub fn deliver_notification(
    paths: &ExtPaths,
    backend: &str,
    group: &str,
    event: &str,
    title: &str,
    body: &str,
    dry_run: bool,
) -> Result<(), String> {
    if dry_run {
        println!(
            "{}",
            json!({
                "dry_run": true,
                "backend": backend,
                "group": group,
                "event": event,
                "title": title,
                "body": body
            })
        );
        return Ok(());
    }
    let timeout = Duration::from_secs(4);
    let notif_id = format!("codex-ext-{event}");
    if matches!(backend, "notification" | "both") {
        let bin = paths.prefix.join("bin/termux-notification");
        run_bounded(
            &bin,
            &[
                "--id",
                &notif_id,
                "--group",
                group,
                "--title",
                title,
                "--content",
                body,
            ],
            timeout,
        )?;
    }
    if matches!(backend, "toast" | "both") {
        let bin = paths.prefix.join("bin/termux-toast");
        let toast_msg = format!("{title}: {body}");
        run_bounded(&bin, &["-s", &toast_msg], timeout)?;
    }
    Ok(())
}

pub fn read_event_payload(arg_payload: Option<&str>) -> Option<Value> {
    if let Some(raw) = arg_payload {
        if let Ok(v) = serde_json::from_str::<Value>(raw) {
            return Some(v);
        }
    }
    if !io::stdin().is_terminal() {
        let mut buf = String::new();
        if io::stdin()
            .take(MAX_STDIN_PAYLOAD)
            .read_to_string(&mut buf)
            .is_ok()
        {
            if let Ok(v) = serde_json::from_str::<Value>(&buf) {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::now_millis;

    #[test]
    fn config_toml_preserves_comments_and_tables() {
        let dir = std::env::temp_dir().join(format!(
            "cdx-notify-{}-{}",
            std::process::id(),
            now_millis()
        ));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        let original =
            "# user header\nmodel = \"gpt-5.4\"\n\n[tui]\n# keep comment\nfullscreen = true\n";
        fs::write(&cfg, original).unwrap();

        let after_on = prepare_stop_notify(&cfg, true).unwrap().unwrap();
        fs::write(&cfg, &after_on).unwrap();
        assert!(after_on.contains("# user header\n"));
        assert!(after_on.contains(STOP_NOTIFY_LINE));
        assert!(after_on.contains("[tui]\n# keep comment\nfullscreen = true\n"));
        assert!(config_toml_has_stop_notify(&cfg).unwrap());

        // Idempotent re-enable
        assert!(prepare_stop_notify(&cfg, true).unwrap().is_none());

        // Disable removes only our notify line
        let after_off = prepare_stop_notify(&cfg, false).unwrap().unwrap();
        assert!(!after_off.contains(STOP_NOTIFY_LINE));
        assert!(after_off.contains("# user header\nmodel = \"gpt-5.4\"\n"));
        assert!(after_off.contains("[tui]\n# keep comment\nfullscreen = true\n"));

        // Existing user notify argv must survive both enable and disable.
        let multi = "model = \"gpt-5.4\"\nnotify = [\n  \"old-tool\",\n  \"--arg\" # comment [ignored]\n]\n\n[tui]\nfullscreen = true\n";
        fs::write(&cfg, multi).unwrap();
        assert!(prepare_stop_notify(&cfg, true)
            .unwrap_err()
            .contains("different notify command"));
        let after_multi = fs::read_to_string(&cfg).unwrap();
        assert!(
            after_multi.contains("notify = [\n  \"old-tool\",\n  \"--arg\" # comment [ignored]\n]")
        );
        assert_eq!(after_multi, multi);
        assert!(!after_multi.contains(STOP_NOTIFY_LINE));
        assert!(prepare_stop_notify(&cfg, false).unwrap().is_none());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), after_multi);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hooks_json_preserves_user_hooks_and_manages_codex_ext_entries() {
        let dir =
            std::env::temp_dir().join(format!("cdx-hooks-{}-{}", std::process::id(), now_millis()));
        fs::create_dir_all(&dir).unwrap();
        let hooks = dir.join("hooks.json");
        fs::write(
            &hooks,
            serde_json::to_string_pretty(&json!({
                "hooks": {
                    "PermissionRequest": [{
                        "matcher": "bash",
                        "hooks": [{"type": "command", "command": "my-custom-hook"}]
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let rendered = prepare_hooks_json(
            &hooks,
            &["PermissionRequest".to_owned(), "SubagentStop".to_owned()],
        )
        .unwrap()
        .unwrap();
        fs::write(&hooks, rendered).unwrap();
        let events = list_configured_hooks_json_events(&hooks).unwrap();
        assert_eq!(events, vec!["PermissionRequest", "SubagentStop"]);

        // Disable codex-ext hooks: user hook MUST remain!
        let rendered = prepare_hooks_json(&hooks, &[]).unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(
            parsed["hooks"]["PermissionRequest"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            parsed["hooks"]["PermissionRequest"][0]["hooks"][0]["command"],
            "my-custom-hook"
        );
        assert!(parsed["hooks"].get("SubagentStop").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_notification_sanitizes_and_bounds_excerpt() {
        let payload = json!({
            "cwd": "/tmp/\x1b[31mmy-project\x1b[0m\n",
            "last-assistant-message": "Hello\n\tworld\x1b[31m! ".repeat(20)
        });
        let (title, body) = format_notification("Stop\x1b[33m\r\n", Some(&payload));
        assert_eq!(title, "Codex (my-project) — Stop");
        assert!(body.chars().count() <= 161);
        assert!(!body.contains('\n'));
        assert!(!body.contains('\x1b'));
        assert!(!body.contains("[31m"));
    }

    #[test]
    fn format_notification_preserves_text_after_unterminated_csi() {
        let payload = json!({"message": "prefix \x1b[31;42 trailing visible text"});
        let (_, body) = format_notification("Stop", Some(&payload));
        assert!(!body.contains('\x1b'));
        assert!(body.contains("trailing visible text"), "swallowed: {body}");

        let eof = json!({"message": "done \x1b[31;42"});
        let (_, eof_body) = format_notification("Stop", Some(&eof));
        assert!(!eof_body.contains('\x1b'));
        assert!(eof_body.starts_with("done"), "unexpected: {eof_body}");
    }

    #[test]
    fn format_notification_redacts_secrets_before_truncation() {
        let prefix = "a".repeat(150);
        let payload = json!({
            "message": format!("{prefix} sk-supersecret99999999999999")
        });
        let (_, body) = format_notification("Stop", Some(&payload));
        assert!(!body.contains("supersecret"), "leaked: {body}");
        assert!(body.chars().count() <= 161);

        let multi = json!({
            "message": "Bearer tok.123 sk-abc ghp_123 gho_456 github_pat_789 xoxb-111 Desk task"
        });
        let (_, multi_body) = format_notification("Stop", Some(&multi));
        for secret in [
            "tok.123",
            "sk-abc",
            "ghp_123",
            "gho_456",
            "github_pat_789",
            "xoxb-111",
        ] {
            assert!(
                !multi_body.contains(secret),
                "leaked {secret}: {multi_body}"
            );
        }
        assert!(
            multi_body.contains("Desk task"),
            "over-redacted: {multi_body}"
        );
    }

    #[test]
    fn format_notification_falls_through_blank_ansi_only_and_non_string_fields() {
        let payload = json!({
            "last-assistant-message": "\x1b[31m\x1b[0m   ",
            "last_assistant_message": 42,
            "message": null,
            "reason": "",
            "tool_name": "termux_shell"
        });
        let (_, body) = format_notification("PostToolUse", Some(&payload));
        assert_eq!(body, "termux_shell");

        let empty = json!({"last-assistant-message": "   "});
        let (title, fallback) = format_notification("Interrupt\x1b[0m", Some(&empty));
        assert_eq!(title, "Codex — Interrupt");
        assert_eq!(fallback, "Event: Interrupt");
    }

    #[test]
    fn notification_display_redacts_cwd_event_and_fallback_without_changing_payload() {
        let payload = json!({"cwd": "/tmp/ghp_SYNTHETIC_CWD", "message": "  "});
        let original = payload.clone();
        let (title, fallback) =
            format_notification("Bearer \x1b[31mSYNTHETIC_EVENT\x1b[0m", Some(&payload));
        assert_eq!(title, "Codex ([REDACTED]) — [REDACTED]");
        assert_eq!(fallback, "Event: [REDACTED]");
        assert_eq!(payload, original);
    }

    #[test]
    fn notification_display_bounds_complete_unicode_title_and_fallback_after_redaction() {
        let prefix = "한".repeat(145);
        let event = format!("{prefix} sk-SYNTHETIC {}!", "🦀".repeat(200));
        let (title, fallback) = format_notification(&event, None);
        for (field, label) in [(title, "Codex — "), (fallback, "Event: ")] {
            let clean = format!("{label}{prefix} [REDACTED] {}!", "🦀".repeat(200));
            let expected = format!("{}…", clean.chars().take(160).collect::<String>());
            assert_eq!(field, expected);
        }
    }
}
