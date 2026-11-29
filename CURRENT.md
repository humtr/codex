# Current Operating State and Verified Evidence

This document is a dated evidence index, not a contract or a second Work ledger.
[SPEC](SPEC.md) and its annexes own requirements; [ARCHITECTURE](docs/ARCHITECTURE.md)
maps the actual source; [ROADMAP](docs/ROADMAP.md) identifies remaining qualification.
The [documentation map](docs/INDEX.md) defines authority and status vocabulary.
Use the current authorized task or its ephemeral direct-development handoff
for active execution; a historical Work is not an implicit execution owner.

## Current Live Operating Snapshot

**Latest recorded targeted cutover: 2026-11-29, Orch continuity repair, `7342aa9c`.**
This table consolidates the existing dated receipts, not a fresh device probe.
A scoped cutover verifies only its targets; an earlier unchanged component
receipt is not new qualification. Requested model metadata is not physical
picker or engine evidence.

| Boundary | Latest recorded observation and its scope |
| --- | --- |
| Wrapper | Signed tag `612d22617576b08d2b479ad80ea62988401cc4c2`, sequence 160 (prerelease), byte-identical authorized reinstall at Cycle 1; SHA-256 `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a`. |
| Official upstream | Selected `0.172.0-faf17b`, retained `0.171.0-d8c43b-2` rollback (2026-11-28 rollout); activation-state and both executable digests unchanged at Cycle 1. |
| Provider | `0.1.0-6143ae0e`, sequence 70, PID 22796 at cutover; previous `313a3f74`. Authenticated and completion-ready. |
| Orch relay and MCP | `0.1.0-7342aa9c`, sequence 48, relay PID 11129 and MCP child 11162 (tunnel 11144); previous compatible `0.1.0-cf02acab`, sequence 47. Both running images match the signed artifact; four target health/readiness checks and original Work automatic continuation passed. |
| Codex MCP | `0.1.0-313a3f74`, sequence 10, previous `0.1.0-baf81737`; child 18010, tunnel 17981 preserved at Cycle 1. |
| Shell MCP | Last signed selection recorded `0.1.0-eb19e206`, sequence 16, previous `0.1.0-baf81737` (2026-11-27); child 10771 and tunnel 29378 preserved at Cycle 1. |
| ChatGPT MCP, tunnel runner, cdx | Prior full-stack signed receipt (2026-11-25) records `0c6de280`, sequences 5, 5 and 11 respectively. Cycle 1 observed the unrelated ChatGPT tunnel 23247 and MCP child 23446 preserved, not a new full-stack requalification. |
| AppHost | `26.1120.50957` selected in the 2026-11-27 authenticated receipt; existing profile directory identities preserved at Cycle 1. |
| Readiness and protection | Four MCP tunnels returned `200 ready`; relay healthy, target binary hashes matched signed artifacts; unrelated service process identities and protected directory identities preserved. These are point-in-time observations. |

The scoped Orch repair and Cycle 1 records below distinguish their exact
signed images, verification and activation boundaries. Earlier 2026-11-25, 11-27 and 11-28 snapshots
and all older dated receipts have been relocated to the historical archives;
no new publication, activation or full-stack test is inferred from this
documentation change.

### Unverified / Remaining Boundaries

The [roadmap](docs/ROADMAP.md) owns the outstanding checks. In particular,
the model/effort selection contract is not qualified: ordinary control,
Responses and delegated dispatch have not been shown to preserve the
authoritative account/session choice and actual Android picker. A later
source candidate, request slug or wire receipt is not a new live acceptance.
The independent whole-Wrapper integration requires its own exact-subject
review, gates, signed publication and activation evidence; Cycle 1 does not
qualify it. No active Work's status is
inferred from this document.

Other remaining boundaries include authenticated cross-entrypoint and
migration/reconciliation cases, actual physical TUI and clipboard behavior,
external Remote Control pairing, a restricted device promotion gate, physical
power loss and real 16 KiB-kernel execution. Previously accepted Termux
`/copy`, force-stop, handoff, AppHost shutdown and provisional Slice 7
receipts retain their original scope. See [remaining operational checks](docs/ROADMAP.md#8-remaining-operational-and-physical-verification)
and [presentation](docs/ROADMAP.md#11-deferred-codex-presentation-improvements).

---

## Recent Verified Evidence (Newest-First)

### 2026-11-30 — Independent source integration; operational application pending

The direct branch preserves the earlier checkpoint history and starts from
`bee983e986aa6195cfbe4c5c1ebf7b4423e01e84`. Remote branch and exact source were
read back independently; no old orchestration execution is required for this
checkout. Device directories and the prior Work's current status are not
freshly verified: the independent TermuxShell inventory request has returned
network timeouts followed by `Session terminated`. The original read call
identity is retained. No device mutation, old-effect replay or new live
settlement is claimed.

- [`1fbd5dd8`](https://github.com/humtr/codex/commit/1fbd5dd823436ff950e0e2ff8392f96e53af4aff):
  whole-profile publication through one no-replace filesystem boundary;
  strict Rust checks, ten binary unit tests under both permission masks,
  and independent review passed.
- [`e836d0ce`](https://github.com/humtr/codex/commit/e836d0cedff9de36d3abcee3a3eb3b47731ac5ba):
  common native/public finalization and exact recovery; Node 46/46 and
  targeted HTTP cancellation, overflow/persisted-prefix and independent
  review passed. The parity matrix covers twelve terminal/public-history
  combinations without importing a later result.
- [`58f72f44`](https://github.com/humtr/codex/commit/58f72f44fcea7546efd14e005f147bcad385aabc):
  Work-owned local scheduling revocation preserving unresolved originals;
  strict Rust checks, thirty binary unit tests under both masks and root
  review passed. Crash-before-audit and queued pre-detachment mutation are
  exercised without reaching an owner.
- [`3b013865`](https://github.com/humtr/codex/commit/3b013865439ce1638d69154d0ae233aa39501181):
  exact read-only SQLite lookup into the existing producer verifier;
  isolated source formatting/Clippy and three focused tests under both
  masks passed, including a live separate-process WAL writer with unchanged
  persistent bytes/inodes/modes and HTTP continuation/replay/compaction.
  An independent reviewer checked the actual upstream schema and bundled VFS.

- [`6ab48e11`](https://github.com/humtr/codex/commit/6ab48e112a0dae5cbaf0580bb505745b6e3d3caa):
  common durable progress rotates the existing receipt capability, preventing
  an old token from becoming valid again; fourteen common tests pass under
  both masks, including the reproduced old-token regression.
- [`6a02ab78`](https://github.com/humtr/codex/commit/6a02ab78988cf609bbe2331233575a03f5ff904e):
  one shell process-group guard observes exit without reaping, terminates
  descendants while PID ownership is retained, then reaps once; twelve unit
  and one compiled stdio test pass under both masks and independent review.
- [`d7afed67`](https://github.com/humtr/codex/commit/d7afed6796c390f6c3ee9c155c6b5808b305db04):
  explicit signed publication, immutable source tags, exact component release
  selection, staging without selection, and one shared-HOME kernel lease.
  Publisher/signature checks and cloud-applicable installer tests pass under
  both masks, including cross-PREFIX and killed-parent helper ownership.
- [`d4cb6da3`](https://github.com/humtr/codex/commit/d4cb6da3386432dddf87eed5538c1404a44bf8a7):
  utility work joins the same typed input, prefix, original-operation and
  finalization path. Persistent child and detached memory lifecycle tests
  pass; this does not establish Guardian tool-policy enforcement.
- [`f3c26614`](https://github.com/humtr/codex/commit/f3c26614a5ad6a46976210f4a970f96fb13a7a23):
  one common HTTP client replaces the two MCP copies; absolute request/RPC
  deadlines preserve effect uncertainty while preventing progress-renewed
  timeouts. Real TCP/socketpair regressions, common tests and ChatGPT MCP
  tests pass under both masks; independent root review passes.
- [`a225475b`](https://github.com/humtr/codex/commit/a225475b791d0d55a8410b610b0c0ebd1c26bb2c):
  repairs the four installer guard expressions rejected by the actual CI
  ShellCheck 0.9.0. The original diagnostics were reproduced; corrected code
  passes that version and 0.11.0, with six relevant installer tests under both
  masks. No linter rule or test was suppressed.

- [`a8283324`](https://github.com/humtr/codex/commit/a828332407a90d1f6b3e293724e364f7d3119d10):
  one pre-effect refusal for Guardian, Review and positively identified
  phase-two memory consolidation while their required enforced execution
  policy is unproven at the Native boundary. Historical outcomes remain
  first; JSON/SSE negative tests preserve state and zero effect counts under
  both masks. Detached phase-one memory, child continuation and legacy
  utility checks pass. This does not close restricted utility preservation.

All eight CI workflows passed at `a225475b`:
[Wrapper](https://github.com/humtr/codex/actions/runs/46322342375),
[Provider](https://github.com/humtr/codex/actions/runs/46322342448),
[Orch](https://github.com/humtr/codex/actions/runs/46322342384),
[Shell](https://github.com/humtr/codex/actions/runs/46322342387),
[Codex MCP](https://github.com/humtr/codex/actions/runs/46322342373),
[ChatGPT MCP](https://github.com/humtr/codex/actions/runs/46322342381),
[Codex-Ext](https://github.com/humtr/codex/actions/runs/46322342368), and
[Tunnel/supervision](https://github.com/humtr/codex/actions/runs/46322342376).
This includes the repository's Linux/Android build and Bionic gates, not a
signed publication or authenticated device test. Later commits require
their own results. Wrapper CI at `d4cb6da3` failed before Rust tests
on the four ShellCheck diagnostics, repaired in `a225475b`; Android packaging
passed but that run did not qualify Bionic smoke or the complete integration.

[Draft PR 36](https://github.com/humtr/codex/pull/36) runs the unchanged full
CI gates. The fallback host rejects pathname AF_UNIX socket binds with
`EPERM`; socketpair tests work. Affected local fixtures are recorded as
blocked, not skipped or represented as passing. Source, Linux/Android CI, authenticated behavior,
signed publication and operational activation are still tracked separately.
The live snapshot above remains its last recorded evidence, not this task's
post-deployment proof. The available GitHub connector has no workflow-dispatch
operation, and the inspected Actions browser is signed out. No signing secret
was accessed, publication trigger bypassed, or unverified image activated.
Restricted Native execution policy, exact existing-corpus/lineage continuity,
and signed compatible-pair/device qualification remain open.

### 2026-11-29 — Signed Orch continuity repair and live automatic reentry

- **Qualification.** R `cf02acabc11d0ee15bec7092c27d726ccb641ab3`:
  22/22 local gates and independent source review PASS. C
  `7342aa9c2367036c6c0949a2edf7b39b515da0d9`:
  13/13 affected gates and independent source review PASS.
  Both were published through the existing signed CI path as explicitly
  scoped noncanonical prereleases; no canonical tag or main movement.
  [R Orch CI](https://github.com/humtr/codex/actions/runs/46234215082),
  [signed supervisor CI](https://github.com/humtr/codex/actions/runs/46234217503)
  and [C Orch CI](https://github.com/humtr/codex/actions/runs/46236018693)
  passed. Actual signed old-to-R restart/continuation and R-to-C-to-R
  shared-ledger qualification used an isolated runit group and a local
  synthetic Provider, not a real account.
- **Live activation.** Scoped Orch relay and tunnel changed old → R → C.
  Current C sequence 48 and compatible previous R sequence 47 are retained;
  the existing shared tunnel runner selection and sequence 19 did not change.
  C executable SHA-256
  `02cc7674f90af76b0fd9cf5597fe99569a32ead653b6b4f07bf4e2a81469ab98`;
  R executable SHA-256
  `b4491d3c55789f54a4b3f0a1b782e6565b5a8d5ef310e83333fd5bbea229c745`.
  The actual relay and MCP child images matched C, both services returned
  HTTP 200 for health and readiness, and both compatible readers decoded
  the same 22 production Work snapshots (one active round-v1, 21 legacy v1).
  The verified signed supervisor helper was retained in an unselected
  generation; no other service or profile was switched.
- **Automatic continuation.** The original detached cutover worker settled
  once, the new runtime resumed the same Work and Lead generation, projected
  the accepted round's terminal outcome once, then derived and consumed a
  new continuation without a manually armed barrier, new worker, or forced
  wake. The real owner, original cursor and round identity were preserved.
  This is operational evidence for that continuity path, not proof of every
  possible failure or the pending model/effort P0 migration. Existing P0
  source was preserved throughout the scoped activation.

### 2026-11-28 — Cycle 1 independent review and signed cutover (`6143ae0e`)

- **Source and review.** Reviewed commit
  `6143ae0e192c4cf8233f95bf7e2d9cd2053c8e60` (parent `6e969fea79ded3a7c570cde78a58ccb180683af1`),
  16 files (+966/-182), includes six audited fixes, four scoped simplifications,
  local-first attached-participant outcome handling, and deterministic mock HTTP
  fixture repairs. The independent logical V2 (`V1` of Work
  `work_f62ec6b1a09b8956ca800ddd892806fe`) returned a formal PASS with zero
  blocking issues, challenge `verify_bf19a749cd31e08f`. The configured review
  model was `gpt-6-2-thinking` / `max`; the actual model engine was not separately
  attested. W4's complete 18/18 gate run passed against the byte-identical
  reviewed snapshot (`812b710eefeb4c8065837f606e65c509757b67f378df28030f0b84918388bea9`):
  four fmt, four locked strict clippy, both umask `0022` and `0077` locked
  test suites (daemon-client 6, Termux-Codex 5, Orch 34, Provider 93 with
  one existing ignored in each Provider run), Node 24/24 and doc links 24.
  Historical W3 fixture failure causality was not conclusively established.
- **Signed publication.** All jobs including signed publication passed in
  [Termux-Orch #46129039967](https://github.com/humtr/codex/actions/runs/46129039967)
  and [Provider #46129054046](https://github.com/humtr/codex/actions/runs/46129054046).
  Both stable release tags resolve to the exact reviewed commit. Independent
  readback verified Ed25519 signatures and archive/inner executable hashes with
  pinned key SHA-256 `0df170dae2d7234b4425fcdddaa4bd9b6e2104794d0541955b022631b1105fca`.
  Termux-Orch archive SHA-256 `70f44eb87d6830ed8851da7ff46dc643f49261942a4364b728d085cdaed98860`;
  Provider archive SHA-256 `1b791df030b51f632efe85d52901aafdfea17d03118f1891f1cc076e9d43e72c`.
  No Termux-Codex release or installation was requested for this unchanged component.
- **Detached cutover.** After explicit byte-identical Wrapper authorization,
  W2 waited for confirmed armed `wait_1d089561fff36323` before the three target
  services were stopped. The sanctioned command was
  `sv down chatgpt-provider termux-orch-tunnel termux-orch-relay && ./install.sh --require-signed --release wrapper --components chatgpt-provider,termux-orch --skip-upstream --no-setup && sv up chatgpt-provider termux-orch-tunnel termux-orch-relay`.
  Shutdown, signed installation, startup, live verification and worker exit
  all returned 0; the original Lead received W2's completion wake-up across
  the restart. Installed and running executable SHA-256 values match:

  | Process | PID | Signed sequence | Executable SHA-256 |
  | --- | ---: | ---: | --- |
  | `chatgpt-provider 0.1.0-6143ae0e` | 22796 | 70 | `520c8b967d4ed57b5bd960425d1ec57731d4e2b2a096ed3c6b900fd7f213f6d3` |
  | `termux-orch-relay 0.1.0-6143ae0e` | 22797 | 46 | `4c81f3071a39989cb34d4cb655046748bda60d6b03b7d49b06563bb7f4f3febf` |
  | `termux-orch` MCP child (tunnel `22799`) | 22833 | 46 | `4c81f3071a39989cb34d4cb655046748bda60d6b03b7d49b06563bb7f4f3febf` |

- **Live acceptance.** Worker and Lead both verified `/proc/<pid>/exe`, old
  target process exit, relay `/healthz` (`ok=true`, `rate_limit_hits=0`,
  `local_rate_limit_hits=0`, cooldown 0), Provider `/control/status`
  (`state=ok`, `auth_state=authenticated`, `host_running=true`,
  `completion_ready=true`), and all four `/readyz` responses (`200 ready`).
  Lead readback observed `local_observe_calls=18`, `remote_chatgpt_calls=2`,
  `ticks=18`, and Provider read/send limiter rejected/waited counters all zero.
  These are point-in-time new-process observations, not long-duration 429
  qualification.
- **Preservation.** Wrapper tag `612d22617576b08d2b479ad80ea62988401cc4c2`
  (sequence 160, published prerelease) was signature-verified and matched
  the installed bytes before and after the authorized reinstall: SHA-256
  `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a`,
  inode `528985` -> `1083461`. Upstream `releases/0.172.0-faf17b` remains
  selected, both retained upstream executable digests and activation-state
  digest are unchanged, and the protected `.codex`, legacy archive and both
  ChatGPT profile directory identities are unchanged (metadata only, not a
  recursive content attestation). Both target previous links select `313a3f74`;
  all earlier 35 Provider and 21 Orch generation executable hashes were
  retained, including `d2f70a01` and `ddd6a43b`. Unrelated Shell, Codex and
  ChatGPT tunnel PIDs (`29378`, `17981`, `23247`) and MCP child PIDs
  (`10771`, `18010`, `23446`) and their executable identities remained unchanged.
- **Evidence.** Local gate receipts: `$PREFIX/tmp/c174223f-loop2-w4.86DrOq`;
  signed CI receipts: `$PREFIX/tmp/f62ec6b1-signed-ci.S9A4dh`;
  cutover receipts: `$PREFIX/tmp/f62ec6b1-cutover.dgZuA4` (`commands.tsv`,
  `cutover.exit`, `install.log`, `pre.json`, `post.json`, `pre-health.json`,
  `post-health.json`, `post.log`, signed Wrapper evidence). Work completion
  requires a separate final receipt binding; the live acceptance recorded
  here does not claim that formal final verdict in advance.

## Historical Archives

- [Stage 2 milestones, earlier operating snapshots and dated receipts](docs/history/STAGE2_MILESTONES.md) (2026-11-22 to 2026-11-28).
- [Stage 1 milestones and dated receipts](docs/history/STAGE1_MILESTONES.md) (2026-11-16 to 2026-11-22).
- [AppHost shutdown audit](docs/history/APPHOST_SHUTDOWN_AUDIT_20261123.md) and [post-deployment audit](docs/history/PRODUCT_POST_DEPLOY_AUDIT_20261124.md).
- [Generation admission](docs/history/GENERATION_ADMISSION.md), [legacy Rust Core](docs/history/LEGACY_RUST_CORE.md), [legacy prompt path](docs/history/LEGACY_PROMPT_PATH.md).

The exact pre-refactor evidence index is retained at `97831be26231d2bc1006ca47859e3631be76ae8a:CURRENT.md`. The following dated headings are forwarding references for existing bookmarks.

### 2026-11-28 — Signed stabilization & simplification rollout (`313a3f74`)

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-28--signed-stabilization--simplification-rollout-313a3f74).

### 2026-11-28 — Closed-loop live F1→L1 review convergence (`d2f70a01` Provider / `ddd6a43b` Orch)

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-28--closed-loop-live-f1l1-review-convergence-d2f70a01-provider--ddd6a43b-orch).

### 2026-11-28 — Signed MCP short-wait, pre-validation, receipt pruning, and brief Provider pacing

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-28--signed-mcp-short-wait-pre-validation-receipt-pruning-and-brief-provider-pacing).

### 2026-11-28 — Signed relay-owned orchestration and Provider admission limits

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-28--signed-relay-owned-orchestration-and-provider-admission-limits).

### 2026-11-27 — Signed `front_marker` 429 storm & early `sendMessage` cooldown fix

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-27--signed-front_marker-429-storm--early-sendmessage-cooldown-fix).

### 2026-11-27 — Signed Phase 1 presentation and Orch verdict repair

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-27--signed-phase-1-presentation-and-orch-verdict-repair).

### 2026-11-27 — All-the-way MCP single-turn `chatgpt-provider` refactoring, `local-tools` archival, and live 3-MCP + Codex CLI verification

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-27--all-the-way-mcp-single-turn-chatgpt-provider-refactoring-local-tools-archival-and-live-3-mcp--codex-cli-verification).

### 2026-11-26 — Phase 2 Thin Option B refactoring, utility isolation, auto-project routing, and live A/B qualification

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-26--phase-2-thin-option-b-refactoring-utility-isolation-auto-project-routing-and-live-ab-qualification).

### 2026-11-25 — Phase 1 Option B hardening, local `0.1.0` activation on port 4319, and live A/B baseline

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--phase-1-option-b-hardening-local-010-activation-on-port-4319-and-live-ab-baseline).

### 2026-11-25 — Option B unified `startCompletionStream` breakthrough and isolated authenticated qualification

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--option-b-unified-startcompletionstream-breakthrough-and-isolated-authenticated-qualification).

### 2026-11-25 — E02 stopped after the first tool execution

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--e02-stopped-after-the-first-tool-execution).

### 2026-11-25 — E01 proof binary active on port 4319

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--e01-proof-binary-active-on-port-4319).

### 2026-11-25 — Official Codex CLI native tool round trip

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--official-codex-cli-native-tool-round-trip).

### 2026-11-25 — AppHost native return round trip

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--apphost-native-return-round-trip).

### 2026-11-25 — Local Native-return Provider selected

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--local-native-return-provider-selected).

### 2026-11-25 — Native-return handoff identity preflight

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--native-return-handoff-identity-preflight).

### 2026-11-25 — Native-return candidate and handoff tests

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--native-return-candidate-and-handoff-tests).

### 2026-11-25 — Provider Native-return P0 baseline and isolation

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--provider-native-return-p0-baseline-and-isolation).

### 2026-11-25 — Full-stack signed release alignment, `install.sh` setup, and `chatgpt-provider` streaming redesign

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-25--full-stack-signed-release-alignment-installsh-setup-and-chatgpt-provider-streaming-redesign).

### 2026-11-24 — Signed independent-audit fixes activated

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--signed-independent-audit-fixes-activated).

### 2026-11-24 — Independent review follow-up and repeat device audit

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--independent-review-follow-up-and-repeat-device-audit).

### 2026-11-24 — Product post-deployment audit

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--product-post-deployment-audit).

### 2026-11-24 — Signed Provider and Orch cutover

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--signed-provider-and-orch-cutover).

### 2026-11-24 — Slice 7 provisional acceptance

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--slice-7-provisional-acceptance).

### 2026-11-24 — Isolated CLI, connector, and Front follow-up

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--isolated-cli-connector-and-front-follow-up).

### 2026-11-24 — Slice 7 and Provider streaming follow-up

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--slice-7-and-provider-streaming-follow-up).

### 2026-11-24 — Isolated authenticated Gate A

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--isolated-authenticated-gate-a).

### 2026-11-24 — Isolated authenticated Gate C

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--isolated-authenticated-gate-c).

### 2026-11-24 — Slice 7 redesign candidate on Android Termux

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--slice-7-redesign-candidate-on-android-termux).

### 2026-11-24 — Codex compaction through ChatGPT Desktop

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--codex-compaction-through-chatgpt-desktop).

### 2026-11-24 — Concurrent account handoff, context rejection and upgrade checks

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-24--concurrent-account-handoff-context-rejection-and-upgrade-checks).

### 2026-11-23 — Android Termux force-stop recovery

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--android-termux-force-stop-recovery).

### 2026-11-23 — Signed Work project reuse and interactive launcher update

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--signed-work-project-reuse-and-interactive-launcher-update).

### 2026-11-23 — Read-only upstream canary and R-3/R-6 checks

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--read-only-upstream-canary-and-r-3r-6-checks).

### 2026-11-23 — Local in-TUI account switch repair

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--local-in-tui-account-switch-repair).

### 2026-11-23 — Provider and Orchestration development version restored on Termux

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--provider-and-orchestration-development-version-restored-on-termux).

### 2026-11-23 — Slice 5, Slice 7 and product completion audit

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--slice-5-slice-7-and-product-completion-audit).

### 2026-11-23 — AppHost shutdown candidate on Android Termux

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--apphost-shutdown-candidate-on-android-termux).

### 2026-11-23 — Stage 2 work order closeout

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--stage-2-work-order-closeout).

### 2026-11-23 — Stage 2 Slice 7B resilience on Android API 37 Termux

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--stage-2-slice-7b-resilience-on-android-api-37-termux).

### 2026-11-23 — Stage 2 Slice 7A: Durable Multi-Role Orchestration (`@TermuxOrch` / `mcp/termux-orch`, `F · L · W · V · R`) & Live E2E

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--stage-2-slice-7a-durable-multi-role-orchestration-termuxorch--mcptermux-orch-f--l--w--v--r--live-e2e).

### 2026-11-23 — Multi-Lane Parallel Execution (`0.1.0+multilane`) & Multi-Worker Iterative Loop Live E2E

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--multi-lane-parallel-execution-010multilane--multi-worker-iterative-loop-live-e2e).

### 2026-11-23 — Stage 2 Post-Audit Hardening (`ed3d9daf`), 3-MCP `runit` Tunnel Rollout, and Programmatic Linux-App Connector Registration & Live E2E

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--stage-2-post-audit-hardening-ed3d9daf-3-mcp-runit-tunnel-rollout-and-programmatic-linux-app-connector-registration--live-e2e).

### 2026-11-23 — Stage 2 Slice 6: Stateless `@TermuxChatGPT` (`termux-chatgpt-mcp`), Slim `BRIDGE.md`, and `chatgpt-provider` `runit` Enrollment

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--stage-2-slice-6-stateless-termuxchatgpt-termux-chatgpt-mcp-slim-bridgemd-and-chatgpt-provider-runit-enrollment).

### 2026-11-23 — Stage 2 Slice 5: `host/chatgpt-desktop` Generations & Slim `chatgpt-provider` (Native `local_function_signatures` & `gpt-6-sol-wm` `xhigh` Orchestration)

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-23--stage-2-slice-5-hostchatgpt-desktop-generations--slim-chatgpt-provider-native-local_function_signatures--gpt-6-sol-wm-xhigh-orchestration).

### 2026-11-22 — Stage 2 Slice 4: Stateless `@TermuxCodex` (`termux-codex-mcp`) over official `app-server daemon`

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-22--stage-2-slice-4-stateless-termuxcodex-termux-codex-mcp-over-official-app-server-daemon).

### 2026-11-22 — Stage 2 Slice 3: `mcp-kit`, `@TermuxShell`, `tunnel-client v0.0.21` & opt-in `runit` 3-state supervision

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-22--stage-2-slice-3-mcp-kit-termuxshell-tunnel-client-v0021--opt-in-runit-3-state-supervision).

### 2026-11-22 — Stage 2 Slice 2: `codex-daemon-client`, standalone `codex-ext` (`cdx`), §7 proof & live Termux install

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-22--stage-2-slice-2-codex-daemon-client-standalone-codex-ext-cdx-7-proof--live-termux-install).

### 2026-11-22 — Stage 2 Slice 1: Wrapper slimming, Ed25519 `SHA256SUMS.sig` signed release & live Termux cutover

[Original dated receipt](docs/history/STAGE2_MILESTONES.md#2026-11-22--stage-2-slice-1-wrapper-slimming-ed25519-sha256sumssig-signed-release--live-termux-cutover).

### 2026-11-22 — End-of-row atomic progress redraws and per-profile daemon tree summary

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-22--end-of-row-atomic-progress-redraws-and-per-profile-daemon-tree-summary).

### 2026-11-21 — Flicker-free progress, concise daemon summary, ancestor deferral & GitHub API rate-limit fallback

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-21--flicker-free-progress-concise-daemon-summary-ancestor-deferral--github-api-rate-limit-fallback).

### 2026-11-21 — Daemon synchronization release and live Wrapper cutover

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-21--daemon-synchronization-release-and-live-wrapper-cutover).

### 2026-11-21 — Independent review of `c64d3e31..5994956a` (isolated Android API 37 Termux)

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-21--independent-review-of-c64d3e315994956a-isolated-android-api-37-termux).

### 2026-11-19 — Stage 1 Graduation: `origin/main` Promotion, Stable `wrapper` Release & Live Device Cutover (CI + actual Termux API 37)

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-19--stage-1-graduation-originmain-promotion-stable-wrapper-release--live-device-cutover-ci--actual-termux-api-37).

### 2026-11-19 — Stage 1 Completion Candidate WP1–WP6 (isolated Android API 37 Termux)

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-19--stage-1-completion-candidate-wp1wp6-isolated-android-api-37-termux).

### 2026-11-19 — Live Device Maintenance: Shared Daemon Unification & DB Reconciliation (actual Termux API 37)

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-19--live-device-maintenance-shared-daemon-unification--db-reconciliation-actual-termux-api-37).

### 2026-11-19 — Upstream Thread Lifetime & Rollback Recovery Candidate (isolated API 37 Termux)

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-19--upstream-thread-lifetime--rollback-recovery-candidate-isolated-api-37-termux).

### 2026-11-19 — Default Daemon Package Selection, rev 2 (isolated API 37 Termux)

[Original dated receipt](docs/history/STAGE1_MILESTONES.md#2026-11-19--default-daemon-package-selection-rev-2-isolated-api-37-termux).
