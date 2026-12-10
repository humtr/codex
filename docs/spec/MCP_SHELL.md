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
- **Conservative effect annotations:** the combined shell tool can execute
  arbitrary authorized commands, so it declares `readOnlyHint: false`,
  `destructiveHint: true`, `openWorldHint: true`, `idempotentHint: false`.
  Bounded receipt retention is not unconditional idempotence.

---

## 2. Arguments, Atomic `call_id` Receipts, and Process-Group Bounds

- **Input schema (`additionalProperties: false`):**
  - `call_id` (required, string `1..=160` bytes, no NUL)
  - `intent` (required, `fresh` or `recovery`); recovery is lookup-only,
    never a new claim or command. Fresh requires a newly authorized intent.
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
  - Exact original fingerprint and resolved working-directory scope are
    checked; a private nonce binds the acquired claim to the durable record
    across atomic updates. Retained matching fresh or recovery requests
    return the original result, never another effect.
  - Use `intent: "recovery"` after uncertainty, with the original call ID
    and effect arguments. Missing/evicted/unreadable receipts, unavailable
    original evidence routes and malformed current results are UNKNOWN;
    local recovery does not require the execution binary.
    They do not prove that the original command never executed; mismatching
    original identity is a conflict. An absent opaque ID on the fresh route cannot
    be distinguished from a new ID. Reconcile actual work before authorizing
    a new intent; do not blindly replay fresh requests.
  - Best-effort eligible settled retention is bounded by both 512 records
    and 64 MiB serialized bytes, counting only positively validated settled
    Shell results. Active, uncertain, malformed and unreadable records
    are protected; therefore the budget is not a cap on all protected
    evidence. No lifetime or permanent deduplication promise, no automatic
    release by age. A receipt write failure returns uncertainty separately
    from observed effect evidence.
  - The current receipt requires its scope and claim nonce. Missing or
    malformed required fields are UNKNOWN, protected without a historical
    reader. Any unresolved original records and writer exclusion require
    the existing delivery owner's verified handoff before activation.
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
  `.github/workflows/termux-shell-mcp.yml` using the universal `SHA256SUMS.sig`
  Ed25519 contract ([DELIVERY.md](DELIVERY.md)).
- It connects to ChatGPT via its own opt-in `runit` services
  (`termux-shell-mcp --unix-socket ...` serving stateless parallel Streamable HTTP
  over a private `0600` Unix domain socket, fronted by `termux-shell-tunnel`
  running upstream `tunnel-client` `http-streamable`)
  using stable `current` generation symlinks ([SUPERVISION.md](SUPERVISION.md)).
- `termux-shell-mcp --describe-tools` prints the exact static `tools/list`
  payload for offline connector schema verification.
