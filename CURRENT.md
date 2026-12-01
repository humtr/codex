# Current Operating State and Verified Evidence

This is a dated evidence index. [SPEC](SPEC.md) and its annexes own requirements;
[ARCHITECTURE](docs/ARCHITECTURE.md) maps source and [ROADMAP](docs/ROADMAP.md)
tracks remaining qualification. Source, CI, signed publication, staging,
activation and actual user-result acceptance are distinct.

## Current Live Operating Snapshot

**Written: 2026-12-01 13:43:31 KST (UTC+09:00). Latest completed deployment:
2026-12-01 13:14:56 KST (UTC+09:00); final scoped file/proc readback:
2026-12-01 13:38:40 KST (UTC+09:00).** Exact UTC/ns values remain in the audit JSON and
original receipts. The failed C84 ordinary run settled at 2026-12-01 12:00:32 KST (UTC+09:00).
The historical C84 workflow [46560027319](https://github.com/humtr/codex/actions/runs/46560027319)
targets 05ab5dc. The completed C85 workflow
[46569710011](https://github.com/humtr/codex/actions/runs/46569710011) targets exact 5508459b.
C85 is active after the accepted normal C85→R83→C85 roundtrip. The first
ordinary task delivered **82,125 rendered bytes** from 82,655 Native bytes;
the distinct next user after the roundtrip delivered **11,158 bytes** unchanged
through Native, renderer, Core, CLI, task_complete and `-o`. Both historical
cold recoveries reproduced the first exact body without a new model call.
The specific same-session parent/input/turn chain was separately accepted at
2026-12-01 13:25:36 KST (UTC+09:00); the independent aggregate completed
at 2026-12-01 13:25:40 KST (UTC+09:00).

**Signed publication, actual activation, first long delivery, normal runtime
roundtrip, historical cold recovery and the one genuine next-user continuation
are accepted within this scope.** The two frozen body-verifier results still
retain overall false/exit 1 for their generic graph/continuation identity limit.
The specific-session evidence does not generalize that identity or erase the
other limits below. Product-source accounting remains 63 at 5508459b; this
documentation closeout and the actual repository HEAD are counted separately.

The final file/proc readback passed **ten pinned product checks** with no
section errors, while **strict unrelated preservation is false**. Only 44 of
45 protected files remain exact: one manager-profile auth.json digest changed
with mode 0600 retained. The unrelated Core cohort is now **four**, versus
seven at the transition baseline. Its exact identity changes and unknown
cause are recorded below; no blanket all-component preservation is claimed.

| Boundary | Latest observed state and scope |
| --- | --- |
| Source / docs | Exact deployed C85 product source `5508459b` has 63 mainline commits after 97831be (54 inherited + 9 rework), zero merges, 107 comparison items and 186 tracked files. Those are product-source counts; this later five-file docs closeout and two new audit paths are separate. The later repository HEAD requires a separate recount after documentation integration. Historical C84 05ab remains count 62 and failed ordinary acceptance. |
| C85 publication / stage | Workflow 46569710011 completed all three jobs successfully. Exact signed source 5508459b/image 95cdd4b2 was staged once, floor 84→85, without selecting or restarting the runtime. Source checks include Node 69/69 and synthetic JS→Responses/reopen 7/7 per mask. |
| Provider live | Returned signed C85 `0.1.0-5508459b`, PID 31413 / start 86769025, image `95cdd4b27d51373ff0b43a5cbe61dcaae572db4f1188a0a43763cab95297067d`, committed activation `d6df328d3b7c46f3a4dbef52094507ea`; previous R83. Saved account-after-02 was authenticated/completion-ready/idle; the earlier not-ready observation is retained. Both genuine tasks, the normal operating roundtrip and both historical cold-body recoveries passed within the specific accepted session scope. |
| Compatible rollback / writer | R83 `0.1.0-f992d3dc` remains previous, image `a1b4b43cd009136bb5f1c9e074a6860a147339261c35bfb0b28d4ead6cad5af8`. The actual signed R83→C85→R83→C85 writer/reopen fixture passed with synthetic CDP, starting from 12 frozen Originals. The production 13-Original ledger was separately preserved. After the first actual task added one Original, the operating C85→R83→C85 roundtrip and both exact historical cold-body observations passed with all 14 retained. New generation on R83 was not tested. The later distinct C85 input was separately accepted through Native-body and specific parent/input/turn evidence. |
| Supervisor / Go | S24 `v0.0.21-f0d0776d` selected; canonical helper SHA `998532e53dd3656388307c9e7d1d0182c69a3ab08adaea68b84505b8b47e8eae`. All four actual Go owners now run S24: Codex PID 24497, ChatGPT PID 28778, Orch PID 29932 and Shell PID 31637, each from the S24 path with image SHA `56f17874180976c9beaa25490b33a20966d994fb03aee62e91641d871be52ded`. Independent aggregate readback passed, including the exact component children and old-group retirement. |
| Orch | C53 `0.1.0-389164bc` MCP+relay active, image `8b9504888147e3318c140708f9c0a93a15d79171ed73c172e2f4595e0e861a4e`; previous C52. All 25 Work JSON records and 322 files unchanged at activation. |
| Independent MCPs | Codex C13 `0.1.0-2d58ecf0`; ChatGPT C10 and Shell C18 `0.1.0-9fb7d46d`. Normal scoped service transitions completed; earlier legacy Core-stdin preservation prohibition is no longer the current blocker. |
| Wrapper / Ext | Wrapper C161 image `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a`; Ext C25 image `6a3f4a805e478b14c69ecf3c0cd301e26fa641f86571a67a688eefbbaa287962`. |
| Upstream / AppHost | Official upstream 0.172.0-faf17b; retained 0.171.0-d8c43b-2. AppHost 26.1120.50957 and existing profile retained. No login/profile reset was performed. |
| Preserved product state | Final schema 9 has 15 Originals, 16 Native receipts, 118 bindings and zero pending admissions; raw state 8a4d8073… / 191,666 bytes. Each genuine task added one Original/receipt and updated only its current binding; all 117 unrelated bindings and previous values remain. The saved producer_cohorts value equals the pre-task baseline and cutoff.prior_threads contains 421 entries. Four S24 MCP owners/children, relay, 25 Works / 322 files, source, image, marker, selectors and exclusive profile lease are verified. The final 401,985-byte rollout retains the prior prefix. |
| Final external-state differences | Strict preservation against the accepted transition baseline is false. Protected files: 44/45 exact; one manager-profile auth.json digest changed while mode 0600 remained. Unrelated Core cohort: 4 current versus 7 at the transition baseline; retained PIDs 6519/29513/29546, absent 2154/6665/31377/31379, new official Core PID 31869 / start 86882002 / PPID 1. Cause unknown; no repair or reset was performed. Transition-time 45-file/seven-process equality remains historical and is not a final equality claim. |
| Final connected readback | Fresh Shell succeeded. Codex default daemon was running with loaded 0; ChatGPT was authenticated/completion-ready/host running, active 0/generating false via app_host_http_fetch; Orch retained all 25 dispositions (11 completed, 7 cancelled, 3 failed, 2 failed-verification, 2 waiting-user). This read-only check changed no model, Work or Front state. The default daemon model is separate from the explicit chatgpt profile gpt-6-2-thinking/max. |

Latest return receipt: `~/.local/state/codex/rework-20261201/deployment/provider-c85-preparation/provider-r83-c85-return/completed.json`,
SHA256 `714315ce58b794c185b0b1e2a13add5d96152dc13cfcd88731abd947198eeffa`.
Independent returned-runtime readback: `deployment/provider-r83-c85-return-independent-deployment-review.json`,
SHA256 `6587fbb7ddd52e67bae2d1a5cac440d6ed13e88e43189d74a3fa81a891cfbc37`.
The initial C85 activation and its separate 13-Original preservation proof
remain historical evidence E72–E74.
Final scoped operating acceptance: `deployment/c85-operating-acceptance.json`,
SHA `44b6f36e74d71317a786f6918c0c85767729f95b9930c24a34bd193d5a52c581`.
Independent aggregate: `deployment/provider-c85-independent-final-qualification.json`,
SHA `7542b64b633b683011948ad9337ad7c3fc147a9ea5fc990d9ef6379c4103d535`.
Final connector readback: `deployment/final-connector-readback.json`,
SHA `ac5232b0b368866f1aa8bff9805b419305c1be415567de2bc2f28897a67bc1a2`.
Final file/proc sections: `deployment/provider-c85-final-independent-sections-readback.json`,
SHA `56aea8c33d8f335c4737bab91476f58fc5fe23e631c75aeec3a084965994b342`.
It retains both earlier observer failures and reports strict external-state
preservation as false rather than changing it to an all-pass result.
The first readiness observation was not ready and is retained; the second
was authenticated/completion-ready/idle. The transition itself made no model call.
The older unrelated interactive pair disappeared before C84 staging;
replacement PIDs 31377/31379 were observed outside installer activity, with the
cause unproved. The guarded transitions preserved their then-current seven
pins; they did not preserve the identity of that already-disappeared pair.
The later final observation separately finds four current unrelated Core
processes, with 31377/31379 themselves among the absent identities. Receipt
`deployment/provider-c84-publication/pre-stage-core-change-full.json`, SHA
`9feced1452d2302aeae5b661b60f893a13b22403fcffb6d002012d101b9df54e`.

Detailed component pins and source/operation evidence are indexed in the
[full audit](docs/history/WRAPPER_REFACTOR_AUDIT_20261201.ko.md) and its JSON companion.

### Unverified / Remaining Boundaries

The accepted live scope is one long ordinary task, exact historical public-body
recovery across the normal R83/C85 roundtrip, and one distinct subsequent user
in the same Core/Native conversation. It is separate from the disposable signed
Rust writer fixture, which uses synthetic CDP. None of these results establish
all consumers, all identities or every historical implementation. The failed
C80/C81/C82/C84 requests and their original outcomes remain retained.

The later manager-profile authentication-file digest and unrelated-process
identity changes have no established cause. They were observed and retained,
not repaired. Product-state checks and transition-time preservation do not
justify claiming final equality for those external items. The saved cutoff
subtree still equals baseline and contains 421 prior threads; reproduction of
the separate historical db 1 raw/canonical digest remains unperformed because
its exact external manifest locator/serialization recipe was not established.

The old C81 thread has a confirmed stored-head/backend-head mismatch. Its
Original and frozen head were not rewritten or replaced with the latest head;
that old operation was not resent. The actual terminal node's role and parent
are unknown because the saved readbacks contain normalized history, not a raw
graph. The assistant-only head filter predates the refactor; no speculative
role exception or graph policy was added. Multiple accepted Answer items also
retain a separate cold-recovery limitation under a single public message ID.

The accepted cacheless cold checks recover the exact Native public body of
one historical Original. They do not restore its original complete Responses
JSON/SSE. When that full cached response is absent, the existing
`OriginalResult::response` path still returns `original_output_unavailable`.
No old operation was replayed to infer otherwise. This is a separate retained
representation/replay boundary even though the large public-body checks passed.
Ordinary completion with progress but no final Answer is also outside these
two successful final-answer cases; the C84 counterexample remains relevant.
The accepted specific continuation does not qualify every progress-only outcome.

Other observed boundaries remain: 4,096 Originals/current bindings, 32 MiB whole state,
a serialized public Responses cache of up to 32 KiB per Original for at most
128 Originals, and 8 attempts; no-anchor
first-request pre-Native context; restricted Title/Guardian/Review/consolidation
policy; Front selection/picker authority. Wire-only selection is not verified
picker or engine execution. Normal CLI argv alone does not establish default
daemon attachment. Existing physical UI, power-loss, 16 KiB-kernel and broader
cross-entrypoint qualification remain in [ROADMAP](docs/ROADMAP.md#8-remaining-operational-and-physical-verification).

## Recent Verified Evidence (Newest-First)

### 2026-12-01 — C85 deployed; ordinary, cold and specific continuation accepted

The source has nine coherent follow-ups after inherited e473: C81 public
answer lifecycle, C52 Replay owner, C53 Lead creation owner, C82 final delivery,
S24 stored-state/quiescence comparison, R83 pre-Native phase/context, and C84
bound-project and app-owned HTTP reuse, followed by C85's common producer
release and current-snapshot replacement. The full audit reconciles every
original 102 file items and 54 commit dispositions. No new persistent schema,
effect ledger, execution manager or dependency was added.

- **Final file/proc readback completed with explicit external-state differences:**
  the exact C85 PID 31413/start 86769025 and host PID 31503/start 86769096
  use the signed image and exclusive profile lease. All four S24/MCP images,
  children and relay, 322 Work files, Wrapper/Ext/upstream selections, raw
  15-Original state and source 550 match their pinned product facts. Ten
  section checks pass with errors={}. Strict unrelated preservation remains
  false: one of 45 protected files changed digest, and the unrelated Core
  cohort changed from seven to four identities. Cause is unknown. Initial
  observer 340 stopped before retaining its differing snapshot; 341 saved
  the delta but then used an unsupported cutoff-shape expectation. Both
  failures remain. Observation 342 separates the scoped product pass from
  the unchanged external differences and the unperformed historical digest
  reproduction. Exact evidence is E97–E99; no model, lifecycle or repair
  action was added by these reads.
- **Specific actual two-task continuation and final preservation accepted:**
  after the accepted 82,125-byte first result and normal cold roundtrip, the
  distinct next user produced 11,158 Native/rendered/Core/CLI/task_complete/`-o`
  bytes, SHA `e38390d125cb9b7b3a10249ea63df428e65991c8a25114be5f665b76ed8bec20`.
  The same-message backend read was 7,044 UTF-16 units, below the cap, with
  matching settled head and idle state. Previous Original/lane, prepared
  parent, a new user identity absent from all prior attempts and a distinct
  Core turn were independently matched. Each new task executed once.
  The actual 13→14→15 comparisons retain all prior Original/receipt values,
  117 unrelated bindings and all other top-level fields; only each new
  Original/receipt and the current thread binding change. The final state
  is 191,666 bytes, SHA `8a4d807347bb4a433335e5113f14d36d5f888e92d3005140f1f53173f979dabe`;
  rollout 401,985 bytes, SHA `de03c5bd093361d488b6722ca840b7143af58ff473c8cefdc7c5897cc138a641`.
  The four body/cold comparisons used eight approved observations, no model
  requests and no read retries. The unchanged v2 overall false/exit 1 is
  retained; specific-chain acceptance is additional execution evidence, not
  a weakened verifier. Receipts E91–E96 include both independent and scoped
  aggregate acceptance plus the final connected MCP readback.
- **C85 signed publication, stage and actual activation PASS:** all three
  workflow jobs completed on exact 5508459b. Stage selected no runtime and
  performed no restart; it preserved the 13-Original operating ledger and
  protected files/processes while advancing floor 84→85. The separate S24
  transaction then activated C85 with R83 previous. Independent file/proc
  readback confirmed the actual image/PID/start identity, old owned tree
  retirement, raw state, all 13 Originals/45 configs/322 Work files/7 unrelated
  processes, four MCP owners/children and profile lease. Saved account-after-02
  and health-after-02 were ready; the earlier not-ready observation remains.
  These are deployment/readiness receipts, not final model-output acceptance.
  Exact paths/hashes are in audit E67/E68/E72–E74.
- **Actual signed R83/C85 writer/reopen PASS:** installed images ran in the
  order R83→C85→R83→C85 on one disposable physical root with synthetic CDP.
  Each new input had one effect and exact replay had zero. The initial frozen
  fixture had 12 Originals/13 Native receipts/116 unrelated bindings; the
  production ledger separately retained its 13 Originals/raw a9 state.
  OpenSSL signatures and installed image bytes were independently rechecked.
  `prenative/signed-blackbox-c85/run-e81045fb/independent-qualification.json`,
  SHA `8db9c73826c2c9bc0806fcbeb4222a9e4879f3feea896709ac8375fa4b1dbc25`.
  This does not qualify real JavaScript/authenticated Native or ordinary delivery.
- **First C85 ordinary request: Core-output and Native-body delivery PASS:**
  normal `codex -p chatgpt exec ... resume` ran one distinct source-evaluation
  task on the existing C84-first Core thread. It completed once with no failed
  turn. Core final, last agent message, task_complete and `-o` agree on
  82,125 bytes, SHA `2f1342c5f1a656e21bce5bd7953f4e294e62232d23d7ce0a77492c75b63e92b2`.
  All prior 13 Originals, configuration, source and the rollout prefix were
  preserved, with one new Original. Zero remaining admissions is a settlement
  count, not proof of zero Native execution. Receipt
  `deployment/ordinary-review-c85-first/completed.json`, SHA
  `2f87cbab525b1250ffe550f652735d09dcab600acb6525609f06aa82dbb7de32`.
  Independent exact-lane observation and same-public-message GET, one each
  with no retry, returned 82,655 raw bytes, SHA
  `6131f85836fad77abc56a8a780acfc90f15b9b9b832173286cf3df9f45157e50`.
  The exact frozen renderer yields the same 82,125-byte final. The backend
  message contains 49,956 UTF-16 units, below the cap; its terminal head
  matches the stored head and is idle. All observations preserved the saved
  state, source, config, marker and rollout. Independent receipt
  `deployment/ordinary-review-c85-first-independent/completed.json`, SHA
  `a587779f6133007ea40fa5e0e45041888aec998f8bf8f5c698307b4fd83fdfe8`.
  Its body_delivery_success is true; frozen overall false/exit 1 intentionally
  retains the generic graph/continuation identity limit. The first-body scoped acceptance is
  `deployment/ordinary-review-c85-first-root-acceptance.json`, SHA
  `a1957ffa0f9c2859f961bd4499cc63cab4b9e5720850e5db668ea0a7bc8e600c`.
  The subsequent actual cold roundtrip passed separately as recorded below;
  the later next-user acceptance is separately recorded above.
- **Actual operating C85→R83→C85 and historical cold-body recovery PASS:**
  normal supervisor transitions selected R83 and then returned to C85, with
  independent image/process/state readback at each step. All 14 Originals,
  raw state, profile lease, protected files, Work records, unrelated processes
  and four S24 MCPs were retained; each prior owned process tree retired.
  Saved readiness after the return was authenticated/completion-ready/idle.
  The first result has public_response:null: its serialized public Responses
  cache is omitted. Both R83 and returned
  C85 recovered its exact 82,655-byte Native body and 82,125-byte renderer/Core
  result from the same settled Original, with one lane observation and one
  same-message GET per gate, no model or replay. These are historical
  dispositions, not a new-generation qualification on R83.
  Cold R83 receipt `deployment/ordinary-review-c85-first-cold-r83/completed.json`,
  SHA `d5b70d8bb0ed770f12a83ee53f41e44f086570535ec5e15470a3f91d8e307e90`;
  returned C85 receipt `deployment/ordinary-review-c85-first-cold-c85/completed.json`,
  SHA `dbf18b90cb0ed22edf6629275cb669b82e185f4507f86bd2cf5ed59099276b04`.
  Exact transition receipts and independent reviews are audit E83–E89.
- **C85 source and affected synthetic integration PASS:** source
  `5508459bf1e479eaf3905ffc3b40dbb252b99f9b` retires the denied-ID history and
  overloaded Answer streamable evidence. One classifier consumes the current
  complete snapshot, non-Answer projections retire the same mutable Answer,
  and released items own public text and ID across CDP/send/observe/stop.
  Empty snapshots replace old drafts; existing status-less history and exact
  empty-final recovery remain supported. Node 69/69 and Responses/disk-reopen
  7/7 under each mask passed. The first integration run had 6 passes/1 failure
  per mask because the oracle concatenated distinct reasoning summary parts;
  the test-only correction preserves exact parts and all message/privacy/no-replay
  checks. Initial failure and corrected result remain separate receipts.
  Final gate `publication-release-rule/native-integration-2/completed.json`,
  SHA `958f3cb1e1aa99cf474b836e481dd6dd274ae5df2bc700e5ab257491015e5417`;
  independent supplement SHA `0adc9ed09469a376dd21c092736d51fcfb6ceefe2a6f22ea3c734031a13cf252`.
  These source fixtures do not themselves establish signed publication or
  authenticated Native acceptance; the separate publication proof is above.
- **C84 first ordinary CLI FAIL:** exit 0 and one completed turn did not
  produce a complete public final Answer. `-o` contained the last 382-byte
  commentary, SHA `9b601a333e3407e51b7d2e6b58fb967e538acd415857ec5ff6069c87b81803ab`.
  Receipt `deployment/ordinary-review-c84-first/completed.json`, SHA
  `be351876af4ae253ae93fc02d35fb8608976746e4fc54d3e6322e614d3aa00e8`.
  Prior 12 Originals, config, source and rollout prefix were retained and one
  Original was added. Zero remaining admissions is not zero historical Native
  execution; the reviewer confirmed one genuine attempt. Direct cause remains
  unproved. No retry was made on C84; a distinct new C85 request has its own
  acceptance gate. Independent readback then found
  the public backend answer at the exact saved Native head/current_node, idle
  with no later user. Its normalized body was 80,254 bytes / 49,790 UTF-16 units
  (below the cap); the current settled renderer produced 75,330 bytes, against
  Core final count 0 and the 382-byte export. This proves public delivery loss.
  Exact outer whitespace and raw callback/graph metadata are not retained, so
  the failing callback/phase remains unproved. One lane observation and one
  pinned backend GET preserved ledger, marker, source, config and rollout.
  `deployment/ordinary-review-c84-first-independent-failure.json`, SHA
  `029b9358ce898b60797f779ca10aaf279804adc5e819e6afbcacbf6f5dee850f`.
- **Separate source counterexamples confirmed:** exact 05ab synthetic callbacks
  show that a Core-unpublished growing/finished Answer can be treated as frozen
  merely because JS marks it streamable, poisoning output after private
  reclassification. Same-identity thoughts/recap/MCP progress can also leave
  the obsolete Answer. These are source defects, not established causes of the
  real missing-final result. C85 implements the common producer release and
  replacement rule across Responses and direct-control consumers, including
  independently found empty/channel-withdrawn replacements. Installed decoder
  evidence distinguishes content-only deltas from explicit complete-snapshot
  changes. Source counters and the 63-commit count are fixed. The first actual
  C85 Native-body-to-Core and exact historical cold boundaries have passed;
  the later specific genuine input also passed. The documentation closeout
  is separate from the deployed product-source count.
- **Four S24 MCP reloads completed:** Codex, ChatGPT, Orch and Shell used the
  existing normal supervisor transition. MCP image versions and previous slots
  were retained. Exact receipts are under `deployment/s24/mcp-reloads/`; the
  independent aggregate readback passed: actual child images, old-group retirement,
  relay and protected state/pins. `deployment/s24/mcp-reloads/independent-all4-projection-review.json`,
  SHA `dc64929295cf57ac208c58552acf7261f366c902baac8893d759127016c0b50e`.
  Actual connected MCP reads passed:
  Codex daemon running / loaded 0, ChatGPT authenticated / completion-ready /
  active 0, Orch the same 25 dispositions, and a fresh Shell call. This is a
  read-only connector boundary, not a model result. Receipt
  `deployment/s24/mcp-reloads/connector-readback.json`, SHA
  `6ecad94fdab1ae4e501c4142f052abaf9a7fd81e6ace11a9339c6629558b3afc`.
- **C84 activation / HTTP readiness PASS:** actual signed image and current
  state/process/profile pins were independently checked. First account observation
  was loading; the second was authenticated, completion-ready and idle. This
  closes readiness only. The same raw ledger was retained while observed health
  idle changed from false on C82 to true on C84; no Original was rewritten to
  produce that result. No actual model call was made by the transition.
- **C53 actual PASS:** signed MCP/relay, all 25 Work JSON records and 322 files unchanged,
  C53/C52 readback. Receipt `deployment/orch-c52-c53-activation/independent-completed.json`,
  SHA `e93d8c6f070a8fb4d904c976a958988e1aaf1b6eda7eb79be1eb1e4e5846e991`.
- **R83/C84 private source PASS:** each mask has 232 passing tests / 2 ignored; captured
  same-root/linked reverse writer has 13 passing steps. `prenative/gates-9/completed.json`
  SHA `5f10403bf58cded5ccdee4dbb68640a3f0369e9b454e169756f67aef18bcdd6e`;
  `prenative/paired-linked/completed.json` SHA
  `49bf6ca1f58fcd79999aea8aff9acc456c50fab41f91a4cf2257f321de7b4491`.
  Linked test binaries do not qualify signed images or authenticated Native.
  A separate actual signed-image writer/reopen fixture passed on synthetic CDP
  in the order R83→C84→R83→C84; each step made one new effect and zero settled
  replay effects. It retained the prior 12 Originals, 13 Native receipts and
  116 unrelated bindings. `prenative/signed-blackbox/run-06962c8c/completed.json`
  SHA `7ab5689d7d555436d09cc61d03602451ea68be60eb9b713ab349ad4273d02e5e`.
  This separate fixture still does not qualify the real JavaScript/Native path.
- **HTTP source PASS:** exact 05ab Node 65/65 on Termux, 25 document links and
  diff checks. `provider-native-http-final/gates/completed.json` SHA
  `f928261d5c5124a9ce52ddf4431741be6e18fce595c2f3766915436f630a63f0`.
  The app owns HTTP RPC lifetime; request deadlines/bounds/cancellation remain
  in the adapter. Actual C84 authenticated HTTP readiness passed; this is
  separate from Native model output and does not prove the old timeout's cause.
- **S24 source accepted with retained failure:** all 10 new tests passed both masks.
  Full 0022 had 72 passes / 1 platform skip. First full 0077 had 71 passes / 1 error / 1 skip;
  the pre-existing 0.4 s mock-sv recovery test passed unchanged in a compiler-quiet
  rerun. Full 0077 is not relabeled clean PASS. Exact receipts are in the audit.

### 2026-12-01 — Actual failures remain failures

| Actual request | Observation | Disposition |
| --- | --- | --- |
| C80 long task | Native public answer of 15,458 characters; Core 1,037-character fragment; publication error | FAIL retained. The missing raw event trace is not reconstructed from mocks. |
| C81 ordinary CLI | exit 0 and correct 75,073-byte rendered final, followed by 455-byte commentary that became task_complete/`-o` | User-result acceptance FAIL. Process exit and an intermediate full answer were insufficient. |
| C82 ordinary resume | 503 project_lookup_unavailable before any public item; existing 11 Originals unchanged, one new pre-Native reservation, no Native admission/attempt or project POST | FAIL retained; long-output gate not reached. |
| C84 first ordinary CLI | exit 0, no complete public final Answer; last commentary/-o 382 bytes; prior 12 Originals retained and one added | FAIL retained; one genuine Native attempt, zero remaining admissions. Public delivery loss independently proven (normalized Native 80,254 B / renderer 75,330 B); direct callback cause unproved. No retry on C84; the later C85 task is a distinct new input. |

C82 signed activation and state preservation passed; that did not close its
ordinary request boundary. The later authenticated account read succeeded on
unchanged C82 before the HTTP-owner refactor was deployed. It established
authenticated account/completion readiness and an empty active-turn list; that
account-only response had no activation_idle field. C82 activation idle remained
false. This is not proof of the original timeout cause or of a new-code cure.
Historical Original outcomes, frozen heads and canonical output order were
not rewritten. Original CLI/private fixture receipts and early failed gates
remain indexed in the full audit.

### 2026-11-30 — Actual C80/R79 roundtrip and same-child recovery

The previous three genuine requests on the same child and the compatible
C80→R79→C80 roundtrip retain their narrow historical acceptance. Both preceding
positive rejections remained failed records. These successful short consumer
checks did not establish later long-task output correctness. Exact binaries,
state/prefix preservation and request receipts remain in the
[complete 05ab record](https://github.com/humtr/codex/blob/05ab5dcbed46fd4809b57d176d69407480eb7c58/CURRENT.md#2026-11-30--actual-c80r79-roundtrip-and-same-child-recovery).

## Historical Archives

The full previous operating record is preserved at [CURRENT.md at 05ab5dc](https://github.com/humtr/codex/blob/05ab5dcbed46fd4809b57d176d69407480eb7c58/CURRENT.md)
(file SHA256 `cb2797f0bc681c3c9d290bf2ddaa3fa1e01ad5e84a04925d4b9f0812666ff34e`).
This closeout uses that exact Git history instead of copying the same long
timeline into another archive. Earlier scoped milestones remain in
[resumed qualification](docs/history/RESUMED_QUALIFICATION_20261130.md),
[Stage 2 history](docs/history/STAGE2_MILESTONES.md) and the
[documentation map](docs/INDEX.md). Historical success is not present authority.
