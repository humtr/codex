# Durable Multi-Role Orchestration Contract (`@TermuxOrch` / `mcp/termux-orch`)

**Status:** Normative annex of [SPEC.md](../../SPEC.md) — **Stage 2 Slice 7 (7A and 7B)**.
For active implemented code consult [docs/ARCHITECTURE.md](../ARCHITECTURE.md);
for verified live receipts consult [CURRENT.md](../../CURRENT.md).
The historical Slice 7 rollout is recorded in [Stage 2 milestones](../history/STAGE2_MILESTONES.md).
Current implementation and qualification gaps remain distinct from this contract.

This annex defines the optional, decoupled Stage 2 durable orchestration layer
that ensures **both simple single-task chats and complex multi-worker, multi-hour
workflows** survive mobile disconnects, context exhaustion, new chat sessions
(`F1 -> Fn`), and Termux restarts without introducing a second executor or
coupling into `$PREFIX/bin/codex` (`crates/wrapper`) or the three stateless
core MCP bridges (`@TermuxShell`, `@TermuxCodex`, `@TermuxChatGPT`).

---

## 1. Role Taxonomy (`F · L · W · V · R`) and Authority

| Code | Name | Type | Responsibility & Authority |
| --- | --- | --- | --- |
| **`F`** | **Front** (`F1..Fn`) | Replaceable ChatGPT chat | User-facing interactive desk, dashboard, scope/approval relay, and report recipient. Runtime owns durable work lifetime; Front may execute authorized ordinary tasks directly. In pure chat (Tier 0), `F` operates alone with zero orchestration overhead. |
| **`L`** | **Lead** (`L1..Ln`) | Optional coordinator (`codex` thread or `chatgpt` chat) | Decomposes goals into scoped subtasks, dynamically scales `W`/`V` count (`0 -> N -> M`), reviews evidence, owns the authorized objective through failure/recovery, maintains `checkpoint.md`, and decides next rounds vs completion proposal. Spawned only for Tier 2/3 work. |
| **`W`** | **Worker** (`W1..Wn`) | Scoped executor (`codex` / `chatgpt` / `shell`) | Performs bounded implementation, research, or command work within explicit file/branch/profile ownership and returns verifiable evidence. Never writes across another active worker's owned scope. |
| **`V`** | **Verifier** (`V1..Vn`) | On-demand independent reviewer | Spawned with fresh context and non-mutating/verification-only scope to check actual boundary evidence (tests, disk state, spec invariants) independently of `W` and `L`. |
| **`R`** | **Runtime** (`termux-orch relay`) | Deterministic non-LLM Rust daemon | Sole authority over durable `Work Ledger`, `Typed Inbox` (`seq`/`consumed_seq`), declarative `Wait-Set` triggers, generation fencing (`L1->L2`, `F1->Fn`), budget/Circuit Breaker limits, and wake-up/notification delivery. Models may request transitions but can never bypass `R`'s hard guards. |

**Single-owner rule (zero second executor):** `R` never runs model inference or
shell tasks directly. It observes and triggers only existing authoritative
owners:
- Codex `L`/`W`/`V` → official `codex app-server daemon` via `crates/codex-daemon-client`
- ChatGPT `F`/`L`/`W`/`V` → multi-lane `chatgpt-provider` loopback `/control/*`
- Long detached Shell `W` (Slice 7B) → verified `(pid, start_ticks)` + exit receipt file

---

## 2. Four-Tier Progressive Durability (Simple Chats & Complex Orchestration)

One unified `Work` model covers every workflow without forcing ceremony on
ordinary chats. Entry tools describe when a **natural-language** request should
remain in the current session and when to delegate and release Front. After
registration, the runtime enforces dependencies, ownership and completion.
Stable plans can use the runtime's durable step queue with no extra Lead turn.
Managed writers in a shared working tree are serialized. Parallel writers use
explicit isolated worktrees and declared write paths, with actual changes
reviewed for scope and integration conflicts. Independent review requires a
structured verdict for the current work subject. An authenticated Front lookup
can update the delivery target with the lookup. Unconfirmed sends are reconciled
against their original target. New Works use context-driven rollover by default.
Direct ChatGPT recovery uses a 32 KiB checkpoint budget and at most one fresh-chat
attempt for the same size rejection. Historical explicit turn thresholds retain
their meaning:

1. **Tier 0 — Pure Chat & Single-Turn MCP (zero overhead):** Ordinary
   interactive ChatGPT chat or single-turn `@TermuxShell` / `@TermuxChatGPT` /
   `@TermuxCodex` execution that finishes within one turn. No `Work` created,
   no `R` involvement.
2. **Tier 1 — Direct Durable Task (`tier = "direct"`, no `L`):** A normal chat
   (`F1`) dispatches one long-running Codex task, fixed shell plan (`steps`), or
   build/test and registers a lightweight `Work` directly with `R`. If mobile
   disconnects, the task takes 20 minutes, or the user opens a new chat (`F2`)
   tomorrow, `R` preserves the task, receipts, and result delivery to `F1`/`F2`
   without spawning a `Lead`.
3. **Tier 2 — In-Place Escalation (`promote`):** A Tier 1 `direct` `Work` can
   be promoted in place into Tier 3 (`orchestrated`) by attaching `L1`, carrying
   over running workers, receipts, and history without restarting or duplicating
   in-flight effects.
   New Works use `direct` when no tier or Lead configuration is supplied.
4. **Tier 3 — Full Autonomous Orchestration (`tier = "orchestrated"`):** `F`
   creates a `Work` and spawns `L1` (`lead_kind = "codex" | "chatgpt"`, chosen
   by workload: `codex` using its active configured model/profile for multi-hour
   engineering loops with native compaction; `chatgpt` using MCP single-turn
   connectors for project-context/research/multi-tool coordination). `L`
   dynamically spawns parallel `W`/`V` sessions, loops across multiple rounds
   via `Wait-Set` wake-ups, and reports milestones, blockers, and verified
   completion back to the latest bound `Front` (`F1..Fn`).

---

## 3. Project Organization and Consistent Session Naming

- **ChatGPT Project Scoping.** Use `project_scope` for a repository or branch
  key, such as `humtr/codex` or `humtr/codex@feature`. The account and scope
  resolve to one durable project binding reused across Works. On first use,
  `project_name` overrides the display name, which defaults to the scope.
  Runtime looks for one exact name and creates a project if the name is absent.
  An explicit `project_id` selects an existing project and resolves ambiguous
  names. A call without a project ID or scope leaves the Work unscoped. Existing
  Work bindings are preserved. An uncertain creation is reconciled by lookup
  before any further create is allowed.
  An explicit name that differs from the saved scope name fails before a
  project mutation. A pinned project ID is verified by direct lookup. A name
  lookup without an ID must finish within the bounded discovery budget or
  require the caller to supply the ID.
- **Deterministic Session Titles:** Whenever a ChatGPT chat or Codex thread is
  created or bound for a role, `R` automatically applies a uniform, human-readable
  title via `POST /control/chats/{id}/rename` (ChatGPT) or `thread/name/set`
  (Codex):
  - Front: `[F<gen>] <work-title>` (e.g. `[F1] Slice 7A 구현`, `[F2] Slice 7A 구현`)
  - Lead: `[L<gen>] <work-title>` (e.g. `[L1] Slice 7A 구현`)
  - Worker: `[W<idx>-<slug>] <subtask>` (e.g. `[W1-ledger] Work 원장 구현`)
  - Verifier: `[V<idx>-<slug>] <scope>` (e.g. `[V1-audit] Diff 및 라이브 E2E 검증`)

  Optional `session_prefixes` on `create` or `update_scope` replaces these
  defaults for subsequent names. Keys are `front`, `lead`, `worker`, and
  `verifier`. `{n}` expands to the generation or participant index, and
  `{slug}` expands to the normalized participant slug. An empty string removes
  the prefix. Use `rename_session` for a session that already exists.

  A managed model session has one Work and one logical role owner, including
  pending bindings, retired Leads and settled participants. A different
  account, project or profile hint does not prove a distinct opaque session.
  Failed initial launches and replacement bootstraps retain their original
  session claim, profile, dispatch and turn evidence even after the settled
  round is replaced. An unbound creation is not a registered Lead or a title
  authority. Legacy pending delivery destinations remain claims until their
  original disposition is reconciled. The existing Work records supply this
  inventory: serialize changes to it
  under one local admission lock, reject conflicting or unreadable claims
  before publishing a new binding, and retain original unresolved effects.
  Explicit verifier reuse keeps the original role owner within the same Work;
  its assignment and verdict are distinct. Front is a user notification
  route that may serve multiple Works, but not a managed model role. Shell
  receipt IDs remain Work-local. Do not observe an ambiguous attached
  session as a settled result or use a conflicting final verifier as
  independent approval. Title effects follow durable binding admission.

  For Lead, Worker and Verifier, freeze the canonical title with the
  original admission (replacement Lead: the durable rollover request,
  not a later bootstrap after a prefix edit). Normal and recovered binding (including replacement
  Lead and automatic review) project the same idempotent registered event
  only after the exact binding is durable. Registration and title
  verification are distinct: an accepted model session can continue
  without claiming its name is verified. Its registered event owns the
  pending desired title until a matching owner readback is durably
  projected as `session.title_verified`. Wait for the original managed
  turn to settle before finalizing its title, so initial generated titles
  do not race the canonical name. Reconcile the exact original metadata
  attempt before admitting another write, pace remote attempts through
  the existing relay, retain
  pending names across restart and Lead replacement, and never relaunch
  a model turn to repair a name. A verified title is historical evidence,
  not a continuous overwrite policy for subsequent user edits. Existing
  historical bindings without a pending registration are not implicitly
  renamed. An explicit managed rename resolves the retained logical owner
  under its Work lock and uses the same scoped metadata owner. After
  positive original-owner read admission and before the remote write it projects `session.title_superseded` for a pending
  registration and removes that automatic desire. This event disposes
  only the old desire; it is not verification of the requested name.
  Recover its exact committed evidence after restart, even when the old
  cursor is still present. The one-shot manual request uses its existing
  request receipt and exact owner readback; an uncertain response is not
  permission to reassert the canonical title or replay the manual request.
  Positive account/project/route conflicts retain the pending automatic
  desire without a scheduled remote retry until explicit recovery.
  Cancelled/cancelling Works do not initiate automatic title writes.
  Standalone explicit metadata writes and new opaque-reference admissions
  exclude one another with the same per-reference local OS lease. The
  lease's durable pending transport receipt retains the original effect
  after the local call or process exits. It contains no independent Work
  ownership claim. The existing Work inventory remains the claim owner.
  For ChatGPT, persist the exact title-v2 prepared token before execute.
  Capture its exact terminal owner outcome (or positive pre-effect
  refusal) in the existing private receipt before local projection.
  Automatic attempts bind the original Work and immutable registration
  event, not merely the desired name. Under the original Work lock and
  reference lease, commit `session.title_verified` and remove its pending
  cursor (or commit the terminal error and absolute retry deadline)
  before releasing that receipt. Recover either crash boundary using
  the same projector; a Work-less observer cannot consume a managed
  registration. A recovered verified history is not a renewed desire. The Provider's durable effect admission
  also prevents competing title invocations after timeout. For Codex,
  a lost name/set transport without terminal daemon evidence retains the
  fence; current title equality is not execution settlement. An explicit
  `rename_session` with `reconcile_only: true` and no new title/profile
  observes the original pending metadata receipt without another write;
  managed observation uses the same registration projector before release.
  An unknown remote disposition remains blocked, not assumed cancelled.
  Ordinary claim admission does not hold the global admission lock over
  owner RPCs: recover the exact receipt outside that lock and recheck the
  retained inventory and pending receipt at atomic claim commit. Unrelated
  references remain independent. This orders connector-owned effects; it
  does not attest arbitrary independent edits in the remote native UI.

---

## 4. Core Primitives: `Work Ledger`, `Typed Inbox`, and `Wait-Set`

State root: `~/.local/state/codex/orchestration/jobs/<work_id>/` (`0700`,
`O_NOFOLLOW`, atomic rename + `fsync` on file and parent directory):

1. **`Work Ledger` (`work.json` + `checkpoint.md`):**
   - `work.json` holds `work_id`, `title`, `tier` (`direct | orchestrated`),
     `goal`, `completion_criteria[]`, `state` (`running | waiting | waiting_user | cancelling | completed | failed | failed_verification | cancelled | detached`),
     pinned `(account_id, account_user_id, project_id)`, `delivery_mode` (`inject_and_notify`
     default | `notify_only`), `front: { latest_chat_id, generation, history[] }`,
     `lead: Option<{ kind, ref_id, profile?, generation }>`, and Work-owned
     `lead_history[]` (all original Lead session references, including unbound
     failed creations; the public `lead.history` view projects bound history),
     `participants[]` (`role: worker|verifier`, `backend: codex|chatgpt|shell`,
     `ref_id`, `slug`, `owner_scope`, `call_id`, `state`, `result_summary`),
     selection intent and owner-correlated receipt/binding evidence required
     for dispatch and continuity (not a separate model preference or picker
     authority), one current Work-owned Lead execution round (separate
     from the session's original creation lineage), `consumed_seq`, and `budget` (`max_wakeups`, `wakeups_used`,
     `max_wall_secs`, `max_concurrent_workers`, `min_cooldown_secs`).
   - The reader validates the supported Work schema and the Work ID in the
     record. Existing `termux-orch-work-v1` records retain their final-review
     semantics. The deployed continuity repair writes
     `termux-orch-work-round-v1` with the exact current round and its durable
     continuation. Import that format through the existing Work decoder,
     retaining the original lane, disposition, wait, cursor, and creation
     lineage; never invent a missing native user pin or replay a retained
     effect. The full newer writer atomically persists `termux-orch-work-v2`
     before a new canonical round or scoped review is admitted. Older readers
     must reject unsupported semantics; retain the newer schema after
     settlement and qualify a compatible signed rollback before migration.
     It preserves unknown fields on the Work, participant and wait-set
     records across updates. Strict nested records, such as step definitions
     and session prefixes, reject unrecognized fields. Work listing and
     relay status surface unreadable Work IDs as errors. Inventory inspection
     does not initialize or repair directories. Its stored schema counts
     come from the same inspected snapshots before any in-memory import.
     Reject unsafe Work directories and nonregular snapshots; a genuine
     private incomplete admission without a snapshot is not counted.
     Unreadable inventory cannot establish available per-account participant
     capacity; reject new dispatch before reservation or owner calls.
   - `checkpoint.md` holds the concise handoff summary updated by `L` before
     ending a round or rolling over, giving `L2` and `Fn` one-read recovery.
2. **`Typed Inbox` (`events.jsonl`):**
   - Append-only immutable events deduplicated by `event_id` with monotonic
     `seq`: `worker.completed`, `worker.failed`, `worker.stalled`,
     `verifier.passed`, `verifier.rejected`, `user.message`,
     `user.scope_updated`, `front.rebound`, `timer.deadline`,
     `budget.exhausted`.
   - `R` advances `consumed_seq` only after confirmed wake-up dispatch receipt;
     across crashes, restarts, or `L1 -> L2` handoffs, unconsumed events
     (`seq > consumed_seq`) are preserved without loss or duplicate delivery.
   - A Wait-Set wake-up includes a bounded oldest-first prefix. Its receipt
     advances the cursor through the last included event. A notification-only
     wake leaves the Inbox cursor unchanged. An explicit `after_seq` Inbox
     query returns the next page in sequence order.
3. **Declarative `Wait-Set`:**
   - Unifies fan-in barriers, fail-fast checks, user interrupts, and stall
     watchdogs into one declarative rule registered before `L` (or `F` in Tier 1)
     ends its turn:
     - `wake_target`: `lead | front`
     - `all_of`: participant IDs that must all settle before waking (Fan-in Barrier)
     - `any_of`: participant IDs where the first settlement/failure wakes immediately
     - Both lists must use registered `participant_id` values, not slugs. An unknown
       ID is rejected as `unknown_participant_id` with the known IDs before arming.
     - `on_user_event`: wake immediately when `Fn` submits a scope update/message
     - `deadline_secs`: stall watchdog timer waking target if no condition fires in time
   - A direct Work can set `then_verify_shell` with an `all_of` list only
     after any required fixed plan steps have completed by their step identities.
     The relay starts the fixed shell check after the named prerequisites
     succeed, using the Work ledger and shell identity receipt. It rechecks
     required fixed-step completion before launching and before reporting
     success, including previously armed continuations. A same-slug review
     cannot substitute for a failed required step. It reports success only
     after the check and all required verification settle. Pre-start validation
     defers only the scheduled check’s own automated requirement; existing
     checks and independent review requirements still apply. If a prerequisite
     fails, it preserves that result and does not start the check. Promotion or manual
     Lead rollover cannot introduce another owner while this continuation is armed.

---

## 5. Mobile `F1 -> Fn` Continuation, Delivery Safety, and Circuit Breakers

An original tracked lane's terminal result requires the Provider's durable
effect disposition, not just a locally terminal stream callback. A recovered
failed or stopped dispatch may establish its original conversation identity
after exact account/project/lane and marker validation, but does not establish
a successful model selection or a usable new Lead.


- **Seamless `Fn` Re-attachment:** When a user opens a new chat (`Fn`) on
  Android/Web ChatGPT and references prior/ongoing work, `Fn` calls
  `orch_works(action="list")` to discover active/recent `Work`s (Tier 1 & Tier 3)
  without recreating workers. The user-facing `orch_works(action="read")` can
  include `rebind_front_chat_id` or `rebind_front_marker` and a `call_id`.
  The same account and chat checks apply to explicit
  `orch_work(action="rebind_front")`. MCP stdio has no authenticated chat
  identity field. Pass an address from trusted session context or a unique
  user-authored message marker. `R` confirms the account and the exact chat
  via `chatgpt-provider` `GET /control/chats/{id}`,
  atomically admits the new Front binding and its history in the Work snapshot
  before projecting `front.rebound`. A pending projection is recovered before
  subsequent Work mutations. Older event-first rebind receipts retain their
  original claims and are projected before another admission can use them.
  Naming follows the Work policy after admission; it is not binding authority. A missing account pin, unavailable identity,
  or unreadable target chat prevents rebinding. Moving the Front alone does
  not trigger a user-event Wait-Set. A previous delivery attempt is reconciled
  at its original destination. An old Front attempt without a frozen
  destination scope requires the exact durable original lane and its own
  identity; a marker in the current account or a different project does
  not establish delivery. A scoped Lead marker read requires the original
  account, user and exact project (including null). Front delivery follows the destination chat's
  project. The Work's project continues to scope its Lead and workers.
  Marker lookup reads at most two candidates updated in the last ten minutes.
  A caller can supply the exact Front chat ID when the marker is outside that window.
- **Explicit legacy account authority recovery:** A quiescent paused Work
  created by a user-ID-only Provider may migrate its existing pin through
  `orch_work(action="migrate_account")`. This is not a login, account switch,
  Front rebind, new Work or Lead rollover. Require explicit user authority
  for the exact old user ID and new verified native account ID, exact
  existing Front and its user-authored marker, bound project (including
  unscoped), and current Lead generation/reference when present. The
  existing Work owner holds its ledger lock, obtains scoped Provider
  chat/project identity evidence, verifies idle Lead and unchanged account,
  and uses the existing project-binding owner for the same existing project.
  Never create a project on this recovery path. Preserve all historical
  bindings, cursors, budgets, receipts and participants; append the
  migration disposition and update only the Work account/user authority
  and required schema. Reject ambiguous identity, active participants,
  armed wake, pending registrations or title reconciliation, pending owner
  dispatch/replay or unsettled delivery. Remain paused. A user-ID match,
  requested Lead pair or old dispatch marker alone cannot establish a
  native account or selection. Missing actual Lead selection requires a
  separately authorized, fenced selection recovery or existing explicit
  rollover; migration does not fabricate its receipt.
- **Safe `inject_and_notify` Delivery:** Preserve the exact destination's
  authoritative selection through the [Provider contract](CHATGPT_PROVIDER.md#21-model-and-effort-selection-authority)
  or official Codex daemon. Neither role, previous message metadata, dispatch
  ID, requested model nor catalog alone proves current user selection.
  Before fresh injection into a Front or ChatGPT Lead, obtain readiness of
  the exact destination through the Provider: both local tracked activity
  (`activeTurns`) and remote `/conversation/{id}/stream_status` via
  `POST /control/observe`, or an equivalent owner-proven dual-plane admission.
  Require the exact-destination Provider `ready_for_send` receipt (not a
  missing/false generating flag, unknown state, or legacy settled response).
  A local idle lane alone does not prove the remote chat is idle. Busy,
  unknown or failed observation is not permission to inject: retain pending
  delivery and defer with bounded exponential backoff, honoring applicable
  cooldown. Recheck readiness and owner admission at the effect boundary.
  This fresh-delivery gate is distinct from explicit-dispatch settlement,
  which must use the original lane rather than unrelated remote history.
  The owner can confirm readiness after a terminal remote stream failure
  without claiming successful participant settlement.
  Front delivery follows its own chat/project
  selection rather than the Lead's; Lead wake retains its bound selection.
  If selection cannot be established, do not inject or consume an Inbox
  prefix. Notify Front with the precise reason; pause active Lead work
  for required reconciliation or user action. A notification-only fallback
  must not change Front Work state or imply that injection occurred.
  `notify_only` always skips fresh Front injection. Every Front milestone,
  blocker or final delivery also emits a `termux-notification`; notification
  failure remains pending. Record the fallback reason once. Rebinding does
  not establish selection or authorize replay.
  Persist destination and delivery marker before dispatch to either owner.
  The existing Work owns exactly one current Lead round: initial launch,
  ordinary wake, replacement bootstrap or Inbox replay. Retain its purpose,
  generation, backend/profile, original lane/marker, conversation/thread
  and exact Codex turn ID, admission and terminal disposition. Pending
  delivery/launch/rollover/replay fields schedule the same effect; they
  must not replace or discard its execution identity. Replay intent retains
  its frozen Inbox upper bound; the current round and completed cursor alone
  determine the attempted batch. The older `dispatched_until` snapshot/API
  field is a derived compatibility view, not another execution authority.
  Import an older attempted batch only when its exact identity agrees with
  the retained round; preserve conflicting evidence for reconciliation.
  Launch and bootstrap execution identity likewise belongs only to the round.
  Pending launch and rollover intent retain the requested selection, title and
  actual observed Native selection; they do not independently advance thread,
  turn, conversation or dispatch state. Candidate bindings and older v2
  snapshot/API fields derive from that intent and the exact round. Missing
  legacy mirrors do not contradict a known canonical identity; a different
  known identity remains retained and claimed for reconciliation. A created
  thread remains owned even if its turn is positively rejected before start.
  Launch may bind after exact acceptance; replacement binding still requires
  successful bootstrap completion and the committed handoff contract below.
  The session binding
  and Work-owned Lead history retain original creation lineage independently
  of successful binding. The round is recorded before possible
  dispatch; a known pre-effect rejection is distinct from a terminal
  executed failure. An uncertain response reconciles the original round,
  never resends it. Exact native account/project/chat/lane identity and
  durable terminal disposition (or exact daemon thread/turn disposition)
  are required. Native continuation receipts must also match the admitted
  session pair, including explicit absence of effort, even for failure or
  stop. A later receipt cannot silently change an already admitted pair.
  A marker, idle session or delivery acknowledgement alone
  cannot prove terminal disposition. Ambiguous or missing identity retains
  the effect and its reservation with a deduplicated reconciliation notice.
  Store the terminal round before appending its stable Inbox event and
  projecting subsequent scheduling; verify an existing event's identity
  and disposition before resuming a crash-interrupted projection. Retain
  the established `lead.dispatch_failed` event for failed initial launches;
  other round settlements use `lead.round_settled`. Both are projections
  of the same terminal receipt, not independent decisions. The deployed
  round-v1 writer omitted the retry deadline from its immutable event for a
  positively rejected rate-limited attempt. Recover that exact event shape
  (including after the snapshot is imported into v2) only if every original
  event field agrees with the retained round. Keep the original absolute
  deadline from the snapshot; do not append a replacement event, rewrite
  committed evidence, or recalculate the cooldown. A present but different
  deadline, owner or disposition is conflicting evidence. A launch that
  cannot establish a usable binding pauses and notifies Front without replay.
  An imported C48 reconciliation event for the same original lane retains its
  existing `lead-reconcile:<lane>` delivery identity. Recover that notice from
  the exact committed event, preserve a pending delivery and its owner
  evidence, or consume its exact committed delivery receipt without sending
  again. Never add the newer `lead-round:<lane>` notice for that same
  reconciliation. Conflicting identities or receipt data authorize no new
  notification or round.
  Cancellation reconciles and interrupts/stops only this current owned
  effect, including launch/bootstrap/replay before binding. Issue the
  interrupt only after a fresh exact positive active observation, paced
  with the original round's reconciliation schedule. Terminal reports
  may be issued within an executing Lead turn; terminal Work never causes a
  new round, but retains outstanding owner evidence. Explicit user pauses
  prevent new automatic Lead sends, even with an armed prior Wait-Set.
  Registering a Wait-Set while paused records the continuation but does
  not resume admission.
  If a substantive owned round settles without a valid continuation,
  preserve existing fixed verification, independent review, rollover,
  pending wake or armed Wait-Set; review workspace provenance is not itself
  an outstanding verification obligation. Otherwise derive the normal participant-ID
  barrier, or an immediate settled-round condition when no participant is
  outstanding. Derive this condition again after explicit resume of a
  previously paused settled round, without reprojecting the terminal event.
  The settled-round condition is an already-satisfied fact from a projected
  substantive terminal receipt, not a predicate on the mutable current round.
  Preserve it across bootstrap and replay, and consume it once after the
  current effect and handoff settle under the ordinary wake admission fence.
  Use the same budget, cooldown, Inbox and delivery owner.
  Bootstrap and intermediate replay are acknowledgements, not substantive
  missing continuations. Do not infer historical round ownership for
  legacy sessions whose exact identity was not retained. Before any new
  Lead admission, reconciliation, terminal cleanup or cancellation, inventory
  every retained attempted launch, bootstrap, replay and Lead delivery.
  Adopt only one unambiguous original effect; any conflicting or unidentifiable
  attempted scheduling record is a durable reconciliation blocker, not
  permission to choose one or remove another. A disposed current round does
  not settle any other attempted effect. Preserve all contradictory records
  and notify Front once without stopping an unrelated turn.
  Escalation may move a nonterminal, non-cancelling Work to `waiting_user`,
  never change cancelling/terminal state or reopen admission. Current
  notification-only selection fallback is an interim safe behavior, not a
  substitute for qualified normal delivery. A Lead admission refused with
  explicit user action required commits its notification-only disposition
  and cursor preservation in the existing outbox before the notifier runs.
  Retry of that notice is never fresh injection, even after identity returns,
  process restart, or user resumption. Preserve accepted effects separately.
- **Codex execution authority:** Resolve the selected profile/home or explicit
  default socket override once at admission. The daemon's actual
  `initialize.codexHome` must agree with the canonical home (an explicit
  default socket obtains that home from the daemon). A named profile and
  a socket override are conflicting requests, not interchangeable routes.
  Persist the absolute canonical Home/tmpdir or explicit Socket route and
  the same connection's absolute `initialize.codexHome`, non-secret
  `account/read` auth mode, account type and returned `userId`, with the
  original binding before effects. Managed ChatGPT-authenticated Codex
  admission requires the actual returned user ID; other providers retain
  upstream credential ownership and may have no stable user ID.
  Reconnect through this route, not the current MCP/relay environment; verify
  the daemon-reported home and account evidence on the actual connection
  before thread reads, rename, resume, turn, or interrupt. A valid account
  without a protocol-provided stable identity is not proof of that identity;
  do not invent IDs or expose credentials. Legacy profile labels alone
  cannot authorize a recovered operation. Retain original route evidence
  with retired/failed lineage, registered and settled effects; explicit
  verifier reuse and same-route handoff preserve it. A change of route
  requires a deliberate new binding, never reinterpretation of an existing
  thread UUID. A legacy exact durable terminal receipt or committed handoff
  still projects locally (including its original replay cutoff); it does
  not confer missing route authority. An unstarted replay without that
  authority (including logged-out or malformed account evidence) pauses and
  notifies Front with its cursor and intent retained, whether detected at
  readiness or on the actual dispatch connection. Refused preflight is a
  positive no-turn receipt; transient connection/account RPC failure there
  retains the original scheduling intent and its absolute retry deadline,
  never a notification-only or uncertain-effect disposition. Transport
  unavailability alone is not contradictory identity evidence. The original
  pause event identifies its condition and attempt or frozen replay prefix,
  independently of the readiness/dispatch phase. Another condition after
  explicit resumption cannot overwrite it. Uncertain managed dispatch
  retains the original route and marker; a contradictory owner or ambiguous
  original receipt requires reconciliation, not a guessed latest turn.
  A marker cannot substitute for the daemon-assigned turn ID after an
  uncertain mutating response; do not scan history to invent that identity.
- **Codex participant settlement:** A newly dispatched Codex participant
  durably records the returned turn ID before further owner actions or
  observation. Settlement uses that turn's terminal state
  and result. A completed turn with unavailable or malformed assistant
  output is not a successful participant/verifier or Lead round settlement.
  For a managed worker or verifier, the existing participant slot durably
  retains positive original completion bound to its exact participant,
  dispatch, thread, turn and pinned Codex owner. Record that fact before
  dependent settlement or notice even if an earlier reconciliation notice
  exists. Missing or conflicting identity is not cessation evidence; a later
  contradictory observation cannot erase known completion, authorize an
  interrupt or settle a different owner outcome. Exact repaired original
  output can still settle normally. Explicit cancellation can settle only
  cancellation using the retained fact without a current owner RPC, even
  after restart or logout. The fact neither releases claims nor substitutes
  for the existing participant settlement event or verifier verdict. Older
  records without the fact do not acquire it from notices or latest turns.
  A positive terminal status still establishes cessation for cancellation,
  independently of result availability. The shared daemon
  client's checked output boundary distinguishes empty available output from
  missing output. Older attached records can observe the latest turn in their
  bound thread.
- **Model dispatch:** Register the participant or pending Lead and durable
  request identity before the first turn. The shared daemon client requires
  the consumer's durable assigned-thread callback before `turn/start` and
  its assigned-turn callback before returning success. A missing thread or
  turn UUID after possible mutation is unresolved; retain its original
  reservation and lineage. Only a positive pre-effect refusal establishes
  a failed unstarted dispatch. New managed ChatGPT dispatch uses the Work's original
  verified native account and user, exact project (including unscoped) and
  request lane via selection-v2. The Work stores the paired user before
  any managed effect and uses the newer Work schema so an older reader
  cannot silently ignore it. Registration and title receipts preserve that
  user; a scoped read, new dispatch, reuse or live stop must not substitute
  the current member of the same account. The Work scope is immutable
  across pending model effects and registration/title intents; only
  explicit quiescent legacy migration changes an existing account pin.
  A missing historical user pin may still support exact original-lane
  settlement under the old contract, not a new managed effect or a
  reconstructed title authority. A new unbound Work may establish its first
  identity when the owner is available; an existing pinned Work cannot
  silently infer an absent user from a later login. Pass explicit model/effort intent
  or omission to the actual owner, preserving the common precedence and
  continuity contract in SPEC. The same owner validates and resolves all
  L/W/V and delivery/reentry routes; automatic verification and manual
  registration do not manufacture a separate policy or copy an incompatible
  provider's slug. Retain the original intent and verified effective selection
  evidence necessary for recovery, not an independent preference/catalog.
  Missing or incompatible authority is a truthful pre-effect rejection;
  a wire-only receipt is not picker or engine proof. The initial and
  reconciled dispatch must validate the original lane, destination, account,
  project and Provider effective pair before recording the actual selection
  beside its requested intent. Legacy records without the receipt-derived
  pair are readable but their dispatch ID or hint does not authorize a
  continuation. Continuation sends assert the admitted pair against the
  Provider's current owner binding, not an override of user choice.
  Codex wakes omit old launch hints and continue the daemon-owned thread.
  Same-kind Codex rollover defaults to the current profile and reads the
  actual thread model/provider/effort before creating a replacement. An
  explicit model/provider change does not copy an incompatible old pair.
  Missing selection evidence for an intended inherited choice blocks the
  replacement; it cannot be substituted with a guessed configuration.
  Mixed generations must
  reject rather than fall back to a stale path. Uncertain dispatch remains
  pending until the original owner confirms it; registration retries do not
  resend.
- **Fixed step plans:** `orch_work(create)` accepts a `steps` array of shell
  commands with `cwd`, unique `step_id`, and optional `depends_on`,
  `write_paths`, `isolation`, `on_failure`, and `auto_verify`. Dependencies
  refer to preceding entries. A final `auto_verify` command runs after the
  work steps and supplies its shell receipt. The relay reserves the
  participant before dispatch and can resume across restarts without a
  Lead turn. A failed prerequisite blocks its dependents.
- **Managed write order:** `shared_serial` reserves a canonical working
  tree across managed Works. Conflicting scheduled steps wait. An
  interactive registration gets `worker_workspace_busy` and can be
  resubmitted after the owner settles. `worktree` gives a new shell or
  Codex worker a dedicated Git worktree and branch with `write_paths`.
  Runtime checks tracked and untracked changes and overlapping paths before
  accepting the result. Completion also checks the declared scope of retained
  worktrees. Changes stay in the worktree for Lead to integrate.
  `readonly` is a declaration. Separate paths provide repository isolation
  under the same Termux UID and carry the owner's existing OS permissions.
- **Cancellation:** A cancelling Work blocks new starts. Runtime requests
  interruption of its identified Codex turn or ChatGPT lane. The shell writer
  sends `SIGTERM` and escalates to `SIGKILL` for its command's process group.
  It waits for live members of its session to exit before it writes the
  receipt. ChatGPT stop requests stay pending until the identified lane has
  actually terminated or the owner confirms stop; a pending stream handle or
  failed stop is not a terminal receipt. A stopped worker is not a successful
  worker. Cancellation stays pending while an owner is unconfirmed. Attached
  sessions retain their original owner.
- **Explicit administrative detachment:** `orch_call(action="detach_work")`
  accepts a stable `call_id`, exact `work_id`, a nonempty bounded `reason`, and
  the existing optional Lead generation/reference fence. It revokes the
  Runtime's local scheduling authority when the operator deliberately
  continues independently. This local operation uses the common transport
  receipt and Work lock; it requires neither a healthy Provider nor a settled
  original owner. It does not stop a process, release an unresolved remote
  session, transfer a writer's workspace, or manufacture successful or
  cancelled participant outcomes.
  The Work snapshot atomically records `state=detached`, the original state,
  call ID, reason and time, and disarms its Wait-Set. The snapshot commits
  before the recoverable `work.detached` Inbox event. Retain all original
  participants, Lead bindings/history/rounds, pending deliveries, metadata
  receipts, outcome evidence, cursors and ownership claims. An unavailable
  event projection cannot restore scheduling. A detached Work never resumes:
  ticks, queued mutations, reports, rebinding, budget extension, rollover and
  managed metadata operations cannot observe, stop, send or rename through
  it. Local historical read/list/checkpoint/Inbox and exact transport replay
  remain available. Neither a later user event nor a formerly armed wait is
  renewed authority. Other Works continue independently.
  Unresolved session and overlapping workspace claims remain fenced;
  unknown ChatGPT participants continue to count against account capacity.
  An operator may develop in a separate preserved source directory, but must
  establish actual owner termination before reusing an unresolved writer's
  directory or remote session. Detachment is distinct from graceful
  cancellation and from remote settlement.
  Only explicitly detached records use `termux-orch-work-detached-v1`;
  existing Works are not migrated merely by installing the new binary. The
  decoder requires this schema, the detached disposition and its audit data
  to agree, and refuses a rearmed wait or a downgraded schema. Older readers
  reject the new schema instead of reviving a Work. After using detachment,
  a rollback candidate must support this format; an older inventory reader
  that rejects it is not a qualified rollback. No runtime record is deleted
  or rewritten into an older format to make such a rollback pass.
- **Verification and completion:** A registered verifier supplies a result
  separately from the terminal status of its turn. A model verifier returns
  the assigned challenge, a `pass`, `fail`, or `inconclusive` verdict, and
  `evidence_refs`, and `blocking_issues`. The relay accepts a strict JSON object
  or, for a ChatGPT verifier, that object inside exactly one literal
  `<escape>...</escape>` presentation envelope. It does not extract JSON from
  prose, execute presentation markup, or relax challenge, evidence, subject,
  or terminal-state validation. A shell verifier uses the owner exit
  receipt. Each participant's terminal Inbox settlement is the immutable
  commit of its exact execution identity, terminal state, bounded result,
  changed paths and (where applicable) assigned challenge, adjudicated
  subject and verdict. Project that committed outcome into the existing
  Work before subsequent mutation, owner observation, cancellation or
  scheduling; never recalculate an already committed verdict against a
  later workspace or replay its execution. Retain older projected
  settlements as historical evidence. An interrupted legacy settlement
  lacking the full outcome, or a conflicting/ambiguous receipt, cannot
  establish a new verdict. Each verifier participant represents one
  immutable review assignment, not a verdict attached to a
  conversation's latest text.
  By default the assignment is a final Work check. An explicit
  `review_scope` on a new read-only model verifier identifies a canonical
  Git workspace and a bounded list of settled Worker participant IDs
  (empty for a Lead/source checkpoint). Its subject binds the scope,
  current repository fingerprint, goal/criteria and the selected settled
  worker receipt identities and results (including the validated shell
  exit receipt and bounded owner output digest); no other worker's later result
  changes that subject unless it changes the actual reviewed workspace
  or Work objective. Unavailable or changed evidence cannot pass.
  The same challenge, result parser and exact execution-owner settlement
  rules apply. Scoped reviews publish their own verdict and wake their
  waiting Lead normally; a negative or inconclusive scoped review calls
  for repair/review, not a terminal or waiting-user Work transition.
  Scoped verdicts never satisfy, supersede, or veto the final Work gate.
  Explicit `reuse_verifier` names the latest settled managed verifier
  assignment of a session in this Work. Admit a new assignment with a new
  participant ID, challenge, subject and owner dispatch, retaining the
  original session identity and canonical title. Reuse requires the
  original session's verified binding, terminal owner receipt and idle
  readiness, compatible backend/profile and preserved selection. It is
  not attachment, replay, or permission to change selection. Reject
  conflicting role/session claims (including retired Leads), active or
  uncertain assignments and implicit repeated attachments. The original
  registration owns naming; later assignments publish assignment events,
  not competing registrations or title writes. Claim admission compares the
  locked transaction with its last committed snapshot and validates new claims
  as a batch against other Works, retaining historical claims. Ordinary
  unchanged-claim saves need neither another snapshot read nor the global
  admission lock. Do not hold that lock over owner RPCs. Session refresh cadence is
  a caller decision, not an automatic global review limit. Reuse also
  requires the v2 schema before effect.
  `verification_policy=independent_review` starts a fresh Codex final
  verifier after a completed plan or an eligible completion request that
  identifies the review workspace. An explicit new final model
  verifier may bind that same final workspace using `cwd`; an already
  bound different workspace is a conflict. Confirmed final failure records
  `failed_verification`. An inconclusive final result returns `waiting_user`.
  Each applicable negative round is disposed once, durably with the Work
  state and its challenge-specific event/delivery identity. A completed fixed
  plan with verification likewise uses the current passing round identity. Latest-per-slug
  and current-subject applicability prevent historical evidence from
  disarming a new wait. A freshly assessed stale result is inconclusive
  for the subject observed at settlement. Explicit `budget_extend` resumes
  `waiting_user`; `failed_verification` requires the exact
  `failed_verification_challenge` of the currently disposed failure, with
  existing Lead fencing. Repeating an already recovered challenge cannot
  reopen another failure or extend its budget. A failed fixed `auto_verify`
  participant cannot be relaunched or replaced by a same-slug review: reopening
  that plan via `budget_extend` is rejected before changing its state or budget.
  Independent review failures after successfully completed fixed steps remain
  recoverable. Scope updates do not resume terminal or waiting-user state.
  Legacy active records only suppress a historical disposition when its earlier
  settled event is covered by the durable legacy plan event. Under the Work
  lock, terminal legacy failure recovery may import exactly one proven,
  unsuperseded failure challenge from that covered settlement and terminal plan
  event; ambiguous, stale or mismatched evidence cannot reopen the Work.
  The Work binds verification to the goal, criteria, and worker results it was
  registered to check. Unavailable workspace evidence has a stable, explicitly
  unavailable subject bound to the current goal, criteria, workers and workspace
  evidence context; only negative disposition may use it. Neither matching
  unavailable registration/settlement nor unavailable completion evidence can
  establish PASS. Reappearing or changed evidence requires a fresh check. New or
  changed worker results and scope require fresh verification. `orch_report(complete)` requires all participants to be
  settled and the latest final verifier for each registered final check to have passed
  for the current subject. Older completed Works remain readable. A missing
  or unverified legacy verdict in an active Work requires a fresh check.
- **Hard Circuit Breakers, Rate-Limit Discipline & Admission Control:** `R`
  enforces `max_wakeups` (default `20`), `max_wall_secs`,
  `max_concurrent_workers`, a per-account ChatGPT concurrency cap (default `2`
  active ChatGPT workers, configurable via `ORCH_MAX_CONCURRENT_CHATGPT`),
  minimum wake-up cooldown, and `event_id` idempotency. On budget exhaustion,
  `R` transitions the `Work` to `waiting_user` and notifies `F/Fn` instead of
  looping indefinitely. One Work budget disposition owns every admission
  check: enforce the wall limit before any new model or shell effect, including
  deferred delivery, new launch, replacement bootstrap, replay and independent
  review. Recheck admission after preparation (including worktree creation)
  and immediately before the effect. Preserve the original prepared
  participant and tree on expiry. A fixed plan retains its durable command;
  an interrupted explicit pre-effect preparation cannot replay an absent
  prompt or command and settles without execution. Charge a logical wake once when its Wait-Set schedules it; its
  already authorized delivery, positively rejected attempt recovery and
  internal handoff/replay do not consume additional logical wakeups.
  A new independent handoff requires remaining wake authorization; a context
  handoff from the last already charged wake may finish within its wall budget.
  Exhaustion preserves pending intent, the Inbox cursor and the armed wait,
  and uses one idempotent budget notice per exhausted limit. Observation,
  terminal projection and cancellation of existing effects remain possible.
  - **Local vs. remote polling separation:** Routine relay ticks use Shell
    exit receipts, Codex UDS state, and Provider local-only lane observations.
    The versioned observation route reads existing durable evidence and an
    already attached driver only; it cannot start AppHost or fetch remote
    account/history/stream state. A retained terminal receipt proves the
    original outcome even after later chat activity. It does not prove current
    readiness or supply missing public output. A managed participant/Lead
    may explicitly recover its exact pending lane when the owner reports
    original prepared identity and destination; a settled participant may
    retrieve its exact original public result, not a newer reply. An attached
    participant without a dispatch lane may fall back to known-chat observation.
    The same durable per-participant/current-round deadline and shared owner
    cooldown gate admit remote observations and any original live-launch
    marker check before the call and pace from completion (at least one
    minute); relay reentry does not reset pacing. A recovered owner receipt is
    reused within the tick, not observed a second time to establish identity.
    Durable exact terminal binding does not need another history marker read.
    When the Provider positively confirms the original explicit local lane is
    absent, with no retained admission or receipt, an unresolved worker/verifier
    enters durable `reconciliation_required` with a dispatch-bound notice.
    Keep the original identity, writer/concurrency reservation and armed
    Wait-Set. An active Work exposes `waiting_user`; cancelling retains its
    state and owner-scoped cancellation/reconciliation. No absent, unconfirmed,
    mismatched or unavailable result authorizes settlement, replay or guessed
    cancellation. Terminal Works are not reopened. A missing original public
    result remains unavailable until exact recovery; it is not an empty answer
    or verifier PASS. Observe committed cancellation proof without a new
    account read; stopping a live turn still requires current owner authority.
    Automatic Lead rollover reacts to tracked context-limit errors. The
    optional turn-count trigger reads history at most once per minute per
    Work by default. Fresh delivery uses the distinct exact readiness check.
  - **Global `429` cooldown gate & 3-state delivery:** `backend_http_429`
    (with `retry_after`, default `60s`) pauses remote ChatGPT calls across all
    Works until cooldown expiry and is classified as `RejectedBeforeSend`
    (clearing unsubmitted `dispatch` instead of sticking in
    `delivery_receipt_unconfirmed`). Marker readback propagates provider errors
    as errors rather than `not_found`, and bounded ambiguous delivery
    reconciliation escalates with `termux-notification` and may set
    `waiting_user` only for a nonterminal, non-cancelling Work.
    Tracked terminal lane errors are turn outcomes, not new observation
    failures: they settle the affected worker without refreshing cooldown.
    Chat readiness checks current local activity and server stream status,
    not a previous terminal lane error.
  - **Dispatch preflight & structured telemetry:** `orch_dispatch` fails fast
    before creating worktrees when ChatGPT is in `429` cooldown or at the
    ChatGPT concurrency cap. `termux-orch relay` emits concise secret-free
    operational logs and exposes cooldown / rate-limit telemetry on `/healthz`.
    Both `/healthz` and `orch_call(relay_status)` expose `local_observe_calls`
    (attempts to `/control/observe` with `local_only=true`) separately from
    `remote_chatgpt_calls` (all other Provider control attempts, not a count of
    actual upstream HTTP requests). Both count after cooldown admission and
    Provider resolution, before transport, including failed transport attempts.

---

## 6. Independent Packaging (`@TermuxOrch`) & Phased Delivery (Slice 7A / 7B)

- **Independent workspace:** `mcp/termux-orch` (own `[workspace]`, reusing
  `crates/mcp-kit` + `crates/codex-daemon-client` + loopback `chatgpt-provider`;
  zero `crates/wrapper` or root `Cargo.lock` dependency).
- **Single binary, two explicit subcommands:**
  - `termux-orch relay` — opt-in `runit` daemon (`termux-orch-relay`, loopback
    `/healthz` readiness endpoint + `termux-wake-lock` guidance).
  - `termux-orch mcp` — opt-in `runit` tunnel-wrapped stdio MCP (`termux-orch-tunnel`,
    registered programmatically via `POST /control/connectors` as `@TermuxOrch`).
- **Asynchronous owner operations.** The MCP process validates obvious local
  argument errors before enqueuing and durably accepts Work creation, promotion,
  Front rebinding, explicit legacy account migration, model dispatch and session mutations that require an owner
  call. After waking a live relay, MCP may short-wait briefly (up to 3.5s,
  strictly clamped) and return the settled receipt directly when complete;
  otherwise `state=queued` or `processing` includes an `operation_id`.
  `orch_call(operation_status)` reads that operation's local receipt.
  `processing` means relay claimed the request. Settled operation receipts are
  amortized-pruned every 32 completions to the newest 512 full files while
  retaining permanent sharded fail-closed tombstones
  (`requests/tombstones/<2-hex-prefix>.json`, never evicted; shard size
  overflow fails closed before unlinking full receipts;
  `orch_operation_receipt_expired` / payload conflict) so pruned `call_id`s
  never silently re-execute. Local MCP operation receipts separately compact
  old terminal results in place to permanent fingerprints and outcome
  digests (512 full terminal results) under the common version-2
  [transport claim](BRIDGE.md#2-common-mcp-policy-across-all-3-connectors).
  Pending or uncertain results are not retired. The local mutation producer
  explicitly distinguishes a positively established refusal before a new
  effect, a recorded outcome (including a recorded pending reservation), and
  unresolved owner or persistence observations. A reservation, attempted
  owner dispatch, event or projection write followed by an ambiguous error
  retains the original claim and any known owner identity for reconciliation;
  the absence of a committed response is not release authority. Historical
  false-terminal local envelopes from these producers, including ambiguous
  legacy migration errors without an action tag, are interpreted as unresolved
  without changing their bytes or inventing owner identity or a promotion
  token. Recovery of existing Work projections before new admission is not a
  new participant effect. A proven pre-admission worker-capacity, workspace
  or other no-effect refusal can release the exact attempt; its fingerprint
  remains bound and only an identical retry may acquire a new capability
  subject to current authority, limits and deadline. A pure
  completion-gate refusal may release the exact attempt; a completion request
  that persists independent-review state instead returns and retains the
  original `pending`/`verification_required` observation, not another
  admission of that request.
  Identical expired IDs fail closed with `receipt_expired`, conflicts remain
  conflicts, and IDs deleted before this change cannot be recovered. A receipt can include a
  Work-level `pending` result for owner reconciliation. An identical retry
  retrieves the original full receipt only while it is retained. After
  compaction it returns the appropriate expiry error described above;
  no missing result or expired fingerprint authorizes re-execution.
  A conflicting payload is rejected.
  Follow-up dispatch, Wait-Set registration and reporting use the authoritative
  IDs from the settled operation. Relay runs the owner calls under one owner
  gate. It reports an interrupted execution as `delivery_unknown` and
  reconciles any persisted Work intent without replaying an uncertain mutation.
  Rename and manual rollover extension arguments include a `call_id`. Their
  nested IDs share admission collision checks with local MCP receipts. An
  interrupted read-with-rebind must not return the inner rebind receipt as a
  successful read; if the outer result was not saved it reports
  `delivery_unknown` and allows a separate read without rebinding. Local
  reports persist delivery and can request an immediate relay wake.
  `reconcile_delivery` requests a wake and returns its acceptance separately
  from delivery. Codex model launches verify the selected daemon's exact
  home and non-secret account observation on the same connection before any
  thread start/resume or turn start, including promotion, rollover,
  automatic verification and wake delivery. The common client owns this
  binding; Core owns the effective thread provider's credential policy.
  A valid signed-out default-provider observation does not reject an explicit
  custom provider or a read of the local owner. Malformed/unavailable owner
  evidence and a changed frozen binding still refuse before dispatch.
  Authentication errors returned after a mutating RPC preserve the existing
  uncertain launch and original IDs; they never authorize redispatch.
  Historical receipts for the former pre-dispatch authentication refusal
  remain readable without applying that removed policy to new admissions.
- **Provider admission and wake.** The [Provider contract](CHATGPT_PROVIDER.md#22-native-single-turn-execution-and-streaming)
  owns upstream read/write budgets, pacing, cooldown and coalescing.
  Runtime observes admission/cooldown before starting dependent work.
  Provider sends a coalesced authenticated loopback wake on tracked Orch
  turn settlement. Relay continues periodic recovery if a wake is lost.
- **Static 6-tool core + disjoint extension slot** (uniform immutable MCP
  annotations `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false`):
  1. `orch_works` (`list | read | checkpoint | inbox`)
  2. `orch_work` (`create | promote | rebind_front | migrate_account | update_scope | cancel`)
  3. `orch_dispatch` (`register_worker | register_verifier | wait_set | wait_clear`)
  4. `orch_report` (`milestone | need_user | complete | fail`)
  5. `orch_catalog`
  6. `orch_call` (`lead_rollover`, `budget_extend`, `reconcile_delivery`, `relay_status`, `rename_session`, `operation_status`, `detach_work`)
- **Phased delivery split:**
  - **Slice 7A:** `chatgpt-provider` server `stream_status` observation +
    `mcp/termux-orch` (`Work Ledger`, `Typed Inbox`, `Wait-Set`, Tier 1–3,
    `F1->Fn` rebind, `Verifier` role & naming, project/title automation,
    `inject_and_notify` + `termux-notification`, Circuit Breaker, CI, `runit`
    supervision, `@TermuxOrch` connector registration, and live E2E).
  - **Slice 7B:** Automatic ChatGPT `L1 -> L2` context-limit rollover with
    generation fencing, detached long-running (`>10 min`) Shell worker
    `(pid, start_ticks)` watcher, and instant `codex-ext` `Stop` hook push
    into `termux-orch relay`.

## 7. Lead rollover, detached shell receipts, and wake pushes

- A ChatGPT Lead rolls over after a context-limit signal or a configured
  user-turn count, retaining the authoritative effective selection through
  the same owner contract as any other continuation. If selection cannot
  be established, reconcile with its owner or obtain an authorized explicit
  choice before any replacement; never inject into an unverified chat. Set `lead_rollover_turns` on `orch_work(create)`; the Work
  stores it in the budget. New Works default to zero, which disables the
  turn-count trigger. Existing Works retain their persisted threshold and
  older records without the field retain their legacy default. The runtime
  budgets its generated checkpoint and replay payloads at 32 KiB. For
  `input_too_large` on the active Lead it tries one bounded handoff in a
  fresh chat. A further size rejection records `payload_too_large` and
  pauses for the user. Rollover
  bootstrap and replay turns do not count toward the next
  generation's threshold.
- `orch_call(lead_rollover)` accepts `work_id`, optional `reason`, optional
  `checkpoint_md`, and an optional explicit fresh-chat `lead_model` with
  `lead_reasoning_effort`. The relay saves the requested change or
  continuity binding with the rollover intent before sending; an in-flight
  intent cannot be overridden. The new Lead adopts the owner-confirmed
  selection only after the original replacement is confirmed. A rejected
  bootstrap preserves the original binding and Inbox cursor. Ordinary
  wake, replacement bootstrap and Inbox replay use the same classification
  of positively rejected attempts, whether the reply is synchronous or
  recovered from the original durable lane. Known transient owner admission
  errors retain the same logical authorization and persist an absolute
  retry deadline on the rejected round before projection (at least 5s,
  honoring the bounded owner Retry-After and that owner's cooldown). Relay restart
  does not erase that deadline or repeat the old lane. Each due attempt
  uses a fresh lane, respects the existing Work wall/wake budget, and
  never consumes the Inbox for a rejection. A context rejection of the
  ordinary wake may authorize the bounded handoff above. Permanent
  selection, scope, authentication, stop or unknown rejection requires
  explicit user recovery; preserve the original binding/cursor and record
  a recovery notice. An accepted terminal failure is not a no-effect retry
  permission; an uncertain effect remains owned by its original attempt.
  An explicit initial Lead/participant launch refusal is returned to its
  caller, not silently reauthorized as a new automatic launch. An explicit
  new handoff can proceed only after the rejected round is projected.
  The relay saves the checkpoint and a durable intent before
  requesting the replacement. The Provider checks the live account against
  the pinned account before dispatch, passes that identity to CompletionClient,
  and sends within the Work's project scope, including unscoped chats. The
  relay confirms the replacement's exact terminal bootstrap receipt and
  persists the new generation, history and `lead.rolled_over` Inbox event.
  The common registration projector and title reconciliation finalize
  the new binding without delaying or expanding its frozen replay prefix.
  Manual rollover can
  return `pending` while the relay reconciles that transaction. A missing
  replacement ID is recovered only from the original Provider lane (or the
  original persisted Codex thread and assigned turn ID). If the owner
  cannot identify the effect, the original intent is retained and the Work
  pauses for user reconciliation. The relay does not scan other chats or
  resubmit the creation.
- Callers can fence a Work mutation with `expected_lead_generation`. Where
  accepted as a fence, `lead_ref_id` must also match the current Lead. A
  mismatch returns `stale_lead_generation`. In manual rollover the old
  reference is only a fence, never the new Lead binding. Omission preserves
  legacy callers.
- Replay starts at the saved `consumed_seq`, in ascending batches for either
  ChatGPT or Codex replacement. Wake and replay select the same verified
  contiguous prefix of the committed Inbox. Replacement replay freezes its
  upper bound at the immutable `lead.rolled_over` event sequence; subsequent
  registration, title and other events remain in the ordinary unconsumed
  Inbox, not an expanding bootstrap obligation. If that event is durable
  but the binding/cursor projection was interrupted, finish the exact
  committed transition without new model admission, even under a later
  pause, exhausted budget or terminal/cancelling state. Such states still
  prohibit new model effects. Never discard an already committed handoff
  or consume an uncompleted replay batch during terminal cleanup. A missing/malformed required event or
  unrepresentable first event blocks admission with a durable
  recovery notice, without skipping a sequence or advancing the cursor.
  The relay confirms the exact original
  accepted round and its durable successful terminal disposition before
  advancing the cursor or starting the next batch. The final replay is a
  substantive Lead round.
  An uncertain write remains pending for reconciliation against its original
  lane and marker. The existing Wait-Set stays in the ledger. A replacement
  effect cannot start while the previous owned round is unresolved; a manual
  request made during it records the intended handoff and defers admission.
  Context-limit error names alone do not release a possibly dispatched round;
  require positive pre-effect rejection or matching durable terminal failure.
- A Shell Worker accepts one of `command` or `prompt` with an optional
  `cwd`, or a `ref_id` identifying a verified receipt in the same Work's
  shell directory. The detached receipt writer publishes `<id>.meta.json`
  with its PID and Linux start ticks, an 8 KiB combined `<id>.output.log` tail,
  and an atomic `<id>.exit.json`. The relay settles against a matching exit
  receipt or against a vanished process identity after rechecking for exit.
- The relay accepts loopback `POST /wake` with the bearer token in the
  adjacent owner-only `wake.token` file. An accepted request schedules an
  immediate tick and increments `wake_pushes` in `/healthz`. Bursts can share
  a tick. The optional `codex-ext notify emit Stop` push uses the canonical
  relay service directory. An unavailable relay does not affect notification
  delivery.
