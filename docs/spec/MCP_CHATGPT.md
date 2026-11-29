# Stateless `@TermuxChatGPT` MCP Bridge (`termux-chatgpt-mcp`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Source owner: [mcp/termux-chatgpt](../../mcp/termux-chatgpt/src/main.rs) over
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
  non-loopback or non-HTTP URLs are rejected before reading the bearer token.
- **Zero Wrapper coupling:** Runs as an independent workspace and binary
  (`~/.local/lib/codex/mcp/termux-chatgpt/current/termux-chatgpt-mcp`,
  `$PREFIX/bin/termux-chatgpt-mcp`), with zero compile-time or runtime
  dependency on `crates/wrapper`, `codex`, or `codex app-server daemon`.
- **Uniform immutable MCP annotations:** Every static tool declares
  `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false`, plus
  an accurate per-tool `idempotentHint`.

---

## 2. Static 6-Tool Core & Disjoint Extension Slot

| Tool | `idempotentHint` | Responsibility |
| --- | --- | --- |
| `chatgpt_status` | `true` | Read-only provider & Linux ChatGPT AppHost status (`host_running`, `auth_state`, `ui_state`, `completion_ready`, account summary, `active_chat_id`, `generating`, live models). Returns `provider_reachable: false` gracefully when `chatgpt-provider` is stopped. Never exposes tokens or cookies. |
| `chatgpt_chats` | `true` | Pure read-only `list` (`GET /control/chats`, paginated, optional `archived`) and `read` (`GET /control/chats/{id}`, linear branch excluding private `thoughts`). Bounded at `512 KiB`. |
| `chatgpt_projects` | `true` | Pure read-only `list` (`GET /control/projects`) and `read` (`GET /control/projects/{id}`, paginated). Bounded at `512 KiB`. |
| `chatgpt_send` | `true` | `send` (`POST /control/send`, requiring `call_id` + `prompt`, optional `chat_id`, `project_id`, `model`, `reasoning_effort`, bounded `wait_ms` `0..=300000`, supporting parallel multi-lane execution across distinct chats), `observe` (`POST /control/observe`, optional `chat_id`), and `stop` (`POST /control/stop`, optional `chat_id` for per-lane targeted cancellation). |
| `chatgpt_catalog` | `true` | Lists all allowlisted, strictly disjoint extension actions and their exact JSON schemas. |
| `chatgpt_call` | `false` | Invokes an allowlisted extension action (`project_create`, `chat_rename`, `viewer_url`, `viewer_open`, `host_restart`). Strict schema validation rejects unknown actions/keys/out-of-range values before HTTP dispatch and returns exact `expected_schema` (or `available_actions`) so clients self-correct without connector refresh. |

---

## 3. Selection intent and transport

The bridge validates action, destination, value type and bounded shape; it
forwards model/effort intent unchanged to the [Provider selection
authority](CHATGPT_PROVIDER.md#21-model-and-effort-selection-authority).
Omission is not an explicit Auto/Instant choice. Do not maintain a separate
capability list, effort-ordering enum or resolver in MCP. Preserve the actual
account/destination and original request identity through admission,
observation and reconciliation. Bind explicit model and effort to the
transport fingerprint; changing them is a different payload. Use the
same versioned `/control/send` media type as the Provider contract; HTTP
415 is a definite pre-effect protocol rejection, not a reason to try the
legacy JSON route. Derive the owner lane from the original call identity,
include it in dispatch and return it for uncertain delivery so callers
can reconcile the exact lane rather than replaying the effect. Supplying
the original call_id to observe or stop addresses that lane only. Observe
uses the versioned `application/vnd.codex.observation-v1` media type.
`local_only: true` reads only existing local/durable owner evidence; the
default explicit observation permits bounded exact original-lane recovery
(or known-chat readiness when no lane is supplied). An unavailable original
public result is separate from historical execution proof. Legacy receipt
identities without the new lane cannot authorize a fallback effect. Excluding the
wait budget from that fingerprint permits polling/retrieving the original
outcome without repeating its model turn. An owner-correlated receipt
describes what was established, not an inferred picker or inference engine.
The `project_create` extension requires a stable `call_id` and sends its
derived original operation ID using `application/vnd.codex.project-v1`.
An unversioned legacy mutation is not a fallback. Success requires the
matching original durable, settled project receipt; an echoed name or
lost assigned ID does not authorize another create. Recover the same
original call rather than generating a different ID.

The explicit `chat_rename` extension uses the Provider's title-v2
prepare/execute/observe contract. A caller can supply `call_id` with
`chat_id` and `title`; otherwise the connector creates a unique attempt.
The existing private transport receipt preserves the exact prepared token
and requested title before execution. The Provider attempt ID addresses
that same receipt digest. A repeated call ID with the same payload never
executes again; a conflicting payload is rejected. To observe or retire the exact
original attempt without a new title request, supply `chat_id`,
`title_attempt_id` and `title_nonce` instead of `title` or `call_id`.
Success requires the matching durable terminal owner receipt and actual
identity- and title-verified readback; an echoed title is not success.
A pending response preserves the original token and is not cancellation.
Both call-ID recovery and exact-token observation promote the same pending
transport receipt to the validated terminal result and fsync it before
return. Competing observers cannot overwrite a different terminal result
or resurrect an expired identity; owner history eviction does not turn a
locally committed terminal result back into pending. Token-only recovery
requires the exact retained local receipt, nonce, destination and endpoint
fingerprint; it is not a generic Provider operation lookup.

## 4. Transport Deduplication & Outage Isolation

- `chatgpt_send(action="send")` inspects existing `call_id` receipts first (so
  replays and `chatgpt_call_id_payload_conflict` work even while
  `chatgpt-provider` is stopped), verifies `GET /healthz` and token readiness
  **before** claiming a brand-new `call_id` (preventing a stopped provider from
  poisoning the caller's `call_id`), and writes an atomic `0600` (`O_NOFOLLOW`,
  `fsync`) `started` receipt under `$PREFIX/var/tmp/termux-chatgpt-mcp-receipts`
  (schema `termux-chatgpt-mcp-receipt`) strictly before issuing
  `POST /control/send`.
- If `chatgpt_send(action="send")` returns `state: "in_progress"` (when
  `wait_ms` elapses before completion), that result is intentionally committed
  to the receipt so retries never duplicate the in-flight turn; callers follow
  up with `chatgpt_send(action="observe")`.
- Positive pre-connect or configuration failure before request bytes, or an
  explicit control HTTP authentication/format rejection before admission,
  may release the exact common transport capability after durable
  fingerprint-preserving release. A status or generic `pre_dispatch` hint
  alone does not establish that a possible owner mutation was never
  admitted. A positive `native_pre_dispatch_durable` rejection instead
  closes the exact admitted lane. Commit the terminal no-effect receipt,
  return `executed: false, retry_requires_new_call_id: true`, and never
  dispatch the same lane again. After loss of a reply, an exact-lane
  observation may recover that historical rejection; a newly authorized
  attempt needs a new call ID. Absence is not proof of rejection.
  HTTP 200 is not proof of owner settlement: a native reconciliation error,
  failed admission/stop/selection persistence, contradictory identity or
  unconfirmed terminal disposition retains the original observation and
  exact call identity as unresolved, with `replay_safe: false`. A positive
  durable rejection is distinct. Earlier false-terminal native send
  envelopes are interpreted as unresolved without rewriting or retiring them.
  An unconfirmed title prepare retains uncertainty; it is not permission
  to reissue that original preparation.
- If the local HTTP connection drops or times out mid-send after dispatch,
  `@TermuxChatGPT` leaves the `started` receipt unsettled and returns
  `state: "delivery_unknown"` — never silently resending a potentially accepted
  ChatGPT turn.
- The common version-2 transport compacts older terminal receipts beyond 512 entries
  to expired identities, preserving both unsettled (`started`) receipts
  and pending/in-progress/uncertain outcomes, including exact title tokens. Expiry never authorizes a
  replay; use the original owner receipt for reconciliation. The [common transport contract](BRIDGE.md#2-common-mcp-policy-across-all-3-connectors)
  and the actual owner receipt govern safe reconciliation.
