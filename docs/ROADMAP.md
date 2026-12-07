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

Updated 2026-12-07 after signed A6.2 activation, bounded live166 CLI/TUI
and accepted G1/T1/V1 maintained-test integration.
Priority is **continuity and effect correctness, minimal remote network traffic,
and a slim single-owner adapter that preserves live Codex TUI streaming**.
The user's re-established UX requirement is **both real-time public progress
(commentary, public reasoning summaries, observed tool activity) AND live
visible answer streaming in Codex TUI** — waiting only for the settled final
answer is unacceptable for interactive usability. Intermediate display groups
may close, reopen, and merge within a single remote turn; display labels such
as `Worked` or `Stopped thinking` are not a completion or cancellation signal.

Stages 1 and 2 landed in sequences 92 and 93 (`71cbbf65`), and sequence 96
(`f53f61a3`) completed the post-sequence-93 slimming and presentation closure:
removing the ~335-line `PF` shadow graph reducer from `page_driver.js`,
eliminating same-lane continuation `GET /models` calls, serializing scoped `/me` probes,
removing retired `StreamEvent::ToolCall` dead code, and landing Stage 4
frame-indentation and construct-local malformed presentation recovery (`D1`/`D2`).
Sequence 159 simplified turn settlement and isolated display projection, and
sequence 161 (`b78eaa4c`) unified project routing deadlines with durable
unresolved-creation fencing (`BINDING_READER_LEVEL=2`) and completed
presentation/stream decoupling. Parallel MCP transport shipped in `25e85156` /
`e461c7a1` (`tunnel-client` `v0.0.22` seq 75) via upstream-preserving native
`http-streamable` over private `0600` Unix domain sockets (`10` concurrent
slots per worker, zero upstream transport/dispatcher patch).

ABC-174 ([PR #38](https://github.com/humtr/codex/pull/38), `ba31cee9`)
landed the Provider turn/output adapter and preflight/guidance changes,
Codex polling and Wrapper reliability corrections, and Shell receipt
regression coverage without an additional Shell release. Ordinary local
regression and CI qualification, signed publication and device activation
are recorded in [CURRENT](../CURRENT.md): official Codex 0.174.0, Wrapper
162, codex-ext 84, TermuxCodex MCP 76 and Provider 163. The authenticated
Provider/MCP fresh-and-continuation smoke also passed at its own boundary.
A6.2 independently accepted (R4 recheck 0/0/0), signed Provider 166
`bf95db0f` is active with Wrapper166. Bounded live166 subsequently
qualified one warm-profile official CLI tool turn and same-UUID TUI
continuation with visible answer prefix, exact output and natural exit.
G1's three focused FRAME_GAPS obligations were integrated by T1 and
independently accepted/merged by V1 on `83455a06`; ordinary CI passed.
No new product or build inputs changed and no release was needed.
The native progress and thread-list filter changes remain signed and active.
See [CURRENT](../CURRENT.md) for exact subjects and evidence. Do not reopen
accepted paths without a demonstrated defect; the original O1 incident,
cold/warm request metrics, remaining entrypoint cases, authenticated
destination-account continuation and external/physical boundaries are open.

### Current dependency order (qualification backlog)

- **O2 — original missing output / result delivery:** reconcile original
  W2 and G1 receipts without replay; use O1's scoped metadata-only
  observation design and distinguish effect, receipt, result handoff,
  Native decode/terminal, public projection, selected graph and UI.
  A first positively proved failed owner, not a missing log line, is the
  basis for correction. No raw traces, bodies, private thoughts, auth
  material, production logging, polling, forced final, retries or second
  ledger. At most one isolated harmless live fixture if existing scoped
  observability and a healthy explicit profile permit; no real fault
  injection. If no defect is proved or the incident is not reproduced,
  preserve unknown upstream boundaries, make no product change and proceed.
- **L2 — latency and network:** cold/warm fresh/resume latency and exact
  Native REST counts, separate from loopback HTTP/SSE counts; minimal real
  requests, isolated fault/429/burst/cooldown cases, no concurrent
  multi-profile cold starts.
- **L3 — remaining real consumers:** official CLI/TUI and direct
  Control/MCP, mixed presentation/exact output, storage/continuation and
  stop/recovery. Reuse live166 and G1/T1/V1 where applicable; minimum
  justified sequential harmless live tests; no destructive injection into
  real user jobs.
- **H1 — destination-account handoff:** authorized disposable owned
  continuation, actual UUID/history/binding/model/effort consistency.
  The prior workspace diagnostic is not success. Preserve unrelated
  state; no silent account switch or multi-profile cold start.
- **S1 — operational reliability:** signed asset/readback, compatible
  rollback/return and restart/recovery, isolated by default; no needless
  live cutovers.
- **A1 — independent integrated audit:** close scoped obligations against
  actual evidence or state remaining unknowns.
- **E1 — external/physical:** Android screen/clipboard, external Remote
  Control pairing, actual 16 KiB kernel/power loss/other devices and
  restricted promotion require operator or real external evidence.
  Orch Slice7 authenticated E2E remains excluded, not implicitly qualified.

Across these boundaries, G1's local Keep/Tail order algebra proves final
ordered state within its premise, not intermediate wire equivalence,
emitted-prefix identity, digest or execution outcome. The 165888-case
fixture couples parity seed with the tested sequences; do not claim
all seeds/schedules or blanket exhaustive product/operations coverage.
Choose reachable classes and targeted meaningful interactions, literal
or independent oracles, actual assertion execution, and stage-specific
negative controls. Reuse unchanged proof and existing owners/contracts;
no new persistent verification framework.

A demonstrated product invariant failure warrants the smallest correction
at its first failed owner and fresh independent review. After clean
acceptance, ordinary merge/CI, sign only the changed affected component,
verify public key/artifact/hash and compatible readers, then separately
authorized safe idle activation/reconnection, bounded real tests and
independent final confirmation. A session dependent on the service being
replaced cannot own its cutover: use a supported durable non-target owner
or retain staged state and report the blocker. Test/doc-only closures
merge/CI without release or restaging identical product. Distinguish
verification, publication, installation, running activation and live
evidence; this roadmap is neither activation authority nor a session
dispatch ledger.

### 0. Contract and baseline (complete; no runtime changes)

The contract and baseline are established. Start at the next unresolved
acceptance boundary, not with another whole-system redesign. Re-read AGENTS,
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

### 1. Remote turn lifecycle and original-effect recovery (highest; design fixed)

**Status (2026-12-07): Core Stage 1 and subsequent slimming shipped; ABC-174 changes and independently accepted A6.2 are active in Provider 166 (`bf95db0f`).**
Core Stage 1 lifecycle, `beforeFirstDispatch` admission gate, single
`commit_pending` boundary, compaction handoff integration, `Delivery`
cancellation lifetime, and shared `chatgpt_control.rs` consumer contracts
shipped in sequences 92 and 93 (`cd3cb1e6`, `71cbbf65`). Sequence 96
(`f53f61a3`) removed the ~335-line `PF` shadow graph reducer inside
`page_driver.js` (`recordMessage`) and replaced it with a minimal linear
fast-path (0 extra REST reads on normal turns) that fails closed to `unknown`
/ existing `originalSegment` recovery on contradictory or non-linear stream
evidence. Retain the historical Stage 1 design specification below as reference.

**1A — One owner outcome (Page Driver → typed driver result).**
The existing `activeTurns` entry owns the original native execution and its
observations. Use one outcome discriminant: `rejected` (proven no initial
dispatch), `in_progress`, `settled`, `stopped`, `failed` (proven owner
failure), or `unknown` (possible effect, unproved outcome). Preparation
and stop intent are local facts, not remote outcomes. Derive any display
activity from the owner; do not maintain independent `generating`,
`settled`, `completedRemote`, `stopped`, `terminal_turn` and
`remote_settled` policies. Replace the send/observe/stop result builders
with one owner snapshot and parse it once at the Rust driver boundary.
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
send an ACK through a replacement host/session. Existing CDP multiplexing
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
existing MCP receipt owns durable caller admission,
not a new Provider operation ledger. Generate the single plain-control
wire user UUID deterministically from its stable lane (domain-separated
existing SHA-256, UUID bits set correctly); return original identity in
every result. On a known chat, exact-lane recovery can use this anchor and
the pinned account/project/parent where known. Preserve current caller
receipt fingerprints and stable lane identity; no claim of exactly-once
raw control retries across restart without caller proof. Missing account
or chat identity after loss before first ID observation remains unknown;
do not scan unrelated chats, create a replacement, or redispatch.

**1C — One reconciliation/commit boundary (session + existing turn plan).**
Separate chat readiness from original-operation observation on the existing
control route. A chat-only readiness query returns ready/busy/unknown,
not an arbitrary last answer. A lane query must match all supplied
identities; local-only miss is not_found. Non-local lane recovery uses bounded
account-scoped stream-status and conversation graph reads of the known chat.
An active lane requires the admitted identity to request recovery. Read the
original user anchor and actual parent ancestry. Validate graph bounds, branch,
uniqueness, identity and positive terminal evidence for the exact submitted segment.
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
minimal anchor only as needed to locate the exact original segment. A
verified committed terminal does not require re-proving its display
completeness on that read; an ambiguous active head still fences. If
new remote turns followed it, prove their ancestry/readiness and reuse
the existing missed-remote-turn sync; no guessed branch or duplicate
sync. No proven continuation head/anchor means no successor dispatch.

Replace separate row construction in `reconcile_pending_send` and
`TurnPlan::commit` with one compare-and-commit of the exact pending lane
in the existing row store. Retain request digest, canonical projected
prefix when available, remote outcome and authoritative identity/anchor;
clear only the matching pending operation on proven non-execution or
settled, reconciled submission. Proven stop/failure of a submitted
operation also preserves its original continuation evidence. Unproved
submission remains pending; a missing head fences the successor until
reconciled, not a reason to repeat or treat a known terminal as running.
Use the smallest
terminal discriminant and origin fields necessary in the existing binding,
not another file or ledger. Preserve readable current schema-4 rows and
their recorded prefixes; no retired-schema migration or guessed old
anchors. Keep row bounds/atomic fsync, corrupt-row uniqueness, Core
write-once binding and protected state. Resolve previous-response and
compaction constraints without reintroducing alternate chat creation.
Verified manual compaction enters this same lifecycle after Core persists
the independent summary. Remove the release-91 handoff-only stream,
graph predicate and binding writer together. Preserve original pending rows
without converting unverified legacy intent into admission. Before activating
the next Provider, qualify the supervisor's reader-level fence with the
exact installed binaries. Qualify any compatible signed fallback
independently before selecting it.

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
lease and owner observation while appropriate; no separate executor.
Only actual downstream peer closure triggers one scoped native stop
request under the stage-0 HTTP convention. Local timeout/backpressure,
projection or observer failure detaches/fails delivery; keep original
observation and persist any proven result within existing bounds, else
retain pending for later reconciliation. Prioritize already-available
terminal evidence before stop. Keep idle/total/keepalive policy at existing
boundary. A stop during preparation aborts the gate/startup signal; do
not install long-lived canceled-lane tombstones. Exact target selection
must not fall through to lastTurn or another chat; explicit all targets
the captured active set. Recheck current owner after awaited stop.
Native `stopCompletion` HTTP acknowledgement is not confirmation of
terminal stop; do not cancel its observation stream immediately on ACK.
Keep callbacks live on stop request/rejection, accept racing normal
completion, and observe until exact proof or bounded unresolved outcome.
Use `cancelStream` only for native transport disposal, not as remote
stop evidence. Prune only confirmed terminal/non-executed or safely
owned entries; do not turn eviction of uncertainty into readiness.

**1E — Direct consumers and acceptance.**
In TermuxChatGPT, release the existing caller intent only on explicit
pre-dispatch proof; transport errors and in-progress receipts are not
execution results. Keep the exact dispatch identity across retries and bounded
remote reconciliation. A terminal owner outcome settles the caller receipt.
Preserve the existing pending marker, recovery ownership and cooldown behavior.

Implement/review dependency closures in order 1A → 1B/1C → 1D/1E; no
intermediate live deployment. Delete old stop/settlement/row-write paths
with their replacement, not a parallel compatibility route. Stage 1
removes outcome-related summary/last-answer fallback; stage 3 owns the
remaining provisional-answer and progress projection redesign. Required
tests (synthetic expectations independent of implementation plus actual
producer/consumer):
- Admitted, matching Native done with a valid final or ordinary empty/partial
  output; genuine terminal/identity contradiction, EOF/aborted/unknown
  reason, exact-output delivery error, private progress,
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
- Direct MCP exact owner settlement, readiness, repeated receipt,
  unknown delivery and cancellation;
  read/cooldown/request count, production diff, deletion and state-owner
  comparison. Preserve the earlier counterexamples and verify their
  intended inversion, not merely their existing PASS counts.

### 2. Admission, identity, selection, and minimal network traffic (shipped)

Sequence 93 shipped connector discovery removal, native account resolution,
shared in-flight reads, and live picker selection. Sequence 96 eliminated
`GET /models` for graph-proven same-lane continuations, including recognized
effort changes, and serialized scoped `/me` fallback probes under the shared
read budget. Exact request-count tests cover fresh, continuation, lane-switch,
utility, status, and recovery paths. Fresh picker-dependent selection and
complete pinned project-name pagination retain their required reads.
The [Provider contract](spec/CHATGPT_PROVIDER.md) defines request budgets and
the project creation observation boundary.

Remaining L2 qualification covers project deadlines during cold AppHost startup,
burst admission and shared cooldown, and measured fresh versus resumed
Native REST counts and latency (not the loopback HTTP/SSE request count).
The sequence-90 trial recorded 10 paced reads and 42.403 s for one fresh start. Compare equivalent workloads.

### 3. Live streaming consolidation and Provider slimming

Sequences 96 and 159 shipped single-owner stream normalization, removed the
retired tool-call route, and restored live answer prefixes alongside public
progress. A6.2 and accepted G1/T1/V1 cover the scoped single-item phase,
source-ID order, active-exact revisions/withdrawal and intermediate wire
histories in maintained tests. Live166 covers bounded warm-profile public
progress and ordinary exact marker/continuation. Broader actual mixed
presentation/exact-output and recovery cases remain L3 work under the
[Provider contract](spec/CHATGPT_PROVIDER.md). See §6 and §8.

### 4. Native-first presentation

Sequence 96 shipped frame-aware indentation, construct-local malformed
recovery, and depth bounds. Sequence 159 isolated projection failures.
The [presentation follow-up](#11-codex-presentation-qualification) tracks
remaining verification at the official client boundary.

### 5. MCP request isolation and measured concurrency (shipped)

**Status (2026-12-04): Shipped via upstream-preserving UDS `http-streamable` (`25e85156`, `tunnel-client` `v0.0.22` `e461c7a1` seq 75).**
The three MCP workers (`termux-{shell,codex,chatgpt}`) run as direct
`runit` services serving stateless parallel Streamable HTTP over private `0600`
Unix domain sockets (`crates/mcp-kit::serve_unix_http`, bounded to `10`
concurrent `tools/call` slots per worker, returning JSON-RPC `-32001` on
saturation, zero new external crates), consumed directly by upstream
`tunnel-client` `v0.0.22` `http-streamable` (`mcp.max_concurrent_requests: 10`)
with zero patches to upstream `pkg/mcpclient` or `pkg/dispatcher`. Legacy
standalone stdio (up to 4 concurrent `tools/call` slots) remains supported for
direct CLI invocation and unmigrated configs.

Live Android verification confirmed `peak_overlap=10` on local 10-way UDS
bursts (`12`-way rejects `2` with `-32001`), `dispatcher_worker_pool_capacity=10`
and `/readyz=ready` across the MCP tunnels, and live ChatGPT connector 5/8/10/20-way
tests completing cleanly (`5`-per-wave external ChatGPT cloud connector fan-out
boundary observed; see [CURRENT.md](../CURRENT.md)). Retain stable `call_id`
deduplication, owner-specific effect serialization, and zero task DBs or second
schedulers.

The three MCP archives now use one signed release manifest. Each worker
retains its own archive digest, download selection, installation floor and
service. See the [delivery contract](spec/DELIVERY.md#stage-2-lightweight-signed-releases-and-bootstrap-trust-slice-1).

### 6. Integrated acceptance (required before publication)

ABC-174 source, local ordinary regression, CI, signed release and activation
are complete. A two-turn authenticated Provider/MCP smoke is qualified.
A later ordinary official Codex 0.174.0 fresh CLI and same-UUID TUI
continuation passed, including exact `-o` agreement, visible streaming and
natural exit. The earlier read-only sandbox attempt remains a recorded
unsupported-mode result. The native progress candidate passed start/end
projection and final output in authenticated official CLI. Physical screen
and clipboard verification is open. Signed A6.2 activation, live166 and
independent G1/T1/V1 add the bounded evidence described in [CURRENT](../CURRENT.md);
the general gates below remain requirements for future candidates,
not a requirement to rerun already qualified unchanged paths. Neither
ABC-174 nor A6.2 activation waives the unqualified boundaries.

- **Local-first, minimal live-account verification discipline:** Qualify
  source/lint, bounded synthetic fault tests, exact per-turn REST request
  count assertions (fresh, continuation, utility), and mock-Provider official
  Codex CLI acceptance completely offline/locally before touching any live
  account. Never run concurrent multi-profile cold starts or repetitive live
  smoke loops on real accounts. Reserve authenticated live checks for a
  single integrated candidate on one designated healthy profile, started
  sequentially with minimal turns.
- Independently review each dependency closure against actual source and
  counterexamples, then the combined candidate. Preserve unchanged admitted
  evidence; no PASS based solely on test counters or mock acknowledgement.
  Include before/after production LOC, structural owner/branch complexity, and
  exact REST request counts. Remove obsolete code/tests/docs together.
- On the final integrated candidate (single designated healthy profile), verify
  remaining real authenticated official CLI/TUI and direct Control/MCP
  boundaries: fresh/resume, live progress and answer streaming, mixed
  presentation, exact `-o` agreement, storage/recovery and untouched
  unrelated bindings/processes. Reuse applicable live166 and other proof;
  distinguish actual external UI and account handoff.

### 7. Release and operations (separate final gate)

ABC-174 signed publication and activation are complete; all three Provider
health checks pass. The operator closed the seven pre-cutover local entries
by deletion. Their remote outcomes remain unknown. Actual upstream Wrapper
0.174.0/0.172.0 rollback/return passed in disposable roots. Signed Provider
163/162 rollback/return passed in disposable roots and on all three live
services with 43 unchanged binding rows. A6.2 Provider 166 signed
publication and guarded activation are verified, including disposable
new/old/new reader compatibility for 46 rows; this is not a live
166/165 rollback/return. Other components and physical device boundaries
retain their own qualification criteria.

Exact-subject source/CI/Bionic, authenticated acceptance, signed public asset
readback, authorized idle activation, operating smoke tests and actual
compatible rollback/return are separate boundaries. Do not publish or
activate from this plan alone, or deploy every intermediate checkpoint.
Use one integrated qualified candidate and only affected components;
preserve Wrapper bytes, upstream selections, protected accounts/sessions
and unrelated services. Update ARCHITECTURE/README when behavior changes
and CURRENT only when exact evidence is acquired.

### 8. Subsequent work

Follow the current dependency order above. Destination-account continuation,
external client/physical checks and remaining upstream qualification retain
the criteria below.

## 3. Phase 2.6 — Read-only Upstream Discovery and Qualification

The manual 0.171.0 canary and Termux qualification were historical successful
checks. Keep upstream discovery read-only and independent of normal launch;
the restricted physical-device promotion gate is deferred. Preserve official
archive/digest, actual adaptation, 16 KiB ELF and no-user-state mutation gates.
[Earlier plan](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#3-phase-26--read-only-upstream-discovery-and-qualification).

## 7. Follow-Up Verification: Session Handoff and `session_index.jsonl`

Historical authenticated RPC handoff preserved the UUID and unrelated source
turn; launcher handoff passed for idle source and rejects busy source.
An isolated two-account trial verified idle waiting, completion of the
unrelated source turn and restoration of the original transcript at the
destination. The destination inference terminated with a workspace
diagnostic. Verify authorized continuation on the destination account.

The TermuxCodex candidate found the renamed `exec` thread on the live
daemon with `source_kinds=["exec"]` and `all_model_providers=true`.
Isolated official 0.174.0 rename, UUID read, filtered list, `exec` name
resume and deletion passed. Official TUI restored the transcript by UUID
and with `resume --all --include-non-interactive`. The positional TUI name
lookup is scoped to interactive sources in 0.174.0. Keep that selection
upstream and retain the official picker and UUID entry points.
[Detailed historical criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#7-follow-up-verification-session-handoff-and-session_indexjsonl).

## 8. Remaining operational and physical verification

- Physical screen and native clipboard. Official TUI terminal capture,
  streaming and natural exit passed on ordinary turns. Android screen
  capture and test clipboard readback could not be completed from the shell.
- External Remote Control client pairing. The isolated daemon preflight
  reported a remote connection error before a client could attach.
- Restricted physical-device promotion gate, actual 16 KiB kernel execution,
  physical power loss (prior Termux force-stop recovery is not power loss).
- AppHost shutdown/descendant reaping on other Android devices. On the
  current device all nine tracked lifecycle cases passed after the fixture
  pinned `auto_project=false` only for `term-sse`. The original failure
  remains in the evidence.
- Exact signed asset readback, idle activation and compatible rollback on
  disposable state before any authorized live switch. Previous-generation
  links alone are not rollback proof.

### Long-term authenticated Provider checks

Beyond the recorded live166 and maintained local cases, verify ordinary
Codex tool selection across models, account unavailability, public
reasoning summaries and bounded input-size handling where still required.
O2 owns the unresolved missing-final incident diagnosis, not repeated
smoke attempts. Preserve exact original outcomes during recovery.


## 10. ChatGPT Provider native tool return and structured context

The historical Native-return/local-function route is retired. ChatGPT owns
connected tool execution within the native turn. Keep the applicable approval boundary,
actual tool-effect/receipt, account/project, input-prefix, compaction and
parallel-lane tests. Do not reimplement retired execution paths or claim old
Native-only thresholds prove the active MCP path.
[Historical plan](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#10-chatgpt-provider-native-tool-return-and-structured-context).

## 11. Codex presentation qualification

Sequence 96 shipped frame-aware indentation and construct-local recovery.
Sequences 159 and 161 isolated presentation from remote turn outcomes,
removed badge-bracket and placeholder leaks, and verified live SSE on `szob`
and `janmori101` (`auto_project=true`; see [CURRENT](../CURRENT.md)). Live
final-answer streaming and immediate public progress remain required.

For subsequent changes, use the synthetic gallery and UTF-8 prefix fixtures
for nested layout, literal code, expressions, revisions, and exact-output
bypass. Follow with authorized official CLI/TUI checks that compare screen
output, saved Core history, `-o`, resume input, and the original remote
answer. Authenticated coverage beyond the recorded cases, physical screen
and clipboard checks, and richer external UI remain deferred.

[Historical Phase 1/2 criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#11-deferred-codex-presentation-improvements).

## 12. Codex oai-mem-citation leak and cross-entrypoint memory boundary

The historical profile mitigation disabled upstream memory injection for
ChatGPT-backed sessions. Retain the single-memory-authority principle;
verify actual current profile before claiming mitigation is still active.
If a raw citation is reproduced, fix the owner boundary rather than adding
scattered content filters. No runtime profile change is authorized here.
[Historical diagnosis and mitigation](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#12-codex-oai-mem-citation-leak-and-cross-entrypoint-memory-boundary).
