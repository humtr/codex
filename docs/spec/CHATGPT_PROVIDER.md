# Linux ChatGPT AppHost Generations & Slim `chatgpt-provider`

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
Implemented in [host/chatgpt-desktop/manager.py](../../host/chatgpt-desktop/manager.py)
and [providers/chatgpt/src/main.rs](../../providers/chatgpt/src/main.rs).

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
  - Ephemeral runtime state & `0600` bearer token: `~/.local/state/codex/providers/chatgpt/`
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
  (`X-OpenAI-Attach-Auth: 1`) on `app://-` — waiting within the single call
  deadline (up to 8s) for cold-boot `appServices.httpFetch` hydration at the
  shared `appHostFetch` boundary with zero caller-side retry loops — (and
  same-origin `fetch("/backend-api/...")` on `https://`) for chat/project/status
  reads, and dynamically discovering the app's own internal `CompletionClient`
  (`startCompletionStream`, `cancelStream`, `stopCompletion`) via React Fiber
  `scope` and Rspack's standard `__webpack_require__` export for turn
  execution, streaming observation, and cancellation — completely independent of
  onboarding screens, tutorials, modals, or DOM layout. Never modifies app
  files, never reads or exposes cookies/auth tokens, never hardcodes chunk
  hashes or minified symbol names, and never synthesizes private reasoning.
- **Type 1 (`codex -p chatgpt`) surface:** Localhost-only
  `GET /v1/models` and `POST /v1/responses` (monotonic OpenAI Responses SSE or
  JSON) dispatching **one prompt-box-identical `POST /f/conversation` per user
  turn** with **zero `local_function_names` / `local_function_signatures`**.
  Host execution and multi-step tool loops are performed server-side inside
  that single `/f/conversation` turn through whatever ChatGPT-side
  connectors are actually available and needed by the user's request.
  They are optional capabilities, not dependencies of model admission. The retired client-side `local_function_names` /
  `pending_calls` implementation is archived for developer reference in
  [providers/chatgpt/archive/local-tools](../../providers/chatgpt/archive/local-tools/README.md),
  with no speculative execution-mode seam. The
  Provider also maintains a Codex-compatible catalog file at
  `<state_dir>/model-catalog.json` (`0600`, atomic; seeded from configured
  fallback models at startup and refreshed whenever `GET /v1/models`,
  `GET /control/status`, or eager startup receives live AppHost `/models`
  metadata) and emits `model_catalog_json = "<state_dir>/model-catalog.json"`
  in `print-codex-profile` so Codex `/model` displays ChatGPT models instead
  of default OpenAI slugs. The visible catalog excludes Codex-only `*-wm` /
  `*-codex` / `hidden`-tagged slugs, collapses `-instant` / `-thinking` /
  `-t-mini` variants into a single latest-first entry per model family with
  selectable reasoning efforts derived from the account's native `/models`
  picker capabilities (`supported_efforts` / `default_effort`, falling back to
  the standard effort list only when picker version metadata is absent) and
  `"supports_reasoning_summary_parameter": true`,
  and routes `/v1/responses` dispatches to the
  corresponding ChatGPT variant slug according to the requested reasoning
  effort.
- **Single-adapter lifecycle and live streaming output:** Both
  `/v1/responses` formats and the authenticated control plane use the same
  remote execution/observation contract. ChatGPT owns the remote outcome and
  conversation head; official Codex owns local history. The Provider is a
  narrow adapter: Page Driver normalizes native events and owner outcomes,
  LaneMailbox transports them, TurnAssembly owns canonical public output,
  ResponsesEncoder serializes native frames, and Presentation only projects
  visible content. Reuse that flow for the control result; no competing
  reducer, execution controller, or durable transcript ledger.

  - **Remote execution vs. attachment:** Distinguish proven pre-dispatch
    rejection, active execution, confirmed completion, confirmed stop/failure,
    and an unresolved outcome after possible dispatch. Cancellation intent and
    local transport/publication state do not determine remote outcome.
    Use one typed owner outcome across send/observe/stop (`rejected`,
    `in_progress`, `settled`, `stopped`, `failed`, `unknown`). The installed
    native completion reason `done` is authoritative for ordinary admitted,
    identity-matching execution. The design assumes a properly scoped,
    ordered and consistent normal Native stream; this is not an empirical
    guarantee about all renderer versions. No final text or display status
    is required for normal settlement. `eof`, `aborted`, unknown reasons,
    transport errors, partial items, or UI labels alone never prove terminal
    completion. A qualified explicit final `client_stopped` marker proves
    stop; an unresolved native error, ambiguous stop or actual authoritative
    contradiction remains unknown. A nonterminal tool/item error need not
    prevent normal completion. Preserve actual typed policy/refusal errors,
    not a synthesized successful outcome. Public refusal text remains output.
    Both `onDecodedEvent` and `onUpdate` feed one source-ID public normalizer;
    suppress paired delivery of the same update object. Exclude submitted
    input/parent echoes and private/client-only/feedback/skip material. Skip
    malformed individual items, not the entire admitted operation. Conflicting
    authoritative conversation identities, submitted-input identity conflicts
    and an affirmative foreign public user fence the live lane; optional
    parent hints alone are not authoritative scope. Already emitted public
    bytes cannot be retrospectively erased. An indistinguishable mixed
    same-chat callback outside the premise cannot be proven local by this
    adapter. No live graph reproof or healthy completion REST reads.
    For unresolved operations, retain strict selected-graph terminal proof
    (`selectedBranch` / `originalSegment`), exact admitted user/parent and
    original-segment boundaries. A committed terminal operation with no
    known head resolves the existing selected structural origin without
    re-proving display completeness; ambiguous active head, sibling, wrong
    anchor, foreign identity and unproved later turns still fence continuation.
    The 1 MiB joined UTF-8 answer bound remains a delivery limit. `assistant_text`
    joins available final-answer sources, never partial/progress-only items;
    `output_unavailable` denotes absence of usable final text, not native
    failure.
    Fresh observations replace the whole error projection (`code`, `detail`,
    `native_error_code`, `retry_after`) without inheriting stale local causes.
    Local-only observation and ordinary active-lane lookup return the tracked
    snapshot without REST reads. A non-local lane observation that supplies
    the admitted account, project, parent and user anchor can reconcile the
    operation while its native callback is outstanding. Plain Control may
    omit the user anchor when its lane-derived UUID matches admission.
    Recovery uses the same pinned status and selected graph after observation loss.
    Chat-level streaming status can corroborate a tracked active lane. By
    itself it cannot identify a lost or untracked operation. An inconclusive
    read leaves the original waiter and admission fence in place. A qualified
    terminal result resolves any pending original waiter. While the original
    evaluation awaits its native handle or a deferred scoped stop reply, an
    unresolved observation remains visible and the wait continues within the
    existing CDP deadline. Later callbacks cannot change a qualified terminal
    state. Responses uses its existing pending-row
    settlement for the original waiter after delivery detaches and for explicit
    recovery after CDP observation ends.
    Reuse the AppHost's original-stream recovery; no Provider resend, and no
    routine backend polling to mirror app display.
    Observation of chat readiness is distinct from settlement of an identified
    request. Bind settlement to account, chat, submitted user/parent, and
    original lane/operation; the actual graph head is not the last visible
    assistant message. Never use a previous turn or an interim report as the
    requested outcome. Unknown/conflicting status cannot authorize a
    successor, new chat, or replay.
  - **Cancellation boundary:** An explicit stop must identify the original
    lane or uniquely owned active chat; only explicit `all=true` may stop all.
    Never select a recent turn implicitly. HTTP Responses SSE has no distinct
    native interrupt signal in the qualified client: Escape/SIGINT and peer
    exit can all close the same stream. Preserve native cancel usability by
    treating actual downstream peer closure during an unresolved active SSE
    operation as a scoped stop *request* under this transport convention,
    not proof of user intent or stop success. This convention may also stop
    a turn on transport loss; do not promise otherwise. A local display
    error, write/backpressure deadline, inactivity limit or internal observer
    failure is not that request. Detach/fail the local delivery as necessary,
    retain the original operation and reconcile its outcome. Do not stop a
    proven settled operation. Pending/rejected stop must not silence later
    authoritative events; observe the same original operation until terminal
    proof or an explicit unresolved result. Native stop acknowledgement is
    not terminal proof; local stream disposal is not a remote stop.
    If a scoped stop waits for the native handle or conversation ID,
    deliver the retained intent once those identities are available. No
    fabricated stop receipt.
  - **Public progress:** Both `onDecodedEvent` and `onUpdate` contribute
    recognized observations through one identity/revision-based normalization
    boundary; a usage-only or unknown callback must not disable other input.
    Preserve source order and independent equal-text messages/calls. Emit
    eligible public commentary (`phase: "commentary"`), explicitly
    user-public reasoning summaries/titles (native `summary_text`) and
    observed tool request/result status while generation continues. A tool
    label alone is not identity or evidence of execution/success; distinguish
    observed request, completion, failure and unknown outcome. Never issue a
    local function call for an already-remote tool. Exclude private/hidden
    reasoning, raw analysis, user echo and raw tool payloads; absence of a
    hidden flag is not affirmative public authorization. Public recap/time
    labels are progress only. Keep history reads focused on visible
    user/assistant messages. Public native connector envelopes can carry a
    connector payload marker on the request and plugin/resource markers on
    the result. Use the generic `MCP tool` label when the envelope supplies
    no public name.
  - **Ordered, bounded transport:** LaneMailbox preserves meaningful event
    order and terminal/committed observations; coalesce only adjacent
    superseded snapshots within safe boundaries, composing the Page Driver's
    explicit keep/tail order operation, with bounded memory and backpressure
    isolated per lane. TurnAssembly reflects that order once. Bounded answer
    and partial-answer events admit up to 1 MiB raw UTF-8 under the existing
    8 MiB binding-payload and 16 MiB frame limits. Answer events require
    the existing bounded ASCII lane and answer-source envelope. Other
    binding categories retain the 512 KiB envelope limit. Invalid envelopes
    have no routed effect. Native SSE output uses sequential compatible items;
    publish public progress promptly without blocking behind an indefinitely
    open item or mutable final candidate. Use native same-item consolidation
    only where verified, not unsupported concurrent item interleaving.
    Track progress by source item ID through assembly and encoding. Preserve
    independent equal-text commentary and any matching text in the final
    answer. Revisions are source changes, not new executions. The encoder's
    emission bookkeeping is not a second semantic reducer. Native transcript
    and Ctrl+T supply local work history; no extra transcript store.
  - **Live streaming and final output:** Ordinary visible output streams
    through one sequential Responses encoder. Actual commentary uses
    `commentary`. Both unfinished answer kinds omit phase at item-added;
    qualified closure assigns `partial_answer` or `final_answer` on the same
    item when its rendered prefix is append-compatible. A genuinely emitted
    interruption, withdrawal, nonprefix revision or incompatible authoritative
    phase closes the active part; an unknown answer closed before qualification
    becomes partial. Closed items are immutable. The encoder compares later
    snapshots with the last actually represented part of that source, not raw
    text or a global history. A real revision or later qualified final may
    repeat a visible prefix; no fabricated correction or aggregate is added.
    Uncommitted same-source, same-text answer snapshots do not downgrade a
    committed Native projection.
    Preserve independently equal-text source items and meaningful observation
    order; drain actual observations before the one ordered settled snapshot,
    without synthetic terminal events. Live exact-answer upserts are suppressed;
    an overbound live answer withdraws its obsolete local projection without
    changing Native execution. JSON and Control may omit
    superseded un-emitted drafts. The binding records the actual delivered
    sequence and phases. Ordinary settled empty/partial-only output completes
    with `end_turn: true`; missing required exact text is a delivery error
    (`chatgpt_output_unavailable`), independent of execution. Bound raw final
    content to 1 MiB UTF-8. The official 0.174 exec `-o` consumer can select
    trailing commentary as the last agent message; do not reorder or invent
    native output to override that consumer behavior.
    Utility, explicit compaction, and structured/JSON output bypass display
    projection and buffer until settlement; no additional schema-enforcement
    claim. SSE and JSON share settlement and commit. Persist verified remote
    binding before final publication, without asserting that Core has consumed
    that publication. Reconcile the actual native prefix after uncertain
    delivery; preserve the submitted input digest and remote head even when
    local output is unavailable.
  - **Native-first presentation (isolated & do-no-harm):** `presentation.rs` is
    a pure, panic-isolated, bounded, context-aware projection for visible
    commentary/final text. The source parser distinguishes literal Markdown
    and code, layout separators, and interpolated values. Display frames
    establish source layout indentation before classifying relative code.
    A fence ends at its matching closer or at the end of its Markdown
    container. Render inline text and interpolation in the same run. Remove layout indentation and excess layout blank lines
    while preserving literal code, ordinary Markdown, unknown non-display
    markup, data, labels, values, units, links and order. Remove unsafe terminal controls
    at the display boundary. Render badges as bold labels with any supported
    status symbol (for example, `**✓ 정상**`). Each streamed projection is a
    prefix of the settled projection at UTF-8 scalar boundaries. After a
    panic retain the stable projection. Settled recovery uses the source
    parser's literal and display spans with evaluation disabled, omitting
    recognized tags, directives, and interpolations. Normal rendering and
    recovery both omit citation and follow-up elements with their children.
    Projection panics, projected prefix drift and display bounds cannot fail
    the stream or determine remote binding settlement. Empty projected items are omitted from delivery
    and from the recorded Core prefix. That prefix includes any draft
    closed and delivered as commentary. Recognized
    and future unknown display elements follow a **do-no-harm** rule: pass
    through rendered children cleanly without injecting English bracketed
    placeholder noise (`[Presentation unavailable]`, `[Unavailable: ...]`,
    `[Memory reference unavailable]`, `[icon: ...]`, `[visual geometry unavailable]`,
    `[... unavailable]`) into user prose; failure is construct-local, never
    exposes display syntax or swallows unrelated following prose. Deterministic
    local literal-array iteration (index/empty branches), safe expression
    evaluation (including `.toFixed(n)`, `.toLocaleString()`, bounded `Math.*`,
    template strings, comparisons, ternary, and arithmetic) uses one bounded
    tokenizer and precedence parser. Operators work with or without whitespace.
    Unsupported runtime references contribute empty text. Expression expansion
    and projected output are bounded to 1 MiB. Charge generated values as
    they are produced and append only complete UTF-8 scalars. No arbitrary code, callbacks, network, tool
    invocation or UI effects. No second renderer or modification of official
    client files. Raw remote history is unchanged; projection failure is not
    remote failure.
  - **Delivery and recovery:** Retain the existing atomic per-session
    `PendingSend` and binding ownership under one existing session lease.
    Before possible dispatch persist the original lane, user anchor and
    input digest; refine the actual resolved account/project/chat/parent
    identity when known in that same record. Retain the pre-invocation intent; refine that row at the
    qualified native awaited first-dispatch boundary before a single
    exact-generation/lane acknowledgement. No initial fetch before the
    required durable acknowledgement on a qualified native path; missing
    or violated hooks leave effects unresolved, never authorize replay.
    A native stream handle is not admission. Control's progress wait begins
    after the actual ACK or an outcome, within the existing CDP deadline.
    Account status and native dispatch use the same verified account
    resolver. A display user ID or an ambiguous membership cannot supply a pin.
    Read the AppHost's authenticated native account identity when available,
    without caching its value. An existing canonical pin is passed unchanged
    to the native request guard, including prepare and completion; a separate
    verification REST read of the same pin is not required. If native identity
    is absent, resolve an unbound account from authenticated evidence, never
    replace a supplied pin. Fallback membership must be structurally valid;
    only the typed native account-mismatch guard excludes a queried candidate.
    Backend errors and missing or inconsistent identity are not negative proof.
    Status separates authentication from canonical identity and preserves
    resolution errors and Retry-After. Account-only status uses native identity when
    available (local authentication evidence, not a backend readiness probe);
    model-catalog discovery does not read remote account display metadata.
    Full status retains explicitly requested remote account/catalog metadata.
    A failed or malformed catalog read reports `backend_error` and any
    Retry-After without changing independently observed authentication or UI
    readiness. Only a successful, valid inventory can refresh the persisted
    catalog or authorize picker-dependent selection; failure retains the
    existing `/v1/models` configured fallback.
    Identical scoped model/graph reads may share an in-flight result, never
    a settled cache; project name absence must be read after its name lock.
    Account REST reads count as remote calls and honor shared Retry-After.
    A lost ACK reply preserves observation of that original operation,
    not another ACK or send. Explicit ACK refusal is not a lost reply;
    contradictory execution results cannot settle through that exchange.
    Clear the matching intent on proven failure before native invocation
    or an exact native rejection qualified by the original gate exchange.
    A durable gate identity may be cleared in that exchange if its initial
    ACK was never granted; a later rejected snapshot alone cannot undo
    possible admission. A validated visited gate proves nonexecution when
    canceled before any ACK attempt. On shutdown or native result, close
    identity ingress and drain all accepted events before returning; never
    ACK after the selected end. A drained validated unacknowledged gate
    proves nonexecution even if native evaluation failed first. Absence
    of a gate observation after invocation
    does not qualify an unverified native hook. Uncertain execution retains
    its intent. No second prepared-operation store. Control callers retain their own
    existing receipt/dispatch intent, not another Provider ledger. Existing
    `bindings/<sha256(key)>.json` storage (0600, bounded 16 KiB/row,
    256 rows/1 MiB total, process-lifetime `response_threads.lock`) is the
    sole durable Provider continuation authority. The same row-write
    boundary enforces committed and pending chat/Core uniqueness; no
    separate chat lease or reservation namespace. Preserve protected
    bindings, including attached one-shot rows, and proven
    pre-dispatch-only clearing. Durably remove a disposable row before
    inserting at capacity; refuse an oversized or conflicting stored set
    instead of silently omitting a protected binding. Reflect completed
    file replacement/removal in the row map, but fence that key after a
    directory fsync failure; an identical write cannot bypass that failure.
    Reconcile original identity/outcome on detach, loss, restart or error,
    including exact remote graph evidence when available. Refine a consistent
    newly observed identity in the same pending row even before terminal
    evidence arrives, and preserve observation errors and Retry-After.
    Persist confirmed settlement and output availability before final delivery; if identity
    or outcome remains unproved, retain pending and return
    `response_pending_unknown` instead of redispatching. No speculative
    migration of retired experimental state or duplicate execution journal.
    A proven terminal operation may lack an authoritative head: preserve its
    original anchor and resolve the head in the existing next-continuation
    graph read, never substitute a visible answer ID. Prefer the recorded
    authoritative head whenever known; original-anchor recovery is only
    its unresolved alternative. Validate the bounded selected ancestry
    through its root, rejecting cycles and intervening completed or
    intervening execution between the original parent and user anchor.
    Only submitted user/developer messages may appear in that input span.
    Preserve the admitted parent ID. Only a turn admitted without a chat ID
    may use the selected graph's structural root if its client-created parent
    is absent from the graph. Responses retains that admission fact in the
    existing binding for cold recovery and subsequent continuation.
    Both continuations use the same later-turn proof and sync. The first
    continuation after a compaction handoff requires a genuine user message
    beyond the exact saved replacement prefix. A machine abort alone does
    not qualify. Local output failure must not strand a
    proven completed remote operation. Commit before output and release
    the session lease before final HTTP delivery, not as proof of client
    consumption; reconcile the actual native transcript without
    sending prior assistant history as new input.
  - The stream emits 12-second SSE keepalives as sequenced same-response
    `response.in_progress` events, which the native Codex SSE parser receives
    for its idle timer. It has a configurable upstream
    inactivity limit (`[server] sse_idle_secs`, default 660s, range
    `30..=7200`) and two-hour total delivery limit. Keepalive is not upstream
    activity; local bounds do not prove remote termination. Completed
    Responses carry explicitly reported usage or an identified estimate
    (logical UTF-8 input/instructions/output JSON bytes divided by four,
    rounded up). This estimates local transport usage. The catalog
    omits context and auto-compaction limits it cannot measure, including
    at persisted catalog startup. Automatic compaction requests fail
    before native dispatch.
  - The loopback Responses body limit is 8 MiB. The independent
    summarizer's own input and output limits still apply. A downstream
    message-length error cannot authorize fresh chat creation. Clear pending
    only on proven nonexecution at the common admission boundary.
  - **Shared transport admission and minimal network traffic:** Minimize remote
    REST traffic on ordinary turns. Prefer live in-memory AppHost state
    (authenticated native account atoms and already-hydrated native picker/model
    or project state where cleanly readable without mutating app files) over
    redundant REST reads, falling back to account-scoped REST only when native
    state is unavailable or fresh server proof is required. Continuing turns
    that preserve the bound model family and lane (including explicit
    reasoning-effort updates within that lane) must not issue per-turn
    `/models` REST reads; fallback account-membership discovery must run
    sequentially under the shared read budget rather than issuing unthrottled
    parallel `/me` bursts.
    One existing transport gate owns
    bounded read/send admission and server `429`/`Retry-After` deadlines
    (60s default cooldown on actual 429 if absent or invalid); callers
    propagate real errors and never replay uncertain effects. One reserved pacing opportunity per
    budget prevents competing waiters from spending the same refill; a
    cancelled or cooldown-blocked waiter spends no token. Honor Retry-After
    on backend errors. The shared response owner distinguishes HTTP success
    from semantic success: a nonnull JSON error is failure, not account,
    catalog, project or graph evidence. Preserve the original bounded error
    and Retry-After, including structurally invalid account, project and graph
    evidence. Only delay-seconds or a valid HTTP-date can supply a server
    deadline; malformed headers on non-429 errors do not arm a cooldown.
    Apply relative deadlines at receipt time, never to valid success, valid
    local identity mismatches or an unrelated earlier response. Validate the
    selected graph head before classifying local head/project mismatches or
    reporting readiness: an opaque selected key must name an own, nonnull
    object node in a non-array object mapping. An own valid root may have
    a null message.
    An HTTP-success error after possible project creation remains creation
    unknown. Reuse only identical
    account-scoped in-flight graph and catalog reads. Read current native
    account identity without retaining its value; `/stop_conversation` remains
    exempt from read/send budgets while `/me` honors shared `Retry-After` and
    fallback probing stays budget-governed. Do not add another quota controller
    or generic cache.
  - Account, project, remote head presence (`remote_head_unavailable`), remote
    generation activity (`generation_already_active` when `current_node` is
    `in_progress`), and conversation-graph ancestry (`current_node -> parent`
    reaching the recorded head) are verified before continuing a stored
    conversation; unreachable branches or conversation GET failures fail closed
    with `executed: false`.
    An incompatible Codex input prefix without `previous_response_id` fails
    closed (`409 native_context_mismatch`). Manual compaction summarizes
    the Core input through an explicitly configured independent OpenAI Codex
    profile, with no old ChatGPT generation. The Provider's trusted
    `PostCompact` hook reads that Core turn's saved summary and replacement
    prefix, then submits only the summary to a fresh ChatGPT chat. The
    existing binding and its pending lane own dispatch, duplicate
    suppression and original-effect recovery. Persist the new binding
    only at verified settlement. Retain the latest handoff window and
    operation identity in that same row for duplicate suppression. A failed
    or stopped handoff records a terminal receipt with a null destination in
    schema 4 and preserves the original binding. Release 91 interprets an
    empty string as a successful destination and is below the required
    binding reader level. The [supervisor](SUPERVISION.md) rejects generation
    transitions to a lower reader level, even when the service is idle.
    Missing proof never creates a replacement
    chat. Unknown `reasoning.effort` values — and contradictory thinking
    efforts supplied with an explicit `-instant` model — are rejected before
    dispatch (`400 invalid_reasoning_effort`, `executed: false`).
- **Native Turn Execution & Context (`turn.rs` + `session.rs`):**
  All `/v1/responses` user turns dispatch as a single native ChatGPT
  `CompletionClient.startCompletionStream` request (identical to typing in the
  regular ChatGPT prompt box, preserving `Worked for Ns >` and expand/collapse
  in the ChatGPT App UI):
  - User content, `agent_message` items, and authorized `developer` context
    remain distinct. Unsupported content types (such as `input_image`) fail
    closed with HTTP 400 `native_content_unsupported`.
  - Supported Codex `developer` messages travel as hidden AppHost `developer`
    messages in input order. Codex's automatic machine-generated `role: "user"`
    preambles (`# AGENTS.md instructions`, `<environment_context>`,
    `<collaboration_mode>`, `<turn_aborted>`, `<subagent_notification>`) remain
    `author.role = "user"` (zero privilege escalation) and are marked
    `is_visually_hidden_from_conversation: true` so ChatGPT reads them while
    showing only genuine human prompts in the conversation UI.
  - Request-level `instructions` travel on user turns as a trailing hidden
    `developer` message with `exclude_after_next_user_message: true` so they
    apply to the turn and expire on the next user message. When
    `[mcp] bridge_guidance = true` (default), supply the workspace path when
    known, refer to tools actually available in ChatGPT, and tell the model
    to avoid targeting its currently generating chat. Include preferred
    connector names only when configured. Provider does not choose an
    orchestration workflow. Connector management/discovery,
    tunnel enumeration and tool-schema queries are not prerequisites for
    ordinary model execution; ChatGPT owns actual connector capabilities.
    Do not reintroduce retired local CLI function tools.
  - Per-`chat_id` single-flight in `page_driver.js` prevents self-chat and
    cyclic re-entry (`generation_already_active`, returning a clear recovery
    error to the MCP call without interrupting the active turn) while allowing
    independent sibling lanes up to `MAX_CONCURRENT_GENERATING`. Native
    `codex app-server` (`TermuxCodex`) runs on `~/.codex/config.toml` rather
    than `~/.codex/chatgpt.config.toml`, keeping the daemon leaf physically
    separate from the `:4319` Provider loop.
  - Use the lifecycle and recovery contract for all entrypoints. Local Core
    history changes reach a fresh chat only through explicit manual handoff.
  - **Background utility isolation:** Codex background utility sub-sessions
    (canonical `client_metadata["x-codex-turn-metadata"]` or its supported HTTP
    projection when canonical metadata is absent; finite typed title, memory
    and Guardian producers) bypass the session lease. Conflicting or malformed
    producer metadata is rejected; untagged prompt signatures remain ordinary.
    Utilities consume full supplied text context, preserving original user and
    developer parts and order. Historical assistant text is quoted as inert
    hidden user data, not native assistant authorship or authorization. A
    genuine current user request is required. Non-null utility
    `previous_response_id`, unsupported execution evidence and media are
    rejected; ordinary continuation is unchanged. Local tool declarations
    do not enable tool execution. Full Guardian/phase2 memory execution is
    not implied by this representable-text contract.
    Utilities omit MCP bridge guidance, route to
    `-instant` with no reasoning effort, and default to ChatGPT temporary chats
    (`history_and_training_disabled: true`, `is_do_not_remember: true`) so zero
    permanent sidebar chats or per-session `bindings/` rows are created.
    Operators may optionally configure `history.utility_project_id` or
    `history.utility_project_name` (auto-created with
    `memory_scope: "project_v2"` for project-only memory isolation).
  - **Account, project and selection authority:** Provider owns account-scoped
    project ID/name resolution and creation once, shared by Responses,
    control and API consumers. Continuing chats retain verified bound identity.
    Fresh chats prefer explicit `turn_metadata.project_id` /
    `history.project_id` / `history.project_name`, then the cwd-derived
    name (`/tmp`, `$PREFIX/tmp`, `$HOME`, `/` collapse to `Codex`) when
    `history.auto_project = true`. Name lookup creates only on verified
    absence; explicit Control creation is unconditional but serialized by
    the same name lock. Complete `next_cursor` pagination (at most eight
    pages; native sidebar limit at most 50) under the original account pin
    before selecting a unique exact-case match or unique case-insensitive
    fallback. Fail closed on ambiguity, truncation, invalid pages, changed
    account, inconsistent project identities or backend errors, preserving
    error and Retry-After. Listed and created project IDs follow the same
    validity rules as explicit Control IDs. Creation accepts an omitted
    returned name with a valid new identity, but an explicit returned name
    must match the trimmed request. A name lookup must not accept an
    already-listed unrelated ID as the result of creation. A pin is the
    canonical native account ID, never the `default` alias or the display user
    ID. Membership discovery resolves missing identity and preserves caller pins.
    After host attachment each project operation has a 30-second budget.
    Driver sends its absolute expiration on the host clock. The page derives
    a monotonic deadline from it and checks expiration before token debit,
    dispatch and result acceptance. Queueing, pipe writes, renderer scheduling,
    account resolution, shared pacing, AppHost hydration, fetch and body reads
    spend the same budget. CDP uses a monotonic deadline with two seconds
    reserved for the structured reply. A command that expires before its first
    pipe byte reports `cdp_queue_timeout`. A broken writer before the first byte
    reports `cdp_queue_closed`. Expiry after a write begins reports
    `cdp_read_timeout` if there is no reply. An intact shared pipe stays open
    on request expiry. A broken transport or potentially partial frame
    fails the pipe.
    In-page expiry reports `project_deadline_exceeded` in the account,
    listing, read, pre-create, or create phase. Cancellation releases a shared
    pacing reservation. Each fetch owns its HTTP status and Retry-After
    evidence from header receipt through body consumption. Pre-POST expiration
    establishes rejection. Loss of a reply after possible creation or a
    contradictory creation identity leaves the outcome unknown.
    Before a POST, automatic routing durably records the account/name intent
    and the pre-create IDs in the binding store. Under the original account
    pin and name lock it observes uncertain creation with a fresh, complete
    listing. It may use a unique matching ID absent from the pre-create
    listing. Negative or inconclusive observations leave the intent unresolved
    across restart and fence subsequent automatic POSTs. Reader capability
    level 3 uses only the canonical unnumbered `chatgpt-provider-binding`
    row and preserves these intents. Both reads and locked writes use the same
    required identity and key/hash/ownership validation. Missing, foreign or
    ambiguous envelope fields refuse. The supervisor's monotonic reader-level
    fence excludes incompatible readers. Frozen `control-user-v1:` hash-domain bytes are
    retained exactly to preserve pending and previously observed remote
    retry identity, not as a versioned selectable contract. Resolve with
    a later listing or specify a project ID explicitly. Explicit Control
    creation reports uncertainty for caller reconciliation.
    Preserve explicit native model/effort and Auto. A genuinely omitted
    continuation uses the selected native graph, while a genuinely omitted
    fresh chat selects from the live account-scoped picker versions and
    eligible reasoning presets, in native version/preset order. Continuing turns
    that preserve the graph-proven native variant family and lane (including
    explicit recognized `reasoning_effort` updates within that lane) reuse that
    native variant and forward the normalized effort directly to the native
    owner without an extra `/models` read, preserving any native refusal
    without replay. Resolve a
    virtual Core family against the same live picker for fresh chats, lane
    switches (`zero`↔`thinking`), or unresolved graph lanes, including omitted
    effort; an explicit family effort on a picker-resolved dispatch must be
    supported by the native model/lane/effort selection, not an unavailable
    preset. Omitted effort
    may use an eligible preset (including native omission), not an
    unavailable model default. Unknown selection fails closed rather than
    guessing version order. Catalog display metadata is not dispatch authority.
    Wire selected model/effort is distinct from observed graph evidence and
    neither establishes unobserved engine details. Background utilities keep
    their separately contracted eligible instant-only policy; Auto is not
    an instant substitute.
- **Local authenticated `/control/*` plane (for Slice 6 `@TermuxChatGPT`):**
  Every `/control/*` endpoint requires constant-time `Authorization: Bearer`
  authentication against `<state_dir>/control.token` (`0600`):
  - `GET /control/status`, `GET /control/viewer`, `POST /control/viewer/open`,
    `POST /control/host/restart`
  - `GET /control/chats`, `GET /control/chats/{id}` (includes live `binding`
    summary: `account`, `project`, `current_node`, `core`, `pending_lane`),
    `PUT /control/chats/{id}/binding` (atomic write-once Core thread UUID
    binding under a single lock hold; idempotent for the same UUID or HTTP 409
    on conflict/precondition mismatch), `POST /control/chats/{id}/rename`
  - `GET /control/projects`, `GET /control/projects/{id}`, `POST /control/projects`
    (optional `memory_scope`: `"unset"` or `"project_v2"` for project-only memory).
    Project operations accept `expected_account_id`; listing returns the
    verified `account_id`, required with subsequent nonempty cursors.
  - `POST /control/send`, `POST /control/observe`, `POST /control/stop`
    use the lifecycle/identity contract above. Only proven pre-dispatch
    rejections report `executed: false`. A chat-only readiness observation
    is ready/busy/unknown, not an operation result. Exact lane observation
    preserves original identity and outcome; local-only lookup of an
    untracked lane returns `not_found`, not a previous answer. Cold graph
    recovery through Control uses the lane-derived user UUID of plain
    Control dispatch; a contradictory supplied anchor is refused before
    remote graph access. An existing live lane uses its original admission
    record. Internal Core Responses and compaction recovery use their own
    recorded admission identities, not the Control UUID rule.
    Stop requires an exact target or explicit all. Retain independent
    multi-lane execution (up to 8) and per-chat collision guard. Distinguish
    a locally in-progress lane (`generation_already_active`) from an
    unresolved original lane (`response_pending_unknown`); both reject a
    new admission without executing it.
  - `GET /control/connectors`, `POST /control/connectors`,
    `POST /control/connectors/{id}/refresh` (programmatic zero-DOM custom MCP
    tunnel connector discovery, creation, noauth linking, action refresh,
    in-app query cache invalidation, and `/ecosystem/call_mcp` schema-agreement
    verification over native `connect-app-host` `services.httpFetch`)
- **Zero Wrapper coupling:** Runs as an independent workspace and binary;
  `crates/wrapper` and root `Cargo.lock` have zero compile-time or runtime
  dependency on `chatgpt-provider`.
