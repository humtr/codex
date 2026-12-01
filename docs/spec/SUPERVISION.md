# Opt-In `runit` 3-State Generation Supervision

**Status:** Normative annex of [SPEC.md](../../SPEC.md) for Stage 2 background
services (`termux-shell-tunnel`, `termux-codex-tunnel`, `chatgpt-provider`,
`termux-chatgpt-tunnel`, optional Slice 7 `termux-orch-relay` /
`termux-orch-tunnel`, and `tunnel-client`). Implemented by
[scripts/runit_service.py](../../scripts/runit_service.py).

---

## 1. Immutable Generation Layout & Opt-In Enrollment

- Every supervised Stage 2 component stores immutable verified generations under
  the unified canonical XDG `codex/` namespace:
  ```text
  $HOME/.local/lib/codex/<component>/generations/<version>/<binary>
  $HOME/.local/lib/codex/<component>/current  -> generations/<active_version>
  $HOME/.local/lib/codex/<component>/previous -> generations/<previous_version>
  ```
  (for example `mcp/termux-shell`, `mcp/termux-codex`, `mcp/termux-chatgpt`,
  `providers/chatgpt`, `mcp/termux-orch`, `transport/tunnel-client`; service logs live under
  `$HOME/.local/state/codex/services/<service>/log`).
- **Opt-in service authority:** Merely running standalone Codex or staging a
  component never authorizes service enrollment. An authorized installer
  component/bundle plan with services enabled may call the supervisor's
  `enroll` and `activate` actions for selected services, including the
  documented default Android release bundle. The installer admits signed
  artifacts; the supervisor owns enrolled service lifecycle. Missing runit
  tools or tunnel configuration allow staging, not a live activation claim.
  `--no-services` suppresses enrollment/restart, not component generation
  selection; it can change the selection a later service start uses.
  The existing Provider's stateful generation is an exception to direct
  selection: an update without a compatible activation owner only stages
  signed bytes and retains current/previous, including `--no-services`,
  missing supervision tools, or an unenrolled existing Provider. First
  installation may establish its initial selection. Do not treat staging
  as a read-only option or replace unrelated services.
- **Stable `current` execution:** Generated `$PREFIX/var/service/<service>/run`
  scripts execute `$HOME/.local/lib/codex/<component>/current/<binary>` rather than
  hardcoded versioned paths, ensuring reboots and `runsvdir` restarts always
  launch the selected generation.
- **Tunnel-wrapped MCP supervision (`--runner-component` / `--runner-binary`):**
  For services where a transport runner hosts an MCP child process (e.g.
  `termux-{shell,codex,chatgpt}-tunnel` running `transport/tunnel-client` over
  `mcp/termux-*`), `run` executes `<runner>/current/<runner-binary>`.
  Both `status` and `activate` verify the live runner PID's `/proc/<pid>/exe`
  and the live MCP child's executable (including deleted MCP child images in
  `deleted_image`), failing closed on `/proc` errors or overlapping children. A
  running runner with no observed MCP child remains pending. Shared-ledger
  companion services (such as `termux-orch-relay` alongside `termux-orch-tunnel`)
  use `--companion-service` so coordinated activation verifies and rolls back all
  linked services. When both Orch services are enrolled, use
  `termux-orch-tunnel` as the primary service and pass
  `--companion-service termux-orch-relay`. The activation receipt is stored under
  `$HOME/.local/state/codex/services/<service>/active-generation.json`.
  Enrollment of these known MCP services explicitly disables the full-client
  admin UI's independent Codex bridge with `--admin-ui.codex-enabled=false`.
  Newly generated MCP YAML also declares `admin_ui.codex_enabled: false`.
  The tunnel's existing config loader owns flag/environment/YAML precedence;
  the supervisor does not rewrite an existing user profile. Conflicting
  enrollment arguments or environment values are refused before service files
  change. A compatible tunnel generation is required; an older executable
  must reject the unknown flag rather than silently launch a Codex sidechannel.
  With the bridge disabled, no bridge lifecycle or `/api/codex/*` request may
  start a Core child. Other admin, health and MCP routes remain available.
  Explicit `tunnel-client codex ...` commands and independent full-client
  transports retain their own Codex bridge behavior. This enrollment rule
  does not authorize retirement of an already-running legacy Core child;
  idle MCP retirement still requires its exact single-child ownership proof.
- **Hyphenated readiness / busy-check commands & timeout safety:**
  `--readiness-cmd` and `--busy-check-cmd` accept hyphenated subcommand flags
  (such as `curl -fsS http://127.0.0.1:4319/healthz`) cleanly; command timeouts
  are treated fail-closed (`readiness_ok=false` in `status`, deferred busy
  guard or automatic rollback in `activate`) rather than crashing the CLI.
  For a tunnel with a dynamically assigned port, the readiness command
  reads the service's current `health.url` on each invocation before probing
  `/readyz`.

---

## 2. Mandatory 3-State Visibility

`status` must never conflate package installation with live service activation.
It reports three independent fields:

1. **`selected_generation`**: version, resolved binary path, and SHA-256 of the
   `current` symlink target (plus retained `previous_version`).
2. **`running_generation`**: live PID, `/proc/<pid>/stat` start ticks,
   `/proc/<pid>/exe` (explicitly flagging `(deleted)` images), derived running
   version, and readiness check result.
3. **`activation_state`**:
   - `active`: running PID's `/proc/<pid>/exe` matches `selected_generation`
     and readiness passes.
   - `pending_activation`: `selected_generation` differs from the running
     process image (e.g. deferred due to active work or awaiting restart).
   - `stopped` / `not_enrolled` / `error`.

Runit reports the logger separately. A live logger leaves a stopped service
in `stopped` with no running service PID.

---

## 3. Safe Rebinding and Automatic Rollback

- Before draining an enrolled running service, `activate` runs any declared
  busy-check guard. If active work/leases exist, it does **not** force-kill the
  service; it leaves the old process operational and reports
  `pending_activation`.
  With companions, a busy guard also leaves the shared selection in place.
  Provider guards remain binding at fresh preflight and the draining phase,
  including a resumed drain. After a completed drain, recovery uses the exact
  transaction and paired state-owner proof; it does not require a guard that
  expects the old host to remain running.
- Activation and rollback hold the component's activation lock. When idle,
  activation stops the primary and all running companions and waits for their
  observed descendants to exit before changing `previous` and `current`, for
  direct services as well as tunnel runners. The stop owner records each
  observed `(pid, start_ticks)`, discovers further descendants while their
  observed parents remain alive, and keeps waiting after reparenting or a
  stop timeout within the same supervisor invocation. A reused PID does not
  inherit the old cleanup obligation; unreadable owned process state cannot
  count as confirmed termination.
  It uses atomic symlink replacement and starts the companions before the
  primary. Each start requires a new `(pid, start_ticks)`, the matching
  executable, and readiness within the bounded timeout.
- After a failed start or readiness check, activation stops the attempted
  services before restoring the prior selection. If an attempted service
  ignores the stop within the grace period, runit sends `SIGKILL` to that
  service only if its observed incarnation still matches. The stop owner
  does not signal observed descendants or unrelated sibling services.
  Activation still waits for observed descendants to exit and
  reports incomplete recovery if any remain. The same readiness check
  applies to the restored primary service.
- When a runner publishes the service's `health.url`, activation checks
  that the file is refreshed and that the resulting loopback `/readyz`
  responds before confirming the new process identity.
- Orch's enrolled relay and tunnel declare one shared state root, corroborated
  by the live relay health response. Probe the actual selected reader against
  that root before selection and after draining the group; also probe the prior
  reader before restart and again after draining a failed attempted generation,
  before restoring either link. An incompatible reader is not a rollback.
  The reader probe must not create state directories or repair permissions.
  A missing root is empty; reject invalid existing inventory, unsafe final
  root aliases and parent traversal, and symlink or nonregular Work entries.
  Start the relay with a fresh health URL and its own readiness check before
  reopening the tunnel. Relay startup and single tick validate the retained
  inventory before effects; live readiness reports processing errors.
- A shared-ledger rollback requires the prior generation to understand
  the exact bytes **and execution semantics** the candidate may write.
  Provider uses the component activation lock as its admission fence:
  non-health HTTP operations take a shared permit, including asynchronous
  Responses ownership until the owner task ends. The installed persistent
  Provider requires a matching committed activation receipt even if runit
  enrollment does not yet exist. Standalone development with a separate
  disposable home/state remains independent. Acquiring that exclusive
  permit positively excludes current HTTP and detached Responses owners.
  The qualified candidate and rollback decoders own classification of retained
  execution phases; an older runtime's aggregate idle flag is not a second
  admission policy. A known reservation before Native admission remains
  durable without becoming an unresolved Native effect. Unknown or unresolved
  Native effects still prohibit a change of executing image. A committed
  same-image restart retains its existing authority and unresolved evidence.
- The existing `active-generation.json` is the Provider's selection
  transaction record (fence protocol 3). Under the exclusive activation
  lock, persist a unique pending transaction with exact signed before,
  candidate and rollback identities, original running/stopped disposition,
  and the drained state's identity/digest before changing links. Retain
  the old committed receipt as part of the pending transaction, not a
  second journal. A pending receipt never grants admission. Recover only
  the same transaction, inspecting the actual running image and links;
  a different requested pair cannot replace an unfinished transition.
  An interrupted restoring transaction finishes restoration, not a new
  activation. Atomic publication of the committed receipt after checks is
  the linearization point. The installed Provider validates the current
  immutable image, both selection links, state identity/format, phase and
  incarnation; a postcommit status error does not authorize precommit
  rollback.
- Signed `activation-check` uses the exact serve configuration and the
  same state decoder as startup. It returns only format, state identity,
  digest, unresolved admission count and writer/admission contract.
  It also reads the existing AppHost profile lease identity without creating
  or acquiring that lease. Normal activation/rollback verifies both images
  against the same state and compatible writer/admission semantics. Stored-state
  equality compares format, path identity, raw digest, fence and bind; the
  derived unresolved-effect count is a separate paired agreement. Candidate and
  rollback must agree on that count. Every forward cross-image transition
  requires zero before and after drain, before either fenced start, and after
  each start. Resuming a prepared or rollback-qualified transaction repeats
  this proof. The prior image must decode the exact same stored bytes and
  positively honor its committed fence; its older phase classification cannot
  replace the qualified pair's shared decision. A newly
  created profile can change this optional identity from absent to present;
  that does not by itself change the persistent response state.
  A legacy schema-3 transition must specify
  `--allow-provider-state-upgrade --provider-rollback-generation R
  --provider-producer-route ROUTE`. The route is one explicitly enrolled
  persistent Core corpus in the same serve configuration. R and the requested
  candidate C must have distinct signed source
  commits, release sequences (R before C) and image digests, and implement
  the complete common persistent owner, not merely be able
  to decode the same schema. Before permitting C, start R fenced,
  verify its identity/readiness and unchanged prepared state, stop R,
  then select C with previous=R, start and verify C while still fenced.
  Commit the pair before releasing the lock. There is no authorized
  intermediate forward-only activation, and an older v3 image is not
  the rollback after writes in the current persistent format. Keep the legacy image immutable.
- For a compatible-format transition, a precommit failure drains the
  attempted owner and restores the exact
  prior links and committed receipt only when the authoritative drained
  state is positively unchanged. Preserve the original running/stopped
  disposition. If state changed, identity is unknown or restoration
  cannot be verified, leave the pending receipt and all evidence for
  compatible recovery; never downgrade, restore stale state or erase
  pending admissions. The old v3 owner does not have the new admission
  lock; no source check or busy status alone proves its producers drained.
  Process observations also do not fence a child that forks and reparents
  entirely between observations, or recover an observation lost with a
  supervisor process. Legacy cutover therefore needs positive evidence from
  the existing cleanup owner as well: the old AppHost supervisor retains the
  exact profile lease until its descendants are reaped. The stopped Provider
  parent or a successful idle-status query alone is insufficient. Local
  cleanup evidence does not settle an unknown remote Native operation.
- Initial Provider enrollment is serialized by the activation owner.
  A new run script is published with the service down; initial selection
  is not commitment. For an enrolled stopped Provider, an explicit
  `activate VERSION --start-provider` authorizes its checked first start.
  Without that option a new target is staged, preserving the stopped
  selection; an already committed same-image ordinary runit restart
  remains valid. No uncommitted installed generation may serve model
  effects. An unenrolled generation can be staged, not activated.
  The installer requires the matching supervisor protocol before using
  Provider enrollment/selection; an older or unavailable helper is
  staging-only. The helper is distributed in the signed tunnel-client
  bundle; verify its actual provenance at release acceptance.
- Release acceptance requires two independently reviewed, functionally
  compatible, distinct signed Provider generations admitted in sequence,
  including the qualified supervisor. Test actual current-format writes and exact
  continuation/disposition through both directions on disposable state
  before authorizing live pair activation. A mocked probe or a decoder
  match is not this qualification. Retaining two bytes on disk alone
  does not establish a usable rollback.

### 3.1 Closing an idle tunnel-backed MCP before replacement

`activate` and `rollback` accept `--retire-idle-mcp` for the four known
`mcp/termux-{shell,codex,chatgpt,orch}` components with the verified
`transport/tunnel-client` runner. The existing domain busy guard remains
required. For Orch, it must establish no active Work or in-flight owner before
the relay/tunnel pair is stopped. A successful guard alone does not close the
runner's admission queue and does not settle a remote operation.

This option uses the existing component activation lock, service stop owner,
generation checks and `active-generation.json`. It adds no independent journal
or daemon. Only the enrolled known runner and its positively identified MCP
leaf are signaled. An already-stopped service is never started by an idle
retirement's `once` command. Unrelated detached commands, Core processes,
accounts and native sessions are outside this authority.

The owner binds the canonical service directory and its device/inode, kernel
boot ID, signed image hashes, exact PIDs and start ticks. It opens Linux pidfds
and rechecks the executable and hash through the pinned process before sending
signals. Termux may expose `pidfd_open` and `pidfd_send_signal` through named
libc interfaces without Python wrappers; that binding is supported. Missing
pidfd support is a refusal before STOP, without a PID-number signal fallback.

The runner is stopped and every task must be positively stopped. Its sole MCP
child must have one thread, no children, default unblocked TERM handling, and
be sleeping in a `read` on fd 0 connected to the runner's write pipe. Bounded
read-only observations before and after leaf STOP must identify the frozen
runner as the only process holding write access to that exact pipe. The
observation covers each visible live task's FD table, including workers whose
leader has exited and tasks with unshared FD tables. It has a two-second and
262,144-entry bound, checked again after the final read. This inventory combines
with the verified runner's private stdin pipe creation without FD export. A changed
matching FD or process identity, an unreadable live process, or an exceeded
observation bound is unknown, not proof that no writer exists. The owner
records that leaf before stopping it, then revalidates the same stopped read
boundary. On Linux arm64, a restarted read may be reported as `-1` with the
saved stack pointer and a program counter exactly four bytes before the saved
read return address. Only that exact frame at `do_signal_stop`, with all the
other stopped identity and pipe checks, is normalized to the saved read proof.
This follows the arm64 signal path's syscall reset and PC rewind before group
stop; arbitrary `-1` frames and unsupported architectures are refused. See the
[Android 14 kernel family signal implementation](https://android.googlesource.com/kernel/common/+/dd2874e8da554a477f07d28d622ef621f6a3dc6c/arch/arm64/kernel/signal.c).
Busy work or unavailable `/proc` evidence cannot qualify. A platform that
restricts inspection of visible live tasks refuses this activation until a
complete bounded observation is available, preserving the current selection
and any durable cleanup obligation. Qualification on an isolated fixture does
not establish availability on every Linux host. Known
service control/finish hooks that could change this process tree are not
authorized by the option.

The existing activation marker retains the target and prior signed generations,
original selection and restart disposition, and all originally-running group
members until the whole stop/select/start operation is complete:

| Retirement phase | Owned action and recovery |
| --- | --- |
| `holding` | Before the first irreversible change, record each process before STOP. Cancellation sends CONT to each exact live pin, including a still-pending STOP, then removes this precommit. If the exact runner is positively gone before any leaf was pinned, remove only this precommit without signals or runit commands; a replacement needs a fresh proof. Runit's original want state is unchanged. |
| `holding_attempted` | A previous retirement or selection already occurred. A newly observed attempted generation receives a fresh image/identity/idle proof. Cancellation releases its exact hold while retaining the original activation and rollback obligation. A live attempted owner is never described as retired. |
| `retiring` | After both idle processes are stopped, publish and sync this decision before changing runit want. Confirm `once` acknowledged the same running PID and want-down, then send KILL through that runner's pidfd without CONT. Confirm its exit and runit's down state, then normally TERM/CONT the exact stopped leaf and confirm its exit. |
| `retired` | The recorded old processes are positively gone. Preserve the pending activation and originally-running dispositions through selection and all group starts/readiness checks. Only the completed active marker replaces this obligation. |

The `once` acknowledgement is observed in the actual runit status, not inferred
from successful command delivery. `once` is never reissued when the pinned
runner is already gone because it would start a down service. A replacement
runner encountered while the old retirement is unresolved cannot inherit its
signal authority. A newly running attempted generation after a completed
retirement requires the full fresh ownership and idle proof before another
stop. The original running `want=d` (run once) disposition is preserved on
candidate start and rollback.

Recovering helpers reacquire the same activation lock and read the actual marker
before choosing a phase. A rename followed by an fsync error is not assumed to
have failed before publication. Re-observe the exact receipt and successfully
sync its directory before an irreversible retirement or selection/start.
Uncertain receipt reads or persistent sync errors retain the obligation and
prohibit CONT of a retiring runner. Across a new boot, old process pins grant
no signal authority. A reused PID is never the old process. An orphaned stopped
leaf is recovered from its already-recorded exact pin, never a guessed path or
new parent scan.

Both ordinary exceptions and normal helper interruption use this same stop
owner. An externally SIGKILLed helper leaves the obligation for a fresh helper;
neither an unconditional `sv up` nor an ordinary status read can erase it.
`status` reports pending while retirement exists, even if companions are healthy.
The same readiness checks and reader compatibility gates still govern activation
and rollback. A canceled initial hold can release an original queued request
back to the original service; it is not a completed queue retirement. A completed
retirement never resumes the old runner to drain its queued requests.

## 4. Legacy producer cutoff in the existing activation transaction

The first schema-3 migration supports one enrolled persistent producer route.
It does not infer an empty history from an absent SQLite row, file, response
receipt or remote head. The old Native entries, including unknown outcomes,
remain unchanged. Other historical formats and ambiguous or multiple corpus
authorities require their own qualified migration before this operation can
proceed. Ordinary compatible R/C activation does not require a new cutoff.

The supervisor pins the positive `(device, inode)` of the existing profile
lease in `pending.cutover.profile_lock` before stopping the old service. It
stops the old admission owner normally and waits for its observed process
incarnations and descendants. The new signed Provider then acquires the exact
existing AppHost profile lease; a missing, replaced, unsafe or still-owned
lease fails the migration. Neither a stopped parent nor an arbitrary busy
command substitutes for this proof. An optional busy command remains an
advisory precheck. Forced cleanup cannot qualify this legacy transition.
Unrelated Core processes and their writer leases are not stopped.

The lock order is the existing component activation lease, the exact
AppHost profile lease, the Provider response-state owner, then the Core
coordination lease. The Provider opens the registered SQLite home's existing
`thread-writer-locks/.coordination.lock` exclusively and captures writer lock
IDs first. It then enumerates canonical sources below that same home's
`sessions` and `archived_sessions`. This order covers already-owned writers
that materialize, move or revert a source while the census runs. New writer
acquisition and idle compression publication obey Core's coordination
protocol. The operation never creates, deletes or probes away another
writer's lock, and it does not rely on directory timestamps.

Both logical and physical UUIDs from a canonical rollout filename, its first
SessionMeta ID, and every retained per-thread writer lock ID enter the prior
set. Plain and zstd sources share this contract. The operation has an eight
second scan/coordination budget, at most 65,536 distinct IDs, 131,072 directory
entries and depth 16. A first header is bounded to 1 MiB, compressed input to
4 MiB and the zstd decoder window to 8 MiB. Unsupported names or headers,
unsafe aliases, unreadable files, exhausted bounds and lock timeouts fail
before the cohort commit. Directory descriptors pin the inspected namespace;
home, root, source directories and coordination inode are rechecked before
commit. The coordination lease remains held through the state owner's atomic
cohort publication and directory fsync.

The resulting immutable boundary belongs to the existing `ProducerCohort` in
the existing response-state file. It is not a separate baseline file, journal
or runtime scanner. The existing cohort owns the root/home identity; the
cutoff adds source-directory and coordination identities and the sorted prior
ID set. Every fresh admission revalidates these physical identities and may
use only canonical sources below the two registered Core areas. Configuring
their common parent as `sessions_root` grants no fresh authority elsewhere.
Existing exact Original replay and positively bound continuation remain under
their existing owners; prior IDs are never silently promoted to clean new
execution merely because another record is absent.

The supervisor's existing pending receipt contains only the route, pinned
profile identity, cutoff digest and prepared probe. It never reads or copies
thread IDs or conversation state. `snapshot` remains the exact drained old3
probe throughout; `cutover.after` is the prepared current-format probe against
which both R and C are qualified. The signed offline child uses the same
configuration parser as `serve`:

```text
activation-cutoff --mode prepare|inspect|restore --activation-fd N
  --activation-id HEX --producer-route ROUTE --expected-state-digest HEX
  [the enrolled serve arguments]
```

The child requires the inherited, already-held exclusive activation lock,
the exact pending transaction, allowed phase and stage, signed target or
rollback image identity and the pinned profile lease. Protocol 2 is not this
contract. The small result identifies the transaction and route, original
digest, legacy/prepared disposition, cutoff digest and count, whether only
the permitted metadata changed, and the ordinary activation probe.

| Durable phase/stage | Recovery authority |
| --- | --- |
| `pending / draining` | Original links and owner; no cohort preparation has been authorized |
| `pending / cohort_preparing` | Inspect the same activation ID; reuse an existing cutoff. Prepare only if the exact canonical old3 bytes remain and no cohort was committed |
| `pending / prepared` or `rollback_verified` | The same immutable cutoff and `cutover.after`; qualify or resume the exact R/C pair |
| `pending / restoring` | Finish restoration only; never scan or prepare a replacement boundary |
| `rolled_back` | The old3 restoration transaction has ended. Complete its old running/stopped disposition if interrupted; a later activation needs a new ID and fresh drain |
| `committed` | The selected compatible pair may admit requests under the normal Provider fence |

A lost preparation response is resolved by inspecting the same cohort,
including the gap between its atomic state commit and the pending-receipt
update. It is not permission to enlarge the prior set. Before first preparation,
the state owner must prove a canonical legacy serialization is byte-identical
to the original raw schema-3 file. Metadata rollback is permitted only when
that same projection still has the original digest, the single cohort remains
the exact preparation-only shape, and no new context, Original, binding,
selection, admission, rejection, project or title facts exist. Unknown fields
or noncanonical old bytes cannot be silently removed by reconstruction.

After this exact metadata-only restoration, the supervisor restores the old
links and durably writes the terminal `rolled_back` receipt **before** restarting
the old owner. The terminal retains the pinned profile lease identity; the
signed inspector must still match it before completing an interrupted restart.
A changed profile does not inherit the prior transaction's restart authority.
A crash after writing old3 but before that terminal receipt can
only finish the same rollback. Once old admission has reopened, its later
legitimate writes are preserved; the historical restoration digest is never
used to rewind them or to reuse the old cutoff. If exact restoration is not
provable, retain the current-format state and pending transaction for a
compatible owner. Local cleanup and metadata restoration do not settle,
cancel or reexecute any unknown remote Native operation.
