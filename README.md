# Codex for Termux

This repository is the clean rewrite of the Termux compatibility layer for the
upstream Codex CLI.

**Keeping up with upstream is a permanent product requirement.** This wrapper
continues to adopt official stable Codex releases and their features. We adapt
the Termux layer, remove local code superseded by upstream and improve the
existing automated upgrade path. Compatibility failures require repair; the
current working release remains available until the next is qualified. This
applies to future releases as well as the current target. See the
[continuous upstream adoption invariant](SPEC.md#2-continuous-upstream-adoption).

The product has one public command, `codex`, built in two decoupled stages:

- **Stage 1 (active standalone Wrapper):** a standalone Rust Wrapper (`crates/wrapper`)
  and adaptive builder (`crates/release-builder`) with zero external crate dependencies
  beyond `libc` that provides Termux runtime compatibility (FD 33/34/35, wrapper `config.toml`,
  timezone TZif, TLS certs, browser helpers, sandbox guard, `app-server daemon` &
  `remote-control` passthrough), `codex update [--upstream] [--version <M.m.p>] [--force-rebuild] | --path <FILE_OR_DIR> | --rollback`,
  `codex doctor [--color | --json]`, and `codex wrapper status [--verify] [--json]`.
- **Stage 2 (decoupled standalone tools & services):** lightweight `SHA256SUMS.sig`
  Ed25519 signed releases, standalone `codex-ext` (`cdx`) for profiles/notifications/switching,
  independent MCP servers (`@TermuxShell`, `@TermuxCodex`, `@TermuxChatGPT`),
  multi-lane `chatgpt-provider` + `host/chatgpt-desktop`, `transport/tunnel-client`,
  and optional durable orchestration (`@TermuxOrch`), all separate from the
  `codex` binary. See the
  [architecture and ownership map](docs/ARCHITECTURE.md),
  [current evidence](CURRENT.md) and [roadmap](docs/ROADMAP.md).

For related `@TermuxOrch` Works, pass the same `project_scope` such as
`humtr/codex`. Set `project_name: "Wrapper"` on the first Work if you want a
shorter display name. Add `@branch` to the scope for a separate branch project.
Set `session_prefixes` to customize the role prefixes for each Work.
[Project and session naming](docs/spec/ORCHESTRATION.md#3-project-organization-and-consistent-session-naming)

To make the optional local Orch tools available in a selected Codex profile,
run `codex mcp add termux-orch -- termux-orch mcp` with that profile's
`CODEX_HOME`. This applies to both `codex` and `codex -p chatgpt`. Use
`codex mcp list` to check the registration. In ChatGPT, use the configured
`@TermuxOrch` connector. Ask for the desired outcome in ordinary language.
The model selects tools based on what the session can finish itself. Once it
delegates a fixed sequence, Orch can launch the remaining shell steps and
deliver the result even if the conversation closes.
Owner operations return `state: queued` with an `operation_id`. Use
`orch_call(operation_status)` to read the settled receipt before using its
Work or participant IDs. Retry an interrupted connection with the original
`call_id` and payload.

ChatGPT sends use one account-scoped model/effort resolver under the
[Provider contract](docs/spec/CHATGPT_PROVIDER.md#21-model-and-effort-selection-authority).
It preserves explicit choices and existing sessions; new independent sessions
follow the latest eligible full non-Pro reasoning model and highest supported
effort unless deliberately pinned. The implementation and its scoped wire
checks are present. Actual picker/engine selection, automatic Front delivery
and broader cross-entrypoint behavior retain separate qualification limits.
Use an authorized explicit model/effort where supported; use notification-only
Front reporting when the existing picker cannot be established. Never infer
selection from reply text or replay an uncertain send. See [current evidence](CURRENT.md),
[open boundaries](docs/ROADMAP.md) and [Orch delivery](docs/spec/ORCHESTRATION.md).

With `codex -p chatgpt`, public progress messages and reasoning summaries can
appear while the Native turn is running. The Provider holds the final answer
until Native completion and validation, then sends it last so the CLI's final
message and `-o` output file contain the answer. This means the first final-answer
text appears later than progress. Content repeated across a progress message
and the final answer is retained. This describes the implemented delivery
order. The current producer also classifies each complete Native snapshot once,
replaces an unpublished Answer when its content or kind changes, and exposes
only released text/identity through direct send, observe and stop. The earlier
C84 intermediate failed its first ordinary long-task gate despite successful
activation and HTTP readiness. The source repair is now active in the signed
C85 runtime. Its first actual long task passed exact Native-body→settled renderer→
Core final/last/task_complete/`-o` equality. Actual C85→R83→C85 transitions
and both exact historical cold recoveries also passed. A distinct next user
in the same conversation then passed exact 11,158-byte delivery and the
specific parent/input/turn chain. This scoped result does not qualify general
head identity, multiple-Answer cold recovery or original complete Responses
JSON/SSE replay after cache omission. See the exact evidence and retained
limits in [CURRENT](CURRENT.md#current-live-operating-snapshot).

For a project that routinely needs background execution, add a short routing
rule to its local Codex instructions. Have the model use the registered
`termux-orch` MCP when the user asks for work to continue after the session
closes, and have it discover `orch_work` through Code Mode when tools are
deferred. For a fixed sequence, have it register one plan with dependent steps
and return the receipt promptly. Ordinary questions can still be answered in
the current session.

For an isolated test set `ORCH_STATE_DIR` and `ORCH_RECEIPT_DIR` on the MCP
registration with `--env`, and use the same state and receipt directories for its relay.
The Codex MCP process may drop variables from the interactive shell's
environment.

The account-free ChatGPT Desktop boot probe uses the AppHost supervisor from
the matching `chatgpt-provider` build. Use
`manager.py probe --provider-bin /path/to/chatgpt-provider` to test a local build
with a temporary profile. See the [AppHost contract](docs/spec/CHATGPT_PROVIDER.md).

The implemented Provider Responses route requires an explicitly configured
producer route and an admitted cohort. `provision-producer-cohort --attest-unused-corpus`
is only for a positively unused corpus. For a named existing thread,
`adopt-producer-context --attest-context-only` captures an exact saved terminal
frontier in the same state owner; it does not mark historical remote work as
settled or grant every future thread. These commands require the exact config,
route and corpus/thread arguments documented in the
[Provider contract](docs/spec/CHATGPT_PROVIDER.md#responses-original-operation-and-producer-authority).
Generating a profile is not enrollment or legacy activation. Copied and
referenced fork history retain their own source ownership and remain quoted
context. A referenced ancestor must resolve to its exact physical rollout;
when the exact index cannot locate it, repeat `--ancestor-rollout <path>` on
context adoption with explicit contained source paths. This supplies locators,
not permission to substitute a newer parent or execute inherited messages.

An explicitly configured `allow_local_stock` route can accept existing local
persistent clients when both custom producer headers are absent. The same
saved-source, cohort and Original checks still apply; invalid supplied
credentials never fall back to local trust. This is an operator choice to
trust local callers, not proof of their process identity. Detached utilities
remain credential-required. Core is the sole source-index owner; the Provider
reads exact saved metadata through its existing daemon and verifies the
contained rollout. Historical SQLite route fields remain readable, but direct
index access is unsupported after an actual clean-WAL write defect. The
historical signed schema migration and selected continuity cases have actual
receipts; each new candidate, signed rollback pair and consumer still needs
its own qualification. A bound continuation reuses its verified project while
Native preparation freshly checks the account, chat, project and head. A
definitely pre-Native existing-project failure with a settled anchor can be
quoted as context for a genuinely new user input without replaying the old
operation. Unknown Native effects, uncertain project creation and missing
anchors retain their existing fences. New restricted Title/Guardian/Review/
consolidation effects are refused until equivalent Native tool and permission
enforcement is proven; historical Original delivery and reconciliation retain
their own lifecycle. Exact scope and remaining limits are in [CURRENT](CURRENT.md)
and the [audit](docs/history/WRAPPER_REFACTOR_AUDIT_20261201.ko.md).

## Requirements on Termux

Stage 1 targets Android AArch64 (`aarch64-linux-android`, Android API 24+) inside
Termux and relies only on base Termux packages (plus base `Essential` `procps` `ps`
needed by upstream `app-server daemon` PID tracking):

```sh
pkg install curl gzip
```

`install.sh` uses `sha256sum` from Termux `coreutils` and `openssl` (`openssl-tool`)
to verify Ed25519-signed GitHub Release `SHA256SUMS.sig` manifests. Wrapper and
the release builder use built-in SHA-256, so ordinary `codex update --upstream`
runs without `openssl-tool`.

Signed companion installation, staging and interrupted-admission recovery also
use `flock` from Termux `util-linux` (`pkg install util-linux` if it is missing).
This serializes shared-home component generations and admission floors even
when installers use different prefixes. Wrapper-only installation and ordinary
Wrapper execution do not require this companion dependency.

(`clang`/`rust` are only needed if you build the wrapper from source on-device.)

## Installing the Stage 1 Wrapper

The standalone installer [install.sh](install.sh) stages the `codex` binary into
`$PREFIX/bin/codex`, runs a live `/system/bin/linker64` sanity check when on Android,
moves it atomically into place, and bootstraps an upstream generation if none is
active yet.

### Option 1: Install from a prebuilt release tarball or local checkout

If you unpacked a release tarball containing `bin/codex` and `SHA256SUMS`, or built
the repo locally:

```sh
# Unpacked tarball directory (verifies SHA256SUMS automatically)
./install.sh

# Or point directly at a local wrapper binary
./install.sh --binary ./target/release/codex
```

### Option 2: Build locally from source in Termux

```sh
./install.sh --build
```

This runs `cargo build --release --locked -p codex` and installs
`target/release/codex` into `$PREFIX/bin/codex`.

### Option 3: Install directly from a CI-published GitHub Release

The stable `wrapper` release contains the standalone Stage 1 binary:

```sh
curl -fsSL https://github.com/humtr/codex/releases/download/wrapper/install.sh | sh
```

This downloads and verifies the Ed25519-signed `SHA256SUMS` + `SHA256SUMS.sig`
manifest against the pinned Stage 2 public key ([release-public-key.pem](release/release-public-key.pem))
with monotonic `sequence` anti-rollback, verifies the release archive and
extracted `bin/codex` SHA-256, installs `$PREFIX/bin/codex`, and bootstraps an
active adapted upstream Codex generation; see
[current operating state](CURRENT.md#current-live-operating-snapshot).

Useful installer options (`./install.sh --help`):

- `--prefix <DIR>`: override `$PREFIX` (defaults to `$PREFIX` or `/data/data/com.termux/files/usr`).
- `--release <TAG>`: download signed `SHA256SUMS`, `SHA256SUMS.sig`, and `codex-wrapper-aarch64-linux-android.tar.gz` from a specific GitHub Release tag (defaults to `wrapper` rather than `/releases/latest`).
- `--all` / `--wrapper-only` / `--components <CSV>`: install the documented Android release bundle, limit to Wrapper, or select components (`codex-ext`, `tunnel-client`, `termux-shell-mcp`, `termux-codex-mcp`, `chatgpt-provider`, `termux-chatgpt-mcp`, `termux-orch`). Bundle installation may enroll/activate configured services.
- `--component-release <COMPONENT=TAG>`: choose an exact Release tag for a companion already selected by `--components` or `--all`; repeat for different components. For example, `--components termux-orch --component-release termux-orch=termux-orch-source-abc123` uses the ordinary signed installer with that immutable release. Unspecified companions retain their canonical component tags. The tag changes only the download location; signed component identity, sequence, artifact verification and service policy remain enforced. Conflicting duplicate selectors and unselected components fail before installation.
- `--stage-only --components <CSV>` (or `--all`): verify and retain companion generations and their admission sequence floors without replacing the Wrapper or prefix tools, moving any `current`/`previous` link, generating profiles, or running services/setup. Use this to prepare a compatible Provider rollback pair or a signed supervisor helper while retaining current selections. It requires explicit components and rejects Wrapper source, upstream-version, recovery and setup requests. An interrupted staging operation uses the existing installer receipt; inspect it and run `--recover` before continuing. Staging changes stored artifacts and admission floors; it is not read-only.
- `--no-services`: suppress service enrollment/restart; component selection links can still change. This is not a read-only option. Existing stateful Provider updates are staged without changing its selection. Provider activation requires the compatible supervisor and a verified rollback pair for a state-format transition; see [SUPERVISION](docs/spec/SUPERVISION.md#3-safe-rebinding-and-automatic-rollback).
- `--setup` / `--setup-only` / `--no-setup` / `--login-method <device|browser|api-key|skip>`: run guided account, `cdx` profile, ChatGPT Desktop AppHost, and tunnel setup, including **Device Code login** (`codex login --device-auth`, or `cdx use <ACCOUNT> login --device-auth` for additional profiles).
- `--verify-key <PEM>` / `--key-sha256 <HEX>` / `--require-signed`: override or strictly pin the Ed25519 public key used to verify `SHA256SUMS.sig`.
- `--version <X.Y.Z>`: bootstrap a specific upstream Codex release version during install.
- `--skip-upstream`: install `$PREFIX/bin/codex` without running `codex update --upstream` immediately.

## Installer interruption and recovery

`install.sh` creates an exclusive `$PREFIX/bin/.codex-install.lock` containing a
synced owner identity (PID, process start ticks, boot ID) and a durable
`codex-install-v1` receipt with the previous/new executable SHA-256, the
pre-install activation-state digest and the commit phase. The exact previous
executable is separately SHA-256-verified and synchronized **before** the
atomic executable rename. The upstream activation journal remains independent.

A caught failure before generation activation restores the exact prior executable
(or removes an unsuccessful first install). A failed updater that has already
changed the authoritative generation is **not** rolled back over that generation:
the installer retains its transaction, candidate and backup for reconciliation.
`--skip-upstream` commits the executable without triggering the updater.

After SIGKILL or a crash, a new install can automatically settle only a
verified pre-updater transaction. For explicit recovery without attempting a
new install, run `install.sh --prefix <PREFIX> --recover`. A completed activation
can be adopted without repeating the updater **only** when the child/group are
proved quiescent and the active generation's metadata and running Wrapper match
the recorded SHA-256. Live jobs, PID reuse, absent ownership records, partial
or conflicting metadata, and uncertain activation fail closed with a specific
diagnostic. Inspect the retained lock/backup and owned updater before any manual
intervention; never remove a lock merely because `kill -0` failed. An
uninspectable transaction requires operator-led reconciliation, not an automatic
second updater. This protocol synchronizes files and directories but cannot
claim testing of an actual physical power cut or firmware storage guarantees.

## Managing Upstream Codex Generations

`install.sh` replaces the Wrapper executable. `codex update` uses that installed
Wrapper to download, verify, patch and activate upstream Codex; it does not update
the Wrapper executable. The same Wrapper can handle new upstream releases while
its adaptation rules remain sufficient. A compatibility defect beyond those rules
requires a Wrapper fix and a new Wrapper installation.

For an offline Wrapper-only upgrade, run `./install.sh --binary /path/to/new/codex`.
If the new Wrapper qualifies the active generation by Wrapper API, persistent
schema, and patch policy, the installer keeps both `current` and `previous`
without calling the updater or downloading an upstream archive.

After `codex` is installed:

```sh
# Fetch, verify (HTTPS + official OpenAI release SHA-256), patch adaptively, and activate latest upstream Codex
codex update --upstream

# Install a specific upstream version
codex update --upstream --version <X.Y.Z>

# Download, verify, and re-adapt a release even when it is already current
codex update --version <X.Y.Z> --force-rebuild

# Install from an official upstream package .tar.gz or a prepared generation directory
codex update --path /path/to/codex-package-aarch64-unknown-linux-musl.tar.gz

# Roll back to the immediately preceding activated generation
codex update --rollback

# Inspect official release inputs without downloading or changing installed state
codex update --check --json
```

Every generation is stored under `~/.codex/packages/standalone/releases/<id>/`
(normally named `<version>-<6hex>`, e.g. `0.169.1-a1b2c3`, with
`~/.codex/packages/standalone/current` pointing to the active release and a
`previous` pointer retained for single-step rollback). State owned by the wrapper
(`resolv.conf`, wrapper `config.toml`, timezone TZif cache, `activation-state`,
`downloads/`) lives under `~/.local/share/codex/wrapper/` and `~/.cache/codex/timezones/`.

- Retired `--signed`, `--remote`, `--build-local`, and `--local` update flags fail explicitly with exit status `2`.
- Interactive updates display download progress (`downloaded / total`), Termux
  patching, and daemon restart progress on one terminal row.
- A compatible active generation with the requested version and official archive SHA-256 is reused by default. Use `--force-rebuild` with an official upstream update to re-adapt it explicitly.
- External launchers/addons may isolate `auth.json` per profile (`CODEX_HOME=<profile_home>`) while sharing sessions, SQLite databases (`CODEX_SQLITE_HOME`), and `config.toml`/skills via `CODEX_SHARED_HOME="$HOME/.codex"` without adding profile CRUD to the standalone Wrapper.
- Upstream updates in Stage 1 resolve the latest stable release via GitHub Releases (`openai/codex/releases/latest`) or a requested release via `https://releases.openai.com/codex/releases/<version>/release.json`, and verify the official `codex-package-aarch64-unknown-linux-musl.tar.gz` SHA-256 digest over TLS 1.2+.
- Latest discovery is cross-checked against the exact-version official descriptor.
  `--check --json` reports the version, canonical archive/descriptor URLs and
  SHA-256 digests without installing, recovering journals or pruning. Ordinary
  unpinned discovery rejects an unintended downgrade; explicit `--version` and
  rollback remain available.
- Candidate admission checks exact version output and bounded `features list`
  in a fresh temporary home. Full daemon/PTY/tool/rollback qualification is a
  separate reusable test, not an account or personal-device check on every update.

Binary adaptation happens when a generation is prepared; the patched bytes remain
in that generation (`~/.codex/packages/standalone/releases/<version>-<6hex>/`).
Each launch still prepares process-local FD 33/34/35 and the
Termux environment. The Wrapper refreshes older managed system config on
launch and reuses unchanged files. The installed upstream Codex supplies
the thread unload default. Explicit `config.toml` and `-c` settings retain
upstream precedence, including an explicit zero.

On a bare `codex` launch with all three streams attached to terminals, Wrapper
checks for a newer official stable Codex release using a 15-minute local cache
(`~/.local/share/codex/wrapper/update-check.cache`) and a five-second deadline.
Press `y` or `Y` to update immediately. Press `n`, `N`, or Enter to decline.
Declining or an update failure defers the offer for the remaining cache lifetime
and opens the active Codex. Set `CODEX_DISABLE_UPDATE_PROMPT=1` to skip the startup check.
An explicitly set `CODEX_TERMUX_UPDATE_VERSION` also skips it.

If a regular file or directory occupies `$HOME/.codex/packages/standalone/current`,
update and rollback fail without replacing it or changing the active generation.
If an interrupted update leaves its result uncertain, use `codex wrapper status`
to recover and inspect the selection before deciding whether to roll back again.

### Managed daemon binaries and profiles

Each profile with a running managed daemon has its own PID and control socket.
Once aligned, all profile links resolve to one active executable. A new
generation changes the target while keeping each profile's logical launch path.

```text
$CODEX_HOME/packages/app-server-daemon/current/bin/codex
  -> $HOME/.codex/packages/standalone/current/bin/codex
  -> $HOME/.codex/packages/standalone/releases/<id>/bin/codex
```

On an eligible first TUI launch or explicit daemon start in a fresh home,
Wrapper can create the default package link. Upstream decides when to start
the process, so the link can exist during sign-in or with
`features.daemon_auto_start = false`. Help, version, queries, `--no-daemon`,
`--remote`, and direct `app-server daemon update --from-cli` skip this link setup.

A successful `codex update`, including an already-current result, `--path`,
or `--rollback`, synchronizes eligible initialized homes. Wrapper looks in
the invocation's `$CODEX_HOME`, `$HOME/.codex`, and owned Manager profile homes
under `$HOME/.local/share/codex/manager/profiles/*/home`. It aligns the
package link in a stopped home. It keeps the PID of a matching running daemon
when no migration is needed. A verified running daemon is restarted when its
executable or version differs from the active generation, or when its legacy
PID path needs migration.
Restarting can interrupt active or queued work. Completion output summarizes
restarted, link-aligned, already-current, deferred, and failed homes by profile
name; if `codex update` runs inside a session hosted by a daemon that needs a
restart, Wrapper aligns its link and defers restarting that ancestor daemon
with a warning instead of terminating the running update. Check stderr warnings
for per-home details and use `codex app-server daemon version` in that profile
to verify the running version.

Use `codex update` for the shared Termux package. The upstream TUI `/daemon`
menu and `codex app-server daemon update` can select a separate package for
one home. The public-release option can select a package without Termux
adaptation. The `--from-cli` option copies the full adapted package to that
home's `packages/app-server-daemon/releases/` and selects it for the same
home's daemon. A subsequent Wrapper update can reselect the shared executable.
Dedicated package files and the shared rollback generation can remain on disk.

### Standalone companion (`codex-ext` / `cdx`)

The Wrapper binary does not contain profile CRUD, notifications or
in-session switching. The installer can separately select the independent
companion crate
[crates/codex-ext](crates/codex-ext/Cargo.toml) (`$PREFIX/bin/codex-ext` +
`$PREFIX/bin/cdx` symlink, superseding the retired `contrib/codex-account`
script and retaining the documented profile layout at
`~/.local/share/codex/manager/profiles/<NAME>/home`):

```sh
# Build locally from source (independent workspace; zero impact on crates/wrapper)
cargo build --release --locked --manifest-path crates/codex-ext/Cargo.toml
install -m 0755 crates/codex-ext/target/release/codex-ext "$PREFIX/bin/codex-ext"
ln -sf codex-ext "$PREFIX/bin/cdx"

cdx                                      # launch Codex in default profile (non-PTY, lossless OSC 52)
cdx use szob                             # launch Codex in named OpenAI OAuth profile
cdx profile list                         # list profiles, auth presence, and daemon status
cdx profile create work                  # create a new isolated OpenAI OAuth profile
cdx notify set --enable --events Stop    # configure Termux:API notifications (config.toml Stop / hooks.json extras)
# Inside Codex TUI (`!` shell):
!cdx switch szob                         # from a cdx-launched TUI, waits for its own shell turn and resumes the same thread
!cdx provider chatgpt                    # waits for its own shell turn, then opens a new ChatGPT thread in this window
```

Per-account V2 config (`-p <name>`) reads `<name>.config.toml` from the selected
account's `$CODEX_HOME`. With `CODEX_SHARED_HOME`, `installation_id` and
`config.toml` are shared by default; `codex-ext` automatically includes
`hooks.json` in `CODEX_SHARED_EXTRA_FILES` while preserving any additional
colon-separated basenames you configure. Credentials such as `auth.json`,
database files, and lock files are reserved and cannot be opted in. Session
index merges preserve separate entries for renamed threads.

## Diagnostics and Upstream Passthrough

```sh
# Check both upstream health checks and Termux wrapper checks (FDs 33/34/35, TLS, TZif, generation)
codex doctor
codex doctor --color
codex doctor --json

# Inspect active wrapper generation and layout
codex wrapper status
codex wrapper status --json

# Direct upstream subcommands supported seamlessly under Termux runtime prep
codex app-server daemon start
codex app-server daemon version
codex remote-control
```

`codex doctor` is read-only. It inspects generation state and shared-home
bindings without repairing them, and uses disposable runtime preparation under
`$TMPDIR`. The output reports Wrapper health and embeds the upstream diagnosis.
`codex wrapper status` can recover pending journal/link state; use doctor or
`codex update --check` for read-only inspection of their respective boundaries.
An overall `healthy` result can include upstream warnings such as
`state.rollout_db_parity`.

Run Wrapper commands directly. Leading upstream options on commands such as
`codex -c k=v doctor` or `codex -c k=v wrapper status` return exit `2`.

If [daemon synchronization](#managed-daemon-binaries-and-profiles) reports a
start failure after a confirmed stop, resolve the reported error and run
`codex app-server daemon start` from that profile.

The background server can outlive the TUI. A running daemon keeps its
startup settings and reads the updated Wrapper defaults on its next normal
start through that Wrapper. Cross-home resume depends on actual native
writer release and upstream resume checks. Authentication remains per home.

Android kernels lack Linux Landlock / unprivileged user namespaces, so the Stage 1
wrapper sets `sandbox_mode = "danger-full-access"` in its wrapper-owned config and
rejects incompatible `--sandbox read-only|workspace-write` or `codex sandbox linux`
invocations cleanly with exit code `2`.

## What the Stage 1 Wrapper Handles at Launch

Before `exec`ing upstream's static musl `codex` binary (plus optional
`codex-code-mode-host` and `codex-exec-server` helpers patched adaptively at install
time), the wrapper prepares the Android/Termux environment:

1. **DNS (`FD 33`):** materializes `~/.local/share/codex/wrapper/resolv.conf` when needed and redirects `/etc/resolv.conf` reads to `FD 33`.
2. **Wrapper config (`FD 34`)** lazily ensures `~/.local/share/codex/wrapper/config/config.toml` (`sandbox_mode = "danger-full-access"`, `mcp_oauth_credentials_store = "file"`) and redirects `/etc/codex` reads to FD 34.
3. **Temp root & UDS directory (`FD 35` + `TMPDIR`):** requires inherited `PREFIX` and `TMPDIR`, exports `TMPDIR`/`TMP`/`TEMP`/`SQLITE_TMPDIR`, and binds `FD 35` so static musl temp/socket paths do not hit read-only `/tmp`.
4. **Timezone (`TZ`):** writes/reuses a valid `TZif` under `$XDG_CACHE_HOME/codex/timezones` (or `~/.cache/codex/timezones`) from Android `persist.sys.timezone` / `$TZ`.
5. **TLS & environment fence:** injects Termux `SSL_CERT_FILE` / `SSL_CERT_DIR`, disables upstream daemon auto-updates (`$CODEX_HOME/app-server-daemon/settings.json` defaulting to `~/.codex/app-server-daemon/settings.json` -> `{"updater":{"autoUpdateEnabled":false}}` on normal launches), and neutralizes unreachable host X11/Wayland/WSL browser env vars.

Fast inspection flags (`--version`, `-V`, `--help`, `-h`, and top-level
`help`) bypass daemon settings, shared-home writes and timezone extraction.
They still load/recover the selected generation and prepare required Wrapper
config and descriptors.

## CI and Building From Source

### Wrapper CI (`.github/workflows/wrapper.yml`)

Every push or pull request on `main`, `wrapper`, or `rewrite/wrapper` runs:

1. **`checks` (`ubuntu-24.04-arm`):** YAML syntax, `sh -n` and `shellcheck` for `install.sh`, workspace and lockfile scope, Git-tracked Markdown links and heading anchors, Rust formatting, clippy, and workspace tests including the emitted AArch64 `realpath` hook.
2. **`android-package` (`ubuntu-24.04`):** cross-compiles `codex` and `codex-release-builder` for `aarch64-linux-android` (API 24, Android NDK `27.3.13750724`), verifies `ARM aarch64` ELF headers and `/system/bin/linker64`, bundles `codex-wrapper-aarch64-linux-android.tar.gz` + `.sha256` + `SHA256SUMS` + `install.sh`, and uploads the workflow artifact.
3. **`android-smoke` (`ubuntu-24.04-arm`):** provisions pinned Android Runtime APEX `linker64` and Bionic libraries, installs the packaged bundle via `install.sh --skip-upstream`, and executes the real Android binary (`codex update --help`, `codex wrapper status --json`, `codex --sandbox read-only --version`, `codex sandbox linux true`).
4. **`release`:** authorized publication uses explicit `workflow_dispatch`
   with `publish_release=true`, exact source qualification and the pinned
   Ed25519 signature with monotonic sequence. The complete signed bundle and
   uploaded-byte/source-tag readback are required by [DELIVERY](docs/spec/DELIVERY.md).
   Branch and tag events only verify. The publisher requires signing and
   preserves every existing tag's source commit: choose a new release tag
   for a different source. Same-source signing or key rotation requires a
   higher sequence and verified prior metadata; unsigned or mismatched
   existing releases are preserved for reconciliation.

Run the read-only upstream canary on `main` with the existing workflow.

```sh
gh workflow run wrapper.yml --ref main -f qualify_upstream=true -f publish_release=false
```

It discovers the latest official stable input by default. Set `upstream_version`
for an exact version and `previous_version` to qualify a cross-version upgrade
and rollback. Read the `wrapper-upstream-evidence` artifact for the input and
qualification reports.

Local `codex update` continues to qualify official OpenAI releases independently
with built-in SHA-256 (no signing key or `openssl-tool` required). CI with a
Bionic loader on Linux and actual Android execution remain distinct evidence
boundaries.

### Local development checks

```sh
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked -p codex -p codex-release-builder
```

## Repository Documentation

Start at the [documentation map](docs/INDEX.md) for document authority,
lifecycle rules, and status vocabulary; the
[architecture and ownership map](docs/ARCHITECTURE.md)
ties commands to actual owners and distinguishes implementation, unresolved
contract gaps and qualification.

- [SPEC.md](SPEC.md) — Product invariants.
- [CURRENT.md](CURRENT.md) — Dated operating state and verified evidence.
- [docs/ROADMAP.md](docs/ROADMAP.md) — Remaining work and verification boundaries.
- [AGENTS.md](AGENTS.md) — Agent engineering principles.
- [Normative annexes](docs/INDEX.md#normative-annexes) — Detailed delivery,
  interfaces, independent connectors, Provider, supervision and orchestration.
- [docs/history/STAGE1_MILESTONES.md](docs/history/STAGE1_MILESTONES.md) — Archived 2026-11-16 – 2026-11-19 Stage 1 milestones and retired work orders.
- [docs/history/GENERATION_ADMISSION.md](docs/history/GENERATION_ADMISSION.md) and [docs/history/LEGACY_RUST_CORE.md](docs/history/LEGACY_RUST_CORE.md) — Archived pre-rewrite admission records and `rewrite/rust-core` (`0.167.x`) evidence.
