# Codex for Termux

Termux Wrapper for official upstream OpenAI Codex CLI on Android AArch64 (`aarch64-linux-android`, API 24+), plus optional Companion Components (`codex-ext`/`cdx`, `chatgpt-provider`, independent MCP workers, `tunnel-client`).

## Requirements

```sh
pkg install curl gzip
```

`install.sh` uses `sha256sum` (`coreutils`) and `openssl` (`openssl-tool`) to verify signed GitHub Release manifests. Ordinary `codex update --upstream` uses built-in SHA-256 and needs no `openssl-tool`.

## Install

```sh
# From signed GitHub Release
curl -fsSL https://github.com/humtr/codex/releases/download/wrapper/install.sh | sh

# From local checkout or binary
./install.sh --build
./install.sh --binary ./target/release/codex
```

## Core Commands

```sh
codex                                 # Launch official upstream Codex on Termux
codex update --upstream               # Fetch, verify, adapt, and activate latest upstream Codex
codex update --version <X.Y.Z>        # Install a specific upstream version
codex update --path <ARCHIVE_OR_DIR>  # Offline install from archive or prepared generation
codex update --check [--json]         # Read-only release metadata check
codex update --verify [--json]        # Read-only offline generation integrity check
codex update --rollback               # Roll back to previous generation
codex doctor                          # Upstream diagnostics
```

## Local Development & Verification

The root `cargo test --workspace` checks only the Termux Wrapper and release-builder; use the changed Companion Component’s existing CI commands for its checks.

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
python3 .github/scripts/check_repo_invariants.py
python3 .github/scripts/check_contract_identifiers.py
python3 .github/scripts/check_delivery_paths.py
python3 .github/scripts/check_doc_links.py
```
