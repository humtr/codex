use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PublicDispatchRoute {
    Update(Vec<OsString>),
    Upstream(Vec<OsString>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DispatchPlanError {
    UnsupportedSandboxMode(String),
    UnsupportedSandboxCommand,
    UpstreamUpdaterDisabled,
}

impl std::fmt::Display for DispatchPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DispatchPlanError::UnsupportedSandboxMode(mode) => write!(
                f,
                "sandbox mode '{mode}' is unsupported on Termux because Android kernels lack Linux Landlock/user-namespace isolation; use 'danger-full-access' (the wrapper default)"
            ),
            DispatchPlanError::UnsupportedSandboxCommand => f.write_str(
                "'codex sandbox linux' is unsupported on Termux because Android kernels lack Linux Landlock/seccomp-user-namespace sandboxing",
            ),
            DispatchPlanError::UpstreamUpdaterDisabled => f.write_str(
                "upstream self-updater is disabled on Termux; run 'codex update' directly without global flags",
            ),
        }
    }
}

impl std::error::Error for DispatchPlanError {}

fn upstream_global_option_takes_separate_value(value: &str) -> bool {
    matches!(
        value,
        "-c" | "--config"
            | "--enable"
            | "--disable"
            | "--remote"
            | "--remote-auth-token-env"
            | "-s"
            | "--sandbox"
            | "-a"
            | "--ask-for-approval"
            | "-m"
            | "--model"
            | "-p"
            | "--profile"
            | "-C"
            | "--cd"
            | "-i"
            | "--image"
            | "--local-provider"
            | "--add-dir"
            | "--env"
    )
}

fn app_server_option_takes_separate_value(value: &str) -> bool {
    matches!(
        value,
        "--startup-client-info"
            | "--cloud-skills-snapshot"
            | "--code-mode-host"
            | "--listen"
            | "--ws-auth"
            | "--ws-token-file"
            | "--ws-token-sha256"
            | "--ws-shared-secret-file"
            | "--ws-issuer"
            | "--ws-audience"
            | "--ws-max-clock-skew-seconds"
    )
}

fn is_non_daemon_top_level_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "exec"
            | "e"
            | "review"
            | "login"
            | "logout"
            | "mcp"
            | "plugin"
            | "completion"
            | "sandbox"
            | "debug"
            | "execpolicy"
            | "apply"
            | "a"
            | "queue"
            | "archive"
            | "delete"
            | "migrate-rollouts"
            | "migrate-nfs-db"
            | "unarchive"
            | "cloud"
            | "cloud-tasks"
            | "responses-api-proxy"
            | "stdio-to-uds"
            | "exec-server"
            | "features"
            | "help"
            | "doctor"
    )
}

fn is_upstream_help_or_version_flag(arg: &str) -> bool {
    matches!(arg, "--help" | "--version")
        || arg.strip_prefix('-').is_some_and(|flags| {
            !flags.is_empty() && flags.bytes().all(|flag| matches!(flag, b'h' | b'V'))
        })
}

fn unsupported_sandbox_mode(value: &str) -> Option<&str> {
    match value {
        "read-only" | "workspace-write" => Some(value),
        _ => None,
    }
}

fn config_override_sandbox_mode(override_expr: &str) -> Option<&str> {
    let (key, raw_value) = override_expr.split_once('=')?;
    if key.trim() != "sandbox_mode" {
        return None;
    }
    let value = raw_value.trim();
    let unquoted = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
        })
        .unwrap_or(value);
    Some(unquoted)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingGlobalValue {
    None,
    Other,
    Sandbox,
    Config,
}

#[derive(Default)]
pub(super) struct UpstreamArgScan {
    update_index: Option<usize>,
    sandbox_error: Option<DispatchPlanError>,
    pub(super) help_or_version: bool,
    pub(super) upstream_invocation_requires_daemon_settings: bool,
    pub(super) upstream_invocation_initializes_managed_daemon: bool,
}

impl UpstreamArgScan {
    pub(super) fn new(args: &[OsString]) -> Self {
        let mut scan = Self::default();
        let mut top_level_pending = true;
        let mut help_pending = true;
        let mut global_done = false;
        let mut daemon_done = false;
        let mut global_value = PendingGlobalValue::None;
        let mut daemon_value = false;
        let mut sandbox_positionals = [None; 2];
        let mut sandbox_count = 0;
        let mut daemon_positionals = [None; 3];
        let mut daemon_count = 0;
        let mut daemon_disabled = false;

        // Top-level routing and the sandbox guard consume global option values.
        // The daemon view also consumes app-server-specific values, including a
        // literal "--" when it occupies a value slot in that view.
        for (index, raw) in args.iter().enumerate() {
            if global_done && daemon_done {
                break;
            }
            let arg = raw.to_str();
            let takes_value = arg.is_some_and(upstream_global_option_takes_separate_value);
            if !global_done {
                if global_value != PendingGlobalValue::None {
                    match global_value {
                        PendingGlobalValue::Sandbox => scan.check_sandbox_mode(arg),
                        PendingGlobalValue::Config => {
                            scan.check_sandbox_mode(arg.and_then(config_override_sandbox_mode));
                        }
                        PendingGlobalValue::Other | PendingGlobalValue::None => {}
                    }
                    global_value = PendingGlobalValue::None;
                } else if arg == Some("--") {
                    global_done = true;
                } else {
                    global_value = if matches!(arg, Some("--sandbox" | "-s")) {
                        PendingGlobalValue::Sandbox
                    } else if matches!(arg, Some("--config" | "-c")) {
                        PendingGlobalValue::Config
                    } else if takes_value {
                        PendingGlobalValue::Other
                    } else {
                        PendingGlobalValue::None
                    };
                    if help_pending {
                        if arg.is_some_and(|arg| {
                            arg == "help" || is_upstream_help_or_version_flag(arg)
                        }) {
                            scan.help_or_version = true;
                            help_pending = false;
                        } else if arg.is_none_or(|arg| !arg.starts_with('-')) {
                            help_pending = false;
                        }
                    }
                    if !raw.as_bytes().starts_with(b"-") {
                        if top_level_pending {
                            scan.update_index = (arg == Some("update")).then_some(index);
                            top_level_pending = false;
                        }
                        if let Some(arg) = arg {
                            if sandbox_count < sandbox_positionals.len() {
                                sandbox_positionals[sandbox_count] = Some(arg);
                                sandbox_count += 1;
                            }
                        }
                    } else if global_value == PendingGlobalValue::None {
                        if let Some(arg) = arg {
                            let inline_sandbox = arg
                                .strip_prefix("--sandbox=")
                                .or_else(|| arg.strip_prefix("-s="))
                                .or_else(|| arg.strip_prefix("-s"));
                            let inline_config = arg
                                .strip_prefix("--config=")
                                .or_else(|| arg.strip_prefix("-c="))
                                .or_else(|| arg.strip_prefix("-c"))
                                .and_then(config_override_sandbox_mode);
                            scan.check_sandbox_mode(inline_sandbox.or(inline_config));
                        }
                    }
                }
            }

            if !daemon_done {
                match arg {
                    _ if daemon_value => daemon_value = false,
                    Some("--") => daemon_done = true,
                    Some(arg) if arg.starts_with('-') => {
                        daemon_disabled |= matches!(arg, "--no-daemon" | "--remote" | "--cloud")
                            || arg.starts_with("--remote=")
                            || is_upstream_help_or_version_flag(arg);
                        daemon_value = takes_value
                            || (daemon_positionals[0] == Some("app-server")
                                && app_server_option_takes_separate_value(arg));
                    }
                    _ if daemon_count < daemon_positionals.len() => {
                        daemon_positionals[daemon_count] = Some(arg.unwrap_or(""));
                        daemon_count += 1;
                    }
                    _ => {}
                }
            }
        }
        if scan.sandbox_error.is_none() && sandbox_positionals == [Some("sandbox"), Some("linux")] {
            scan.sandbox_error = Some(DispatchPlanError::UnsupportedSandboxCommand);
        }
        scan.upstream_invocation_requires_daemon_settings = !scan.help_or_version
            && !daemon_disabled
            && !daemon_positionals[0].is_some_and(is_non_daemon_top_level_command);
        scan.upstream_invocation_initializes_managed_daemon =
            !daemon_disabled && initializes_managed_daemon(daemon_positionals);
        scan
    }

    fn check_sandbox_mode(&mut self, value: Option<&str>) {
        if self.sandbox_error.is_none() {
            if let Some(mode) = value.and_then(unsupported_sandbox_mode) {
                self.sandbox_error =
                    Some(DispatchPlanError::UnsupportedSandboxMode(mode.to_owned()));
            }
        }
    }

    fn sandbox_result(&self) -> Result<(), DispatchPlanError> {
        self.sandbox_error.clone().map_or(Ok(()), Err)
    }
}

fn initializes_managed_daemon(positionals: [Option<&str>; 3]) -> bool {
    match positionals {
        [None, ..] => true,
        [Some("resume" | "fork" | "agents"), ..] => true,
        [Some("app-server"), Some("daemon"), Some("start" | "restart" | "bootstrap")] => true,
        [Some("app-server"), ..] => false,
        [Some("remote-control"), None | Some("start"), ..] => true,
        [Some("remote-control"), ..] => false,
        [Some(cmd), ..] if is_non_daemon_top_level_command(cmd) || cmd == "update" => false,
        [Some(_), ..] => true,
    }
}

pub(super) fn plan_public_dispatch(
    args: Vec<OsString>,
    scan: &UpstreamArgScan,
) -> Result<PublicDispatchRoute, DispatchPlanError> {
    match scan.update_index {
        Some(0) => return Ok(PublicDispatchRoute::Update(args[1..].to_vec())),
        Some(_) => return Err(DispatchPlanError::UpstreamUpdaterDisabled),
        None => {}
    }
    scan.sandbox_result()?;
    Ok(PublicDispatchRoute::Upstream(args))
}

#[cfg(test)]
mod tests {
    use super::{DispatchPlanError, PublicDispatchRoute, UpstreamArgScan};
    use crate::run_public_main;
    use crate::tests::os_vec;
    use std::ffi::OsString;

    #[test]
    fn public_dispatch_routes_wrapper_commands_and_passes_daemon_and_remote_control() {
        assert_eq!(
            plan_public_dispatch(os_vec(&["update", "--upstream"])).unwrap(),
            PublicDispatchRoute::Update(os_vec(&["--upstream"]))
        );
        assert_eq!(
            plan_public_dispatch(os_vec(&["doctor", "--json"])).unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&["doctor", "--json"]))
        );
        assert_eq!(
            plan_public_dispatch(os_vec(&["wrapper", "status", "--json"])).unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&["wrapper", "status", "--json"]))
        );
        assert_eq!(
            plan_public_dispatch(os_vec(&["app-server", "daemon", "--listen", "stdio://"]))
                .unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&[
                "app-server",
                "daemon",
                "--listen",
                "stdio://"
            ]))
        );
        assert_eq!(
            plan_public_dispatch(os_vec(&["app-server", "daemon", "update", "--from-cli"]))
                .unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&[
                "app-server",
                "daemon",
                "update",
                "--from-cli"
            ]))
        );
        assert_eq!(
            plan_public_dispatch(os_vec(&["--", "update"])).unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&["--", "update"]))
        );
        assert_eq!(
            plan_public_dispatch(os_vec(&["-c", "model=update", "exec", "hi"])).unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&["-c", "model=update", "exec", "hi"]))
        );
        assert!(matches!(
            plan_public_dispatch(os_vec(&["-c", "foo=bar", "update"])),
            Err(DispatchPlanError::UpstreamUpdaterDisabled)
        ));
        assert!(matches!(
            plan_public_dispatch(os_vec(&["--search", "update"])),
            Err(DispatchPlanError::UpstreamUpdaterDisabled)
        ));
        assert_eq!(run_public_main(os_vec(&["-c", "foo=bar", "update"])), 2);
        assert_eq!(
            plan_public_dispatch(os_vec(&["remote-control"])).unwrap(),
            PublicDispatchRoute::Upstream(os_vec(&["remote-control"]))
        );
    }

    #[test]
    fn cloud_environment_values_are_not_wrapper_commands() {
        for env in ["update", "doctor", "wrapper", "review"] {
            for args in [
                os_vec(&["--cloud", "--env", env, "hello"]),
                os_vec(&["--cloud", &format!("--env={env}"), "hello"]),
                os_vec(&["agents", "--cloud", "--env", env]),
            ] {
                let scan = UpstreamArgScan::new(&args);
                assert_eq!(
                    super::plan_public_dispatch(args.clone(), &scan).unwrap(),
                    PublicDispatchRoute::Upstream(args)
                );
                assert!(!scan.upstream_invocation_requires_daemon_settings);
                assert!(!scan.upstream_invocation_initializes_managed_daemon);
            }
        }
        assert!(matches!(
            plan_public_dispatch(os_vec(&["--env", "review", "update"])),
            Err(DispatchPlanError::UpstreamUpdaterDisabled)
        ));
    }

    #[test]
    fn dispatch_keeps_non_utf8_option_values_and_positional_prompts_distinct() {
        use std::os::unix::ffi::OsStringExt as _;

        let raw = OsString::from_vec(vec![0xff]);
        assert_eq!(
            run_public_main([OsString::from("-c"), raw.clone(), OsString::from("update")]),
            2
        );
        let prompt = vec![raw, OsString::from("update")];
        assert_eq!(
            plan_public_dispatch(prompt.clone()).unwrap(),
            PublicDispatchRoute::Upstream(prompt)
        );
        let flag = OsString::from_vec(b"--unknown=\xff".to_vec());
        assert!(plan_public_dispatch(vec![flag, OsString::from("update")]).is_err());
    }

    #[test]
    fn passthrough_sandbox_guard_blocks_unsupported_linux_sandboxes() {
        assert!(plan_public_dispatch(os_vec(&["exec", "--sandbox", "read-only", "hi"])).is_err());
        for args in [
            ["-sread-only", "exec", "hi"],
            ["-sworkspace-write", "exec", "hi"],
            ["-s=read-only", "exec", "hi"],
            ["exec", "-sread-only", "hi"],
        ] {
            assert_eq!(run_public_main(os_vec(&args)), 2);
        }
        assert!(plan_public_dispatch(os_vec(&["exec", "--", "-sread-only"])).is_ok());
        assert!(plan_public_dispatch(os_vec(&["-sdanger-full-access", "exec", "hi"])).is_ok());
        assert!(plan_public_dispatch(os_vec(&["-s=workspace-write", "exec", "hi"])).is_err());
        assert!(plan_public_dispatch(os_vec(&["sandbox", "linux", "true"])).is_err());
        assert!(
            plan_public_dispatch(os_vec(&["--sandbox", "danger-full-access", "exec", "hi"]))
                .is_ok()
        );
        assert!(plan_public_dispatch(os_vec(&["exec", "--", "--sandbox", "read-only"])).is_ok());
    }

    #[test]
    fn config_override_sandbox_guard_blocks_unsupported_modes() {
        for (args, expected) in [
            (&["-c", "sandbox_mode=read-only", "hi"][..], "read-only"),
            (
                &["-c", "sandbox_mode=\"workspace-write\"", "hi"][..],
                "workspace-write",
            ),
            (
                &["--config", "sandbox_mode='read-only'", "hi"][..],
                "read-only",
            ),
            (
                &["--config=sandbox_mode=workspace-write", "hi"][..],
                "workspace-write",
            ),
            (&["-c=sandbox_mode=read-only", "hi"][..], "read-only"),
            (
                &["-csandbox_mode=workspace-write", "hi"][..],
                "workspace-write",
            ),
            (
                &["-c", "  sandbox_mode = \"read-only\"  ", "hi"][..],
                "read-only",
            ),
        ] {
            assert_eq!(
                plan_public_dispatch(os_vec(args)),
                Err(DispatchPlanError::UnsupportedSandboxMode(
                    expected.to_owned()
                ))
            );
            assert_eq!(run_public_main(os_vec(args)), 2);
        }
    }

    #[test]
    fn config_override_sandbox_guard_allows_safe_nested_post_dash_and_preserves_update_and_non_utf8(
    ) {
        use std::os::unix::ffi::OsStringExt as _;

        for args in [
            &["-c", "sandbox_mode=danger-full-access", "hi"][..],
            &["-c", "sandbox_mode = \"danger-full-access\"", "hi"][..],
            &["--config", "sandbox_mode='danger-full-access'", "hi"][..],
            &["-c", "foo.sandbox_mode=read-only", "hi"][..],
            &["-c", "prompt=\"sandbox_mode=read-only\"", "hi"][..],
            &["--", "-c", "sandbox_mode=read-only"][..],
            &["--model", "-csandbox_mode=read-only", "hi"][..],
        ] {
            assert!(
                plan_public_dispatch(os_vec(args)).is_ok(),
                "should allow {args:?}"
            );
        }
        assert_eq!(
            plan_public_dispatch(os_vec(&["-c", "sandbox_mode=read-only", "update"])),
            Err(DispatchPlanError::UpstreamUpdaterDisabled)
        );
        let raw = OsString::from_vec(vec![0xff]);
        let ok_args = vec![
            OsString::from("-c"),
            OsString::from("sandbox_mode=danger-full-access"),
            raw.clone(),
        ];
        assert_eq!(
            plan_public_dispatch(ok_args.clone()),
            Ok(PublicDispatchRoute::Upstream(ok_args))
        );
        let bad_args = vec![
            OsString::from("-c"),
            OsString::from("sandbox_mode=read-only"),
            raw,
        ];
        assert_eq!(
            plan_public_dispatch(bad_args),
            Err(DispatchPlanError::UnsupportedSandboxMode(
                "read-only".to_owned()
            ))
        );
    }

    #[test]
    fn help_and_version_fast_path_skips_daemon_settings() {
        assert!(is_help_or_version_invocation(&os_vec(&["--version"])));
        assert!(is_help_or_version_invocation(&os_vec(&["-V"])));
        assert!(is_help_or_version_invocation(&os_vec(&[
            "-c", "foo=bar", "--help"
        ])));
        assert!(is_help_or_version_invocation(&os_vec(&["help", "exec"])));
        assert!(!is_help_or_version_invocation(&os_vec(&[
            "exec",
            "--version"
        ])));
        assert!(!is_help_or_version_invocation(&os_vec(&[
            "app-server",
            "daemon"
        ])));
        assert!(!is_help_or_version_invocation(&[]));
    }

    #[test]
    fn managed_daemon_init_classification_matches_upstream_startup_routes() {
        // Routes that initialize managed daemon on a fresh CODEX_HOME
        for args in [
            &[][..],
            &["hello"][..],
            &["-p", "review", "검토해 줘"][..],
            &["-c", "k=--no-daemon", "prompt"][..],
            &["--", "--no-daemon"][..],
            &["--", "--help"][..],
            &["--", "-hV"][..],
            &["--model", "-hV", "prompt"][..],
            &["--model", "--cloud", "prompt"][..],
            &["--", "--cloud"][..],
            &["-m-hV", "prompt"][..],
            &["resume"][..],
            &["resume", "--last"][..],
            &["fork", "019c0000-0000-7000-8000-000000000001"][..],
            &["agents"][..],
            &["app-server", "daemon", "start"][..],
            &["app-server", "daemon", "restart"][..],
            &["app-server", "daemon", "bootstrap"][..],
            &["app-server", "-c", "k=v", "daemon", "start"][..],
            &["remote-control"][..],
            &["remote-control", "start"][..],
        ] {
            let v = os_vec(args);
            assert!(
                upstream_invocation_initializes_managed_daemon(&v),
                "expected daemon init for {args:?}"
            );
            assert!(
                upstream_invocation_requires_daemon_settings(&v),
                "expected daemon settings requirement for {args:?}"
            );
        }

        // Routes that must NOT pre-create `packages/app-server-daemon/current`
        for args in [
            &["--help"][..],
            &["--version"][..],
            &["-hV"][..],
            &["-Vh"][..],
            &["-p", "review", "-hV"][..],
            &["help"][..],
            &["app-server", "daemon", "start", "--help"][..],
            &["resume", "--help"][..],
            &["agents", "-h"][..],
            &["--no-daemon"][..],
            &["--cloud"][..],
            &["--cloud", "prompt"][..],
            &["resume", "--cloud", "--last"][..],
            &["agents", "--cloud"][..],
            &["resume", "--no-daemon"][..],
            &["fork", "--remote", "unix:///tmp/s"][..],
            &["agents", "--remote=ws://127.0.0.1:8080"][..],
            &["remote-control", "--no-daemon"][..],
            &["app-server", "daemon", "stop"][..],
            &["app-server", "daemon", "version"][..],
            &["app-server", "daemon", "update", "--from-cli", "--yes"][..],
            &["app-server", "daemon", "enable-remote-control"][..],
            &["app-server", "daemon", "disable-remote-control"][..],
            &["app-server"][..],
            &["app-server", "--listen", "stdio://"][..],
            &["app-server", "proxy"][..],
            &["remote-control", "stop"][..],
            &["remote-control", "pair"][..],
            &["exec", "hi"][..],
            &["e", "hi"][..],
            &["review"][..],
            &["login"][..],
            &["logout"][..],
            &["queue", "--thread", "t", "--message", "m"][..],
            &["features", "list"][..],
        ] {
            let v = os_vec(args);
            assert!(
                !upstream_invocation_initializes_managed_daemon(&v),
                "unexpected daemon init for {args:?}"
            );
        }

        // `daemon version` / `daemon update` still require daemon settings integrity
        assert!(upstream_invocation_requires_daemon_settings(&os_vec(&[
            "app-server",
            "daemon",
            "version",
        ])));
        assert!(upstream_invocation_requires_daemon_settings(&os_vec(&[
            "app-server",
            "daemon",
            "update",
            "--from-cli",
            "--yes",
        ])));
    }

    fn plan_public_dispatch(args: Vec<OsString>) -> Result<PublicDispatchRoute, DispatchPlanError> {
        let scan = UpstreamArgScan::new(&args);
        super::plan_public_dispatch(args, &scan)
    }
    fn is_help_or_version_invocation(args: &[OsString]) -> bool {
        UpstreamArgScan::new(args).help_or_version
    }
    fn upstream_invocation_initializes_managed_daemon(args: &[OsString]) -> bool {
        UpstreamArgScan::new(args).upstream_invocation_initializes_managed_daemon
    }
    fn upstream_invocation_requires_daemon_settings(args: &[OsString]) -> bool {
        UpstreamArgScan::new(args).upstream_invocation_requires_daemon_settings
    }
}
