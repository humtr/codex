# Current Operating State and Verified Evidence

Dated observations, not normative requirements. [SPEC](SPEC.md) and the
[annexes](docs/INDEX.md#normative-annexes) own requirements;
[ARCHITECTURE](docs/ARCHITECTURE.md) maps source and [ROADMAP](docs/ROADMAP.md)
owns outstanding checks. The 2026-12-02 stage-0 simplification contract
defines required future behavior; the runtime remains the implementation
described below until separately qualified and activated. Prior full evidence is retained at
[e99f1fe8:CURRENT.md](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/CURRENT.md), including the 2026-12-01
lightweight refactoring and earlier signed deployments.

## 2026-12-10 — TermuxOrch removal

The owner removed the standalone TermuxOrch component from maintained
product scope. Its dedicated MCP, relay and tunnel services were stopped
through their existing runit owner, marked down for restart, and the
`termux-orch` launcher link was removed. Shell, Codex and ChatGPT MCP services
were observed running. Old binary payload and historical work/evidence
remain inactive; no user records were erased. Earlier dated Orch entries
below are historical observations, not maintained functionality or gates.
This isolated candidate removes the module, its dedicated workflow and
exclusive receipt validation/tests. Main and signed release integration
remain separate; no activation of the remaining MCP candidate is claimed.

## Unreleased S13 candidate boundary (local engineering)

The owned S13 branch is not the operating snapshot below. The coordinated
signed admission/offline selection checkpoint `54c04ccd64baa111f8eb6b6b9edfe4eeba18f5a0`
precedes the separate read-only service readback work. The V11 targeted review rejected four implementation contracts on the
first S13 candidate. The joint correction checkpoint
`1c4a1a34f9c5475c73233e3dc8d360c5e6fece2b` binds originating selection domain,
prospective managed enrollment and authenticated public inventory before the
separate required-plan readback correction. V12 accepted the V11 corrections
on `d907326a6ddfa04bb68e48e9dd181cdd95288ebc` but found one residual P2
in the original pair contract: the signed Ext owner could leave a legal
retained intent without a supported recovery caller. The narrow subsequent
correction retains the same intent through public-entry verification and
adds only explicit existing installer-owned Ext recovery. Same-V exact
review is required on the final correction; twelve previously targeted
accepted IDs and the residual pair remain subject to integrated independent
review.
No production migration, signed publication or activation has occurred for
this candidate. See ROADMAP for deferred and independent gates.

## 2026-12-08 — Maintained source and prospective support scope

The preceding S13 text is historical. Independent verification accepted
13 original local closures; [ROADMAP](docs/ROADMAP.md#s13-scoped-engineering-and-delivery-gate)
retains all 22 IDs, including nine deferred NOT_CLOSED (6 P1/3 P2).
D4 accepted A (D-DELIVERY-TAR-ROOT) on ed5261723b0af4af90e02dbad2ab662be138e68f
with actual CI and official 0.174.0 same-version recovery, not cross-version
or physical-device proof. D5 accepted SHELL180 on 78510c513edd203ea8c600f870d7a2cfe672c436
(tree 7fd59c56e8c628ad4274630dafe9c07e4845e91c); local default measured
180020 ms; [Wrapper](https://github.com/humtr/codex/actions/runs/48055258744),
[Provider](https://github.com/humtr/codex/actions/runs/48055258353),
[MCP CI](https://github.com/humtr/codex/actions/runs/48055258513) passed.
Publishers skipped; Codex/ChatGPT MCP bytes matched public80; Provider
comment-only build differed in .strtab (behavioral equivalence unproved).
Installed floors Wrapper/Provider166, Ext86, Tunnel77, MCP80 unchanged.
Installed Shell max600000 ms; qualified source default180000/max3600000 ms
optional; no installed switch, connector refresh or cloud-hour proof.

V6: no new proved defect; first failed transport owner unproved. Original IV1R
unknown, W2R settled but direct report proof missing, 12 historical settled
Shell effects (9 retained/3 absent receipts), IV4 commentary consumer trace
missing. No speculative repair. V7: 23 authentic signed metadata identities
(6 current/6 previous/11 history); 17 noncurrent retirement candidates below
floors, including 7 singleton metadata-only identities. Installed original
archives absent; six current extracted trees match available exact signed
originals, seven minimum originals including Wrapper. No other old tree
execution proof or actual exclusion/retirement. No exhaustive archive
hunt merely to retire support. Three Provider profiles share current;
the finite registry refuses a custom consumer. Actual all-three maintenance,
non-target authority, old admission/ingress/handle/publisher exclusion and
reentry are unproved; B and grouped MCP delivery NO_GO. The [support reduction](docs/spec/DELIVERY.md#component-support-boundary-and-transition)
is prospective only; no format/migration implementation or release approval.
Evidence: local roadmap-serial-20261207/F4/{IV3R,D4,IV5,D5,V6,V7}/evidence;
D4/D5/V6/V7 sealed dispositions.

## Current Live Operating Snapshot

### 2026-12-07 — Signed Provider 166 active

A6.2 source `bf95db0fdac3a0f0984b5e26db1cb3f648becee6` (tree
`8be767c22b226928625c965918ac544aa3e0881a`) received independent R4
recheck ACCEPT, P0/P1/P2 = 0/0/0. The prior R4 test-only finding was
closed: all eight previously unreachable assertion sites execute; the full
Node 140, twelve independent producer cases, 15 affected integration tests,
38 real official 0.174 CLI invocations, and 32 W2 plus 18 R3 wire/JSON
cases passed with expected negative outcomes. Unchanged production and
other test bytes reuse the prior full independent qualification.

[Provider push CI](https://github.com/humtr/codex/actions/runs/47725339103),
[Wrapper push CI](https://github.com/humtr/codex/actions/runs/47725339146), and
[Provider publication CI](https://github.com/humtr/codex/actions/runs/47725764161)
passed on the exact source. The signed Provider 166 public archive matched
the CI asset, pinned Ed25519 manifest, exact Git tag, extracted checksums and
Android 16 KiB ELF alignment. Both binding readers are level 2; new/old/new
readers passed on disposable copies of all 46 existing binding rows.

The verified installer staged Provider generation `0.1.0-bf95db0f` (binary
SHA-256 `92f0e445279eab59862194ae5cab13f36a6070c648af629dbc630e72e7d3b412`).
At 10:01 KST the first guarded activation returned `pending_activation` due
to one active turn on port 4321. At 10:30 KST all three profiles had zero
active turns and zero pending binding rows. The same documented guarded
group activation completed with `activation_state=active`, exit 0. **All
three Provider services now run signed Provider 166 generation
`0.1.0-bf95db0f`**; previous `0.1.0-7359a6b0` (Provider 165) is retained.
New service PIDs 10977, 10957 and 10943 all resolve to the verified signed
binary and all three health endpoints pass. All 46 binding row hashes,
other 15 service observations, component sequences, Wrapper 166 bytes and
upstream activation state/current 0.174.0 match the sealed staged snapshot.

The service cutover closed the previous AppHost connection. The authorized
`janmori101` AppHost restart preserved the login profile; after an initial
loading-state status timeout, the existing MCP connector independently
reported `host_running=true`, `authenticated`, `ui_state=ready`,
`completion_ready=true`, and `generating=false`. The final busy/readiness
checks passed. The other two AppHosts remain cold. No unrelated tunnel or
MCP service was restarted; no authenticated inference or O1 implementation
was performed. Connection/readiness is verified, not live output quality.

Independent acceptance, publication and activation evidence:
`~/.local/state/codex/a62-redesign-20261207/R4-recheck/evidence/`,
`~/.local/state/codex/a62-redesign-20261207/R4-recheck/publication/`, and
`~/.local/state/codex/a62-redesign-20261207/activation-20261207/`.

### 2026-12-07 — Bounded live166 and maintained verification coverage

After the cutover, one isolated warm `janmori101` official Codex 0.174.0
fresh CLI turn used Native `gpt-6-2-thinking/max` and one harmless
8-second Shell effect (receipt exit 0, 8060 ms). The exact `-o`, Core
final and Native final agreed. Actual SSE delivered public commentary and
Running/Completed tool progress before terminal output (not proof of CLI
agent-message labels). The primary response completed in 20798 ms.
The same Core UUID resumed in TUI: 24/24 exact recall lines, 11 final
deltas and actual visible prefix before natural exit. The selected remote
graph agreed with both original user/final pairs, final head and selection;
all 46 old binding hashes were preserved, one owned fixture binding added,
and unrelated services unchanged. This is bounded operating evidence on
Provider 166, not cold-start, exact Native REST counts, direct Control-send
inference, cross-account continuation or physical Android screen/clipboard
qualification. The historical report and metadata summary are sealed at
`~/.local/state/codex/verification/live166-20261207/`.

Independent G1 historically returned FRAME_GAPS (no new product finding,
three focused maintained-test obligations). T1 integrated all three;
independent V1 accepted P0/P1/P2 = 0/0/0 and fast-forward merged/pushed
`83455a06da979aee5d17e970487f2eaed161b11b` (tree
`95628df27663c4b3f78c37904b0c47d65e965b93`, parent
`a65d499b48f42c982ecd84c50d954f3bd6f33681`). V1 exercised 44 actual
JS/CDP/Responses wire/JSON matrix cases (38 expected successful outputs,
6 intentional bound failures; 12 newly enabled active-exact cases),
6 staged encoder histories (3 completed, 3 failed), 5 Native mock
callback/graph cases and 1 compiled MCP E2E with mock Provider. Ordinary
suites: Node 145; under each umask 0022/0077, Provider Rust 194 and
MCP Rust 12; 24 positive gates and one intentional negative
assertion failure. The unaffected R4 official CLI 38 invocations were
reused by byte-equivalence, not newly executed. This covers the scoped
obligations, not all reachable states or operational combinations.
[Provider & AppHost CI](https://github.com/humtr/codex/actions/runs/47742497603),
[Wrapper CI](https://github.com/humtr/codex/actions/runs/47742497625) and
[Termux MCP Bundle CI](https://github.com/humtr/codex/actions/runs/47742497516)
all completed successfully on exact `83455a06`.

At the 13:15 KST Front readback, main local/tracking/actual remote matched
that clean commit; the running signed Provider source remained `bf95db0f`
(Wrapper166/Provider166, Provider generation `0.1.0-bf95db0f`,
PIDs 10977/10957/10943, health/readiness OK, active/pending all zero,
bindings 0/12/35; only janmori101 AppHost warm). The difference from
signed Provider source is CURRENT.md and four test files; no production
or build inputs changed. No additional release, redeployment or new live
qualification occurred in G1/T1/V1.

G1's previously uncertain long Shell receipt was reconciled as the
original successful execution, without repeating its effect. This is
distinct from W2's real missing public final; no common cause is proved.
O1 remains PARTIALLY_LOCALIZED (local terminal and immutable receipt
mechanisms established; upstream causation unproved, no implementation).
Live166 did not reproduce W2. See sealed reports under
`~/.local/state/codex/global-verification-audit-20261207/{G1,T1,V1}/evidence/`,
`V1/merge/` in that root, and
`~/.local/state/codex/a62-redesign-20261207/O1/evidence/`.

### 2026-12-06 — Signed Wrapper 166 and Provider 165

Both signed releases identify source `7359a6b02dd61eab7826821a26ac9c5571052230`
(Provider A6.1 commit `07ac31d1`, independent installer cleanup commit
`7359a6b0`). The independent R3 review accepted both and the integrated tree
with P0/P1/P2 = 0/0/0. New independent oracles covered six Native ordering
scenarios, three Rust encoding/queue cases and four installer recovery cases.
Ordinary local and official 0.174 synthetic consumer gates passed. The retained
TUI request-body probe identified the second POST as a title utility, showed
visible prefix before terminal settlement and one stored final answer; its
forced fixture close does not qualify natural TUI exit.

Both push CI and signed publication CI passed. Fresh public downloads matched
CI assets, exact Git tags, pinned Ed25519 manifests, archive and bundle digests,
and static Android 16 KiB ELF alignment. The Wrapper executable is byte-for-byte
unchanged from 165; the signed installer removes the old recovery verification
bridge. The retired Wrapper archive and checksum are absent.
[Wrapper push CI](https://github.com/humtr/codex/actions/runs/47650773941) ·
[Wrapper publication CI](https://github.com/humtr/codex/actions/runs/47650912381) ·
[Provider push CI](https://github.com/humtr/codex/actions/runs/47650773914) ·
[Provider publication CI](https://github.com/humtr/codex/actions/runs/47651075708)

The verified installer selected Wrapper 166 and staged only Provider 165.
`codex update --verify` qualified upstream 0.174.0; the activation-state bytes,
current `0.174.0-9f1bb3` and previous `0.172.0-faf17b` were unchanged.
New/old/new Provider readers (level 2) passed on disposable copies of all
45 existing binding rows. The guarded group activation selected
`0.1.0-7359a6b0` for all three Provider services; the observed running images
matched the signed binary, all three health endpoints passed, and
`0.1.0-27e85f73` remains the previous generation. All 45 binding rows and
15 unrelated service states were preserved. AppHosts were cold after service
restart; authenticated inference and physical UI checks were not performed
as part of this cutover.

| Entry point | Installed SHA-256 |
| --- | --- |
| `$PREFIX/bin/codex` | `cc16d3dd754f1e23bfc6d63d4fe20b0180ae2ebbc3a0ba0ffdc842db5791a3b0` |
| `providers/chatgpt/current/chatgpt-provider` | `be3dea10b3223582be6a862c0000665df791ef17c83237caf8f76aeb85a0a70f` |

Local release readback and cutover proof:
`~/.local/state/codex/a61-w1-20261206/publication/`.

### 2026-12-06 — Signed Wrapper 165 and Codex-Ext 86

Both releases and their Git tags identify source `e351628e1f6a`. Independent
downloads matched the CI archives and pinned Ed25519 manifests. The Wrapper
release serves `codex-aarch64-linux-android.tar.gz`. The retired
`codex-wrapper-aarch64-linux-android.tar.gz` and its checksum are absent from
the release. Both executables passed static 16 KiB ELF alignment.
[Wrapper release](https://github.com/humtr/codex/releases/tag/wrapper) ·
[Codex-Ext release](https://github.com/humtr/codex/releases/tag/codex-ext)

The Wrapper push and publication gates passed, including the Bionic installer
recovery suite and official 0.174.0 and 0.172.0 qualification. A separate
disposable Termux API 37 run passed cross-version rollback and return,
Wrapper-only offline upgrade, upstream doctor App Server status, daemon
lifecycle and Native RPC. The signed CDX 86 binary returned `unknown` with
a null PID for both read-only listings on a saturated FD 35 socket and
returned the expected PID after the queue drained.
[Wrapper push CI](https://github.com/humtr/codex/actions/runs/47616002427) ·
[Wrapper publication CI](https://github.com/humtr/codex/actions/runs/47616246057) ·
[Codex-Ext push CI](https://github.com/humtr/codex/actions/runs/47616002296) ·
[Codex-Ext publication CI](https://github.com/humtr/codex/actions/runs/47616246447)

The verified installer selected only Wrapper 165 and CDX 86 on the device.
`codex update --verify` passed for 0.174.0. The activation-state bytes,
the `0.174.0-9f1bb3` current link and the `0.172.0-faf17b` rollback
generation were preserved. CDX selected `0.1.0-e351628e` and retained
`0.1.0-10a799c2` as previous. Fourteen observed pre-cutover processes kept
their start ticks and executable inodes, including the open CDX session
and the MCP, Provider and tunnel processes.

| Entry point | Installed SHA-256 |
| --- | --- |
| `$PREFIX/bin/codex` | `cc16d3dd754f1e23bfc6d63d4fe20b0180ae2ebbc3a0ba0ffdc842db5791a3b0` |
| `$PREFIX/bin/codex-ext` (also `cdx`) | `e1cd28263cf3b3b437ae966ff3bea01cf811cd50a770c6beee61f18ed09fcf1b` |

Private readback, activation evidence and the preceding signed assets are in
`~/.local/state/codex/verification/wrapper-cdx-e351628e/`.

### Signed Termux MCP bundle 80

The [Termux MCP release](https://github.com/humtr/codex/releases/tag/termux-mcp)
publishes three distinct Android archives under one signed manifest from
`0b2c970f`. Independent downloads matched CI and verified the pinned Ed25519
signature, the archive and executable hashes, and static 16 KiB ELF alignment.
The published installer updated only Codex in a disposable selection test.
[MCP CI](https://github.com/humtr/codex/actions/runs/47585553545)

The device installed Wrapper 164 and Tunnel Client 77. The existing supervisor
restarted the three MCP workers on generation `0.1.0-0b2c970f-80` and the
three independent tunnels on `v0.0.22-0b2c970f`. The six running executables
matched their signed packages. The three tunnels passed `/readyz` and the
private MCP sockets returned 1, 5 and 6 tools. The supervisor verified the
three retained worker rollback generations. The cutover preserved 1,987 MCP
receipts, 44 Provider binding rows and 12 other service identities. The active
`szob` Codex session stayed up. Official upstream 0.174.0 is current and the
Wrapper qualified its selected generation. The signed Shell binary also
passed exact receipt replay in a disposable store. The live Codex filtered
list and ChatGPT catalog responded after restart.
[Wrapper CI](https://github.com/humtr/codex/actions/runs/47585553748) ·
[Tunnel CI](https://github.com/humtr/codex/actions/runs/47585553428)

Private readback and activation evidence is in
`~/.local/state/codex/verification/mcp-bundle-0b2c970f/`.

### 2026-12-06 — Independent companion management

Wrapper 163, `codex-ext` 85 and Tunnel Client 76 were published and installed
from exact source `10a799c2`. Downloaded assets matched CI bytes and the
pinned signature. The installer manages six companion bundles. The signed
notification binary emitted a normal Stop event without opening its former
service connection. The new tunnel package changes the supervisor script
and retains the exact installed transport executable bytes. The three MCP
tunnels stayed ready and kept their running processes. The current cdx
session and official Codex `0.174.0-9f1bb3` selection were preserved.
[Wrapper CI](https://github.com/humtr/codex/actions/runs/47580515753) ·
[Codex-Ext CI](https://github.com/humtr/codex/actions/runs/47580515555) ·
[Tunnel Client CI](https://github.com/humtr/codex/actions/runs/47580515759)

### 2026-12-06 — Provider 164 and TermuxCodex 77

The exact source `27e85f73` passed both Android packaging and signed
publication. Independent downloads match the CI tarballs byte for byte,
including the pinned Ed25519 manifest and internal file hashes. Provider
164 runs on ports 4319–4321. TermuxCodex 77 runs on its private socket and
the existing tunnel passes `/readyz`. All 43 preexisting Provider rows,
12 TermuxCodex receipts and 14 unrelated service identities were preserved
at activation. The previous Provider 163 and TermuxCodex 76 generations
remain selected for rollback. The Provider reader pair passed in copies of
all three binding stores before activation.
[Provider CI](https://github.com/humtr/codex/actions/runs/47579508586) ·
[TermuxCodex CI](https://github.com/humtr/codex/actions/runs/47579508591)

After activation, a fresh synthetic authenticated official CLI turn on
Provider 164 displayed tool start and completion and returned the exact
TermuxShell receipt marker in `-o`. TermuxCodex 77 exposed both filters
through its enrolled MCP socket and returned the precise renamed `exec`
session UUID and name on the first page.

An isolated handoff trial ran two authenticated daemon owners concurrently.
The busy guard refused an immediate switch. `--wait` held the original TUI
until the unrelated source shell command completed. The destination TUI then
loaded the original UUID and displayed its transcript. One destination
inference attempt on that UUID reached a terminal failure with a workspace
diagnostic, so authenticated continuation across the two accounts remains
unqualified. Test credential copies were confined to the disposable homes.

An authenticated disposable 0.174.0 host started Remote Control and issued
a short-lived manual pairing code. The isolated daemon stopped after the
test. Pairing acceptance and execution from an external app remain open,
as do physical clipboard, screen and electrical power interruption. The
device uses a 4 KiB kernel. Both new signed binaries passed static 16 KiB
ELF alignment checks.

The three local MCP catalogues reported 1, 5 and 6 tools and their three
tunnels passed readiness. One idle snapshot measured 3,619 KiB total PSS
for the three MCP workers and 29,551 KiB for the corresponding tunnels.
All three tunnels use one executable inode. Individual MCP publication is
on hold during the packaging review. The private evidence is in the IR
`evidence/non-orch-closeout-20261206/` directory.

### 2026-12-06 05:27 KST — IR signed releases and guarded cutover

The signed releases from `ba31cee9583313eb7a324ce60efc940b43998e39`
([PR #38](https://github.com/humtr/codex/pull/38)) passed independent
readback of the peeled tags, pinned Ed25519 signatures, archive hashes and
binary hashes. The published binaries match the corresponding Android CI
builds of the merged commit.

| Component | Published sequence | Device observation |
| --- | ---: | --- |
| [Wrapper](https://github.com/humtr/codex/releases/tag/wrapper) | 162 | `$PREFIX/bin/codex` matches the release binary. Upstream `0.174.0-9f1bb3` is qualified and `0.172.0-faf17b` remains the upstream rollback generation. |
| [codex-ext](https://github.com/humtr/codex/releases/tag/codex-ext) | 84 | `$PREFIX/bin/cdx` resolves to the verified installed binary. `cdx status --json` succeeds and generation `0.1.0-e4fd1aae` remains previous. |
| [TermuxCodex MCP](https://github.com/humtr/codex/releases/tag/termux-codex-mcp) | 76 | `0.1.0-ba31cee9` is active (PID 19614). The private UDS lists all five tools, the existing tunnel returns HTTP 200 from `/readyz`, and `0.1.0-25e85156` remains previous. |
| [ChatGPT Provider](https://github.com/humtr/codex/releases/tag/chatgpt-provider) | 163 | `0.1.0-ba31cee9` is active on ports 4319, 4320 and 4321 (PIDs 25108, 25096 and 25083). All three process images match the signed binary, and `0.1.0-52c91f49` (sequence 162) remains previous. |

At 05:19 KST the initial guard deferred Provider cutover for an unknown
lane and an unreconciled Core binding. After the operator explicitly
requested cutover, a quiescence check found zero generating turns and
captured the remaining unknown lane's identity. The supervisor performed
a graceful stop and verified all three starts. All three health endpoints
returned HTTP 200. All 46 existing binding rows were byte-identical after
restart. The outcomes were unresolved at cutover. The later operator-directed
cleanup and current device qualification are recorded below.

**2026-12-06 closure and bounded qualification.** The operator directed
deletion of six pre-cutover Core pending operations and one MCP receipt.
Their removal and preservation of unrelated state were verified. The
original effects were never replayed and their remote outcomes remain
unknown.

- Live signed Provider rollback passed on three supervised services at ports
  4319–4321. Each served as sequence 162 and returned to 163 with the signed
  executable confirmed from the running PID. Both generations reported
  reader level 2. The 43 pre-existing binding rows and 15 unrelated service
  identities stayed unchanged. Final Provider PIDs were 15636, 15618 and
  15605. Sequence 162 remains the previous generation.
- `codex app-server daemon update --from-cli --yes` succeeded in a fresh
  isolated home. Version readback reported running CLI, managed package and
  app-server 0.174.0. The running image matched the pinned binary path and
  the home owned its control socket. The isolated daemon then stopped cleanly.
- Local Provider commit `ca4c9f8b` recognizes public native request and
  result envelopes without exposing tool payloads. On the designated
  authenticated profile, official 0.174.0 emitted `Running MCP tool` and
  `Completed MCP tool` in order. The exact private test marker agreed with
  the settled TermuxShell receipt and CLI `-o` output. Page driver tests
  passed 137/137. This candidate has yet to enter signed release and activation.
- Local TermuxCodex commit `7e6c6661` adds upstream list filters. The
  candidate reached the existing daemon and returned the exact renamed
  `exec` thread and UUID on page one when filtering across all model
  providers. The default list omitted it across 380 rows. The `exec`
  source alone omitted it across 104 rows as it belonged to another model
  provider. Three unit and two integration tests passed. The active MCP
  still uses sequence 76.
- In isolated official 0.174.0 sessions, rename, UUID read, filtered list,
  same-UUID `exec resume <name>`, and deletion passed. After deletion the
  UUID disappeared from list and read, and `exec resume <name>` created a
  different thread. The TUI restored the prior transcript with either the
  original UUID or `resume --all --include-non-interactive` and exited
  naturally. Direct `resume <name>` for that `exec` session did not open
  the transcript. The [upstream name lookup](https://github.com/openai/codex/blob/rust-v0.174.0/codex-rs/tui/src/lib.rs)
  explicitly searches interactive sources for the positional name.
- `cdx` passed 12 unit tests and 11 integration fixtures. The live session
  on `janmori101` stayed active while the other candidate profiles were
  idle. Authenticated concurrent multi-account handoff remains unqualified.
  Orch passed 16 unit and 18 integration tests covering owner and relay
  behavior. The authenticated Orch connector and end-to-end continuation
  remain open.
- External pairing preflight in a disposable Codex home stopped at a remote
  connection error before any client attached. Android capture was denied and
  clipboard readback supplied no test content. All 11 inspected active ELF
  files satisfy static 16 KiB segment alignment. This device has a 4 KiB
  kernel. Physical power interruption and actual 16 KiB execution require
  another test environment.

Private evidence is in IR `evidence/open-gates.EVKtKowL/`.
Earlier observations below retain their status at the time they ran.

**2026-12-06 follow-up — authenticated Provider/MCP smoke:** Official CLI
version readback is `0.174.0`. On the active sequence-163 `janmori101`
Provider, two sequential ordinary connector sends returned the exact synthetic
marker on a fresh chat and its continuation, with the same chat/account,
the correct previous assistant parent, selected `gpt-6-2-thinking` / `max`,
and `settled` outcomes. Post-turn status was authenticated, completion-ready,
not generating, with zero active turns; all three Provider `/healthz`
endpoints returned HTTP 200. No other profile was started by this trial.
The `szob` connector profile was not allowed; the attempted official CLI
read-only sandbox was rejected by the Termux Wrapper before model dispatch.
No sandbox permissions or profile settings were relaxed. This qualifies
ordinary authenticated MCP/Provider fresh and continuation responses only;
official CLI/TUI streaming, `-o` transcript agreement, mixed tool/progress
turns, physical lifecycle, rollback, and the two pre-cutover uncertain
operations remain open. Private synthetic evidence: the IR
`evidence/seq163-cli.l3KLQRHR/` directory. See [ROADMAP](docs/ROADMAP.md).

**2026-12-06 follow-up — official CLI/TUI, rollback and Android lifecycle:**
The active Provider 163 passed an actual official Codex 0.174.0 fresh exec
turn and same-UUID interactive TUI continuation on the existing permitted
`janmori101` profile without changing its settings. The exact final CLI
message matched `-o`. 52 terminal captures showed the first recalled marker
at 13.969 s and the last at 14.256 s; natural `/exit` succeeded. Mixed
native tool/progress turns and physical screen/clipboard remain open.
The two pre-cutover uncertain operations remain open: exact lane observation
returned `response_pending_unknown`, and the admitted Core binding hash
matches cutover. No original effect was replayed.

In disposable roots, the actual installed Wrapper rolled official upstream
0.174.0 to 0.172.0 and back, with the live Wrapper bytes and activation state
unchanged. A separate real runit service using the signed Provider generations
rolled 163 to 162 and back; both reader levels were 2 and all three fixture
starts passed health checks, with no authenticated model dispatch or live
selection change. This does not qualify rollback of live binding state.
On this Android 17 / 4 KiB device, eight original AppHost lifecycle cases
passed. The original `term-sse` fixture timed out before SSE headers: default
auto-project preflight precedes SSE while the fixture suspends the tracer.
A private copy with only `[history] auto_project = false` added passed the
unchanged SSE and shutdown assertions; the original failure is retained and
the tracked fixture is unchanged. The harness preserved 58 runit identities
on passing cases. Other devices and physical power loss remain unqualified.

The earlier accepted launcher handoff fixtures passed nine tests. Actual
concurrent cross-account launcher handoff was not performed because the
contract stops the source daemon and operating sessions were preserved.
A test-owned CLI thread was renamed and read back by UUID; it was not found
in the first 100 results of the current MCP thread list. List, name-resume,
delete and concurrent writer-release acceptance remain open. Private
synthetic evidence: IR `evidence/seq163-followup.CEUuLb8G/`.

**2026-12-06 independent follow-up:** The original `term-sse` fixture again
timed out before headers. Commit `04aa5987` disables auto-project lookup
only for that fixture. All nine tracked AppHost lifecycle cases passed
against signed Provider 163 on Android 17 / 4 KiB and preserved 49 runit
process identities. Page Driver tests passed 136/136.

An authenticated official Codex 0.174.0 continuation on the synthetic
`janmori101` thread displayed commentary and returned the exact TermuxShell
stdout in `-o`. The unique TermuxShell receipt settled with exit code zero
and the exact stdout. Neither the original Provider lane's public items nor
the CLI items contained tool-start or tool-finish labels, so the native tool
progress requirement remains open. The original cutover Control lane still
reports `response_pending_unknown`. Three retained admitted Core bindings
have distinct lanes and exact cutover hashes. No original effect was replayed.

The renamed fixture thread was absent from the exhausted 380-entry default
MCP list. The same daemon returned its exact name and UUID with
`sourceKinds=["exec"]`, while the otherwise identical default-filter query
returned no rows. Official TUI resume by name reached `Resuming session…`
in the inline terminal capture and did not show the fixture transcript during
observation. Private evidence: IR `evidence/seq163-recheck.qgJtvRvZ/`.

### 2026-12-04 operating baseline

**Observed 2026-12-04 18:52 KST, after signed Provider sequence-161, Tunnel Client `v0.0.22` sequence-75, and parallel UDS MCP (`25e85156`) activations.**
Provider sequence 161 from `b78eaa4c` (`b78eaa4ccea92f77f676e97e175955d9e682e1b6`,
binding reader level 2) is published, Ed25519 signature-verified, and running on
ports 4319, 4320, and 4321 (`previous -> 0.1.0-552c8977`). All four MCP workers
(`termux-shell-mcp`, `termux-codex-mcp`, `termux-chatgpt-mcp`, `termux-orch` +
`termux-orch-relay`) run signed `0.1.0-25e85156` serving stateless parallel
Streamable HTTP over private `0600` Unix domain sockets (`mcp.sock`), fronted by
signed `tunnel-client` `v0.0.22-e461c7a1` (`sequence=75`, zero upstream
`pkg/mcpclient`/`pkg/dispatcher` patch, `previous -> v0.0.21-cd3cb1e6`) using
native upstream `http-streamable` on all four `termux-*-tunnel` services. The
local canonical checkout is `~/prj/codex`.

| Component | Selected / running observation | Installed sequence |
| --- | --- | ---: |
| Standalone Wrapper | `$PREFIX/bin/codex`, SHA-256 `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a` | 161 (local receipt) |
| Official Codex | `0.172.0-faf17b`; status reports retained previous `0.171.0-d8c43b-2` | upstream |
| ChatGPT Provider | `0.1.0-b78eaa4c` (reader level 2, SHA `f07eee6c...`) selected/running on three profiles (`4319`/`4320`/`4321`); `previous` `0.1.0-552c8977` | 161 |
| codex-ext / cdx | `0.1.0-e4fd1aae` (SHA `35a3c9db...`) selected; previous `a7306fe2` | 83 |
| TermuxShell MCP | `0.1.0-25e85156` (SHA `df48d569...`) direct UDS service `termux-shell-mcp` (`mcp.sock` `0600`); previous `0.1.0-47e1597c` | 79 |
| TermuxCodex MCP | `0.1.0-25e85156` (SHA `0066954e...`) direct UDS service `termux-codex-mcp` (`mcp.sock` `0600`); previous `0.1.0-47e1597c` | 75 |
| TermuxChatGPT MCP | `0.1.0-25e85156` (SHA `a8f4f7fb...`) direct UDS service `termux-chatgpt-mcp` (`mcp.sock` `0600`); previous `0.1.0-47e1597c` | 72 |
| TermuxOrch relay and MCP | `0.1.0-25e85156` (SHA `2a7b67bc...`) coordinated across `termux-orch-mcp` (`mcp.sock` `0600`) and `termux-orch-relay`; previous `0.1.0-e99f1fe8` | 113 |
| Tunnel Client | `v0.0.22-e461c7a1` (SHA `ca16ad22...`, upstream `a6b182091155`) selected and running on all 4 `termux-*-tunnel` services (`http-streamable`, `readyz=ready`); previous `v0.0.21-cd3cb1e6` | 75 |
| ChatGPT AppHost | `26.1120.50957` selected; Electron processes observed | upstream package |

Historical observations before the sequence-91 Provider cutover: `codex doctor --json` healthy; `codex wrapper status --verify
--json` active/qualified; all four MCP tunnel readiness and Orch relay
readiness HTTP 200. Authenticated Provider status HTTP 200, authenticated,
host running and completion ready. Relay health OK, 2143 ticks, no rate-limit
hits or last-tick errors at the first inspection; owner-call and wake counts
were zero. This is not a loaded orchestration trial or a fresh inference.
The running executable paths of Provider and the four MCP workers and relay
were checked through /proc. Selected generations and locally observed hashes
do not independently prove public signature/asset identity. The prior signed cutover is reported in the pinned evidence above.
Sequence 91 was qualified at its earlier cutover. On 2026-12-03 the
sequence-92 guarded activation returned `active`; the selected and running
executable digests match the signed public asset. The AppHost starts lazily
on the first operation; the final authenticated status is HTTP 200,
completion ready, host running, zero active turns. All 13 preexisting binding
rows are byte-identical, including one preexisting unresolved schema-4 row;
one isolated native Core smoke binding was added. All 18 unrelated protected
process identities, unrelated selections and Wrapper bytes were preserved
across activation. The two prior Provider process identities were replaced
by the expected new Provider generation. The supervisor staging evidence
retains its own earlier protection observations.

### `codex-ext` (`cdx`) sequence 83 (`e4fd1aae`) unified `cdx use` and live activation

- **2026-12-04 23:21 KST — Signed `codex-ext` sequence 83 published and activated.**
  [CI run 47352500282](https://github.com/humtr/codex/actions/runs/47352500282)
  passed format, `clippy -D warnings`, `umask 0022`/`0077` tests (12 unit +
  10 integration), Android NDK 16 KiB-page packaging, and signed release
  publication on `e4fd1aae` (`e4fd1aae75de84838ee36fec68c470c0e3751cef`;
  tarball SHA-256 `9b4af9d690753b6a5eccc064f4cf9f5442b4f22282bb3f9eb6a0c44290b2bea4`,
  binary SHA-256 `35a3c9dbb6414a95ed2d9d28baac3d95f50392034b24f7e8a75590b06e76a3c8`).
  `install.sh --binary "$PREFIX/bin/codex" --skip-upstream --no-setup --components codex-ext`
  verified the Ed25519 signature, recorded sequence `83`, installed
  `0.1.0-e4fd1aae` (`previous -> 0.1.0-a7306fe2`), and atomically updated
  `$PREFIX/bin/codex-ext` (`$PREFIX/bin/cdx -> codex-ext`). Post-activation
  checks confirmed matching SHA-256 on `$PREFIX/bin/codex-ext`, preserved
  Wrapper `$PREFIX/bin/codex` (`339ab995...`, `status=active`, `qualified=true`),
  `cdx --help` showing unified `cdx use`, and `cdx status --json`.

### Provider sequence 161 (`b78eaa4c`) unified project routing deadlines, presentation decoupling, and doc sync

Provider release `chatgpt-provider` sequence 161 (`b78eaa4ccea92f77f676e97e175955d9e682e1b6`,
[CI run 47303715587](https://github.com/humtr/codex/actions/runs/47303715587),
tarball SHA-256 `bfe06624e246bf8e75369037a40597ec7cf86276c7b56831c02ba9e403133a97`,
binary SHA-256 `f07eee6c76fd26c6cd0e982c3dda82c8d5acb85194376e9339505ddcdd47461e`,
`BINDING_READER_LEVEL=2`) shipped after two `gpt-6.2-sol (xhigh)` worker/auditor
rounds plus Lead final review:
- **Project routing deadline & recovery (`cdp.rs`, `driver.rs`, `page_driver.js`, `session.rs`)**:
  Unified 30s project budget across Rust monotonic CDP deadlines (with 2s reply
  headroom and first-byte `cdp_queue_timeout` / `cdp_queue_closed` vs
  `cdp_read_timeout` classification) and in-page `performance.now()` deadlines,
  released pacing reservations on abort, scoped `Retry-After` evidence per fetch,
  and persisted unresolved automatic project creation intents in `RowStore`
  (`BINDING_READER_LEVEL=2`) across restarts to prevent duplicate `POST /projects`.
- **Presentation & stream decoupling (`presentation.rs`, `presentation/render.rs`, `stream.rs`, `responses.rs`)**:
  Removed decorative badge brackets and string-equality commentary dedup (restoring
  O(1) committed source-ID lookup, `stream.rs` −35 net prod lines), unified
  spaced/compact expression parsing with bounded 1 MiB incremental charging and
  suppressed-element preservation during panic recovery, decoupled projection from
  remote binding commit, and prevented empty projected progress from interrupting
  live drafts.
- **Verification**: Offline `node --test` `131/131`, `cargo fmt`/`clippy -D warnings`,
  `cargo test` `179/179` + `exact-graph` `1/1`, host Python `8/8`, `check_doc_links`
  24 docs. Activated via guarded `runit_service.py --require-provider-reader-guard`
  on `4319` (PID `12059`), `4320` (PID `12253`), `4321` (PID `12493`). Live SSE
  (`gpt-6-2/max`): `szob` 2-turn continuation (`resp_c788baedd39f3049` 34.84s →
  `resp_e80498f46005bde1` 7.21s, HTTP 200, 0 leaks) and `janmori101` cold
  `auto_project=true` fresh turn (`resp_c434dfa4f752ac6b` 41.97s, HTTP 200, 0
  `503 cdp_timeout`, 0 leaks).

### Parallel UDS Streamable HTTP MCP (`25e85156`) + minimal `tunnel-client` `v0.0.22` (`e461c7a1`, seq 75)

Instead of patching upstream `openai/tunnel-client`'s `pkg/mcpclient` or
`pkg/dispatcher`, all four MCP workers (`crates/mcp-kit` + `termux-{shell,codex,chatgpt,orch}`)
now serve stateless parallel Streamable HTTP over private `0600` Unix domain
sockets (`--unix-socket`), consumed by upstream `tunnel-client` `v0.0.22`
(`a6b1820911559da47f763c0b5e3651eb63702288`) native `http-streamable` (`max_concurrent_requests: 10`,
`oauth_discovery: disabled`, `startup_wait_timeout: 30s`):
- **Signed releases (all Ed25519-verified against pinned key `0df170da...`)**:
  - `tunnel-client` seq 75 (`e461c7a1`, [CI 47308658305](https://github.com/humtr/codex/actions/runs/47308658305), bin SHA `ca16ad22d0854591605db04a37d5cb068863b62264fc06deac522d39f3ba0017`)
  - `termux-shell-mcp` seq 79 (`25e85156`, [CI 47309556156](https://github.com/humtr/codex/actions/runs/47309556156), bin SHA `df48d5698127fd0c335a06254ebeb36fef5955e87aae44c1ad9eaa34546f4d97`)
  - `termux-codex-mcp` seq 75 (`25e85156`, [CI 47309561990](https://github.com/humtr/codex/actions/runs/47309561990), bin SHA `0066954ee3a40b78edd73baceacf2895ddc0785276d2ff57ba9f27b84c879c7a`)
  - `termux-chatgpt-mcp` seq 72 (`25e85156`, [CI 47309567208](https://github.com/humtr/codex/actions/runs/47309567208), bin SHA `a8f4f7fbaac2dda38034a33110904a7b120f98b9a536a00b489570b824f581cc`)
  - `termux-orch` seq 113 (`25e85156`, [CI 47309573518](https://github.com/humtr/codex/actions/runs/47309573518), bin SHA `2a7b67bceaef69aa0b79db5566547c0b9c88230b1c84f88fb0d4bdecdcf119b7`)
- **Installer & supervision hardening**: `install.sh` derives `tunnel-client`
  generation version from signed `build.json` (`upstream_version`, removing the
  hardcoded `v0.0.21`), refreshes enrolled `termux-*-tunnel` services atomically
  on standalone `tunnel-client` updates via `--companion-service`, and defaults
  new tunnels to UDS `http-streamable` while retaining legacy stdio compatibility;
  `scripts/build_tunnel_client.py --check-upstream` checks upstream drift fail-closed.
- **Live Android verification (2026-12-04 18:51 KST)**:
  - All 4 direct UDS MCP services (`termux-shell-mcp` PID `8544`, `termux-codex-mcp`
    PID `8608`, `termux-chatgpt-mcp` PID `8604`, `termux-orch-mcp` PID `8724`) +
    `termux-orch-relay` (PID `8635`) running `0.1.0-25e85156` with `0600` `mcp.sock`.
  - All 4 `termux-*-tunnel` services (`shell` PID `12953`, `codex` PID `12907`,
    `chatgpt` PID `12892`, `orch` PID `12853`) atomically activated to `v0.0.22-e461c7a1`,
    logging `transport=http-streamable`, `mcp session initialized`, and returning
    `/readyz` = `ready`.
  - Live parallel overlap proof on supervised `termux-shell-mcp` (`mcp.sock`):
    `sleep 1.2` (`0.817s -> 2.185s`, `1.368s`) overlapped with concurrent fast
    command (`0.918s -> 1.071s`, **`153 ms`**, finishing **1.114 s before** the slow
    call); 10-way simultaneous `sleep 1.0` burst achieved **`peak_overlap=10`**
    (`2.281s` total wall) and 12-way saturation admitted `10` with `2` immediate
    JSON-RPC `-32001` rejections (`1.924s` wall). Live ChatGPT connector
    5/8/10/20-way tests (`55/55` `tools/call` HTTP 200 on `termux-shell-tunnel`,
    `dispatcher_worker_pool_capacity=10`, `commands_queue_capacity=20`) ran
    cleanly in waves of `5` (`5`, `5+3`, `5+5`, `5×4`), confirming local
    10-slot capacity and observing the external ChatGPT cloud connector's
    5-in-flight batch boundary. Unrelated `$PREFIX/bin/codex`, `tdev-tunnel*`,
    and all 3 Provider services remained untouched.

### Provider sequence 159 (`552c8977`) stream-lifecycle simplification and isolated do-no-harm presentation

Provider release `chatgpt-provider` sequence 159 (`552c8977544435794bbdfbbe90c09183de23e00f`,
[CI run 47280952057](https://github.com/humtr/codex/actions/runs/47280952057))
structurally simplifies turn completion/recovery and isolates presentation:
1. **Stream lifecycle (`page_driver.js`)**: Replaced brittle `PF`-remnant
   parent-edge/startup-order latches with order-preserving turn evidence and
   last-explicit-terminal resolution in `consistentCompletion` (so multi-step
   MCP turns with intermediate commentary/tool steps settle cleanly while still
   failing closed on post-terminal visible/incomplete items, contradictory
   settled+stopped terminals, unresolved non-terminal states, and identity
   violations), and allowed `originalSegment` continuation recovery on
   multi-turn chats whose transient hidden intermediate parent was pruned by
   the server (fixing `native_reconciliation_required` lockouts while keeping
   strict sibling-branch and fresh-root fencing).
2. **Render isolation & do-no-harm (`stream.rs`, `presentation.rs`, `presentation/render.rs`)**:
   Wrapped `presentation` entrypoints in `catch_unwind` panic isolation and
   prevented projected commentary prefix drift in `stream.rs` from aborting the
   SSE stream; added pure-whitespace container separator normalization
   (`render_container_children`, eliminating CommonMark 4-space code-block
   corruption on indented KPI cards while preserving literal indented/fenced
   code); expanded safe expression evaluation (`.toFixed(n)`, float
   `.toLocaleString()`, `Math.*`, template strings, binary precedence, ternary);
   and removed English bracketed placeholder leaks (`[Presentation unavailable]`,
   `[Unavailable: ...]`, `[Memory reference unavailable]`, `[icon: ...]`,
   `[visual geometry unavailable]`, `[... unavailable]`) so current and future
   display elements pass children through cleanly.

- **Offline qualification (`552c8977`)**: `node --check` and `node --test`
  (`127/127` pass); `cargo fmt -- --check` and `cargo clippy --offline --locked --all-targets -- -D warnings`
  clean; `cargo test --offline --locked` (`172/172` pass: `102` unit, `36`
  adversarial including `48/48` streaming prefix stability, `34` preflight)
  under `umask 0022`; ignored exact-graph test pass; `host/chatgpt-desktop`
  `8/8` Python tests pass; `check_doc_links.py` (24 docs) and `git diff --check`
  clean.
- **Signed artifact & guarded activation (2026-12-04 15:27 KST)**: Verified
  public archive `chatgpt-provider-aarch64-linux-android.tar.gz` SHA-256
  `18af6e8b23deef9216be4a893b60e20e5b4ef4d43f55b6d31712d9aa1c0a9323`, Ed25519
  signature against pinned pubkey `0df170dae2d7234b4425fcdddaa4bd9b6e2104794d0541955b022631b1105fca`,
  internal `SHA256SUMS`, and binary SHA-256
  `e30a311916625f8f95e4182bf9bd86f01eb485edae17c768133ae547ed88deb2`.
  Guarded `runit_service.py activate 0.1.0-552c8977 --require-provider-reader-guard`
  returned `active` with `/proc/<pid>/exe` verified on all three services:
  `chatgpt-provider` (`4319`, PID `21212`), `chatgpt-provider-szob` (`4320`,
  PID `21177`), and `chatgpt-provider-janmori101` (`4321`, PID `21144`).
  `$PREFIX/bin/codex` inode/SHA-256 preserved; `previous` points to
  `0.1.0-f985f4ea` (sequence 157).
- **Live `szob` (`127.0.0.1:4320`) `gpt-6-2 / max` 2-turn SSE smoke**:
  - Turn 1 (fresh, `gpt-6-2` / `effort="max"`, `stream: true`): `completed`,
    `resp_328c696e0d76184e`, `total_ms=23615`, `6` live deltas (`20682 ms < 23614 ms`),
    `streamed_eq_final=true`, `bracket_leaks=[]`, marker `SEQ159-OK`.
  - Turn 2 (continuation, `gpt-6-2` / `effort="max"`, `stream: true`): `completed`,
    `resp_46f006cd6d534f29`, `total_ms=5751`, `1` live delta (`3686 ms < 5751 ms`),
    `streamed_eq_final=true`, `bracket_leaks=[]`, recalled `SEQ159-OK`.
  - Post-smoke status: `authenticated`, `completion_ready=true`, `active_turn_count=0`,
    `generating=false`. Default (`4319`) and `janmori101` (`4321`) stayed untouched
    (`host_running=false`).

### Provider sequence 157 (`f985f4ea`) linear fragment fix, picker-proven efforts, and live `szob` verification

Provider release `chatgpt-provider` sequence 157 (`f985f4ead99d861322d65165a020fa4d6a11181a`,
[CI run 47260960791](https://github.com/humtr/codex/actions/runs/47260960791))
fixes two live issues observed during TUI testing on sequence 96:
1. Removed the over-strict `fragment_parent` check in `page_driver.js` that
   rejected valid linear `is_message_fragment: true` updates whose
   `merged_message_id` points to a merged container rather than the fragment's
   immediate linear parent (while preserving fail-closed `parent_edge` rejection
   on any reparenting revision).
2. Derived `supported_efforts` and `default_effort` directly from `page_driver.js`'s
   single-owner `pickerSelection` and propagated them into `catalog.rs` so
   `model-catalog.json` advertises only native picker-supported Codex reasoning
   levels and clamps unsupported defaults.

- **Offline qualification (`f985f4ea`)**: `node --check` and `node --test`
  (`137/137` pass); `cargo fmt -- --check` and `cargo clippy --offline --locked --all-targets -- -D warnings`
  clean; `cargo test --offline --locked` (`172/172` pass: `102` unit, `36`
  adversarial, `34` preflight) under `umask 0022`; ignored exact-graph test pass;
  `check_doc_links.py` (24 docs) and `git diff --check` clean.
- **Signed artifact & guarded activation (2026-12-04 12:46 KST)**: Verified
  public archive `chatgpt-provider-aarch64-linux-android.tar.gz` SHA-256
  `00342733862fcc6e0bf15fbc8197baa9e2efffeb718381b7f9579a52d54522eb`, Ed25519
  signature against pinned pubkey `0df170dae2d7234b4425fcdddaa4bd9b6e2104794d0541955b022631b1105fca`,
  internal `SHA256SUMS`, and binary SHA-256
  `aca729c49335df7962e5374b3bcc9f27cd1ab21efa68b6da062586a87d2313e3`.
  Guarded `runit_service.py activate 0.1.0-f985f4ea --require-provider-reader-guard`
  returned `active` with `/proc/<pid>/exe` verified on all three services:
  `chatgpt-provider` (`4319`, PID `26930`), `chatgpt-provider-szob` (`4320`,
  PID `26908`), and `chatgpt-provider-janmori101` (`4321`, PID `26880`).
  `$PREFIX/bin/codex` inode/SHA-256 preserved; `previous` now cleanly points
  to verified `0.1.0-f53f61a3` (sequence 96).
- **Live `szob` (`127.0.0.1:4320`) `gpt-6-2 / max` 2-turn SSE & catalog verification**:
  - Turn 1 (fresh, `gpt-6-2` / `effort="max"`, `stream: true`): `completed`,
    `resp_dd7c62f7b759d006`, `total_ms=49919` (cold AppHost start), `2` live
    deltas before completion (`46759 ms < 49919 ms`), `streamed_eq_final=true`,
    marker `SEQ157-LIVE-OK`.
  - Turn 2 (continuation via `previous_response_id`, `gpt-6-2` / `effort="max"`,
    `stream: true`): `completed`, `resp_ab343412141519d6`, `total_ms=7170`, `2`
    live deltas before completion (`5416..5534 ms < 7169 ms`),
    `streamed_eq_final=true`, recalled `SEQ157-LIVE-OK`.
  - Live refreshed `chatgpt-szob/model-catalog.json`: `gpt-6-2`, `gpt-6`, and
    `gpt-5-6` now expose exact picker-supported levels `['none', 'medium', 'high', 'max']`
    (`default=medium`, excluding unsupported `low` and `xhigh`), `gpt-6-pro` /
    `gpt-5-6-pro` expose `['medium']`, and `gpt-6-mini` / `gpt-5-6-mini` /
    `research` expose `[]` (`default=none`).
  - Post-smoke status: `authenticated`, `completion_ready=true`, `active_turn_count=0`,
    `generating=false`. Default (`4319`) and `janmori101` (`4321`) stayed untouched
    (`host_running=false`).

### Provider sequence 96 (`f53f61a3`) slimming, signed activation, and live `szob` verification

Provider release `chatgpt-provider` sequence 96 (`f53f61a3ddf0debd9a2ed7b36448581d8c812405`,
[CI run 47247652551](https://github.com/humtr/codex/actions/runs/47247652551))
ships post-sequence-93 packets `A1`–`D2` and live-wire compatibility fixes:
linear native-stream evidence replacing the `PF` shadow graph reducer
(`page_driver.js` `-161` prod LOC), source-identity progress publication,
zero-`GET /models` continuation lane reuse, serialized budgeted `/me` probes,
locked 15-row REST request matrix tests, removal of retired
`StreamEvent::ToolCall` dead code, Stage 4 frame-indentation and construct-local
malformed presentation recovery (`presentation.rs` `+305` prod LOC), and
restored `!isInput` stream gating with granular static diagnostic reason tags
(total changed Provider source vs `71cbbf65`: `+129` prod LOC, `+877` inline test LOC).

- **Offline qualification (`f53f61a3`)**: `node --check` and
  `node --test providers/chatgpt/tests/page_driver.test.mjs` (`136/136` pass);
  `cargo fmt -- --check` and `cargo clippy --offline --locked --all-targets -- -D warnings`
  clean; `cargo test --offline --locked` (`172/172` pass: `102` unit, `36`
  adversarial, `34` preflight) under `umask 0022`; ignored exact-graph HTTP-to-Page-Driver
  test pass; `host/chatgpt-desktop` `8/8` Python tests pass; redacted offline
  replay of the private 10,518-char report (`actual.txt`, 155 display tags)
  yielded `0` leaked tags, `0` `[Presentation unavailable]`, and `0` control bytes
  while leaving `literal.txt` unchanged.
- **Signed artifact & guarded activation (2026-12-04)**: Verified public archive
  `chatgpt-provider-aarch64-linux-android.tar.gz` SHA-256
  `6b9d4329a5c9d086ffa2f0d86e661250ae057e4b3d55ada37e363949b1c63a9e`, Ed25519
  signature against pinned public key SHA-256
  `0df170dae2d7234b4425fcdddaa4bd9b6e2104794d0541955b022631b1105fca`, internal
  bundle `SHA256SUMS`, and staged binary SHA-256
  `2af9dc5ab7769f17b9e7460570afc42249153b16bf09ce01fdb9b3efb87cff17`.
  Guarded `runit_service.py activate 0.1.0-f53f61a3 --require-provider-reader-guard`
  after idle busy-checks across `4319`/`4320`/`4321` returned `active` and
  verified `/proc/<pid>/exe` on all three running services:
  `chatgpt-provider` (`4319`, PID `21933`), `chatgpt-provider-szob` (`4320`,
  PID `21900`), and `chatgpt-provider-janmori101` (`4321`, PID `21867`).
  `$PREFIX/bin/codex` inode/SHA-256 and all 23 unrelated protected process
  identities `(PID, start_ticks)` were preserved identically.
- **Live sequential 2-turn SSE smoke on `szob` (`127.0.0.1:4320`)**:
  - Turn 1 (fresh, `gpt-5-6` / `reasoning.effort="medium"`, `stream: true`):
    `status=completed`, `resp_036776c4a658e950`, `total_ms=22474` (includes cold
    AppHost launch on `szob`), `5` live answer deltas (`19990 ms`..`20048 ms`
    before `completed` at `22474 ms`), streamed text matched final output (`253`
    chars) with marker `SEQ96-SMOKE-OK`.
  - Turn 2 (same-thread continuation via `previous_response_id`, `gpt-5-6` /
    `reasoning.effort="medium"`, `stream: true`): `status=completed`,
    `resp_b8f3d96affea6e71`, `total_ms=4609`, `2` live answer deltas (`3441 ms`
    before `completed` at `4609 ms`), streamed text matched final output (`68`
    chars) recalling `SEQ96-SMOKE-OK`.
  - Post-smoke `/control/status` and `/control/chats` on `szob`: `state=ok`,
    `host_running=true`, `active_turn_count=0`, `generating=false`,
    `last_model=gpt-5-6-thinking`, `last_effort=standard`, `user_turn_count=2`,
    `local_turn_error=null`. Default (`4319`) and `janmori101` (`4321`) remained
    untouched (`host_running=false`).

### Standalone MCP update

The three public releases point to `47e1597c`. The Ed25519 signatures,
archive digests, staged binary bytes and `/proc` executable paths were
checked on the device. `runit` reported all three tunnels active and ready.
Each pre-cutover check found zero active dispatcher operations and zero
queued requests. The original `e99f1fe8` generations remain installed.
The Wrapper and upstream activation file retained their inode and digest.
The Provider and Orch processes retained their identities.
[Shell CI](https://github.com/humtr/codex/actions/runs/47100951894),
[Codex CI](https://github.com/humtr/codex/actions/runs/47100952044),
[ChatGPT CI](https://github.com/humtr/codex/actions/runs/47100951652).

On Android, a 1.2-second Shell call and a short independent call were sent
to the old and new signed stdio workers. The short reply took 1.290 seconds
before the update and 0.057 seconds after it. In the installed Tunnel Client's
local control plane, the same short call took 1.298 seconds. The tunnel's
stdio forwarding admits one request lifecycle at a time. The signed Shell
worker also replayed a completed receipt after its working directory was
removed and rejected a fifth concurrent call before its effect ran.

The signed Codex worker used the installed official app-server daemon with
an isolated home and loopback Responses fixture. Two turns reused the same
thread, each requested `gpt-5.4` with `high` effort, and the duplicate call
ID did not add a third Responses request. ChatGPT's compiled stdio tests
covered two Provider routes, account-pinned pagination, original-lane receipt
repair and retention. The signed worker reached the real authenticated
Providers on 4320 (`szob`) and 4321 (`janmori101`) with disposable routing
configuration. The deployed connector enables the existing linked
`janmori101` profile on 4321. Its default route on 4319 reported
`login_required`. The `szob` route is outside the deployed connector's
profile allowlist. Profile selection currently uses the explicit argument
or the default route.

The `janmori101` AppHost refreshed the existing three connector links and
probed `tools/list` through the native ChatGPT connector runtime. The saved
schemas matched the live catalogs of 1 Shell, 5 Codex and 6 ChatGPT tools.
The ChatGPT catalog exposed `profile` and `expected_account_id` on the
applicable tools. This check covered schema delivery through the connector.

### Historical companion executable SHA-256 (Provider sequence 159 snapshot)

| Component | SHA-256 |
| --- | --- |
| Provider (selected/running, sequence 159) | `e30a311916625f8f95e4182bf9bd86f01eb485edae17c768133ae547ed88deb2` |
| Provider (`previous`, sequence 157) | `aca729c49335df7962e5374b3bcc9f27cd1ab21efa68b6da062586a87d2313e3` |
| Provider (retained, sequence 96) | `2af9dc5ab7769f17b9e7460570afc42249153b16bf09ce01fdb9b3efb87cff17` |
| Provider (retained, sequence 93) | `a72bd2c1584367bbe7dcfe96a8a696c7ed13fd9644758ffcfa618ee52eaa1b6f` |
| Provider (retained, sequence 91; lower reader forbidden) | `bd425703a8a0aece5ec1447e4ad6b0c0510b594cb6fbf4d6bc8d6e43eb801869` |
| Installed supervisor (tunnel sequence 25) | `3857e11cb82ffd4afad2a825448136d5eb24f7aa5930b8de43340ff00f777bdb` |
| Shell | `3ee3a0fcd4556531e872cbbcd8f6d769d2113e6636e64014b04ecc88412a3d50` |
| Codex MCP | `a44d30ea36172f27e6db301479bba2cfada2dd113434e5979df9431102d476f1` |
| ChatGPT MCP | `078cce7c6a11fb74bacd3790403f1d168b3f4e3bce831729abc7aa39e91da34a` |
| Orch | `045298cbe27e990c1cf57648673e4b94abb329388506ada417ec9049553cfdcd` |
| cdx | `b58e3df7df10f73175bc454643f45313d56f0bc58809029dfb2c0f0eb9bb301c` |
| Tunnel | `56f17874180976c9beaa25490b33a20966d994fb03aee62e91641d871be52ded` |

### Unverified / Remaining Boundaries

See [ROADMAP](docs/ROADMAP.md). Previous authenticated, physical, synthetic,
CI and activation evidence retains its original subject. The historical
sequence-96 two-turn SSE smoke on `szob` and subsequent live166 official
CLI/TUI on `janmori101` qualify only their tested boundaries. Remaining
work includes O2 continuation of O1 missing-output diagnosis, cold/warm latency and
Native REST counts, broader real entrypoint/model-effort/presentation and
recovery checks, actual destination-account continuation, compatible
rollback/return for the relevant signed generation, physical pixels,
clipboard and external pairing. Orch Slice7 authenticated E2E remains
excluded; loaded orchestration is not qualified by these tests.
Lower-reader rollback remains forbidden. No legacy behavior is restored
merely to satisfy an old gate.

## Recent Verified Evidence (Newest-First)

- **2026-12-05 — Isolated Provider lifecycle candidate based on `e059125c`.**
  The installed Codex CLI 0.172.0 loopback fixture received the final answer
  and preserved public progress across an 18-second upstream gap with a
  15-second client idle limit. Synthetic Page Driver fixtures proved normal
  completion and scoped stop after a missing callback, including proof after
  EOF with a native reply still pending. A fresh chat's first identity
  reached the original waiter before it returned unresolved. Ordinary lane
  lookup stayed read-free. The live incident's remote outcome remains unresolved.

- **2026-12-03 18:25 KST — Provider sequence 93 published and activated.**
  The W11/D10 integration plus the Native input-boundary corrections settled
  real direct and official Core turns with exactly one remote user message.
  The device verified the public signature and archive, staged the immutable
  generation, then used the installed supervisor's reader and idle guards
  to replace all three processes. Both authenticated profiles returned exact
  live replies from the signed binary. All 13 existing binding rows and the
  profile configurations matched the pre-cutover hashes. Final checks found
  zero active turns and zero pending bindings on each port. The default
  profile still requires first login. Two concurrent cold starts returned
  a supervisor 503 and recovered when started sequentially. The previous
  signed sequence 92 remains available.
  [Release workflow](https://github.com/humtr/codex/actions/runs/47074751391)

- **2026-12-03 — Signed codex-ext sequence 28 published and activated.**
  The [release workflow](https://github.com/humtr/codex/actions/runs/47071784561)
  published `a7306fe2`. The device verified the signed archive and installed
  `cdx -> codex-ext`. The installed launcher and official Core loaded the
  intended configuration for `default` (4319), `janmori101` (4321), and
  `szob` (4320) in read-only prompt-input checks. The previous signed
  generation and the temporary local build were retained.

- **2026-12-03 — W11 and D10 integrated in an isolated Provider candidate.**
  The candidate based on `77498e4b` combines scoped account/model admission
  with original-turn delivery and recovery. Local checks passed 107 maintained
  and 109 W11 Node cases, 327 accepted D10 cases and 123 Rust cases under each
  respective tested umask, plus HTTP–Page Driver and official Core loopback.
  Two historical V5 failures reproduced identically on D10 and the combined
  candidate. The live selection at this checkpoint was sequence 92.

- **2026-12-03 06:59 KST — Provider sequence 92 activated and verified.**
  The previously signed and staged exact subject `cd3cb1e6` was activated
  through the installed sequence-25 supervisor with the reader guard and a
  fresh busy check. The previous blanket pending-row criterion was narrowed
  to preserve the one exact, byte-identical schema-4 unresolved row dating
  from before qualification: no admitted flag, chat or Core thread binding,
  local-only original lane observation `not_found`, zero active turns and
  no other pending rows. It was not cleared, replayed or settled. The
  protected state was unchanged at cutover. The selected and actual running
  `/proc/<pid>/exe` SHA-256 match the signed sequence-92 binary
  `874c538c40afdd6018b8c0bd6c48d4b2db64658343433def25c0d8114d44180e`.
  The post-restart AppHost was initially stopped (normal lazy startup).
  The older isolated test project returned HTTP 403 and its chat HTTP 404
  in the live account; no send was attempted there. In a new synthetic
  project the actual signed binary passed Control status/read/send, exact
  new and resumed replies, two distinct remote user inputs each exactly
  once, unchanged account/chat/project, and explicit `gpt-6-2-thinking` /
  `max`. A separate isolated `CODEX_HOME` and native official CLI produced
  the exact marker, exit 0, one exact remote user input and a settled new
  Core binding in that project. All 13 preexisting rows and 18 unrelated
  process identities remained unchanged, one synthetic binding was added,
  and final health/auth/completion/idle status passed. The existing
  signed reader fence qualification applies; no incompatible live rollback
  was attempted. Four byte-identical tunnel runners remain at their previous
  paths. Decision `QUALIFIED_AND_ACTIVATED` and sealed evidence:
  `~/.local/state/codex/verification/provider-activation-cd3cb1e6-20261203/`
  (`activation-decision.json`, `ACTIVATION-SHA256SUMS`).

- **2026-12-03 — Provider first reader-level transition, published and staged.**
  Exact accepted subject `cd3cb1e6b16242eddbb000c394b5a0820602379b`, tree
  `08c63929112a7b9615911f64ba3fcac8ac3a57a9`; main fast-forwarded to this
  subject without code changes. The existing source and authenticated Core,
  AppHost, compaction, direct Control/MCP and original-operation recovery
  evidence is retained in
  `~/.local/state/codex/verification/provider-qual-cd3cb1e6-20261202/`.
  The prior BLOCKED release-precondition decision was preserved. The user
  accepted the functionality and source and explicitly waived only the
  compatible-fallback prerequisite for this first transition. Standalone
  mcp-kit lint, cross-Provider receipt sharing, Orch external-Core cold
  recovery and later progress/presentation qualification remain deferred.

  The [tunnel supervisor release CI](https://github.com/humtr/codex/actions/runs/46975980994)
  published sequence 25 for the same source. The signed public archive SHA-256
  is `7f879e4db87119b1949902e302208a962f27d3dcdd8bb06cd283c86e1727bd76`.
  The installed supervisor matches the source and signed bundle byte for
  byte. The tunnel executable digest is unchanged; the four MCP tunnels
  were not restarted and report `pending_activation` because the selected
  runner path differs from the running path. Their component selections
  and processes are unchanged. The official installer used a copy of the
  same Wrapper bytes with `--skip-upstream --no-services --no-setup`.

  The [Provider release CI](https://github.com/humtr/codex/actions/runs/46976877524)
  passed format, clippy, tests, Android packaging and signed publication.
  Public sequence 92 archive SHA-256
  `e73b5b6dd297df67c849e9c79bf51aa602bd44982991213303f89bc72593fa57`
  and binary SHA-256
  `874c538c40afdd6018b8c0bd6c48d4b2db64658343433def25c0d8114d44180e`
  match the earlier [qualification CI](https://github.com/humtr/codex/actions/runs/46921596550)
  archive and binary exactly; local authenticated debug builds have distinct
  digests and retain their own evidence. Public tag, signed source, sequence,
  component, archive/internal checksums and Android 24/AArch64/16 KiB ELF
  execution were independently read back. The official installer staged
  sequence 92 without changing the live Provider selection. The installed
  signed supervisor accepted 0-to-1 selection and refused both 1-to-0
  rollback and named activation in a disposable fixture containing copies
  of the actual official signed generations and a synthetic pending row;
  links and row digest were preserved on refusals. No live downgrade was
  attempted.

  At the staging observation activation was pending idle (one active turn
  and one pending binding). The later independent maintenance activation
  and exact post-activation smoke are recorded above. The forward-only policy
  retains protected state and level-1 selection after readiness failure;
  recovery is via a properly signed same/higher reader. No compatible
  fallback is claimed. Original decision, release, staging, protection and
  fence evidence:
  `~/.local/state/codex/verification/provider-forward-cd3cb1e6-20261203/`.

- **2026-12-02 — P1-3 original-lane receipt recovery candidate.**
  Based on `4e822298094d1711dab6e046be9fafd8ed86e714`. The compiled MCP
  stdio counterexample reproduced foreign settlement after a lost send;
  the repaired binary retains the started receipt until the same lane
  supplies local admission evidence, then settles and replays the original
  result without a second send. The real Control HTTP router and Page
  Driver passed a joined synthetic-graph fixture: contradictory cold
  Control anchors cause no backend read; the original anchor recovers
  with the existing reads and no send. Core/compaction identity paths,
  original-segment recovery, and rollback protection remain unchanged.
  Fresh local verification and inherited authenticated evidence are
  distinguished in
  `~/.local/state/codex/verification/provider-p1-3-20261202/review.md`.
  At this historical checkpoint independent review, fresh authenticated
  qualification, publication and activation remained pending; see the
  subsequent 2026-12-03 entry for the accepted and staged subject.

- **2026-12-02 — Repaired Provider lifecycle integration candidate.**
  The authenticated Android Provider build SHA-256 is
  `6d18721deb84f515454bc85f32c789c6f5123dbc2bc4107b216c02b9d20f889b`.
  Official Core 0.172.0 sent only the saved compacted summary after a lost
  hook reply. A separate authenticated run killed the original Provider
  after observed admission while the operation remained in progress. A
  new process reopened the same store, reconciled the exact original lane
  from the remote graph, and observed one user message in the destination.
  Direct MCP `observe(call_id)` persisted the original result, which
  replayed on an identical call. Authenticated Orch recovered the original
  Lead rollover after a lost reply, with one native send and one remote
  user message. In a signed disposable generation fixture the supervisor
  refused the exact release 91 binary for both rollback and direct
  activation and preserved the captured admitted row and generation links.
  The live release remains selected. Independent acceptance and signed
  publication are pending. Evidence is in
  `~/.local/state/codex/verification/common-lifecycle-repair.0uueE6Wq/review.md`.

- **2026-12-02 — First unpublished Provider lifecycle integration candidate.**
  Built from the maintained `df1f2c19` baseline in a separate worktree.
  The tested Android Provider SHA-256 is
  `3e9f15f5189afe847e5e14b72df640be5c319c9ac0c1e275bcaa4240b8f6af02`.
  Official Core 0.172.0 and an authenticated disposable AppHost exercised
  manual compaction, loss of the hook reply after admission, and terminal
  settlement before a retry. The new chat held the exact saved summary,
  the previous chat gained zero turns, and the next turn retained the Core
  UUID, account, and project. A cold Provider recovered a copy of the actual
  admitted row from the selected remote graph with zero sends and no new
  summary request. Real CLI SIGINT, app-server interruption, TUI Escape,
  same-daemon resume, and direct ChatGPT MCP send and reconciliation also
  passed. The exact two-hour boundary was tested using a virtual clock
  and the production Responses/CDP path. The independent reviewer found
  that release 91 read the failed-handoff fixture as settled, despite
  emitting no new send. The exact subject and first evidence
  are in
  `~/.local/state/codex/verification/common-lifecycle-20261202.ABLoZ2PE/review.md`.

- **2026-12-02 — Signed Provider manual compaction deployment.** The
  release backports the Core handoff onto the production Provider contract,
  preserving the existing MCP and Orch interfaces. The
  [release run](https://github.com/humtr/codex/actions/runs/46849597635)
  passed tests, Android packaging, and signed publication. The device
  verified the signature and asset bytes, then matched the running image
  to sequence 91. The existing `szob` daemon runs the independent
  `gpt-6.2-sol` summary at low effort. The official TUI persisted trust
  for the generated manual `PostCompact` hook in the named profile.
  On the live signed binary the original chat gained zero messages,
  the new chat's first user message exactly matched the saved summary,
  replay left one message, and the same Core thread's next prompt
  reached that chat. Forced reply loss passed on the isolated release
  source build. Previous and new installed binaries opened copied
  handoff rows in both directions. All preexisting live binding bytes,
  including one unresolved unobservable lane, were preserved.
  The existing ChatGPT MCP status and all enrolled tunnel/relay
  readiness probes passed. Evidence is in
  `~/.local/state/codex/verification/core-compaction-release-device.SrH3wqWK/`.

- **2026-12-02 — Stage 1 design qualification (no product change).**
  Inspected maintained source `03dcb58f` and installed AppHost completion
  resources. Native `done`/`eof`/`aborted` are distinct; the current
  Page Driver treats all three and an unknown reason as settled (six-case
  probe, including the four reason inputs). Re-ran the earlier five-case
  lifecycle reproduction harness. The existing synthetic admission fixture
  chat read returned a user-ID-shaped account rather than its stored account
  UUID and did not resolve the bound Core ID; exact local-lane result
  omitted account/head. Head/project and known test marker still matched.
  Actual installed native HTTP helper isolated with a mock fetch:
  first-dispatch gate accept/reject/abort produced 1/0/0 fetch invocations;
  original source awaits the gate before fetch and rechecks abort/identity.
  Native initial retry path is disabled with the hook; native resume is
  separately owned. An isolated existing Rust CDP pipe test routed a lane
  event and second same-session evaluation before the first reply.
  [Stage 1 implementation work order](docs/ROADMAP.md#1-remote-turn-lifecycle-and-original-effect-recovery-highest-design-fixed)
  records the single outcome, narrow admission gate, exact graph
  recovery, delivery and direct consumer design. No authenticated
  gate/stop/restart or daemon acceptance is claimed. Private evidence:
  `~/.local/state/codex/verification/provider-structure-stage1-20261202/`
  (resource hashes, summary, exact-source helper and synthetic fixtures,
  logs, SHA256SUMS); manifest verified. Prior stage-0 evidence is unchanged.


- **2026-12-02 — Provider simplification stage 0 (contract and baseline).**
  New implementation requirements are recorded in AGENTS, SPEC and the
  affected annexes; stage 1 is next. No product source or service change.
  Rechecked both running Provider executable instances against sequence 90
  SHA-256 `ad9179305d067e30ca0ebfac59e18e60d8203c679843b4f333c40de55b42922a`.
  Current tracked Provider source: 19 files / 18,076 lines including inline
  tests (pre-refactor `97831be2`: 19 / 15,989; abandoned `e473e117`:
  36 / 40,647). Official 0.172.0 no-daemon synthetic SSE consumer probes:
  TUI Escape, disposable peer exit and exec SIGINT closed the stream in
  0.228/0.268/0.170 s respectively; no separate cancellation POST observed.
  This establishes the observed wire ambiguity, not live remote stop proof
  or every daemon path. Adopted scoped peer-closure stop-request convention
  while keeping transport failure and confirmed remote outcome distinct.
  Earlier audits retain their separate boundaries: actual duplicate-final
  and unconverted 10,518-character transcript; synthetic parser/progress
  and lifecycle counterexamples; native progress-first and same-item
  consolidation fixtures; independent official Linux AppHost screen
  observation with six sequential Shell receipts, two interim reports,
  510 changed frames and one remote user turn. UI grouping is not
  settlement. Android's exact label, internal server agent topology,
  tunnel parallel admission, authenticated terminal callback semantics and
  full Provider integration/recovery remain unqualified.
  Private evidence: `~/.local/state/codex/verification/provider-structure-20261202/`
  (`baseline.json`, `measure_source.py`, `SHA256SUMS`, retained audit
  fixtures, logs and representative synthetic UI captures). The evidence
  manifest was read back and hash-verified; private conversation material
  is not committed to Git.



- **2026-12-02 — Fresh-session project admission repair.** User reported
  HTTP 503 `project_lookup_unavailable` before generation. The original
  driver error was discarded by the old resolver, so its exact cause
  cannot be reconstructed. The live driver had three read admission
  rejections. Source and regression tests reproduced a full read-refill
  shortage (2000 ms refill but only 1500 ms pacing) and an incorrect
  pagination field (`cursor` rather than `next_cursor`). Source
  `b0080575` permits a full read refill without raising the rate budget,
  validates complete project pagination before selection/creation, and
  propagates the driver error class and Retry-After. Rust tests: 108
  passed under each umask; JS: 28; native CLI fixture passed.
  [Signed CI run 46733396215](https://github.com/humtr/codex/actions/runs/46733396215)
  passed all three jobs; release sequence 90 and running binary digest
  matched. After idle activation and AppHost restart, a fresh isolated
  official Codex 0.172.0 CLI session in the real `~/prj/codex` cwd
  completed its exact-token request and bound to the existing lowercase
  `codex` project without an explicit project override. Observed 10 paced
  reads, zero read/send rejections; total CLI time 42.403 s. All
  preexisting bindings, unrelated processes, Wrapper bytes and upstream
  selection were preserved. One synthetic test binding was added.
  Evidence: `~/.local/state/codex/verification/project-admission-20261202/`.
  Genuine rate-limit/outage failures remain explicit; no unprojected
  fallback, additional cache or actual rollback switch was introduced.

- **2026-12-02 — Signed Provider presentation/streaming deployment and live acceptance.**
  Ordinary visible answers now stream projected extending prefixes. Remote
  rewrites preserve the already published transcript and append a correction;
  late progress is settled before the authoritative final item. The existing
  renderer supports bounded literal-array loops and grouped safe integers.
  Local Provider tests: 108 passed under each of umasks 022 and 077 (one
  explicitly ignored native fixture run separately); Node page-driver:
  27 passed; AppHost Python: 8 passed; formatting, strict locked offline
  clippy, doc links/anchors (24 documents) and doc-checker tests (6) passed.
  Additional counterexamples found that late progress was buffered and a
  16,952-byte static iteration expanded to 4,194,304 bytes. Live progress
  now interrupts the provisional answer immediately, and shared evaluated
  local payloads have a bounded cloning budget (the same input projects to
  1,049,184 bytes including explicit fallbacks). The interrupted answer
  remains buffered until final settlement to avoid duplicate prefixes. The isolated official
  installed Codex CLI with a mock Provider driver verified provisional
  output, late commentary, final item, exact `-o` output and session log.
  An earlier version failed the native `-o` assertion when progress followed
  the answer; final-item ordering was repaired and the fixture rerun.
  [CI run 46690898414](https://github.com/humtr/codex/actions/runs/46690898414)
  passed checks, Android packaging, and signed publication of the stable
  [Provider release](https://github.com/humtr/codex/releases/tag/chatgpt-provider),
  sequence 89, at exact source `87a4dac8`. The Ed25519 manifest and public
  archive digest `f0f18e79b19920376f7aeb9032e851aae227748951c40aa271a43f0eb4246559`
  were independently read back; installed and running binary hashes agree.
  The installer required a Wrapper reinstall: signed sequence 161 was used
  with identical bytes because the default Wrapper tag had sequence 160,
  below the installed floor. Wrapper bytes, floor, upstream activation,
  other service generations and process identities were preserved. Provider
  only was activated with idle admission and its previous generation retained.
  AppHost restarted once; an immediate status request timed out during cold
  start, then authenticated completion readiness was confirmed.
  The authenticated official Codex 0.172.0 `-p chatgpt` test requested
  `gpt-6-2-thinking` / `max` (request evidence, not independent engine proof).
  A long answer delivered 94 final-answer deltas over 33.429 s (10,822 B),
  with exact `-o` and final text agreement. Readback of the synthetic remote
  chat confirmed original display markup and code literals; local projection
  converted the former and preserved the latter. A same-UUID TUI resume
  delivered 24 deltas over 9.060 s (3,257 B), recalled the prior token, kept
  the same remote chat and advanced its head. Actual tmux terminal captures
  show the computed value during streaming and the table/end marker at
  settlement. The original controller failed by requiring both ends of a
  long answer in a 34-row viewport; distinct captures and full SSE frames
  reconciled that assertion without resending a turn. The typed `/exit`
  required a separate Enter; natural exit was observed. Four preexisting
  binding rows remained byte-identical; one synthetic test row was added,
  with no unresolved binding or active generation. Physical pixels and
  clipboard were not tested; actual rollback was not exercised.
  Private local evidence: `~/.local/state/codex/verification/presentation-20261202-87a4dac8/`,
  especially `signed-readback.json`, `activate.json`, `final.json` and
  `live-acceptance-reconciled.json`. The original failed controller receipt
  is retained alongside the reconciled acceptance.

- **2026-12-02 — Canonical checkout relocation.** Fourteen earlier project
  directories relocated to `~/prj/legacy/codex-20261202/`. Seven Git
  working-tree status/diff digests matched before/after; linked worktrees
  repaired. External managed worktree directories and running processes
  remained in place; existing cwd references to the old checkout follow its
  archive inode. Start new work from the canonical checkout, not those
  historical sessions. No runtime service, profile selection, or binaries
  were changed. The separate codex-skills project is unaffected.
- **2026-12-01 — Lightweight refactoring.** The prior record reports real
  authenticated AppHost/official CLI bidirectional continuity (Path A and B),
  same-UUID reentry and conflict rejection, plus local test suites and
  synchronized signed cutover. These are earlier receipts, not tests
  reexecuted during this documentation update. The exact detailed record is
  [preserved in Git](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/CURRENT.md).
- **2026-11-28 and earlier:** [Stage 2 milestones](docs/history/STAGE2_MILESTONES.md),
  [Stage 1 milestones](docs/history/STAGE1_MILESTONES.md),
  [post-deploy audit](docs/history/PRODUCT_POST_DEPLOY_AUDIT_20261124.md),
  [AppHost shutdown audit](docs/history/APPHOST_SHUTDOWN_AUDIT_20261123.md).
  Earlier active version statements apply only to their dated observations.
