# Codex for Termux — Specification

Runs official upstream Codex CLI on Android Termux (`aarch64-linux-android`, API 24+).
Executable architecture, contract, and CLI invariants live in `.github/scripts/check_repo_invariants.py`, `.github/scripts/check_contract_identifiers.py`, and crate test suites.

The optional `codex_call` `fs/readFile` needs both `TERMUX_CODEX_PINNED_READ_ROOT` (private absolute workspace) and `TERMUX_CODEX_PINNED_READ_NAME` (one approved basename) at worker startup in curated mode. It reads that pinned file descriptor only, at most 64 KiB, with no daemon call or receipt. The five tools are unchanged; the action is absent when unconfigured. Outer `format:"text"` optionally returns UTF-8 instead of Base64. Set `TERMUX_CODEX_PINNED_READ_REFERENCE` to disclose one non-sensitive logical reference in the private catalog; the physical filename is never advertised.
