# Stateless `@TermuxChatGPT` MCP Bridge (`termux-chatgpt-mcp`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Implemented in [mcp/termux-chatgpt](../../mcp/termux-chatgpt/src/main.rs) over
shared [crates/mcp-kit](../../crates/mcp-kit/src/lib.rs) and the local
authenticated `/control/*` plane of
[providers/chatgpt](../../providers/chatgpt/src/control.rs)
([CHATGPT_PROVIDER.md](CHATGPT_PROVIDER.md)).

---

## 1. Architecture and Ownership Boundary

- **Stateless thin bridge:** `@TermuxChatGPT` owns **no** CDP pipe, **no**
  conversation/task database, **no** Linux AppHost process, and **zero** local
  shell/code execution privilege. It exclusively relays validated MCP requests
  to `chatgpt-provider`'s loopback-only `/control/*` HTTP API using the private
  `0600` bearer token (`~/.local/state/codex/providers/chatgpt/control.token`,
  verified via `O_NOFOLLOW`, owner UID, and `0600` mode).
- **Loopback-only fail-closed transport:** `CHATGPT_PROVIDER_URL` (default
  `http://127.0.0.1:4319`) must be a literal loopback address (`127.0.0.0/8`,
  `[::1]`, or `localhost` with a non-zero port — never issuing external DNS);
  non-loopback or non-HTTP URLs are rejected before reading the bearer token. The common loopback HTTP implementation is [crates/loopback_http.rs](../../crates/loopback_http.rs), shared with cdx.
- **Explicit profile selection:** `chatgpt_status`, `chatgpt_chats`,
  `chatgpt_projects`, `chatgpt_send` and `chatgpt_call` accept an optional
  `profile`. Omission or `"default"` selects the existing endpoint and token
  configuration for new requests. A named profile must be enabled by the
  operator in `~/.config/codex/mcp-chatgpt-profiles.json`, an owned private
  regular file of at most 16 KiB. The JSON object maps each name to `url`
  (loopback HTTP base URL) and `token_file` (absolute path to that Provider's
  private token). Enabling a profile grants access to that Provider from the
  connected MCP client. Caller-supplied metadata does not select a profile.
- **Zero Wrapper coupling:** Runs as an independent workspace and binary
  (`~/.local/lib/codex/mcp/termux-chatgpt/current/termux-chatgpt-mcp`,
  `$PREFIX/bin/termux-chatgpt-mcp`), with zero compile-time or runtime
  dependency on `crates/wrapper`, `codex`, or `codex app-server daemon`.
- **Effect-aware MCP annotations:** `chatgpt_send` declares `readOnlyHint: false`,
  `destructiveHint: true`, `openWorldHint: true`, `idempotentHint: false`.
  Other static tool annotations remain unchanged in this candidate.

---

## 2. Static 6-Tool Core & Disjoint Extension Slot

| Tool | `idempotentHint` | Responsibility |
| --- | --- | --- |
| `chatgpt_status` | `true` | Read-only provider & Linux ChatGPT AppHost status (`host_running`, `auth_state`, `ui_state`, `completion_ready`, account summary, `active_chat_id`, `generating`, live models). Returns `provider_reachable: false` gracefully when `chatgpt-provider` is stopped. Never exposes tokens or cookies. |
| `chatgpt_chats` | `true` | Pure read-only `list` (`GET /control/chats`, paginated, optional `archived`) and `read` (`GET /control/chats/{id}`, linear branch excluding private `thoughts`). Bounded at `512 KiB`. |
| `chatgpt_projects` | `true` | Pure read-only `list` (`GET /control/projects`) and `read` (`GET /control/projects/{id}`, paginated). Pass the first page's account ID as `expected_account_id` with each `cursor`. The cursor is opaque and bounded at 4096 bytes. Responses are bounded at `512 KiB`. |
| `chatgpt_send` | `false` | `send` (`POST /control/send`, requiring `call_id` + `prompt`, optional `chat_id`, `project_id`, `expected_account_id`, `model`, `reasoning_effort`, bounded `wait_ms` `0..=300000`, supporting parallel multi-lane execution across distinct chats), `observe` (`POST /control/observe`, chat/lane identity as appropriate), and `stop` (`POST /control/stop`, requiring a lane or uniquely owned active chat). |
| `chatgpt_catalog` | `true` | Lists all allowlisted, strictly disjoint extension actions and their exact JSON schemas. |
| `chatgpt_call` | `false` | Invokes an allowlisted extension action (`project_create`, `chat_rename`, `viewer_url`, `viewer_open`, `host_restart`). Strict schema validation rejects unknown actions/keys/out-of-range values before HTTP dispatch and returns exact `expected_schema` (or `available_actions`) so clients self-correct without connector refresh. |

---

**Bounded recovery:** `chatgpt_send action=send` is a fresh authorized
intent; on uncertain delivery use `action=observe` with the original
`call_id` rather than blindly resending. An absent/evicted/corrupt receipt
or unavailable original evidence route is UNKNOWN, not a new send or an
absent-effect proof. Explicit stop is a
separate authorized control; absent original call ID cannot fall through
to another target. Original scope, fingerprint and private claim identity
govern retained outcomes and proved pre-dispatch release. Eligible scoped
settled receipts are bounded by 512 and 64 MiB serialized bytes, counting
only positively validated eligible results; protected active, uncertain
and malformed evidence is not evicted. `chatgpt_send` is effectful and
does not claim unconditional idempotence. Provider remains the owner of
live readiness, admission, quota and exact remote observation. No new app
connector lifecycle action is admitted here.

## 3. Transport Deduplication & Outage Isolation

- `chatgpt_send(action="send")` inspects existing `call_id` receipts first (so
  replays and `chatgpt_call_id_payload_conflict` work even while
  `chatgpt-provider` is stopped), verifies `GET /healthz` and token readiness
  **before** claiming a brand-new `call_id` (preventing a stopped provider from
  poisoning the caller's `call_id`), and writes an atomic `0600` (`O_NOFOLLOW`,
  `fsync`) `started` receipt under `$PREFIX/var/tmp/termux-chatgpt-mcp-receipts`
  (schema `termux-chatgpt-mcp-receipt`) strictly before issuing
  `POST /control/send`.
- The receipt pins the selected profile, canonical endpoint and token path.
  Retry, observe and stop by `call_id` reuse that route. A different explicit
  profile is a conflict; a changed or unavailable original route cannot
  establish the original effect and returns UNKNOWN without dispatch.
  Records missing required current scope or claim identity are invalid,
  remain UNKNOWN and cannot select a route, settle, or authorize dispatch.
  Historical evidence and unresolved identities require the separately
  authorized existing-owner cutover, not an ongoing compatibility reader.
- An `in_progress` or unresolved receipt remains `started`, with the
  original lane and confirmed admission identity when available. It is not
  eligible for settled-receipt pruning. Retrying the same call and payload
  reads the original operation rather than sending again. An exact retry
  and explicit `observe` by original call ID both retain new admission
  identity and settle the existing receipt on proved termination. The
  receipt update compares the latest identity before writing and keeps an
  already settled result. Until a receipt contains confirmed admission
  identity, both entrypoints use local-only observation of its original
  Provider lane; caller-supplied identity may restrict that lookup but
  cannot authorize graph recovery or supply the first admission evidence.
  Explicit `observe` accepts the
  original `call_id` or `lane_id` and, where available, the original
  account/project/chat/user/parent identity. A chat-only observation is
  readiness, not a turn result. Stop requires an explicit original lane,
  call ID, or uniquely owned active chat. No implicit recent-chat target.
  These calls consume the Provider's [single lifecycle contract](CHATGPT_PROVIDER.md).
- Only proved non-execution releases a freshly claimed intent: an explicit
  owner `rejected` outcome with `executed: false`, a verified pre-handler
  bearer rejection, or a transport failure before any request bytes were
  written. An HTTP status class, error name or rate limit alone does not prove
  that the original operation was never submitted. Unknown effects remain
  pending; neither retry nor observation authorizes a second submission.
  A Provider error's `Retry-After` header is returned as `retry_after` when
  the error body supplies no value. It carries timing information only.
- If the local HTTP connection drops or times out mid-send after dispatch,
  `@TermuxChatGPT` leaves the `started` receipt unsettled and returns
  `state: "delivery_unknown"` — never silently resending a potentially accepted
  ChatGPT turn.
- Retention keeps the latest `512` scoped settlements and preserves unsettled
  and legacy unscoped receipts. A legacy settlement without original turn
  identity remains uncertain. Only evidence from the original Provider lane
  can repair it, and recovery issues no additional send.
