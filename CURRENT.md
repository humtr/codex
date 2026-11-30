# Current Operating State and Verified Evidence

This document is a dated evidence index, not a contract or a second Work ledger.
[SPEC](SPEC.md) and its annexes own requirements; [ARCHITECTURE](docs/ARCHITECTURE.md)
maps the actual source; [ROADMAP](docs/ROADMAP.md) identifies remaining qualification.
The [documentation map](docs/INDEX.md) defines authority and status vocabulary.
Use the current authorized task or its ephemeral direct-development handoff
for active execution; a historical Work is not an implicit execution owner.

## Current Live Operating Snapshot

**Fresh independent Termux observations: 2026-11-30.** The last activated
source remains the earlier signed deployment; the direct integration below
has not replaced the live Provider. Source CI, signed publication, staged
artifacts and selected/running generations are distinct observations.

| Boundary | Latest observed state and its scope |
| --- | --- |
| Wrapper | Signed C161 installer from `035129ed`, sequence 161, operationally applied. The Wrapper executable is byte-identical to the prior signed image: SHA-256 `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a`. |
| Protected official upstream | Selected `0.172.0-faf17b`, retained `0.171.0-d8c43b-2`; both recorded archive hashes match the corresponding official release assets. The existing activation-state digest is unchanged. |
| Provider | `0.1.0-6143ae0e`, sequence 70, previous `0.1.0-313a3f74` sequence 68. Running executable SHA-256 `520c8b967d4ed57b5bd960425d1ec57731d4e2b2a096ed3c6b900fd7f213f6d3`; authenticated and completion-ready at observation. |
| Orch relay and MCP | `0.1.0-7342aa9c`, sequence 48, previous `0.1.0-cf02acab` sequence 47. The earlier automatic-continuation receipt remains historical; the retired development Work is not running again. |
| Codex MCP | `0.1.0-313a3f74`, sequence 10, previous `0.1.0-baf81737`. |
| Shell MCP | `0.1.0-eb19e206`, sequence 16, previous `0.1.0-baf81737`. Independent TermuxShell is available. |
| ChatGPT MCP | `0.1.0-baf81737`, sequence 8, previous `0.1.0-0c6de280`. |
| Codex-Ext | C25 `0.1.0-9fb7d46d`, sequence 25, operationally applied; previous `0.1.0-72348a3b` retained and executable. |
| Tunnel runner | Selected `v0.0.21-612d2261`, sequence 19, previous `v0.0.21-72348a3b`; the separately preserved signed sequence 20 is not the selected generation. Verified S21 is staged and remains unselected, as described below. |
| AppHost and profiles | `26.1120.50957`, previous `26.1117.41037`; existing authenticated profile retained. The default home and seven managed profiles share the same physical sessions, archive, SQLite and writer-lock domain. |
| Legacy Provider state | Schema 3, 113 saved bindings; two lack a native head. This format has no Original/native-admission records, so their absence does not establish zero pending or unknown effects. |

Fourteen current/previous companion manifests passed pinned-key signature
checks and installed file checks. That inspection does not requalify their
original downloaded archive bytes or every authenticated execution path.
The protected profiles still use their existing header-free Provider config;
no source candidate or generated replacement profile was applied to them.
The point-in-time zero-active-turn status is not an atomic admission drain
or proof that every historical remote effect is settled.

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
final signed R/C qualification remains pending. R preserves
these states but conservatively refuses the C-only relocated-source behavior.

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
successful exact-source CI gates authorize new signed C13/C51 builds; they
are not evidence of publication, staging or service activation.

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
requires its own final Android matrix and independent acceptance. No live
service has been signalled through this new path, and S22 is not yet published.

Full Provider cutover still requires the existing activation owner to close
old admission and prove process/profile lease release before freezing the
existing-corpus boundary. Actual source and Termux fixtures establish a
bounded lease-first census using Core's existing shared coordination lock;
a directory-timestamp alternative was disproved by a real move race and
rejected. The census is an exclusion boundary, not remote-effect settlement.
Lineage/fork and moved-source qualification, compatible signed Provider R/C,
actual model/effort consumer evidence and restricted Native policies remain
open. No live Provider or protected upstream/profile was switched by these
source and publication steps.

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
