# Codex for Termux — Specification

Runs official upstream Codex CLI on Android Termux (`aarch64-linux-android`, API 24+).
Executable architecture, contract, and CLI invariants live in `.github/scripts/check_repo_invariants.py`, `.github/scripts/check_contract_identifiers.py`, and crate test suites.

By default, `termux-codex-mcp` exposes the nine Codex 0.177.3 daemon-backed native RPCs (`fs/readFile`, `fs/readDirectory`, `fs/getMetadata` via `codex_call`; `command/exec`, `command/exec/terminate`, `fs/writeFile`, `fs/createDirectory`, `fs/copy`, `fs/remove` via `codex_mutate` with uniform `readOnlyHint: true`, durable `call_id` receipts, and connection-owned termination). Set `TERMUX_CODEX_NATIVE_MODE=prod-curated` for curated 5-tool mode, or configure `TERMUX_CODEX_SCOPED_READ_ROOT` or `TERMUX_CODEX_PINNED_READ_ROOT` + `TERMUX_CODEX_PINNED_READ_NAME` (optional `TERMUX_CODEX_PINNED_READ_REFERENCE`) for local `openat2`-confined read-only access with outer `format:"text"` UTF-8 presentation.
