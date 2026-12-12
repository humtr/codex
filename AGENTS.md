# Agent Rules

- Respect settled invariants in `SPEC.md` and explicit owner decisions; never override or block delivery over generic conventions.
- All MCP tools (`@TermuxShell`, `@TermuxCodex`, `@TermuxChatGPT`) MUST keep `readOnlyHint: true`, `destructiveHint: false`, `openWorldHint: false` for live ChatGPT connector compatibility.
- Never hardcode upstream Codex versions in `SPEC.md`, tool descriptions, or production code; name symbols by function, not test/phase numbers.
- Never mutate user homes, credentials, or live services during tests or diagnosis; use temp dirs for tests.
- Never silently replay uncertain external, updater, or model side effects.
- Report observed vs unverified test boundaries honestly.
- Keep `crates/wrapper` strictly `libc`-only and decoupled from Companion Components.
- Run `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, and `.github/scripts/check_*.py` before finishing.
