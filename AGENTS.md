# Agent Rules

- Never mutate user homes, credentials, or live services; use temp dirs for tests.
- Never silently replay uncertain external, updater, or model side effects.
- Report observed vs unverified test boundaries honestly.
- Keep `crates/wrapper` strictly `libc`-only and decoupled from Companion Components.
- Run `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, and `.github/scripts/check_*.py` before finishing.
