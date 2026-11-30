# Stateless `@TermuxCodex` MCP Bridge (`termux-codex-mcp`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Source owner: [mcp/termux-codex](../../mcp/termux-codex/src/main.rs) over
shared [crates/codex-daemon-client](../../crates/codex-daemon-client/src/lib.rs)
and [crates/mcp-kit](../../crates/mcp-kit/src/lib.rs). The shared daemon client owns the canonical route, non-secret connection
evidence, exact original reconnect and thread/turn identity protocol used
by both standalone Codex MCP and Orch. Neither creates a second account or
session registry. The Work consumer retains its own
[original-route contract](ORCHESTRATION.md).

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

Every live standalone owner-scoped RPC (status details, thread list/read/items,
turn admission, and extensions) requires the canonical route and the same
connection's reported home and account evidence. Local catalog and historical
exact terminal reads do not connect. Missing, malformed or conflicting owner
evidence refuses the live operation before any domain RPC; status may report
safe local absence or unavailable owner verification, never another owner's
threads, config or account. Do not start a daemon, refresh credentials or
invent an account identity to satisfy a read. Extension calls remain
non-idempotent.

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
starting its first turn. When a bound response contains both effective and
nested thread selection evidence, contradictory values are refused before
turn admission, including when the intent omits selection. Absent fields are
not conflicting values; a nullable nested model denotes unavailable model
evidence, while an explicitly null effort is not an omitted effort. An
existing thread may deliberately change model/effort at turn start after
validation against its bound provider. For explicit model/effort intent,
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

- The shared daemon client bounds each handshake and RPC with one absolute
  monotonic deadline. Unrelated notifications, ping/pong traffic and partial
  frame progress cannot extend it. This is distinct from `wait_ms` for observing
  turn completion. A transport/protocol failure makes that connection unusable
  for later RPCs; it never proves an already submitted mutation did not execute.
- Validate shape and stable logical intent (including explicit profile,
  selection, cwd and requested target, excluding `wait_ms`), then inspect the
  original receipt or conflict before mutable cwd, profile, auth or daemon
  checks. An exact settled result needs no current home or daemon. Old
  resolved-home fingerprints are compatible only when the original intent
  and lexical route can be positively matched without consulting today's
  mutable filesystem/environment. Otherwise preserve typed uncertainty,
  not a new claim or historical result disclosure. Omitted effort matches
  the old absent-effort fingerprint only; explicit effort is distinct.
- New admissions resolve the profile at its entrypoint, freeze the canonical
  Home/tmpdir or explicit Socket route and the same connection's
  `initialize.codexHome` and non-secret `account/read` evidence
  (`refreshToken:false`) in the existing receipt before mutation. A returned
  ChatGPT account requires its stable user ID. A valid signed-out observation
  (`requiresOpenaiAuth:true, account:null`) remains exact owner evidence:
  `account/read` describes the daemon's default provider, not the effective
  credentials of every explicit or already-bound thread. Core owns provider
  selection and credential checks. The Wrapper rejects malformed evidence,
  a different reported home, or any change to an original's frozen binding;
  it does not impose a second default-provider login policy. An unavailable
  preflight before admission is a retryable no-effect refusal. A released
  original must retain its exact frozen scope and cannot be rebound on retry.
- The shared daemon protocol records the exact returned thread identity
  (or exact loaded thread read) before `turn/start`, and the assigned turn
  before polling. An uncertain mutating RPC, missing/mismatched response,
  or failed durable identity write cannot authorize another mutation.
  Generic JSON-RPC errors, including authentication errors after submitting
  a mutation, are not proof of no effect. A known partial
  thread preparation followed by a positive selection refusal retains
  that identity, not a second thread creation on retry.
- Steer/interrupt resolve the exact currently active turn, checking an
  explicit target when supplied. Freeze the target before submission.
  Steer must acknowledge the same turn ID; interruption acknowledgement
  is not terminal settlement of the underlying turn. The extension slot
  remains non-idempotent; no turn receipt guarantee is implied for it.
- A repeated identical pending request may observe only its original
  positively assigned turn on the original bound route, with bounded
  wait and paced polls. Missing, not-loaded, malformed or mismatched
  observations remain unavailable; no latest-turn or marker substitution.
  A terminal status alone does not establish output availability. Require the
  full original item view and checked assistant text shapes before promoting
  the original pending receipt. A malformed recognized assistant item leaves
  the original pending and returns its known terminal status with unavailable
  output, not a partial answer or a guessed active status. Empty valid
  assistant output or no assistant items is available empty output. Official
  agent messages require string text; supported legacy assistant aliases can
  use direct text or text content parts. Non-assistant and private items are
  not assistant output. Exact later reads may promote that original after
  repair without another mutation. The returned bounded assistant text is
  from that turn;
  any model/effort snapshot is thread evidence, not engine evidence.
  Compare the original pending capability under the receipt directory lock.
  Keep unresolved receipts, compact only the oldest full terminal results
  beyond 512 to permanent fingerprints. Expired/conflicting calls remain
  fenced; previously pruned IDs cannot be recovered. The shared
  [receipt capability](BRIDGE.md#2-common-mcp-policy-across-all-3-connectors)
  owns atomic private persistence, phase checks and retention.
- If the target profile's `codex app-server daemon` is stopped, `codex_status`
  returns `daemon_running: false` cleanly and other tools fail with structured
  `codex_daemon_not_running` errors without terminating the MCP worker.
