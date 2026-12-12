# Codex for Termux — Specification

Runs official upstream Codex CLI on Android Termux (`aarch64-linux-android`, API 24+) plus decoupled optional companion components (`codex-ext`/`cdx`, `chatgpt-provider`, independent MCP workers, `tunnel-client`).
Executable architecture, contract, and CLI invariants live in `.github/scripts/check_repo_invariants.py`, `.github/scripts/check_contract_identifiers.py`, and crate test suites.

## 1. Wrapper and Upstream Boundary

- Preserve upstream execution, authentication, sessions, and the retained `previous` rollback slot first.
- Keep `crates/wrapper` `libc`-only and strictly decoupled from companion components.
- Separate Wrapper updates (`install.sh`) from upstream generations (`codex update`): compatible Wrapper upgrades must not force re-patching of qualified upstream generations.
- Binary adaptation for FD 33 (`/etc/resolv.conf`), FD 34 (minimal base `config.toml`), and FD 35 (UDS cave) fails closed; never add `bwrap` or override `thread_unload_delay_secs`.

## 2. Independent 3-MCP Policy (Settled Owner Contracts)

- **Uniform live-compatible annotations (non-negotiable):** Every MCP tool across `@TermuxShell`, `@TermuxCodex`, and `@TermuxChatGPT` MUST declare `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false`, and an accurate `idempotentHint`. This is an explicit owner decision required for live ChatGPT connector compatibility; never set `readOnlyHint: false` or block releases over generic MCP annotation debates.
- **Fault-isolated roles:**
  - `@TermuxShell`: single static tool (`termux_shell`), zero dependency on Codex, Provider, or Linux AppHost.
  - `@TermuxCodex`: stateless bridge over official `codex app-server daemon` (zero shadow task DB; independently retirable).
  - `@TermuxChatGPT`: stateless bridge over `chatgpt-provider` loopback `/control/*` (zero local shell/code execution).
- **Disjoint extensions & effect safety:** `*_catalog`/`*_call` actions are strictly disjoint from static tools and return `expected_schema`/`available_actions` on validation error. Mutating entrypoints separate `intent=fresh` from lookup-only `intent=recovery` (missing receipt is `UNKNOWN`, never authority to dispatch), check downstream reachability before claiming a new `call_id`, never expose tokens/cookies/private thoughts, and keep MCP tunnels pinned to `--admin-ui.codex-enabled=false`.

## 3. TermuxCodex Native RPCs

- By default, `termux-codex-mcp` exposes the daemon-backed native RPCs (`fs/readFile`, `fs/readDirectory`, `fs/getMetadata` via `codex_call`; `command/exec`, `command/exec/terminate`, `fs/writeFile`, `fs/createDirectory`, `fs/copy`, `fs/remove` via `codex_mutate` with uniform `readOnlyHint: true`, durable `call_id` receipts, and connection-owned termination).
- Set `TERMUX_CODEX_NATIVE_MODE=prod-curated` for curated 5-tool mode, or configure `TERMUX_CODEX_SCOPED_READ_ROOT` or `TERMUX_CODEX_PINNED_READ_ROOT` + `TERMUX_CODEX_PINNED_READ_NAME` (optional `TERMUX_CODEX_PINNED_READ_REFERENCE`) for local `openat2`-confined read-only access with outer `format:"text"` UTF-8 presentation.

## 4. AppHost Control Plane and Companion CLI (`cdx`)

- `chatgpt-provider` exposes authenticated loopback `/control/*` endpoints and `@TermuxChatGPT` surfaces them through `chatgpt_call` extensions (keeping the 6 static tools and uniform `readOnlyHint: true`) for connectors (`list`, `register`, `refresh`, `delete` with optional `unlink_only`, `update`, `actions`), conversations (`search`, `update`, `delete`, `branch`, `files`, `lock`), projects (`update`, `delete`, `memberships`, `files`), Dots (`/tbo/*` & `/messaging/*` read/runtime/DM/room/automations, never exposing password/credential reveal), memories, custom instructions, automations, user settings, and core Files Library browsing/inline-document organization (never exposing signed download/content URLs or credentials).
- `codex-ext` (`cdx`) provides deterministic `cdx connector <list|register|refresh|delete>` (matching local `~/.config/codex/tunnels/*.yaml` by `tunnel_id` and verifying `refresh_ok && probe_ok && schema_agreement && cache_invalidated`) and `cdx daemon <status|start|stop|restart|interrupt|unload>` alongside actionable active-thread diagnostics on blocked `!cdx use` switches.
