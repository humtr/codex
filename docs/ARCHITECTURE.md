# Source responsibility and implementation map

**Source scope:** `main` standalone Rust `codex` Wrapper (`crates/wrapper`,
`crates/release-builder`, `install.sh`, `wrapper.yml`) plus the decoupled Stage 2
independent workspaces (`crates/codex-daemon-client`, `crates/codex-ext`,
`crates/mcp-kit`, `mcp/termux-{shell,codex,chatgpt,orch}`, `host/chatgpt-desktop`,
`providers/chatgpt`, `transport/tunnel-client`, `scripts/runit_service.py`, and
shared Ed25519 release scripts `release_sign.py` / `publish_stage2_release.py`).
This maps the repository's actual source and identifies outstanding candidate
paths, not a new normative specification or a fresh qualification report.
During an uncommitted change, distinguish the candidate from the admitted
source and running release. For dated device hashes, CI and publication proof
consult [CURRENT](../CURRENT.md); for open gaps [ROADMAP](ROADMAP.md); for
required behavior [SPEC](../SPEC.md) and the [documentation map](INDEX.md).

**Four independent facts must not be conflated:**
(1) source compiled, (2) behavior qualified, (3) artifact publicly published,
and (4) installed runtime or service selected. A working upstream Codex,
Provider process or Linux AppHost on a device is not proof of optional
Wrapper integration.

## 1. Execution architecture and ownership

```text
Operator / shell / existing ChatGPT or terminal client
  |
  +-- install.sh (Ed25519 SHA256SUMS.sig) --> $PREFIX/bin/codex  [installer owns replacement]
  |                                             |                [Wrapper process]
  |                                             +-- update / doctor / wrapper status
  |                                             +-- normal upstream argv -> package-root/bin/codex
  |                                                 |            [official upstream process]
  |                                                 +-- Native threads / approvals / tools / history
  |                                                 +-- app-server daemon / remote-control
  |
  +-- independent Stage 2 tools & services (Slices 2–7, zero Wrapper coupling):
       codex-ext (cdx), @TermuxShell / @TermuxCodex / @TermuxChatGPT / @TermuxOrch, termux-orch-relay, chatgpt-provider, tunnel-client
```

- **Installer** owns the `$PREFIX/bin/codex` executable swap and its
  interrupted-install receipt. It may invoke the Wrapper's upstream updater,
  but does not own the updater's activation pointer or journal. One operation
  is **not** an atomic two-component transaction.
- **Wrapper** owns public-route classification, upstream release discovery,
  archive verification, local ELF compatibility transforms, generation
  activation/rollback and Termux process setup. It `exec`s the **actual
  official upstream CLI** and does not replace its conversation engine.
- **Release-builder** owns preparing/adapting a complete official
  `package-root` and its manifest/bytes. It is not a second upstream update
  controller; the Wrapper invokes it along the single update path.
- **Upstream Codex** owns its conversation/session/rollout database,
  authentication, model selection, approvals, Native tool and process effects,
  compaction, daemon package selection and Remote Control protocol.
- **AppHost / Provider**: AppHost owns the authenticated account, conversation
  and native completion. Provider adapts that authority into its Responses and
  control surfaces, tracks turn identity and owns the host supervisor. The
  legacy TermuxBridge and local-functions executor are not active routes.
- **External launcher / independent MCPs:** `codex-ext` selects homes/providers
  and performs authorized handoff via upstream; Shell MCP owns its command
  receipt, Codex MCP uses the official daemon, ChatGPT MCP uses Provider
  control. All are separately installed, not Wrapper runtime dependencies.
- **Orch** owns Work, participant reservation, Wait-Set, verification and
  delivery transactions, not model capability or a second executor.
- **Installer / supervisor:** a selected signed companion bundle may enroll
  its services through the separate supervisor; bare Wrapper launch does not.
  `runit_service.py` verifies selected/running identities and coordinated
  activation/rollback. For Provider the existing activation receipt also
  owns the pending/committed compatible-pair transaction; the Provider's
  admission permit checks its committed image, state and selection links.
  The supervisor is delivered by the signed tunnel-client bundle. The
  tunnel transports MCP and does not own the work.

## 2. Source routes and implementation boundaries

Stage 1 and Stage 2 slice names identify the historical development stages.
Rows below identify reachable implementation and outstanding boundaries.
They are not fresh publication, installation or physical-device claims;
use CURRENT for exact dated receipts. A provisional candidate is not the
accepted final architecture.

| Feature and observed contract | Responsible implementation | State / boundary |
| --- | --- | --- |
| `codex` routes top-level `update`, `doctor`, and `wrapper` to the Wrapper. `codex -c k=v update\|doctor\|wrapper` returns exit `2` with direct-invocation guidance | [main.rs](../crates/wrapper/src/main.rs), [cli.rs](../crates/wrapper/src/cli.rs), [error.rs](../crates/wrapper/src/error.rs), [wrapper_cli.rs](../crates/wrapper/src/wrapper_cli.rs) | **Stage 1 implemented**. Other argv pass to upstream, including `app-server daemon`, `remote-control`, option values, and post-`--` prompts |
| Fast `--version`/`-V`/`--help`/`-h`/`help` and combined flags such as `-hV` bypass daemon settings, shared-home binding, and timezone extraction | [cli.rs](../crates/wrapper/src/cli.rs), [runtime_env.rs](../crates/wrapper/src/runtime_env.rs) | **Stage 1 implemented**. Fast paths may recover the generation link/journal and prepare Wrapper config/FDs; they are not read-only doctor |
| Unsupported Android sandbox modes, including attached `-sread-only` and `-sworkspace-write`, return exit `2` | [cli.rs](../crates/wrapper/src/cli.rs) | **Stage 1 implemented**. `danger-full-access` is the compatibility default |
| FD 33 DNS, FD 34 Wrapper config, FD 35 temp/socket, Termux environment, TLS, browser helpers, and TZif | [runtime_env.rs](../crates/wrapper/src/runtime_env.rs), [timezone.rs](../crates/wrapper/src/timezone.rs) | **Stage 1 implemented**. Wrapper places `$PREFIX/bin` before the inherited PATH entries and invokes the generation executable by absolute path. Upstream locates its package resources and adds its arg0 helpers |
| `CODEX_SHARED_HOME`/`CODEX_SQLITE_HOME` binding isolates auth and daemon sockets, preserves distinct lines for renamed threads, and accepts validated `CODEX_SHARED_EXTRA_FILES` | [shared_home.rs](../crates/wrapper/src/shared_home.rs), [runtime_env.rs](../crates/wrapper/src/runtime_env.rs) | **Stage 1 implemented**. External launchers select homes (`codex-ext` / `cdx` supersedes retired `contrib/codex-account`) |
| Official stable release discovery, exact-version cross-check, read-only `update --check`, unintended downgrade protection, and interactive bare `codex` 15-minute cached startup update prompt (`[y/N]`) | [upstream_metadata.rs](../crates/wrapper/src/upstream_metadata.rs), [update.rs](../crates/wrapper/src/update.rs), [remote_download.rs](../crates/wrapper/src/remote_download.rs), [progress.rs](../crates/wrapper/src/progress.rs) | **Stage 1 implemented**. Startup check fails open when offline. Terminal presentation handles single-key input and updates one progress row in place without full-line erase flicker |
| Upstream updates reuse a compatible active generation when the version and archive SHA-256 match. `--force-rebuild` downloads, verifies, and adapts the archive again. `--path` admits a local archive or a prepared generation. Rollback verifies the retained generation independently. Successful updates, including already-current results, align eligible daemon homes to `standalone/current` | [update.rs](../crates/wrapper/src/update.rs), [daemon_sync.rs](../crates/wrapper/src/daemon_sync.rs), [daemon_settings.rs](../crates/wrapper/src/daemon_settings.rs), [generation.rs](../crates/wrapper/src/generation.rs), [qualification.rs](../crates/wrapper/src/qualification.rs) | **Stage 1 implemented**. Wrapper serializes updates through [daemon synchronization](spec/DELIVERY.md#managed-daemon-synchronization), checks executable identity and readiness after replacement, defers stopping an ancestor daemon of the update process itself, and prints a concise per-profile summary with detailed stderr warnings on failures |
| Static-musl AArch64 FD 33/34 remap, UDS FD 35 `realpath`/socket handling (forward and backward BL), and runtime, helper, and `bin/*` companion SHA-256 digests | [builder](../crates/release-builder/src/lib.rs), [runtime_patch.rs](../crates/release-builder/src/runtime_patch.rs), [sha256.rs](../crates/release-builder/src/sha256.rs), [generation.rs](../crates/wrapper/src/generation.rs) | **Stage 1 implemented**. Wrapper and builder share the pure-Rust SHA-256 implementation. Generations predating companion rows still load |
| Immutable `package-root`, `generation.meta`, authoritative `activation-state`, journal recovery, `standalone/current` symlink reconciliation, and one prior generation | [state.rs](../crates/wrapper/src/state.rs), [generation.rs](../crates/wrapper/src/generation.rs), [update.rs](../crates/wrapper/src/update.rs) | **Stage 1 implemented**. Activation and recovery use lock-protected pointer changes and preserve ordinary files and directories at the link path |
| Installer executable transaction, SHA-256 receipts, and `--recover`. `wrapper status --verify` qualifies an existing generation by Wrapper API, persistent schema, and patch policy. A compatible local Wrapper upgrade retains both generation slots offline | [install.sh](../install.sh), [wrapper_cli.rs](../crates/wrapper/src/wrapper_cli.rs), [generation.rs](../crates/wrapper/src/generation.rs), [installer recovery tests](../.github/scripts/test_install_recovery.py) | **Stage 1 implemented**. `wrapper_artifact_digest` records provenance and provides exact binding when verifying new activation or interrupted bootstrap |
| Bounded generated-artifact retention after explicit updater, prepared catalog lease BEFORE staging, and FD protection on launch | [maintenance.rs](../crates/wrapper/src/maintenance.rs), [update.rs](../crates/wrapper/src/update.rs) | **Stage 1 implemented**; never delete sessions/auth/foreign roots as 'cleanup' |
| Read-only `codex doctor [--json\|--color]` composes bounded, redacted upstream diagnostics and attributed Termux checks. An absent or drifted FD 34 config uses a disposable copy | [doctor.rs](../crates/wrapper/src/doctor.rs), [generation.rs](../crates/wrapper/src/generation.rs), [runtime_env.rs](../crates/wrapper/src/runtime_env.rs) | **Stage 1 implemented**. Generation pointers and shared-home bindings are inspected in place |
| Initial `$CODEX_HOME/packages/app-server-daemon/current -> $HOME/.codex/packages/standalone/current` for eligible TUI and daemon start routes, plus `settings.json` `updater.autoUpdateEnabled=false` | [cli.rs](../crates/wrapper/src/cli.rs), [runtime_env.rs](../crates/wrapper/src/runtime_env.rs), [daemon_settings.rs](../crates/wrapper/src/daemon_settings.rs) | **Stage 1 implemented**. Default link preparation preserves existing dedicated selections. Invalid settings block routes that require auto-update suppression. Upstream owns `app-server daemon update --from-cli` |
| Shared bounded JSON handling, child-process capture and reaping, and safe filesystem and locking primitives | [json.rs](../crates/wrapper/src/json.rs), [proc_exec.rs](../crates/wrapper/src/proc_exec.rs), [fs_util.rs](../crates/wrapper/src/fs_util.rs) | Internal utilities used by diagnostics, qualification, download, and state-management paths |
| Source-bound Android NDK build, Linux+Bionic smoke, tests, lint, and official upstream qualification required for release jobs. Publisher checks peeled tag, notes, prerelease flag, and exact asset readback | [wrapper.yml](../.github/workflows/wrapper.yml), [wrapper-verify.yml](../.github/workflows/wrapper-verify.yml), [qualification harness](../.github/scripts/qualify_wrapper.py), [publisher](../.github/scripts/publish_wrapper_release.py) | **Source implementation**. Linux+Bionic is separate from device/authenticated proof. The Wrapper workflow still permits tag-triggered release and optional signing; this is a source/contract gap, not evidence of an unsigned publication |
| Published stable Ed25519-signed `wrapper` release (archive, `.sha256`, `install.sh`, signed `SHA256SUMS`, `SHA256SUMS.sig`) with pinned key trust, anti-rollback `sequence`, and key-rotation verification | [release_sign.py](../.github/scripts/release_sign.py), [publisher](../.github/scripts/publish_wrapper_release.py), [install.sh](../install.sh), [release-public-key.pem](../release/release-public-key.pem) | **Stage 2 Slice 1 implemented; signed receipts in CURRENT**; `codex update --upstream` still fetches official OpenAI releases directly with built-in SHA-256 and zero `openssl-tool` dependency |
| Standalone `codex-ext` (`cdx`) non-PTY launcher, `!cdx switch` / `!cdx provider`, `-p` provider-config sharing, `profile` CRUD, `notify` (Option A), and reusable `codex-daemon-client` WebSocket-over-UDS client | [crates/codex-daemon-client](../crates/codex-daemon-client/src/lib.rs), [crates/codex-ext](../crates/codex-ext/src/main.rs), [codex-ext.yml](../.github/workflows/codex-ext.yml) | **Stage 2 Slice 2 implemented** (zero Wrapper coupling); prior receipts in CURRENT. [Profile create](../crates/codex-ext/src/profiles.rs) creates the final tree before publishing metadata; the required atomic complete-tree boundary is not implemented |
| Authenticated same-UUID handoff and shared title lookup | Upstream app-server and local thread store own the writer, SQLite metadata, rollouts and name-index updates. The Wrapper binds shared paths when launching profiles. [Shared-home binding](../crates/wrapper/src/shared_home.rs), [live four-path evidence](history/STAGE2_MILESTONES.md#r-2-authenticated-uuid-handoff-and-session-lookup) | On `0.171.0` the second account resumed only after the writer cleared. The current title drove list and TUI lookup. A missing exec resume name could start a new thread. |
| Shared `crates/mcp-kit`, independent `@TermuxShell` (`termux-shell-mcp`), patched `tunnel-client`, and opt-in `runit` 3-state generation supervision | [crates/mcp-kit](../crates/mcp-kit/src/lib.rs), [mcp/termux-shell](../mcp/termux-shell/src/main.rs), [build_tunnel_client.py](../scripts/build_tunnel_client.py), [runit_service.py](../scripts/runit_service.py), [termux-shell.yml](../.github/workflows/termux-shell.yml), [tunnel-client.yml](../.github/workflows/tunnel-client.yml) | **Stage 2 Slice 3 implemented**; historical connector/activation receipts in CURRENT. Shell remains independent; old settled receipt pruning is a no-replay limitation |
| Stateless `@TermuxCodex` (`termux-codex-mcp`) 5-tool MCP bridge (`codex_status`, `codex_threads`, `codex_turn`, `codex_catalog`, `codex_call`) over official `app-server daemon` JSON-RPC | [mcp/termux-codex](../mcp/termux-codex/src/main.rs), [MCP_CODEX.md](spec/MCP_CODEX.md), [termux-codex.yml](../.github/workflows/termux-codex.yml) | **Stage 2 Slice 4 implemented**; historical activation receipts in CURRENT. No shadow task DB or Wrapper coupling. Selection evidence and remaining qualification below |
| Immutable Linux ChatGPT AppHost generations (`host/chatgpt-desktop`) and slim `chatgpt-provider` (single CDP pipe, clean-room `page_driver.js`, multi-lane parallel execution up to 8 lanes, server `stream_status` observation, MCP single-turn `/v1/responses`, `<state_dir>/model-catalog.json` synchronization with `1M` context / `95%` effective / `800k` auto-compact and `print-codex-profile` `model_catalog_json` emission, authenticated `/control/*` including programmatic `/control/connectors*`) | [host/chatgpt-desktop](../host/chatgpt-desktop/manager.py), [providers/chatgpt](../providers/chatgpt/src/main.rs), [page_driver.js](../providers/chatgpt/src/page_driver.js), [CHATGPT_PROVIDER.md](spec/CHATGPT_PROVIDER.md), [chatgpt-provider.yml](../.github/workflows/chatgpt-provider.yml) | **Stage 2 Slice 5 implemented, extended in Slice 7**; CURRENT records active generations. No DDPE/shared-server or Wrapper coupling. Selection gap below |
| Type 1 stream, MCP live progress, and continuation | [page_driver.js](../providers/chatgpt/src/page_driver.js) normalizes AppHost messages per item and channel (including secret-free MCP tool activity/progress summaries) onto structured lane events delivered through the coalescing/lossless `LaneMailbox` in [cdp.rs](../providers/chatgpt/src/cdp.rs). [stream.rs](../providers/chatgpt/src/stream.rs) reconciles `TurnAssembly` states (Mutable / Streaming / Committed) and distinct reasoning-summary / commentary / answer channels, encodes monotonic Responses SSE/JSON output via `ResponsesEncoder` with 12-second SSE keepalives. The Phase 1 implementation uses [presentation.rs](../providers/chatgpt/src/presentation.rs) and [render.rs](../providers/chatgpt/src/presentation/render.rs) for one static, source-aware native GFM projection of visible commentary/answer text; utilities, structured/compaction output, reasoning and tool payloads retain their own semantics. The emitted projection is the committed continuation prefix. The dated Phase 1 receipt and subsequent release identities are in CURRENT. Separately, [session.rs](../providers/chatgpt/src/session.rs) owns `response_threads.json`, original project-create records, and 5-minute active MCP connector cache. The candidate v5 state stores producer originals, native admissions and immutable settlement/contradiction records separately from current response prefixes under the same private atomic writer. It retains an unresolved admission through restart and until both selection and Responses input disposition are durable; prior selection and prefix writes cannot individually release a pending effect. The existing CDP lane must acknowledge the actual prepared parent/input identities, account/user, project and resolved wire pair before dispatch. Its original native-assigned conversation and acknowledged stop are retained in that admission. Explicit observation can recover an exact prepared branch's terminal disposition and abandoned Responses input digest, but failed/stopped effects never become selection bindings. The CDP native-finished event is fenced to its original lane/session and drives persistence before a relay wake even for bounded control sends; no second send or polling executor. The versioned local-only observation route reads existing durable lane evidence and an already attached driver without AppHost startup or upstream reads. Historical disposition is independent of later chat state; exact original public output may be retrieved under pinned account/user/project from its recorded message/head. Pending branch recovery uses explicit remote observation, and fresh effects still require current readiness and selection authority. No wire receipt attests the picker. | Active generation and latest verification tracked in [CURRENT.md](../CURRENT.md). |
| MCP single-turn producer admission, context and project routing | `producer.rs` authenticates configured local producer routes, parses overlapping metadata before stripping input IDs, and joins exact persistent rollout evidence through the shared daemon client. [responses.rs](../providers/chatgpt/src/responses.rs), [turn.rs](../providers/chatgpt/src/turn.rs) and [session.rs](../providers/chatgpt/src/session.rs) preserve original-operation identities, provenance-qualified fresh inputs, native heads and compaction adoption independently of bounded public result retention. Typed machine provenance controls hidden user projection; literal text grants no authority. `project.rs` owns scoped project discovery and original create assignment/readback for Responses and authenticated control. Child review continuity, legacy adoption and consumer ACK integration remain dependent work. | Candidate owned-fixture verification; not a signed or live qualification. |
| Slice 7 scheduled steps and review | [ledger.rs](../mcp/termux-orch/src/ledger.rs) reserves participants and stores dependencies. [relay.rs](../mcp/termux-orch/src/relay.rs) consumes owner receipts and verdicts. [workspace.rs](../mcp/termux-orch/src/workspace.rs) prepares worktrees and inspects changes. | Orch binary serves relay and tunnel MCP; active signed generation and verification are in CURRENT. Standalone tasks retain their existing owners. |
| AppHost lifecycle and profile lease | [supervisor.rs](../providers/chatgpt/src/supervisor.rs) owns the X server, PRoot, window processes, adopted children, stale `SingletonLock` recovery (`ESRCH`, `EPERM`, and recycled non-ChatGPT PIDs via `/proc/<pid>/cmdline`), and profile lease. [host.rs](../providers/chatgpt/src/host.rs) owns CDP and the Provider endpoint of the control channel. The [account-free probe](../host/chatgpt-desktop/manager.py) calls the same supervisor. | The source hardening uses the existing Provider executable and PRoot package. Device installation and activation are tracked in CURRENT. |
| Stateless `@TermuxChatGPT` (`termux-chatgpt-mcp`) 6-tool MCP bridge (`chatgpt_status`, `chatgpt_chats`, `chatgpt_projects`, `chatgpt_send` with per-`chat_id` multi-lane stop, `chatgpt_catalog`, `chatgpt_call`) over loopback `/control/*` | [mcp/termux-chatgpt](../mcp/termux-chatgpt/src/main.rs), [http_client.rs](../mcp/termux-chatgpt/src/http_client.rs), [MCP_CHATGPT.md](spec/MCP_CHATGPT.md), [BRIDGE.md](spec/BRIDGE.md), [termux-chatgpt.yml](../.github/workflows/termux-chatgpt.yml) | **Stage 2 Slice 6 implemented**; dated deployment receipts in CURRENT. No local code execution or Wrapper coupling. Candidate forwards bounded effort strings without an enum; old-receipt pruning remains a gap |
| Durable multi-role orchestration `@TermuxOrch` (`termux-orch mcp` 6-tool bridge + `termux-orch relay` Runtime `R` daemon; `F · L · W · V · R`, Tier 1–3, `Work Ledger`, `Typed Inbox`, declarative `Wait-Set`, `F1->Fn` marker/ID rebind, project & `[F#]`/`[L#]`/`[W#-slug]`/`[V#-slug]` naming, `inject_and_notify` + `termux-notification`, Circuit Breakers) | [mcp/termux-orch](../mcp/termux-orch/src/main.rs), [ledger.rs](../mcp/termux-orch/src/ledger.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [mcp.rs](../mcp/termux-orch/src/mcp.rs), [owners.rs](../mcp/termux-orch/src/owners.rs), [ORCHESTRATION.md](spec/ORCHESTRATION.md), [termux-orch.yml](../.github/workflows/termux-orch.yml) | **Stage 2 Slice 7 implemented**; dated connector and activation receipts in CURRENT. Work owns the current Lead execution round, separate from session creation lineage; original owner disposition controls continuation, cancellation and handoff. A positive pre-effect rejection of an authorized wake, bootstrap or replay has one classification and absolute retry deadline on that round, shared by synchronous capture and later durable recovery. The scheduler retains the logical intent and only admits a fresh lane after projection, deadline and budget; permanent rejection pauses, accepted failure or uncertainty cannot authorize retry. The existing Work ledger derives cross-Work session claims from bindings and history and serializes new claim admission; no separate ownership registry. New managed ChatGPT effects fence the original Work account/user/project through selection-v2; the same durable admission, rejection and selection evidence owns recovery. The same ledger registration projector records exact accepted role bindings and frozen title intent; the existing relay reconciles pending title receipts after original turn settlement, using Provider identity-fenced readback or Codex thread readback. The existing reference lease retains an unresolved metadata transport receipt across process exit; Provider title-v2 durably prepares, admits and settles the exact original effect in its response-thread state. No new title write or competing Orch reference claim is admitted from a lost reply alone. Capture the original terminal evidence before the Work's registration disposition; release the reference receipt only after verified history/cursor or terminal error/deadline is durable. Both MCP title recovery paths commit the same exact terminal transport receipt before returning. Scoped advisory assignments and explicit reuse share the same verification owner, distinct from final approval. The existing terminal Inbox event commits the complete participant outcome, and mutable Work loads recover its exact projection before a later decision. No second executor or Wrapper coupling |
| Current model catalog and Responses selection | [config.rs](../providers/chatgpt/src/config.rs), [catalog.rs](../providers/chatgpt/src/catalog.rs), [responses.rs](../providers/chatgpt/src/responses.rs), [session.rs](../providers/chatgpt/src/session.rs), [main.rs](../providers/chatgpt/src/main.rs), [installer](../install.sh) | **Unqualified P0 candidate:** Follow Latest logical profile intent, account/scope capability normalization in the Page Driver, no synthetic catalog or Rust resolver; existing response-thread binding stores an admitted wire pair. Live catalog/selection provenance and physical picker still require qualification. |
| Unified Provider selection and control admission | [control.rs](../providers/chatgpt/src/control.rs), [driver.rs](../providers/chatgpt/src/driver.rs), [page_driver.js](../providers/chatgpt/src/page_driver.js), [owners.rs](../mcp/termux-orch/src/owners.rs), [relay/delivery.rs](../mcp/termux-orch/src/relay/delivery.rs) | **Unqualified P0 candidate:** one version-fenced control send and common native adapter with Responses, account/project/head/readiness/selection recheck at effect. Orch validates initial and recovered wire receipts, distinguishes them from intent, and asserts existing selection on continuation. Missing current owner binding still fails closed; picker authority and durable control-session recovery remain open. |
| MCP / daemon selection propagation | [ChatGPT MCP](../mcp/termux-chatgpt/src/main.rs), [Codex MCP](../mcp/termux-codex/src/main.rs), [daemon client](../crates/codex-daemon-client/src/lib.rs), [Orch owners](../mcp/termux-orch/src/owners.rs) | **P0 gap:** ChatGPT MCP candidate removes its effort enum and uses the common send media type; Codex MCP candidate and Orch share the daemon-client intent builder, exact provider-scoped model/effort validation and actual thread snapshot reporting. Omitted effort preserves the historical receipt identity; explicit effort is fingerprinted. Same-kind Codex rollover reads the current owner selection; actual upstream and Android qualification remains required. No current physical picker or engine attestation. [Required contract](spec/CHATGPT_PROVIDER.md#21-model-and-effort-selection-authority). |
| ChatGPT Lead rollover, generation fencing and Inbox replay | [rollover.rs](../mcp/termux-orch/src/rollover.rs), [ledger.rs](../mcp/termux-orch/src/ledger.rs), [mcp.rs](../mcp/termux-orch/src/mcp.rs), [Provider send route](../providers/chatgpt/src/control.rs), [CompletionClient guard](../providers/chatgpt/src/page_driver.js) | Slice 7B. The Work owns the rollover intent, generation and replay cursor. Provider owns account validation at dispatch and ChatGPT owns the conversation. Candidate retains the admitted pair across replacement dispatch/reconciliation, not a requested hint. Actual user-facing selection and durable control-session continuity remain unqualified. |
| Orch owner request admission and execution | [mcp.rs](../mcp/termux-orch/src/mcp.rs) admits requests through [requests.rs](../mcp/termux-orch/src/requests.rs). [relay/daemon.rs](../mcp/termux-orch/src/relay/daemon.rs) drains requests with the owner client used for periodic Work processing. | MCP handles ledger reads and local control. Relay owns remote calls and uncertain-effect reconciliation. OwnerClient counts local-only observe attempts separately from other Provider control attempts (not upstream HTTP requests); relay health and relay_status expose both. |
| ChatGPT request budget and relay wake | [page_driver.js](../providers/chatgpt/src/page_driver.js) owns AppHost admission and turn settlement. [cdp.rs](../providers/chatgpt/src/cdp.rs) carries settlement to the Provider, which signals the authenticated relay loopback endpoint. | Wake accelerates periodic processing. Relay observes tracked participant outcomes and historical receipts by exact lane; pending recovery and unavailable original output use explicit remote observation, while only attached lane-less participants can fall back to known-chat observation. The existing participant/current LeadRound stores its remote-observation deadline; one shared gate persists it before remote reads and updates after completion, including owner cooldown. Recovered receipts are reused within the tick. A confirmed absent explicit lane requires original-dispatch reconciliation, retaining reservations, Wait-Set and any cancelling state; unrelated remote history cannot settle it. Fresh delivery and rollover use the distinct owner `ready_for_send` receipt: the Provider confirms terminal remote stream, readable snapshot, async and local activity; the relay validates the exact destination and receipt. A terminal remote stream failure can establish readiness without successful participant settlement. Unknown, old-generation or contradictory receipts do not establish readiness. Confirmed stops and terminal failures are consumed without renewing cooldown. Durable Work and delivery decisions stay with relay. |
| Wait-Set Inbox delivery and its receipt | [relay.rs](../mcp/termux-orch/src/relay.rs), [ledger.rs](../mcp/termux-orch/src/ledger.rs), [owners.rs](../mcp/termux-orch/src/owners.rs) | MCP rejects unknown participant IDs before arming a Wait-Set. The relay owns the delivery intent and cursor. The candidate uses the shared daemon client for canonical Codex Home/tmpdir or explicit Socket routing, daemon-reported codexHome, non-secret account/read identity, pinned reconnection, and assigned thread/turn callbacks. Standalone persists the logical call identity and original binding in ReceiptStore; Orch persists its own original binding and assigned IDs in the existing Work slot. The callback must durably publish each identity before the next mutation or observation. Missing historical provenance fences remote operations. Physical daemon/account qualification remains pending. ChatGPT retains its original lane/user-message evidence; Codex requires a persisted assigned turn ID, not a marker or latest turn. The relay reconciles uncertain results at the original destination without substituting identity. Owner-request admission and local receipts share a call-ID collision lock; interrupted read-with-rebind without an outer result is explicitly uncertain. |
| Work verification and completion | [ledger.rs](../mcp/termux-orch/src/ledger.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [mcp.rs](../mcp/termux-orch/src/mcp.rs) | The relay accepts strict model-verdict JSON (including one exact ChatGPT literal escape envelope), and records the bound verdict or shell exit receipt separately from turn status. Work completion checks the latest verdict for each registered check against the current goal, criteria, and worker results. |
| Work-owned participant launch and cancellation | [mcp.rs](../mcp/termux-orch/src/mcp.rs), [owners.rs](../mcp/termux-orch/src/owners.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [shell_job.rs](../mcp/termux-orch/src/shell_job.rs) | The candidate persists participant launch identity, reconciles the original Codex turn or ChatGPT lane, and waits for owner evidence before settling cancellation. Attached model sessions retain their owner. |
| Fixed shell check after a direct Work | [ledger.rs](../mcp/termux-orch/src/ledger.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [shell_job.rs](../mcp/termux-orch/src/shell_job.rs) | `then_verify_shell` uses the existing Wait-Set and detached shell receipt. A check can run after successful prerequisites without a secondary Lead turn. The published surface is tracked in CURRENT. |
| Detached Shell worker receipts and Wait-Set settlement | [shell_job.rs](../mcp/termux-orch/src/shell_job.rs), [relay.rs](../mcp/termux-orch/src/relay.rs) | Slice 7B. The detached writer owns process and exit receipts. The relay validates the identity and appends the settlement event. |
| Stop hook push into the relay | [notify.rs](../crates/codex-ext/src/notify.rs), [relay.rs](../mcp/termux-orch/src/relay.rs) | Slice 7B. The relay owns the token and tick scheduling. `codex-ext` sends an optional bounded loopback push. |
| Stage 2 component releases | The seven workflow release jobs invoke the shared [Stage 2 publisher](../.github/scripts/publish_stage2_release.py) on explicit `workflow_dispatch` with `publish_release=true`. | Seven stable tags passed signed public readback at `f3c9334e`. [Release receipts](history/STAGE2_MILESTONES.md#r-1-signed-stage-2-releases) |

### Qualification boundaries and candidate recovery

| Capability / owner | Exact current boundary | Required next step |
| --- | --- | --- |
| Post-cutover verification | Prior Termux `/copy` accepted; prior live RPC handoff covered one disposable thread. External pairing remains a separate boundary. | [Remaining verification](ROADMAP.md#8-remaining-operational-and-physical-verification) |
| Retired daemon caches | The default, `janmori101` and `szob` package selectors use shared `standalone/current`. The default-home legacy cache was reclaimed. | The retired Provider archive contains protected account and session data. [Inventory and health checks](history/STAGE2_MILESTONES.md#r-4-legacy-disk-reclamation) |
| Official upstream canary | [Wrapper CI](../.github/workflows/wrapper.yml) dispatches [shared verification](../.github/workflows/wrapper-verify.yml), which delegates discovery and adaptation to the public Wrapper and retains the qualification report | The restricted dedicated physical-device promotion gate remains open. [Phase 2.6](ROADMAP.md#3-phase-26--read-only-upstream-discovery-and-qualification) |

The inherited Cycle 2 source candidate contains the following changes; old
local test results apply only to their recorded exact subject. These changes
are not evidence of current activation or Cycle 2 completion.
Component admission floors in `install.sh` precede selection after immutable
generation verification. Shell, ChatGPT MCP, Codex MCP and local Orch share
`mcp-kit::ReceiptStore` atomic expired-fingerprint compaction. Codex uses checked
owner progress in that same record for original-route admission and assigned
thread/turn identity; other receipt owners retain their existing capabilities.
The shared daemon client binds every live standalone Codex owner-scoped RPC
and Orch admission on the actual connection, checks coherent effective and
nested selection evidence, and validates the original full assistant item
view before either consumer projects text. A terminal original with missing
output stays unresolved for successful result settlement. The existing Work
participant slot retains exact managed original completion (validated against
its assignment and bound owner on load/save), independently of notices and
result projection. Relay cancellation can consume this cessation fact locally;
only the existing participant settlement event commits the consumer outcome.
Contradictory later observations cannot overwrite completion or authorize an
interrupt.
The relay only uses remote history for attached participants without a dispatch
lane; Provider observation read errors are nonterminal. Direct shell continuation
admission, launch and successful settlement require the same fixed-step identity
and completion predicate in `ledger.rs` used by plan and manual completion.
Existing verification prerequisites still apply before reserving its own verifier.
Delivery escalation in `relay.rs` records the outcome without reopening
cancelling or terminal Works.
Latest-per-slug negative dispositions use the verification challenge and
the persisted Work disposition list, saved with the state and pending delivery;
the allowlisted budget extension can reopen only the exact disposed failure,
including an unambiguous covered legacy terminal settlement imported under the
Work lock. Failed fixed auto-verification steps cannot reopen; independent
review after completed steps remains recoverable. `ledger.rs` binds unavailable
workspace evidence to a stable negative-only subject; `relay.rs` and completion
guards cannot admit it as PASS. Provider explicit absence receipts drive a
nonterminal dispatch-bound recovery state in `relay.rs`, preserving reservations
and barriers rather than inferring turn completion from unrelated chat history.

## 3. Mutable state, authority and failure recovery

| State or effect | Sole writer / decision authority | Not authorized to do it |
| --- | --- | --- |
| `$PREFIX/bin/codex`, installer receipt, `.codex-install.lock`, previous executable | `install.sh` with verified ownership and exact-byte recovery | `codex update`, Manager, CI and read-only doctor |
| `$HOME/.codex/packages/standalone/{releases/*,current}`, `activation-state`/`activation-journal`, `downloads/` | Installed Wrapper updater / activation transaction, mediated by builder | Installer manually switching pointers, remote publisher, external launcher, Provider |
| `$HOME/.local/share/codex/wrapper/config/` and resolver cache | Wrapper FD preparation | Native/Provider account or session manager |
| `$CODEX_HOME` auth, config, threads, rollout files, `state_*.db` and active model/approval decisions | Official upstream Codex for that *specific* execution home | Wrapper, release-builder, generic installer, CI, external launcher outside its declared binding; no credential copying across accounts |
| `$CODEX_HOME/app-server-daemon/settings.json` default `autoUpdateEnabled=false` and initial non-clobbering `$CODEX_HOME/packages/app-server-daemon/current -> $HOME/.codex/packages/standalone/current` (fresh home on a TUI route eligible to use a managed daemon or an explicit start route) | Wrapper's `daemon_settings::{ensure, ensure_default_package_link}`, gated by the upstream argv scan in `cli.rs` | Preserves existing package selections, symlinked roots, and modern and legacy launch traces. Actual startup is upstream-owned |
| Daemon package selection, running server, `remote-control` session | Official upstream commands and their per-home process lifecycle. Wrapper update aligns each eligible home to the shared executable via the upstream home operation lock and invokes upstream when a restart is needed | Wrapper consumes upstream status, PID identity and original launch environment for the handoff. Upstream owns each home's process and socket readiness. Dedicated package files remain on disk |
| Authenticated ChatGPT conversation, capability and effective selection | AppHost authority consumed by Provider; required single resolver in Provider, currently split paths as above | MCP, installer, Orch and generated catalog may convey intent/evidence, not infer picker or preference |
| Model continuation, remote turn and response evidence | Provider's session and lane lifecycle; AppHost completion/settlement | Other sessions cannot settle original request or overwrite its account/project |
| Profile selection/default and launcher handoff | `codex-ext` profile/launcher, upstream owns auth and writer | Wrapper cannot become a profile registry |
| Work, verification, Wait-Set and delivery | `mcp/termux-orch` ledger/relay; owner evidence for effects | No second executor, direct ledger bypass, or selection authority |
| Companion signed admission and selected/running service | Installer floor/immutable artifact and `runit_service.py` lifecycle, respectively | Ordinary CLI launch and unrelated services |
| Git source branch, CI artifact, public Git tag/Release, production activation | Git maintainers / scoped CI publisher / independently authorized device operation respectively | None of those steps implicitly approves the next |

**Failure and observation discipline:**

- Installer recovery and generation journal recovery are **separate**. Either
  can reject ambiguous state. An executable swap does not prove an upstream
  update completed, nor does a changed generation authorize reverting the
  executable without receipt reconciliation.
- Help/version and recovering status can reconcile selection/link or prepare
  Wrapper-owned config; doctor and update --check are the read-only boundaries.
  Doctor inspects installed state and shared-home bindings without recovering
  journals, creating links, or merging logs. It uses an ephemeral directory under
  `$TMPDIR` for diagnostic runtime preparation and preserves `$HOME`,
  `$CODEX_HOME`, `$CODEX_SHARED_HOME`, and `$PREFIX`.
- `codex doctor --json` is a Wrapper envelope; `upstream.output` holds the
  **upstream doctor's serialized output**, including its own warnings. A
  Wrapper summary of `healthy` can coexist with an upstream
  `state.rollout_db_parity` **warning**, as in CURRENT. Wrapper does not own
  upstream session DB reindex, deletion or cross-profile repairs.
- `HOME` chooses the shared Wrapper generation/state root; `CODEX_HOME`
  chooses an upstream account/session home. Neither implies the selected
  ChatGPT Linux AppHost identity, and a saved profile label is not verified
  authentication. Cross-home changes require their actual owner and evidence.
- Physical power cut, 16 KiB kernel execution, another Android device,
  external Remote Control pairing and authenticated **post-cutover** inference
  are **not** closed by current Stage 1 acceptance. 16 KiB ELF alignment,
  Linux+Bionic, actual API 37 Termux E2E and prior authenticated tests each
  prove a different boundary.

## 4. Maintaining this source map

Engineering method and change propagation belong to [AGENTS](../AGENTS.md)
and [INDEX](INDEX.md). For this map, preserve actual producer/consumer
traceability, identify the authoritative state writer, and attribute
implementation and observed proof to their separate sources.

Update affected owner rows when routes, state writers or implementation
boundaries change. Keep dated qualification, signed assets, device identities
and remaining gates in CURRENT/ROADMAP rather than a duplicate live ledger.
