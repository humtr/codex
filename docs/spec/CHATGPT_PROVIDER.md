# Linux ChatGPT AppHost Generations & Slim `chatgpt-provider`

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Source owners: [AppHost manager](../../host/chatgpt-desktop/manager.py) and
[Provider](../../providers/chatgpt/src/main.rs). This annex specifies required
behavior; [ARCHITECTURE](../ARCHITECTURE.md) distinguishes current source
from the target contract, [CURRENT](../../CURRENT.md) records actual receipts,
and [ROADMAP](../ROADMAP.md) records unresolved implementation/qualification.

---

## 1. Immutable AppHost Generations (`host/chatgpt-desktop`)

- **Unified canonical XDG `codex/` namespace (escapes `~/.cache`):** Generations live under `~/.local/lib/codex/host/chatgpt-desktop/`:
  - `generations/<ver>/rootfs/` — immutable Debian 13 ARM64 rootfs with the
    official GPG-verified OpenAI `chatgpt_<ver>_arm64.deb` installed.
  - `generations/<ver>/generation.json` — provenance manifest (`version`,
    `deb_url`, `deb_sha256`, `deb_bytes`, `inrelease_date`,
    `keyring_fingerprint`).
  - `current -> generations/<ver>` and `previous -> generations/<old-ver>` —
    atomic symlinks with rollback (`activate` / `rollback`) preserving
    `previous` on re-activation of the current version.
  - `viewer/` — optional static noVNC assets served over capability-scoped
    `/viewer/{capability}/...` (provisioned/verified via
    `host/chatgpt-desktop/manager.py viewer --source <dir>`).
- **Separated persistent login profile:** User login state (both Electron's
  Chromium profile `chromium/` and its embedded Codex app-server OAuth store
  `.codex/`) lives solely under `~/.local/share/codex/chatgpt-desktop/profile/`
  (`0700`, `flock`-leased via a sibling `.lock` file by the AppHost supervisor;
  bounded boot/crash diagnostics written to `profile/host.log`) and is
  never deleted during rootfs installation, activation, or rollback.
- **Cryptographic admission:** `InRelease` is verified via `gpgv` against the
  pinned RSA-4096 keyring (`host/chatgpt-desktop/openai-apt-keyring.gpg`,
  fingerprint `3BFA0E4AE8B8CC16A2D9BA684A3B4A566C4660E4`), `Packages` SHA-256
  and size are verified against `InRelease`, and the downloaded `.deb` SHA-256
  and byte size are verified against `Packages`.
- **Canonical configuration & state:**
  - Config: `~/.config/codex/providers/chatgpt.toml`
  - Runtime state (including durable continuation bindings and derived catalog)
    & `0600` bearer token: `~/.local/state/codex/providers/chatgpt/`
  - Legacy `0.167.2` artifacts are never mixed into Stage 2 directories.

---

## 2. Slim `chatgpt-provider` (`providers/chatgpt`)

- **Single CDP pipe owner:** `chatgpt-provider` controls one Linux ChatGPT AppHost
  instance (`Xvnc` + `openbox` + `proot` + Chromium `--remote-debugging-pipe`
  FD 3/4 + allow-listed Android OAuth browser relay via `termux-am-socket`)
  through a private child mode of the same executable. The child mode owns
  process startup, the profile lease, and exit collection. It detects Provider
  disconnection independently of CDP and holds the lease through descendant
  reaping and X11 cleanup. Startup preserves Chromium's singleton artifacts
  and fails closed on a live ChatGPT/Electron singleton while treating dead or
  recycled non-ChatGPT PIDs in `SingletonLock` as stale. The installed PRoot
  requires no patch. Direct supervisor death is outside its cleanup guarantee.
  Shutdown gives Chromium a bounded exit window after `Browser.close` before
  escalating through PRoot. The account-free generation probe uses the same
  child mode.
- **Clean-room `page_driver.js` (zero DOM clicking / zero computer-use):**
  Minimal greenfield page driver injected via CDP `Runtime.evaluate`, using
  Electron's native `connect-app-host` Cap'n Web `services.httpFetch` service
  (`X-OpenAI-Attach-Auth: 1`) on `app://-` (and same-origin
  `fetch("/backend-api/...")` on `https://`) for chat/project/status reads, and
  dynamically discovering the app's own internal `CompletionClient`
  (`startCompletionStream`, `cancelStream`, `stopCompletion`) via React Fiber
  `scope` and Rspack's standard `__webpack_require__` export for turn
  execution, streaming observation, and cancellation — completely independent of
  onboarding screens, tutorials, modals, or DOM layout. Never modifies app
  files, never reads or exposes cookies/auth tokens, never hardcodes chunk
  hashes or minified symbol names, and never synthesizes private reasoning.
### 2.1 Model and effort selection authority

The Provider owns one account-scoped selection lifecycle, using actual AppHost
capability and selection authority. All sends, including streaming and
non-streaming Responses, ordinary control/MCP, delegated participants and
delivery/rollover, resolve through it before the model effect. No caller,
role or transport may substitute a second resolver. A single validated
dispatch adapter encodes the resulting pair in the native completion request.

**Discovery and projection.** Discover the authenticated account's eligible
models, model-specific ordered effort capabilities, selection semantics and
model order from the actual owner. Verify freshness and account binding;
invalidate or revalidate on changes of account, generation or capability.
Configured hints, stale derived catalogs, display names, slug patterns,
token limits, previous assistant metadata and known wire aliases do not
establish eligibility, ordering or effort support. In particular, the
currently exposed status model projection (slug/title/description/max_tokens/
tags) alone cannot prove ordered effort capability or the user picker.
If the source is unavailable or contradictory, obtain authoritative evidence
or reject the affected dispatch before effect. Never invent capability fields,
synthetic effort lists or an implicit fallback.

The AppHost model request uses its actual chat/gizmo/merged query scope and
the authenticated native account fence. Derive eligible options from its
enabled versions and available presets, category restrictions, model
capabilities and slider settings. Exclude admin-disabled, hidden and
work-only models from ordinary chat selection. Honor explicit unavailable
presets even if the model advertises an effort in another list. The
server's latest version group and ordered version options, not a parsed
version number, identify eligible full reasoning candidates. Use the
owner's known effort ordering and complete ordered slider evidence for
new effort values; an unorderable set cannot establish a highest effort.
Missing or contradictory evidence is not replaced by model-name heuristics.

The existing `<state_dir>/model-catalog.json` is a private atomic (`0600`)
derived Codex presentation, emitted as `model_catalog_json` by
`print-codex-profile`. Present eligible choices and verified efforts in the
order compatible with the authority, excluding non-user-selectable internal
models. Model family/variant translation and effort aliases are protocol
encoding of verified capability, not a separate default policy. Preserve
legitimate explicit Auto, Instant, reasoning, mini and Pro choices when
supported. A presentation limitation must not silently remove a valid
explicit capability. Offline discovery may expose clearly attributed cached
information but cannot authorize an unverified dispatch. The existing Codex
context/compaction projection is not proof of backend capacity.

Refresh or revalidate this derived projection through the same account-scoped
owner whenever authoritative live information is obtained, including the
existing `GET /v1/models`, full authenticated `GET /control/status` and
eager-start discovery paths. An account-only status or stopped/unready host
is not fresh model evidence; do not replace a valid scoped cached projection
with fabricated fallback capabilities or an empty unavailable result.
Preserve atomic publication and the actual upstream Codex catalog consumer.
Retain verified public reasoning-summary adapter compatibility, including
`supports_reasoning_summaries`, `supports_reasoning_summary_parameter`,
`default_reasoning_summary` and the generated profile
`model_reasoning_summary = "auto"` where supported by the actual consumer.
These describe the supported public summary protocol, not a guarantee that
each model produces a summary or a source of model/effort eligibility.
Preserve the streaming/nonstreaming summary behavior and upstream CLI/TUI
consumption; do not synthesize a missing summary or expose hidden reasoning.

**Resolution and continuity.** Apply the precedence in [SPEC](../../SPEC.md):
explicit current user intent, authoritative existing session selection,
explicit user preference, then latest eligible full non-Pro reasoning model
with its highest supported effort. Omission is distinct from a deliberate
Auto or no-effort choice. If intent is partial, resolve only the omitted
part from compatible authoritative selection; do not discard an explicit
incompatible part or silently downgrade. Follow Latest is the default for a
new independent session; Pinned Selection represents a deliberate pair.
A continuation, delegated delivery, retry, reentry or rollover is not a new
independent session and retains the bound pair until an authorized change.
Explicit new-session intent may pin that session without changing global
preference. Never derive preference from automated calls or history.

Use existing account, conversation, response/session and turn identities
for continuity, with only the selection evidence necessary for their actual
owner.
A single durable conversation-selection receipt collection shares the
existing private response state file and writer lock. It is indexed by
original lane and exact native account/conversation/project/head, not by
the requested model or an inferred assistant model. Response prefix
bindings remain independent of selection: a control turn does not advance
the Codex input digest. Native completion emits its original settlement
receipt through the existing CDP event path even when a bounded control
request already returned; synchronous settlement and observation use
the same receipt writer. Only successful native completion (`onComplete.reason == "done"`)
with an observed head can establish this wire binding. A transport close,
abort, missing or unknown completion reason is not successful settlement.
An attempted effect remains subject to original-lane reconciliation.
Use the native CompletionClient's expected account and, when observed,
expected account/user identity, and its request-current guard to fence
later dispatch/retry callbacks against a changed account or stopped lane. Reserve the original lane
in the same durable owner before any possible model effect, with its
existing chat or handoff source and Responses session key when applicable.
An unresolved admission fences the original lane and affected continuation
across process restart; it is never evicted to make room for another effect.
After resolving the native request but before invoking CompletionClient,
the same CDP owner must durably acknowledge its actual parent, ordered
input identities, verified account/user, project and resolved wire pair.
The existing reservation nonce correlates that acknowledgement; no prompt
text, second model resolver or second send executor is persisted. A late
or failed acknowledgement cannot authorize a model effect. The original
Responses input length and digest accompany its admission so recovery
does not reconstruct that digest from remote presentation text.
Persist the native-assigned conversation identity when it becomes known.
Local-only observation is a read of the existing persistent lane evidence
and, when already attached, the live driver's tracked turn. It never starts
or attaches AppHost, reads remote account/history/stream state, or polls a
model. A committed historical disposition remains valid independently of
the current conversation head, account selection or later turns; it is not
current readiness. If the original public result is no longer locally
available, report that separately from the disposition. An explicit remote
observation can retrieve only the committed original public final message
at its recorded head and message identity, under the original account/user
and project, even when the conversation has advanced. It cannot substitute
a newer response or invalidate the historical disposition. A pending
reservation is not local absence. Expose the need for remote recovery only
when the original prepared identity and exact chat are available.
An explicit original-lane remote observation may reconcile a lost local
completion only with the exact prepared account/user/project, parent,
ordered original input identities on the current remote branch, no
intervening foreign user/developer input, and confirmed remote terminal
activity. Successful recovery requires a finished successful final turn
and COMPLETE; FAILURE or a positively acknowledged stop with an idle
remote branch may establish a terminal effect disposition, not a
selection binding. No original input proof means no inferred settlement.
For an inactive Responses session, such a confirmed original disposition
can persist the exact submitted input digest with output unavailable;
never overwrite a live output projection. Missing new-chat identity
requires the exact original chat reference, not a scan of unrelated
chats. A recorded wire pair remains wire evidence, not picker evidence.
Release it only on positive pre-effect rejection, an isolated temporary
utility's confirmed completion, or a correlated successful settlement.
A nonce-correlated positive
pre-dispatch rejection (including stopped before effect) atomically replaces
its reservation with a bounded immutable rejection receipt in the same v4
state writer. The receipt identifies the original lane, requested destination
and frozen expected account/project scope, not a successful selection or a
remote turn. Synchronous replies and exact-lane observation use that receipt;
observation of a durable rejection requires no AppHost or remote account read.
A failed write, unknown or contradictory outcome retains reconciliation
semantics. A retained rejection forbids redispatch of that lane; a subsequent
authorized attempt has a new lane. Receipt retention is bounded like other
settled native evidence; absence after eviction still cannot authorize replay.
For a Responses turn retain the admission until both its selection receipt
and original input-prefix disposition are durable, regardless of their
arrival order. Persist the prefix even when selection publication fails;
if the same store is unavailable, the earlier admission remains the
reconciliation fence. Missing remote proof never becomes replay permission. Stopped, failed, missing,
conflicting or uncertain completions cannot. A late receipt for an old
head cannot replace evidence for a different head. Bound the settled
receipt collection; eviction is loss of proof, not permission to replay.
The next private state schema (v4) reads legacy v3/prefix-only records
without inventing selection and fences a v3-only writer. A conflicting
head or lane invalidates its stored selection evidence. Do not downgrade
by silently discarding the new receipts; preserve the state and require
a compatible owner or an explicitly verified no-effect rollback.
The existing component activation lock gates non-health HTTP admission,
including project preparation and the complete asynchronous Responses
owner task. Health remains available during fenced startup; pending
native admissions prevent replacement. An installed persistent owner
requires a committed protocol-2 activation receipt for the exact current
image and selected rollback pair, whether or not enrollment exists.
A signed, read-only `activation-check` shares the startup state decoder
and reports only format, identity, digest and pending count. See the
[supervisor contract](SUPERVISION.md#3-safe-rebinding-and-automatic-rollback)
for the signed compatible pair transaction, first-start authority and
unchanged-state precommit rollback. A v3 binary is not a usable rollback
after v4 writes.
Recover an unresolved prepared lane only with exact original owner
account/user/project, branch and terminal proof. A committed disposition
is historical evidence; separately recover unavailable original public output
by its recorded identity. Neither authorizes a fresh effect without current
owner admission. Otherwise report uncertainty without a fallback effect.
A native wire receipt does not
prove the current unsent picker state. Preserve selection across restart, response publication failure,
compaction handoff, user/app reentry and independently authorized changes.
For an existing chat with missing selection authority, reconcile with its
owner before dispatch; a dispatch ID or requested pair is not picker
authority. Verify account, destination, capability and selection together
at admission and retain exact receipt evidence under the original request
identity. A stale client/driver or unsupported encoding must fail closed,
not fall back to an older send path. Uncertain dispatch is reconciled
without repeating the effect. Requests, wire encoding, selected UI state
and actual inference-engine evidence are distinct; report which boundary
was observed, including unavailable evidence.

**Configuration and upstream Codex boundary.** Generated profiles express
Follow Latest without hardcoding a generation or manufacturing deliberate
Auto/effort preferences. The reserved Codex adapter identifier
`chatgpt-follow-latest` is a complete routing intent, not a native model.
Its catalog row has no default effort or supported effort list; the stock
Codex 0.172.0 TUI selects such a row using its literal `none` placeholder.
Only this reserved intent accepts omission or that placeholder as Follow
Latest, retaining a verified effective pair on continuation. It does not
accept an independently specified effort. On concrete models the
advertised pair and actual no-effort encoding govern; this special alias
rule never converts deliberate Auto, Instant or a concrete zero effort
into a latest request. The alias is consumed locally and never sent as a
native model. Other partial or ambiguous intent must be established
through compatible owner evidence or rejected. An old generated
versioned profile cannot be distinguished from a deliberate pin by its
value alone. Stock CLI resume can serialize configuration defaults as
overrides and the stock Responses request does not carry all selection
provenance; do not claim lossless resume or explicit-change evidence from
that wire alone. Existing user-selected configuration and other
providers are not silently overwritten. Preserve the provider-specific
catalog binding, `requires_openai_auth = false`, Responses wire API and
zero automatic request/stream retries and the verified reasoning-summary
projection above. Establish how upstream Codex
generates model/effort request fields so a generated default is not mistaken
for explicit user intent; do not assume that merely omitting a configuration
field proves intent. General OpenAI/other providers keep upstream authority.
Background utility isolation changes context/history lifetime only, not
selection policy. A Codex-internal utility routing name is not itself a
user model selection.

**Qualification.** Verify actual producer/consumer paths across future
capabilities, explicit and omitted selection, invalid pairs, account switch,
catalog freshness, concurrent sessions, restart, reentry, compaction,
rollover, delivery, stale generations and deduplication; keep existing
independent lane/project/account/receipt protections. Verify actual upstream
Codex profile and request provenance. Authenticated disposable new chat and
continuation/delivery/reentry acceptance must include observed user-facing
Android picker state before and after, not just requested slugs, synthetic
catalogs or a wire receipt. Until the owner can establish selection safely,
notification-only delivery is a fail-closed interim behavior, not the
product's final normal-delivery path.

### 2.2 Native single-turn execution and streaming

- **Type 1 (`codex -p chatgpt`) surface (MCP Single-Turn):** Localhost-only
  `GET /v1/models` and `POST /v1/responses` (monotonic OpenAI Responses SSE or
  JSON) dispatch one prompt-box-equivalent native ChatGPT
  `/f/conversation` turn per user turn, with zero
  `local_function_names` / `local_function_signatures`. Remote MCP tools and
  multi-step loops execute server-side within that turn through registered
  ChatGPT connectors (`TermuxShell`, `TermuxCodex`, `TermuxChatGPT`,
  `TermuxOrch`). The former local-tools/pending-calls executor is retired
  ([archive](../../providers/chatgpt/archive/local-tools/README.md)); there is
  no implicit second executor. Both Responses modes use the selection authority
  above and report the actual admitted model, not merely a requested alias.
- **Single-adapter streaming lifecycle (`Page Driver -> LaneMailbox -> TurnAssembly -> ResponsesEncoder`):**
  The Provider normalizes ChatGPT AppHost completions through one lifecycle
  pipeline (`catalog.rs`, `session.rs`, `turn.rs`, `stream.rs`, `responses.rs`)
  shared by both streaming (`stream=true`) and non-streaming (`stream=false`)
  `/v1/responses` execution:
  - `page_driver.js` requests `supported_encodings: ["v1"]` and observes
    messages through `onDecodedEvent` as the single authoritative stream path
    (with an `onUpdate` fallback only when `onDecodedEvent` has not fired).
  - Messages are normalized per item ID and semantic channel (`reasoning_summary`,
    `commentary`, and `answer`), distinguishing uncommitted `Mutable` snapshots
    (`in_progress`) from append-only `Streaming` prefixes and `Committed`
    outputs (`status !== "in_progress"`, `end_turn === true`, finished
    `thoughts` entries, or turn settlement). Uncommitted snapshot revisions,
    insertions, or deletions update in-place without failing settled streams.
  - Simultaneous `commentary` + `reasoning` + MCP progress passthrough:
    - Public interim progress messages (`channel === "commentary"`,
      `is_thinking_preamble_message === true`, `status === "finished_partial_completion"`,
      or `end_turn === false`) emit as `type: "message", phase: "commentary"`
      so Codex TUI displays step-by-step progress inline.
      Each ChatGPT message `msgKey` owns at most one canonical text item ID so
      late status updates never duplicate an already-committed message (only
      genuine strict-suffix extensions emit incremental follow-up items), and
      `TurnAssembly` suppresses exact duplicate commentary items and repeated
      commentary prefixes in `final_answer` without discarding unique content.
    - Remote MCP tool calls and completions observed in the `onDecodedEvent`
      stream (`author.role === "tool"` or assistant calls targeting a remote
      MCP recipient) emit concise live progress summaries (`reasoning_summary`)
      and reset the upstream idle timer (`activity`) so long single-turn
      builds/tests remain visibly active in Codex TUI.
    - Native-first DIL-to-GFM presentation projection (`presentation.rs`):
      user-visible `commentary` and `final_answer` text uses one source-aware
      semantic projection for stable streaming prefixes and settled responses.
      Ordinary Markdown, code, literal and unknown ordinary markup remain
      intact except terminal control characters removed at the display
      projection boundary (line feeds and tabs retained). Recognized display components retain supplied labels, values,
      units, links and ordering in native Markdown or explicit readable
      fallback; unresolved values and unsupported capabilities are identified,
      not fabricated or silently dropped. Only deterministic local literals
      and explicitly supported references/operations may be interpreted; no
      arbitrary script, network access, callbacks, tools, or UI actions.
      Controls are static unless an actual upstream-owned interaction exists.
      Raw AppHost history, reasoning and tool payloads are unchanged.
    - Full AppHost reasoning emitted by the model (`thoughts[*]` entries with
      `summary` + `content` / `chunks`, formatted as `**{summary}**\n{content}`
      when both are present; `thoughts` `parts`/`content`; `channel === "analysis"`
      text; `reasoning_recap` such as `Worked for Ns`; deduplicated
      `metadata.{rich_reasoning_titles, reasoning_titles, reasoning_title}`)
      emits simultaneously as `type: "reasoning"` (`summary_text`) for Codex's
      live working status line and `Ctrl+T` transcript. The Provider never
      synthesizes private reasoning, never leaks user echo messages or raw tool
      payloads into reasoning, and keeps `readChat` focused on visible
      `user`/`assistant` conversation history.
  - `cdp.rs` delivers structured `StreamEvent` items through a per-lane
    non-blocking `LaneMailbox` that coalesces rapid mutable snapshots per item
    without stalling sibling lanes and queues committed/terminal events
    losslessly.
  - `stream.rs` maintains one authoritative `TurnAssembly` (`Mutable`,
    `Streaming`, `Committed`) and one `ResponsesEncoder` that emits immutable
    Responses frames for committed items and explicitly stable append-only
    prefixes. Arbitrary mutable snapshots remain buffered. The page driver
    retains the authoritative visible answer through raw revisions; Rust
    does not commit a stale answer when a mutable rewrite is received. The
    already published projection, rather than the raw draft, governs final
    prefix consistency. The existing reasoning-summary freeze is unchanged.
    For presentation, buffer only incomplete render units; subsequent
    ordinary prose must stream once ambiguity is resolved. A settled strict
    extension must retain every projected byte already emitted and add the
    remaining suffix. A projection inconsistency at settlement fails explicitly
    instead of silently committing truncated output. If a remote turn settles
    but publication fails, the existing thread binding persists its account,
    project, admitted selection evidence, remote head and submitted input digest
    with output_unavailable,
    not a fabricated successful output. The same submitted input is not
    redispatched. Failed response IDs, mismatched history or missing remote
    heads require reconciliation; a verified submitted prefix with new input
    can continue on the recorded remote head. Background utility text
    (including the upstream `thread_title` source), explicit compaction
    summaries (the same normalized metadata fields used for utility
    classification), and JSON-format responses bypass presentation and visible-text
    deduplication across distinct message items. Compaction and
    ordinary structured requests retain their existing session routing and
    persistence; the bypass does not add schema enforcement. SSE and JSON share
    the encoder; the committed Codex prefix uses exactly its emitted text, not
    a second projection. If a turn supplies only a user-visible summary with
    no answer, the same text is returned as the final
    answer. The stream emits 12-second SSE keepalives with a configurable
    upstream inactivity limit (`[server] sse_idle_secs`, default 660s / 11
    minutes, valid range `30..=7200`) and a two-hour total limit.
  - Completed Responses include upstream token usage when explicitly reported;
    otherwise a deterministic estimate based on the UTF-8 JSON size of logical
    input, instructions, and emitted output (four bytes per token, rounded up)
    is marked as estimated. This is not a billing measurement or proof of
    backend context capacity. The catalog retains the 1M context, 95% effective
    window, and 800k auto-compact baseline.
  - Server `429` / `Retry-After` deadlines are enforced centrally at
    `page_driver.js`'s `apiFetch()` gate (default minimum `60s` cooldown when
    upstream omits `Retry-After`): subsequent backend reads, observations,
    status refreshes, and dispatches fail fast with `backend_http_429` and
    `retry_after` until expiry without automatic replay. The Provider owns
    local budgets: reads (five burst, 0.5/s refill, 25 per rolling minute)
    and sends/writes (three burst, 0.2/s refill, ten per rolling minute).
    Account `/me` and stop are exempt. For a brief token shortage (<=1500 ms)
    below the rolling-minute cap and with fewer than four concurrent
    waiters, pace once and recheck; otherwise reject before request with
    `local_rate_limit` and `retry_after`. Equivalent unscoped conversation
    reads share an in-progress request; successful unscoped account-check
    responses are cached for 30 seconds. Verified identity and catalog
    caches must not substitute stale evidence or amplify remote traffic.
    Legacy `[server]
    min_request_interval_ms` and `[history] structured_native_return` config
    keys are accepted as ignored compatibility fields so existing
    `chatgpt.toml` files load cleanly.
  - Client disconnect before remote settlement cancels only that lane via
    `stop_generation` without recording continuation. Remote settlement
    disarms cancellation, reconciles the final assembly, and persists the
    scoped continuation and original disposition in `response_threads.json` (`0600`, atomic under
    `${XDG_STATE_HOME:-$HOME/.local/state}/codex/providers/chatgpt/`, or the
    configured state directory) **before** final SSE frame delivery so a local
    client disconnect after remote completion preserves the conversation pin and
    prevents a repeated input operation from dispatching again. Schema v5
    keeps current continuation bindings and original-operation identities
    separately from bounded full public output (128 records, 32 KiB each).
    Original, native and project identity collections use explicit pre-effect
    quotas rather than FIFO eviction; unresolved reservations remain fenced.
    Historical exact results precede current account, project and head checks.
    If output is unavailable, return a typed original-output failure, not a
    later answer or fresh effect. An incompatible prefix cannot authorize a
    fresh ChatGPT conversation.
  - Persistence or schema changes must preserve original continuation and
    unsettled effect identities and receipts, reconcile against their actual
    owners and retain unknown outcomes. Require atomic migration, exclude
    incompatible simultaneous writers, and verify rollback without losing
    or misinterpreting pending state. Do not activate an affected generation
    across unverified pending effects; preserve the original data and report
    any recovery requirement instead. A successful legacy parse is not
    evidence of settlement.
- **Single-Turn MCP Execution & Context Bridge (`turn.rs` + `session.rs`):**
  All `/v1/responses` user turns dispatch as a single native ChatGPT
  `CompletionClient.startCompletionStream` request (identical to typing in the
  regular ChatGPT prompt box, preserving `Worked for Ns >` and expand/collapse
  in the ChatGPT App UI):
  - User content and authorized `developer` context remain distinct;
    an `agent_message` is not a new human input grant. Unsupported content types (such as `input_image`) fail
    closed with HTTP 400 `native_content_unsupported`.
  - Supported Codex `developer` messages travel in input order. A
    configured persistent producer can positively join raw rollout records
    to exact wire item IDs, roles, content, turn and typed provenance.
    Harness-origin user context remains a hidden user message; genuine user
    text containing the same markup remains visible. Unknown wire user
    provenance is not guessed from prefixes. The current workspace comes
    from the exact current rollout `turn_context.cwd`, not prompt text.
  - Request-level `instructions` travel on user turns as a trailing hidden
    `developer` message with `exclude_after_next_user_message: true` so they
    apply to the turn and expire on the next user message. When `[mcp]
    bridge_guidance = true` (default), `turn.rs` appends a concise one-turn
    MCP execution bridge directive carrying the resolved workspace `cwd` and
    the active Stage 2 MCP connector roles (`TermuxShell` for host shell/file
    work with required `call_id`, `TermuxChatGPT` for other ChatGPT
    chats/projects, `TermuxCodex` for independent Codex daemon threads) so
    ChatGPT does not attempt retired local CLI function tools.
  - Per-`chat_id` single-flight in `page_driver.js` prevents self-chat and
    cyclic re-entry (`generation_already_active`, returning a clear recovery
    error to the MCP call without interrupting the active turn) while allowing
    independent sibling lanes within the Provider admission limit (currently eight). Native
    `codex app-server` (`TermuxCodex`) runs on `~/.codex/config.toml` rather
    than `~/.codex/chatgpt.config.toml`, keeping the daemon leaf physically
    separate from the `:4319` Provider loop.
  - The Page Driver trusts AppHost's natural `onDecodedEvent` / `onComplete` /
    `onError` lifecycle without redundant `GET /conversation/{id}` polling and
    caches verified account identity (`GET /me`) and active connector summaries
    with bounded TTLs.
  - On client disconnect (`Ctrl+C`), `CancelTurnGuard` cancels only the active
    lane. An unresolved original remains fenced. A qualified compaction is
    a distinct source-window operation on the current settled native head.
    Its native summary and original public result are durable before terminal
    publication. A subsequent effect requires exact replacement lineage
    (`previous_window_id`, `window_id`, `compaction_response_id`, typed
    retained items and summary); matching text or a new window alone is not
    adoption. A wire-only route without that evidence cannot compact.
  - **Utility isolation:** exact declared title and supported memory purposes
    bypass ordinary presentation and use isolated temporary or explicitly
    configured utility-project destinations. Literal title-like prompts are
    ordinary content. Conflicting body/header metadata is rejected. Utility
    purpose does not authorize a model override or fresh reattachment of an
    uncertain child. Guardian/inline-review causal child adoption and memory
    source qualification remain unqualified in this candidate and must not
    be treated as complete.
  - **Project authority:** continue on the original account/user/project.
    A route may explicitly select unscoped, an existing ID, or an authorized
    create-by-name policy. Automatic workspace naming requires qualified
    current cwd. Complete pinned pagination must establish a unique match or
    absence; incomplete/duplicate/failed lookup cannot authorize creation.
    The same private Provider state reserves an original project operation
    before POST, retains the returned assigned ID before pinned readback,
    and never recovers a lost ID through a guessed name match.

### 2.3 Configured Responses producer routes (candidate)

`POST /v1/responses` requires a configured route and separate local credential.
The route label alone is not authority. Use `x-codex-producer-route` and
`x-codex-producer-token`; the latter comes from an operator-provisioned
environment variable or a private same-UID credential file. The stock
installation ID must match the configured producer. A non-stock client
also provides a stable `x-codex-operation-id`; that identifier is not a
model sampling or native lane ID. Retried original content must match.
A route must represent an explicitly provisioned corpus; do not mark an
existing or unknown corpus clean merely to bypass recovery.

Example for a deliberately provisioned **new wire-only cohort**, not migration
of existing sessions:

```toml
[history.producer_routes.local]
credential_env = "CODEX_PROVIDER_LOCAL_TOKEN"
scope = "new-local-cohort"
installation_id = "actual-provisioned-installation-id"
clean_wire_only = true
admit_new_sessions = true

[history.producer_routes.local.project_scope]
kind = "unscoped"
```

The candidate `chatgpt-provider print-codex-profile --producer-route local`
generates the route header and an environment-header reference, never the
credential value. Provision the same secret in the trusted Provider and
producer launch environments. File-credential routes require an explicit
client header; the profile printer only supports the environment variant.
Persistent routes instead configure `persistent.owner` (the exact official
daemon route, reported home and auth evidence), `persistent.sessions_root`
(the canonical physical sessions root, including a configured shared-home
target), and `persistent.model_provider`. A bounded official thread read
locates one exact rollout; failure does not downgrade to wire-only. The
implementation does not read SQLite or scan homes. Owned fixture coverage
does not qualify the production authenticated/default-daemon/Android paths.
Exact legacy context adoption, positive retry of a refused Responses
original, review-child continuity, and the Orch/title/project/public-output
consumer grant/ACK composition remain required before full D7 acceptance. No live profile or installer
migration is authorized by this source candidate.

- **Local authenticated `/control/*` plane (for Slice 6 `@TermuxChatGPT`):**
  Every `/control/*` endpoint requires constant-time `Authorization: Bearer`
  authentication against `<state_dir>/control.token` (`0600`):
  - `GET /control/status`, `GET /control/viewer`, `POST /control/viewer/open`,
    `POST /control/host/restart`
  - `GET /control/chats`, `GET /control/chats/{id}`, `POST /control/chats/{id}/rename`
  - `GET /control/projects`, `GET /control/projects/{id}`, `POST /control/projects`
    (create uses `application/vnd.codex.project-v1`, stable `operation_id`,
    exact intent, optional paired owner pins and `memory_scope`: `"unset"`
    or `"project_v2"`). A legacy unversioned mutation is refused.
    An identical original returns its assigned, verified project receipt;
    a lost assignment remains uncertain.
  - Native control send may explicitly bind a consumer via
    `application/vnd.codex.selection-v3`, with paired account/user pins,
    strict project (including null), and an admitted consumer ID plus
    digest of a private ACK key. The existing v1/v2 request contract
    remains distinct. `GET /control/originals/{lane}` returns the exact
    immutable terminal disposition and consumer receipt digest;
    `POST /control/originals/{lane}` with
    `application/vnd.codex.consumer-ack-v1` requires the same consumer,
    receipt digest, private ACK key and durable consumer commit ID.
    Identical ACK is idempotent; conflicting commit/key/digest is refused.
    The consumer mark lives in the original native receipt or rejection,
    not a separate authority. This is a native-disposition ACK primitive,
    not a claim that Orch has migrated its lifecycle/public-result grants.
    Stock Responses has no fabricated socket ACK.
  - Exact identity-sensitive chat/project reads accept both
    `expected_account_id` and `expected_user_id`. The owner verifies the
    current native account/user, uses the native expected-account header
    for the requested object, and rechecks identity after the read.
    Only a successful matching `identity_verified` receipt establishes
    scoped read evidence. Omitted pins retain the ordinary read surface;
    an incomplete or mismatched pin cannot silently fall back. This is
    object ownership evidence, not picker or engine evidence.
  - Chat rename is an identity-scoped desired-title operation, not a model
    turn. `application/vnd.codex.title-v2` fences all phases against older
    owners; v1 and unversioned mutations are rejected before effect.
    `phase: "prepare"` accepts a 64-character lowercase hexadecimal
    `title_attempt_id`, the desired title and optional account/user pins
    and strict project (including explicit null). It persists the exact
    intent in the existing Provider response-thread state and returns a
    durable prepared receipt with a random 32-character hexadecimal
    `title_nonce`; preparation cannot invoke a write. Persist this token
    before `phase: "execute"`, which carries only the attempt identity
    and nonce at the same chat route. Only its atomic prepared-to-started
    transition can invoke the original operation. A repeated execute
    reads existing evidence and cannot start a second operation.
    `phase: "observe"` with the same token reads the exact original
    disposition, or retires a still-unused token without invoking a
    write. A newer prepare may supersede an unused token, never a
    started unresolved effect. The current account/user and project are
    verified before effect; contradictory returned conversation identity
    is not proof of ownership, and transient identity-read failures retain
    their actual failure classification. A matching authoritative readback
    after the operation establishes `title_verified: true`. The Provider
    fsyncs exact terminal evidence (`title_effect_settled: true`,
    `title_receipt_durable: true`) before reporting settlement. A dropped
    HTTP/CDP reply does not cancel or settle the page's original invocation.
    Local observation may recover its exact page evidence; absent evidence,
    reload, transport uncertainty and matching current title alone cannot
    prove that an older write is finished. An unresolved effect fences
    subsequent title attempts at that opaque conversation, including after
    restart, and blocks host restart and generation activation. Terminal
    receipt history is bounded; missing or expired evidence never permits
    execution using an old token. No model turn is replayed to repair a name.
  - `POST /control/send`, `POST /control/observe`, `POST /control/stop`.
    Send accepts a bounded JSON object with
    `Content-Type: application/vnd.codex.selection-v1` (ordinary or legacy
    account-only callers) or `application/vnd.codex.selection-v2` (a managed
    caller requiring its original native account, user and explicit project,
    including null). V2 requires all three scope fields and strict project;
    v1 rejects a non-null user pin rather than pretending to honor it.
    The non-`+json` media type is the effect-boundary version fence: older
    owners reject an unsupported contract before dispatch, and the current
    handler rejects an unversioned request with HTTP 415. No alternate
    managed endpoint or version downgrade. A lane ID
    identifies every request. Explicit strict project scope (including null)
    is a destination fence, not a selection policy; settlement wake is a
    separate lifecycle option. A continuation assertion requires the
    existing owner binding; it cannot be treated as an explicit change.
    Every effect rejection distinguishes positive pre-dispatch proof from
    errors after the native start was attempted. An already active same
    lane does not prove that the original request was never sent.
    Send uses the common selection contract
    and admission adapter, preserving
    pinned account, project (including unscoped), original request lane and
    exact destination. For v2, the same native user must match before
    preparation and effect; account membership alone is insufficient. The
    existing durable native admission and pre-effect rejection receipt
    preserve that original expected user alongside the account and project,
    and the accepted wire selection must match it. A stale generation cannot be allowed to ignore required
    identity/selection evidence. Observation reports the owner-correlated
    request and outcome, with selection provenance rather than inferred picker
    state. Observation uses `application/vnd.codex.observation-v1` on
    the existing route to fence older implementations that could perform
    upstream recovery during a local-only poll. No legacy fallback. A
    settled native selection is consumable as durable evidence
    only with `selection_durable: true`. An in-progress wire receipt
    describes the admitted pair, not durable settlement. A post-effect
    selection write failure preserves the actual settled identity, exposes
    `selection_durable: false` and an error, and commits the Responses
    prefix before reporting response failure; never permit replay because
    selection persistence failed. For fresh delivery into an existing Front or Lead chat, readiness
    must cover both local tracked activity and remote server stream status
    for the exact destination (or equivalent owner-proven admission);
    unavailable, failed or unknown observation is not idle. The Provider
    returns `ready_for_send: true` only for an exact known-chat observation
    with positively confirmed terminal remote stream status, a valid remote
    conversation snapshot without unresolved async activity, and no local
    generating lane. Recheck local activity after the remote reads. Unknown
    stream or async status is not readiness. A confirmed remote stream
    failure may establish readiness, but is not successful turn settlement;
    expose it as a nonterminal observation error rather than replaying an
    earlier answer as its outcome. The readiness receipt is distinct from
    settlement of a specified dispatch lane; legacy or malformed receipts
    without this positive evidence cannot authorize fresh delivery.
    Independent lanes run/cancel in isolation within the Provider
    concurrency limit; same-chat writes fail closed with
    `generation_already_active`. An absent explicit lane returns
    `not_found` with `local_identity_missing=true`, requested `lane_id`
    and requested `chat_id` (null when omitted), not a terminal receipt.
    A lane present under another chat is not absence proof. Missing explicit
    lane cannot settle from unrelated history; a durable original settlement
    can be recovered only by exact owner confirmation, never the last
    assistant in an arbitrary conversation. Failed/malformed remote read
    after stream status is a nonterminal observation error. Settlement of
    the tracked turn can issue the existing authenticated, coalesced relay
    wake; that lifecycle signal is independent of model selection.
  - `GET /control/connectors`, `POST /control/connectors`,
    `POST /control/connectors/{id}/refresh` (programmatic zero-DOM custom MCP
    tunnel connector discovery, creation, noauth linking, action refresh,
    in-app query cache invalidation, and `/ecosystem/call_mcp` schema-agreement
    verification over native `connect-app-host` `services.httpFetch`)
- **Zero Wrapper coupling:** Runs as an independent workspace and binary;
  `crates/wrapper` and root `Cargo.lock` have zero compile-time or runtime
  dependency on `chatgpt-provider`.
