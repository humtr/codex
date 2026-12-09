# Opt-In `runit` 3-State Generation Supervision

**Status:** Normative annex of [SPEC.md](../../SPEC.md) for Stage 2 background
services (`termux-shell-tunnel`, `termux-codex-tunnel`, `chatgpt-provider`,
`termux-chatgpt-tunnel`, and `tunnel-client`). Implemented by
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
  `providers/chatgpt`, `transport/tunnel-client`; service logs live under
  `$HOME/.local/state/codex/services/<service>/log`).
- **Opt-in invariant:** Installing or updating a component binary **never**
  auto-enrolls a new `runit` service under `$PREFIX/var/service/`. Enrollment
  happens only through an explicit `enroll` action, including the explicitly
  opted-in initial installer path. Complete scripts are privately staged,
  synchronized and published without replacement; identical existing enrollment
  reads back without rewriting. Hidden, partial or unknown registrations refuse.
- **Stable `current` execution:** Generated `$PREFIX/var/service/<service>/run`
  scripts execute `$HOME/.local/lib/codex/<component>/current/<binary>` rather than
  hardcoded versioned paths, ensuring reboots and `runsvdir` restarts always
  launch the selected generation.
- **Provider group:** The existing registry includes the canonical
  `chatgpt-provider` (`serve`) and all generated
  `chatgpt-provider-<profile>` registrations with exact
  `serve --config $HOME/.config/codex/providers/chatgpt-<profile>.toml`
  arguments in the same component root. Named configurations must be owned
  regular single-link files on real paths; the canonical default may be absent.
  Bind exact config identity and digest in the existing registration descriptor,
  including offline intent and contemporaneous readback. The complete observed
  visible or hidden roster is authoritative; an explicitly supplied companion
  list must match its other members. Missing canonical registration, mixed
  visible/hidden scope, aliases, custom consumers and changed original domains
  refuse. The Provider's own config loader and existing status remain the
  authority for effective bind/state/profile; distinct effective identities,
  sustained exclusion and reentry remain separate operator preflight, not
  proven by file identity or by group readback alone.
- **MCP supervision (native parallel UDS `http-streamable` and legacy stdio runner):**
  - **Preferred parallel UDS layout:** Each MCP worker (`termux-{shell,codex,chatgpt}-mcp`)
    runs as its own direct `runit` service listening on a private `0600` Unix
    domain socket (`--unix-socket $HOME/.local/state/codex/services/<svc>/mcp.sock`),
    and its companion tunnel (`termux-{shell,codex,chatgpt}-tunnel`) runs
    `transport/tunnel-client` directly over upstream `http-streamable` (`mcp.server_urls`
    with `unix_socket`, `oauth_discovery: disabled`, `startup_wait_timeout: 30s`).
    Updating either artifact stages it while enrolled. The exact supported
    generated UDS or legacy runner/child group must be established before
    selection or readback; custom or ambiguous plans refuse.
  - **Legacy tunnel-wrapped stdio (`--runner-component` / `--runner-binary`):**
    For services where a transport runner hosts a stdio MCP child process,
    `run` executes `<runner>/current/<runner-binary>`. Both `status` and
    `activate` verify the live runner PID's `/proc/<pid>/exe` and the live MCP
    child's executable (including deleted MCP child images in `deleted_image`),
    failing closed on `/proc` errors or overlapping children. A running runner
    with no observed MCP child remains pending.
  - Historical activation receipts may remain under
    `$HOME/.local/state/codex/services/<service>/active-generation.json`;
    status neither trusts them as current proof nor rewrites them.
  - Enrollment of known MCP tunnel services (both direct `termux-*-tunnel` under
    `transport/tunnel-client` and legacy `mcp/*` with `tunnel-client`)
    explicitly disables the admin UI's embedded Codex bridge via
    `--admin-ui.codex-enabled=false` (and newly generated MCP YAML declares
    `admin_ui.codex_enabled: false`). Conflicting enrollment flags or
    `ADMIN_UI_CODEX_ENABLED` values are refused before modifying service files.
- **Hyphenated readiness / busy-check commands & timeout safety:**
  `--readiness-cmd` and `--busy-check-cmd` accept hyphenated subcommand flags
  (such as `curl -fsS http://127.0.0.1:4319/healthz`) cleanly; command timeouts
  are treated fail-closed (`readiness_ok=false` in `status`). A point busy
  result does not authorize destructive action or automatic rollback.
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
   - `active`: the exact admitted selection and entire required group have
     positive PID/start-ticks/UID and nondeleted executable inode identity;
     the same process, runner, child, companion, registration and selection
     identities and the same finite configured plan are observed before and
     after any declared readiness check. A configured UDS group requires its
     worker and matching tunnel with admitted selected artifacts; the
     `required_services` field names that set even when a registration is
     missing. A genuinely independent unconfigured worker is not forced into
     a tunnel group. No unresolved intent or lock conflict is allowed.
   - `pending_activation`: `selected_generation` differs from the running
     process image (e.g. deferred due to active work or awaiting restart).
   - `stopped` / `not_enrolled` / `error`.

Runit reports the logger separately. A live logger leaves a stopped service
in `stopped` with no running service PID.

---

## 3. Offline Selection and Read-Only Ordinary Actions

- Compatible writers and readback use the same ordered relevant component
  and runner activation locks. Ordinary `activate` and `rollback` are
  read-only: an exact healthy same-target noop remains active; otherwise
  report pending or refuse, with no stop, start, link change or recovery.
  A successful busy-check does not prove sustained admission or ingress
  exclusion. Running restart, actual-old-image recovery, and fresh-start
  publisher readiness remain deferred. A declared present readiness check
  is not a fresh-start publisher stamp.
- `select-offline VERSION` and `select-offline --previous` are selection-only
  on the existing helper, requiring exact signed compatible artifacts. The
  [component support boundary](DELIVERY.md#component-support-boundary-and-transition)
  does not remove current previous selections or recovery gates. For an
  enrolled domain, a separately authorized
  external non-target owner must first establish actual sustained ingress,
  idle, old-writer, registration and prior process/runner/child/logger exit
  proof. The original native registration directory must be physically
  hidden at `.codex-offline-<service>` in the same watched parent, normal
  entry absent including dangling aliases, with its existing durable
  operator down marker, actual run/log/native control layout and no
  alternate watched aliases. The helper takes the actual existing native
  lock FDs after the component locks and rechecks identity and durability
  through mutation and readback. It does not create native locks, stop,
  hide, signal, change marker permissions or re-register.
- This local exclusion prevents a compatible native receiver during the
  transaction; the durable hidden name prevents ordinary automatic
  reentry after selector failure. It does not prove historical directory
  provenance or closure of all old handles and queued control bytes.
  Separate external verified closure/exclusion is mandatory before any
  authorized re-registration or start. An unregistered domain needs
  genuine no-consumer proof and completed authenticated selection; empty
  reused roots are not fresh bootstrap evidence.
- A two-link change records one transient `.selection-intent.json` with
  exact before/after signed identities including absences and the originating
  unregistered or physically offline domain. That binding includes the
  canonical affected roots/locks, service parent and names, actual registration,
  configuration, native lock/control/logger and operator down identities.
  Synchronize the intent, write previous first and current as commit pointer, then
  verify the pair before clearing and synchronizing. Explicit offline
  selection recovers legal old/intermediate state to the exact old pair
  or verifies a completed new pair before resolving `--previous`, only under
  the exact original domain with the original relevant locks reacquired.
  Missing, replaced, moved, now-visible or changed registrations, roots or
  plan (including an offline origin with currently empty registry) and old
  intents lacking sufficient origin identity refuse and preserve pending.
  Ambiguous, corrupt or unverifiable state remains pending/error.
  Ordinary status and installer admission never repair a pending pair.
  No automatic reentry or running rollback follows recovery.
- The explicitly authorized first signed epoch is a narrow existing installer
  owner operation, not a new selection authority. The complete immutable
  packet binds all original/target identities and the finite original offline
  domains, including exact existing activation-lock identities. Any absent
  original Ext lock is exclusively established by the idle installer owner
  in a separate preparation-only invocation before final packet approval,
  by relative exclusive creation through the approved held directory. A
  detached original or uncertain effect requires original-owner reconciliation;
  transition guards never create or adopt a lock. Only the exact originally
  selected v1 current has full archive
  authentication in this scope; metadata-only histories never enter the
  executable pair. Remove old previous, retain the original current archive,
  and move unreferenced old directories outside selectable roots before any
  new admission. Existing stage/floor publication admits only the exact v2
  target. The existing journal's before pair is (old current, absent previous),
  after pair (new current, old current). Before current commits, recover the
  exact before pair; after commit, finish the exact after pair including Ext
  entry/alias. Then retire temporary old previous using the same pointer owner
  and preserve the original directory and archive. No new journal field,
  ledger, lock, or running rollback. Reacquire the same affected roots/native
  locks and verify the original intent/domain on retry; no cross-retired
  rollback or activation from a mixed group. Normal artifact and pair
  verification is strict v2; external actual maintenance and reentry remain
  separately authorized (see [delivery](DELIVERY.md#component-support-boundary-and-transition)).
- Ext is excluded from ordinary offline selection/rollback because its
  executable and alias are installer-owned. The explicit existing installer
  recovery-only path described in [DELIVERY](DELIVERY.md) reacquires the exact
  originating unregistered domain and canonical root lock, verifies the
  retained signed before/after identities and actual monotonic floor evidence,
  and accepts only legal public entry states. Before current commits, a
  retained upgrade restores the old pair with its exact old prefix and alias
  unchanged. After current commits, reconcile only the exact intended signed
  public binary and canonical alias, preserving any already-correct entry.
  The same transient intent covers the public entry through durable readback,
  including a first publication that changes current alone. A genuine
  retained first-creator intent with absent old pair and absent prefix/alias
  may finish only its original admitted image; an empty reused root without
  that intent is not adoptable. Initial publication's new binary without
  alias is legal only after current commits; the existing installer writer
  finishes the alias before intent clear. A settled retry verifies exact
  pair, entry and signed floor without republishing. Changed, missing,
  conflicting or unprovable evidence refuses before recovery effects.
  No public-entry repair is inferred from a missing intent or arbitrary
  historical mismatch. This is not real live Ext rebind or rollback proof.
- Provider selection/rollback retains the verified binding-reader-level
  fence; lower incompatible reader levels refuse before mutation. Local
  artifact provenance and readback do not waive separate ledger,
  old-writer compatibility and actual operational activation gates.
