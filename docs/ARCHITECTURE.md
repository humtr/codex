# Current Wrapper: responsibility and implementation map

**Source scope:** `main` standalone Rust `codex` Wrapper (`crates/wrapper`,
`crates/release-builder`, `install.sh`, `wrapper.yml`) plus the decoupled Stage 2
independent workspaces (`crates/codex-daemon-client`, `crates/codex-ext`,
`crates/mcp-kit`, `mcp/termux-{shell,codex,chatgpt,orch}`, `host/chatgpt-desktop`,
`providers/chatgpt`, `transport/tunnel-client`, `scripts/runit_service.py`, and
shared Ed25519 release scripts `release_sign.py` / `publish_stage2_release.py`).
This is the active source-to-feature ownership map on `main`, not a new normative
specification or a fresh qualification report. For verified source SHA, device
hashes, CI runs and open boundaries consult [CURRENT](../CURRENT.md). For
required policy consult [SPEC](../SPEC.md) and the [documentation map](INDEX.md).
Provider slimming through sequence 96 removed the shadow graph reducer,
eliminated same-lane continuation `/models` reads, and shipped context-aware
presentation recovery. Sequence 159 simplified stream settlement and isolated
display projection. Remaining qualification is in
[ROADMAP](ROADMAP.md#1-current-development-priority).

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
- **Provider / ChatGPT AppHost**, independently installed, own their own accounts, transport,
  inference correlation and service lifecycle. Stage 1 does **not** build,
  launch, authenticate, configure, migrate or update these services. Retired external lineages and Native-return paths are not active routes.
- **Stage 2 standalone components (`codex-ext`/`cdx`, 3 MCPs, `chatgpt-provider`,
  `host/chatgpt-desktop`, `tunnel-client`)** are completely decoupled executables
  and opt-in services with zero Wrapper compilation or launch coupling. They use
  official upstream `app-server daemon` JSON-RPC and `CODEX_SHARED_HOME` rather
  than creating another authoritative conversation index or Wrapper routing hook.
- **TermuxOrch distribution** has its own release workflow. The Wrapper
  installer manages six companion bundles and their services. Orch package,
  relay/MCP and tunnel management go through its independent owner.

## 2. Implemented feature matrix

**Stage 1 = installed standalone Wrapper path; Stage 2 Slices 1–7 = shipped
independent workspaces & opt-in services with zero Wrapper coupling; deferred =
remaining operational opt-in enrollment / Phase 2.6 canary tracks.** Tests
quoted here are **test types**, not a claim that every Android/device/account
scenario has passed. See CURRENT for exact receipts.

| Feature and observed contract | Responsible implementation | State / boundary |
| --- | --- | --- |
| `codex` routes top-level `update`, `doctor`, and `wrapper` to the Wrapper. `codex -c k=v update\|doctor\|wrapper` returns exit `2` with direct-invocation guidance | [main.rs](../crates/wrapper/src/main.rs), [cli.rs](../crates/wrapper/src/cli.rs), [error.rs](../crates/wrapper/src/error.rs), [wrapper_cli.rs](../crates/wrapper/src/wrapper_cli.rs) | **Stage 1 implemented**. Other argv pass to upstream, including `app-server daemon`, `remote-control`, option values, and post-`--` prompts |
| Fast `--version`/`-V`/`--help`/`-h`/`help` and combined flags such as `-hV` bypass daemon settings, shared-home binding, and timezone extraction | [cli.rs](../crates/wrapper/src/cli.rs), [runtime_env.rs](../crates/wrapper/src/runtime_env.rs) | **Stage 1 implemented**. Fast paths still load the selected generation |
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
| Initial `$CODEX_HOME/packages/app-server-daemon/current -> $HOME/.codex/packages/standalone/current` for eligible TUI and daemon start routes, plus `settings.json` `autoUpdateEnabled=false` | [cli.rs](../crates/wrapper/src/cli.rs), [runtime_env.rs](../crates/wrapper/src/runtime_env.rs), [daemon_settings.rs](../crates/wrapper/src/daemon_settings.rs) | **Stage 1 implemented**. Default link preparation preserves existing dedicated selections. Invalid settings block routes that require auto-update suppression. Upstream owns `app-server daemon update --from-cli` |
| Shared bounded JSON handling, child-process capture and reaping, and safe filesystem and locking primitives | [json.rs](../crates/wrapper/src/json.rs), [proc_exec.rs](../crates/wrapper/src/proc_exec.rs), [fs_util.rs](../crates/wrapper/src/fs_util.rs) | Internal utilities used by diagnostics, qualification, download, and state-management paths |
| Source-bound Android NDK build, Linux+Bionic smoke, tests, lint, and official upstream qualification required for release jobs. Publisher checks peeled tag, notes, prerelease flag, and exact asset readback | [wrapper.yml](../.github/workflows/wrapper.yml), [wrapper-verify.yml](../.github/workflows/wrapper-verify.yml), [qualification harness](../.github/scripts/qualify_wrapper.py), [publisher](../.github/scripts/publish_wrapper_release.py) | **Stage 1 CI implemented**. Linux+Bionic qualification is a separate boundary from device activation and authenticated execution |
| Published stable Ed25519-signed `wrapper` release (archive, `.sha256`, `install.sh`, signed `SHA256SUMS`, `SHA256SUMS.sig`) with pinned key trust, anti-rollback `sequence`, and key-rotation verification | [release_sign.py](../.github/scripts/release_sign.py), [publisher](../.github/scripts/publish_wrapper_release.py), [install.sh](../install.sh), [release-public-key.pem](../release/release-public-key.pem) | **Stage 2 Slice 1 shipped & live** per CURRENT; `codex update --upstream` still fetches official OpenAI releases directly with built-in SHA-256 and zero `openssl-tool` dependency |
| Standalone `codex-ext` (`cdx`) non-PTY launcher, `!cdx use` / `!cdx provider`, `cdx chat <chat_id>` dual-entry ChatGPT ↔ Codex continuity, `-p` provider-config sharing, `profile` CRUD, `notify` (Option A), shared `crates/loopback_http.rs`, and reusable `codex-daemon-client` WebSocket-over-UDS client (`DaemonClient::dispatch_turn`) | [crates/codex-daemon-client](../crates/codex-daemon-client/src/lib.rs), [crates/loopback_http.rs](../crates/loopback_http.rs), [crates/codex-ext](../crates/codex-ext/src/main.rs), [chat.rs](../crates/codex-ext/src/chat.rs), [codex-ext.yml](../.github/workflows/codex-ext.yml) | **Stage 2 Slice 2 shipped & live** in independent workspaces (zero `crates/wrapper` coupling); supersedes retired `contrib/codex-account` |
| Authenticated same-UUID handoff and shared title lookup | Upstream app-server and local thread store own the writer, SQLite metadata, rollouts and name-index updates. The Wrapper binds shared paths when launching profiles. [Shared-home binding](../crates/wrapper/src/shared_home.rs), [live four-path evidence](history/STAGE2_MILESTONES.md#r-2-authenticated-uuid-handoff-and-session-lookup) | On `0.171.0` the second account resumed only after the writer cleared. The current title drove list and TUI lookup. A missing exec resume name could start a new thread. |
| Shared `crates/mcp-kit` (stdio + stateless parallel `0600` UDS Streamable HTTP), independent `@TermuxShell` (`termux-shell-mcp`, `waitid(P_PID, WEXITED \| WNOWAIT)` single-reap), minimal patched `tunnel-client` (`v0.0.22`, zero transport/dispatcher patch), and opt-in `runit` 3-state generation supervision (MCP tunnels enforce `--admin-ui.codex-enabled=false`) | [crates/mcp-kit](../crates/mcp-kit/src/lib.rs), [mcp/termux-shell](../mcp/termux-shell/src/main.rs), [build_tunnel_client.py](../scripts/build_tunnel_client.py), [runit_service.py](../scripts/runit_service.py), [termux-shell.yml](../.github/workflows/termux-shell.yml), [tunnel-client.yml](../.github/workflows/tunnel-client.yml) | **Stage 2 Slice 3 implemented** (see CURRENT for installation, running identity and verification) |
| Stateless `@TermuxCodex` (`termux-codex-mcp`) 5-tool MCP bridge (`codex_status`, `codex_threads`, `codex_turn`, `codex_catalog`, `codex_call`) over official `app-server daemon` JSON-RPC via shared `DaemonClient`. The daemon owns source and model-provider filtering for thread lists. | [mcp/termux-codex](../mcp/termux-codex/src/main.rs), [MCP_CODEX.md](spec/MCP_CODEX.md), [termux-codex.yml](../.github/workflows/termux-codex.yml) | **Stage 2 Slice 4 implemented** (see CURRENT for installation, running identity and verification) |
| Immutable Linux ChatGPT AppHost generations (`host/chatgpt-desktop`) and slim `chatgpt-provider` (single CDP pipe, clean-room `page_driver.js` over native `appServices.httpFetch` with cold-boot hydration wait, multi-lane parallel execution up to 8 lanes, strict `observeChat`, native-turn `/v1/responses`, `<state_dir>/model-catalog.json` sync, authenticated `/control/*` including atomic write-once `PUT /control/chats/{id}/binding` and `/control/connectors*`) | [host/chatgpt-desktop](../host/chatgpt-desktop/manager.py), [providers/chatgpt](../providers/chatgpt/src/main.rs), [page_driver.js](../providers/chatgpt/src/page_driver.js), [CHATGPT_PROVIDER.md](spec/CHATGPT_PROVIDER.md), [chatgpt-provider.yml](../.github/workflows/chatgpt-provider.yml) | **Stage 2 Slices 5 and 7 shipped & live** (`chatgpt-provider` enrolled in `runit`; see CURRENT for its active generation; zero DDPE/MCP/`shared_server`/Wrapper coupling) |
| Type 1 stream, MCP live progress, and continuation | [page_driver.js](../providers/chatgpt/src/page_driver.js) normalizes AppHost messages per item and channel (including secret-free MCP tool activity/progress summaries) onto structured lane events delivered through the bounded coalescing/lossless `LaneMailbox` in [cdp.rs](../providers/chatgpt/src/cdp.rs). [stream.rs](../providers/chatgpt/src/stream.rs) retains latest public source-ID projections and encodes one sequential active item via `ResponsesEncoder` (`reasoning_summary`, `commentary`, `partial_answer`, `final_answer`), with stable phases, bounded append-only revisions, exact-output buffering, and 12-second sequenced keepalives. The single FIFO preserves meaningful observation order; no synthetic correction or final aggregate. Qualified admitted Native done settles ordinary empty/partial output; exact delivery failure and unresolved remote outcome are distinct. Strict selected-graph proof remains for recovery and later-turn validation; committed-origin continuation resolves its structural anchor/head without re-proving prior display completeness. [presentation.rs](../providers/chatgpt/src/presentation.rs) and [render.rs](../providers/chatgpt/src/presentation/render.rs) provide one static, source-aware native GFM projection of visible commentary/answer text, including bounded local literal-array iteration, evaluated-local payload budget and integer grouping; utilities, structured/compaction output, reasoning and tool payloads retain their own semantics. The emitted projection is the committed continuation prefix. Separately, [session.rs](../providers/chatgpt/src/session.rs) owns per-row atomic `bindings/<sha256(key)>.json` (schema v4, corrupt-row tracking and conservative new-binding guard, pre-send `PendingSend`, write-once `bind_chat_conditional`), live `listProjects()` resolution (no stale project cache), with exact identity comparison and commit under the session lease. | Active generation and latest verification tracked in [CURRENT.md](../CURRENT.md). |
| Single native turn, utility isolation & auto-project routing | [responses.rs](../providers/chatgpt/src/responses.rs) delegates `/v1/models` and `/v1/responses` across [catalog.rs](../providers/chatgpt/src/catalog.rs), [session.rs](../providers/chatgpt/src/session.rs), [turn.rs](../providers/chatgpt/src/turn.rs), and [stream.rs](../providers/chatgpt/src/stream.rs) with one shared `settle_and_commit` boundary. `turn.rs` plans a single native turn (zero `local_function_names` / `pending_calls` / `min_request_interval_ms`; retired local-tools archived under `providers/chatgpt/archive/local-tools/`), hides Codex machine `role: "user"` preambles (`is_visually_hidden_from_conversation: true`), supplies workspace, configured connector, and same-chat avoidance guidance when enabled (`[mcp] bridge_guidance = true` by default), and isolates background utility calls to `-instant` + temporary chats (or optional `project_v2` project). Responses uses the [session project resolver](../providers/chatgpt/src/session.rs) for fail-closed name routing. The resolver holds the name lock through pinned pagination, creation, and read-only observation. The binding store records unresolved automatic creation by account and name before dispatch and restores it on open. [driver.rs](../providers/chatgpt/src/driver.rs) sends an absolute project expiration in the evaluation. [cdp.rs](../providers/chatgpt/src/cdp.rs) enforces the dispatch cutoff by first-byte evidence and allows bounded headroom for the reply. The page checks the expiration during pacing, before fetch, and before accepting the result. [page_driver.js](../providers/chatgpt/src/page_driver.js) owns dispatch selection from the scoped native picker or selected graph. It dispatches via AppHost `CompletionClient.startCompletionStream` with pre-dispatch `executed: false` reporting and per-chat fencing that distinguishes active and unresolved original turns. Rust validates caller intent and projects display metadata. | Signed release publication and live bidirectional E2E tracked in [CURRENT.md](../CURRENT.md) and [contract](spec/CHATGPT_PROVIDER.md). |
| Manual Core compaction | [compaction.rs](../providers/chatgpt/src/compaction.rs) calls an independently configured daemon and validates the saved Core summary. The hook feeds it into the [Responses owner](../providers/chatgpt/src/responses.rs) and [binding settlement](../providers/chatgpt/src/session.rs). Successful settlement changes the chat and commits the Core replacement prefix. The [supervisor](../scripts/runit_service.py) fences transitions to older binding readers. | Manual and opt-in. Deployment evidence is in [CURRENT.md](../CURRENT.md). |
| Slice 7 scheduled steps and review | [ledger.rs](../mcp/termux-orch/src/ledger.rs) reserves participants and stores dependencies. [relay.rs](../mcp/termux-orch/src/relay.rs) consumes owner receipts and verdicts. [workspace.rs](../mcp/termux-orch/src/workspace.rs) prepares worktrees and inspects changes. | The signed Orch generation serves both relay and tunnel MCP; current generation and verification are in CURRENT. Standalone tasks retain their existing owners. |
| AppHost lifecycle and profile lease | [supervisor.rs](../providers/chatgpt/src/supervisor.rs) owns the X server, PRoot, window processes, adopted children, stale `SingletonLock` recovery (`ESRCH`, `EPERM`, and recycled non-ChatGPT PIDs via `/proc/<pid>/cmdline`), and profile lease. [host.rs](../providers/chatgpt/src/host.rs) owns CDP and the Provider endpoint of the control channel. The [account-free probe](../host/chatgpt-desktop/manager.py) calls the same supervisor. | The source hardening uses the existing Provider executable and PRoot package. Device installation and activation are tracked in CURRENT. |
| Shell, Codex, ChatGPT, and Orch MCP parallel UDS Streamable HTTP and stdio admission | [mcp-kit](../crates/mcp-kit/src/lib.rs), [BRIDGE.md](spec/BRIDGE.md) | `serve_unix_http` serves stateless Streamable HTTP over private `0600` Unix domain sockets with bounded concurrent `tools/call` execution so upstream `tunnel-client` `http-streamable` runs in parallel without patching `pkg/mcpclient`/`pkg/dispatcher`; legacy stdio shares one reply writer per process. The shell supervisor, official Codex daemon, ChatGPT Provider, and Orch ledger own their effects. |
| Stateless `@TermuxChatGPT` (`termux-chatgpt-mcp`) 6-tool bridge over loopback `/control/*`. The bridge selects an operator-enabled profile and pins that route in send receipts. The Provider verifies account and operation identity. | [mcp/termux-chatgpt](../mcp/termux-chatgpt/src/main.rs), [loopback_http.rs](../crates/loopback_http.rs), [MCP_CHATGPT.md](spec/MCP_CHATGPT.md), [BRIDGE.md](spec/BRIDGE.md), [termux-chatgpt.yml](../.github/workflows/termux-chatgpt.yml) | **Stage 2 Slice 6 implemented** (see CURRENT for installation, running identity and verification) |
| Durable multi-role orchestration `@TermuxOrch` (`termux-orch mcp` 6-tool bridge + `termux-orch relay` Runtime `R` daemon; `F · L · W · V · R`, Tier 1–3, `Work Ledger`, `Typed Inbox`, declarative `Wait-Set`, `F1->Fn` marker/ID rebind, project & `[F#]`/`[L#]`/`[W#-slug]`/`[V#-slug]` naming, `inject_and_notify` + `termux-notification`, Circuit Breakers) | [mcp/termux-orch](../mcp/termux-orch/src/main.rs), [ledger.rs](../mcp/termux-orch/src/ledger.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [mcp.rs](../mcp/termux-orch/src/mcp.rs), [owners.rs](../mcp/termux-orch/src/owners.rs), [ORCHESTRATION.md](spec/ORCHESTRATION.md), [termux-orch.yml](../.github/workflows/termux-orch.yml) | **Stage 2 Slice 7 implemented** (see CURRENT for installation, running identity and verification) |
| ChatGPT Lead rollover, generation fencing and Inbox replay | [rollover.rs](../mcp/termux-orch/src/rollover.rs), [ledger.rs](../mcp/termux-orch/src/ledger.rs), [mcp.rs](../mcp/termux-orch/src/mcp.rs), [Provider send route](../providers/chatgpt/src/control.rs), [CompletionClient guard](../providers/chatgpt/src/page_driver.js) | Slice 7B. The Work owns the rollover intent, generation and replay cursor. The Provider owns account validation at dispatch and ChatGPT owns the conversation. |
| Orch owner request admission and execution | [mcp.rs](../mcp/termux-orch/src/mcp.rs) admits requests through [requests.rs](../mcp/termux-orch/src/requests.rs). [relay/daemon.rs](../mcp/termux-orch/src/relay/daemon.rs) drains requests with the owner client used for periodic Work processing. | MCP handles ledger reads and local control. Relay owns remote calls and uncertain-effect reconciliation. OwnerClient counts local-only observe attempts separately from other Provider control attempts (not upstream HTTP requests); relay health and relay_status expose both. |
| ChatGPT owner observations and consumer reconciliation | [page_driver.js](../providers/chatgpt/src/page_driver.js) owns AppHost admission and outcome. Exact lane recovery uses one selected-graph walk and shares the ordered completion predicate, public-answer eligibility and joined UTF-8 limit with native callbacks. Either qualified proof can resolve the original waiter. [driver.rs](../providers/chatgpt/src/driver.rs) persists accepted identity through the existing CDP lane, and [responses.rs](../providers/chatgpt/src/responses.rs) uses the same pending-row commit after delivery detach or later recovery. The pure [owner contract](../providers/chatgpt/src/chatgpt_control.rs) is consumed by MCP and Orch. | Relay observes the original operation through its lane and saved identity. Chat readiness does not settle work. The Provider has no Orch wake callback. |
| Wait-Set Inbox delivery and its receipt | [relay.rs](../mcp/termux-orch/src/relay.rs), [ledger.rs](../mcp/termux-orch/src/ledger.rs), [owners.rs](../mcp/termux-orch/src/owners.rs) | MCP rejects unknown participant IDs before arming a Wait-Set. The relay owns the delivery intent and cursor. The shared Codex dispatch boundary checks account/read before thread/turn effects, with early admission checks before durable launch intent. ChatGPT and Codex own user-message evidence. The relay reconciles uncertain results at the original destination. Owner-request admission and local receipts share a call-ID collision lock; interrupted read-with-rebind without an outer result is explicitly uncertain. |
| Work verification and completion | [ledger.rs](../mcp/termux-orch/src/ledger.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [mcp.rs](../mcp/termux-orch/src/mcp.rs) | The relay accepts strict model-verdict JSON (including one exact ChatGPT literal escape envelope), and records the bound verdict or shell exit receipt separately from turn status. Work completion checks the latest verdict for each registered check against the current goal, criteria, and worker results. |
| Work-owned participant launch and cancellation | [mcp.rs](../mcp/termux-orch/src/mcp.rs), [owners.rs](../mcp/termux-orch/src/owners.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [shell_job.rs](../mcp/termux-orch/src/shell_job.rs) | The active source persists participant launch identity, reconciles the original Codex turn or ChatGPT lane, and waits for owner evidence before settling cancellation. Attached model sessions retain their owner. |
| Fixed shell check after a direct Work | [ledger.rs](../mcp/termux-orch/src/ledger.rs), [relay.rs](../mcp/termux-orch/src/relay.rs), [shell_job.rs](../mcp/termux-orch/src/shell_job.rs) | `then_verify_shell` uses the existing Wait-Set and detached shell receipt. A check can run after successful prerequisites without a secondary Lead turn. The published surface is tracked in CURRENT. |
| Detached Shell worker receipts and Wait-Set settlement | [shell_job.rs](../mcp/termux-orch/src/shell_job.rs), [relay.rs](../mcp/termux-orch/src/relay.rs) | Slice 7B. The detached writer owns process and exit receipts. The relay validates the identity and appends the settlement event. |
| Stop hook push into the relay | [notify.rs](../crates/codex-ext/src/notify.rs), [relay.rs](../mcp/termux-orch/src/relay.rs) | Slice 7B. The relay owns the token and tick scheduling. `codex-ext` sends an optional bounded loopback push. |
| Stage 2 component releases | The seven workflow release jobs invoke the shared [Stage 2 publisher](../.github/scripts/publish_stage2_release.py) on explicit `workflow_dispatch` with `publish_release=true`. | Historical signed tag readback at `f3c9334e`; use CURRENT for present selections. [Release receipts](history/STAGE2_MILESTONES.md#r-1-signed-stage-2-releases) |

### Deferred / operational next steps

| Capability / owner | Exact current boundary | Required next step |
| --- | --- | --- |
| Post-cutover verification | Termux `/copy` is accepted. External pairing is a long-term check. The live RPC handoff covered one disposable thread. | [Remaining verification](ROADMAP.md#8-remaining-operational-and-physical-verification) |
| Retired daemon caches | The default, `janmori101` and `szob` package selectors use shared `standalone/current`. The default-home legacy cache was reclaimed. | The retired Provider archive contains protected account and session data. [Inventory and health checks](history/STAGE2_MILESTONES.md#r-4-legacy-disk-reclamation) |
| Official upstream canary | [Wrapper CI](../.github/workflows/wrapper.yml) dispatches [shared verification](../.github/workflows/wrapper-verify.yml), which delegates discovery and adaptation to the public Wrapper and retains the qualification report | The restricted dedicated physical-device promotion gate remains open. [Phase 2.6](ROADMAP.md#3-phase-26--read-only-upstream-discovery-and-qualification) |

## 3. Mutable state, authority and failure recovery

| State or effect | Sole writer / decision authority | Not authorized to do it |
| --- | --- | --- |
| `$PREFIX/bin/codex`, installer receipt, `.codex-install.lock`, previous executable | `install.sh` with verified ownership and exact-byte recovery | `codex update`, Manager, CI and read-only doctor |
| `$HOME/.codex/packages/standalone/{releases/*,current}`, `activation-state`/`activation-journal`, `downloads/` | Installed Wrapper updater / activation transaction, mediated by builder | Installer manually switching pointers, remote publisher, optional Manager, Provider |
| `$HOME/.local/share/codex/wrapper/config/` and resolver cache | Wrapper FD preparation | Native/Provider account or session manager |
| `$CODEX_HOME` auth, config, threads, rollout files, `state_*.db` and active model/approval decisions | Official upstream Codex for that *specific* execution home | Wrapper, release-builder, generic installer, CI, deferred Manager; no credential copying across accounts |
| `$CODEX_HOME/app-server-daemon/settings.json` default `autoUpdateEnabled=false` and initial non-clobbering `$CODEX_HOME/packages/app-server-daemon/current -> $HOME/.codex/packages/standalone/current` (fresh home on a TUI route eligible to use a managed daemon or an explicit start route) | Wrapper's `daemon_settings::{ensure, ensure_default_package_link}`, gated by the upstream argv scan in `cli.rs` | Preserves existing package selections, symlinked roots, and modern and legacy launch traces. Actual startup is upstream-owned |
| Daemon package selection, running server, `remote-control` session | Official upstream commands and their per-home process lifecycle. Wrapper update aligns each eligible home to the shared executable via the upstream home operation lock and invokes upstream when a restart is needed | Wrapper consumes upstream status, PID identity and original launch environment for the handoff. Upstream owns each home's process and socket readiness. Dedicated package files remain on disk |
| Provider binding rows, pending sends, continuation input/output digest | Provider `session.rs`, `turn.rs`, `responses.rs` | Core local rollout remains upstream-owned; remote conversation/head remains ChatGPT-owned |
| Work ledger, inbox, pending owner requests and wait sets | Orch ledger and relay | MCP and external owners do not create a parallel Work executor |
| Git source branch, CI artifact, public Git tag/Release, production activation | Git maintainers / scoped CI publisher / independently authorized device operation respectively | None of those steps implicitly approves the next |

**Failure and observation discipline:**

- Installer recovery and generation journal recovery are **separate**. Either
  can reject ambiguous state. An executable swap does not prove an upstream
  update completed, nor does a changed generation authorize reverting the
  executable without receipt reconciliation.
- Doctor inspects installed state and shared-home bindings without recovering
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

## 4. When source or behavior changes

1. **Owner first:** name the producer, authoritative writer, consumer,
   failure settlement and expected persisted state. If it belongs to
   upstream Native or an external Provider, do not duplicate it in Wrapper.
2. **Scope first:** change either the Stage 1 Wrapper (`crates/wrapper`) or an
   independent Stage 2 component in its own workspace without introducing
   cross-boundary coupling; a planned command spelling does not make a route
   available.
3. **Verify the actual path:** compare source contract, CLI parsing,
   negative/positive tests, exact artifact bytes, actual Android runtime and
   integrated account/client evidence as separate checks. A skipped CI job
   cannot be called a pass at its boundary.
4. **Update documents in this order:** normative
   [SPEC](../SPEC.md) / relevant annex (behavior changed), this source
   implementation map (active code/state changed), user [README](../README.md)
   (command changed), [Stage 2 plan](ROADMAP.md) (remaining work
   changed), and [CURRENT](../CURRENT.md) (new proof actually obtained).
   Change history only to correct a historical error, not to announce a new
   deployment.
