# Opt-In `runit` 3-State Generation Supervision

**Status:** Normative annex of [SPEC.md](../../SPEC.md) for Stage 2 background
services (`termux-shell-tunnel`, `termux-codex-tunnel`, `chatgpt-provider`,
`termux-chatgpt-tunnel`, optional Slice 7 `termux-orch-relay` /
`termux-orch-tunnel`, and `tunnel-client`). Implemented by
[scripts/runit_service.py](../../scripts/runit_service.py).

---

## 1. Immutable Generation Layout & Opt-In Enrollment

- Every supervised Stage 2 component stores immutable verified generations under
  the unified canonical XDG `codex/` namespace:
  ```text
  $HOME/.local/lib/codex/<component>/generations/<version>/<binary>
  $HOME/.local/lib/codex/<component>/current  -> generations/<active_version>
  $HOME/.local/lib/codex/<component>/previous -> generations/<previous_version>
  ```
  (for example `mcp/termux-shell`, `mcp/termux-codex`, `mcp/termux-chatgpt`,
  `providers/chatgpt`, `transport/tunnel-client`; service logs live under
  `$HOME/.local/state/codex/services/<service>/log`).
- **Opt-in invariant:** Installing or updating a component binary **never**
  auto-enrolls a new `runit` service under `$PREFIX/var/service/`. Enrollment
  happens only through an explicit `enroll` action.
- **Stable `current` execution:** Generated `$PREFIX/var/service/<service>/run`
  scripts execute `$HOME/.local/lib/codex/<component>/current/<binary>` rather than
  hardcoded versioned paths, ensuring reboots and `runsvdir` restarts always
  launch the selected generation.
- **MCP supervision (native parallel UDS `http-streamable` and legacy stdio runner):**
  - **Preferred parallel UDS layout:** Each MCP worker (`termux-{shell,codex,chatgpt,orch}-mcp`)
    runs as its own direct `runit` service listening on a private `0600` Unix
    domain socket (`--unix-socket $HOME/.local/state/codex/services/<svc>/mcp.sock`),
    and its companion tunnel (`termux-{shell,codex,chatgpt,orch}-tunnel`) runs
    `transport/tunnel-client` directly over upstream `http-streamable` (`mcp.server_urls`
    with `unix_socket`, `oauth_discovery: disabled`, `startup_wait_timeout: 30s`).
    Updating `tunnel-client` or an MCP worker refreshes its own service cleanly
    without patching upstream `tunnel-client`'s transport or dispatcher code.
    For `termux-orch`, `termux-orch-mcp` coordinates with
    `--companion-service termux-orch-relay` so both share one verified Orch generation.
  - **Legacy tunnel-wrapped stdio (`--runner-component` / `--runner-binary`):**
    For services where a transport runner hosts a stdio MCP child process,
    `run` executes `<runner>/current/<runner-binary>`. Both `status` and
    `activate` verify the live runner PID's `/proc/<pid>/exe` and the live MCP
    child's executable (including deleted MCP child images in `deleted_image`),
    failing closed on `/proc` errors or overlapping children. A running runner
    with no observed MCP child remains pending. When legacy `termux-orch-tunnel`
    hosts stdio alongside `termux-orch-relay`, pass
    `--companion-service termux-orch-relay`.
  - The activation receipt is stored under
    `$HOME/.local/state/codex/services/<service>/active-generation.json`.
  - Enrollment of known MCP tunnel services (both direct `termux-*-tunnel` under
    `transport/tunnel-client` and legacy `mcp/*` with `tunnel-client`)
    explicitly disables the admin UI's embedded Codex bridge via
    `--admin-ui.codex-enabled=false` (and newly generated MCP YAML declares
    `admin_ui.codex_enabled: false`). Conflicting enrollment flags or
    `ADMIN_UI_CODEX_ENABLED` values are refused before modifying service files.
- **Hyphenated readiness / busy-check commands & timeout safety:**
  `--readiness-cmd` and `--busy-check-cmd` accept hyphenated subcommand flags
  (such as `curl -fsS http://127.0.0.1:4319/healthz`) cleanly; command timeouts
  are treated fail-closed (`readiness_ok=false` in `status`, deferred busy
  guard or automatic rollback in `activate`) rather than crashing the CLI.
  For a tunnel with a dynamically assigned port, the readiness command
  reads the service's current `health.url` on each invocation before probing
  `/readyz`.

---

## 2. Mandatory 3-State Visibility

`status` must never conflate package installation with live service activation.
It reports three independent fields:

1. **`selected_generation`**: version, resolved binary path, and SHA-256 of the
   `current` symlink target (plus retained `previous_version`).
2. **`running_generation`**: live PID, `/proc/<pid>/stat` start ticks,
   `/proc/<pid>/exe` (explicitly flagging `(deleted)` images), derived running
   version, and readiness check result.
3. **`activation_state`**:
   - `active`: running PID's `/proc/<pid>/exe` matches `selected_generation`
     and readiness passes.
   - `pending_activation`: `selected_generation` differs from the running
     process image (e.g. deferred due to active work or awaiting restart).
   - `stopped` / `not_enrolled` / `error`.

Runit reports the logger separately. A live logger leaves a stopped service
in `stopped` with no running service PID.

---

## 3. Safe Rebinding and Automatic Rollback

- Before restarting an enrolled running service, `activate` runs any declared
  busy-check guard. If active work/leases exist, it does **not** force-kill the
  service; it leaves the old process operational and reports
  `pending_activation`.
  With companions, a busy guard also leaves the shared selection in place.
- Activation and rollback hold the component's activation lock. When idle,
  activation stops the primary and all running companions and waits for their
  observed MCP children to exit before changing `previous` and `current`.
  It uses atomic symlink replacement and starts the companions before the
  primary. Each start requires a new `(pid, start_ticks)`, the matching
  executable, and readiness within the bounded timeout.
- After a failed start or readiness check, activation stops the attempted
  services before restoring the prior selection. If an attempted service
  ignores the stop within the grace period, runit sends `SIGKILL` to that
  service. Activation still waits for observed MCP children to exit and
  reports incomplete recovery if any remain. The same readiness check
  applies to the restored primary service.
- When a runner publishes the service's `health.url`, activation checks
  that the file is refreshed and that the resulting loopback `/readyz`
  responds before confirming the new process identity.
- A shared-ledger rollback also requires the prior generation to understand
  the bytes and execution state the candidate may have written before
  readiness. Validate schema-changing upgrades and rollback separately
  against disposable ledgers.
- For the ChatGPT Provider, the supervisor checks the verified binaries'
  `binding-reader-level` under the existing activation lock. The legacy
  unknown-command response identifies level 0. Explicit rollback,
  named activation and automatic recovery refuse a lower level before
  changing selection, including when the service is stopped. If readiness
  fails after a reader-level upgrade, the attempted services stop and the
  supervisor reports incomplete recovery while the upgraded reader remains
  selected. A reader level promises support for the lower levels' state.
  The installer requires the guarded activation option so an older
  supervisor cannot perform this transition on the updated install path.
  Install the guard-capable supervisor before selecting a level-1 Provider.
