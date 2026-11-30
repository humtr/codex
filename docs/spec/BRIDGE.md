# Independent Provider and MCP connector boundaries

**Status:** Normative annex of [SPEC.md](../../SPEC.md).
This annex owns the shared transport, annotation and isolation contracts.
The Provider and each independent connector retain their distinct
responsibilities; the orchestration runtime uses their owner interfaces. Detailed
per-component contracts live in their dedicated annexes:

- [CHATGPT_PROVIDER.md](CHATGPT_PROVIDER.md) — `host/chatgpt-desktop` immutable
  rootfs generations & slim `chatgpt-provider` (`/v1/responses` + `/control/*`)
- [MCP_SHELL.md](MCP_SHELL.md) — `@TermuxShell` (`termux-shell-mcp`) independent
  host shell recovery plane
- [MCP_CODEX.md](MCP_CODEX.md) — `@TermuxCodex` (`termux-codex-mcp`) stateless
  5-tool bridge over official `codex app-server daemon`
- [MCP_CHATGPT.md](MCP_CHATGPT.md) — `@TermuxChatGPT` (`termux-chatgpt-mcp`)
  stateless 6-tool bridge over `chatgpt-provider` `/control/*`
- [SUPERVISION.md](SUPERVISION.md) — opt-in `runit` 3-state generation
  supervision and `tunnel-client` transport
- [ORCHESTRATION.md](ORCHESTRATION.md) — optional Stage 2 Slice 7 durable
  multi-role orchestration (`@TermuxOrch` / `mcp/termux-orch`), strictly
  layered *above* the three stateless MCP bridges without modifying their
  stateless contracts

For active implementation ownership consult [docs/ARCHITECTURE.md](../ARCHITECTURE.md);
for verified device/CI receipts consult [CURRENT.md](../../CURRENT.md); for
retired pre-rewrite (`0.167.x`) history consult
[docs/history/LEGACY_RUST_CORE.md](../history/LEGACY_RUST_CORE.md).

---

## 1. Non-Negotiable Decoupling & Single-Owner Invariants

1. **Zero Wrapper coupling:** `$PREFIX/bin/codex` (`crates/wrapper`) has zero
   compile-time or runtime dependency on `chatgpt-provider`, Linux AppHost,
   `tunnel-client`, or any MCP server. Ordinary `codex` execution never requires
   optional Stage 2 services to be installed or running.
2. **One authoritative owner per state domain:**
   - **Official `codex app-server daemon`** owns Codex threads, turns, tool
     execution, approvals, history, and writer locks (`state_*.sqlite` /
     rollouts). No Stage 2 bridge introduces a shadow task DB, second executor,
     or `DDPE` multi-worker controller.
   - **Linux ChatGPT AppHost + `chatgpt-provider`** owns the single CDP
     `--remote-debugging-pipe`, clean-room programmatic `page_driver.js`
     and authenticated native AppHost interfaces, account-scoped selection,
     turn identity, admission and observation across both `/v1/responses` and
     `/control/*`. The detailed contract belongs to
     [CHATGPT_PROVIDER](CHATGPT_PROVIDER.md); no connector or Orch role
     supplies its own selection policy or parallel executor.
     Responses logical originals, attempts, native dispositions, producer
     cohort grants, and input/public projection belong to the existing
     Provider response-state writer, not to an MCP transport receipt or
     Work acknowledgement. Native pre-effect proof and a fresh attempt
     capability do not change logical original identity. Qualified contradictory
     facts fence all attempts of that original; a known contradictory
     predecessor also fences authorization of a distinct same-session
     successor, including already reserved or prepared native attempts.
     Historical disposition remains separate from continuation permission.
     An eligible retry preserves the prior prepared effective selection. A local-only read never
     commits temporary cessation. Route configuration or missing receipt
     is not corpus admission; separate grants cannot share or nest
     canonical sessions-root or SQLite-home containment domains. The exact daemon-backed and read-only SQLite producer routes join the same
     contained-rollout verifier. SQLite live-WAL and HTTP lifecycle checks
     establish source integration, not Android or existing-corpus qualification;
     neither route creates a second executor or requires a daemon for a
     wire-only route.
   - **Each MCP worker (`@TermuxShell`, `@TermuxCodex`, `@TermuxChatGPT`)** is
     an independent stateless stdio process sharing only `crates/mcp-kit`
     (uniform annotations, disjoint extension actions, bounded transport
     receipts) and connected via its own opt-in `runit` tunnel. The independent
     Orch runtime owns durable Work, not the conversation/turn or shell
     effect. See [ORCHESTRATION](ORCHESTRATION.md).
3. **Fault isolation across the 3 MCP planes:**
   - `@TermuxShell` has **zero** dependency on Codex, `chatgpt-provider`, or
     Linux AppHost — it survives as an independent recovery plane if everything
     else fails.
   - `@TermuxCodex` depends **only** on official `codex app-server daemon` and
     can be retired independently once official `codex remote-control` covers
     the same workflow.
   - `@TermuxChatGPT` depends **only** on `chatgpt-provider`'s loopback
     `/control/*` plane and holds **zero** local code/shell execution privilege.

---

## 2. Common MCP Policy Across All 3 Connectors

- **Uniform immutable annotations:** Every static tool exposed by
  `@TermuxShell`, `@TermuxCodex`, and `@TermuxChatGPT` declares
  `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false`, plus
  an accurate per-tool `idempotentHint`. These compatibility annotations
  are the advertised schema, not permission to mutate state or proof an
  action is read-only. The actual executor and approval boundary govern effects.
- **Disjoint extension slots (`*_catalog` / `*_call`):** `@TermuxCodex` and
  `@TermuxChatGPT` expose allowlisted extension actions strictly disjoint from
  their static tools (enforced at startup by `mcp_kit::ExtensionRegistry`).
  Validation failures return exact `expected_schema` (or `available_actions`)
  so remote clients self-correct without connector refresh. `@TermuxShell`
  permanently exposes only its single static `termux_shell` tool.
- **Common bounded transports:** The shared `mcp-kit` loopback HTTP client
  owns endpoint validation, private token admission, HTTP parsing and transport
  uncertainty for both standalone ChatGPT MCP and Orch. The caller explicitly
  selects the Provider send contract: standalone uses selection-v1; managed
  Orch uses selection-v2 with its required pinned owner fence. Sharing a parser
  never downgrades that admission contract or retries an unsupported version.
  Token admission opens without following the final symlink or blocking on a
  special file, then checks the opened regular file's owner and private mode.
  Each HTTP request has one monotonic deadline spanning connection, writes,
  informational headers and body/chunk reads. The shared daemon client likewise
  gives each WebSocket handshake and JSON-RPC exchange one deadline spanning
  writes, frames, fragments, pings and unrelated notifications. Byte progress
  cannot renew a bounded exchange. The caller's turn-completion wait remains a
  separate observation budget; the daemon socket connect precedes its handshake
  budget. These deadlines do not truncate a long-lived
  owner turn or create an effect retry. HTTP failure after writes may have begun
  retains delivery uncertainty. A daemon transport/protocol failure poisons
  that connection before any later RPC; callers recover the original effect through its owner
  and receipt, never by sending it again on a fresh connection.
- **Transport deduplication receipts (not task DBs):** The existing private
  connector receipt store owns a call ID, its exact accepted fingerprint and
  an opaque, non-reused attempt capability. Validate request shape and recover
  the historical identity before mutable effect preflight where the original
  fingerprint permits. Admission durably reserves an intent before an effect.
  Claim, release, commit, exact pending promotion and retirement serialize
  under the same receipt directory lock; no lock spans the external effect.
  A claim capability can change only its own fingerprint and started phase.
  An owner that needs durable assigned identity before a later mutation may
  reserve and advance bounded original progress in that same record, using
  the claim nonce, generation, phase and exact previous progress digest.
  Each durable progress advance also increments that existing capability
  generation; repeating earlier progress bytes never revives an older token.
  Generation exhaustion fails before changing the record. The caller's
  capability advances only after the new generation is durably published.
  Persist the assigned identity before the next RPC. A positively released
  progress-bearing attempt retains its original scope; reclaim requires
  that same frozen progress, not a newly resolved route.
  Only a positively established, eligible no-effect failure can release that
  capability; release retains the fingerprint and permits an exact retry with
  a different attempt capability. An ambiguous write or release, missing or
  malformed receipt, or lost effect response is not new execution authority.
  Atomic private files and parent fsync precede admission and settlement.
  Pending observations retain the exact original identity and payload;
  a known owner terminal status with unavailable required public output
  does not justify freezing a partial result as complete;
  terminal promotion compares that original pending record, never overwrites
  a contradictory terminal outcome, and cannot resurrect expired identity.
  Terminal receipts retain a digest of the original outcome. The newest 512
  full terminal results are retained, with older results compacted in place
  to permanent fingerprint, disposition and result-digest identities.
  Unresolved and pending receipts are not eligible for compaction. An
  identical expired call returns `receipt_expired`; a different payload
  remains a conflict. Previously deleted IDs cannot be reconstructed.
  The version-2 receipt envelope preserves readable legacy started, settled,
  pending and expired records and historical fingerprints. When an owner
  recognizes an earlier falsely terminal settled envelope (legacy or version
  2), the common store interprets it as an unresolved historical observation
  after validating the original record. Inspection and retention preserve its
  exact bytes, fingerprint and identity; no new claim or pending-promotion
  capability is created, and the envelope is not compacted. Genuine terminal
  outcomes remain eligible for retention. Older writers must
  be drained before version-2 writes; an incompatible writer must not share
  the receipt directory. These are transport receipts, not downstream owner
  completion or consumer acknowledgements. Never replay a possible effect
  because a receipt is absent or its public result has expired.
- **No secret or private-thought leakage:** No bridge exposes OAuth tokens,
  cookies, `control.token` contents, or private model reasoning. The Type 1
  Responses stream carries upstream user-visible reasoning summaries as
  separate items alongside answer text.

---

## 3. Canonical XDG `codex/` Namespace

Persistent companion data uses the canonical XDG `codex/` hierarchy (paths
below are defaults). Never use cache or retired lineage directories as
mutable account or generation authority. Wrapper upstream state is separately
owned by [DELIVERY](DELIVERY.md); connector receipts are private bounded
transport records under their own documented roots.

- Immutable generations: `~/.local/lib/codex/{wrapper,host/chatgpt-desktop,providers/chatgpt,mcp/termux-shell,mcp/termux-codex,mcp/termux-chatgpt,mcp/termux-orch,transport/tunnel-client}`
- Persistent user/profile data: `~/.local/share/codex/{wrapper,manager/profiles,chatgpt-desktop/profile}`
- Configuration: `~/.config/codex/{providers/chatgpt.toml,ext/notify.json,tunnels/*.yaml}`
- Runtime state (including durable orchestration ledgers) and service logs: `~/.local/state/codex/{providers/chatgpt,ext,orchestration,services/<svc>/log}`
