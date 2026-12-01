# Current Operating State and Verified Evidence

Dated observations, not normative requirements. [SPEC](SPEC.md) and the
[annexes](docs/INDEX.md#normative-annexes) own requirements;
[ARCHITECTURE](docs/ARCHITECTURE.md) maps source and [ROADMAP](docs/ROADMAP.md)
owns outstanding checks. Prior full evidence is retained at
[e99f1fe8:CURRENT.md](https://github.com/humtr/codex/blob/e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2/CURRENT.md), including the 2026-12-01
lightweight refactoring and earlier signed deployments.

## Current Live Operating Snapshot

**Observed 2026-12-02 KST, read-only inspection.** The clean production source
baseline is `e99f1fe825e2f8395c02e50a7dba3bc60a9d91b2`; remote `main` was
observed at the same commit before this documentation refresh. The local
canonical checkout is `~/prj/codex`, an independent clone. This document
change is not a new binary release.

| Component | Selected / running observation | Installed sequence |
| --- | --- | ---: |
| Standalone Wrapper | `$PREFIX/bin/codex`, SHA-256 `339ab995b4195b96b79213fd1655483bd77254a27906df8999822a558fe7ba0a` | 161 (local receipt) |
| Official Codex | `0.172.0-faf17b`; status reports retained previous `0.171.0-d8c43b-2` | upstream |
| ChatGPT Provider | `0.1.0-e99f1fe8` selected/running; previous `2ffd11a6` | 88 |
| codex-ext / cdx | `0.1.0-e99f1fe8` selected; previous `97dbb049` | 27 |
| TermuxShell MCP | `0.1.0-e99f1fe8` selected/running; previous `97dbb049` | 20 |
| TermuxCodex MCP | `0.1.0-e99f1fe8` selected/running; previous `97dbb049` | 15 |
| TermuxChatGPT MCP | `0.1.0-e99f1fe8` selected/running; previous `97dbb049` | 12 |
| TermuxOrch relay and MCP | Both `0.1.0-e99f1fe8` selected/running; previous `97dbb049` | 55 |
| Tunnel Client | `v0.0.21-f0d0776d` selected/running; previous `47844f60` | 24 |
| ChatGPT AppHost | `26.1120.50957` selected; Electron processes observed | upstream package |

Live checks: `codex doctor --json` healthy; `codex wrapper status --verify
--json` active/qualified; all four MCP tunnel readiness and Orch relay
readiness HTTP 200. Authenticated Provider status HTTP 200, authenticated,
host running and completion ready. Relay health OK, 2143 ticks, no rate-limit
hits or last-tick errors at the first inspection; owner-call and wake counts
were zero. This is not a loaded orchestration trial or a fresh inference.
The running executable paths of Provider and the four MCP workers and relay
were checked through /proc. Selected generations and locally observed hashes
do not independently prove public signature/asset identity. The prior signed
cutover is reported in the pinned evidence above; no new publication or
activation was performed in this refresh.

### Selected companion executable SHA-256 (read-only observation)

| Component | SHA-256 |
| --- | --- |
| Provider | `e764f2bec4ff79aad18a4b8044675dc62522b90c732fc5a8bd9a4c92ba004cda` |
| Shell | `cb695d8681987cae98829b9a299c33f704da60e66c3f23a0b36e78c0c82d8f06` |
| Codex MCP | `421df5f6d637d091810efc8970f5d21ded8a3d866c82a83fd2ebc695736297fd` |
| ChatGPT MCP | `b1c991f694626800e1eb745f064f34aa1baf321a13763ad1ec0ef3bdbae0ae6c` |
| Orch | `045298cbe27e990c1cf57648673e4b94abb329388506ada417ec9049553cfdcd` |
| cdx | `0a8a99acce8f1137551a64c63330a279444ad430cf6e05fd8601fd13c75ff809` |
| Tunnel | `56f17874180976c9beaa25490b33a20966d994fb03aee62e91641d871be52ded` |

### Unverified / Remaining Boundaries

See [ROADMAP](docs/ROADMAP.md). Previous authenticated, physical, synthetic,
CI and activation evidence retains its original subject. In particular
current long-running Answer streaming and presentation changes are not yet
qualified, current all-entrypoint model/effort and multi-role orchestration
are not fully proven, and rollback compatibility must be tested against
the exact selected state. No legacy behavior is restored merely to satisfy an
old gate.

## Recent Verified Evidence (Newest-First)

- **2026-12-02 — Isolated presentation/streaming candidate (not activated).**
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
  Authenticated AppHost generation, physical TUI rendering, signed
  publication and live activation are unverified for this candidate.
  The operating snapshot above remains unchanged.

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
