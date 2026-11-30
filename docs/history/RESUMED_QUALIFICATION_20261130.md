# Resumed qualification — 30 November 2026

This archive preserves the dated implementation, signed-artifact and actual
operational evidence gathered during the resumed direct-development task.
It is historical evidence, including unsuccessful and superseded attempts;
it is neither the current runtime snapshot nor a product contract.
See [CURRENT](../../CURRENT.md) for current operation,
[SPEC](../../SPEC.md) for requirements, [ROADMAP](../ROADMAP.md) for remaining
qualification and the [documentation map](../INDEX.md) for authority.

### 2026-11-30 — Actual C78 activation and retained second local rejection

Actual C76→C78 activation committed with R77 as the compatible rollback.
The exact signed C78 executable runs as PID 607 / start 80818061 under
activation `576f6241aa974f4faab4dccd908cd5d1`. The same known account was
authenticated and ready. All 77 protected entries changed only in the three
authorized current/previous/Provider-process entries; nine Core incarnations,
all five then-existing Originals, 115 bindings and the original 421-thread
cutoff were preserved. Completion `0b08823230031ca204d1c183992c29b51682bc0baf3d8b239c53d05f6bbaadde`
and independent operational acceptance
`9597202341baaddab9d30a2d9a116745365df8ac187984971fc04405a63c17bd`
are under `resume-live-provider-r77-c78/activation-1/` and
`resume-supervision-review/provider-r77-c78-live/` respectively.

The one-shot `c78-recovery` consumer then exited 1. It admitted Original
`resp_94a2fd620d67d77d` with full canonical input length 12, unchanged settled
prefix 10, exactly the new genuine covered user, and developer/user/developer
candidate roles. The earlier rejected source interval was reconstructed
exactly as historical context. The new operation nevertheless received an
unprepared, non-stopped, nonce-correlated `local_rate_limit` rejection with
relative Retry-After `2`; no old request was resent. The failed caller remains
failed. The five earlier Originals and every binding/cohort/selection were
unchanged; only this sixth Original and its rejection were added, with no
pending admission. Two independent account-fenced Native GETs found the same
child head `f906ac98-0b19-425d-9b0d-0a4f84e1990e`, four public messages and
unchanged parent; the new candidate IDs were absent.

| Retained negative evidence | SHA-256 |
| --- | --- |
| Failed actual C78 caller | `b5f093c0c02b1045643087c899c22d33155c7d073725461e28bd64ef249e86cf` |
| Resulting six-Original state | `00d6f2d062a3077a73b543c44b9dc84d2ffc3e90eef49a888378c36c6764e30a` |
| Exact failed source capture | `bf67df72cccb9b10d3b55e7af1ff62e21000f037379c78775c8e029e6e0c1a0f` |
| Independent negative source lineage | `3fa827a55334c535554c8e25ac259e9b46e9929c859e3f0c5ba3e6fe677fe4d4` |
| Independent negative Native read | `3f18c8605871febe99ba17b025470e6e8317ef3723cf262c3d52cccd0e1ac1cb` |
| Account-only local budget read | `c4ffa781962ee19c764e8b857f995a56ea6bfab7feadedcd22390dd0d4d76fb2` |
| Independent counter/context provenance | `61f4f87b7ab2821c25830d46d2eeb84630fa33aca75a5c30955163658449ad5a` |

The later account-only status showed cumulative read waits/rejections 7/2,
versus 0/0 at activation; sends remained 0/0. This identifies shared local
read-budget pressure, not a server 429 or a known quota-expiry timestamp.
Saved host generation/account match, but no renderer execution-context or
navigation history was retained, so the counter comparison is not an exact
failed-subcall trace. Source analysis found a valid cold project path requiring
six metered reads from a five-token burst while the 1500 ms wait bound is less
than the two-second read refill. A deterministic private reproduction and
common pacing repair are being qualified. No limiter reset, cache warming,
consumer sleep or repeated model effect is used to force acceptance.

### 2026-11-30 — Signed R77/C78 admission and private compatibility

All eight exact-source pull-request workflows for `b91436a8` passed before
C78 publication. R77 workflow
[46408320093](https://github.com/humtr/codex/actions/runs/46408320093) and C78
workflow [46409373894](https://github.com/humtr/codex/actions/runs/46409373894)
completed successfully, including Android packaging and signed prerelease
publication. The immutable tags resolve to the reviewed commits below.

| Signed artifact | R77 compatible rollback | C78 candidate |
| --- | --- | --- |
| Release | [Sequence 77](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-r77) | [Sequence 78](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-c78) |
| Source / installed generation | `f1e5af0425262ffe3ad674434f6fa7bf7e45ff8a` / `0.1.0-f1e5af04` | `b91436a872ddeb52c2b36816bcbf60f597096f6a` / `0.1.0-b91436a8` |
| Android executable SHA-256 | `ea6006b2a6d95d24c1a6fc5844dade4dfe7efe9a7e7fce8da786b8638514645a` | `5ce24f3fff03d383e33c05715ff19aea289721b266824454e0a6906f29f25e59` |
| Archive SHA-256 | `abdabd6c04575fd34585b6992d8d825413fb07843bb0565dffae9ca7eabf2d1e` | `9edf7baf242c61e3d6acb832d4c1916a562507973fe790fa1603657f2d7faa09` |
| Signed manifest SHA-256 | `43c2fe05760ea5a9b3666c4a2bf99598c29bc4bdd7fc51c072187536ca216281` | `0fa298039f026574d8bcc5fa1b38bfc5e6fa651877e8780cfc870a9c419b44b4` |
| Signature SHA-256 | `07df75e41ec8b55546a00ad8c5fdb96699b1e8033710dbcc88201e7a6e5d20a6` | `0638cd062e89a95db03856a6c4b534d52d81d7e1eec12004dfb0a02544e038fd` |

R77 was staged before C78. Fresh GitHub tag, release and asset readbacks,
the pinned Ed25519 key, signed outer archive, safe archive layout, internal
manifest and every installed member matched. Both executable copies ran on
Android. All four before/after staging snapshots preserved the same 77
protected entries. The independent artifact review accepted these exact bytes;
publication and staging did not select a new live generation.

The exact signed pair then passed both umasks 0022 and 0077. The CLI/HTTP/CDP
state suite covered eleven cases and five mock Native effects per mask,
including writes and replay/continuation in both directions, positive rejection,
unknown-effect fencing and exact original recovery. The real private-runit
suite covered nine recorded phases per mask, schema-3 admission into the
current format, C78→R77→C78 with real state writes, fixed cutoff preservation
and six new selected Provider incarnations across the masks. Its two mock
Native effects per mask bring the pair total to fourteen; authenticated and
production model effects were zero. The accepted fixed-boundary crash proof
was inherited with the unchanged S23 helper and was not rerun or presented
as a new result. These compatibility fixtures alone do not prove the new
rejected-context behavior on a real account.

Evidence root: `~/.local/state/codex/pro-direct-20261130/`.

| Exact receipt | SHA-256 |
| --- | --- |
| Ordered stage completion | `525cada91434db8147da36e10522598ffa40bca68fb88795bf7bca09766b9ee8` |
| Independent signed/installed artifact acceptance, under `~/prj/codex-native-policy-resume-20261130/provider-r77-c78-artifact-review/` | `b48d64f3724da40e1129ee06baa51dda228554f9f9224a5e2ac20f3cb8ffe763` |
| Frozen private pair plan | `0e69f355051f54c75992fe6a8867cdf18236cc1417a462de6f9f49afbd7d08ef` |
| Pinned artifact receipt | `6aa8fdec04e50d84421bbb4076fb869c3dc958d032fae9a17515ffe17235dc3e` |
| Private pair master | `2fcdf8f47e2a6c04b5f51a3532c26b1a09678e4bcfa62d603737b18e4230b02c` |
| Signed state suite | `1523c0f0c196a7c42546ea1ccd81725b1211a0158292b78b507bb85c75246621` |
| Actual private-runit suite | `cdb972b5162e5ce570d6c001401c80ff4d5985f3dead8600a76da99191bb08c2` |
| Post-private 77-entry / nine-Core preservation | `759cb3daf8c555b83090ea56d83e6fae0b560575ff468b89ebbffab8cb5dbbe5` |

The final preservation receipt keeps C76 PID 24235 / start 80371566, all five
Originals, 115 bindings and the exact rejected-state digest unchanged. Its
retained v1 summary used the wrong list key for the installed phase count;
v2 corrects that summary from zero to the actual nine `records` per mask
without changing any test result or preservation observation. Actual account
recovery and live transitions require their separate receipts.

Independent signed R77/C78 pair acceptance is
`~/prj/codex-native-policy-resume-20261130/provider-r77-c78-pair-independent-review.json`
(`2969e93b5cdc0ab46b0e4e801c6bd5dbb03cd3a162d9361636def30b4cb04e52`).
It covers the exact private results and cleanup, without upgrading the later
failed C78 consumer to functional acceptance.

### 2026-11-30 — Positive rejection continuation: source and local qualification

The failed C76 turn below exposed a distinct continuation boundary. Official
Core had durably completed the failed turn; a later ordinary resume creates a
new genuine turn. The Provider now derives an exact rejected-source interval
under the existing response-state owner, anchored to the last settled Native
head and full canonical input prefix. It quotes that interval through the
shared hidden historical-context encoder and activates only the new genuine
user input. Reservation recomputes the proof under the same owner lock.
Every old Original, attempt, rejection, relative Retry-After and covered source
ID remains unchanged. The current selection, Native pacing, preparation/ACK
and qualified-contradiction gates still apply. No stored schema field, new
ledger, widened exact-retry class, timer inference or replacement-prefix
permission was introduced. The normative contract and source map changed with
the implementation.

| Reviewed subject | Exact source and local result |
| --- | --- |
| C78 candidate | [`b91436a872ddeb52c2b36816bcbf60f597096f6a`](https://github.com/humtr/codex/commit/b91436a872ddeb52c2b36816bcbf60f597096f6a), parent `fbd24a9b`; frozen manifest `11fcb4fb74285f7c7e0c603181b2d655a59b2e85b3cd44cdfab87a3a94a438ba`. |
| R77 compatible rollback | [`f1e5af0425262ffe3ad674434f6fa7bf7e45ff8a`](https://github.com/humtr/codex/commit/f1e5af0425262ffe3ad674434f6fa7bf7e45ff8a), parent `9a1fefba`; frozen manifest `7dbe17df3e9125a407c36ef91b7c8ffffd76a730308fa59c69067a81f64c1b50`. The only new-helper differences retain two strict physical-source equality checks; no main-branch mobility or daemon-client implementation was imported. |
| Full local gates | Each subject passed formatting, all-target strict Clippy, full Rust and JavaScript suites under both umasks 0022/0077, tracked document links and diff checks. Main passed 222 Rust tests per mask; rollback passed 215. Each had one existing explicitly ignored installed-Core test, which is not counted as passed. JavaScript passed 48/48 per subject and mask, with no skips. |
| New behavior coverage | Seven Rust groups cover one or multiple exact rejections, quoting once, only the new user acting, real disk reopen and exact reentry, current explicit selection, changed source/scope/proof, unknown/accepted/stopped outcomes and qualified contradictory facts at three gates. The JavaScript boundary checks current budget refusal without ACK/start, then a fresh permitted send after simulated replenishment, exact quoted payload and one active current user. That fixture is not authenticated Native policy proof. |
| Commit provenance | Both commits contain exactly the twelve accepted files with frozen hashes and expected parents. Normal pushes and remote readbacks matched. Independent committed-object receipts: `863807c0c73abd30e8b1a78304bf2029717434c09e25b39bf8b2a36787ef253f` and `371ff50ddad4cd84a2321e0e46ef07e90219e074882bfd14ec9b2151c262a5a9`. |

The first full main run passed umask 0022 but encountered `EAGAIN` at an
existing fixture's final store reopen under 0077, after its HTTP/compaction
assertions. Asynchronous fixture cleanup still retained the writer. The final candidate
reuses the existing bounded weak-owner-drop barrier before the unchanged real
nonblocking reopen; only two test lines changed in each branch. No production
lock, assertion or permission was relaxed. The superseded rollback test group
was stopped once only after positive owned PID/start/group/descendant proof;
its receipt remains unsuccessful and superseded. Earlier focused fixture
mismatches and the original full-run failure remain retained separately.

Local gate and failure receipts are under
`~/.local/state/codex/pro-direct-20261130/provider-rejected-context-repair-v1/`.
The independent source reviews are
`~/prj/codex-native-policy-resume-20261130/provider-rejected-context-{main,r77}-independent-review.json`;
the pair review is
`~/.local/state/codex/pro-direct-20261130/resume-supervision-review/rejected-context-pair-v2-final-review.json`:

| Receipt | SHA-256 |
| --- | --- |
| Main full v2 gates | `fa4b2e83ce86e45a7fc2d56ba6bc8c0caaa694147bca17a734fd8e05fab3f45c` |
| R77 full v2 gates | `16e95603d31a3622ef0ecf8ed50ae63a9db4f34de653e6f34cfaeb6328c87d5e` |
| Retained main v1 failure | `f0590bad5735daf69995a6ae6dbe459a28f2f80fbe20bc859e6880be9343ade3` |
| Pre-freeze fixture-failure classification | `b60a4073d35e7d8420cea3a0df8dcf994bf7b4881c7a89ef01f5e065649c9e9f` |
| Independent main source review | `125a30dbfb50caf5917b1d161536e01c4888aabdc57e44778c6b59f998ae816c` |
| Independent R77 source review | `471dc0cd69e77f6b69e9ca7bfff87013f0a3aa165597c8fa1b701a2cd3f126e4` |
| Independent pair v2 local acceptance | `c60509518063cdf175f3a9f4eae675550c5d47fe2cd47da729f6a1cc143bb864` |

Signed publication, ordered staging, private compatibility and actual same-child
recovery are separate gates; this source entry alone establishes none of them.
The actual recovery target is the existing child
`01a22bf6-3b3e-7c02-80b2-c6bfea0abda4`, retaining rejected Original
`resp_3d70ab4200b52d71` and its source user. The expected success marker is
not supplied in the new prompts. Any actual results must be recorded against
that child and the exact signed C78/R77 artifacts below.

### 2026-11-30 — Actual C76/R75 roundtrip, fork continuity and retained local rejection

The reviewed S23 caller performed actual public C74→C76→R75→C76 transitions.
Each transition retained the exact schema-9 state and fixed 421-ID cutoff,
verified signed generation bytes and a new Provider process incarnation,
and preserved all nine protected official Core processes and other protected
configuration/profile entries. No transition itself dispatched a model call.

| Actual transition | Resulting PID / start ticks | Activation ID | Verification |
| --- | --- | --- | --- |
| C74→C76, R75 retained | `10392 / 80301752` | `b79af5ce59bd47c99bfa29ad2479e061` | Committed and authenticated; 114 bindings / 2 Originals preserved. |
| C76→R75 | `27891 / 80330736` | `0f5bfad0dea94a578100e24280c99001` | Committed; initial account postcheck failed, then separate read-only verification accepted the same incarnation. 115 bindings / 3 Originals preserved. |
| R75→C76 | `24235 / 80371566` | `2258e456ef4c4de2a330ce395662969f` | Committed and authenticated; 115 bindings / 4 Originals preserved. |

The R75 caller's first result remains failed: the committed Provider reported
an authenticated, completion-ready account state but a null account ID and no
confirmed model catalog. A later read-only `/control/status` resolved the exact
account and nine models on the same PID, activation and host generation.
No activation or restart was repeated, and the cause of the earlier null
observation is not established. The failed receipt and separate successful
postverification are both retained. Independent roundtrip review is
`resume-supervision-review/provider-r75-c76-live/roundtrip-review.json`,
SHA-256 `671a8193266cd4fd03064a56bc538f3a22961ffe2049655bfd1d5a4754ffd7cd`.
Its scope ends before the later failed fifth Original.

The normal signed Wrapper C161 and official Core `0.172.0-faf17b` then exercised
the exact same child `01a22bf6-3b3e-7c02-80b2-c6bfea0abda4`, with explicit
`gpt-6-2-thinking` / `max`. Each invocation had both HTTP and stream retries
set to zero. The expected marker was absent from each prompt.

| Actual consumer | Result and original identity | Durable completion SHA-256 |
| --- | --- | --- |
| C76 `exec fork`, strict one-key JSON | Passed; `resp_73f1b271fb624160`. A new Native child returned the remembered marker in the exact schema. | `3bcaa4d06a0016e7d62e2abdbdccdceaf5c03a4a9bc01b3cfe9cc8a03e96856c` |
| R75 cold `exec resume`, same child | Passed; `resp_899ee421a00be0c3`. The exact marker was returned as plain text after source hydration changed to the leaf window. | `7cf5c0dba1d4d8fbfeebbf7cecd6f851739dc482acbb7194de1da875b842e14f` |
| C76 cold `exec resume`, same child | Failed; `resp_3d70ab4200b52d71`, terminal Core `rate_limit_exceeded`, exact positive Native `local_rate_limit` rejection. | `4c3f58340ffeb11afe5aab7efde90d12cd93615749aa7a1b1e51e08e0e7e6019` |

The successful R75 continuation retained the same source file object
(device `65098`, inode `1363242`), Native chat
`6b0d4d7b-1bd0-83ec-905e-e0aab5e4ec1b`, account and project. Its new head is
`f906ac98-0b19-425d-9b0d-0a4f84e1990e`. Independent Native reads confirmed
both successful answers, the preserved parent branch and the earlier child
messages. Source review recomputed the actual canonical prefixes and proved
that the hydration change granted no replacement-history adoption.
All existing Originals, including the earlier empty C72 result, stayed exact.
Selection remains `wire_only` / `picker_verified: false`.

The failed third consumer created one durable, positively rejected Original
with lane `lane_4080c322014ffc231df24484ec3b4a59` and nonce
`bc5ecd9183a28f888af8fba646c874e3`. Its one scoped attempt has no preparation,
is not stopped, and matches the retained `local_rate_limit` rejection with
relative `retry_after: "2"`. The prior settled prefix remains length 10;
the rejected request's exact source prefix is length 11. The same source ends
at ordinal 52 with `task_complete(error=rate_limit_exceeded)` and no answer.
No old Original, binding or rejection was rewritten to conceal this failure.

After natural elapsed time, independent read-only Native observation confirmed
the unchanged child head and four public messages (two user, two assistant),
plus the unchanged parent. This establishes no Native completion dispatch for
the rejected attempt; it does not claim absence of earlier project, title or
Core effects. No limiter reset, old-turn resend, source edit or replacement
child was used. The final observed state at this boundary is 115 bindings,
five Originals and zero pending Native admissions, SHA-256
`b1f54383b483bc6eecc06c10a16d674c5d1948bfc470fc10eacb97d084f12a0d`.

The failure exposed a separate common-owner continuation defect: a terminal
rejected Original blocked the next genuine user turn even when exact retained
evidence proved that Native had not dispatched. Pinned official Core source
`rust-v0.172.0` / `3d86e43b075adeba2193ec5c22ac92f55afd82e6` exposes no
supported public same-turn replay for this completed failure. Ordinary
`exec resume` creates a new user turn. The chosen correction derives the
positively rejected source interval as quoted historical context under the
existing state owner; source, signing and actual recovery qualification must
complete separately. It does not broaden exact retry eligibility or infer an
expired deadline from a relative Retry-After string.

Key independent evidence:

- C76 fork Native review: `window-native-c76-fork/independent-review.json`,
  `51aef9c1fbc532f20e73638eb2f313ec1b12e211f7b3840bbc79112ff01429bb`.
- R75 Native review: `window-native-r75-resume/completed.json`,
  `c6a9fa71d1c9b29855c469f6113bd184752fe09ae6eedf0136c47107b17913e0`.
- C76 positive-rejection Native review: `window-native-c76-rejected/completed.json`,
  `67e48f8dc9f1d6b8d801ac67c14014d3667964833927c00b9928ef98f8301e7f`.
  These three paths are under `~/prj/codex-native-policy-resume-20261130/`.
- Failed source lineage: `provider-live-lineage-review/window-consumer/receipts/c76-resume-rejected-lineage.json`,
  `d6b85e583a1cd25fa6e1012e74a1291e72b1b949f1756f050379d2b0ff869704`.
- Official capability and adversarial review:
  `resume-supervision-review/rate-limit-core-recovery-review.json`,
  `6465d48278dbc717322ffe0f38be4764467f3827107148b94e0199f78820d339`.

### 2026-11-30 — Core fork hydration diagnosis and accepted source correction

After the accepted C74 continuation, an actual normal Wrapper/official-Core
`exec fork` with a strict one-key JSON schema failed before Native dispatch:
HTTP 503 `producer_provenance_unavailable`. Its child
`01a22bb9-9cf8-7dd1-bc82-0270980f5e09` and failed receipt remain preserved.
The existing parent binding, both Originals and the full Provider state were
unchanged; this attempt is not counted as authenticated fork acceptance.

Two separate no-forward diagnostic captures used the normal Wrapper/Core and
an owned local HTTP 503-only ingress. Both exact child and immediate-source
`thread/read(includeTurns=false)` observations succeeded at ingress. The
first cold-fork request named the canonical immediate-source window; a later
cold resume of that same physical child named the leaf window. Both retained
historical assistant `phase: final_answer`. These diagnostics dispatched no
request to the live Provider or Native model. They disproved the earlier
assistant-phase/catalog hypothesis and identified a restoration distinction
in the pinned official Core source.

The accepted repair is
[`fbd24a9b`](https://github.com/humtr/codex/commit/fbd24a9b2aabb2d542200f8ff188198fe5c4ef2f),
with the narrowly scoped R75 backport
[`9a1fefba`](https://github.com/humtr/codex/commit/9a1fefba128596789433c506db6be54de6f7c97b).
The common source resolver derives at most two finite ordinary-fork hydration
windows from the exact validated leaf and its canonical immediate source.
A request can select an existing candidate; it cannot add window authority.
Inherited checkpoints narrow that set, and owned compaction retains its
existing proof while removing hydration aliases. Unknown reset, rollback,
subagent and incomplete shapes gain no new alias authority. The transient
candidate field is excluded from existing fingerprint serialization, and no
state-schema migration is introduced.

A hydration change requires the same producer authority and same physical
ordinary leaf. It grants no replacement-prefix permission: captured frontier,
covered input, prefix, Original, settlement and exact Native-head checks stay
in force. Main retains its already-qualified file-object mobility behavior;
R75 retains strict physical equality and its unchanged daemon-client boundary.
Pinned official Core `rust-v0.172.0`, source
`3d86e43b075adeba2193ec5c22ac92f55afd82e6`, supplies the restoration contract.
There is no `supports_assistant_phase` ModelInfo field to add to the catalog.
A source-derived candidate is not itself proof of which hydration is active.

| Source qualification | `0022` | `0077` |
| --- | --- | --- |
| Main exact repair | 18 lineage + 6 legacy + 5 producer tests | Same 29 tests |
| R75 exact backport | 13 lineage + 6 legacy + 3 producer tests | Same 22 tests |
| New counterexamples | All seven new hydration cases included | No skips |
| Other gates | Format, strict all-target Clippy, diff and documentation links passed | Same gates |

The added legacy compatibility test also passed against the exact prior C74
source. Independent replay used unchanged actual cold-fork and cold-resume
captures. It first confirmed that a missing physical pin is refused, then
attached the contained-reader measurement exactly as production does; both
windows passed, an unrelated window was refused, and legacy fingerprint
serialization stayed unchanged. The earlier reviewer harness omitted that
normal physical-pin attachment and is retained as a harness failure, without
weakening product validation. The initial R75 test-only Clone assumption was
corrected without importing Main's mobility runtime code.

| Exact `fbd24a9b` CI boundary | Successful run |
| --- | --- |
| Wrapper | [46394299836](https://github.com/humtr/codex/actions/runs/46394299836) |
| Codex-Ext | [46394300023](https://github.com/humtr/codex/actions/runs/46394300023) |
| Provider | [46394299855](https://github.com/humtr/codex/actions/runs/46394299855) |
| Codex MCP | [46394299828](https://github.com/humtr/codex/actions/runs/46394299828) |
| ChatGPT MCP | [46394299930](https://github.com/humtr/codex/actions/runs/46394299930) |
| Orch | [46394299816](https://github.com/humtr/codex/actions/runs/46394299816) |
| Shell | [46394299784](https://github.com/humtr/codex/actions/runs/46394299784) |
| Tunnel | [46394299773](https://github.com/humtr/codex/actions/runs/46394299773) |

Independent source receipts under `~/prj/codex-native-policy-resume-20261130/`:

- `provider-hydration-repair-independent-review.json`:
  `f700445e3466ce887b90080e1111e181c0ef49184568e18776eb33c8f5a55af7`.
- `provider-hydration-r75-independent-review.json`:
  `56a277091ed4efd95e4572f058afbfa70515f0bddc19768fd75f6db659b3f7f8`.
- `provider-hydration-r75-commit-independent-review.json`:
  `ba520179014dcc5f235b4efc2c051352a3ed3cfd6f99c9cfc7ff83311f028092`.

The root evidence directory is
`~/.local/state/codex/pro-direct-20261130/`. It retains both failed actual and
diagnostic attempts, pinned official-source excerpts, exact test output,
source acceptance and independent reviews. Signed artifacts and their separate runtime acceptance are indexed below.

#### Exact signed R75/C76 publication and staging

| Role | Source / sequence | Successful publication | Signed archive SHA-256 | Installed executable SHA-256 |
| --- | --- | --- | --- | --- |
| R75 | `9a1fefba` / 75 | [run 46396565743](https://github.com/humtr/codex/actions/runs/46396565743), [immutable release](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-r75) | `1deacf15e6fe68c6c36d9ef7598ab883bfbf449c161a34cbe3be49a14759da97` | `b587ccdbc86c068f8ab6b34168b36209ae33a447b8c80984f218b7395c64e810` |
| C76 | `fbd24a9b` / 76 | [run 46395625930](https://github.com/humtr/codex/actions/runs/46395625930), [immutable release](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-c76) | `1cb65fc2691dab4489460f50b87dd0d4b1055961d50a63bae1eb426290dd01d4` | `d6d448566089c960abce79342102349b888c215418075bff2d70e571f98e3a01` |

The ordered controller admitted R75 before C76. Each stage independently
checked its exact workflow/head and immutable tag, GitHub asset digests,
pinned Ed25519 signature, safe archive members, internal hashes, installed
manifest and both executable copies. Both stages preserved all 77 protected
entries and changed no live selector. The stage master receipt
`resume-provider-r75-c76-staging/completed.json` has SHA-256
`b9488acb40345b38bef6c4af25a296117b723cae36f5cc479c4485eea90195cc`.
The independent signed-byte review is
`provider-r75-c76-signed-artifacts-independent-review.json`, SHA-256
`f5a2febed81a63083dfebe9cf71c14a06f906e8817a4a0d7b00c077876161695`.

#### Exact signed R75/C76 private pair qualification

The reviewed production Android binaries passed the full signed CLI/HTTP/CDP
state-owner fixture under both `0022` and `0077`: 11 named cases per mask,
including R→C→R continuation and exact replay, pre-dispatch refusal and
permitted retry, retention/fencing of an unknown operation, exact observation
and recovery, and final schema-9/pending-zero probes. Each mask observed five
owned mock-Native effects, with acknowledgement bound to its exact nonce and
lane before dispatch. Unknown settlement was not permission to resend or
manufacture unavailable public output.

The actual private `runit` qualification also passed both masks: legacy3→R→C
activation with a fixed cutoff, C write, public C→R rollback, R continuation
write, and public R→C return/replay. All six installed transition legs had
correct signed source/sequence/hash and distinct PID/start identities. Each
mask used two owned mock effects, preserved its exact cutoff, and retained the
written state through rollback and return. Both `sv exit` cleanup receipts
returned zero; there were no pending-cleanup receipts or remaining owned
fixture processes in the independent `/proc` scan. This was 14 mock effects
in total, zero authenticated Native effects and zero production operations.

Evidence under `provider-pair-r75-c76/`:

- Frozen plan: `25069c6a37737d3cda29ac37fb9a25a2a3cd9fd304e3a67edb84fb65637ffd91`.
- Artifact pins: `24960f86d2db8802ea795ca24a43a8dd49ec23e95c68236a25817c065b0739e7`.
- Master completion: `ffbcc4e5b1d047257b24ed9da6867f594b1132a717c331c13eedd341af3f56a0`.
- Signed-state completion: `012e42ecf2b99a80d1efaa54b2ba596ea9029ed3584865bcabafb95e2df4deb1`.
- Installed completion: `dd0699d4b62ef08d895fb2feb1c5b01e2d53e78f62d620101100914f8305d8b2`.
- Execution review, hashing 25 evidence files: `8b61d93c7cb11cf377a73cdd5a13b571b5ce11f7349f9a4ae5808e0240b425a0`.

The unchanged cutoff-crash proof is inherited by exact hash, not claimed as a
new run for this pair. Independent pair acceptance is
`provider-r75-c76-pair-independent-review.json`, SHA-256
`74c8c8867c4570a19e302d304d4f2d76f7ac61b3d71a7409ac05a6160ea8d220`.
A fresh root read after private cleanup confirmed all 77 protected entries,
all nine official Core process pins and the exact production Provider state
unchanged (`post-private-pair-preservation.json`,
`3c70bf4a2c8d5f18937b8eb7b75cab9852b74b917475f11295d860b6a87b18b6`).
Authenticated consumer results and the subsequent positively rejected C76
request are recorded in the newer entry above; private pair success alone
does not establish those outcomes.

### 2026-11-30 — Signed R73/C74 output repair and actual Core acceptance

The actual C72 official-Core attempt completed with an empty public answer,
although an account-fenced read of its exact saved Native head returned the
expected 38-character answer. This is a retained consumer failure, not a
successful inference test. The direct-ELF attempt before it failed on Wrapper
runtime preparation before Provider ingress and is a separate harness failure.

The accepted repair is
[`f0d0da51`](https://github.com/humtr/codex/commit/f0d0da5153b2c3ab8e0b881deac8181eda189669),
with the byte-identical three-file backport
[`29dd032b`](https://github.com/humtr/codex/commit/29dd032b4f1587377aa4349ab639471206798dbe)
on the actual R71 source. Prepared candidates now use the existing exact
account/user/project/head/message public-output recovery. Empty cached text
cannot claim availability. The sticky privacy gate, raw text and size bound
remain intact; legitimate summary/commentary-only results without a final
answer identity remain supported. Missing original output stays unavailable
without resending the model. Embedded driver generation 9 fences stale
injected generation 8 before dispatch; it adds no Native tool-policy authority.
The overly broad v1 repair was rejected and preserved before v2 acceptance.

The Node suite passed 47/47 under each of `0022` and `0077`. Each mask also
ran the actual generation-fence evaluator, JSON/SSE visibility failure and
existing summary-only consumer tests, with a positive matched test count.
Format and strict all-target Clippy passed. Source and backport independent
reviews are `provider-output-repair-v2-independent-review.json` and
`provider-output-repair-r73-backport-independent-review.json` under
`~/prj/codex-native-policy-resume-20261130/`.

| Exact `f0d0da51` CI boundary | Successful run |
| --- | --- |
| Wrapper | [46384009315](https://github.com/humtr/codex/actions/runs/46384009315) |
| Provider / AppHost | [46384009328](https://github.com/humtr/codex/actions/runs/46384009328) |
| Codex MCP | [46384009237](https://github.com/humtr/codex/actions/runs/46384009237) |
| Shell MCP | [46384009421](https://github.com/humtr/codex/actions/runs/46384009421) |
| ChatGPT MCP | [46384009278](https://github.com/humtr/codex/actions/runs/46384009278) |
| Codex-Ext | [46384009175](https://github.com/humtr/codex/actions/runs/46384009175) |
| Tunnel / Supervision | [46384009191](https://github.com/humtr/codex/actions/runs/46384009191) |
| Orch | [46384009211](https://github.com/humtr/codex/actions/runs/46384009211) |

| Signed image | Exact source / sequence | Publication | Installed executable SHA-256 |
| --- | --- | --- | --- |
| [R73](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-r73) | `29dd032b4f1587377aa4349ab639471206798dbe` / 73 | [46384066335](https://github.com/humtr/codex/actions/runs/46384066335) | `5d282c90661177ab98f26414856ee41f2211943e189be036e852280d087f12a4` |
| [C74](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-c74) | `f0d0da5153b2c3ab8e0b881deac8181eda189669` / 74 | [46385102796](https://github.com/humtr/codex/actions/runs/46385102796) | `9f505529cf23e55d6d76359c051690653b47be1d7c7616b339bacb229970448e` |

Pinned-key signatures, immutable tags/source/sequence, outer archives, all
inner sums and actual installed bytes were independently checked. The R73
archive is `1ea8b211d6dac2105d78d79c09f5fd41caad75838cf9ca06da2ed6cd19b03b91`;
C74 is `b2f372f640c4473a39352880f05c96a9f50013abb7717381e9f81b529181424f`.
Each stage preserved all 77 protected entries. Exact receipts are
`resume-provider-r73-stage/` and `resume-provider-c74-stage/` under
`~/.local/state/codex/pro-direct-20261130/`.

The new pair reran the accepted signed CLI/HTTP/CDP and actual private-runit
harnesses with signed S23. Both masks passed eleven signed cases each, with
five mock Native effects per mask, and actual legacy3→R73→C74 plus public
C74→R73→C74 with two mock effects per mask. All six installed activation legs
were active/committed with distinct exact PID/start/executable identities.
Unknown results retained their original lane/nonce and were never replayed;
fixed cutoff cohorts, writes and continuation survived both directions.
These use mock Native and are not the authenticated results below. The
unchanged activation/cutoff crash proof was inherited without repeating it.
Evidence: `provider-pair-r73-c74/`; independent acceptance SHA-256
`3fde6ef89d5b5cada0e7e3d715daaaef18c7893b40e38740617e49c08fa9c3ce`.

#### Actual compatible activation, rollback and preserved state

The reviewed S23 caller uses positive `/healthz` admission-idle/host evidence
under the activation fence. It does not repeat legacy-upgrade authorization
or rescan the prior corpus. Each leg verified both signed image identities,
new process incarnation, committed marker, authenticated account and complete
semantic state equality; the original cutoff activation remains unchanged.

| Actual public operation | Running generation | PID / start ticks | Committed activation |
| --- | --- | --- | --- |
| C72→C74 with qualified R73 | C74 | 1317 / 79840345 | `e4ebf24875ca4d5aa8ad39b567d1bc12` |
| C74→R73 rollback | R73 | 17198 / 79863317 | `2cf437d642f64c93a64e552d4b8809fd` |
| R73→C74 return | C74 | 28206 / 79878503 | `a9a6e51a906f4a3e86320288230e7d91` |

Only the intended Provider current/previous links and service process changed
in each transition. The nine protected official Core process pins and all
protected auth/config files remained unchanged. Retained R70/R71/C72 images
were not removed. Receipts are `resume-live-provider-r73-c74/activation-1/`,
`rollback-1/` and `return-c74-1/`. Normal AppHost startup and account reads are
recorded separately from model effects.

R73 then continued the earlier owned Native control chat and returned its
previous marker plus the new rollback marker. After the public return to C74,
an observation of that R73 original returned `historical_disposition: true`
with the same lane/head/text, without resending it. A new C74 turn requested
the prior answer's second line without repeating its value and returned the
exact R73 marker. Each send was issued once with explicit
`gpt-6-2-thinking` / `max`; each returned durable settled selection/disposition.
The sole state change between the two transition legs is the authorized R73
`native_selection` entry. Evidence: `r73-native-continuation/` and
`c74-native-continuation/` under `resume-live-provider-r73-c74/`.
Independent actual roundtrip acceptance:
`~/prj/codex-native-policy-resume-20261130/live-r73-c74-rollback-independent-review.json`
(SHA-256 `c40919ec86807c92f53584ebe482e604a1437d3743d940e3ea72710d47ebb0c0`).

#### Actual official-Core continuation and original-output preservation

Normal signed Wrapper C161 launched official Core 0.172 with explicit
per-invocation `gpt-6-2-thinking` / `max`, the registered persistent producer
route, read-only local policy and no model-request retries. It resumed the
same owned Core thread and requested its previous marker without repeating
the answer in the new prompt. The result exited zero with a nonempty final
answer. Exactly one new Original and one recorded Native attempt were added;
the old empty Original, old empty assistant item and preexisting rollout
prefix were preserved.

The new answer matched byte-for-byte across Provider public output, CLI
`agent_message`, `answer.txt`, the physical assistant rollout,
`task_complete.last_agent_message` and one account-fenced read of the exact
saved Native head. The original thread, physical rollout inode, chat/project,
account and prior head/prefix were preserved. The 113 unrelated bindings and
complete cutoff421 remained unchanged; pending admissions were zero.
Default Core auth-refresh/remote-MCP 401 diagnostics were retained and did
not prevent this custom-Provider inference; no credential was changed.

Evidence: `resume-live-core-provider/c74-resume-1/` and
`provider-live-lineage-review/c74-resume-1/lineage-verification.json`
(SHA-256 `32d3ad289dc8d75cffdce461e410075bb4edcef4d0e1d6c2aa0995ecb9672943`).
Independent Native/consumer acceptance is
`~/prj/codex-native-policy-resume-20261130/live-c74-core-consumer-independent-review.json`
(SHA-256 `7cf3b05603e93fd40d3820f3cf7cec028cd42982f7ececc66a84ebe536bca6fe`).
These prove the ordinary Responses consumer, not restricted utility policy,
default-daemon acceptance or a fresh authoritative UI-effort mapping.

#### Actual signed ChatGPT MCP C10 consumer and exact replay

Signed C10 source `9fb7d46d8cdf29242cea32013840d153aa6839c7`, executable
`6072ab158ff5a8597b5a8209d87327ce6d680c230f482fdb6df61ac40bc43b81`,
was invoked through its public stdio MCP lifecycle against actual C74.
A new owned receipt namespace and stable call ID bound explicit
`gpt-6-2-thinking` / `max`. The one send settled with the exact requested
marker. A second process replayed the byte-identical request and returned the
stored original with `replayed_from_receipt: true`. A third process observed
the original call ID and returned its historical disposition with the same
chat/lane/head/answer and model/effort proof.

The single receipt, recomputed request fingerprint and outcome digest matched.
Replay and observe left the receipt inventory and complete captured Provider
state byte-identical. The initial send added only its one expected
`native_selection`; every prior selection and other state field remained
unchanged. The caller froze and fsynced the exact stdin bytes and intent
directories before dispatch. JSON-RPC protocol errors cannot be classified
as successful MCP results. Both earlier caller-review findings and their
corrections are retained. No live profile was changed.

Evidence: `~/.local/state/codex/pro-direct-20261130/resume-c10-c74-control/`.
Independent actual acceptance is `actual-independent-review.json`
(SHA-256 `24c72197b16cca2b616a40a8f5125663eb3df41afc582514fa5c7edf124c9871`),
with 55 positive checks and 45 hashed evidence files. This qualifies the
signed C10 stdio consumer. The production ChatGPT tunnel still runs C8;
this result is not a live tunnel upgrade or physical picker attestation.

### 2026-11-30 — Signed S23 MCP ownership correction and actual Go qualification

Exact source
[`47844f60`](https://github.com/humtr/codex/commit/47844f60b607618ed84393495e3c2237f4f0f28a)
prevents an implicitly started Codex app-server sidechannel in newly enrolled
MCP tunnels. Common MCP enrollment supplies the canonical disabled flag before
service files change; the Go configuration owner suppresses Bridge construction
and its lifecycle. Ordinary full-client defaults and explicit `codex` commands
retain their behavior. The exact-one-MCP-child retirement gate remains intact.

Native affected-package gates (`pkg/config`, `pkg/runtimeconfig`, `pkg/adminui`,
`cmd/client`), actual Fx/HTTP route checks and installer shell syntax passed.
The Python gate has 62 passes and one existing platform-conditional skip out
of 63 cases. Independent source acceptance is
`~/.local/state/codex/pro-direct-20261130/resume-supervision-review/go-owner-fix/independent-provider-review.json`
(SHA-256 `01092f45f54033fca21def7c782ca430ffa68c8792dd74704e26daa84564e5a6`).
The retained `helper-source-continuity.json` below compares S22 with S23:
99 existing helper functions are AST-identical; only `_enroll` changed and
`_mcp_enrollment_args` was added. Existing retirement and Provider ownership
functions retain their prior evidence.

#### Signed S23 publication and staging

[Supervision S23](https://github.com/humtr/codex/releases/tag/tunnel-client-pro-20261130-s23)
was published by [run 46380838647](https://github.com/humtr/codex/actions/runs/46380838647)
from exact commit `47844f60b607618ed84393495e3c2237f4f0f28a`, sequence 23.
Pinned-key signature, archive and installed member checks passed. The admitted
generation is
`~/.local/lib/codex/transport/tunnel-client/generations/v0.0.21-47844f60`.

| Signed S23 artifact | SHA-256 / protocol |
| --- | --- |
| Published Android archive | `bd5932e7c0e90dcc49bfcaae488c3b7f64b1a2401ddebba70b8eb114e2bbfa78` |
| Actual Go `tunnel-client` | `56f17874180976c9beaa25490b33a20966d994fb03aee62e91641d871be52ded` |
| `scripts/runit_service.py` | `ee9e258480cfa1f8ca4a2bc4b88ca5cee4f23ff772adc33be03c6eacb8dea9c8`; Provider activation protocol 3 |
| Pinned release key | `0df170dae2d7234b4425fcdddaa4bd9b6e2104794d0541955b022631b1105fca` |

Staging evidence is
`~/.local/state/codex/pro-direct-20261130/resume-s23-stage/results.json`
and `completed.json`. All 77 protected entries were unchanged. The shared
transport remains selected on S19; staging made no production MCP switch.

#### Actual signed Go and Android runit: 40/40

The accepted run is
`~/.local/state/codex/pro-direct-20261130/resume-real-go-retirement/run-8/`.
It uses the exact signed S23 Go executable and helper, signed Shell R17/C18,
real Android processes, pipes and runit, with an owned loopback control-plane
HTTP fixture. All ten scenarios passed for each initial R/C generation under
both `0022` and `0077`: normal activation, pre-STOP owner exit, runner STOP,
durable retirement, runner gone, target started, attempted-generation STOP,
attempted idle refusal, persistent fsync failure and original want-down.
C-start cases use public rollback initially; a pending transaction resumes its
original explicit target through activation.

The 92 observed Go incarnations each had exactly one signed MCP child,
completed the actual MCP lifecycle and a real Shell command, and kept all seven
Codex admin routes unavailable without a Codex launch attempt. The run verifies
132 settled Shell receipt proofs. Each scenario reached its intended target,
removed earlier observed owned processes, preserved an unrelated detached
process and completed private cleanup. One bounded pipe-inventory refusal
was retried after proving unchanged ownership; the accepted run used no
completed-compensation retry.

The production comparison is strict across all original 77 entries plus the
four protected transport-owned Core child sets: **81 unchanged**, with no
Provider exceptions. All **nine** authoritative official Core PID/start/exe
pins also match. Root independently accepted the complete 40-tuple coverage
and verified all 17 recorded hashes. Canonical receipts under `run-8/` are:

| Evidence | SHA-256 |
| --- | --- |
| `results.json` | `390a5fd7334127410b712e1ee7ec8b8d1667590263cc4557cc5e0245885292cd` |
| `qualification-review.json` | `4ee3771d820fbf6c563492c3bc1dafdfedb2c0bd4778ebf55182304b4e35018c` |
| `root-acceptance.json` | `b9cbca04c891bd0fbc7c11649b30209a72ebffc260a358624400a2bea74b63f8` |

`completed.json`, `provenance.json`, `protected-before.json`,
`protected-after.json`, `core9-final.json`, `helper-source-continuity.json`
and per-case raw helper/receipt records retain the detailed proof. The queued old request was a TCP-buffered
HTTP poll response written to the frozen old Go incarnation. This boundary
establishes neither a Go in-memory application queue nor the remote control
plane's replay behavior. These private host tests made no authenticated model
call and grant no authority over a different live process tree.

Earlier attempts remain intact beside the accepted run:

| Preserved attempt | Failed observation and subsequent fixture correction |
| --- | --- |
| `run-1` | The wire fixture omitted MCP initialization; actual Go returned `409 mcp_initialization_required`. |
| `run-2` | A real Shell command succeeded, but the caller expected a nonexistent `call_id` outcome field; verification now binds the RPC identity and exact durable receipt. |
| `run-4` | A requested-target startup crash hook also fired during compensation to R; later C reentry correctly refused the different durable target. Fault eligibility now requires the requested image. |
| `run-6` | The caller assumed observation refusal retained the initial PID, although the helper had completed retirement and restored exact active R. The finite eight-attempt caller budget now permits only positively proved completed compensation. |
| `run-7` | Private cleanup hit `ESRCH` while reading a disappearing process; the observer now recognizes both `ENOENT` and `ESRCH`. Exact owned cleanup recovery is retained separately. |

The initiating errors in `run-4` and `run-6` were not fully captured before
their caller assertions failed. Later attempts persist every raw helper
result and transaction before classification. None of these failed runs is
relabelled or included in the accepted 40 scenarios.

#### Independent legacy migration boundary remains

The four installed legacy Go owners still have an additional protected
official stdio Core child, alongside their MCP. The exact installed bridge
owns that child's private stdin pipe and pending RPC state. Its normal stop
closes stdin and signals Core; poll reconnect keeps the same Go owner, and
stdio child-loss replacement is not a supported full-runner migration.
The inspected original public interfaces provide no complete all-thread
admission/drain proof or supported descriptor handoff preserving those Core
incarnations. The first production refusal remains valid.

Independent, passive source and process review is
`~/prj/codex-native-policy-resume-20261130/legacy-go-runner-migration-independent-review.json`
(SHA-256 `a5c273e00f39a15cfb2ce36e559e8e0ee12adbb1f6bef514e2de71e6b759473c`).
S23 corrects future MCP startup ownership; the existing production Go/MCP
migration remains blocked pending a separately authorized lifecycle boundary
with fresh ownership proof. Protected Core processes, existing live MCP
owners and the sole-child gate were preserved.

### 2026-11-30 — Resumed signed qualification and Provider activation

The preserved handoff was reconciled with the actual checkout and installed
state. Exact source
[`accefb78`](https://github.com/humtr/codex/commit/accefb78fae8f54f5e39e47b142de4070bac23c5)
has all eight successful CI runs; the preceding proc-fixture failure remains
preserved and is not counted as a pass.

| Exact-source CI boundary | Successful run |
| --- | --- |
| Wrapper | [46341028183](https://github.com/humtr/codex/actions/runs/46341028183) |
| Provider / AppHost | [46341028158](https://github.com/humtr/codex/actions/runs/46341028158) |
| Codex MCP | [46341028065](https://github.com/humtr/codex/actions/runs/46341028065) |
| Shell MCP | [46341028051](https://github.com/humtr/codex/actions/runs/46341028051) |
| ChatGPT MCP | [46341028088](https://github.com/humtr/codex/actions/runs/46341028088) |
| Codex-Ext | [46341028053](https://github.com/humtr/codex/actions/runs/46341028053) |
| Tunnel / Supervision | [46341028074](https://github.com/humtr/codex/actions/runs/46341028074) |
| Orch | [46341028046](https://github.com/humtr/codex/actions/runs/46341028046) |

The final supervision helper SHA-256
`afe183edde26f0c7b9121b4f6240181ea614f7604647c7a6a44d2b1fc4191d29`
passed the actual Android continuation/crash matrix: **40/40**, ten cases
for each R/C and `0022`/`0077` combination. The intended generation became
active, old owned processes disappeared, and an unrelated detached process
survived. The original bounded-observation refusal is retained; continuation
used the unchanged precommit state or the same durable pending transaction.
The evidence is `~/prj/codex-mcp-retirement-private-20261130-v3/continuation2/results.json`
and sibling `continuation2-complete.json` / `continuation2.stdout`.
Independent source acceptance, including the twelve negative cases, is in
`~/.local/state/codex/pro-direct-20261130/resume-supervision-review/review.json`
(SHA-256 `7efc09bebb02c17a5194038fe376104224ff9c01dfd70516696136bfc46d1a2f`).
These cases use signed Android MCP images, real runit/kernel behavior and a
private Python scheduling runner; they do not establish production Go-tunnel
idle ownership or authenticated model behavior.

#### New signed publication, staging and containment evidence

Each row passed pinned-key signature, immutable source/sequence, downloaded
archive and installed member-hash verification. Both staging batches left
all 77 protected entries unchanged.

| Staged artifact | Exact source | Publication run |
| --- | --- | --- |
| [Codex MCP C13](https://github.com/humtr/codex/releases/tag/termux-codex-mcp-pro-20261130-c13) | `2d58ecf08a4727356c8c3cddc62563ededc2da65` | [46340888720](https://github.com/humtr/codex/actions/runs/46340888720) |
| [Orch C51](https://github.com/humtr/codex/releases/tag/termux-orch-pro-20261130-c51) | `2d58ecf08a4727356c8c3cddc62563ededc2da65` | [46340895835](https://github.com/humtr/codex/actions/runs/46340895835) |
| [Supervision S22](https://github.com/humtr/codex/releases/tag/tunnel-client-pro-20261130-s22) | `accefb78fae8f54f5e39e47b142de4070bac23c5` | [46377052873](https://github.com/humtr/codex/actions/runs/46377052873) |
| [Provider C72](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-c72) | `accefb78fae8f54f5e39e47b142de4070bac23c5` | [46377067547](https://github.com/humtr/codex/actions/runs/46377067547) |

Exact artifact evidence is in
`~/.local/state/codex/pro-direct-20261130/resume-c13-c51-stage2/results.json`
and `resume-s22-c72-stage/results.json` under the same evidence root.
S22's installed helper is byte-identical to the reviewed source and advertises
Provider activation protocol 3. Staging did not select or restart the shared
transport. The actual installed C13 read against `janmori101` returned
`state: ok`, a running daemon, zero loaded threads and no warnings; all 77
protected entries remained unchanged (`resume-c13-preflight/completed.json`).

The signed R11/C13 and R49/C51 binaries passed **14** private Android cases
under both masks. All fourteen selectors and four signed images were unchanged.
The cases preserve original IDs and receipts through R's conservative
null-account refusal, then let C resume the assigned original without replay.
This is containment rollback compatibility, not full R custom-provider
functionality or authenticated inference. Evidence:
`~/.local/state/codex/pro-direct-20261130/core-owner-rollback-qualification/signed-v4/run-1/`
(`completed.json`, `results.json`, `signed-inventory.json`, `manifest.json`).

#### Provider R71/C72 actual signed qualification

The accepted pair is R71 source `3381caabdecbf8e13d1a670b1620e477ee369c5b`
(executable SHA-256 `e4bac1082019291c6ff1ed069e3b1dc99e11388036d8b303a30050878d3717d4`)
and C72 source `accefb78fae8f54f5e39e47b142de4070bac23c5`
(executable SHA-256 `4002aa6d9ad304dc8e78004c3106aabe39ed916b9f116ea2db147b2fabf9b6b1`).
The original [R71 publication](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-r71)
and [run 46337737577](https://github.com/humtr/codex/actions/runs/46337737577)
remain the rollback artifact authority. The following evidence uses the real
signed production binaries and S22 helper in disposable Android namespaces.

| Accepted evidence under `~/.local/state/codex/pro-direct-20261130/provider-pair-resume-v1/` | Verified boundary |
| --- | --- |
| `signed-pair-6/completed.json` | R → C → R → C real HTTP/CDP state writes, exact replay and new continuation under both masks; rejected original needs explicit exact retry; unknown native effect stays fenced across both versions and exact observation recovery makes no replay. Exactly five mock Native effects per mask; final writer/disk schema 9 and pending 0. |
| `installed-3/completed.json` | Actual private runit legacy schema 3 → R71 → C72, then C write → R rollback/write → C continuation under both masks. Every leg asserts active phase, committed selected/rollback identities, PID/start ticks and actual executable hash. The truthful health-based idle guard is required. |
| `installed-crash-1/completed.json` | One bounded `0077` interruption of the actual signed helper after durable prepared state. Resume retains the same activation ID, exact cutoff/digest/prior set and excludes a source added after freezing. Final C72/R71 process and receipt agree; zero Native effects. |

The installed migration includes separate logical session, physical filename
and writer-lease IDs in its frozen prior set. R retains C's state but may
conservatively refuse C-only relocated-source behavior. The Native endpoint
in these tests is an owned mock: no authenticated inference, physical picker
or settled legacy remote effects are inferred.

Independent acceptance is recorded in
`~/prj/codex-native-policy-resume-20261130/provider-pair-independent-review.json`
(SHA-256 `85dfb3d648ce01fee53e348bb2a5d05f18bcee52bcea00d698fe9142e6e0486a`)
and `provider-cutoff-crash-independent-review.json` in the same directory
(SHA-256 `30a1166aae1faf068b45c7574a4c82082b73215098726e680b6179cfcf25c2b8`).
The earlier `installed-2` result is explicitly **rejected**: its helper returned
`pending_activation`, but the old harness mistook exit 0 for successful
rollback and continued on C72. Original files and its rejection review remain
intact; only corrected `installed-3` supplies the installed R/C acceptance.

#### Actual Provider activation and separate postverification

The real activation owner committed C72 with R71 as rollback in transaction
`8904590af67e4321add88921efa82406`. Independent readback matched selected,
running and committed identities, PID 24398 / start ticks 79533803 and the
signed C72 executable hash. The actual legacy schema-3 state migrated to
schema 9: all 113 saved entries retain their original values, with the only
new per-entry field `native.lane_id: null`. The cohort retains the fixed set
of 421 prior IDs. All nine pinned protected Core processes retain their exact
incarnations; the protected snapshot changed only the five intended Provider
selection/process/configuration/state entries, and protected auth files were
unchanged.

After normal AppHost startup, the authenticated read returned `state: ok`,
`auth_state: authenticated`, `completion_ready: true`, no active turns and
model authority. The existing user identity is unchanged. The current account
ID was newly observed: the preactivation account ID was null, so an earlier
observed account-ID match is not claimed. This verification produced **zero
model effects** and does not establish inference or actual picker behavior.
Canonical evidence:
`~/.local/state/codex/pro-direct-20261130/resume-live-activation/provider-c72/postverify-3/completed.json`
and `authenticated-status.json` in the same directory.

The original activation command returned active with a committed receipt, but
its outer postassert incorrectly required raw equality across the nullable
field addition. That original failed result remains intact. The first
postverification observed the lazily stopped AppHost; the second incorrectly
compared the new account ID with the earlier null value. Neither is relabelled
as success. The separate third read-only postverification performs semantic
legacy-state comparison, exact process/receipt verification and truthful
account observation and passes; no activation replay was used.

The first production MCP transition refused before selection because the
Go runner also owned an unrequested protected Core child (`runner does not
own exactly one MCP`). All 77 protected entries were unchanged. Its evidence
is `~/.local/state/codex/pro-direct-20261130/resume-live-activation/codex-r11/`.
The private signed qualifications do not override that live refusal.

### 2026-11-30 — Independent source integration and staged operational application

The direct branch preserves the earlier checkpoint history and starts from
`bee983e986aa6195cfbe4c5c1ebf7b4423e01e84`. Remote branch and exact source were
read back independently; no old orchestration execution is required for this
checkout. The independent TermuxShell connection recovered. The original, D7 and
recovery working trees were compared with their preservation snapshots
(166, 168 and 168 captured files, no differences); existing local changes and
checkpoint history remain intact. The prior Work is cancelled with scheduling
and delivery disarmed, and its administrative retirement records are intact.
Its unresolved remote outcome remains unknown. It was neither resumed nor
replayed to continue development. The direct checkout and this branch own the
new work independently.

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
  attempted read-only SQLite lookup into the existing producer verifier;
  isolated source formatting/Clippy and three focused tests under both
  masks passed, including a live separate-process WAL writer with unchanged
  persistent bytes/inodes/modes and HTTP continuation/replay/compaction.
  An independent reviewer checked the actual upstream schema and bundled VFS.
  These tests missed clean WAL mode with absent sidecars; the later actual
  creation defect below supersedes the no-write qualification.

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

- [`8f816827`](https://github.com/humtr/codex/commit/8f81682702836a989c32263418b412e42906668b):
  one structured-output validator at the common JSON/SSE delivery boundary;
  exact bytes, historical replay, unavailable-output precedence and numeric
  request-fingerprint compatibility are tested. External schema retrieval is
  disabled; no new state owner or schema is introduced.
- [`1edc5022`](https://github.com/humtr/codex/commit/1edc5022b423ef8a2801be76ad33ecddd6f82f60):
  the shell test observes zombie/absence within its existing deadline;
  production ownership and timeout policy are unchanged.
- [`e295be53`](https://github.com/humtr/codex/commit/e295be53bc3cc50ca6e232b18effc1c55f4d321f)
  and [`0b5c89e0`](https://github.com/humtr/codex/commit/0b5c89e0fe81917f5da7f7bb55f59c26359d1f0b):
  explicit named historical-context frontiers and first-new-turn compaction
  use the existing cohort/source verifier. Writer schema 7 is always emitted;
  real old/new binaries prove the older reader refuses future writes.
- [`17e4ad93`](https://github.com/humtr/codex/commit/17e4ad93ba79666d336cae999140cdac92d89a7e):
  the existing service-stop owner retains observed descendant PID/start
  identities across parent exit, reparenting and timeout recovery, including
  direct services. Unknown process status cannot establish termination.
  Actual Termux supervision tests pass 35/35 under both permission masks.
- [`3ac36048`](https://github.com/humtr/codex/commit/3ac36048bb71fe50274b92953468da33f1e01580):
  explicitly configured local stock ingress joins the same exact saved-source,
  Original and cohort authority when both custom credentials are absent.
  This is a deliberate local-caller trust policy, not process authentication;
  invalid supplied credentials and detached utilities cannot use the fallback.
- [`9fb7d46d`](https://github.com/humtr/codex/commit/9fb7d46d8cdf29242cea32013840d153aa6839c7):
  an explicitly imported legacy binding can authorize only the first new
  Original after account/project/head/prefix and conflict checks. Its retained
  pre-effect retry uses its own frozen prior. No historical Native receipt,
  request success or selection evidence is manufactured. Six focused tests
  pass under both masks and independent review.
- [`ea6028ff`](https://github.com/humtr/codex/commit/ea6028ffbe491ea651d79d46e448bcded5317ada):
  Title joins the existing restricted-utility policy gate after historical
  Original resolution. Official source requires read-only/Never and disabled
  tool/environment authority; the installed Native client has not proven
  equivalent enforcement. Root independently ran five Title checks. This
  truthful refusal is not completion of restricted utility preservation.

The following integrated source checkpoint adds one `SourceHistory` view
for copied/referenced fork inheritance, exact ancestor bookmarks and
leaf-owned lifecycle. Independent production-CLI replay reproduced and then
closed the referenced-parent interruption defect under both masks without
changing the source corpus. Named and anonymous startup envelopes, fresh
fork execution, cached retry, subsequent child turns and negative ownership
cases pass. The saved logical parent can locate only the bookmark's exact
physical rollout; a different current parent and a wire-only hint fail.
Integrated Title/local-stock/legacy/lineage suites pass 143 tests plus both
17-test presentation suites under each mask, with one existing ignored test
and the same isolated-host UDS limitation. Strict Clippy, formatting and
Markdown links pass. Writer schema 8 refuses future fields in older states;
actual old7/new8 binary probes verify the future-write fence. This does not
complete the later mobility or legacy-cutoff work. The subsequent common
predecessor correction excludes the exact pending operation when finding a
compaction predecessor; independent before/after tests cover the first imported
compaction and a pending following operation, project-phase failure, explicit
preparation rejection, restart and exact retry without changing frozen intent.

#### Offline cutoff integration and actual source-index blocker

The integrated candidate moves first legacy-stock admission into the existing
signed activation transaction and response-state cohort. Protocol 3 verifies
the inherited exclusive activation descriptor, exact installed image,
pre-existing profile inode and state identity before any write. The one
state owner captures the bounded Core writer/source boundary while holding
Core's existing coordination lease through atomic publication and fsync.
It reuses that cutoff after interruption. Exact old schema-3 bytes can be
restored only while the change is metadata alone; new Originals, native or
title facts, contexts, binding changes or unknown serialized facts refuse
restoration. The supervisor closes a rollback durably before restarting the
old owner. No old Native success or remote settlement is manufactured.

Independent review found and closed a synthetic-identity admission gap:
absence of a `session:memory:` key from a UUID census is not proof of a new
Core thread. The common cutoff predicate now requires a canonical Core
UUID, leaving ordinary unused cohorts and exact existing Original recovery
on their own contracts. Review also binds the recorded cutoff digest under
the same state lease before restoration and retains profile identity across
a terminal rollback/restart gap. Serve and offline commands share one
configuration parser; normal startup and the offline adapter share one
installed-image verifier; ordinary writes and exact metadata restoration
share the existing atomic publication helper. Writer schema is 9 and valid
historical formats remain readable without probe-time rewrite.

The integrated cloud suite passes 165 unit tests and both 17-test
presentation suites per mask; one existing ignored case and the known
pathname-UDS `EPERM` remain. Strict pinned Clippy and formatting pass. The
supervision suite passes 39 tests per mask, plus four tunnel-build tests in
the root integration run. The actual installed-path CLI fixture passes 34
calls under each mask, covering inherited descriptor ownership, interruption
before publication, same-ID replay, changed-cutoff rejection, actual old8
refusal and exact legacy restoration. A further seven calls per mask prove
that identical bytes at the same relative argument in a different working
directory cannot impersonate the original state owner; the common store path
is resolved to an absolute path before identity or access. These private
fixture checks are not operational acceptance.

An actual read-only context-capture diagnostic against source `1353d946`
exposed a distinct pre-existing index-reader defect before any rollout was
read: all 108 saved session bindings failed at the exact SQLite lookup.
`mode=ro` plus `readonly_shm=1` still allowed SQLite to create a zero-byte WAL
when the clean WAL database had no sidecars. The original syscall trace
confirms successful creation, not merely a rejected open attempt. Main DB
and Provider-state bytes, inode and modification time remained unchanged.
The generated WAL and original evidence were preserved; the diagnostic was
not replayed and no source eligibility conclusion is drawn from these index
failures. The replacement removes production SQLite execution and its
dependency, retaining historical fields only for exact state decoding and
comparison. Core is the sole index owner; no custom VFS is added.

The existing default Core daemon was then queried through official metadata
operations without switching its account or configuration. It reported its
actual signed-out model account (`requiresOpenaiAuth=true, account=null`).
One initial saved key was unavailable; this was not generalized to the corpus.
A separate legacy key positively joined to its saved first `SessionMeta`
returned the exact requested ID, exact physical path and `chatgpt_desktop`
provider, with the official `notLoaded` status. Main DB, sidecars, Provider
state, auth/config and the sampled rollout retained their bytes, inode, mode
and mtime across that successful read. Earlier owner reads created a shared
memory sidecar; that Core-owned metadata effect is recorded separately from
the original Provider-created WAL.

At `c17af68e` the shared client separated exact source-account observation
from the former execution login gate. A narrow source method reads one saved
metadata object and returns only its path/provider, preserving the full
frozen binding comparison; loaded-effect observations still reject
`notLoaded`. No fake signed-in or `requiresOpenaiAuth=false` evidence is used.
The later actual Codex C12 regression below required removing the duplicated
execution login policy as well. Signed activation remains a separate gate.

#### CI and actual Termux gates

All eight CI workflows passed at the Core-owner checkpoint `c17af68e`:
[Wrapper](https://github.com/humtr/codex/actions/runs/46335015102),
[Provider](https://github.com/humtr/codex/actions/runs/46335015138),
[Orch](https://github.com/humtr/codex/actions/runs/46335015147),
[Shell](https://github.com/humtr/codex/actions/runs/46335015109),
[Codex MCP](https://github.com/humtr/codex/actions/runs/46335015146),
[ChatGPT MCP](https://github.com/humtr/codex/actions/runs/46335015153),
[Codex-Ext](https://github.com/humtr/codex/actions/runs/46335015118), and
[Tunnel/supervision](https://github.com/humtr/codex/actions/runs/46335015137).

The first actual Android run at that exact source exposed a shared permission
defect: fourteen cutoff/profile tests failed because the path walker opened
`/` with `O_RDONLY`, which this app UID cannot do. The preserved syscall trace
locates `EACCES` before any state commit. The common walker now uses `O_PATH`
for ancestors, retaining `O_NOFOLLOW | O_DIRECTORY`, and opens the actual
directory or lock target for reading as before. It does not chmod platform
paths or relax the physical-identity checks. A disposable search-only ancestor
regression covers census, profile locking and intermediate-symlink rejection.
Independent syscall review, formatting, strict Clippy and all twenty-two
focused cutoff/activation tests pass under each cloud permission mask.
The original native failures remain preserved; the corrected gates below
are separate observations and do not relabel those failures as passes.

The corrected `3381caab` subsequently passed all eight CI workflows and the
actual Android suites under both masks: Provider 166 passing with one existing
installed-CLI test still ignored, both presentation suites 17/17, common daemon
client 14/14 and Node 46/46. The corrected production binary is
`7ca4ab23fb00bec87de1e9ddbd5481547746bb5e9bf48a6e0f490e491ad79772`.
The exact published source was archived separately and compared against every
compiled source/lock/fixture byte. All 48 protected snapshot entries, static
profile/config files and administrative-retirement records were unchanged.

The exact-source read-only diagnostic queried all 108 legacy session keys:
13 official metadata reads and production frontier captures succeeded, 83
exact reads returned the owner's `thread not loaded` error, and 12 keys were
rejected by its UUID parser. Four of the 13 successful raw locators were path
aliases with identical device/inode, frontier and prefix proof; all 13 remain
eligible captures. None was registered or replayed. The 113 saved Native
bindings and their state bytes remain intact. Trace evidence records zero
Wrapper write-capable opens of live source files. Core itself created empty
WAL/32-KiB SHM sidecars during its metadata maintenance; this is separately
observed and does not establish historical execution settlement.

The next C source adds same-object rollout relocation through the existing
physical verifier and Original owner. Device/inode, registered roots, full
immutable basename and captured bytes must still match; frozen intent and
fingerprints are not rewritten. No new state schema or authority is added.
Cloud pure tests and compilation passed in the independent prototype; the
subsequent signed R71/C72 qualification is recorded above. R preserves these
states but conservatively refuses the C-only relocated-source behavior.

The integrated `a1667514` source subsequently passed actual Android Provider
173 tests, both 17-test presentation suites, the common daemon client's 14
tests and Node 46 tests under both masks. All seven added mobility tests
passed in that execution. MCP 3 and Orch 28 unit tests also passed; their
full integration execution and the separately corrected installed-Core
consumer fixture are recorded independently and are not inferred from these
unit counts. Protected selectors/processes, static profile/configuration and
the retired Work evidence stayed unchanged.

#### Actual Android Codex and Orch integration qualification

The corrected exact `2d58ecf0` Codex source passed all 11 integration tests
under each of `0022` and `0077`. The production-identical `a1667514` Orch
source passed all 59 integration tests under each mask; their 3 and 28 unit
tests also passed separately. The controller checked source manifests and
exact child executable hashes before and after every suite. Protected
selectors/processes, static profile configuration and retired Work records
stayed unchanged. The original `a1667514` Codex fixture failure remains in
its original log; it is not relabelled as a success. These native and eight
successful exact-source CI gates first authorized the C13/C51 builds. Their
subsequent publication, staging and signed containment tests are recorded
above; these tests do not establish live service activation.

#### Actual official Core consumer qualification

The corrected installed-Core fixture uses a private official Codex 0.172.0
home and its normal `app-server` source owner. Its configured credentialed
persistent route passes the same ingress, cohort, source and Original checks
as production; it is not labelled wire-only and no route check is bypassed.
The actual CLI receives and stores both the reasoning summary and sanitized
answer. Each permission mask (`0022`, `0077`) passed with exactly one mock
Native send. The exact native test binary SHA-256 is
`2e7059cf870f19890bb6a0389caed9502844f19d3df468842b376b0e2e01ecaf`.
Pinned Rust formatting and strict Clippy passed. Protected selectors,
process identities, static profile configuration and retirement records
stayed unchanged. This closes the actual CLI consumer fixture; the Native
response backend is still mocked, so it does not qualify authenticated model
execution or operational activation.

#### Signed Provider R71 staging

[R71](https://github.com/humtr/codex/releases/tag/chatgpt-provider-pro-20261130-r71)
was published from exact `3381caab` by
[run 46337737577](https://github.com/humtr/codex/actions/runs/46337737577).
All three jobs passed. Actual Termux verification checked the pinned Ed25519
key, the four published assets, source and sequence, every internal hash,
AArch64 Android executable format and actual version execution. Archive
SHA-256 is `283c16c8ef4853ced293c27183d1cd81bd045f0108cca67792bcc023b5864d55`;
the installed executable is `e4bac1082019291c6ff1ed069e3b1dc99e11388036d8b303a30050878d3717d4`.
One stage-only installation admitted sequence 71 and left 81 protected
metadata entries unchanged. Provider current/previous remain
`6143ae0e`/`313a3f74`; this is not operational activation.

An unapplied configuration candidate preserves the existing server/history
settings and adds one explicit shared-Core route, its scoped credential,
the true signed-out owner observation, the common active/archive parent and
local stock access. Installed R71 parsed and probed this candidate as protocol
3, writer 9, existing disk schema 3 without changing live configuration or
state. No old corpus is attested unused, and the legacy format's absent
admission records are not treated as zero unknown remote effects.

#### Wrapper and Codex-Ext operational application

[Wrapper C161](https://github.com/humtr/codex/releases/tag/wrapper-pro-20261130-c161)
was built and signed by [workflow 46334839499](https://github.com/humtr/codex/actions/runs/46334839499)
at `035129ed`. Device verification checked the pinned key, external and internal
hashes, archive contents and actual Bionic execution. Archive SHA-256 is
`4942f9a4ab80320b40c5f8b17a044c566ce7ce867e198e0adf50dc81caafa945`;
the applied signed installer is `6d38d8fddd86194ac739c3213ddd53d51229c4a31763023006921c0dd05e1c86`.
Its explicit skip-upstream/no-setup installation applied only Wrapper C161 and
[Codex-Ext C25](https://github.com/humtr/codex/releases/tag/codex-ext-pro-20261130-c25).
The latter's selected/prefix binary SHA-256 is
`6a3f4a805e478b14c69ecf3c0cd301e26fa641f86571a67a688eefbbaa287962`.
All 73 protected comparison entries, including service process incarnations,
official activation state and static profile/auth files, stayed unchanged.
Only the two requested prefix files and Codex-Ext current/previous links
changed. The installer completed with no pending journal. Installed Wrapper
help, official Codex 0.172.0, the new `cdx` alias and the retained prior
Codex-Ext binary executed successfully. This is not Provider/MCP activation.

A subsequent actual signed Codex C12 read-only `codex_status` preflight against
the existing `janmori101` daemon failed with `codex_authentication_required`,
while the old live MCP's same read succeeded. The candidate incorrectly
equates default-provider login with local daemon ownership. Its activation
is withheld pending a common-client correction; no profile/auth file changed.

The corrected common connection path records the exact same-connection
`account/read(refreshToken:false)` evidence for both source reads and model
operations. Official Core 0.172 sources derive that response from its
thread-independent default-provider configuration; it cannot determine the
credentials required by every explicit or existing thread. Core therefore
retains credential policy, while the shared client retains route, reported
home, well-formed account evidence and full frozen-binding equality. The
separate observation helper and blanket login predicate are removed. A
signed-in original changing to signed out still fails before domain RPCs.
Authentication errors received after a submitted mutation retain the
existing thread/turn uncertainty and cannot authorize replay. This source
correction requires new signed Codex/Orch artifacts and actual qualification;
the staged C12/C50 artifacts are not claimed fixed.

Independent regression coverage now includes custom-provider new/resumed/
loaded threads under the exact null observation, process restart and receipt
replay, signed-in-to-null and other-user binding changes, and authentication-
looking errors after thread/turn RPC submission. Codex and Orch formatting,
strict all-target Clippy and runnable test compilation passed with pinned
Rust 1.99.1. The common client passed 13 pure tests under both umasks; its
socket fixture and the new MCP/Orch execution fixtures encounter this cloud
host's `UnixListener::bind` EPERM. Those are recorded as blocked, not passed;
complete CI and actual Termux execution remain required. Documentation links
and heading anchors passed.

The first integrated Codex CI at `a1667514` exposed one new fixture mismatch:
an explicit provider correctly uses Core `thread/resume` even for a loaded
thread, while the test expected a read-only loaded path. The fixture now
separately covers preserved bound provider and explicit provider selection,
retaining exact owner, original, dispatch-count and replay assertions. This
does not change production routing. All eight CI workflows passed at the
corrected `2d58ecf0` checkpoint, including
[Codex MCP](https://github.com/humtr/codex/actions/runs/46338805196) and
[Orch](https://github.com/humtr/codex/actions/runs/46338805164).
Actual full MCP/Orch integration gates remain separately in progress.

A separate actual `janmori101` read through the source-built `a1667514`
Codex MCP returned `state=ok`, a running daemon and zero loaded threads.
Its executable SHA-256 is
`a7f7990eab0f30076fd43065f920a7b3cdfda1d36790cbe2ce129251c1e90824`.
Default and named-profile auth/config bytes, inode, mode and mtime were
unchanged; no model turn or account switch occurred. This closes the C12
regression for the actual corrected source, with signed-artifact verification
and activation still separate.

#### Earlier integration gates

All eight CI workflows also passed at the later cutoff checkpoint `035129ed`:
[Wrapper](https://github.com/humtr/codex/actions/runs/46333800195),
[Provider](https://github.com/humtr/codex/actions/runs/46333800199),
[Orch](https://github.com/humtr/codex/actions/runs/46333800215),
[Shell](https://github.com/humtr/codex/actions/runs/46333800263),
[Codex MCP](https://github.com/humtr/codex/actions/runs/46333800346),
[ChatGPT MCP](https://github.com/humtr/codex/actions/runs/46333800203),
[Codex-Ext](https://github.com/humtr/codex/actions/runs/46333800225), and
[Tunnel/supervision](https://github.com/humtr/codex/actions/runs/46333800257).

All eight CI workflows passed at `1353d946`:
[Wrapper](https://github.com/humtr/codex/actions/runs/46331395379),
[Provider](https://github.com/humtr/codex/actions/runs/46331395358),
[Orch](https://github.com/humtr/codex/actions/runs/46331395370),
[Shell](https://github.com/humtr/codex/actions/runs/46331395530),
[Codex MCP](https://github.com/humtr/codex/actions/runs/46331395376),
[ChatGPT MCP](https://github.com/humtr/codex/actions/runs/46331395360),
[Codex-Ext](https://github.com/humtr/codex/actions/runs/46331395425), and
[Tunnel/supervision](https://github.com/humtr/codex/actions/runs/46331395369).
The earlier `9fb7d46d` companion-release subject passed the same eight workflows.
Earlier CI failures and their repairs remain in Git/run history; later source
requires its own results. [Draft PR 36](https://github.com/humtr/codex/pull/36)
uses the repository's unchanged full gates.

The fallback host rejects pathname AF_UNIX binds with `EPERM`; those local
fixtures are recorded as unavailable, not skipped or called passing. Actual
Termux runs close that environment gap for their exact source subjects:

| Actual Termux subject | Tests passing under each of umask 0022 and 0077 |
| --- | --- |
| `1edc5022` common transport and shell | mcp-kit 19; daemon client 12 including real UDS; Shell 12 unit + 1 compiled stdio |
| `e295be53` Provider | 120 unit, one existing ignored; presentation 17 + 17 |
| `e295be53` Orch | 28 unit + 57 integration |
| `e295be53` Codex MCP / ChatGPT MCP | 3 + 10 / 2 + 5 |
| `e295be53` Codex-Ext / Wrapper | 10 + 9 / 96 + 20 |
| `e295be53` Page Driver / AppHost manager | 46 Node / 8 Python; document links also pass |
| `17e4ad93` supervision | 35 Python, including the newer stop-owner regressions |

These native runs use installed Termux Rust 1.100.0; pinned Rust 1.99.1 is
separately covered by CI. The earlier native full runner invoked the
supervision module incorrectly and failed before tests with
`ModuleNotFoundError: scripts`. That original failure is retained; the corrected
unittest-discovery invocation at the later `17e4ad93` subject passes above.
These are synthetic/owned fixtures, not authenticated live inference.

#### Signed companion pairs and Android compatibility

Nine explicit signed CI publications have been downloaded, verified and
staged on the actual Termux host. R uses the existing `d4cb6da3` checkpoint;
C uses `9fb7d46d`. Their common receipt state owner and Orch ledger/request
owners are unchanged between these subjects. C includes the common HTTP
transport and deadline consolidation. Shell production behavior is identical
between the two subjects; its distinct signed binary hashes are not evidence
of a different effect contract.

| Component | Compatible retained R | Candidate C |
| --- | --- | --- |
| Shell MCP | [sequence 17](https://github.com/humtr/codex/releases/tag/termux-shell-mcp-pro-20261130-r17) | [sequence 18](https://github.com/humtr/codex/releases/tag/termux-shell-mcp-pro-20261130-c18) |
| Codex MCP | [sequence 11](https://github.com/humtr/codex/releases/tag/termux-codex-mcp-pro-20261130-r11) | [sequence 12](https://github.com/humtr/codex/releases/tag/termux-codex-mcp-pro-20261130-c12) |
| ChatGPT MCP | [sequence 9](https://github.com/humtr/codex/releases/tag/termux-chatgpt-mcp-pro-20261130-r9) | [sequence 10](https://github.com/humtr/codex/releases/tag/termux-chatgpt-mcp-pro-20261130-c10) |
| Orch | [sequence 49](https://github.com/humtr/codex/releases/tag/termux-orch-pro-20261130-r49) | [sequence 50](https://github.com/humtr/codex/releases/tag/termux-orch-pro-20261130-c50) |
| Codex-Ext | existing format-compatible selected generation retained | [sequence 25](https://github.com/humtr/codex/releases/tag/codex-ext-pro-20261130-c25) |

All nine staged artifacts passed pinned Ed25519 manifest, external archive,
embedded binary, installed binary and version checks. The completed installer
record reports nine staged generations and 48 protected observed entries
unchanged. The four MCP/Orch component pairs remain unselected. A second
independent Android execution check verified all nine binaries again and
exercised Shell and Orch R/C in private fixtures under both `0022` and `0077`.
Shell R→C→R preserved 516 receipt identities per mask, changed-call refusal,
the original unknown after observer death, and expired-result identities
after 512 successful calls. Only four intended fixture marker writes occurred.
Orch's v1/round-v1/v2 imports, supported detachment, exact replay, mutation
fencing and unresolved evidence preservation passed through the actual MCP
binaries. Equivalent Linux source-build fixtures and 24 targeted unit-test
cases also passed. The selected/previous links and installed binary
inode/mode/hash observations did not change during the private Android runs.

These are publication, staging and compatibility results. They do not assert
operational activation or remote settlement. Older selected MCP receipt
pruning and Orch readers cannot preserve all new retained state, so those
older images must not be chosen as the compatible rollback after new writes.

Codex R11 and Orch R49 retain one further availability limit: their former
default-provider login gate refuses the actual true/null owner observation.
Their serialized binding shape remains compatible, settled receipts retain
local replay, and pending originals stay fenced with their original IDs;
Orch may record an accurate route-unverified notice. They are containment
rollback images, not proof of full custom-provider availability. Recovery
to the corrected signed C must preserve and resume those same originals.
The staged Codex C12 and Orch C50 share this old gate and are withheld from
final activation; a newer signed correction is required.

The first integrated idle-retirement CI at `3a4dd43d` correctly refused an
unreadable live `/proc/1/task/1/fd` on the shared Linux runner. The positive
second-writer fixture now bounds only its top-level inventory to its owned
processes while retaining real task/FD/flag/incarnation reads. Production
continues to refuse incomplete observations; the other permission, task
reuse, zombie-leader and work-bound cases retain that requirement. No runtime
check or CI rule is disabled. The original failed run
[46340025017](https://github.com/humtr/codex/actions/runs/46340025017) remains
failed and is preserved separately from the corrected qualification.

#### Signed S21 and remaining activation boundary

The immutable tag
[`tunnel-client-pro-20261130-s21`](https://github.com/humtr/codex/releases/tag/tunnel-client-pro-20261130-s21)
peels to `17e4ad93ba79666d336cae999140cdac92d89a7e`.
The explicit [signed CI run](https://github.com/humtr/codex/actions/runs/46327784947)
passed and published a prerelease with sequence 21. Actual Termux download
verified the pinned Ed25519 key, exact source/sequence, external archive and
all four internal files. Archive SHA-256 is
`0350159bb6ffeef213a080f201f273204216fbd23f56327fb5f21d9913583075`;
helper SHA-256 is
`f6501be9b1d81b6c927be2ad4be9dee1f1b9a0190ac58d8bbcd8967575f723cc`.
The signed installer then admitted `v0.0.21-17e4ad93` with `--stage-only`.
All four installed internal hashes match, the immutable helper reports
Provider activation protocol 2, and its read-only status resolves the existing
running `6143ae0e` Provider. Forty-eight captured selector, executable, config,
service-script and service-process entries remain identical before/after
staging and status. The selected tunnel and every recorded current/previous
pair remain unchanged. The initial private observation harness failed before
invoking the installer on a non-service file and an empty PID file; those
results are retained, and the corrected collector completed successfully.
S21 supplies a verified management helper; it does not yet include the new
legacy-corpus cutoff or establish Provider activation.

The later supervision candidate adds one scoped idle-MCP retirement path
inside the existing activation owner and `active-generation.json`. The same
pending intent owns stop, failed-start cleanup, rollback and interrupted
recovery; it is not a second manager or journal. The owner pins verified
runner/leaf images through pidfds, proves the sole idle stdin boundary,
durably records each stop obligation, obtains runit's same-PID want-down
acknowledgement and retires the runner without resuming queued requests.
Originally-running companions remain obligations until the whole group
restarts. A fresh attempted process requires fresh proof, and an initial
uncommitted hold can be cancelled without claiming a completed retirement.

Actual Android fixtures exposed a legitimate ARM64 syscall restart frame
after STOP and transient process-observation failures; these original
refusals are preserved. The candidate recognizes only the exact saved
restart frame. Independent review also reproduced a zombie process leader
whose live worker still held a pipe writer. One bounded common reader now
examines each live task's FD table and exact incarnation, instead of assuming
the leader's state describes every task. Unsupported or unavailable proof
still refuses. Earlier frozen helper versions passed 80 host crash cases
and later targeted host regressions; final candidate
`afe183edde26f0c7b9121b4f6240181ea614f7604647c7a6a44d2b1fc4191d29`
subsequently passed the final 40-case Android matrix and independent source
review recorded above. Signed S22 is published and staged. The first actual
Go-runner MCP transition refused before selection on an extra protected Core
child; private-runner acceptance is not a live activation pass.

The committed Provider cutover uses the existing activation owner to close
old admission and prove process/profile lease release before freezing the
existing-corpus boundary. Actual source and Termux fixtures establish a
bounded lease-first census using Core's existing shared coordination lock;
a directory-timestamp alternative was disproved by a real move race and
rejected. The census is an exclusion boundary, not remote-effect settlement.
The signed R71/C72 write, continuation, migration and same-cutoff interruption
qualifications are now recorded above. Authenticated lineage/reconciliation,
actual model/effort consumer evidence and restricted Native policies retain
their separate gates. Source, publication and private qualification alone do
not establish live Provider activation or authorize a protected profile switch.
