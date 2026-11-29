# Wrapper preservation and independent review — 2026-11-30

## Status and authority

The whole restructuring task is **not complete and is not approved for release**.
This direct Pro session preserved the existing source, investigated the blocked
original Lead through live read-only owner interfaces, reviewed D7 in full
(57,713 characters), and performed focused verification on an immutable copy.
No product source implementation was changed by this session.

The authoritative existing Work remains
`work_6b7b423e600ca8cfc9bce704e40ea45b`, with its original Lead generation 1.
The latest observed Work state was `waiting_user`, event sequence 163; W41 was
completed and its Wait-Set remained armed. The original Lead round was accepted
but not projected or disposed. W33 still lacked a positively established remote
cessation/settlement in the retained Work context. No replacement Work/Lead,
new external model turn, cancellation, replay, forced state change, or ledger
edit was made.

This file is the temporary handoff for the present preservation/review operation,
not a replacement Work ledger or product specification. Product authority remains
SPEC and its annexes; the original Work retains D7, worker decisions and gates.

## Preserved immutable sources

Original baseline and remote main:
`97831be26231d2bc1006ca47859e3631be76ae8a`.

| Snapshot | GitHub branch | Exact source commit | Git tree |
| --- | --- | --- | --- |
| Original dirty candidate | checkpoint/pro-20261130-original | 7c823496fb19a21cb5e7f7232d4f2886ebf1a5d8 | 38eb7c3d665b31336f14c57ec2fa751c0e2e5ce9 |
| D7 development copy | checkpoint/pro-20261130-d7 | 351d2301eeda459f28ffe6dd7345798f95ee1a9e | 4f002659db03e141ef6829e179694071fb9e1d57 |
| Recovery through recorded W41 | checkpoint/pro-20261130-recovery | d5ae9142bd51022c31539eeb61b5f802f0becaa2 | e1e1676be1d87ca87df853294a51534d5e45401b |

These are source-preservation checkpoints, not accepted implementations.
Changes were committed by responsibility: contracts, installation/supervision,
receipt/Shell, native adapters, orchestration, and Provider. D7 and recovery
commits form incremental descendants of the preceding exact snapshot, so inherited
work was not collapsed into an unexplained single implementation commit.
Commit bodies identify source, verification limits, ownership and remaining work.

Captures include all 166 tracked files and, for D7/recovery, the two specifically
identified untracked Rust source files `producer.rs` and `project.rs`.
Before/after source manifests, copied bytes and original Git index hashes matched.
Committed file bytes were then compared against each captured manifest.
Original checkouts and indexes were not modified.

Ignored build products, original Git internals, credentials, profiles, user
session stores and runtime state were excluded. Secret-pattern scans found no
private-key, API-key, GitHub-token or JWT-shaped values in the captured sources.
This is a bounded scan, not a claim of exhaustive secret classification.

All three branches were pushed in one explicit atomic, no-tags push, and exact
ref SHA readback matched through both `git ls-remote` and the GitHub connector.
No workflow files differ from the captured baseline. Current branch triggers
do not match `checkpoint/...`; no release, deployment or signing was requested.
The review branch adds only this handoff and the synthetic probe below, preserving
the three source branches as exact source snapshots.

Local copies and evidence are under:
`~/prj/codex-pro-preserve-20261130/`.
The original directories remain `~/prj/codex`, `~/prj/codex-d7-6b7b` and
`~/prj/codex-d7-6b7b-recovery`.

## Demonstrated current continuity blocker

Observed installed binaries, not inferred from the development candidate:

| Component | Version/source | Executable SHA-256 |
| --- | --- | --- |
| Provider | 0.1.0-6143ae0e / 6143ae0e192c4cf8233f95bf7e2d9cd2053c8e60 | 520c8b967d4ed57b5bd960425d1ec57731d4e2b2a096ed3c6b900fd7f213f6d3 |
| Orch | 0.1.0-7342aa9c / 7342aa9c2367036c6c0949a2edf7b39b515da0d9 | 02cc7674f90af76b0fd9cf5597fe99569a32ead653b6b4f07bf4e2a81469ab98 |

The exact original lane was read using documented `POST /control/observe` with
`local_only:true`. Independent agent and root observations both returned HTTP
200, `state=settled`, `generating=false`, the same terminal message identity
and the same 1,196-character public result digest:
`bba0b41a3e42b51c4402d16d618a6b07cb7656d4d4f083c606d66603329f9ecb`.

The raw receipt is preserved privately outside Git in
`owner-evidence/original-lane-receipt.json`, SHA-256
`01d69f45550b0e74a6e17f8687b27da49e38ec9048995dcf6b3365457130e71c`.
It is forensic evidence, **not an admitted owner import or authority to rewrite
Work state**. Conversation identities and raw result text are intentionally not
copied into this public handoff.

Installed Orch `owners.rs:555-605,643-669` requires additional exact
account/chat/project/current-branch/user-marker evidence before projecting that
terminal result. Reads with output limits 100 and 8 both failed with
`response_too_large`. Installed Provider `page_driver.js:27,182-184` caps the
entire upstream response at 8 MiB; `readChat:1200-1223` fetches the full
conversation before applying the requested output limit. This is not a Termux
network outage and lowering the output limit cannot address it.

The retained original round is therefore fenced with
`lead_round_marker_scope_unconfirmed`. Periodic relay reconciliation already
revisits the same failure; another wake or budget extension cannot manufacture
the missing evidence. No direct claim/takeover/import action exists in the
inspected live catalog.

Ordinary Provider activation is not a safe recovery experiment here:

- Existing driver injection returns immediately if the renderer global exists
  (`page_driver.js:21-23`, `driver.rs:286-294`); there is no supported hot update.
- Normal Provider shutdown invokes host shutdown and `Browser.close`
  (`main.rs:322-334`, `driver.rs:321-324`, `host.rs:453-462`).
- Caller disconnect also causes the supervisor to stop its owned children;
  killing the process is not a host-preservation mechanism.
- The current original lane is held in the renderer's `activeTurns` closure.
  There is no admitted export/import or host/CDP handoff.
- A second Provider cannot legitimately acquire the active profile lease.
- The original local receipt lacks the scope/marker proof the consumer needs.

Preserve the existing Provider/AppHost and original Work. Do not delete history,
raise a cap and declare the lifecycle repaired, drop the marker check, import
handwritten metadata, or resend the original. Any future recovery implementation
must qualify exact evidence acquisition and receipt-preserving migration before
activation. A bounded read projection is a possible design direction, not an
available or tested recovery primitive in the installed runtime.

## Structural findings

Two independent source reviewers read exact D7 and inspected the same immutable
recovery subject. Root checked the significant owner/caller source paths.
These are advisory source reviews; neither is a formal final acceptance.

### Preserve the real improvements

| Responsibility | Observed improvement |
| --- | --- |
| Transport receipts | Existing ReceiptStore now uses private ReceiptToken/PendingReceipt identities and one locked transition owner; blind path-based release/write/prune APIs were removed. |
| Shell reentry | Historical claim/result lookup precedes mutable HOME/cwd/shell validation; new-effect preparation occurs only for a new exact claim. |
| Codex thread/turn dispatch | Codex MCP and Orch share DaemonClient::dispatch_turn. Assigned thread identity must be durably recorded before turn/start; each consumer retains its own existing receipt/Work authority. |
| Provider originals | Existing ResponseThreadMap retains logical original, exact attempts, native facts and current binding with distinct lifetimes. JSON/SSE final disposition and prefix commit through the same owner. |
| Project creation | create_owned reserves before POST, retains assigned ID, and verifies the exact owner object instead of treating a name match as execution proof. |

Do not merge these distinct effect and consumer owners into a universal executor
or another ledger. TurnIntent and ParticipantSettlement already existed in the
original snapshot; their entire implementation is not new D7 progress.

### Remaining whole-owner work

1. **Provider public projection.** readChat filters hidden assistant content but
   not hidden user content. A synthetic public-API probe demonstrates this below.
   Stream thoughts/analysis and final items use different eligibility paths;
   existing tests explicitly expect private/hidden content to be emitted.
   One public classification/projection contract must govern read, sync, stream
   and final items. Structural ancestry remains separate from public text/count.

2. **Native disposition.** cdp.rs:444-483,794-824 and
   driver.rs:755-980,1018-1067 independently interpret accepted, rejected,
   temporary and uncertain outcomes and decide persistence/release/fence.
   Reuse the existing typed NativeDisposition and existing state owner for the
   transition; retain the distinct delivery channels.

3. **Canonical continuation projection.** normal caller-built entry,
   settle_original, recover_original_at and legacy unavailable bindings
   repeat parts of projection construction. The existing owner should construct
   canonical binding/output from actual original intent and native fact.

4. **Provider functionality.** exact existing-corpus adoption, safe direct SQLite
   evidence, Guardian/Review child/parent continuity, persistent Title/Memory,
   broader compaction and utility reattachment remain unavailable/incomplete.
   Current picker authority remains unqualified; native prep ACK precedes
   startCompletionStream without D7's awaited beforeFirstDispatch boundary.
   These are unfinished scope, not all newly reproduced regressions.

5. **Orch execution authority.** pending_lead, rollover dispatched/chat fields,
   replay dispatched_until and delivery dispatch identity remain actively written
   alongside LeadRound. They are not merely legacy decode fields.
   Work creation still calls bind_project before deterministic Work construction.
   Report/terminal/outbox changes do not yet share D7's full immutable consumer
   event and owner ACK lifecycle.

6. **Installation and supervision.** installer readiness policy, unsigned
   checkout-first helper selection, direct stateful generation-link changes,
   and candidate profile generation after staging remain. These files are
   byte-identical between original and recovery. Standalone daemon stop after
   releasing the upstream lock also remains an unfinished D7 boundary.

7. **Other original scope.** native read-only monitor, complete writer migration,
   compatible rollback/drain, whole-source acceptance and operational proof are
   not complete. The current candidate is not merely awaiting a final small fix.

## Verification performed on the preserved source

Subject: `d5ae9142bd51022c31539eeb61b5f802f0becaa2`.
Build output was placed outside the source checkout. No live inference, account,
profile or service mutation was involved.

### W40/W41 focused HTTP regression: PASS at this boundary

Run in actual Termux for each umask 0022 and 0077:

```sh
cargo test --manifest-path providers/chatgpt/Cargo.toml --locked --offline w40_responses_preserves_continuation_refusal -- --nocapture
cargo test --manifest-path providers/chatgpt/Cargo.toml --locked --offline w41_ -- --nocapture
```

Both commands passed for both umasks. These select three tests total per umask.
The fixtures exercise JSON/SSE typed refusal, misleading rate-limit detail,
retry-hint suppression, bounded detail and unrelated classification controls.
The original exact refusal remains `original_continuation_unavailable`.
This supports W41's narrow classifier repair; it is not full Provider approval,
a formal Work verdict, a complete 18+14 gate run, CI or live acceptance.
Logs and completed process receipt: `verification-w41/` outside Git.

### Hidden-user public projection: reproduced contract failure

Run the committed, entirely synthetic probe from this repository:

```sh
node scripts/review_hidden_user_projection.mjs providers/chatgpt/src/page_driver.js
```

Expected exit on the preserved candidate: **1**.

The unmodified complete driver is loaded into a Node VM, its exported readChat
is called, and only /me and conversation GETs are mocked. Unexpected requests
and non-GET calls fail. All content and identities are synthetic.

Observed messages: `m1,m2,m5`; expected: `m1,m5`.
Observed public user count: 2; expected: 1.
The hidden user marker is exposed; hidden assistant and raw-cot controls are
excluded. Identity verification remains true. No real private user data was read.

Source SHA before/after:
`fbef8344292331083c454b694bf23edbeb471ea2603c728a6fb79e83a2b5a486`.
Probe SHA:
`8eac3dabf2f2f41230e00fb24e634df6e1ecbdfa530e5d4eae85f01293a97558`.
Original probe log SHA:
`52e89a7beacf4d5caf88a88854192c4f052e754730e0e24713a38a035b6ba280`.

The failing probe is review evidence, intentionally not a passing release gate.
Existing page_driver tests around 1599/1653-1656/1680-1683 encode incompatible
hidden/thought/analysis expectations. Passing that suite alone cannot establish
the D7 public projection contract.

## Remaining completion conditions and resumption

Source preservation and source-level diagnosis are complete for this operation.
Original Work ownership/settlement is unresolved. Whole implementation,
legitimate-feature preservation, independent integrated/formal acceptance,
required Linux+Bionic/actual-device gates, final product commits, signed release,
safe activation, post-activation behavior and final settlement remain incomplete.

There was no local-access outage; the one-hour GitHub fallback policy was not
triggered. Work stayed on independent TermuxShell with GitHub used for preservation
and independent ref/workflow inspection. TermuxBridge was not used. The protected
0.170+ services/profiles, Full/Core, accounts and rollback state were not changed.

Resumption requires an admitted way to establish the original round's missing
scope evidence and preserve its exact receipt, followed by normal owner
reconciliation of the same Work/Lead. Until then, further immutable-source review
is safe; taking over the owned D7 implementation or activating this partial
candidate is not justified. Do not interpret the retained Wait-Set as proof that
the blocked continuation can currently run.
