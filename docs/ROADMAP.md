# Roadmap: Remaining work and verification

This is the open implementation and verification backlog, not the active
contract or a deployment instruction. See [SPEC](../SPEC.md),
[ARCHITECTURE](ARCHITECTURE.md), [CURRENT](../CURRENT.md), and [INDEX](INDEX.md).
The complete earlier Stage 1/2 plans, detailed historical qualification
matrices, and retired Native-return work order are preserved at
[e99f1fe8:ROADMAP.md](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md). Do not revive retired routes,
duplicate controllers, or migrate historical experimental state solely to pass
superseded tests.

## 1. Current development priority

Reordered 2026-12-02 after the fresh-session admission, stream/presentation,
public-progress and AppHost lifecycle audits. Priority is **continuity and
effect correctness before latency or presentation**. The user's requirement
is real-time public commentary, public reasoning summaries and observed tool
activity, not live mutable final-answer text. Intermediate display groups may
close, reopen and merge within a single remote turn. Display labels such as
`Worked` or `Stopped thinking` are not a completion or cancellation signal;
the exact Android label and any internal server agent topology remain
unverified.

The following is a proposed work sequence, not evidence of implementation or
authority to deploy. Implement in an isolated worktree from the current
maintained lineage, with coherent dependency-closed checkpoints. Preserve
official Codex, existing protected state and independently functioning
companions. Do not revive the abandoned refactoring or retired local-tool
route. Prefer deletion and simplification of existing responsibilities to
new services, managers, ledgers or compatibility layers.

### 0. Contract and baseline (complete; no runtime changes)

The contract and baseline are established. Start the next implementation
session at stage 1, not with another whole-system redesign. Re-read AGENTS,
SPEC, the Provider and affected consumer annexes, CURRENT and actual source.
The [minimality acceptance gate](../AGENTS.md#minimality-is-an-acceptance-gate-not-a-preference)
is mandatory for each closure. The implementation plan does not authorize
a release. Use a separate worktree from the maintained current lineage;
preserve protected current data, not obsolete experimental behavior.

The official 0.172.0 no-daemon TUI Escape, exec SIGINT and disposable peer
exit probes all closed the same HTTP SSE stream without a distinct stop
request. The Provider contract preserves that native peer-closure
cancellation convention as a scoped stop *request*, not proof of user intent
or termination; a transport loss may also trigger it. Local display,
backpressure and inactivity failures are not cancellation intent. This
explicit limitation is not an invitation to build an alternate client or
a second cancellation controller. Actual daemon/client behavior and native
AppHost terminal proof remain stage-1 acceptance boundaries.

Baseline: maintained implementation `32906f9d`, live Provider
`b0080575` / sequence 90, official Codex 0.172.0. The measured Provider
source scope is 19 files / 18,076 lines including inline tests, compared
with 19 / 15,989 before the first refactor and 36 / 40,647 in the abandoned
refactor. These are reproducible tracked source counts, not production LOC
or a numeric budget. Review each production diff separately from tests and
measure actual owner/path/request changes. The previous fresh-session
trial had 10 paced reads and took 42.403 s; compare equivalent workloads
rather than extrapolate one timing. [CURRENT](../CURRENT.md) records the
private baseline manifest, counterexamples and native probes. No extra
production metrics service, ledger or enforcement framework is required.

### 1. Remote turn lifecycle and original-effect recovery (core first)

**Dependency direction correction, 2026-12-02.** Complete and independently
qualify official Codex CLI/Core → Provider → native ChatGPT AppHost before
accepting or further extending TermuxChatGPT or Orch. The existing 1E
checkpoint is retained as unaccepted downstream work, not an authority
for Provider design. Inspect the whole cumulative Provider diff, remove
optional-consumer responsibilities and speculative seams, simplify its
actual native admission/binding/delivery path, and run the core gates
without any optional service dependency. Only then adapt the consumers
to the accepted Provider contract. Move the nonessential connector
discovery deletion forward from stage 2 because it is on the ordinary
core admission path. No new execution manager, receipt store, event
service, caller-specific callback or compatibility runtime path. No
deployment on the basis of a downstream fixture PASS.

Implementation subject is the maintained stage-0 lineage, not the retired
refactor. The following is the implementation work order. The design
evidence is in CURRENT. Do not expand this closure into stages 2–5 or
another architecture project.

**Development checkpoint — core-first correction, 2026-12-02 (not a release).**
Resume branch `work/provider-lifecycle-20261202` in
`~/prj/codex-provider-lifecycle-20261202`, based on `172b5890`.
The earlier source checkpoints `76bda43c` (1A), `fe8832ce` (1B/1C),
and `5d9d89d6` (1D/1E) are retained in Git. Their local evidence is under
`~/.local/state/codex/verification/provider-structure-stage1*-20261202/`.
The prior consumer implementation is not an accepted authority or the
next work item.

The core-first correction deletes implicit MCP discovery/cache, the
unused execution-mode seam, the Orch-specific wake sender/CDP binding,
and duplicate pending-identity refinement. The Provider owns the pure
wire contract; optional consumers import it. The same existing binding
row records admission and discovered conversation identity and guards
terminal commit. Owner drop explicitly releases its file lock.
Measured active Provider production source (including the wire contract,
excluding archived code and explicit test modules): baseline 13,561
lines/19 files; prior checkpoint 14,011/20; corrected 13,787/19
(-224 from checkpoint, +226 from baseline). No new durable state or
runtime service. Both ordinary execution and explicit management remain
available. Optional consumers retain their own observation and wake policy.

A copy of only the Provider directory (no MCP or shared crates) passed
112 Rust tests under each umask 022 and 077, 33 JS tests, fmt/clippy and
the isolated official CLI fixture. One earlier concurrent reopen failure
was retained; an independent file-description probe demonstrated the
lease-release hazard, not its exact historical cause. The regression
test proves explicit owner release with a retained descriptor. Consumer
build checks qualify only the moved contract import, not consumer
behavior. Evidence:
`~/.local/state/codex/verification/provider-core-first-20261202/`.

**Development checkpoint — 1A–1D-only ownership review, 2026-12-02.**
Starting from `b48f9b7b`, remove the separate `PendingBinding`, secondary
chat lease, duplicate driver send/stream method, stored terminal outcome,
mutable recent-turn pointer and unused completion notification. The existing
session lease owns the pending write/refinement/commit; the row write
boundary enforces uniqueness across committed and pending chat/Core claims
before dispatch and protects attached rows from one-shot eviction. The
actual native lane remains the active remote-operation owner. Both HTTP
response formats use one send method, and only the explicit control adapter
constructs its plain-control identity. Both recorded-head and original-anchor
continuation share the later-turn proof and sync path. No new backend read,
service, state file, controller or consumer-specific workflow. Keep original
observation after a lost ACK reply without another ACK or native send; an
unknown result need not invent admitted identity, and preserves real errors
and Retry-After. Release the existing lease after the terminal write (or
retention of the pending intent), not after final HTTP delivery.

Measured active production source: 13,736 lines/19 files, −51 from the
core-first correction, −275 from the 1D/1E checkpoint and +175 from
`172b5890`. Explicit test source: 8,388 lines (+170 from `b48f9b7b`).
The isolated Provider copy passed 115 Rust tests under each umask 022 and
077, 33 JS tests, fmt, strict clippy and the installed official CLI fixture.
Evidence: `~/.local/state/codex/verification/provider-core-minimal-20261202/`.
Initial malformed-graph fixtures were corrected to supply actual head
nodes; the absent-head and unknown-later-turn refusals remain explicit
negative tests. No change to running services or protected rows.

**Authenticated core lifecycle scenario — PASS, 2026-12-02.**
Exact source `bc1f58c1`; isolated candidate binary, authenticated AppHost
profile, explicitly selected existing Project, official Codex CLI 0.172.0
through its normal Termux runtime adapter. Actual normal generation and
same-thread continuation completed. The persisted original intent and
admission identity were observed before a confirmed remote submission;
an actual CLI SIGINT at 5.417s interrupted that operation. Native outcome
was stopped and the original binding committed. AppHost restart removed
the local lane; exact remote graph observation recovered the stopped
operation. Graceful Provider restart preserved binding bytes and login.
The interrupted Core thread then resumed in the same remote conversation,
returning both exact context markers. The remote graph showed all four
original user anchors once, in order, in the same account and Project,
with gpt-6-2-thinking/max. Protected operating rows, process identities,
activation and main were unchanged. The owned test instance was shut
down gracefully; its login profile, Core history and evidence remain.
Private evidence:
`~/.local/state/codex/verification/provider-authenticated-stage1-20261202/`
(`qualification-state.json`, `AUTHENTICATED-SHA256SUMS`).
Initial harness failures (raw CLI launch without Termux runtime descriptors,
incorrect observer path, and a missed interruption window) are retained;
they are not reported as native execution failures or successful stops.

**Stage 1 acceptance review — REPAIR_REQUIRED, 2026-12-02.**
The exact unchanged product subject is `bc1f58c1`. Authenticated loss
recovery additionally passed: an owned isolated Provider was killed
after its original user anchor appeared remotely while its lane was
active (24.836s); the admitted pending row survived byte-identically
and both owner leases released. After restart the first observe returned
503 (body not retained), then exact original graph recovery returned
settled. Official CLI resumed in 8.812s with the exact lost-answer marker;
the same remote conversation held six original user anchors once, in
order, in the same account/Project and model/effort. This does not qualify
loss during the earlier fsync/ACK window or all native event sequences.

A separate actual GPT-6.2 Thinking/max session reviewed the cumulative
production diff, current source excerpts and evidence. Its final verdict
was REPAIR_REQUIRED (P0/P1/P2 = 0/9/4). Further local probes reproduced
ten findings (one real pre-invocation binary failure, seven P1 and two
P2 fixture counterexamples). Group the next bounded repair by existing
owner rather than patching every review label independently:

- Native owner: callback-wide suppression and last-assistant evidence
  overwrite can falsely settle; a delayed chat ID loses stop intent.
  Verify native event semantics before choosing the smallest state model.
- Admission: a known missing-rootfs failure returns 503 yet leaves an
  unadmitted intent, fencing the next request with 409. Distinguish proved
  nonexecution from uncertain ACK/effect; do not clear a possible effect.
- Binding: reconciliation discards a consistent newly observed chat ID
  and Retry-After; a simulated 257-row crash image silently excludes a
  protected binding by filename order. Reuse the existing row owner.
- Continuation: a recorded authoritative head is ignored when an original
  anchor exists (sibling branch accepted); a cycle at the anchor boundary
  is accepted; a compaction suffix containing only a machine abort can
  authorize retransmission of old human input. Fix the existing graph and
  successor proof, not a new resume engine.

Do not promote the review's proposed mandatory stream-status read without
qualifying the native concurrent-execution admission contract. Account
user-ID alias and direct-control validation concerns have no demonstrated
primary Responses failure; defer their broader policy/interface work.
Fixture results are not proof that every sequence occurs on actual AppHost.
The independent reviewer received source excerpts, not repository access.
No product edits, acceptance, deployment, consumer extension, or stages
2–5 work occurred in this verification. Preserve the confirmed normal,
stop, restart and crash scenarios. Repair only the demonstrated core
invariants, rerun their inverse counterexamples and affected gates, and
independently re-review before accepting 1A–1D.

Private evidence:
`~/.local/state/codex/verification/provider-authenticated-stage1-20261202/stage1-acceptance/`
(`stage1-acceptance-result.json`, `STAGE1-ACCEPTANCE-SHA256SUMS`).
Operating rows, activation, protected process identities and main were
unchanged; the isolated instance was gracefully shut down after review,
preserving its login profile and Core history.

**Core repair checkpoint — scoped repair PASS, 2026-12-02 (not stage acceptance).**
Starting from `a1e27c88` / product `bc1f58c1`, repair the ten reproduced
findings in the existing owners. Live and recovered completion share
ordered metadata evidence, including independent callback updates and
unchanged repeated snapshots; keep a delayed scoped stop until its native
identity arrives. Proven pre-invocation refusal and a visited unacknowledged
gate clear only the original intent; unknown ACK/effect stays fenced.
Close and drain accepted identity events at the native result/shutdown
boundary. Refine consistent observed identity and preserve actual retry
hints in the existing binding. Durably evict only disposable rows before
insertion at capacity; fail closed on conflicting/oversized storage and
failed directory sync. Prove recorded-head ancestry through the root,
reject sibling/cyclic/intervening branches, and require a genuine new user
after the latest matching compaction summary.

Three successive independent source-excerpt re-reviews returned
REPAIR_REQUIRED with 6, 3 and 2 concrete P1 findings respectively.
The last focused re-review returned PASS on the two remaining
counterexamples and identified no directly introduced regression.
All findings have inverse fixture coverage. The final exact isolated
candidate passed 119 Rust tests under each umask 022/077, 37 JS tests,
fmt, strict clippy, official CLI fixture and build. Earlier repair
revisions passed authenticated missing-rootfs refusal, stop, restart,
same-Core/chat/Project resume and actual post-submission SIGKILL recovery.
The immediately preceding revision repeated authenticated stop and
graceful Provider restart/resume, with exact markers and original/successor
anchors once in a 15-user-turn remote conversation. The final revision
completed the authenticated independent review turn; stop/restart and
SIGKILL were not repeated on that exact binary. Source reviewers did not
independently inspect the repository or verify test hashes. Their scoped
PASS does not replace the complete 1A–1D acceptance gate.

Using the same tracked src Rust/JS line-count method (before trailing Rust
test modules), stage-0 baseline / prior candidate / repaired candidate are
13,552 / 13,725 / 13,937 lines, all 19 files. The repair adds 212 lines
relative to the rejected candidate; no new persistent schema, state file,
service, execution controller, backend read, or optional-consumer change.
Preserve the conservative unknown result when native gate execution or
terminal outcome is unproved. Full core acceptance is still required before
1E or stages 2–5. No deployment, merge or activation. Protected operating
rows, activation, process identities and main remained unchanged; the
owned test instance was shut down gracefully.

Private evidence:
`~/.local/state/codex/verification/provider-authenticated-stage1-20261202/stage1-repair/`
(`repair-result.json`, `REPAIR-SHA256SUMS`, exact candidate diff, logs and
independent review answers).

**Stage 1 reacceptance — REPAIR_REQUIRED, 2026-12-02.**
Exact product subject `3ecf347c`, rebuilt from its Git tree. Rust 119
under each umask 022/077, JS 37, fmt, strict clippy, official CLI fixture,
build and document checks passed. Authenticated fresh/continued Core,
pre-admission SSE close, CLI SIGINT, AppHost/Provider restart, post-submission
SIGKILL/reconciliation, JSON detach, identical-input refusal, native
app-server interrupt, managed-daemon TUI Escape and exact resume passed
on that binary. Actual Core compaction completed, but the next user turn
failed 409 `native_context_mismatch`: native 0.172.0 wraps the raw summary
in a verified 400-byte handoff preamble; only the summary body matches the
stored digest. Captured-rollout planning counterexample and raw-body
positive control reproduce the cause (P1, 1C). Independent bounded source
review also identified the outer two-hour delivery limit dropping the
native owner before accepted identity drainage; a deterministic
accelerated-clock CDP fixture reproduces loss of a queued conversation ID
(P1, 1B/1D; not a live two-hour failure). Repair these existing owner
boundaries, not a new ledger/controller or arbitrary summary substring
match. Preserve historical context without authorizing historical user
effects as new ones. Full-source reviewer exceeded native message length;
its admitted unknown row remains fenced, with no replay/clear. The
bounded reviewer completed REPAIR_REQUIRED. Mid-ACK fault windows remain
synthetic-qualified. Exact evidence:
`~/.local/state/codex/verification/provider-authenticated-stage1-20261202/stage1-reaccept-3ecf347c/`
(`stage1-reaccept-result.json`, `REACCEPT-SHA256SUMS`). Product source
and protected operations unchanged; owned daemon/Provider stopped.
No stage acceptance, deployment, 1E or later-stage work.

**1A — One owner outcome (Page Driver → typed driver result).**
The existing `activeTurns` entry owns the original native execution and its
observations. Use one outcome discriminant: `rejected` (proven no initial
dispatch), `in_progress`, `settled`, `stopped`, `failed` (proven owner
failure), or `unknown` (possible effect, unproved outcome). Preparation
and stop intent are local facts, not remote outcomes. Derive any display
activity from the owner; do not maintain independent `generating`,
`settled`, `completedRemote`, `stopped`, `terminal_turn` and
`remote_settled` policies. Replace the send/observe/stop result builders
with one owner snapshot and one typed validation contract at the Rust
driver boundary. Unknown results retain real errors without claiming
positive admission or terminal evidence.
Use identity (lane, account, project, chat, submitted user and parent) and
typed reason/output availability; consumers must not re-derive terminal
state from booleans, errors or text. Retain actual Retry-After.
A local wait ending is not an outcome transition.

Installed AppHost's native `onComplete` distinguishes `reason: "done"`
(SSE [DONE] / websocket done after pending decode), `"eof"` and
`"aborted"`. The former is positive native end-of-stream evidence for
the exact operation, not a blanket success predicate. Require consistent
identity and terminal semantics; explicit remote stop/failure evidence
takes precedence. A still-active/partial message contradicts normal
settlement until reconciled. Proven completion with no final content is
output-unavailable, never a summary substituted as an answer. EOF,
aborted, unknown reason, premature termination, exhausted local/native
transport recovery, decode/delivery errors or callback absence do not
prove remote completion or failure. Preserve original identity and
accept later authoritative observations for that operation. Use the
AppHost's own resume/handoff/recovery, not another Provider resend or
resume controller. Validate actual authenticated terminal shapes; if
positive owner evidence is absent, return unknown, not a guessed status.
Do not use UI labels or an intermediate finished message as terminal proof.

**1B — Durable admission at the native dispatch boundary.**
Use the installed AppHost's awaited `beforeFirstDispatch` hook. The
actual lower HTTP helper waits for it, rechecks abort/identity before fetch,
and the initial stream path disables its retry loop when the hook is
supplied. Keep one initial invocation per original lane; use a one-shot
guard against a second initial dispatch. Native same-operation recovery
is distinct. Do not add separate prepare/cache/token/receipt machinery
or call an alternate backend. Existing native account/context/project/head
preflight remains in the Page Driver; resolve the exact account once for
dispatch and identity-bound reads, without status/user-ID fallback
overwriting the verified account. This is the identity prerequisite to
stage 2, not its broader admission optimization.

For ordinary Responses, retain the existing pre-invocation `PendingSend`
intent (lane, input digest/length, stable user anchor and target known so
far). It fences uncertainty even if a future native hook is absent or
ignored. Do not mark the planned parent as verified actual admission.
Reserve the existing lane before asynchronous preparation. The native
hook delivers its actual resolved admission identity over the existing
session/lane CDP binding route; atomically refine the same pending row
before returning a one-shot acknowledgement to the same captured CDP
generation/session/lane. Reuse an already identical durable admission
without another write. One bounded per-turn promise, no general ACK
store, second controller or detached reservation table. No extra backend
prepare/read. A failed write, rejected/expired gate, canceled pre-dispatch
lane or missing ACK cannot allow fetch on the qualified native path.
Qualify this hook on new AppHost generations using the existing native
acceptance boundary, not minified names or a second dispatch path.
If the hook is missing/violated, never infer successful admission or
clear the intent; reconcile possible effects, and refuse unqualified
dispatch. ACK means possibly dispatched, not remote acceptance. Never
send an ACK through a replacement host/session. A lost ACK reply does not
discard the original observation; retain any later verified identity or
result without sending again. Existing CDP multiplexing
supports a second evaluation while the first awaits; real AppHost
admission/abort remains an acceptance gate.

In the same row/lease preserve the actual wire user anchor and resolved
parent, request digest, account, project, chat (if known), and Core
binding. Only the actual native account identity verified at the existing
expected-account boundary qualifies; use the existing scoped account
resolution and reject ambiguity, not a guessed personal-org or user ID.
For a fresh handoff never borrow the old chat ID. Ordinary one-shot
Responses use their existing response-key namespace before dispatch.
Update the same pending row on the first consistent native conversation
ID, including incomplete delivery; identity evidence cannot be dropped
or overtaken by mutable text. Conflicting identity fails closed. Retain
the prior committed binding until the original successor settles.
Temporary utilities stay outside durable Core bindings, but use the
same no-replay native admission boundary.

Control sends use the same native owner and first-dispatch guard; the
existing MCP receipt/Orch dispatch intent owns durable caller admission,
not a new Provider operation ledger. Generate the single plain-control
wire user UUID in the explicit control adapter, deterministically from its
stable lane (domain-separated
existing SHA-256, UUID bits set correctly); preserve original identity when
proved, without requiring an unknown result to invent it. On a known chat, exact-lane recovery can use this anchor and
the pinned account/project/parent where known. Preserve current caller
receipt fingerprints and stable lane identity; no claim of exactly-once
raw control retries across restart without caller proof. Missing account
or chat identity after loss before first ID observation remains unknown;
do not scan unrelated chats, create a replacement, or redispatch.

**1C — One reconciliation/commit boundary (session + existing turn plan).**
Separate chat readiness from original-operation observation on the existing
control route. A chat-only readiness query returns ready/busy/unknown,
not an arbitrary last answer. A lane query must match all supplied
identities; local-only miss is not_found. On a missing/unknown tracked
lane, use at most a bounded on-demand account-scoped conversation graph
and stream-status read of its known chat. Read the original user anchor
and actual parent ancestry, validate graph bounds, branch, uniqueness,
identity and positive terminal evidence for the exact submitted segment.
The original segment ends at its proven terminal boundary, not any
later user's final response. IDLE/COMPLETE alone, a previous answer, a
partial report, incomplete/cyclic graph, ambiguous later turns, foreign
account/project/head or unknown status is not proof. Never serialize raw
private reasoning, hidden text or tool arguments in the observation.
After restart without native completion proof, require corroborated
terminal graph evidence; a final-looking string alone is insufficient.
Qualify exact normal/stopped/failed native graph markers; unsupported
shapes remain unknown. Reuse the same graph walker for continuation
ancestry and recovery, rather than parallel history-search heuristics.

Do not substitute the last visible assistant ID or last received message
for the authoritative graph head. On native verified completion, commit
the exact original operation and its user/parent anchor even if an exact
head is not yet known. Record a verified head when available, otherwise
defer head resolution to the existing next-continuation graph read; no
mandatory extra read on every successful turn. The binding retains the
minimal anchor only as needed to locate the exact original segment. If
new remote turns followed it, prove their ancestry/readiness and reuse
the existing missed-remote-turn sync; no guessed branch or duplicate
sync. No proven continuation head/anchor means no successor dispatch.

Replace separate row construction in `reconcile_pending_send` and
`TurnPlan::commit` with one compare-and-commit of the exact pending lane
through the existing session lease and row store. Retain request digest,
canonical projected prefix when available and authoritative identity/anchor;
clear only the matching pending operation on proven non-execution or
settled, reconciled submission. Proven stop/failure of a submitted
operation also preserves its original continuation evidence. Unproved
submission remains pending; a missing head fences the successor until
reconciled, not a reason to repeat or treat a known terminal as running.
A committed binding already represents a proved terminal operation; do
not store a second outcome discriminant there. Preserve readable current
schema-4 rows and their recorded prefixes; no retired-schema migration or
guessed old anchors. One row-write boundary enforces committed and pending
chat/Core uniqueness; no second chat lease or reservation namespace. Keep
row bounds/atomic fsync, corrupt-row isolation, Core write-once binding and
protected state, including attached rows with one-shot keys. Resolve previous-response and
compaction constraints without reintroducing alternate chat creation.

Commit before final publication, including when local output is unavailable.
Commit is not proof Core consumed all output. On resume, compare the
actual native transcript against the committed full prefix or exact
submitted-input digest; consume only its recognized local
assistant/reasoning history after the proved request, never retransmit it
as remote user input. Fold observed native history into the next local
digest. Require a genuine new user turn (not merely a machine abort
preamble or the same submitted input) before sending; reject unverified
prefix, local tool execution, conflicting previous-response ID or
ambiguous compaction. Verify this against actual native interrupted and
partially delivered rollouts, not a permissive string/prefix heuristic.
No automatically regenerated lost answer.

**1D — Cancellation and delivery lifetime.**
Remove `CancelTurnGuard`'s unconditional Drop stop and the bool-return
write helpers' conflation of peer close with deadline. Use the existing
Responses turn task for both SSE and JSON delivery, retaining the session
lease and owner observation through settlement or retention of pending
intent; release the lease before final output delivery. No separate executor,
parallel stream-send implementation or redundant completion event.
Only actual downstream peer closure triggers one scoped native stop
request under the stage-0 HTTP convention. Local timeout/backpressure,
projection or observer failure detaches/fails delivery; keep original
observation and persist any proven result within existing bounds, else
retain pending for later reconciliation. Prioritize already-available
terminal evidence before stop. Keep idle/total/keepalive policy at existing
boundary. A stop during preparation aborts the gate/startup signal; do
not install long-lived canceled-lane tombstones. Exact target selection
must not fall through to a recent turn or another chat; explicit all targets
the captured active set. Recheck current owner after awaited stop.
Native `stopCompletion` HTTP acknowledgement is not confirmation of
terminal stop; do not cancel its observation stream immediately on ACK.
Keep callbacks live on stop request/rejection, accept racing normal
completion, and observe until exact proof or bounded unresolved outcome.
Use `cancelStream` only for native transport disposal, not as remote
stop evidence. Prune only confirmed terminal/non-executed or safely
owned entries; do not turn eviction of uncertainty into readiness.

**1E — Direct consumers (deferred until core acceptance).**
In TermuxChatGPT, release the existing caller intent only on explicit
pre-dispatch proof; transport errors and in-progress receipts are not
execution results. In Orch `owners.rs`, relay participant settlement,
delivery, cancellation, dispatch reconciliation and rollover/replay must
consume the same typed owner state. Remove relay's lost-lane fallback
to chat-only latest answer and readiness inferred from !generating.
Keep the exact dispatch identity across retries and bounded remote
reconciliation; an attached session needs an identified original
operation, not a fabricated dispatch. Only confirmed terminal outcomes
settle workers/release reservations; completed-without-output is not a
successful task result. Retain existing pending marker/recovery ownership
and cooldown behavior; no new Work scheduler or polling loop.

Core implementation/review order: independently close 1A → 1B/1C → 1D,
then core sections 2–4;
only then 1E and optional section 5. No intermediate live deployment
is authorized by this work order. Delete old stop/settlement/row-write paths
with their replacement, not a parallel compatibility route. Stage 1
removes outcome-related summary/last-answer fallback; stage 3 owns the
remaining provisional-answer and progress projection redesign. Required
tests (synthetic expectations independent of implementation plus actual
producer/consumer):
- Native done with a valid final, done without publishable output,
  contradictory partial, EOF/aborted/unknown reason, private progress,
  error/recoverable/handoff/late completion, stop accept/reject/race and
  target mismatch, missing native handle; no fake success or wake.
- Real gate ordering: before fsync/after fsync before ACK/ACK loss/after
  native dispatch; abort/timeout/stale generation, duplicate gate and
  sibling lanes. Verify no initial fetch on rejected gate, one native
  initial send, preserved native same-operation resume. Test actual
  AppHost (the current exact-source helper and synthetic CDP fixtures
  only establish feasibility), and no new mandatory remote requests.
- Lost/new chat ID, adjusted parent, fresh handoff, conflicting account,
  actual graph head different from visible answer, selected-branch
  change, prior answer/interim/active/unknown status, pending readback
  after AppHost/Provider loss; exact original binding or fail closed,
  no second effect, no unrelated row change.
- Native CLI/TUI/app-server and daemon interruption, JSON/SSE close,
  output deadline/idle, stop race, partial transcript and exact resume,
  no-new-input duplicate guard, compaction, current protected rows and
  unrelated lanes. Verify actual remote result and Core continuation,
  not a local error/receipt alone.
- After core acceptance, direct MCP and Orch exact owner settlement, readiness, repeated receipt,
  unknown delivery, cancellation, wake/rollover and attached participant;
  read/cooldown/request count, production diff, deletion and state-owner
  comparison. Preserve the earlier counterexamples and verify their
  intended inversion, not merely their existing PASS counts.

### 2. Admission, identity and selection (highest)

- Connector discovery removal moved into the core-first closure above.
  Retain explicit management and optional concise guidance.
- First qualify the Provider's own account/project-resolution and creation
  authority for Responses and explicit control operations. Later consumers
  use this existing contract, without driving new Provider workflow
  policy or duplicating its selection/creation logic. Reuse a verified bound
  account/project ID; resolve an unresolved name completely and safely,
  preserving exact-case preference, ambiguity and error propagation.
  Do not silently fall back to an unprojected chat. Define freshness and
  scope at the source rather than add a generic cache or stale fallback.
- Preserve explicit model/effort, existing-session intent and latest
  eligible reasoning choice only when genuinely omitted across direct,
  Responses, daemon and delegated paths. Request slug is not actual
  picker/engine proof. After eliminating avoidable calls, qualify actual
  read/send admission under burst/concurrency, full refill, shared
  Retry-After and account changes. Fix necessary scheduling at the
  existing transport gate; do not simply increase quotas/timeouts.
  Compare actual new-session and resume request counts and latency against
  the sequence-90 evidence (10 paced reads, 42.403 s in one fresh trial);
  no universal wall-clock target from that one observation.

### 3. Progress-first native streaming (high)

- Feed decoded and update callbacks through one semantic normalization
  boundary; deduplicate equivalent observations by source identity and
  revision, not callback choice or text equality. Preserve independent
  repeated calls/messages, source order and known revisions. A usage-only
  or unknown event must not suppress recognized later events. Only
  explicitly user-public commentary and public reasoning summaries/titles
  are eligible; no raw/private reasoning, hidden content, tool arguments
  or synthetic reasoning.
- Publish observed public progress as soon as the native client permits,
  without waiting for a long mutable item or final draft to complete.
  Use sequential native commentary and reasoning-summary presentation
  units; qualify corrections and revisions within the native item's
  lifetime, not unsupported interleaving of concurrently open items.
  Retain distinct call/result identities and observed request, success,
  failure or unknown semantics; no invented running/completed status and
  no local function-call execution for already-remote tool observations.
- Coalesce only superseded mutable snapshots within safe ordering
  boundaries; do not let committed events overtake earlier meaningful
  events or silently drop committed/terminal effects. Bound memory,
  backpressure and idle accounting without treating local keepalive or
  display failure as proof of remote progress/failure. Use native
  detailed history rather than a separate transcript ledger.
- Buffer mutable final candidates until genuine remote settlement; emit
  the authoritative final answer once. Remove live aggregate-answer
  publication, forced provisional completion, correction notices,
  string-based cross-message stripping and summary-as-answer fallback.
  Preserve deliberate repeated content and server-confirmed multi-part
  final text. An explicitly delivered interim public report is progress;
  a still-mutable final candidate is not. Never synthesize a final answer
  from a public reasoning summary. Preserve exact structured/utility/
  compaction output and the emitted native continuation contract.

### 4. Native-first presentation (high)

Repair the existing projection's grammar/context and local failure boundary,
not its tag list alone. See [presentation follow-up](#11-deferred-codex-presentation-improvements).
This layer must be pure and bounded, keep code and ordinary Markdown literal
where appropriate, retain values/labels/links/order, and not block following
prose or change remote outcome. Use official Codex's existing supported
Markdown, tables, lists, code, math and diagram rendering after verification
of the actual native version. No new renderer service, arbitrary script,
or changes to official client files.

### 5. MCP request isolation and measured concurrency (conditional high)

The observed long synchronous Shell request blocked another request in the
same MCP path. Separately, the AppHost work-group transitions reproduced with
an independent observer and sequential, successful tool calls; therefore
do not attribute that UI behavior to MCP serialization. Trace and measure
tunnel ingress, stdio dispatch, effect owner and receipt before any change.
Remove only unnecessary transport serialization for independent requests;
retain bounded admission, complete single-writer JSON-RPC frames, stable
call-ID deduplication and owner-specific effect serialization. No task DB,
second scheduler or blanket async rewrite. If the upstream tunnel is the
actual limit, report that boundary rather than adding ineffective parallel
machinery. Qualify duplicate/unknown delivery, long-plus-short independent
requests, same-owner conflicts, timeout, restart and isolation across MCPs.

### 6. Integrated acceptance (required before publication)

- Independently review each dependency closure against actual source and
  counterexamples, then the combined candidate. Verify source/lint, bounded
  synthetic fault tests and native consumer behavior. Preserve unchanged
  admitted evidence; no PASS based solely on test counters or mock
  acknowledgement. Include before/after architecture and request metrics,
  not only net lines. Remove obsolete code/tests/docs together.
- Real authenticated official CLI/TUI/app-server: new and resumed ordinary
  sessions, both entry directions, explicit selection, multiple turns,
  long/mixed output, compaction, repeated and failed MCP calls, independent
  concurrent lanes, exact utility/JSON output and corrupt-row isolation.
  A long (at least ten-minute) multi-call public-progress trial with interim
  reports must show all observed events in order, no early terminal,
  no duplicate remote dispatch or final answer, and an exact final native
  transcript/`-o` result. Compare native AppHost public screen and receipt
  timeline without blocking the MCP being measured. Verify normal screen
  and Ctrl+T detailed history; physical pixels/clipboard remain separate
  from tmux evidence.
- Test stop acceptance/rejection/race, downstream disconnect/backpressure,
  missing/reordered callbacks, unknown server status, original-effect
  recovery after restart, and remote settlement with local output failure.
  Verify real continuation identity, pending resolution, no repeat effect
  and untouched unrelated rows/processes. Loaded Orch owner-result consumers
  affected by this change must pass before their release; full separate
  orchestration qualification remains below.

### 7. Release and operations (separate final gate)

Exact-subject source/CI/Bionic, authenticated acceptance, signed public asset
readback, authorized idle activation, operating smoke tests and actual
compatible rollback/return are separate boundaries. Do not publish or
activate from this plan alone, or deploy every intermediate checkpoint.
Use one integrated qualified candidate and only affected components;
preserve Wrapper bytes, upstream selections, protected accounts/sessions
and unrelated services. Update ARCHITECTURE/README when behavior changes
and CURRENT only when exact evidence is acquired.

### 8. Subsequent work

Full authenticated orchestration (connector attachment, Wait-Set, automatic
wake/continuation, typed results, bounded parallel roles, restart and
owner reconciliation), concurrent upstream session handoff, external
clients/physical-device checks and remaining upstream qualification retain
their earlier criteria below. A read-only monitor can later compose
existing status interfaces without execution or state ownership.

## 3. Phase 2.6 — Read-only Upstream Discovery and Qualification

The manual 0.171.0 canary and Termux qualification were historical successful
checks. Keep upstream discovery read-only and independent of normal launch;
the restricted physical-device promotion gate is deferred. Preserve official
archive/digest, actual adaptation, 16 KiB ELF and no-user-state mutation gates.
[Earlier plan](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#3-phase-26--read-only-upstream-discovery-and-qualification).

## 7. Follow-Up Verification: Session Handoff and `session_index.jsonl`

Historical authenticated RPC handoff preserved the UUID and unrelated source
turn; launcher handoff passed for idle source and rejects busy source.
Concurrent launcher handoff remains open. Verify writer release rather than
unsubscribe ACK, context, unaffected other source thread, and all four
thread-list/read/TUI/exec-resume lookup boundaries after rename/delete.
Do not override upstream account policy or regenerate session indexes from
guessed metadata. [Detailed historical criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#7-follow-up-verification-session-handoff-and-session_indexjsonl).

## 8. Remaining operational and physical verification

- Actual TUI screen/transcript, native clipboard and natural interactive exit
  on the current candidate. Earlier Termux /copy proof retains its scope.
- External Remote Control client pairing.
- Restricted physical-device promotion gate, actual 16 KiB kernel execution,
  physical power loss (prior Termux force-stop recovery is not power loss).
- AppHost shutdown/descendant reaping on other Android devices.
- Exact signed asset readback, idle activation and compatible rollback on
  disposable state before any authorized live switch. Previous-generation
  links alone are not rollback proof.

### Slice 7 long-term authenticated checks

Natural-language delegation with trusted caller-chat attribution; ordinary
Codex ChatGPT tool selection across models; intermittent pinned account
unavailable; public reasoning-summary and missing-final-output turns (never synthesize an answer); repeated
input-too-large handling and bounded fresh-chat handoff; same-ledger
MCP/relay upgrade and restart without repeated effects. Preserve original
uncertain outcomes; no requirement to implement compatibility with retired
experimental layouts. See [historical test criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#slice-7-long-term-authenticated-checks).

## 10. ChatGPT Provider native tool return and structured context

The historical Native-return/local-function route is retired. Active
MCP Single-Turn remains the owner path. Keep the applicable approval boundary,
actual tool-effect/receipt, account/project, input-prefix, compaction and
parallel-lane tests. Do not reimplement retired execution paths or claim old
Native-only thresholds prove the active MCP path.
[Historical plan](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#10-chatgpt-provider-native-tool-return-and-structured-context).

## 11. Deferred Codex presentation improvements

Sequence 89 restored live final-answer snapshots and late-progress
interruption and passed its specific authenticated CLI/TUI cases (CURRENT).
The user subsequently clarified that public work progress, not mutable final
text, must be live. The forced provisional final and re-output are therefore
superseded as a planned behavior, not yet a changed runtime. Keep the
qualification evidence historical; see stages 1, 3 and 4 above.

The real 10,518-character report remained entirely unconverted; an indented
nested card reproduced the same failure, and equivalent unindented input
converted. The previous renderer/fixtures from the abandoned refactoring
did not solve this counterexample. The intended repair is context-aware
recognition and construct-local recovery: malformed/incomplete or unsupported
display constructs must not expose internal display source or swallow
unrelated following text. Preserve intentional literal tags inside code and
ordinary unknown non-display markup. Use one deterministic, bounded static
projection, with exact-output bypass and no execution of model code.

Build a comprehensive gallery at the actual producer/consumer boundary:
text, titles, captions, badges, rows/boxes/cards/grid, dividers/spacers,
nested blocks/loops/conditionals, tables, lists/checks, values/links,
charts/SVG/math/diagrams, media/static controls, unknown expressions,
malformed/incomplete elements and mixed Markdown/code. Include the exact
failed report and variants of indentation, revisions, escape boundaries
and output bounds. Preserve all supplied semantic data and explicit
unsupported/unresolved fallbacks. Check the official installed client's
native features first (including verified message consolidation if
needed for genuine progress revisions); do not restore a provisional
final-answer path merely because it is possible. Test real native
rendering, not merely absence of tag strings. Use static fixture
reproduction and authenticated mixed output, exact settlement and
resume with the committed local transcript. Physical display/clipboard
and richer external UI are separate; no second renderer/executor.

[Historical Phase 1/2 criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#11-deferred-codex-presentation-improvements).

## 12. Codex oai-mem-citation leak and cross-entrypoint memory boundary

The historical profile mitigation disabled upstream memory injection for
ChatGPT-backed sessions. Retain the single-memory-authority principle;
verify actual current profile before claiming mitigation is still active.
If a raw citation is reproduced, fix the owner boundary rather than adding
scattered content filters. No runtime profile change is authorized here.
[Historical diagnosis and mitigation](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#12-codex-oai-mem-citation-leak-and-cross-entrypoint-memory-boundary).
