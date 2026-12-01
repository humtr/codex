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
  the app-owned native `appServices.httpFetch` client
  (`X-OpenAI-Attach-Auth: 1`) on `app://-` (and same-origin
  `fetch("/backend-api/...")` on `https://`) for chat/project/status reads, and
  dynamically discovering the app's own internal `CompletionClient`
  (`startCompletionStream`, `cancelStream`, `stopCompletion`) via React Fiber
  `scope` and Rspack's standard `__webpack_require__` export for turn
  execution, streaming observation, and cancellation — completely independent of
  onboarding screens, tutorials, modals, or DOM layout. Never modifies app
  files, never reads or exposes cookies/auth tokens, never hardcodes chunk
  hashes or minified symbol names, and never synthesizes private reasoning.
  The named Rspack service-owner exports supply the current HTTP capability.
  The app owns its connection and lifetime; the Provider owns only each
  request's deadline, bounded response, cancellation and handle disposal.
  Missing or ambiguous owner discovery returns unavailable without opening a
  parallel transport or replaying a request. Cleanup failures cannot replace an
  already received HTTP outcome.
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
or attaches AppHost, reads remote account/history/stream state, polls a
model, or writes a retained native disposition. A retained positive fact
without a committed receipt is explicitly non-durable and requires recovery. A committed historical disposition remains valid independently of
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
Retain the exact original attempt's disposition in the same owner. A
nonce-correlated positive pre-dispatch rejection (including stopped before
effect) preserves its frozen admission and immutable rejection receipt. The
receipt identifies the lane and expected scope, not a successful selection
or remote turn. A failed write, unknown or contradictory outcome retains
reconciliation semantics. No retained rejection permits redispatch of its
lane. An explicitly authorized identical original may receive a distinct
attempt only under the exact eligibility rules below. Failed and stopped
accepted effects are not positive no-effect evidence. An exact late
positive fact from the still-attached original route is checked against
the archived admission (including nonce, known assignment and prepared
selection). A qualified contradiction is retained separately from the
first fact and original result, in the same writer, and fences every
attempt of the logical original, including a reserved or prepared retry.
Unknown or mismatched events cannot establish that contradiction. A
failed contradiction write fences the in-process owner without claiming
durability; a fact lost before persistence cannot be assumed after restart.
Historical contradiction identity and permission to continue are distinct.
A known contradictory predecessor fences further native effects in the same
session (including supported legacy raw-thread aliases), even for a distinct
original already reserved or prepared. The existing writer derives the
continuation fence from retained facts, the frozen predecessor and known
account/user/project-scoped native chat or response binding. Reservation,
preparation, ACK, current selection/binding and new public settlement check
that fence; a historical result is not retroactively a contradictory fact.
The attached page also invalidates its existing synchronous request guard
for the exact fenced lane/nonce, including an already-reserved successor.
The typed `original_continuation_unavailable` refusal does not rewrite
the original disposition. Exact later terminal evidence may be retained
as historical evidence without granting a new binding or public settlement.
A historical committed result remains separately readable under its exact
identity. Invalidation after a possible dispatch is not stop evidence;
a possible effect without positive terminal evidence remains unresolved.

The Responses original, native admission, assigned identities, terminal
native evidence, input-prefix binding, and public disposition belong to
one private atomic writer in `response_threads.json`. The version-9 writer reads
valid v3 through v8 and historical entry-only records without inventing missing authority or
selection. Unknown or malformed state is not a fresh store. A conflict is
a view over retained contradictory evidence, not mutation of the original
historical claim. No incompatible writer or downgrade may discard these
identities. Writer/reader release compatibility must be independently
qualified before activation, including the actual installed rollback pair.
The existing component activation lock gates non-health HTTP admission,
including project preparation and the complete asynchronous Responses
owner task. Health remains available during fenced startup; pending
native admissions prevent replacement. An installed persistent owner
requires a committed protocol-3 activation receipt for the exact current
image and selected rollback pair, whether or not enrollment exists.
A signed, read-only `activation-check` shares the startup state decoder
and reports format, state identity, digest, pending count and the existing
profile-lease identity. It never creates that lease as evidence. See the
[supervisor contract](SUPERVISION.md#3-safe-rebinding-and-automatic-rollback)
for the signed compatible pair transaction, first-start authority and
unchanged-state precommit rollback. A writer that cannot preserve the current schema is not a usable rollback.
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
  no implicit second executor. `TurnStrategy` is an execution seam, not
  another selection policy. Both Responses modes use the selection authority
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
    `commentary`, and `answer`). Public summaries may expose an append-only
    `Streaming` prefix. Commentary commits per message (finished status,
    `end_turn`, or turn settlement). An answer's Native snapshots remain
    revisable until the whole Native turn completes; a finished message is not
    a second turn boundary. One producer release rule applies to events, bounded
    sends, and active-lane observations: committed items and append-only public
    reasoning prefixes are released; mutable snapshots remain internal. A
    source snapshot's progress can retain its Answer classification without
    granting publication. Every same-identity non-Answer projection retires the
    mutable Answer before kind-specific processing. Answer text and public
    identity derive from the released item only after Native completion;
    stopping an unfinished turn cannot release its drafts. This release is the
    frozen public projection boundary, not proof of socket delivery. The
    Responses assembly buffers every answer until final Native availability and
    output-format validation. Later snapshots replace the same unpublished
    answer with exact bytes, including across intervening commentary or private
    messages. A prior pre-tool draft may become commentary while unpublished;
    a later answer of that Native identity still owns its complete text.
    Commentary suffix bookkeeping never truncates or rewrites the answer.
    Public progress continues while the answer is buffered. Native completion
    commits remaining progress before answers and ignores later callbacks.
  - Simultaneous `commentary` + `reasoning` + MCP progress passthrough:
    - Public interim progress messages (`channel === "commentary"`,
      `is_thinking_preamble_message === true`, `status === "finished_partial_completion"`,
      or `end_turn === false`) emit as `type: "message", phase: "commentary"`
      so Codex TUI displays step-by-step progress inline.
      Each ChatGPT message `msgKey` owns at most one canonical text item ID so
      late status updates never duplicate an already-committed message (only
      genuine strict-suffix extensions emit incremental follow-up items).
      `TurnAssembly` respects that identity and does not deduplicate distinct
      messages by text or strip a commentary prefix from a final answer. A
      repeated heading or sentence in a different phase remains intact.
    - Remote MCP tool calls and completions observed in the `onDecodedEvent`
      stream (`author.role === "tool"` or assistant calls targeting a remote
      MCP recipient) emit concise live progress summaries (`reasoning_summary`)
      and reset the upstream idle timer (`activity`) so long single-turn
      builds/tests remain visibly active in Codex TUI.
    - Native-first DIL-to-GFM presentation projection (`presentation.rs`):
      user-visible committed `commentary` and final `answer` text uses one
      source-aware semantic projection of each complete text item.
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
    - One public-message classification governs stored history, continuation
      synchronization, live events, and historical result recovery. Exclude hidden
      messages regardless of role, private analysis, raw reasoning, user echoes
      and connector payloads. Native lineage and input identity remain separate
      from public display. Only public typed reasoning summaries
      (`thoughts[*].summary`, explicitly visible direct summaries, visible
      reasoning titles and recaps), public commentary, answers and metadata-only
      tool progress are projected. Raw thought bodies, chunks and analysis
      text are never projected. CompletionClient reconstructs a complete message
      before observation: a content-only delta retains its prior visibility
      metadata, while an explicit replacement/removal changes that snapshot.
      Classify the current snapshot once; no separate denied-identity history
      may override it. The same classifier withholds mutable text whose public
      status is unconfirmed in live and stored observations. The live caller
      supplies its known mutability; saved legacy messages that omit status
      retain their existing classification. An empty current text snapshot
      replaces its old draft body instead of retaining stale
      bytes. A later visibility contradiction removes unpublished drafts;
      a contradiction of already published output makes the public result
      unavailable, without invalidating an independently established native
      settlement or allowing the original effect to repeat.
      Live completion and exact prepared-branch recovery construct the same
      native receipt. An exactly correlated terminal assistant message may
      establish native completion even when its public content is hidden or
      unsupported. The native head and last public answer are independent
      identities: an unrelated private node cannot erase a public answer or
      public progress. Only reclassification of the same already published
      message is a visibility contradiction. Retain the public answer's exact
      identity separately from the terminal native head. That identity derives
      only from the accepted public answer item after the same visibility gate
      as its text; observing a final-shaped hidden message cannot grant a public
      recovery ID. An explicitly qualified empty public final may retain its
      exact ID for authenticated original-message recovery without emitting an
      empty live text item. Original recovery
      follows that recorded head back to the recorded public message without
      crossing another user/developer input; it never starts at a newer head
      or substitutes another answer. Prepared recovery proves the original
      input branch first and applies the same public-answer classification and
      exact-byte extraction within that branch. With no eligible public output,
      report unavailability independently of native settlement.
  - `cdp.rs` delivers structured `StreamEvent` items through a per-lane
    non-blocking `LaneMailbox` that coalesces rapid mutable snapshots per item
    without stalling sibling lanes and queues committed/terminal events
    losslessly.
  - `stream.rs` maintains one authoritative `TurnAssembly` and one
    `ResponsesEncoder` with one open output item, matching the Core consumer.
    Public reasoning prefixes and committed commentary can stream immediately;
    answers publish only after Native completion and final validation, after
    all progress items. This deliberately delays the first final-answer text
    until turn completion. It prevents late progress from becoming Core's
    final stored message or output file and permits unpublished answer revisions
    without an artificial published-prefix failure. SSE item announcement,
    completion, stored `response.output`, exact replay and the next input prefix
    share one order. Historical responses retain their recorded order; replay
    does not rewrite an old receipt to adopt a new presentation policy.
    The existing append-only reasoning-summary freeze remains in force. A
    genuine inconsistency in already-published output fails explicitly instead
    of silently committing truncated output. If a remote turn settles
    but publication fails, the existing thread binding persists its account,
    project, admitted selection evidence, remote head and submitted input digest
    with output_unavailable,
    not a fabricated successful output. The same submitted input is not
    redispatched. Failed response IDs, mismatched history or missing remote
    heads require reconciliation; a verified submitted prefix with new input
    can continue on the recorded remote head. Background utility text
    (including the upstream `thread_title` source), explicit compaction
    summaries (the same normalized metadata fields used for utility
    classification), and JSON-format responses bypass presentation. All modes
    preserve content across distinct message items. Compaction and
    ordinary structured requests retain their existing session routing and
    persistence. `text.format` supports `text`, `json_object`, and `json_schema`.
    The format is bounded to 64 KiB and validated before native or project
    effects. JSON Schema compilation uses the declared draft and supports
    local references; unavailable external references and invalid schemas fail
    before dispatch. No schema retrieval through HTTP or the filesystem is
    enabled, and regex compilation and backtracking are bounded. The requested
    contract becomes a deterministic one-turn developer instruction through
    the same input planner, without altering source input identities.
    Before public delivery, the exact final-answer text must parse as one JSON
    object for `json_object`, or satisfy the supplied schema for `json_schema`.
    `strict: false` does not add requirements absent from the schema. Commentary
    and reasoning summaries keep their separate phases and unchanged bytes;
    they are not included in JSON validation. The Provider does not strip code
    fences, repair JSON, coerce values or substitute another model.
    Structured SSE emits start events and keepalives while buffering output
    until final validation. Invalid output never emits output text, done, or
    completed events. Validation failure preserves settled native evidence and
    the submitted prefix with unavailable output, without another dispatch.
    Historical successful output is checked again before delivery; a failed
    check leaves the original record unchanged and cannot authorize replay.
    The validator dependency preserves the existing JSON number parser and
    original-call fingerprints; enabling alternate numeric parser features is
    not a compatible schema-only change. Validators remain request-local and
    add no persistent schema or ledger. Native selection and output-availability
    failures retain their existing precedence over format validation.
    SSE and JSON share
    one native-disposition and final publication path as well as the encoder.
    A settled native turn disarms cancellation before any output assembly or
    projection; failure of either still commits the submitted input as
    unavailable output before reporting failure. Positive terminal or
    pre-dispatch refusal disarms cancellation; an unresolved result retains
    cancellation of that exact lane. An unrecognized driver state cannot
    establish successful completion. The committed Codex prefix uses exactly its emitted text, not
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
    Account `/me` and stop are exempt. Reads may pace once for at most one
    complete refill interval (2000 ms), allowing cold scoped account/project
    and final readiness checks to finish without borrowing tokens. Sends/writes
    retain the <=1500 ms pacing limit. Both require room below the rolling-minute
    cap and fewer than four concurrent waiters, then recheck the same budget;
    otherwise reject before request with
    `local_rate_limit` and `retry_after`. Equivalent unscoped conversation
    reads share an in-progress request; successful unscoped account-check
    responses are cached for 30 seconds. Verified identity and catalog
    caches must not substitute stale evidence or amplify remote traffic.
    Legacy `[server]
    min_request_interval_ms` and `[history] structured_native_return` config
    keys are accepted as ignored compatibility fields so existing
    `chatgpt.toml` files load cleanly.
  - Client disconnect before remote settlement cancels only that exact lane.
    A stop request or HTTP/stream loss is not terminal proof. The single
    writer retains the original reservation and prepared native identity.
    The final Responses projection and prefix disposition commit atomically
    before terminal SSE or JSON; exact historical lookup can replay a
    retained public result, or returns typed unavailability without reexecution.
  - The bound owner, project, current head, and exact submitted input prefix
    remain authoritative. An incompatible prefix or changed native head does
    not grant a fresh conversation. Compaction requires positive replacement
    lineage. Exact first-child and bound-child continuation use the same
    producer and original-operation owner. Copied or forked inherited history
    still requires positive context-only adoption; it is not a fresh input
    merely because a child thread ID is new.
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
  - User content, `agent_message` items, and authorized `developer` context
    remain distinct. Unsupported content types (such as `input_image`) fail
    closed with HTTP 400 `native_content_unsupported`.
  - Supported Codex `developer` messages travel as hidden AppHost developer
    messages in input order. Only positively joined harness provenance
    authorizes hiding machine `role: "user"` items; their author role does
    not change. Literal user markup, including text resembling AGENTS or
    environment context, remains visible. Unknown wire user provenance is
    visible or the affected unsupported operation fails closed.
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
  - On disconnect, cancellation is lane-specific. A later request cannot
    authorize a replacement for an uncertain original.
  - **Declared utility lifetime:** only the typed producer purpose (consistent
    body/header provenance) selects title/memory/guardian/review behavior.
    A prompt signature is not authority. Utility and ordinary requests share
    the typed input parser, exact-prefix planner, frozen original intent,
    native dispatch and final publication path. Unsupported image, assistant
    or tool history cannot silently disappear from a utility prompt. An
    established exact prefix supplies history without submitting it again.
    Qualified utility work may use a temporary unscoped chat; its correlated
    completion remains durable without a persistent conversation binding.
    An explicit utility project, or a utility bound to a persistent producer
    thread, uses its own persistent conversation and exact head.
    Utility context never overrides model intent.
    Title requires read-only permissions, approval Never, disabled effective
    MCP servers, built-in/extension tools and environment access. Official
    Codex's `tui/src/temporary_structured_request.rs` enforces these settings
    when creating the ephemeral `thread_title` thread, verifies read-only
    settings, and reapplies the permission ceiling to its turn. This is a
    producer policy, not a prompt convention or an empty tool list. Guardian
    also requires its producer's enforced tool allowlist, read-only
    permission ceiling, managed sandbox and approval Never. Review requires
    disabled web search/collaboration and approval Never. Persistent memory
    consolidation also constrains MCP/apps/collaboration and approval, with
    the producer's managed sandbox restrictions when applicable. The current
    native CompletionClient surface proves no equivalent enforcement. New
    Title, Guardian, Review and non-detached `memory_consolidation` effects
    therefore fail before execution proof, original reservation, project
    assignment or native dispatch with `native_execution_policy_unavailable`.
    Credentialed requests reject before producer reads; explicitly enabled
    local stock access first verifies its named source for historical access.
    Existing settled originals remain readable. Omitted bridge guidance,
    prompt instructions and output filtering are not permission enforcement;
    a synthetic projector/owner test does not qualify restricted utility
    execution. Detached phase-one memory remains distinct by its typed
    `request_kind=memory` identity, not its shared memory-consolidation source
    label. Its producer builds a structured-output prompt and records the
    startup thread's diagnostic permission label, without imposing Title's
    read-only/Never policy. Empty local tool specs alone do not establish a
    Native tool ban;
    other purposes retain the independent Native MCP execution contract.
    Persistent routes require the saved bound source; stock ephemeral title
    forks with no saved rollout are not yet qualified and never cause an
    automatic downgrade to wire-only authority.
    These source requirements are verified against official Codex
    [commit 3d86e43b](https://github.com/openai/codex/tree/3d86e43b075adeba2193ec5c22ac92f55afd82e6/codex-rs):
    the title helper above, `memories/write/src/phase1.rs`,
    `memories/write/src/runtime.rs` and `core/src/sandbox_tags.rs`.
  - **Core producer identity:** session/controller, thread and immediate
    parent IDs are independent producer fields. The Wrapper validates them
    against the saved `SessionMeta`, without inferring equality from source
    labels; this preserves both nested children and internal memory threads
    whose session/controller ID differs without an immediate parent.
    The compatibility `collab_spawn` header projects the typed
    `thread_spawn` kind. A child request must join the bound rollout's root,
    parent, thread source, typed source and current root turn before effects.
    First child work without inherited history and subsequent exact-prefix
    continuation use the child's existing original owner and never mutate
    a parent binding. Inherited context requires positively joined source
    lineage and an existing cohort admission; a parent grant, UUID or first
    task event cannot confer child execution authority.
    Detached `request_kind = memory` work owns its independently allocated
    root turn and omits the context window. Its original identity is retained
    separately from its source thread's execution lifetime, so an exact retry
    returns the original result without borrowing or changing the source head.
  - **Project phase:** freeze the intended unscoped, existing-ID, or explicitly
    authorized create scope before project effects. A configured project or
    verified producer cwd may derive the target; wire metadata cannot silently
    change scope. An original assigned project receipt survives readback
    failure and exact continuation uses that ID, not a second POST or name
    adoption. A verified existing conversation binding owns its project,
    including explicit unscoped; continuation does not repeat project-name
    discovery or metadata reads. The Native preparation owner still freshly
    verifies the exact account, conversation, project and frozen head before
    dispatch and again after pacing. New configured or authorized-create
    scope keeps its existing project resolution and reservation requirements.
    A missing assigned ID is uncertainty. Full project owner
    arbitration/direct caller recovery remains a separate required closure.

### Responses original operation and producer authority

HTTP Responses admission uses a configured, scoped credential by default.
An operator may explicitly set `allow_local_stock = true` on an existing
persistent producer route to retain the stock loopback caller trust contract
without changing its protected profile, injecting headers, or introducing
another executor. This option is valid only for a non-wire-only route with
an explicit corpus, installation and persistent source. It grants no cohort
or effect authority: the existing durable cohort must admit the corpus, or
an existing context-only grant must name this exact thread. A context-only
grant never expands to other threads through this option. The route still
requires exactly one credential locator for credentialed consumers.

Both custom headers, `x-codex-producer-route` and `x-codex-producer-token`,
must be absent to select local stock access. The stock installation identity
must resolve to exactly one configured eligible route. Ambiguous routes,
unknown purposes, raw requests, detached utilities, and sources without the
required persistent authority are not admitted locally. Any explicit custom
header selects credentialed admission exclusively; incomplete, malformed or
invalid credentials never fall back to local stock access. Raw Responses
and `/control/*` retain their existing authentication requirements.

Local stock access deliberately trusts the local HTTP caller. It is not
per-process authentication and does not prove the human's intent or all
submitted instructions. Developer items, current instructions and requested
model/effort remain trusted producer claims handled by their existing
owners; the saved-source join proves the admitted source batch. A local
caller that supplies the exact operation metadata can access its retained
result while the named source remains authorized and available. This option
does not confer that trust on an unauthenticated external proxy.

Before historical recovery or delivery for a local stock request, the
Provider reads the exact contained named source, checks its canonical leaf
identity and any admitted context frontier's original byte prefix and digest.
The same original owner compares the observed physical source with the
original's saved pin under its lock, including an original created after
the source read. A missing/replaced source,
changed captured prefix, or historical original lacking a source pin cannot
return retained output or trigger recovery through local stock access. The
original remains unchanged. Normal append-only source activity does not
change historical delivery. Credentialed history-first resolution remains
independent of current source availability. Both access modes then use the
same original, planning, policy, admission, native execution and settlement
owners; access mode is request-local and never part of a durable key.

Stock logical identity is thread, turn, purpose and positive suboperation (including
the source window for compaction); route labels, account, credential rotation
and installation are not fresh logical namespaces. Raw requests require an
explicit stable operation ID, adjudicated globally across routes. The previous
scope-qualified raw IDs remain exact historical claims; ambiguous legacy
claims or authority changes fail closed.

The existing owner freezes the original request fingerprint, corpus/route/
installation and producer authority, ChatGPT account/user, intended project,
current thread/head and prefix, candidate parent and ordered input IDs,
selection intent, and bounded causal batch evidence before effect. It stores
the response ID and lane, exact nonce, preparation and assigned native IDs,
not a transcript or credentials. The native preparation acknowledgement
must match the frozen original parent and input identities. A newer remote
head is a rejection, not an automatic replacement parent.

Known pre-native reservation/read/planning refusal can resume the identical
original, with the same reserved response/lane/parent/input IDs, provided
the recorded phase and frozen intent still match. The current lane is
pre-Native only when its frozen intent exists and it has no Native admission,
selection, rejection, conflict or temporary completion. Archived positively
rejected attempts do not change an explicitly reserved retry lane's phase.
Partial project creation
is not whole-operation no-effect. A nonce-correlated positive rejection
with no stop or cooldown and the exact pre-effect class
`native_selection_owner` or `native_preparation_unconfirmed` permits a
new attempt only with an explicit `x-codex-original-retry: true` header and
identical admitted authority and intent. At most eight attempts are retained;
the response identity remains stable and all prior attempts remain historical.
When an earlier attempt was durably prepared, the same effective wire
model and effort (including a previously resolved omitted or Follow Latest
request), account/user/project and catalog scope are frozen for the
retry. The existing resolver must revalidate current availability; it
cannot choose another pair or downgrade. Preparation and ACK enforce
continuity in the same owner. With no prior preparation, the normal
resolver establishes the first effective selection.
Other rejection classes, deadlines not yet qualified, accepted failure,
stop, stream loss or unknown outcome do not authorize another native send.

A later ordinary source-owned turn may continue an already bound conversation
past a contiguous suffix of undispatched Originals: frozen pre-Native
reservations or positively rejected Native operations. The common
state owner derives this permission from the exact last settled Native receipt,
account/user/project/head and completed canonical input prefix, plus every
intervening ordinary Original's unchanged prior anchor, physical source,
monotonically extending input digest and positively sourced genuine user IDs.
Each reservation must retain existing-ID or unscoped intent; unresolved
authorized project creation cannot establish this permission. Every retained attempt must have an exact nonce- and scope-correlated,
non-stopped pre-dispatch rejection, with no accepted, pending, unknown or
contradictory Native fact. Raw wire-only callers, utility or compaction history,
missing source proof, changed bytes or scope, and unsupported intervening
assistant, tool, developer or anonymous items do not establish this permission.

The undispatched source interval is rendered through the shared bounded historical
context projection, with its exact text, roles and source IDs explicitly quoted
as nonacting data. Only positively new genuine users from the new current turn
are active input. The ordinary completed-prefix and Native-head checks remain
unchanged; this is not replacement-history or compaction adoption. Recompute the
derived interval under the same reservation lock before admitting the new
Original. Exact pre-native reentry excludes its own reservation and preserves
its frozen candidate identities and digest. Retain all prior Originals,
attempts, reasons, relative Retry-After values and coverage verbatim. A historical
rejection does not assert whole-operation no-effect, expire a cooldown, retry an
old operation or establish a new model choice: existing project facts remain,
and the ordinary current selection, readiness, Native budget, preparation/ACK
and contradiction fences still govern the new input. This creates no new ledger
or stored schema field.

The pre-Native phase fact remains attached to the historical Original after
the current binding advances. It cannot authorize an exact old request from
a stale parent: current canonical-prefix and full frozen-intent checks still
apply. This continuation derivation requires a positively settled anchor;
a first-turn reservation without such an anchor remains unavailable to a
different subsequent turn. Decoding and preserving the unchanged schema
does not imply that older writers implement this continuation behavior.

The same phase classification governs live and cold activation quiescence.
An inactive frozen pre-Native reservation does not require a fabricated
terminal result before replacement. An active Responses lease, any current
Native grant (including a retained current-lane admission in its attempt
history), unresolved project creation or started unsettled title still blocks
replacement. The read-only activation probe preserves all Original bytes;
absence of an active admission projection cannot erase a retained grant.

Persist the native terminal fact and canonical public response/input-prefix
disposition in the same owner before terminal delivery. An exact retry after
lost publication reconciles against the durable original receipt, never
against a newer head or a reconstructed output. If no exact committed output
is available, retain the input prefix when the original binding is still
applicable and return `original_output_unavailable`; an accepted failed or
stopped original returns its distinct typed disposition. Preserve later
current bindings independently. A temporary original's exact retained
dispatched, successfully completed, unstopped and unfailed fact may be
recovered explicitly from the same attached page with matching lane, nonce,
prepared parent/ordered inputs, selection/owner/project and known assigned
identity. Commit typed temporary cessation through the same durable owner
before release, including when the callback or synchronous reply was lost.
Local-only observation does not commit it. An unavailable public result
remains unavailable without a persistent chat, selection receipt, remote
read, or reattachment. Missing or evicted completion evidence stays
fenced. Retain
logical identity independently of bounded full output retention; a quota
exhaustion rejects before effect. An unknown native disposition remains
`native_reconciliation_required`. This is not a stock consumer ACK.

Provisioning is an explicit local operator decision, not a mutable
`admit_new_sessions` flag, a first-turn event, a new UUID, or a missing row.
Configure `history.producer_routes.<route>` with `scope`, `corpus_id`,
`installation_id`, exactly one scoped credential source, and either
`clean_wire_only = true` or a persistent route. Before first use an operator
who has positively established an unused authorized corpus invokes
`chatgpt-provider provision-producer-cohort --config <path> --producer-route <route> --attest-unused-corpus <id> [--state <dir>]`.
The existing response-state writer records the grant; overlapping or changed
corpus identity cannot be provisioned as unused. For persistent routes the
grant includes canonical owned sessions root and SQLite-home device/inode
identities, with the configured model provider and exact Core daemon owner.
The historical `sqlite_home` name identifies the physical shared source home;
it does not authorize the Provider to open the Core index. Separate grants cannot share or nest either canonical
containment domain (including root/home cross-overlap), or alias a physical
root or home. An identical grant is idempotent; disjoint grants are
permitted. Stored overlap or unknown identity fails closed; physical
identity is revalidated at use. No historical producer may be relabeled
as unused.

For an already-used stock Core corpus, signed protocol-3 activation can
establish a cutoff through the same cohort owner. This is separate from an
unused-corpus attestation. The supervisor first records the old schema-3
state digest and existing profile-lock identity, stops the old owner, and
passes its existing exclusive activation descriptor to the exact installed
candidate. `activation-cutoff --mode prepare|inspect|restore --activation-fd
<fd> --activation-id <id> --producer-route <route>
--expected-state-digest <digest>` uses the normal serve configuration parser.
The adapter verifies the inherited exclusive lock, pending activation
receipt, exact signed image, configured state identity/bind, and released
profile lease before opening the existing response-state owner. It performs
no Native or AppHost operation.

While holding Core's existing writer-coordination lock exclusively, capture
collects valid writer lease names first, then canonical active/archive
source IDs and their first `SessionMeta` IDs. Existing writers may publish
or move their source, but their prior lease ID is already excluded. Source
name parsing includes Core's distinct revert rollout ID; bounded zstd header
reading covers compressed sources. Capture has an eight-second deadline,
65,536-ID and 131,072-entry bounds, depth 16, a 1 MiB decoded header bound,
4 MiB compressed-input bound and 8 MiB zstd window bound. Unsafe paths,
unknown rollout shapes, changed physical scope or unavailable locks refuse
without publishing a cohort. The coordination lock remains held through the
ordinary atomic response-state publication and directory fsync.

The one cohort stores the cutoff identity, active/archive/coordination
physical identities and sorted prior thread IDs. A same-activation retry
reuses that cohort without another census. A fresh first Original still
requires the normal positive source proof; its ID must also be absent from
the cutoff, its source must be inside the canonical active/archive roots,
and the physical cutoff scope must still match. Exact existing Original
recovery retains its own lifecycle. An excluded old thread needs explicit
context admission; neither absence from the current index nor a first task
turns it into a new authority. Re-provisioning an identical cohort cannot
remove its cutoff.

There is no parallel migration ledger or saved binding copy. Preparation is
allowed only when a bounded serialization view of the known schema-3 writer
reproduces the entire original file digest exactly. Restoration permits
only the exact one-cohort metadata delta: every old binding must be intact,
no Original/native/project/title fact or imported context may have appeared,
and the current bytes must match the known writer representation. Otherwise
the new state is retained for compatible recovery. The same atomic writer
restores the exact legacy bytes, including its original field order; the
supervisor durably closes the transaction as `rolled_back` before restarting
the old owner. A later attempt gets a new activation ID and census. The
cutoff never certifies historical Native settlement or authorizes replay.

An existing independently stored thread can instead be admitted explicitly
as historical context with
`chatgpt-provider adopt-producer-context --config <path> --producer-route <route> --attest-context-only <corpus-id> --thread-id <thread-id> [--ancestor-rollout <path>]... [--state <dir>]`.
The same exclusive response-state writer stores a per-thread physical
rollout identity, context window, exact complete byte frontier and prefix
digest in its existing producer cohort. Capture requires the source's
positively matching task start and terminal event, including a named
`turn_aborted`; an active task, an abort without the current turn identity,
or unconsumed input after a terminal event cannot create a grant. This
observed source terminal means cessation only. Import never asserts native
settlement, successful tools, or permission to repeat historical work.

The first physical `SessionMeta` owns the leaf's thread, session and provider
identity independently of the execution window restored by Core. Copied
parent metadata, tasks and checkpoints remain inherited context. A copied
fork must have its declared parent header and a positive child boundary:
the saved `subagent_history_start_ordinal` or current-thread startup settings.

An ordinary fork can restore its immediate source's initial window when
first hydrated, or its own initial window when cold-resumed. The common
source view derives these bounded alternatives only from the validated leaf
and exact immediate source headers and their surviving checkpoints. A
request may identify a derived window; it cannot supply another candidate.
The request-only `history_initialization` label, a deeper ancestor UUID or a
wire parent claim is not restoration authority. A surviving inherited
checkpoint replaces the seed alternatives without claiming a completed child
compaction. A child compaction still requires the existing exact Original,
summary and replacement-history proof; obsolete seed windows are no longer
eligible. Unmodeled rollback or reset evidence cannot establish a hydration
alternative.

Capture without a current request uses the source-derived cold-resume view.
A previously admitted frontier keeps its exact stored window, physical pins
and prefix digest; its first imported request still requires that captured
window. An already bound ordinary continuation may change between proven
hydration alternatives of the same physical leaf and producer authority
without receiving replacement-prefix permission. This never resets the
completed input prefix, changes a frozen Original, repeats a covered user
item, creates a fresh context grant or substitutes a Native head. The ordinary
settlement, exact-prefix, new-input and original-operation checks still apply.

Fresh children can also retain selected parent items without a full fork.
Only their bound source envelope's `inherited_user_message` and saved parent
relationship establish that origin; wire flags do not. The same ordered
projection quotes these retained items and preserves their source metadata,
while the current leading developer instruction and positively new user input
retain their active roles.

Referenced forks can append an interruption envelope after the child's
startup settings to close a mid-turn ancestor snapshot. The shared source
view recognizes only that startup position, the optional typed harness
interruption marker and the exact synthetic abort joined to the inherited
snapshot. An explicit parent turn carries its matching turn, root-turn and
start identity; an anonymous snapshot requires a source user tail without
a terminal. Both the marker and abort remain context. A different parent
identity, completed ancestor or actual child task before the abort does not
qualify this envelope. Real child aborts continue through the ordinary
child lifecycle; source import does not assert the parent actually stopped.

Paginated `history_base` bookmarks identify immutable physical rollout IDs,
not necessarily the stable logical thread ID after a revert. The common
read-only index can use the bookmark's rollout ID or the immediately
descendant source header's saved `forked_from_id` as an exact lookup key.
The selected filename's physical rollout ID must match the bookmark;
a logical-parent lookup must also name that parent's logical owner. A
newer physical file for the same parent is not a substitute. Otherwise
capture requires an explicit contained `--ancestor-rollout` path. The
existing frontier stores
each verified physical identity, exact exclusive ordinal/byte bound and
prefix digest. Ancestor headers and provider labels are context data;
they never replace the current leaf's configured provider or cwd. Capture
and use walk the same bounded lineage, reject cycles and mismatched cuts,
and validate all fragment pins. There is no corpus scan, guessed path or
second index. At most 64 fragments and 64 MiB total source bytes are read.
Later ancestor appends beyond a pinned cut are irrelevant; changes within
the imported prefix reject before execution. A named context-only grant
still admits only its named thread, even when another child shares the same
parent. New inherited children use a previously authorized unused cohort;
lineage alone never establishes unused-corpus authority.

Archive and unarchive can relocate the same canonical rollout basename
within an already configured corpus root. The shared reader still requires
the same device, inode, physical root and SQLite home, plus each captured
prefix digest. A moved ancestor is located only through the exact saved
logical-parent or physical-rollout Core metadata candidate above. Stored frontier
paths and fragment digests remain unchanged. Local-stock cached delivery
compares the verified object under the Original owner's lock. An existing
pre-effect Original compares current typed evidence using its own frozen
leaf locator; its captured frontier, candidate, prior head, model, effort
and evidence digest must still match exactly. This comparison never
rewrites persisted authority or grants another native attempt.

A fresh inherited child's request-local ancestor frontier has no separate
durable locator pin. If that ancestor also moves before the first Original
can finish its pre-effect phase, its old locator cannot be recovered from
the evidence digest and resumption remains unavailable. Named captured
fragments retain that locator and can be revalidated after relocation.
Compression/decompression, a replacement inode, changed immutable rollout
name, physical revert and expansion beyond the admitted corpus root are
not same-object relocation and receive no new authority from this path.

Import does not mark an existing corpus unused, broaden admission to other
threads, replace a current native binding or original, or advance an
already recorded frontier. The configured exact-index lookup and contained
read are shared by capture and request use. Use revalidates the inode,
complete original byte prefix and digest. The first ordinary request must
have a new task start, matching turn context and positively joined new
input after that frontier. A historical request, changed prefix, intervening
task, or already published output is rejected before effect. Existing
settled originals remain historical, and established native bindings with
their valid original/receipt keep the ordinary continuity path.

A legacy native binding may anchor the first new Original after this exact
source admission only when its existing account, chat, project, remote head
and nonempty completed input prefix remain positively known. The binding is
preserved, not converted into a historical Original, receipt, nonce or model
selection. Its preserved account must match the currently authenticated
account; only the new Original adopts the current authenticated user. This
does not identify the historical user or certify historical execution.
The submitted prefix must match the binding and the admitted context; a
delta or missing/changed prefix cannot grant this transition. Existing
admissions or conflicting continuation evidence still block dispatch.
Native preparation must verify the same account, user, project and exact
current head before sending only the separately proven new tail. A first
pre-turn compaction uses that same native head and the normal replacement
window owner. Once reserved, the new Original's frozen owner and prior own
exact pre-effect reentry through the ordinary retry gates. Every subsequent
request uses the ordinary Original/receipt lifecycle. Missing head, prefix,
owner or effect disposition requires reconciliation; source import never
repairs those facts or manufactures an earlier success.

A first resumed task may compact before recording its new user input.
Declared Responses/memento pre-turn compaction uses the new matching task
start and the latest current-thread settings saved before that start as
its cwd authority; an ancestor snapshot or request text is not a substitute.
The settings' model is not a selection rule: upstream can summarize with
the previous model when the current model or compaction compatibility hash
changes. The common purpose decoder accepts the source-defined automatic
reasons `context_limit`, `comp_hash_changed` and `model_downshift`.
Its source history uses the same ordered context-only projection. Core's
request-local final summary directive is the sole hidden current user
message; no historical user becomes an admitted execution. New user or
output records after the captured frontier cannot retroactively qualify
that initial compaction. The completed original, summary digest, replacement
window and following new user input use the existing compaction adoption
owner. Unavailable summary output does not authorize another dispatch.

Compaction adoption selects the preceding Original, excluding the exact
operation being resumed. A pending compaction does not require its own
not-yet-produced replacement; a pending operation after a completed
compaction still requires that preceding compaction's exact replacement
proof. Full frozen intent equality and the existing native phase gates
continue to own pre-effect resumption and positively rejected retries.

Every submitted historical user, assistant, tool, reasoning-summary and
developer item must join its saved source in order. They are transmitted
as an escaped, bounded array of the existing canonical item representation,
retaining role, source and available original IDs, in explicit quoted
developer context. Historical instructions and tool calls never become
active Native inputs. A current stock leading base developer item, either
outside the saved history or positively joined as current, retains its
instruction role; it cannot impersonate a historical developer item.
Only the separately proven new user/developer
tail is sent as current input. The existing prefix and original owner
then governs continuation, exact retry and restart. Unsupported submitted
content fails without lossy conversion.

Unused cohort grants and existing context imports retain their field
representation. The writer schema is 9, including before the first cutoff
or lineage import. The same semantic decoder reads valid version-3 through
version-8 state without changing it during a probe. Version-8 files may not
contain a cutoff, just as version-7 files may not contain lineage fragments.
An older writer cannot be the rollback reader for a version-9 writer, even
while the current file has only older facts: a future write may populate
the new fields. Actual
candidate/rollback `activation-check` probes compare writer capability as
well as decoding the same state. No new manager, proposed-state subprocess,
or separate import ledger is involved. An ephemeral title fork without saved
producer evidence remains unqualified; absence of a child row is not
authority to execute parent history or select a wire-only fallback.

`print-codex-profile` requires an admitted configured `--producer-route`
and its configured environment credential name. Output includes the route
and environment-header mapping, not the credential. A context-only grant
admits the profile route for its named threads without granting unrelated
fresh sessions. Installer integration and live profile migration are
separate qualification boundaries. Preserve exact known historical results
and established typed bindings; otherwise report unavailability.

The daemon route reads only the exact bound thread through the pinned
official owner, confirms thread/provider and canonical contained owned
rollout path, and records physical rollout identity plus bounded typed
causal evidence. A first task start alone proves nothing about prior effects.
The ordered wire batch must join positive user IDs, digests, turn and
provenance. Only positively new current-turn items are sent; a repeated
original is historical, changed or incomplete evidence is rejected. A
later recorded genuine item omitted from the wire snapshot cannot safely be
distinguished from a concurrent steer without a positive snapshot boundary:
reject the affected batch before effect. Exact supported same-turn A+B,
distinct turns, and positively linked compaction remain supported; pending
compaction fences subsequent effects.

Core owns the source index and any index maintenance. The Provider uses the
shared daemon client's narrow `CodexBinding::read_thread_metadata` operation:
it connects to the frozen route, verifies the reported home and exact
non-secret account observation on that connection, reads only the requested
`thread/read` with `includeTurns=false`, and closes the connection. No general
execution client escapes this method. It accepts a correctly identified
saved `notLoaded` thread with an absolute path and provider; active-effect
observations retain their existing loaded-thread requirement. The returned
path is still subject to the same physical containment, owned-file, source
identity and causal-frontier checks. A missing owner or unavailable exact
thread never selects another route, file scan or SQLite fallback.

A daemon can own saved local metadata while its model account is signed out.
Source binding preserves the actual `requiresOpenaiAuth=true, account=null`
observation without replacing it with an unauthenticated-provider claim.
An authenticated binding changing to signed out, or the reverse, remains a
binding mismatch. All connections use the same exact owner observation and
frozen-binding comparison. Core owns the effective thread provider's
credential policy: its default-provider `account/read` result is not a
second Wrapper authentication gate. Inconsistent account/user observations
are rejected before domain operations. An error after a submitted mutation
does not prove no effect or permit replay. Core's own legitimate index repair
is an owner operation, not a Provider read-only-filesystem guarantee.

Historical `sqlite_index` authority fields remain decodable and comparable
so old state can be inspected without rewriting its evidence. Current
configuration and direct source execution reject that route with
`producer_route_unsupported` before opening the index. There is no bundled
SQLite dependency or custom VFS in production. Actual Android qualification
found that the former `mode=ro` / `readonly_shm=1` reader could create a zero-byte
WAL for a clean database without sidecars. Removing the duplicate index owner
eliminates this path; a closed-WAL negative regression checks unchanged DB
identity/bytes/metadata, absent sidecars and zero Native effects.

- **Local authenticated `/control/*` plane (for Slice 6 `@TermuxChatGPT`):**
  Every `/control/*` endpoint requires constant-time `Authorization: Bearer`
  authentication against `<state_dir>/control.token` (`0600`):
  - `GET /control/status`, `GET /control/viewer`, `POST /control/viewer/open`,
    `POST /control/host/restart`
  - `GET /control/chats`, `GET /control/chats/{id}`, `POST /control/chats/{id}/rename`
  - `GET /control/projects`, `GET /control/projects/{id}`, `POST /control/projects`
    (optional `memory_scope`: `"unset"` or `"project_v2"` for project-only memory)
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
