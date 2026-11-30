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

- Before restarting an enrolled running service, `activate` runs any declared
  busy-check guard. If active work/leases exist, it does **not** force-kill the
  service; it leaves the old process operational and reports
  `pending_activation`.
  With companions, a busy guard also leaves the shared selection in place.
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
  disposable home/state remains independent. A committed same-image
  restart retains its authority; unresolved native admissions prohibit
  a change of executing image.
- The existing `active-generation.json` is the Provider's selection
  transaction record (fence protocol 2). Under the exclusive activation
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
  Normal activation/rollback verifies both images against the same state
  and compatible writer/admission semantics. A legacy format transition
  must specify `--allow-provider-state-upgrade --provider-rollback-generation R`
  and a positive, independently established legacy producer-quiescence
  guard. R and the requested candidate C must have distinct signed source
  commits, release sequences (R before C) and image digests, and implement
  the complete common persistent owner, not merely be able
  to decode the same schema. Before permitting C, start R fenced,
  verify its identity/readiness and unchanged drained state, stop R,
  then select C with previous=R, start and verify C while still fenced.
  Commit the pair before releasing the lock. There is no authorized
  intermediate forward-only activation, and an older v3 image is not
  the rollback after writes in the current persistent format. Keep the legacy image immutable.
- A precommit failure drains the attempted owner and restores the exact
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
