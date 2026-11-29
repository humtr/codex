# Codex for Termux — Product Specification

**Authority:** Normative, release-independent product contract.

This document defines what the product guarantees and the principles by which
its design must be evaluated. Detailed observable contracts belong in the
[Normative annexes](docs/INDEX.md#normative-annexes). Source ownership belongs in
[ARCHITECTURE](docs/ARCHITECTURE.md); actual qualification and operation in
[CURRENT](CURRENT.md); deferred work in [ROADMAP](docs/ROADMAP.md).
[AGENTS.md](AGENTS.md) governs engineering conduct, not runtime policy.
A release, an implementation, a test result or a historical report cannot
override this specification. Change the contract deliberately, not merely
because a version or implementation changes.

## 1. Purpose and priorities

Codex for Termux provides one public `codex` entrypoint for official upstream
Codex on AArch64 Android API 24+ (`aarch64-linux-android`). It adapts the
execution environment, not the upstream conversation or execution engine.
Optional independently installed companions extend access and continuity
without becoming prerequisites of standalone Codex.

In descending priority order, preserve a working and recoverable upstream
path; protect system, authentication, profile, session and installed runtime
state; preserve upstream process, conversation, approval, tool and daemon
semantics; make installation, update, activation and rollback crash-safe and
fail-closed; keep the Wrapper small (no external runtime library dependency
beyond libc), fast to build and near-zero overhead on ordinary startup;
maintain independent, optional companion executables/services; require
evidence at each actual qualification boundary. Convenience and throughput
never justify loss of authority, correctness or recoverability.

The clean Wrapper rewrite does not execute or depend on archived legacy
implementations. Historical lineage is provenance, not a compatibility route.

## 2. Continuous upstream adoption

The product follows official stable OpenAI Codex releases without requiring a
Wrapper revision when a new archive satisfies the existing adaptation
contract. Discover changing releases and package contents from their
authoritative sources, validate semantic layout and bytes, adapt by verified
rules rather than version-specific offsets or inventories, probe the candidate
in an isolated account-free home, then activate atomically. An unsupported
layout fails closed, retaining the current and rollback generations.

The official upstream archive and digest are the input authority. Local
upstream adoption requires neither a source checkout nor a compiler, signing
key, CI availability or external cryptographic tool. Wrapper installation and
upstream generation activation are independent transactions. Compatibility is
defined by the Wrapper API, persistent schema and patch policy; the Wrapper
artifact digest is provenance, not by itself a reason to rebuild. Preserve
compatible active and previous generations across Wrapper replacement. A
deliberate force-rebuild or changed adaptation policy may require re-admission.

Unpinned discovery must not downgrade an installed upstream or accept changed
official bytes for an installed version. Explicit version, offline path and
rollback requests retain their declared semantics. A remote compatibility
canary is read-only, never an availability dependency. See
[DELIVERY](docs/spec/DELIVERY.md).

## 3. Design and authoritative ownership

A concept has one authoritative owner, decision, contract and effect. Separate
components because their responsibilities and failure boundaries differ, not
to duplicate an executor, controller, credential store, selection policy,
conversation index, task ledger or lifecycle. Derive views from their owners;
persist only state necessary for the responsibility and its recovery. Reuse
real interfaces and eliminate superseded paths rather than normalizing a
temporary workaround into a parallel implementation.

| Domain | Authoritative responsibility |
| --- | --- |
| Installer | Wrapper executable replacement, prior executable and its transaction receipt; independent signed companion admission when explicitly selected |
| Wrapper / release-builder | Public command dispatch, official upstream discovery, archive adaptation, immutable upstream generation, activation and rollback, Termux execution boundary, read-only diagnostics; builder prepares the generation, not a second updater |
| Official upstream Codex | Authentication, threads, rollouts, SQLite, writer locks, approvals, tools, compaction, idle lifetime, upstream model/provider decisions, daemon and Remote Control lifecycle |
| ChatGPT AppHost / Provider | AppHost account and conversation authority; Provider owns the account-scoped adapter, effective model/effort resolution, actual turn correlation and transport into that authority |
| External profile launcher | Explicit home, profile and provider configuration; Wrapper supplies only the declared non-clobbering shared-home binding |
| Independent MCP connectors | Stateless adapters and transport receipts; no second downstream executor or user conversation database |
| Orchestration runtime | Durable Work, typed events, participant ownership, Wait-Set, effect reconciliation, verification disposition and delivery; underlying owners retain their threads, turns, selection and effects |
| Opt-in service supervisor | Selection, observed running identity, pending activation and rollback of enrolled service generations, independently of other services |

The independent `codex-ext` / `cdx`, AppHost, Provider, Shell/Codex/ChatGPT MCPs,
optional Orch and tunnel remain separate executables and services. Standalone
Wrapper never compiles them in, spawns them on ordinary execution, or depends
on their availability. Failure of an optional component cannot veto
standalone qualification or update. The Shell recovery plane remains
independent even when Codex and ChatGPT are unavailable. See
[BRIDGE](docs/spec/BRIDGE.md), [SUPERVISION](docs/spec/SUPERVISION.md) and
[ORCHESTRATION](docs/spec/ORCHESTRATION.md).

## 4. User intent, dynamic adaptation and continuity

The product respects explicit choices and uses dynamic authoritative discovery
where the environment can change. It does not hardcode current model versions,
invent supported capabilities, infer consent from automation, or reduce an
available capability merely to simplify an adapter. Stable invariants guide
adaptation to new supported versions and capabilities.

For ChatGPT-backed execution, the Provider must resolve a single model/effort
pair against the authenticated account's real eligible catalog and ordered
effort capabilities. Its one resolution contract applies equally to control,
Responses, direct and delegated entrypoints. Use explicit current intent, then
the authoritative selection of an existing session, then an explicit user
preference, then the latest eligible full non-Pro reasoning model at its
highest supported effort. A new independent session follows latest unless
explicitly pinned; a deliberate selection pins the pair. Omission is not an
explicit Auto or Instant choice. Do not silently downgrade, manufacture effort
support, substitute a utility model or reinterpret an explicit Auto choice.
If capability or existing selection is not established, resolve through the
owner or fail before effect; a requested slug or previous assistant message
does not establish current picker state.

Preserve the effective pair through delegation, delivery, retry, reentry,
rollover, account-scoped binding and reconnection unless explicitly changed by
the user. No role-specific resolution policy, parallel managed send path or
duplicate selection ledger. Other providers retain their own upstream
authority. Installation and profile generation must not manufacture explicit
preferences or silently overwrite them. The detailed owner contract is
[CHATGPT_PROVIDER](docs/spec/CHATGPT_PROVIDER.md).

Preserve conversation and thread identity, account isolation, writer ownership,
explicit handoff and authorized process effects. A transport acknowledgement
is not execution or settlement. Recover uncertain effects using stable request
identity and the original owner; do not replay them, infer settlement from
unrelated history or create duplicate participants. A failed attempt is evidence
for proportionate recovery within the authorized objective and budget, not an
automatic end of the objective. Verification and recovery are distinct.
Cancellation, terminal disposition and escalation must not accidentally
reopen effect admission. See [ORCHESTRATION](docs/spec/ORCHESTRATION.md).

## 5. Standalone execution and protected boundaries

Wrapper owns only top-level `update`, `doctor`, and `wrapper`. Block the
unadapted upstream self-updater, including after global flags. Wrapper-owned
commands after leading upstream flags fail with usage status 2 and direct
invocation guidance. Other argv, including option values and post-`--` prompts,
pass to official upstream byte-for-byte. Exact help/version output uses a narrowly scoped fast path, not a read-only
diagnostic guarantee. Unsupported Linux sandbox modes fail with usage
status 2; never install, repair or invoke bwrap. See
[USER_INTERFACES](docs/spec/USER_INTERFACES.md).

Before exec, preserve process/TTY/stdio/signal/exit semantics, use environment-
derived paths, fence incompatible preload and display variables, provide the
managed Termux resolver/config/temp descriptors and timezone/TLS adaptation.
Never create, modify, chmod or delete the system resolver, user auth, upstream
SQLite or rollout files. Prebuilt Android Wrapper installation requires no
Rust/Clang/Cargo. Ordinary launches must not prune, probe optional services or
perform unnecessary writes. The managed config preserves user and upstream
precedence; the exact adaptation and qualification rules are in
[DELIVERY](docs/spec/DELIVERY.md).

Wrapper may only prepare narrowly scoped daemon compatibility defaults and
non-clobbering shared-home links. Existing dedicated selections, prior launch
traces and user files remain intact on ordinary launch. After a successful
explicit update or rollback, align only eligible initialized daemon homes;
use verified upstream lifecycle commands, preserve stopped homes and report
per-home failures. The external caller chooses profiles; auth and sockets
remain isolated. Conversation/config sharing uses the declared safe binding,
including exact-line merge of shared append-only logs. Upstream remains the
writer and executor.

Public update, rollback, recovery, read-only check, status and doctor behavior
are defined by [DELIVERY](docs/spec/DELIVERY.md). Doctor and update --check inspect without journal repair, artifact download
or installed-state mutation; recovering status is distinct. Activation is explicit, atomic, identity-bound and
recoverable; a partial or contradictory transition is not success.

## 6. Safety, qualification and release acceptance

Protect permissions, account and profile selection, secret material,
unrelated processes, immutable artifacts and rollback generations. Never
bypass an approval or owner lock, replay an uncertain effect, erase evidence
to recover, or weaken an admission gate to obtain a passing result.
Self-built components use the shared pinned Ed25519 signed-manifest contract;
official upstream archive adaptation retains its separate digest authority.

Qualification must cover the actual producer/consumer boundary, including
failure, concurrency and recovery paths. Independently establish expected
behavior and bind the result to the exact reviewed subject. Preserve these
distinct boundaries:

1. Source/lint: formatting, strict lint, dependency-lock boundary, shell and
   tracked document/anchor checks.
2. Unit and synthetic fault tests: both umasks 0022/0077, interruption,
   transaction recovery and provenance, as applicable to the changed owner.
3. Linux + Android Bionic CI: NDK target, smoke and 16 KiB ELF geometry.
4. Actual isolated Android/Termux: real official archive, upgrade/rollback,
   daemon lifecycle, PTY, read-only doctor and shared-home.
5. Authenticated/external client: actual account, inference, Remote Control
   pairing, and user-facing model/effort selection where affected; wire,
   fixture and request metadata are not physical picker or engine evidence.
6. Publication: exact peeled tag commit, release metadata, prerelease state
   and downloaded signed asset bytes.
7. Activation: explicitly authorized device cutover, actual running identity,
   readiness and rollback preserved.

A source PASS does not prove physical UI, signed publication or activation.
Do not call a defect resolved at an unobserved boundary. Repair an actual
failure through its owner, verify again and preserve the evidence; do not
replace a required gate with counters or a weaker proxy.
