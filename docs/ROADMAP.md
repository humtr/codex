# Roadmap: Remaining work and verification

This is the open implementation and verification backlog, not the active
contract or a deployment instruction. See [SPEC](../SPEC.md),
[ARCHITECTURE](ARCHITECTURE.md), [CURRENT](../CURRENT.md), and [INDEX](INDEX.md).
The complete earlier Stage 1/2 plans, detailed historical qualification
matrices, and retired Native-return work order are preserved at
[e99f1fe8:ROADMAP.md](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md). Do not revive retired routes,
duplicate controllers, or migrate historical experimental state solely to pass
superseded tests.

## 1. Current development priority

1. **Presentation follow-up.** Ordinary Answer streaming and static
   projection are deployed and live-qualified for the cases in CURRENT.
   Verify remaining rendering and recovery boundaries without conflating
   remote settlement and local output.
   Preserve information, ordinary Markdown, code, literal examples, source
   links and numbers; handle unsupported display constructs explicitly and
   do not execute model script. Preserve exact structured/utility/compaction
   paths. A local projection difference must not imply remote failure or
   redispatch. See [presentation follow-up](#11-deferred-codex-presentation-improvements).
2. **Provider continuity and actual-client acceptance.** Verify exact current
   candidate in official CLI/TUI/app-server, multiple ordinary turns, both
   entry directions, long output, real MCP calls, compaction, concurrent
   independent lanes, disconnect and original-effect recovery. Include
   local-output failure after remote settlement and pending-send fencing.
   Investigate whether corrupt rows can be isolated further without allowing
   conflicting bindings; do not weaken uniqueness or invent legacy migration.
3. **Selection intent.** Verify explicit model and reasoning effort, existing
   session selection, latest eligible reasoning model when genuinely omitted,
   and preservation through direct/control/Responses/daemon/delegated paths.
   Requested slug is not actual picker/engine proof. Resolve through the
   existing owner, not a parallel selection ledger.
4. **Orchestration.** Verify actual connector entry, attachment, Wait-Set,
   automatic wake/continuation, typed settlement, bounded parallel roles,
   service restart and owner reconciliation with no repeated effect. Older
   continuity repairs are not proof of equivalent current behavior.
5. **Release and operations.** Source/test/CI, isolated authenticated
   acceptance, exact signed publication, safe activation and rollback are
   distinct boundaries. No automatic deployment follows this backlog.
   A read-only monitor can compose existing status interfaces later without
   gaining execution or state ownership.

## 3. Phase 2.6 — Read-only Upstream Discovery and Qualification

The manual 0.171.0 canary and Termux qualification were historical successful
checks. Keep upstream discovery read-only and independent of normal launch;
the restricted physical-device promotion gate is deferred. Preserve official
archive/digest, actual adaptation, 16 KiB ELF and no-user-state mutation gates.
[Earlier plan](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#3-phase-26--read-only-upstream-discovery-and-qualification).

## 7. Follow-Up Verification: Session Handoff and `session_index.jsonl`

Historical authenticated RPC handoff preserved the UUID and unrelated source
turn; launcher handoff passed for idle source and rejects busy source.
Concurrent launcher handoff remains open. Verify writer release rather than
unsubscribe ACK, context, unaffected other source thread, and all four
thread-list/read/TUI/exec-resume lookup boundaries after rename/delete.
Do not override upstream account policy or regenerate session indexes from
guessed metadata. [Detailed historical criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#7-follow-up-verification-session-handoff-and-session_indexjsonl).

## 8. Remaining operational and physical verification

- Actual TUI screen/transcript, native clipboard and natural interactive exit
  on the current candidate. Earlier Termux /copy proof retains its scope.
- External Remote Control client pairing.
- Restricted physical-device promotion gate, actual 16 KiB kernel execution,
  physical power loss (prior Termux force-stop recovery is not power loss).
- AppHost shutdown/descendant reaping on other Android devices.
- Exact signed asset readback, idle activation and compatible rollback on
  disposable state before any authorized live switch. Previous-generation
  links alone are not rollback proof.

### Slice 7 long-term authenticated checks

Natural-language delegation with trusted caller-chat attribution; ordinary
Codex ChatGPT tool selection across models; intermittent pinned account
unavailable; public reasoning-summary and summary-only turns; repeated
input-too-large handling and bounded fresh-chat handoff; same-ledger
MCP/relay upgrade and restart without repeated effects. Preserve original
uncertain outcomes; no requirement to implement compatibility with retired
experimental layouts. See [historical test criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#slice-7-long-term-authenticated-checks).

## 10. ChatGPT Provider native tool return and structured context

The historical Native-return/local-function route is retired. Active
MCP Single-Turn remains the owner path. Keep the applicable approval boundary,
actual tool-effect/receipt, account/project, input-prefix, compaction and
parallel-lane tests. Do not reimplement retired execution paths or claim old
Native-only thresholds prove the active MCP path.
[Historical plan](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#10-chatgpt-provider-native-tool-return-and-structured-context).

## 11. Deferred Codex presentation improvements

Phase 1 was previously implemented and qualified at its specific subject.
The 2026-12-02 user observed remaining unconverted rendering and requested
real-time Answer streaming. Provider `87a4dac8` (signed sequence 89) restores streaming of visible
answer snapshots, immutable local corrections, immediate late progress with
final-item ordering, and bounded static literal iteration and integer grouping.
Authenticated AppHost/official CLI long output and same-session TUI resume
passed, including real terminal captures; see [CURRENT](../CURRENT.md).
Physical device display/clipboard and additional recovery cases remain open. Preserve single adapter ownership
(Page Driver -> LaneMailbox -> TurnAssembly -> ResponsesEncoder), static
GFM projection and literal/code preservation. Investigate actual stream
snapshots, revisions and channel transitions; do not treat a display mismatch
as a remote execution failure. Test append, rewrite, removal, reclassification,
multi-part answers, malformed markup, disconnect, exact structured output,
SSE/JSON settlement and resume using the committed local transcript.
Physical device display/clipboard and additional authenticated client
entrypoints remain separate gates. An optional browser viewer or richer external UI is deferred,
not a prerequisite or authorization to add a second renderer/executor.
[Historical Phase 1/2 criteria](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#11-deferred-codex-presentation-improvements).

## 12. Codex oai-mem-citation leak and cross-entrypoint memory boundary

The historical profile mitigation disabled upstream memory injection for
ChatGPT-backed sessions. Retain the single-memory-authority principle;
verify actual current profile before claiming mitigation is still active.
If a raw citation is reproduced, fix the owner boundary rather than adding
scattered content filters. No runtime profile change is authorized here.
[Historical diagnosis and mitigation](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/docs/ROADMAP.md#12-codex-oai-mem-citation-leak-and-cross-entrypoint-memory-boundary).
