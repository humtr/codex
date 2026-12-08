# Independent Termux MCP Shell (`@TermuxShell`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
[docs/ARCHITECTURE.md](../ARCHITECTURE.md) tracks implemented code and
[CURRENT.md](../../CURRENT.md) records verified device/CI receipts.

---

## 1. Purpose and Zero-Dependency Recovery Plane

`termux_shell` is the single static MCP tool exposed by the standalone
`termux-shell-mcp` worker (`mcp/termux-shell`, own `[workspace]`, built over
`crates/mcp-kit`). It runs host commands under the Termux app UID with **zero**
runtime dependency on `codex` Wrapper, `codex app-server daemon`,
`chatgpt-provider`, or Linux ChatGPT AppHost so it remains available as an
independent recovery and automation plane even if every other component is down.

- **Exactly one static tool:** `termux_shell` — no additional receipt, status,
  or extension `catalog`/`call` tools are exposed by `@TermuxShell`.
- **Uniform immutable annotation policy:** `readOnlyHint: true`,
  `destructiveHint: false`, `openWorldHint: false`, `idempotentHint: true`
  (matching the common Stage 2 MCP annotation contract).

---

## 2. Arguments, Atomic `call_id` Receipts, and Process-Group Bounds

- **Input schema (`additionalProperties: false`):**
  - `call_id` (required, string `1..=160` bytes, no NUL)
  - `command` (required, non-blank string `1..=32768` bytes, no NUL)
  - `cwd` (optional, absolute path without NUL; defaults to `$HOME`)
  - `timeout_ms` (optional, integer `1000..=3600000`, default `180000`).
    The caller may select any supported value per invocation. The elapsed
    command limit starts after spawn and capture setup. Polling, process-group
    cleanup and output drain can add overhead; this is neither an end-to-end
    response deadline nor an inactivity timer. Normal command completion
    returns without waiting for the limit. The transport response deadline is
    independent of this execution limit. A lost or early response does not
    establish process exit; reconcile the exact original receipt before
    repeating an effect.
- **Private receipt store:** `$PREFIX/var/tmp/termux-mcp-shell-receipts`
  (`0700` owned directory, `O_NOFOLLOW`, `0600` receipt files, at most
  `512 KiB + 8 KiB` including the receipt envelope,
  schema `termux-mcp-shell-receipt`).
  - Before spawning a shell, the worker atomically commits a `state: "started"`
    intent (`O_CREAT | O_EXCL | O_NOFOLLOW`, `fsync(file)`, `fsync(dir)`).
  - Resending the same `call_id` with exact matching arguments returns the
    original settled outcome (`replayed_from_receipt: true`) without executing
    a second process, even after the original working directory disappears,
    while the exact receipt is retained. An unsettled or corrupt receipt returns
    `state: "delivery_unknown"` and never re-executes.
  - Best-effort retention targets the latest 512 eligible settled records by
    modification time (matching schema, settled state and object outcome);
    started and unreadable/unparseable records are not eligible. There is no
    time-based expiry that authorizes re-execution of an unresolved effect.
    An absent receipt after possible dispatch or eviction is not proof of
    nonexecution; do not retry a possibly executed effect when retention or
    original arguments cannot be established.
  - Reusing a `call_id` with different arguments returns
    `termux_call_id_payload_conflict` (`executed: false`).
- **Process group & output bounds:**
  - Each invocation runs `$PREFIX/bin/sh -c <command>` in a private process
    group (`process_group(0)`).
  - Timeout or drop terminates **only** the owned process group (`kill(-pid, SIGKILL)`),
    preserving already-captured stdout/stderr and actual exit/signal metadata.
    The worker observes the shell leader with `waitid(WNOWAIT)` before group termination, preserving its PID until the single reap; it terminates remaining members of its
    group and gives both capture readers a shared 100 ms window to drain to
    EOF. Processes detached outside the owned group are not guaranteed to be
    terminated. A detached process that keeps a pipe open past the deadline causes
    that stream to be marked truncated. If JSON escaping makes the receipt too
    large, the worker shortens the UTF-8 previews, sets the corresponding
    `*_text_truncated` flags and preserves the captured bytes in `*_base64`.
  - Each output stream (`stdout`, `stderr`) is capped at `64 KiB` with explicit
    `stdout_truncated`/`stderr_truncated` flags. Valid NUL-free UTF-8 text is
    returned directly in `stdout`/`stderr` without duplicating redundant Base64
    fields; `stdout_base64`/`stderr_base64` are included only when captured
    bytes are non-UTF-8, contain NUL bytes, or require `*_text_truncated`
    trimming to fit the receipt bound.

---

## 3. Packaging, Tunnel, and Connector Selection

- `termux-shell-mcp` is packaged and signed independently via
  `.github/workflows/termux-mcp.yml` using the universal `SHA256SUMS.sig`
  Ed25519 contract ([DELIVERY.md](DELIVERY.md)).
- It connects to ChatGPT via its own opt-in `runit` services
  (`termux-shell-mcp --unix-socket ...` serving stateless parallel Streamable HTTP
  over a private `0600` Unix domain socket, fronted by `termux-shell-tunnel`
  running upstream `tunnel-client` `http-streamable`; legacy stdio remains supported)
  using stable `current` generation symlinks ([SUPERVISION.md](SUPERVISION.md)).
- `termux-shell-mcp --describe-tools` prints the exact static `tools/list`
  payload for offline connector schema verification.
