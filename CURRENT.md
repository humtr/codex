# Current Operating State and Verified Evidence

## 2026-12-01 — Rework in progress after a real long-task failure

The active C80 runtime is not qualified for ordinary long-task completion.
After the 2026-11-30 marker-only checks, an actual `codex -p chatgpt` comparison
request ended with `the native result cannot be safely published`. Its native
public answer contained 15,458 characters; the Core rollout retained a
1,037-character answer fragment. The original remains `projection_unavailable`,
with successful native settlement and no public message identity. It has not
been resent or rewritten as success. Schema 9 now has 116 bindings, ten
Originals, twelve native selections and zero native admissions at the fresh
2026-12-01 readback. The fixed 421-ID cutoff and all prior facts remain intact.

Unmodified baseline/C80 differential fixtures establish a regression class:
a distinct private completed message erases an otherwise public answer only
in C80. They do not reconstruct the missing event trace of the actual failed
request. Both versions also prematurely commit native answer snapshots,
which can discard a later same-ID rewrite or split a strict extension with
an invented separator. The rework branch gives the full answer one item and
one turn-completion owner, keeps native head and public answer identities
separate, and applies exact public-answer recovery inside the original branch.
Source and synthetic checks are not yet a live-resolution claim.

The user has explicitly authorized scoped normal shutdown, replacement and
restart. Preserving every old Core PID is no longer a prerequisite. A private
actual S19 tunnel, C16 Shell and official Core 0.172 tree exited through the
existing supervisor's normal `sv down` path without force. Live migration still
requires draining affected work, retaining profiles/state, and replacing only
the enrolled owners. The unrelated services and historical unknown effects
remain protected. The earlier November receipts below retain their original,
limited scope; they do not establish this new long-task boundary.

---

This document is a dated evidence index, not a contract or a second Work ledger.
[SPEC](SPEC.md) and its annexes own requirements; [ARCHITECTURE](docs/ARCHITECTURE.md)
maps the actual source; [ROADMAP](docs/ROADMAP.md) identifies remaining qualification.
The [documentation map](docs/INDEX.md) defines authority and status vocabulary.
Use the current authorized task or its ephemeral direct-development handoff
for active execution; a historical Work is not an implicit execution owner.

## Current Live Operating Snapshot

**Fresh Termux observations: 2026-11-30 21:48 KST.** Signed Provider C80
is selected and running with R79 retained as rollback. Actual C78-to-C80,
C80-to-R79 and R79-to-C80 transitions passed independent review. All three
same-child ordinary Core consumers completed successfully and passed separate
file-lineage and authenticated Native readback. Both earlier rejected requests
remain failed historical records; only three genuinely new requests were
executed. Other companion entries retain their independently observed state.
Source CI, publication, private fixtures, activation, Native effects and
delivery remain distinct evidence boundaries.

| Boundary | Latest observed state and its scope |
| --- | --- |
| Wrapper | Signed C161 installer from `035129ed`, sequence 161, operationally applied. The Wrapper executable is byte-identical to the prior signed image: SHA-256 `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a`. |
| Protected official upstream | Selected `0.172.0-faf17b`, retained `0.171.0-d8c43b-2`; both recorded archive hashes match the corresponding official release assets. The existing activation-state digest is unchanged. |
| Provider | C80 `0.1.0-ce15c8c1`, sequence 80, running PID 22226 / start ticks 81185178; R79 `0.1.0-4cc60beb`, sequence 79, retained as previous. Actual executable SHA-256 `4922605728d95272dfaab70d330bfc94709a5763173b7358f8700470b58189b8`; committed activation `fd43bf8c2d384d318ae707251b12b246`. Actual upgrade, rollback, return and same-child completion passed; the final same-account status is authenticated, ready and idle. |
| Orch relay and MCP | `0.1.0-7342aa9c`, sequence 48, previous `0.1.0-cf02acab` sequence 47. The earlier automatic-continuation receipt remains historical; the retired development Work is not running again. |
| Codex MCP | `0.1.0-313a3f74`, sequence 10, previous `0.1.0-baf81737`. |
| Shell MCP | `0.1.0-eb19e206`, sequence 16, previous `0.1.0-baf81737`. Independent TermuxShell is available. |
| ChatGPT MCP | `0.1.0-baf81737`, sequence 8, previous `0.1.0-0c6de280`. |
| Codex-Ext | C25 `0.1.0-9fb7d46d`, sequence 25, operationally applied; previous `0.1.0-72348a3b` retained and executable. |
| Tunnel runner | Selected `v0.0.21-612d2261`, sequence 19, previous `v0.0.21-72348a3b`; the separately preserved signed sequence 20 is not the selected generation. Verified S21, S22 and S23 are staged and remain unselected. Signed S23 passed the private actual-Go retirement qualification below; the four legacy production owners retain their separate migration block. |
| AppHost and profiles | `26.1120.50957`, previous `26.1117.41037`; existing authenticated profile retained. The default home and seven managed profiles share the same physical sessions, archive, SQLite and writer-lock domain. |
| Provider durable state | Schema 9, 115 bindings, nine Originals and zero pending admissions. All six Originals present before the R79/C80 roundtrip, including both positive rejections, remain exact; three newly authorized requests added three settled Originals. All 113 legacy bindings remain preserved, including the nullable `native.lane_id: null` migration. The original cohort still freezes 421 prior IDs under activation `8904590af67e4321add88921efa82406`; the historical empty Original and two headless legacy bindings remain intact. |

The earlier fourteen-manifest current/previous inspection passed pinned-key
signature and installed-file checks. New artifact admission is recorded below.
Neither inspection establishes every authenticated execution path.
The protected profiles still use their existing header-free Provider config;
no source candidate or generated replacement profile was applied to them.
The point-in-time zero-active-turn status is not an atomic admission drain
or proof that every historical remote effect is settled.

### Unverified / Remaining Boundaries

The [roadmap](docs/ROADMAP.md) owns the outstanding checks. Authenticated
ordinary control and the official no-daemon Core Responses consumer now have
actual accepted receipts below. Explicit `gpt-6-2-thinking` / `max` is preserved
at the account-scoped Native wire boundary. The inspected owned ChatGPT chat
showed Latest and Extra High, but an authoritative mapping from that effort
label to `max` is still unproved; receipts retain `scope: wire_only` and
`picker_verified: false`. Default-daemon and full delegated acceptance remain
separate. Restricted Title/Guardian/Review/consolidation policy remains
unavailable in the inspected Native interface and fails closed. The four
legacy Go/MCP owners cannot be replaced while preserving their protected
Core stdin owners through a supported API. Staging and private qualification
do not close those live migration boundaries. No active Work's status is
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

### 2026-11-30 — Actual C80/R79 roundtrip and same-child recovery

The exact signed candidate `ce15c8c110ad5964fdfb2c5bfb158196d7091c9a`
and compatible rollback `4cc60bebf0b799097c117e20d50b6f36469a664f`
completed the planned operational sequence after source, publication,
staging, private compatibility and independent admission. Root production Go
`resume-live-provider-r79-c80/production-go.json`
(`ad2b3a39279c9f0b9635ab845e2e9a9a923451ccd30c3d2e889c5265f83de4f0`)
binds those exact proofs and a fresh unchanged C78 baseline.

| Actual transition | Running PID / start ticks | Originals preserved within transition | Root completion SHA-256 |
| --- | --- | ---: | --- |
| `activation-1`: C78 to C80, previous R79 | 26424 / 81133877 | 6 | `5b570ab9824775ebf191e7ab3add3b8834f9752bdea440c5e45868f8d589b171` |
| `rollback-1`: C80 to R79, previous C80 | 10768 / 81164330 | 7 | `7860102f69158c89233af0281d00ad7ee176a79725a7b1e95d8290675e7b860e` |
| `return-c80-1`: R79 to C80, previous R79 | 22226 / 81185178 | 8 | `491d11d4c9ee24c477df8dea859d9791a45b21e12e827ab3ee132b7756b29193` |

Each completion is under `resume-live-provider-r79-c80/<transition>/`.
The unchanged S23 transaction and positive owner/idle guard established a new
signed process incarnation, retired its predecessor, and retained the exact
compatible rollback. Each supported Host restart was followed by the same
known authenticated account, readiness and no active turns. Within each
transition the entire Provider state before activation, after activation and
after authentication is semantically identical. Only current, previous and
the Provider process changed among 77 protected entries; all nine protected
Core identities, 115 bindings, original cutoff and state identity survived.

Independent receipts under
`resume-supervision-review/provider-r79-c80-live/` are:

| Receipt | SHA-256 |
| --- | --- |
| `activation-1.json` | `1eacd0125d9972f9087cbaf49f475e846338f91a740bee3deffd124e2b0ce07b` |
| `rollback-1.json` | `9c6ed8f2f617ecada91088e7ec096b2cae124a23af8f15d9fca66f53e7a9f2be` |
| `return-c80-1.json` | `0f920b8f50b9a88cdae4fd9e54ff9a49d78a87e2b46cbad9da0b7de36403a139` |
| Connected transition readback `roundtrip.json` | `3ef18320ad9de2b53b2f4d33e6b73f34603d5a261c752e0e175de6b8f51b5fb5` |

The ordinary consumers use the same existing Core child
`01a22bf6-3b3e-7c02-80b2-c6bfea0abda4`, physical rollout, window, account,
project and Native conversation. Each uses explicit `gpt-6-2-thinking` /
`max`, zero HTTP/stream retries, and a new prompt that does not contain the
expected marker. All three exit zero with exactly the remembered marker in
Core stdout, answer file, durable completed public response and Native saved
assistant message. The source parent and all unrelated bindings stay exact.

| Consumer | Input / prior / completed prefix | New Original | Caller completion SHA-256 |
| --- | --- | --- | --- |
| `c80-recovery` | 13 / 10 / 14 | `resp_ccc54e6e1700b198` | `500cc19569afd3aa2e1ba65e7ac32f38fdf83dc261233829ccd0276919981e09` |
| `r79-resume` | 15 / 14 / 16 | `resp_b4e3a46191413583` | `f1b9f555765d594ef12716260011d4827b9f8920af02e17510e4359a9be423e2` |
| `c80-resume` | 17 / 16 / 18 | `resp_0aa1226ef34d8535` | `50535665a8fce80db0c6fd8dc869ee01e109ffafec62e3d00978be9ead357e36` |

Caller completions are under `resume-paced-consumer-qualification/<leg>/`.
Every leg adds exactly one genuinely new active/covered user, one Original
and one settled fact, with zero pending admissions. The initial two rejected
Originals `resp_3d70ab4200b52d71` and `resp_94a2fd620d67d77d`, their nonces,
coverage and positive rejection evidence remain unchanged. The first recovery
quotes exactly historical input interval `[10,12)` while dispatching only its
new user. Later continuations retain that settled prefix without re-quoting
or reactivating the rejected users. All failed source bytes remain in the same
child file, which grows from 36 to 46, 56 and 66 rows. The parent remains its
exact original 24 rows and digest `414e60139cef5bbdaf6ed9b1956681be7145257430fdc12c676330bc26bcc2ad`.

| Consumer | File-only lineage receipt SHA-256 | Independent Native receipt SHA-256 |
| --- | --- | --- |
| `c80-recovery` | `54707ef2ae8499eee46df634529355091335aa8273f160f1509129c069eebeb5` | `a063469ae4f4c225d0bf53ac468bc597a61a98d9caccf885de82eb6119839ee2` |
| `r79-resume` | `edb00eb6f75d02fee1b9e8c20330da99014d89c6f7a5c9670ff6c37868a7de25` | `930b3e072f9d2f554ed65dc3dd3573f1681b30bf64a1ab94a4dc09d8c7604a51` |
| `c80-resume` | `e82ea290b7402a92ed7039efe0a0446c77251bccd97a7f4169a46cc22ea3cf1d` | `ad334f1e016382e6a5ec088e537b9d38ffaa20eae446d28dc2e46f0dcc84bb5f` |

The file-only receipts are in
`provider-live-lineage-review/paced-consumer/receipts/<leg>.json`;
Native receipts are in
`~/prj/codex-native-policy-resume-20261130/paced-native-<leg>/completed.json`.
Each Native reviewer performs exactly two account-fenced conversation GETs,
child and parent, with no generation. Public child messages progress from
four to six, eight and ten; both rejected Native user IDs remain absent.
The exact saved head and prepared new-user ID agree with each settled
Original. Final Native head is `4072f544-fff6-4157-8d88-ab3fe9206c0f`.
These reads verify public messages and scope. Hidden historical payload bytes
retain their signed-planner/private-payload-test evidence boundary. Effective
selection remains `scope: wire_only`, `picker_verified: false`; neither
restricted Native policy nor a picker-to-engine mapping is inferred.
The file-only Native aggregate binds all three accepted paths without further
API calls: `~/prj/codex-native-policy-resume-20261130/paced-consumer-native-roundtrip-review.json`
(`c62ffaf945686f46c638255b4cb074f990e2c3ca673a719502062f4df7373071`).

Final fresh read-only status and preservation at 21:48:17 KST are recorded in
`resume-final-evidence/final-live-c80/completed.json`
(`dde549263f3a3307afc75f78d25cd8383adb14e3f4d03e695b5b7fbe085207f4`).
The state digest is `c302be155d381542a0048090d7871c2d8bd3227b1fd50fbbc2b0d95ff5de1c44`:
nine Originals, 115 bindings, zero admissions, the original 421-ID cutoff
and state identity. Exactly the Provider selectors, process and authorized
state write differ from the frozen C78 baseline; all other 73 protected
entries and Core9 match. The six owned consumer/controller incarnations have
terminated. Final account status is authenticated, ready and idle without a
state change; this point-in-time observation is not an atomic global drain.
Independent final acceptance is
`resume-supervision-review/final-c80-consumer-review/completed.json`
(`9b40d37790baad39286b2ffb7b7a85946954efbd348329733447077d2485273e`).
It rechecks the complete consumer chain, fresh protected files/processes and
saved account evidence. All eight preexisting durable Native selection records
remain an exact prefix; only three matching settled records are appended,
with no update or deletion. Each new selection binds its corresponding
Original, prepared request and actual Native head in the same explicit
account/project/model/effort scope.

Two execution/reviewer-only mistakes remain preserved separately. Root call
495 used an absent review field and exited before any launch intent or effect;
its settled receipt and unchanged baseline authorized correcting the field,
not replaying a transition. The final transition reviewer initially expected
`rollback` instead of the frozen `activate` command; its corrected verifier
changed only that expected literal after exact argv verification. No service
or model operation was repeated, and no preservation predicate was relaxed.

### 2026-11-30 — Signed R79/C80 admission and private compatibility

Exact candidate source `ce15c8c110ad5964fdfb2c5bfb158196d7091c9a` passed
all eight source/Android CI workflows. The earlier `20bbcb8` Shell CI failure
remains preserved; this is the repaired descendant's fresh complete result.

| Exact-source workflow | Successful run |
| --- | --- |
| ChatGPT Provider & AppHost CI | [46415720421](https://github.com/humtr/codex/actions/runs/46415720421) |
| Codex-Ext CI | [46415720328](https://github.com/humtr/codex/actions/runs/46415720328) |
| Termux-ChatGPT MCP CI | [46415720419](https://github.com/humtr/codex/actions/runs/46415720419) |
| Termux-Codex MCP CI | [46415720348](https://github.com/humtr/codex/actions/runs/46415720348) |
| Termux-Orch CI | [46415720243](https://github.com/humtr/codex/actions/runs/46415720243) |
| Termux-Shell MCP CI | [46415720343](https://github.com/humtr/codex/actions/runs/46415720343) |
| Tunnel-Client & Runit Supervision CI | [46415720365](https://github.com/humtr/codex/actions/runs/46415720365) |
| Wrapper CI | [46415720342](https://github.com/humtr/codex/actions/runs/46415720342) |

Signed prereleases use immutable lightweight tags bound to the reviewed
source, the pinned Ed25519 key, exact manifest sequence, archive and internal
file hashes. R79 published before C80; installation proceeded R79 then C80.

| Image | Source / sequence | Signed publication | Actual Android binary SHA-256 |
| --- | --- | --- | --- |
| R79 | `4cc60bebf0b799097c117e20d50b6f36469a664f` / 79 | [chatgpt-provider-pro-20261130-r79](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-r79); [workflow 46415655963](https://github.com/humtr/codex/actions/runs/46415655963) | `d3640519f688b960d699d8d1350996ad6efb31375544a3a3714eb58f9f1f49df` |
| C80 | `ce15c8c110ad5964fdfb2c5bfb158196d7091c9a` / 80 | [chatgpt-provider-pro-20261130-c80](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-c80); [workflow 46416788994](https://github.com/humtr/codex/actions/runs/46416788994) | `4922605728d95272dfaab70d330bfc94709a5763173b7358f8700470b58189b8` |

The ordered stage completion is
`resume-provider-r79-c80-staging/completed.json`
(`bd75c90fc0ed9aa6bc6520dfa0a8c6fb77f2b8e7cade5e3ccde4318b1a1a8608`).
Both installers used `--stage-only`; current/previous selections and all 77
protected entries remained unchanged. The fresh launch preflight also matched
all nine protected Core incarnations and the six-Original C78 state exactly
against baseline `d0ec7f8799d7a5b4c7b407cef70744673d982ee8e329ac5b825621e5459aabce`.

| Pinned artifact | R79 | C80 |
| --- | --- | --- |
| Archive | `d914d6a425acfc676591185ad13581a46c07d3d644a2dd992c22a6230a0639e9` | `dc63f04642279ded031256098090adf34ae3e812a85ba0058156e0590349500a` |
| Signed manifest | `4e7366443dc02de9f981301140c93af29cbe6c5647e3d5b4b9bba6e37a215609` | `c3e676c4c127c0de9631ffab6db14f61e2b687659f9ef3a4df3e649872b50f35` |
| Manifest signature | `0c2a3f031e2cc2cc71778e82de9ec8add2b27c43d6d35b05e7ec4bcff1c88a68` | `065176777a5a44d4b5696e36f5dc13d4de476b52d5ed6fb59194e0eb48ca3ba3` |
| Installed manifest | `09cf06a8a6b9fa16eed65b61989e62624edd33e66b9cc4eae0a6e889fb088818` | `daa18b88e58df458706d1cb9346446bd1093f853516746837914cebb6d138ccc` |
| Stage results | `a4940b97723f677ab72a2b2171e7a20deed494f302f2d978818663ec7f11336b` | `1969dfc1b86de914c0c0850585750de1e059e55ee73b23ec9d1efa9580ff5c03` |

Independent artifact review rechecked GitHub workflow/release/tag identity,
actual signatures, archive members and installed bytes. Its completion is
`~/prj/codex-native-policy-resume-20261130/provider-r79-c80-artifact-review/completed.json`
(`32b11755a24fd9d133e5b3950c0973f2786640dc502ed051a12a746934a46767`).
All four staging snapshots exactly equal the 77-entry operational baseline.

The frozen private plan
`ab1f501c22ce4658e472849b85ed9ff6bf0bc0690bcc90972f5ff3b5751ae157`
then completed once against these exact signed images. Under each umask 0022
and 0077, the signed production CLI/HTTP/CDP fixture passed 11 cases with five
mock Native effects, and the installed transaction fixture passed nine phases
with two mock effects. The combined result covers 22 cases, 18 transaction
phases and 14 mock effects, with no authenticated or production model effect.
Six committed private C-to-R-to-C incarnations bind the exact generation,
source, signature, executable, PID/start and activation receipt. Every effect
has its preceding exact ACK; rejected attempts, uncertain-effect fencing and
exact observation recovery remain intact. The fixed private cutoff and schema
9 state survive real writes in both directions. Both cleanup exits are zero;
all recorded owned fixture/controller processes are absent. The accepted
unchanged-helper cutoff crash proof remains inherited, not rerun.

| Evidence under `provider-pair-r79-c80/` | SHA-256 |
| --- | --- |
| Artifact pins | `5a5cffe56671333c7c7979254c0b10fc2dbaee364bbd45ba3a75a1e9ea4372bd` |
| Completed master | `ee18e450f26307366bae6e42ecba7a67c3571ae63b92440bbd7076ec148483d7` |
| Signed pair, both masks | `69185b2b3bbe577777c66c44676ac45d25f3e646956f7822f19a052e3681bda7` |
| Installed transactions, both masks | `c9a708716796a22212f1d2971ed932af84ad73352819f2d9f7770c537d0aafbf` |

Independent private acceptance is
`~/prj/codex-native-policy-resume-20261130/provider-r79-c80-pair-independent-review-v3.json`
(`3b1fd770a0d7fcdd46f7e642ee9c042d135f2d0bd3f9193fa38d408e3dac8bfa`).
Earlier reviewer-only path/log-name mistakes remain saved; correcting those
read-only bindings did not rerun the private suite or change its predicates.
A fresh post-private comparison preserved all 77 production entries, nine
Core incarnations, C78 marker, catalog and six-Original state exactly:
`resume-paced-consumer-qualification/post-private-preservation.json`
(`53cf69836fb5045a42858643413bf2eb91309e9d972c7883066350997d4c111a`).
Authenticated same-child consumer plan
`9d0d7ff70d48c778c7592945bad8cec0b6b7a072683fcfd35aaccd7bc58bdca2`
retains its separate operational acceptance boundary.

### 2026-11-30 — Cold-read pacing correction and source acceptance

Main source `20bbcb800ba0c1301cfd8db5e76d4e9ffdb4242d` changes the existing
read budget's one-shot maximum wait from 1500 ms to its complete 2000 ms
refill interval. Read burst five, refill 0.5/s, rolling-minute cap 25,
write burst three/refill 0.2/s/cap ten, write pacing 1500 ms, maximum four
waiters and the original post-wait token recheck are unchanged. The normative
Provider annex records this deliberate bounded behavior change. No token
borrowing, refund, extra quota, cache substitution or automatic model retry
was added. Page/driver generation 10 fences stale generation 9 execution.

The same isolated reproducer, with production budget code untouched, first
failed on the old exact JavaScript at both zero and 25 ms fixture latency:
five required metered reads completed and the sixth final scoped conversation
read was refused before preparation, ACK or Native start. The fixed code
performs all six reads after one 2000/1776 ms wait, then preparation, ACK and
exactly one fixture completion. This establishes the source counterexample;
the failed live C78 receipt does not retain the exact failed subcall or raw
`/me` branch, so that specific path is not retroactively asserted.

The four focused test groups also retain fresh head/project/account checks,
selection expiry, cooldown, stop and denied-ACK refusals, immediate minute-cap
refusal, and four bounded waiters sharing only one available token. Full Node
passed 51/51 with zero skips under umasks 0022 and 0077; the actual generated
Rust/CDP stale-page guard passed its one matching test under both masks.
Formatting and strict all-target Clippy passed. The initial global diff gate
failed only on a root-owned history file's terminal blank line. Its failed
receipt remains intact; removing exactly that blank line was followed by
successful document-link and diff checks without rerunning unaffected suites.

| Evidence under `provider-read-pacing-repair-v1/` | SHA-256 |
| --- | --- |
| Frozen main `candidate-main-v1.json` | `2137e56d9dee3e022627bc5dbcea301240cd3a48dc4903ef2f5e8babb382d48f` |
| Unchanged-source expected failure `baseline-run-1/completed.json` | `9d7520d321742eb55224847011129ebaee16528b4c75d38c2f2ed486c6d27243` |
| Same fixture on fixed source `fixed-run-1/completed.json` | `5afc4b6f9fb9b925ee704ffb53bf2be18f1f54dd7783eec35eb369545ec3c2dd` |
| Focused proof `focused-1/completed.json` | `97cd0aefa6175ba4770128061bc017a8dd2951c96555a9b4cdcc34bdbf90600b` |
| Accepted composite `final-main-v1.json` | `4b7bfb52654be40bd47175fdebadebc1f28830f9983e7aa02f968f20ee175779` |
| Preserved original nonpass `gates-main-v1/completed.json` | `c5e770b78e2cbdcd091cc9b36a34b51e22db6971049c726833cf432ed3a1c535` |
| Bounded gate recovery `gate-recovery-main-v1/completed.json` | `58ab63b8e7704ecbd1b7cfe63538e6cd3f5e803925689c7bf4316f7b770cf833` |

Independent source/gate acceptance is
`resume-supervision-review/read-pacing-main-v1-final-review.json`
(`eb98758f31580959f72a8d0c9d949c907b981b0c229b3e893d335f482d9ac4d6`)
and `~/prj/codex-native-policy-resume-20261130/provider-read-pacing-main-independent-review.json`
(`d2a692310d327ca5dca221a964de2165c4cdd1aa448608e93558a7a009b93b85`).
The independent exact four-file commit binding is
`resume-supervision-review/read-pacing-main-commit-binding.json`
(`ee305b3a95803c9a5eb7e713f41e89ab1a4bafddb3f9f9505dbc36bbcdd26735`).
Rollback source `4cc60bebf0b799097c117e20d50b6f36469a664f` applies the same
four-file change to R77. Its three runtime/test files match main exactly;
the R-specific physical equality, session, producer and daemon-client files
remain unchanged. Frozen manifest `d1a1e1eebea352da38b86eb6ee5c7cfc2a9bf6c02c04e96f6961f8d1e501c413`,
raw gate completion `93f7821daf969806936b9a0d92ece7786f85fbd78c35470115048940cb7e7744`
and final readback `89f963f3f69f0b18562dd5f1cb36f0868f1cb831b32793e018f04be96375a176`
record the same Node 51/51 and one actual generation-guard test per mask,
formatting, strict Clippy, 24 document links and clean diff. Independent R
acceptance is `0e984cfb83b4e96f2e5b24e07289a362365d226d67e5ff9a4c9413ac35368261`
under the Native reviewer directory and
`faf0d2a18846a6462774c80f26f1a31324463737e2f5d34d7818130a53a12066`
under `resume-supervision-review/read-pacing-r79-v1-final-review.json`.

The initial main commit's Shell CI run
[46414770639](https://github.com/humtr/codex/actions/runs/46414770639)
failed in a test-only `/proc/PID/stat` observer: a vanished task produced
`ESRCH`, while the assertion accepted only `NotFound`. Official Linux procfs
source confirms that the already-open inode can return `ESRCH` after its task
disappears. Descendant commit `ce15c8c110ad5964fdfb2c5bfb158196d7091c9a`
recognizes that absence in the same bounded assertion. All production Shell
bytes, existing deadlines, alive-process polling and other-error refusal are
unchanged, as are the four accepted Provider files. The failed CI is retained;
it was not relabeled as success or blindly rerun. Shell formatting, strict
Clippy and all 12 unit plus one stdio integration tests passed under each mask.
The gate receipt is `shell-procfs-observer-repair-v1/completed.json`
(`9c834727926fb8f86d6a441d17d40174dfbd253347f74203de911e48d1f496f3`),
and independent acceptance is
`resume-supervision-review/shell-procfs-observer-final-review.json`
(`08083d25a3c018a4945bb242bf9b4d9a89844781274c5c1731dbac0820ab1f9b`).
The exact C80/R79 commit binding is
`resume-supervision-review/read-pacing-r79-c80-commit-binding.json`
(`f99e9cec44f596c228c7455d95fcedce90d3874befe87799cbbfd0f9c20324c8`).
These receipts establish source/local qualification only. Exact-source CI and
signed admission are recorded above; private compatibility and authenticated
same-child operation remain distinct evidence boundaries.

### 2026-11-30 — Actual C78 activation and retained second local rejection

See [preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--actual-c78-activation-and-retained-second-local-rejection).

### 2026-11-30 — Signed R77/C78 admission and private compatibility

See [preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--signed-r77c78-admission-and-private-compatibility).

### 2026-11-30 — Positive rejection continuation: source and local qualification

See [preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--positive-rejection-continuation-source-and-local-qualification).

### 2026-11-30 — Actual C76/R75 roundtrip, fork continuity and retained local rejection

[Preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--actual-c76r75-roundtrip-fork-continuity-and-retained-local-rejection).

### 2026-11-30 — Core fork hydration diagnosis and accepted source correction

[Preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--core-fork-hydration-diagnosis-and-accepted-source-correction).

#### Exact signed R75/C76 publication and staging

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#exact-signed-r75c76-publication-and-staging).

#### Exact signed R75/C76 private pair qualification

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#exact-signed-r75c76-private-pair-qualification).

### 2026-11-30 — Signed R73/C74 output repair and actual Core acceptance

[Preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--signed-r73c74-output-repair-and-actual-core-acceptance).

#### Actual compatible activation, rollback and preserved state

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-compatible-activation-rollback-and-preserved-state).

#### Actual official-Core continuation and original-output preservation

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-official-core-continuation-and-original-output-preservation).

#### Actual signed ChatGPT MCP C10 consumer and exact replay

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-signed-chatgpt-mcp-c10-consumer-and-exact-replay).

### 2026-11-30 — Signed S23 MCP ownership correction and actual Go qualification

[Preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--signed-s23-mcp-ownership-correction-and-actual-go-qualification).

#### Signed S23 publication and staging

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#signed-s23-publication-and-staging).

#### Actual signed Go and Android runit: 40/40

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-signed-go-and-android-runit-4040).

#### Independent legacy migration boundary remains

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#independent-legacy-migration-boundary-remains).

### 2026-11-30 — Resumed signed qualification and Provider activation

[Preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--resumed-signed-qualification-and-provider-activation).

#### New signed publication, staging and containment evidence

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#new-signed-publication-staging-and-containment-evidence).

#### Provider R71/C72 actual signed qualification

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#provider-r71c72-actual-signed-qualification).

#### Actual Provider activation and separate postverification

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-provider-activation-and-separate-postverification).

### 2026-11-30 — Independent source integration and staged operational application

[Preserved dated evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#2026-11-30--independent-source-integration-and-staged-operational-application).

#### Offline cutoff integration and actual source-index blocker

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#offline-cutoff-integration-and-actual-source-index-blocker).

#### CI and actual Termux gates

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#ci-and-actual-termux-gates).

#### Actual Android Codex and Orch integration qualification

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-android-codex-and-orch-integration-qualification).

#### Actual official Core consumer qualification

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#actual-official-core-consumer-qualification).

#### Signed Provider R71 staging

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#signed-provider-r71-staging).

#### Wrapper and Codex-Ext operational application

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#wrapper-and-codex-ext-operational-application).

#### Earlier integration gates

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#earlier-integration-gates).

#### Signed companion pairs and Android compatibility

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#signed-companion-pairs-and-android-compatibility).

#### Signed S21 and remaining activation boundary

See [preserved evidence](docs/history/RESUMED_QUALIFICATION_20261130.md#signed-s21-and-remaining-activation-boundary).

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

The [resumed 30 November qualification archive](docs/history/RESUMED_QUALIFICATION_20261130.md)
preserves earlier signed cutovers, successful consumers and retained failures.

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
