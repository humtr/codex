# Stateless `@TermuxCodex` MCP Bridge (`termux-codex-mcp`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Source owner: [mcp/termux-codex](../../mcp/termux-codex/src/main.rs) over
shared [crates/codex-daemon-client](../../crates/codex-daemon-client/src/lib.rs)
and [crates/mcp-kit](../../crates/mcp-kit/src/lib.rs). The shared transport retains the daemon-reported
`initialize.codexHome` for consumers that bind durable execution authority.
Orchestration uses that identity and `account/read` evidence under its
[original-route contract](ORCHESTRATION.md); the stateless Codex MCP does
not create a second account or session registry.

---

## 1. Architecture and Ownership Boundary

- **Stateless thin bridge:** `@TermuxCodex` owns **no** conversation database,
  task state machine, execution lease, or credential store. All thread/turn
  state lives authoritatively inside the official `codex app-server daemon`
  queried over its public RFC 6455 WebSocket-over-UDS control socket.
- **Zero Wrapper/Provider coupling:** Runs as an independent binary
  (`~/.local/lib/codex/mcp/termux-codex/current/termux-codex-mcp`, `$PREFIX/bin/termux-codex-mcp`)
  and can be retired cleanly without affecting `codex`, `codex-ext`,
  `@TermuxShell`, or `chatgpt-provider` once official `codex remote-control`
  covers the same mobile workflow.
- **Uniform immutable MCP annotations:** Every static tool declares
  `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false`, plus
  an accurate per-tool `idempotentHint`.

---

## 2. Static 5-Tool Core & Disjoint Extension Slot

| Tool | `idempotentHint` | Responsibility |
| --- | --- | --- |
| `codex_status` | `true` | Read-only daemon running state, loaded threads, redacted model provider summaries (`id`, `name`, `base_url`), default provider, redacted config summary (`model`, `model_provider`, `approval_policy`, `sandbox_mode`), and explicit `warnings` on partial RPC degradation. Never exposes auth tokens. |
| `codex_threads` | `true` | Pure read-only `list` (`thread/list`), `read` (`thread/read`), and `items` (`thread/items/list`, default `limit: 20`) with pagination cursors and a `512 KiB` response bound. |
| `codex_turn` | `true` | `start` (1-shot `thread/start` + `turn/start` when `thread_id` is omitted, or `thread/resume` + `turn/start`), `steer` (`turn/steer` with automatic active-turn resolution), and `interrupt` (`turn/interrupt`), protected by atomic `call_id` transport deduplication receipts and bounded `wait_ms` (`0..=120000`). |
| `codex_catalog` | `true` | Lists all allowlisted, strictly disjoint extension actions and their exact JSON schemas. |
| `codex_call` | `false` | Invokes an allowlisted extension action (`thread_fork`, `thread_archive`, `thread_unarchive`, `thread_rename`, `thread_compact`, `review_start`, `account_usage`, `goal_get`, `goal_clear`, `models_list`). Strict schema validation rejects unknown keys and out-of-range values before daemon RPC and returns the exact `expected_schema` (or `available_actions`) so clients self-correct without connector refresh. |

---

## 3. Daemon-owned selection and continuity

The official daemon owns its model, provider, effort, account/profile
configuration and thread/turn semantics.
The shared daemon client constructs `thread/start`, `thread/resume` and
`turn/start` from bounded explicit intent. The verified upstream protocol
takes `model` and `modelProvider` at thread start/resume, a
`config.model_reasoning_effort` override for a new thread, and `model` and
`effort` at turn start (not a turn-level provider field). Preserve omitted
resume settings; when a provider is explicitly requested, require that
the daemon's bound thread reports that provider before starting a turn.
Loaded resumes may ignore overrides. A new thread's explicit model and
effort must also agree with the returned bound configuration before
starting its first turn. For explicit model/effort intent,
validate the exact requested choice against the daemon's provider-scoped
`model/list` and bound thread model, including its advertised effort
values, not a client-maintained enum. Never reinterpret a mismatch as a
different requested choice. A rejected turn after thread creation retains
the original created identity and receipt; it does not create another
thread on retry. These owner observations do not attest the actual
inference engine. `codex_turn(start)` must convey
explicit model, provider and effort consistently through validation, new
thread or resume, `turn/start`, receipt identity and observed outcome using
the verified upstream protocol. Omission preserves the appropriate existing
thread or configured selection; do not reinterpret it as Auto or force a
different provider. Preserve a deliberate compatible user change, and reject
unsupported combinations before the effect rather than dropping an argument.
Steering and interruption address the actual active turn, not a new model
selection. `models_list` is the daemon's model discovery; status attributes
configuration and selection evidence to the owner without claiming picker or
inference identity. Use the same daemon request semantics for Orch and
standalone MCP, sharing actual protocol construction where appropriate,
not another policy. ChatGPT-backed requests ultimately follow the
[Provider contract](CHATGPT_PROVIDER.md); other providers retain upstream
authority. A model-specific effort schema or alias must follow verified
upstream capabilities, not guessed fields.

## 4. Transport Deduplication & Partial Outage Isolation

- `codex_turn` inspects existing `call_id` receipts first (so replays and
  payload-conflict checks work even while a daemon is stopped), connects to the
  daemon before claiming a brand-new `call_id` (so a stopped daemon returns
  `codex_daemon_not_running` without poisoning the `call_id`), and writes an
  atomic `0600` (`O_NOFOLLOW`, `fsync`) `started` receipt under
  `$PREFIX/var/tmp/termux-codex-mcp-receipts` strictly before issuing any
  mutating RPC. Retain the newest 512 full settled receipts; atomically compact older
  settled receipts in place to durable fingerprints. An identical expired call
  fails closed with `receipt_expired`; a different payload remains a conflict.
  Previously pruned IDs cannot be recovered. Include selection intent in
  the fingerprint; any receipt format change must reconcile previously
  admitted identities and fail closed on conflict or uncertainty, not
  authorize re-execution. Omitted effort retains the historical fingerprint;
  an explicit effort adds its exact string and cannot replay an old receipt
  whose effort was absent. A transport-lost resume stays uncertain rather
  than reapplying a possibly accepted configuration override.
- If the daemon disconnects mid-turn while `codex_turn` is polling, the bridge
  breaks immediately instead of waiting out `wait_ms` and reports
  `state: "delivery_unknown"` with `poll_error`.
- If the target profile's `codex app-server daemon` is stopped, `codex_status`
  returns `daemon_running: false` cleanly and other tools fail with structured
  `codex_daemon_not_running` errors without terminating the MCP worker.
