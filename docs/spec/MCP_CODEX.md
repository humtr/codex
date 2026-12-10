# Stateless `@TermuxCodex` MCP Bridge (`termux-codex-mcp`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Implemented in [mcp/termux-codex](../../mcp/termux-codex/src/main.rs) over
shared [crates/codex-daemon-client](../../crates/codex-daemon-client/src/lib.rs)
and [crates/mcp-kit](../../crates/mcp-kit/src/lib.rs).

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
- **Conservative MCP annotations:** read-only tools use the default hints;
  combined mutating `codex_turn` and `codex_call` declare
  `readOnlyHint: false`, `destructiveHint: true`, `openWorldHint: true` and
  `idempotentHint: false`. Bounded receipts do not promise permanent replay safety.

---

## 2. Static 5-Tool Core & Disjoint Extension Slot

| Tool | `idempotentHint` | Responsibility |
| --- | --- | --- |
| `codex_status` | `true` | Read-only daemon running state, loaded threads, redacted model provider summaries (`id`, `name`, `base_url`), default provider, redacted config summary (`model`, `model_provider`, `approval_policy`, `sandbox_mode`), and explicit `warnings` on partial RPC degradation. Never exposes auth tokens. |
| `codex_threads` | `true` | Pure read-only `list` (`thread/list`), `read` (`thread/read`), and `items` (`thread/items/list`, default `limit: 20`) with pagination cursors and a `512 KiB` response bound. `list` accepts `source_kinds` (for example `["exec"]`) and `all_model_providers` to include threads from other model providers. Repeat the filters on each page. Omission preserves the daemon's defaults. |
| `codex_turn` | `false` | `start` (1-shot `thread/start` + `turn/start` when `thread_id` is omitted, or `thread/resume` + `turn/start`), `steer` (`turn/steer` with automatic active-turn resolution), and `interrupt` (`turn/interrupt`), protected by atomic `call_id` transport deduplication receipts and bounded `wait_ms` (`0..=120000`). |
| `codex_catalog` | `true` | Lists all allowlisted, strictly disjoint extension actions and their exact JSON schemas. |
| `codex_call` | `false` | Invokes an allowlisted extension action (`thread_fork`, `thread_archive`, `thread_unarchive`, `thread_rename`, `thread_compact`, `review_start`, `account_usage`, `goal_get`, `goal_clear`, `models_list`). Strict schema validation rejects unknown keys and out-of-range values before daemon RPC and returns the exact `expected_schema` (or `available_actions`) so clients self-correct without connector refresh. |

---

## 3. Transport Deduplication & Partial Outage Isolation

- `codex_turn` requires `intent=fresh|recovery`. Recovery validates the
  exact original effect fingerprint and resolved profile scope and looks up
  only the retained receipt; missing, evicted, unreadable or malformed original
  evidence (including an unavailable original profile/store) is UNKNOWN,
  never authority to dispatch. Fresh is a new authorized effect, not an
  automatic retry. `codex_turn` inspects existing `call_id` receipts first (so replays and
  payload-conflict checks work even while a daemon is stopped), connects to the
  daemon before claiming a brand-new `call_id` (so a stopped daemon returns
  `codex_daemon_not_running` without poisoning the `call_id`), and writes an
  atomic `0600` (`O_NOFOLLOW`, `fsync`) `started` receipt under
  `$PREFIX/var/tmp/termux-codex-mcp-receipts` strictly before issuing any
  mutating RPC, pruning eligible oldest settled receipts to 512 entries
  and 64 MiB serialized bytes, counting only positively validated eligible
  Codex outcomes. Malformed evidence is preserved. Original claim identity, fingerprint and
  scope govern release and settlement. Active or uncertain outcomes remain
  protected; a mutation RPC error after possible submission is not proof of
  zero effects. An interrupt acknowledgment does not prove quiescence.
  Start/resume and turn dispatch use the shared `DaemonClient::dispatch_turn`
  boundary; existing Core thread and turn ownership stays upstream. The
  original known thread is checkpointed before the next turn mutation,
  and acknowledged thread/turn IDs before polling. Steer/interrupt targets
  are checkpointed before their RPC. Checkpoint failure stops the next
  effect or poll; unknown execution before ACK stays unknown. Oversized
  acknowledged extension results preserve known target/result identities
  without inventing a missing identity or terminal work state.
- Existing mutating `codex_call` actions require the same outer `call_id`
  and `intent`; the read-only `account_usage`, `goal_get` and
  `models_list` actions accept neither and create no dedup receipts.
  No new native command or filesystem action is admitted by this change:
  trusted connector-to-scope authority, effective native policy/custody,
  original live connection ownership and actual registration remain
  qualification gates. Exact original receipt and current thread/work
  evidence are separate; use the canonical read-only thread tools to
  reconcile current work.
- If the daemon disconnects mid-turn while `codex_turn` is polling, the bridge
  breaks immediately instead of waiting out `wait_ms` and reports
  `state: "delivery_unknown"` with `poll_error`.
- After a transient polling error, a read identifying the requested thread and
  exact turn with a recognized status supersedes that error. An empty rollout
  or a different turn does not confirm the original turn.
- If the target profile's `codex app-server daemon` is stopped, `codex_status`
  returns `daemon_running: false` cleanly and other tools fail with structured
  `codex_daemon_not_running` errors without terminating the MCP worker.
