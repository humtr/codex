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
- **Type 1 (`codex -p chatgpt`) surface (MCP Single-Turn):** Localhost-only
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
  selectable reasoning efforts and `"supports_reasoning_summary_parameter": true`,
  and routes `/v1/responses` dispatches to the
  corresponding ChatGPT variant slug according to the requested reasoning
  effort.
- **Single-adapter lifecycle and progress-first output:** Both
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
    Use one typed owner outcome across send/observe/stop, distinguishing
    rejected, in-progress, settled, stopped, failed and unknown. The installed
    native completion reason `done` supplies exact-stream end evidence;
    `eof`/`aborted` or an unrecognized reason alone does not. Require consistent
    original identity and positive terminal evidence, not a callback name.
    Use one ordered completion-evidence predicate for live and recovered
    outcomes. Track bounded metadata by message ID in the original lane;
    changed completion evidence takes its latest position, unchanged
    repeated evidence cannot reorder it, and distinct unresolved evidence
    cannot be overwritten. Reject visible evidence after a terminal and
    contradictory terminals. Exact native done may supply the end evidence;
    a recovered graph requires an explicit terminal. Both callbacks
    contribute, suppressing only duplicate delivery of the same update object.
    Unknown results preserve actual errors and Retry-After without
    fabricating admission identity. No separate terminal notification or
    stored outcome is needed to duplicate that evidence.
    Reuse the AppHost's original-stream recovery; no Provider resend.
    Message completion, partial completion, an interim
    report, recap, `Worked`/`Stopped thinking`, an inactive conversation stream,
    missing events or a generic transport error alone is not terminal evidence.
    `onError` is an execution failure only when the owner proves it; otherwise
    retain uncertainty. No routine backend polling to mirror app display.
    Observation of chat readiness is distinct from settlement of an identified
    request. Bind settlement to account, chat, submitted user/parent and
    original lane/operation; the actual graph head is not the last visible
    assistant message. Never use a previous turn or an interim report as the
    requested outcome. Preserve a proven remote completion even when its
    final output is unavailable. Unknown/conflicting status cannot authorize
    a successor, new chat, or replay.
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
    user/assistant messages.
  - **Ordered, bounded transport:** LaneMailbox preserves meaningful event
    order and terminal/committed observations; coalesce only superseded
    mutable snapshots within safe boundaries, with bounded memory and
    backpressure isolated per lane. TurnAssembly reduces normalized
    source items once. Native SSE output uses sequential compatible items;
    publish public progress promptly without blocking behind an indefinitely
    open item or mutable final candidate. Use native same-item consolidation
    only where verified, not unsupported concurrent item interleaving.
    Revisions are source changes, not new executions; never deduplicate by
    string equality or discard revised authoritative content. The encoder's
    emission bookkeeping is not a second semantic reducer. Native transcript
    and Ctrl+T supply local work history; no extra transcript store.
  - **Final output:** Buffer mutable final candidates; at genuine remote
    completion emit the authoritative final answer once, after public
    progress. Preserve exact content and ordering of confirmed final parts;
    no provisional final completion, forced correction notice, substring
    stripping, or summary-as-answer fallback. A completed turn without a
    publishable final answer reports `chatgpt_output_unavailable`. Bound raw
    final content to 1 MiB UTF-8 and retain explicit output-unavailable
    outcomes rather than invent text. Utility, explicit compaction and
    structured/JSON output bypass display projection and remain exact;
    no additional schema-enforcement claim. SSE and JSON share settlement
    and commit. Persist verified remote binding before final publication,
    without asserting that Core has consumed that publication. Reconcile the
    actual native prefix after uncertain delivery; preserve the submitted
    input digest and remote head even when local output is unavailable.
  - **Native-first presentation:** `presentation.rs` is a pure, bounded,
    context-aware projection for visible commentary/final text. Preserve
    ordinary Markdown, code, intentional literals, unknown non-display
    markup, data, labels, values, units, links and order; remove unsafe
    terminal controls at the display boundary. Use verified native Codex
    tables, lists, math, diagrams and other supported formats rather than
    recreate their renderer. Recognized display constructs use readable
    static fallback for malformed, unsupported or unresolved components;
    failure is construct-local, never exposes display syntax or swallows
    unrelated following prose. Deterministic local literal-array iteration
    (index/empty branches), supported reference evaluation and safe-integer
    grouping are bounded (including 1 MiB evaluated payload and iteration
    work). No arbitrary code, callbacks, network, tool invocation or UI
    effects. No second renderer or modification of official client files.
    Raw remote history is unchanged; projection failure is not remote failure.
  - **Delivery and recovery:** Retain the existing atomic per-session
    `PendingSend` and binding ownership under one existing session lease.
    Before possible dispatch persist the original lane, user anchor and
    input digest; refine the actual resolved account/project/chat/parent
    identity when known in that same record. Retain the pre-invocation intent; refine that row at the
    qualified native awaited first-dispatch boundary before a single
    exact-generation/lane acknowledgement. No initial fetch before the
    required durable acknowledgement on a qualified native path; missing
    or violated hooks leave effects unresolved, never authorize replay.
    Account status and native dispatch use the same verified account
    resolver. A display user ID or an ambiguous membership cannot supply a pin.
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
    Both continuations use the same later-turn proof and sync. The first
    continuation after a compaction handoff requires a genuine user message
    beyond the exact saved replacement prefix. A machine abort alone does
    not qualify. Local output failure must not strand a
    proven completed remote operation. Commit before output and release
    the session lease before final HTTP delivery, not as proof of client
    consumption; reconcile the actual native transcript without
    sending prior assistant history as new input.
  - The stream emits 12-second SSE keepalives, configurable upstream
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
  - **Shared transport admission:** One existing transport gate owns
    bounded read/send admission and server `429`/`Retry-After` deadlines
    (60s default cooldown if omitted); callers propagate real errors and
    never replay uncertain effects. Eliminate nonessential calls before
    adjusting pacing. Scope account/model freshness and reuse to their
    verified source/identity. Health/status must not amplify backend
    traffic. Do not add another quota controller or generic cache.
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
- **Single-Turn MCP Execution & Context Bridge (`turn.rs` + `session.rs`):**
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
    `[mcp] bridge_guidance = true` (default), supply concise workspace and
    configured or illustrative connector guidance without claiming that
    any connector is attached. Provider does not choose an orchestration
    workflow. Connector management/discovery,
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
    (canonical `client_metadata["x-codex-turn-metadata"]`, its supported HTTP
    metadata, or verified utility prompt signatures; `title_gen` including
    4-item `"concise, single-line task title"` requests, `memories`,
    `auto_review`/`guardian`) bypass the session lease, strip heavy
    Codex developer/AGENTS.md boilerplate, omit MCP bridge guidance, route to
    `-instant` with no reasoning effort, and default to ChatGPT temporary chats
    (`history_and_training_disabled: true`, `is_do_not_remember: true`) so zero
    permanent sidebar chats or per-session `bindings/` rows are created.
    Operators may optionally configure `history.utility_project_id` or
    `history.utility_project_name` (auto-created with
    `memory_scope: "project_v2"` for project-only memory isolation).
  - **Account, project and selection authority:** Provider owns account-scoped
    project ID/name resolution and creation once, shared by Responses,
    control and Orch. Continuing chats retain verified bound identity.
    Fresh chats prefer explicit `turn_metadata.project_id` /
    `history.project_id` / `history.project_name`, then the cwd-derived
    name (`/tmp`, `$PREFIX/tmp`, `$HOME`, `/` collapse to `Codex`), and
    create only on a verified absence when `history.auto_project = true`.
    Complete `next_cursor` pagination within the admission bound before
    selecting a unique exact-case match or unique case-insensitive fallback;
    fail closed on ambiguity, truncation, invalid pages or backend errors,
    preserving error and Retry-After. No stale cross-account cache, competing
    creation authority or unprojected fallback. Reconcile uncertain creation
    at the original owner before retry. Preserve explicit model/effort and
    existing session intent, selecting the eligible latest reasoning model
    only when genuinely omitted; request metadata is not actual picker/engine
    proof. Background utilities keep their separately contracted policy.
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
    (optional `memory_scope`: `"unset"` or `"project_v2"` for project-only memory)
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
    multi-lane execution (up to 8) and per-chat collision guard.
  - `GET /control/connectors`, `POST /control/connectors`,
    `POST /control/connectors/{id}/refresh` (programmatic zero-DOM custom MCP
    tunnel connector discovery, creation, noauth linking, action refresh,
    in-app query cache invalidation, and `/ecosystem/call_mcp` schema-agreement
    verification over native `connect-app-host` `services.httpFetch`)
- **Zero Wrapper coupling:** Runs as an independent workspace and binary;
  `crates/wrapper` and root `Cargo.lock` have zero compile-time or runtime
  dependency on `chatgpt-provider`.
