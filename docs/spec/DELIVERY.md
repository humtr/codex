# Runtime, installation and release delivery contracts

**Status:** Normative detail of [SPEC.md](../../SPEC.md).
This document defines release-independent artifact, installation, update,
rollback, device compatibility and qualification behavior. Exact upstream
release identities and prior patch/admission reports are evidence outside
this contract, not a condition requiring a new specification on every upgrade.
**Implementation status is not implied by a normative subheading:** the
[architecture map](../ARCHITECTURE.md) names what the current binary implements,
while [CURRENT](../../CURRENT.md) records its separate CI, device,
published-asset and operating proofs.

The two delivery paths are independent: repository-built components are
admitted from signed manifests by the installer; official upstream archives
are verified and adapted locally by the Wrapper. Profile and command
interfaces belong to [USER_INTERFACES](USER_INTERFACES.md); enrolled service
activation belongs to [SUPERVISION](SUPERVISION.md).

> **Navigation:** [Artifact qualification](#6-artifact-and-patch-qualification) · [State and generation model](#7-state-and-generation-model) · [Installer](#stage-1-standalone-installation-installsh) · [Upstream update](#stage-1-standalone-update-lifecycle-codex-update) · [Signed components](#stage-2-lightweight-signed-releases-and-bootstrap-trust-slice-1) · [Retention](#bounded-installed-artifact-retention) · [Doctor](#9-doctor-contract) · [Termux compatibility](#9a-termux-compatibility-extension) · [Release execution](#release-execution).

## Base qualification

The active standalone path uses the Stage 1 local builder (`codex-release-builder`)
and account-free CI qualification harness (`wrapper-verify.yml` / `qualify_wrapper.py`).
Per the Stage 2 zero-coupling redesign (Slices 1–6), legacy coupled `Base`/`Full`
editions, CDN `update-index` / `asset-map.json`, `codex-runtime-binding`, and
`frontend/tui` source forks are **retired** (preserved only in Git /
[docs/history/LEGACY_RUST_CORE.md](../history/LEGACY_RUST_CORE.md)).

- **Wrapper independence:** `crates/wrapper` depends only on `crates/release-builder`
  and `libc`, with zero compile-time or runtime coupling to Stage 2 components
  (`codex-ext`, `@TermuxShell`, `@TermuxCodex`, `chatgpt-provider`, `@TermuxChatGPT`,
  `@TermuxOrch`, `tunnel-client`).
- **Local upstream adaptation:** Ordinary `codex update --upstream` resolves official
  OpenAI stable releases directly, verifies OpenAI SHA-256 digests, and adapts the
  official archive locally with built-in SHA-256 and zero `openssl-tool`, signing-key,
  or CI schedule prerequisite.
- **Per-component independent CI & signed GitHub Releases:** Each Stage 2 component
  lives in its own independent `[workspace]` with path-triggered CI and publishes
  independently under the shared lightweight Ed25519 `SHA256SUMS.sig` contract
  ([Stage 2 lightweight signed releases](#stage-2-lightweight-signed-releases-and-bootstrap-trust-slice-1)).
  No Stage 2 component failure can block or veto standalone Wrapper qualification or
  release publication.

## 6. Artifact and patch qualification

Upstream freshness, request acceptance, build/port qualification, signed public
publication, and device activation remain strictly separate states.

- **Official upstream input:** The sole upstream input for the supported target is
  the exact versioned OpenAI asset
  `https://releases.openai.com/codex/releases/<version>/codex-package-aarch64-unknown-linux-musl.tar.gz`,
  where `<version>` is an explicitly selected stable `MAJOR.MINOR.PATCH` value
  verified by SHA-256. Mutable `latest` aliases, mirrors, and upstream self-updaters
  are never artifact authority.
- **Local adaptation without signing keys:** Official upstream archive adaptation
  produces trusted local derivatives from verified OpenAI inputs and the installed
  Wrapper (`codex-release-builder build`) using adaptive rule-based `termux-fd-remap`
  and `termux-uds-fd35` verification per binary in `bin/*`. It requires no local
  signing key, `gh` login, or network publication authority.
- **Self-built signed publication:** Signing authority belongs solely to explicit
  `workflow_dispatch` publication of self-built bundles (`wrapper`, `codex-ext`,
  `termux-shell-mcp`, `termux-codex-mcp`, `chatgpt-provider`, `termux-chatgpt-mcp`,
  `termux-orch`, `tunnel-client`) using `.github/scripts/release_sign.py` plus fail-closed
  publishers (`.github/scripts/publish_wrapper_release.py` and
  `.github/scripts/publish_stage2_release.py`), which enforce component identity
  matching, strict monotonic `sequence`, peeled Git tag verification, and mandatory
  post-upload signed readback against the pinned repository public key.
  Branch and tag events run verification only. Publication requires a signing
  key and sequence; there is no unsigned output or implicit legacy-release
  migration. An existing unsigned or incomplete release is preserved. A
  verification event cannot cancel an in-progress dispatched publication;
  publishers serialize at the exact release-tag boundary. Release installation
  instructions name that exact tag and repository, without silently selecting
  the canonical tag.

The release builder complete output boundary is durable: final file modes are set before the corresponding final file synchronization, the complete staging tree is synchronized bottom-up, the no-replace output publication is atomic, and the output parent is synchronized before the build reports success. A failed publication leaves no accepted output.

The accepted archive is gzip-compressed POSIX ustar. A per-entry POSIX PAX
header is optional and may contain only `mtime`; all other extended semantics
are rejected. The bounded archive policy established in the release-builder hardening
commits `1ce6ac39` and `1eca795b` is: at most 1,024 logical entries, canonical
relative UTF-8 paths of at most 256 bytes, 512 MiB compressed archive,
384 MiB per regular file, 768 MiB total regular-file payload, 1 GiB complete
decompressed tar stream (including padding/headers/trailer), and a 4 KiB
per-entry PAX payload. These are bounded safety limits, not a per-version
resource inventory. The package JSON is bounded to 64 KiB and depth 16. Duplicate paths, absolute or dot/dot-dot paths, links, special files,
unknown entry types, malformed headers, and nonzero trailing content are
rejected. Archive ownership and modes are not output authority.

The official archive is admitted by its **layout-version semantic contract**,
not by a version-specific exhaustive resource inventory. Every tar entry must
still use one canonical relative UTF-8 path, be a regular file or directory
(except the already bounded PAX mtime header), be unique, and remain inside the
entry-count, per-file, and total-payload ceilings. Symlinks, hardlinks, special
files, path traversal, non-canonical paths, malformed headers, duplicate paths,
and unsupported PAX metadata fail closed. Unselected archive files are streamed
and discarded; they are never materialized in the candidate generation.

`codex-package.json` is parsed semantically as one bounded JSON object. It must
bind layout version `1`, the requested version, target
`aarch64-unknown-linux-musl`, variant `codex`, entrypoint `bin/codex`, resources
directory `codex-resources`, and path directory `codex-path`. Object member
ordering and insignificant JSON whitespace are not authority. Unknown extension
members may be ignored only when they are valid bounded JSON values and do not
duplicate a member name; changing any required semantic field or the layout
version fails closed.

The archive must contain at least regular `bin/codex` and `codex-package.json`.
All extracted regular binaries in `bin/` (`bin/codex`, `bin/codex-exec-server`,
`bin/codex-code-mode-host`) must be valid little-endian 64-bit static AArch64
ELF files with no `PT_INTERP`. Package archive entries including `codex-resources`
(`voice`, `bwrap`, etc.) and `codex-path` (preserving supplied static AArch64
`rg`, or using the Termux `rg` wrapper when absent) are preserved intact in `package-root` generations so
upstream resource discovery remains complete; Wrapper still refuses `bwrap`
Linux namespace sandboxing cleanly at runtime.

Rule-based adaptation applies equal-length non-overlapping FD path remaps
(`termux-fd-remap`: `/etc/resolv.conf` -> `/proc/self/fd/33`,
`/etc/codex/*.toml` -> `/dev/fd/34/*.toml`) and adaptive UDS cave relocation
(`termux-uds-fd35`: relocating `/tmp` socket base setup to `/proc/self/fd/35\0`
and shortening `\x0dcodex-daemon-\xc0\0` to `\xc0\0` UID-only naming) across every extracted
static AArch64 musl executable in `bin/` (`bin/codex`, `bin/codex-exec-server`,
`bin/codex-code-mode-host`) that contains matching unpatched patterns, verifying
zero unpatched source occurrences remain without hardcoding per-binary
occurrence counts or a single summed byte delta. Companion ELF executables in
`bin/` without matching sites remain unmodified valid static AArch64 ELF files.

The adapted package carries the active Wrapper launcher as provenance and
omits Manager-specific descriptor fields (`manager_artifact_digest`,
`upstream_doctor`). Optional companions may be absent when omitted upstream;
all selected companion binaries are digest-recorded. The command and probe
sequence is specified in [the updater contract](#stage-1-standalone-update-lifecycle-codex-update).

Every output is create-new in private staging and the absent destination is
published complete-or-absent. Failure never publishes a partial generation,
changes an existing destination, signs or activates content, or writes outside
the selected output parent.

The release builder accepts only a regular executable Wrapper artifact of at most
64 MiB. It must enforce this bound before and during its private snapshot, so a
source that grows after initial inspection still cannot produce an unbounded
copy. The resulting descriptor binds the exact snapshot digest.

An upstream runtime is accepted only when all declared inputs and outputs are
bound in a generation manifest:

- upstream package identity and version;
- immutable source artifact digest;
- expected platform and architecture;
- exact patch-policy identifier and patch report;
- resulting runtime and helper digests;
- Wrapper artifact digest (provenance), helper and declared companion digests;
- Wrapper API and persistent schema compatibility;
- qualification result and creation metadata.

Binary adaptation must verify expected source occurrences, reject already
patched or unexpected layouts, and compare the result with the declared patch
policy. Upstream layout drift fails before activation.

Archive extraction must reject absolute paths, traversal, escaping symlinks,
special files, duplicate conflicting entries, and writes outside staging.

## 7. State and generation model

Code/artifact generations and mutable user state are separate.

The Wrapper state/generation layout is:

```text
$PREFIX/bin/codex                                      stable public entrypoint
~/.codex/packages/standalone/current                   symlink -> releases/<current> synchronized with activation-state
~/.codex/packages/standalone/releases/<id>/            immutable complete generation (`<version>-<6hex>`)
  codex                                               relative symlink -> bin/codex (upstream package-root entrypoint alias)
  generation.meta                                     local generation descriptor (`codex-local-generation`)
  wrapper                                             Wrapper launcher for this generation
  bin/codex                                           adapted upstream CLI executable
  bin/codex-code-mode-host                            optional adapted upstream Code Mode companion
  bin/codex-exec-server                               optional adapted upstream exec-server companion
  codex-package.json                                  upstream package manifest
  codex-path/                                         optional upstream helper tool directory (including `rg`)
  codex-resources/                                    optional upstream resource tree
  browser/open/curl                                   Termux browser open helper (`termux-browser-open`)
  browser/manual/curl                                 Termux browser manual helper (`termux-browser-manual`)
~/.codex/packages/standalone/releases/.acquire-*/      private incomplete remote acquisition staging; never activatable
~/.codex/packages/standalone/releases/.candidate-*/    private candidate build staging; never activatable
~/.local/share/codex/wrapper/                          state root (directory flock: LOCK_SH for healthy read, LOCK_EX for writes/recovery)
  activation-state                                     authoritative generation state (`codex-activation-state`)
  activation-state.tmp                                 atomic state publication temporary
  activation-journal[.tmp]                             crash-recovery transaction state (`codex-activation-journal`)
  .local-update-*/                                     private offline/upstream archive staging workspace
  config/config.toml                                   Wrapper-owned FD 34 compatibility config (`# codex-termux-wrapper`)
  resolv.conf                                          Wrapper-owned FD 33 DNS resolver file
  update-check.cache                                   bounded interactive bare-launch discovery cache
  downloads/<sha256>.part                              private bounded payload cache (1 GiB total cap)
```

Only the installer owns replacement of the public executable and its
`.codex-install.lock` receipt. Profile layout is owned by
[USER_INTERFACES](USER_INTERFACES.md#23-profile-lifecycle-cdx-profile);
optional service generations by [SUPERVISION](SUPERVISION.md).

The authoritative bounded `codex-activation-state` stores `current` and
optional `previous` generation identities. Retained serialized verifier slots
use `LOCAL_ZERO` (32 zero bytes encoded as 64 lowercase hexadecimal digits)
for local official-upstream admission. The previous generation and its
verifier slot appear or disappear together. These legacy schema fields are
not a forward key-rotation, signed-index, or runtime trust updater; the
repository's self-built signing policy is separate.

Only a complete, admitted, probed generation may become current. Ordinary
launch uses current only, never scans for another usable generation or
automatically selects previous. Generation identity is one safe path
component (normally `<upstream_version>-<6hex>`, with collision suffix).
The selected generation directory and selected asset parents must be real
directories, assets regular non-symlink files except the declared internal
`codex -> bin/codex` alias. No link may escape the generation. A differing,
incomplete or unverifiable candidate is never activated. The builder's
complete-or-absent publication and synchronization rules apply before state
commit. After an interrupted parent sync, reuse an exact complete candidate
only after verifying its bytes and repeating required synchronization.

The `codex-activation-journal` binds the entire bounded before/after state,
including its serialized slots. A crash, power loss, short write, full
storage, permission failure or stale journal must resolve to one complete
old or new state, never a mixed pointer. Wrapper serializes update and daemon
synchronization with its exclusive updater lease; the state-root directory
flock coordinates healthy shared readers and exclusive state/journal writers.
The generation catalog launch/update lease prevents retention from removing
a selected or in-flight generation. No persistent second lock ledger or
alternate fallback pointer is authorized. Locks are not state authority.

Healthy launch and status read under a shared state lock. Pending journal or
temporary state artifacts and missing/stale current links require exclusive
recovery and a fresh read. Inspect a published journal even if activation-state
is absent (initial activation `before=None`). Under the activation lock verify
the link is missing or a symlink, publish/sync the journal, prepare the state
file, publish/sync the link, then commit the state rename. Before commit,
recovery restores the old link projection (or removes the uncommitted initial
link); after commit it completes the new projection and syncs the state root
before clearing the journal. Preserve a non-symlink link-path occupant and
report the conflict. Unmatched pointers, simultaneous published/temporary
journals or orphan state temporaries fail closed. Journal operation identity
distinguishes update reselecting previous from rollback. Repeated recovery
preserves the authoritative pointer. Doctor and update --check inspect
without recovery; see their individual contracts.

`previous` is the only rollback pointer. Explicit rollback independently
qualifies it even if current is damaged, then swaps the retained generation
pair through the same transaction. Local upstream rollback does not replace
the public Wrapper executable or alter signed component admission floors.
Installer reconciliation delegates generation compatibility, digests, exact
optional bindings and probe to Wrapper's `wrapper status --verify`, without
replaying an uncertain updater.

## 8. Installation and update

### Stage 1 standalone installation (`install.sh`)

Fresh installation uses one self-contained POSIX shell installer ([install.sh](../../install.sh))
with zero reliance on legacy `install-online.sh`, `bootstrap/codex-bootstrap`, or
`<CORE_ARTIFACT>` positional arguments:

```text
install.sh [--prefix <DIR>] [--binary <PATH>] [--build] [--release <TAG>] \
  [--repo <OWNER/REPO>] [--verify-key <PEM>] [--key-sha256 <HEX>] [--require-signed] \
  [--version <X.Y.Z>] [--skip-upstream] [--all | --wrapper-only | --components <CSV>] \
  [--component-release <COMPONENT=TAG>]... \
  [--stage-only] \
  [--no-services] [--setup | --setup-only | --no-setup] \
  [--login-method <device|browser|api-key|skip>] [--help]
install.sh --prefix <DIR> --recover
```

- `--component-release COMPONENT=TAG` selects an exact companion Release tag
  without adding the component to the install plan. Each selector must name a
  component explicitly selected by `--components` or `--all`; it is incompatible
  with recovery or setup-only. Identical repeated selectors are idempotent;
  conflicting ones fail before any installation. Tags use the publisher's
  single-segment token grammar, never URLs or paths. Unspecified companions use
  their canonical tags. The selector changes only the download location: signed
  component identity, monotonic admission, immutable generation validation and
  service activation remain under their existing owners.
- `--stage-only` uses that same signed companion admission path, resource lock
  and installer receipt, without a Wrapper installation transaction. It
  requires explicit `--components` or `--all`, retains verified immutable
  generations and their component admission floors, and changes no Wrapper or
  companion prefix executable, current/previous selection, profile or service.
  It never runs setup, upstream update, or implicit recovery. Wrapper source,
  upstream-version, setup and recovery flags conflict with this mode. A dead
  `components_staging` receipt can be released by explicit `--recover` after
  verifying its original owner and unchanged Wrapper bytes; recovery never
  replays component installation. `--no-services` retains its existing meaning
  and may still select generations; staging is the explicit no-selection mode.

- When `--binary`, `--build`, and `--release` are omitted and the installer runs
  from a regular script file (`[ -f "$0" ]`), it looks beside the script for an
  unpacked bundle (`bin/codex` or `codex` with `SHA256SUMS`) and then for
  `target/release/codex` in a checkout. If those sources are absent, or the
  script runs from stdin via `curl ... | sh`, it fetches the GitHub Release
  assets from tag `wrapper` of `humtr/codex` over HTTPS (`curl`) with Ed25519
  `SHA256SUMS.sig` verification (`--require-signed` / pinned public key) and
  monotonic sequence enforcement. On Android AArch64 release installs without
  `--wrapper-only` / `--skip-upstream`, or whenever `--all` / `--components`
  is supplied, `install.sh` also verifies and installs all 7 signed Stage 2
  component bundles (`codex-ext`, `tunnel-client` including `runit_service.py`,
  `termux-shell-mcp`, `termux-codex-mcp`, `chatgpt-provider`,
  `termux-chatgpt-mcp`, `termux-orch`), activates configured `runit` services
  (unless `--no-services`; see the enrollment/selection boundary in
  [SUPERVISION](SUPERVISION.md)), and launches guided account/device-code setup
  (`codex login --device-auth`) when a TTY is available (or directly via
  `--setup-only` / `--login-method`).
- On Android AArch64, `install.sh` runs a non-mutating `/system/bin/linker64`
  `update --help` sanity probe on the staged binary before atomically publishing it to
  `$PREFIX/bin/codex`.
- A single exclusive installer writer per PREFIX uses `.codex-install.lock` and stores a synced owner identity plus
  a phased SHA-256 receipt for the prior/new executable and the original
  `activation-state`, and a verified same-directory previous executable before
  renaming the candidate into place. The standalone executable commit and the
  updater's activation-state commit are distinct, not one atomic rename.
  Installer owns the binary and install receipt; the Wrapper updater owns the
  generation pointer and its separate activation journal. Neither may guess
  the other's commit status or replay an uncertain updater.
- Companion admission additionally holds a nonblocking exclusive kernel lock
  on the existing `$HOME/.local/share/codex/components` directory inode. The
  directory must be real and owned by the invoking user; validate its identity
  before and after opening/locking. Always acquire PREFIX ownership before
  this HOME lock. Both normal installation and staging hold it through the
  companion batch, including floor reads, immutable generation publication,
  floor commits and selection. Different PREFIX values cannot bypass the
  shared authority. Check the optional `flock` utility before companion effects;
  Wrapper-only installation does not depend on it.
- The existing PREFIX transaction records `components_installing` or
  `components_staging`; there is no second companion ledger or stale lock file.
  Filesystem helpers inherit the kernel lease, so killing the installer cannot
  authorize another writer while an admitted helper remains. Close only the
  installer's descriptor after the batch and before setup; never force-unlock
  an inherited lease or unlink another owner's lock. Recovery verifies the
  original receipt and acquires the same HOME lock before releasing a component
  transaction, without replaying installation. Contention preserves the
  original receipt and all other PREFIX ownership.
- Unless `--skip-upstream` was requested:
  - When the existing active generation passes `codex wrapper status --verify
    --json` (valid descriptor, compatibility with `(wrapper_api_identity,
    persistent_schema_identity, patch_policy_id)`, verified runtime/helper/companion
    SHA-256 digests, and candidate probe), the installer retains it without
    calling the updater. An explicit `--version` adds `--upstream-version` to
    this qualification. Retaining a compatible generation preserves the
    `previous` upstream rollback slot and allows offline Wrapper upgrades.
  - When the active generation is absent or fails qualification (including a
    requested version mismatch), `install.sh` launches `codex update --upstream`
    and verifies the resulting activation via `codex wrapper status --verify
    --wrapper-sha256 <candidate_sha>` (and `--upstream-version` if requested).
- A caught bootstrap failure restores the previous executable only when the
  activation state has not changed; otherwise the executable, backup and receipt
  are preserved and installation returns failure. An interrupted install may
  resume after proving that the old writer is gone and any recorded updater and
  its process group cannot mutate state (treating zombie/dead `Z`/`X` updater
  PIDs with matching start ticks as quiescent, not PID reuse). Partial ownership
  or contradictory byte/activation state always fails closed. `install.sh --recover`
  performs reconciliation without launching a new updater, and ordinary installs
  recover only the provably safe states before continuing. During post-updater
  recovery (`updating`/`updated`), `install.sh` continues requiring `--wrapper-sha256`
  on `wrapper status --verify` so an interrupted updater is never confused with a
  pre-existing generation. Activation-journal recovery is separate and is not
  bypassed by the installer.

### Stage 1 standalone update lifecycle (`codex update`)

After installation, Wrapper exclusively owns `codex update`:

- `codex update` / `codex update --upstream [--version <MAJOR.MINOR.PATCH>] [--force-rebuild]`:
  resolves official `openai/codex` release metadata (`api.github.com/repos/openai/codex/releases/latest`
  cross-checked against `https://releases.openai.com/codex/releases/<version>/release.json`,
  falling back on GitHub API `403`/`429` rate limits to the canonical
  `https://github.com/openai/codex/releases/latest` HTTPS redirect target
  verified against `https://releases.openai.com/codex/releases/<version>/release.json`) with a
  bounded control timeout (30 s), downloads `codex-package-aarch64-unknown-linux-musl.tar.gz`
  into private `$state_root/.local-update-*` / `downloads/` via `$PREFIX/bin/curl`
  (15 s connect, 300 s idle transfer timeout, the bounded archive policy above,
  `1 GiB` download cache cap), displays live downloaded/total bytes when known,
  verifies the official SHA-256 using Wrapper/release-builder's internal FIPS 180-4
  SHA-256 implementation (no external `openssl-tool` runtime prerequisite in Stage 1),
  prepares the generation catalog root and acquires a shared `UpdateLease` BEFORE
  staging even on an uninitialized HOME, unpacks and adaptively patches `bin/*`
  (`termux-fd-remap`, requiring both `/etc/resolv.conf` and `/etc/codex/config.toml`
  on main `bin/codex`, plus `termux-uds-fd35` failing closed if `"codex-daemon-"`
  is present without a recognized format pattern) in `.candidate-*` (emitting
  transient per-section patching progress on interactive TTYs), records companion
  binary SHA-256 digests (`companion\tbin/<name>\t<sha256>`) in `generation.meta`
  while remaining backward-compatible when loading earlier generations without
  `companion` lines, verifies actual on-disk SHA-256 digests of copied runtime,
  helper, and declared companion binaries against `generation.meta`, probes the exact
  `bin/codex --version` and `features list` under Termux FDs in a fresh account-free
  temporary home (clearing `CODEX_SHARED_HOME`/`CODEX_SQLITE_HOME`, bounded time and
  output; no personal-device allowlist or account test), and atomically activates
  (`codex-activation-state`, `LOCAL_ZERO` verifier slots, and
  `~/.codex/packages/standalone/current`). When the currently active generation
  already matches the target `(upstream_package_version, source_artifact_digest)`
  and is compatible with `(wrapper_api_identity, persistent_schema_identity,
  patch_policy_id)`, `codex update` reports already current without redownloading
  or evicting `previous`. The explicit `--force-rebuild` flag downloads the archive
  again, verifies it, and builds and activates a new generation. A damaged
  current generation does not block forward recovery via `codex update` or `--path`.
- `codex update --path <FILE_OR_DIR>`: adapts an offline official `.tar.gz` package archive
  or validates/activates a prepared `package-root` generation directory (`generation.meta`),
  verifying actual on-disk SHA-256 digests of runtime, declared browser helpers, and any
  declared companion binaries before probing. Raw standalone ELF files without
  `codex-package.json` or `generation.meta` are rejected.
- `codex update --rollback`: recovers any incomplete journal under the state-root
  lock, verifies the retained `previous` generation's descriptor, digests,
  executable bits, and isolated runtime probes, and swaps `current` and
  `previous` through the activation transaction. A damaged current runtime
  does not prevent rollback. A pre-commit rejection preserves the authoritative
  state bytes. A direct rollback retry that recovers a published rollback
  finishes that transaction without swapping again. If recovery instead
  finishes a published update, rollback operates on the recovered pair. For
  an older journal without an operation whose committed pair could represent
  either command, direct rollback recovers the selection and reports ambiguity.
  Inspect the selection with `codex wrapper status` before choosing a new rollback.
  An error syncing an
  already-published state returns exit status `3` and keeps its journal for
  recovery. Failure to clean up the journal after a durable commit is reported
  as a warning. If the outcome of an interrupted command is uncertain, inspect
  `codex wrapper status` before issuing a new rollback. Once recovery has
  cleared the journal, a new rollback operates on the current retained pair.
- `codex update --check [--version <MAJOR.MINOR.PATCH>] [--json]`: uses the same
  official resolver and bounded HTTPS transport in an owned disposable temporary
  directory. Latest-release discovery is cross-checked against the exact-version
  official descriptor. Output binds the version, canonical archive URL/SHA-256,
  exact descriptor URL/SHA-256 and current Wrapper SHA-256. It reports `current`
  when `(upstream_package_version, source_artifact_digest)` matches and the active
  generation is compatible with `(wrapper_api_identity, persistent_schema_identity,
  patch_policy_id)`, `older` when the requested version is lower, and `available`
  otherwise — without activation, retention, artifact download, journal recovery,
  or installed-state writes.
- Retired flags (`--signed`, `--remote`, `--local`, `--build-local`) fail
  explicitly with exit status `2` and zero state mutation. No compiler toolchain,
  signing key, or upstream self-updater is ever invoked in Stage 1.
- Under `activation_lock`, `load_activated_generation` reconciles a missing or
  stale `$HOME/.codex/packages/standalone/current` symlink to `activation-state`.
  It preserves a non-symlink entry and reports the conflict. Successful
  updates also run [managed daemon synchronization](#managed-daemon-synchronization).
- On an interactive bare `codex` launch (zero arguments, `stdin`/`stdout`/`stderr`
  all terminals, and `CODEX_DISABLE_UPDATE_PROMPT` unset), Wrapper checks
  official stable release metadata using `~/.local/share/codex/wrapper/update-check.cache`
  (15-minute TTL) and a bounded fail-open HTTPS probe (3 s connect / 5 s total
  timeout across discovery requests). A set `CODEX_TERMUX_UPDATE_VERSION`
  also bypasses startup discovery. When a strictly newer upstream version is
  available, Wrapper prompts
  `Codex <latest> is available (current: <current>). Update now? [y/N]: ` on stderr.
  A single `y` or `Y` confirms immediately. `n`, `N`, or Enter declines
  immediately. The prompt restores the terminal mode before running the updater
  or opening the active Codex. The updater checks the displayed release's
  official descriptor again. Declining or a failed update defers the same offer
  for the remaining cache lifetime. Launch resolves the active generation after
  the prompt.
- Interactive update progress, including managed daemon stop/start phases,
  updates one terminal row in place using atomic single-write updates (keeping
  the cursor at the end of the row without full-line erase flicker, and clearing
  only trailing cells when a line shortens or the terminal resizes). Frames fit
  within the terminal width and are cleared before final results or warnings are
  printed. Non-interactive streams emit neither transient progress nor terminal
  control sequences.
- `codex doctor`
  combines its upstream and
  Wrapper checks; it is not an upstream `state_*.db` or rollout inventory
  repair API. A healthy Wrapper diagnosis does not imply that every upstream
  check reports no warnings.

Browser helpers occupy the fixed package-root paths `browser/open/curl` (`termux-browser-open`)
and `browser/manual/curl` (`termux-browser-manual`), with `helper_count = 2`. No indexed
`helpers/0` / `helpers/1` compatibility bridge is retained.

### Managed daemon synchronization

After a successful Wrapper update, including an already-current result,
`--path`, or `--rollback`, Wrapper synchronizes daemon package selection to
the active generation. `update --check` performs read-only release inspection.

- **Home selection.** Wrapper checks the invocation's `$CODEX_HOME`, the
  default `$HOME/.codex`, and existing
  `$HOME/.local/share/codex/manager/profiles/*/home`. It checks ownership and
  real directories, skips symlinked profile paths and homes under
  `standalone`, and deduplicates homes by device and inode. A home is eligible
  when it has an entry at `packages/app-server-daemon/current` or a
  `daemon.pid` or legacy `app-server.pid` record in `app-server-daemon/`.
- **Package selection.** Successful synchronization selects the same active
  executable via `packages/app-server-daemon/current ->
  $HOME/.codex/packages/standalone/current`. This keeps the profile's logical
  launch path stable across generation changes. Wrapper disables automatic
  upstream package updates and preserves ordinary files and directories at
  the link path. Dedicated per-home packages stay on disk. Wrapper rollback
  uses the separately retained `previous` generation.
- **Process lifecycle.** Each running daemon has its own PID and control socket.
  If the executable and version already match and the daemon uses the current
  PID path, Wrapper preserves the PID. A stopped home or a stale PID record
  receives link alignment and stays stopped. Wrapper asks upstream to stop a
  verified running daemon when its executable or version differs or its legacy
  PID path needs migration. It switches a legacy PID path once it confirms
  the old process is gone and starts a replacement only after upstream reports
  `stopped`. The replacement retains the daemon's launch environment,
  including its SQLite binding, with the active Wrapper's Termux preparation.
  Wrapper checks its executable identity and reported version after startup.
- **Failure handling and reporting.** Wrapper serializes its updates through
  daemon synchronization and uses upstream's home operation lock for
  package-link changes. Upstream owns each stop and start, so another upstream
  command can run between them. Unsafe paths and unverified live processes are
  preserved. If a daemon requiring restart is an ancestor of the running
  `codex update` process, Wrapper aligns its non-legacy package link without
  terminating its own parent daemon and defers that restart with a warning so
  other homes finish and the caller receives the full result. Normal completion
  prints the active generation and a hierarchical per-profile daemon summary
  under the shared runtime distinguishing restarted (with version transition),
  link-aligned, already up to date, deferred, and failed homes using short
  profile names (`default`, manager profile names, or custom `$CODEX_HOME`
  paths). Each failure or deferred restart is reported as a warning on stderr
  identifying the profile, full home path, and cause; activation remains
  committed, exit status stays `0`, and synchronization proceeds for other
  homes.

### Stage 2 lightweight signed releases and bootstrap trust (Slice 1)

Self-built artifacts distributed by this repository (`codex` wrapper via
`install.sh`, and independent Stage 2 components such as `codex-ext`,
`termux-shell-mcp`, `termux-codex-mcp`, `termux-chatgpt-mcp`, `chatgpt-provider`,
`termux-orch`, and `tunnel-client`) share one lightweight Ed25519 verification contract over
standard GitHub Release assets — without reintroducing legacy CDN indices
(`update-index` / `update-index-base`), `asset-map.json`, `Base`/`Full`
whole-generation bundling, or remote CI signing of official OpenAI upstream
tarballs (which remain authenticated directly by OpenAI metadata + SHA-256 +
local ELF adaptation with zero `openssl-tool` or signing-key requirement):

- **Uniform signed GitHub Release format:** each component release publishes
  its archive(s), `SHA256SUMS`, and `SHA256SUMS.sig` (a raw Ed25519 signature
  over the exact `SHA256SUMS` bytes). `SHA256SUMS` carries bounded metadata
  comment lines at the top (`# component=<name>`, `# sequence=<N>`,
  `# commit=<40-hex>`) followed by standard `<64-hex>  <filename>` entries.
- **Three-step verification before execution or swap:**
  1. Verify `SHA256SUMS.sig` against the pinned Ed25519 verifier key
     (`release-public-key.pem`, bound by pinned public-key SHA-256) using
     `openssl pkeyutl -verify -pubin -rawin`.
  2. Enforce component-scoped monotonic `sequence` anti-rollback against the
     durable admitted signed sequence for that component (preventing replay of an
     older signed release without ever blocking or interacting with local
     upstream `codex update --upstream` / `--rollback` generations).
  3. Verify the downloaded archive's exact SHA-256 against the signed
     `SHA256SUMS` entry before unpacking or swapping executables. After complete
     signature, archive, and immutable generation verification, durably publish
     the component admission floor before selection or execution. Interrupted
     selection admits the identical sequence on retry, not an older download;
     explicit local rollback and retained generations remain available.
- **Trust root & key rotation:** one dedicated Stage 2 Ed25519 keypair signs
  repository releases (private key held exclusively in authorized CI release
  secrets, never on device and decoupled from historical `0.167.2` keys).
  When key rotation is required, a signed `release-public-key.pem.sig`
  authorizes the replacement public key under the previously trusted key before
  verifying `SHA256SUMS.sig` under the new key.
- **Installer pre-execution verification (`install.sh`):** downloaded Wrapper
  tarballs verify `SHA256SUMS.sig` (and `sequence` / `SHA256SUMS`) before
  extracting or replacing `$PREFIX/bin/codex`. Explicit local installs
  (`--binary`, `--build`, local unpacked bundle) remain offline-usable without
  requiring remote signature metadata.
- **Component isolation:** each independent component owns its own GitHub
  Release tag, sequence counter, and installation path; signature/update
  failures in any optional Stage 2 component never affect bare `codex`,
  `codex doctor`, or `codex update --upstream` / `--rollback`.

### Bounded installed-artifact retention

Wrapper performs best-effort local artifact maintenance after explicit update
attempts, without pruning on ordinary execution. Failure or contention in
maintenance must not change upstream argv, streams, exit status or block an otherwise valid
launch. The one authoritative activation state and its existing recovery journal
own all retained pointer roles; malformed or unrecovered state disables pruning.
Keep the current and previous generations and complete generations
still used by live local executables or open generation files. Preserve any
in-flight staging under the existing lease and any state needed for actual
recovery. Other provably owned inactive Wrapper artifacts and abandoned
acquisition, candidate and local-update staging directories are disposable. Conversation activity is not inferred from executable timestamps.

Use directory flock leases rather than another registry: production update
preparation/activation and launch selection hold a shared lease on the existing
generation catalog parent; pruning requires its exclusive nonblocking lease plus the
existing activation-state writer lock. The launch lease survives until exec's
close-on-exec boundary. In-flight updates therefore protect their whole staging
work without PID-name guesses or deletion of another updater's source.
Inspect local process executable/open-file references before deleting retired
generations or staging; preserve active clients and their companion/helper trees. Inspect
only live process groups: a confirmed zombie with no surviving sibling threads
holds no executable/open-file references and must not disable maintenance.
Incomplete visibility of a live process still disables pruning. Where a
non-dumpable process changes its proc-directory owner to root, use its native
status UID fields to identify a local process; directory ownership alone must
not hide an unreadable local process from this check. If a process
reference read fails during exit, re-read its native process status: only a
confirmed single-thread zombie/dead process or a vanished process may be skipped.
The kernel exiting flag alone never proves that handles are released. A
single-thread process with that flag may be observed until the same confirmation,
using a total scan waiting budget of at most ten milliseconds; an unreadable,
still-live, multi-thread or unconfirmed process disables pruning. Inspect
only owned real directories, never follow substituted parents or deletion-root
symlinks, and never descend into profile/auth/session or resolver state.
Revalidate authoritative state while locked. Removing stale files is idempotent
and does not manufacture an activation success or invalidate rollback.

Historical operator-authorized cleanup does not grant recurring permissions
to delete conversations, backup copies or unknown state. Retention and cleanup
are restricted to verified owned inactive artifacts and must preserve active
writers, signed current/rollback generations and canonical user records.

Candidate activation integrity is narrower than diagnostic health. After
verified local official archive adaptation or prepared-generation admission,
digest/mode/compatibility checks and staging, run the exact candidate upstream
`--version` and bounded `features list` probes in disposable account-free
HOME/CODEX_HOME with the qualified Termux environment. Reject a failed probe
before generation state commit. Full upstream doctor need not exit zero:
credential/provider/external-network health belongs to diagnostics, not to
candidate runtime integrity.

## 9. Doctor contract

`codex doctor` (`codex doctor [--color | --json]`) is read-only. It runs the raw
upstream doctor when supported and adds a Termux Wrapper diagnosis without recursively invoking
the public launcher. Human output begins with the bounded, sanitized upstream doctor
output itself, preserving the upstream doctor's own header, layout, and safe
ANSI SGR sequences (or emits `"Upstream doctor output unavailable: <status>"` when
unsupported/failed), followed by `\n[Termux doctor]\n`, the `Codex Termux Wrapper Doctor`
header, and grouped diagnostics. `--json` emits one redacted envelope:

```json
{
  "schema_version": 1,
  "upstream": {"status": "healthy", "output": "..."},
  "termux_wrapper": {
    "status": "healthy",
    "generation_id": "...",
    "layout": "package-root",
    "runtime": {"status": "healthy"},
    "code_mode_host": {"status": "healthy"},
    "sandbox": {"status": "unsupported", "reason": "bwrap is not used"}
  },
  "summary": {"status": "healthy"}
}
```

When human output is connected to a TTY and `NO_COLOR` is absent, Wrapper gives the
upstream doctor a bounded pseudo-terminal so its own headings, progress
cleanup, and ANSI SGR markup retain the upstream layout. `--color` is the
explicit exception for an interactive caller whose outer Termux/AI wrapper
injected `NO_COLOR`; Wrapper removes that variable only from the upstream child
and enables the same bounded PTY path. Non-TTY output remains plain, and
explicit `NO_COLOR` remains plain unless `--color` was requested. Wrapper
normalizes carriage-return/erase controls and preserves only safe SGR sequences
before composition. If the upstream doctor is unsupported or produces no
output, Wrapper emits the concise unavailable status line before `[Termux doctor]`.
The Termux doctor section emits `Codex Termux Wrapper Doctor · generation <id> · status <status>`,
the `Runtime`, `Support`, `Wrapper`, and `State` groups, and the `[Summary]` section,
with colored health rows when enabled. It reports the selected generation,
`bin/codex-code-mode-host` companion status (`Support`/`Runtime`), and the explicit
reason that Linux bwrap sandboxing is not used.

Unsupported upstream diagnostics are represented explicitly and do
not fabricate success. Diagnostic failure returns nonzero while preserving a
valid machine report when `--json` was requested. After valid doctor argument
parsing:
- A Wrapper runtime-preparation failure (e.g. missing resolver, config dir, or
  invalid generation state) marks `termux_wrapper.status = "unhealthy"` (with a
  bounded `"reason"` field when applicable) and `upstream.status = "not_run"`
  without spawning the upstream binary.
- An executed upstream probe tracks a bounded wall-clock deadline covering both
  stdout collection and child process wait (`SIGTERM` -> short wait -> `SIGKILL`
  + reap on timeout or > 64 KiB output), reporting `upstream.status` as
  `"healthy"`, `"unhealthy"` (nonzero exit), `"timed_out"`, or
  `"output_exceeded"` cleanly in both human output and `--json` while preserving
  redacted diagnostic capture.
Upstream doctor output is capped at 64 KiB, has terminal control sequences and credential-like
values redacted before composition, and is emitted as a JSON string in the
envelope. Usage errors remain distinct from health failures and API
incompatibility.

A credential-free disposable release proof therefore does not require doctor
exit zero. It may accept only the documented success or health-failure exit
class when the bounded JSON envelope is valid, Termux Wrapper/runtime/code-mode
health is `healthy` for the exact activated generation, and the upstream
section proves that the real upstream diagnostic ran by reporting
`healthy` or `unhealthy` rather than `unsupported`. The exit code must agree
with the composed summary. Missing user credentials or external provider
reachability may make the upstream diagnostic unhealthy, but must not be
reclassified as candidate runtime-integrity failure.

Doctor must not expose tokens, OAuth data, cookies, auth-derived private data,
notification content, or unredacted session content. A filesystem snapshot of
`$HOME`, `$CODEX_HOME`, `$CODEX_SHARED_HOME`, and `$PREFIX` before and after
`codex doctor` must be unchanged except for operating-system access metadata
outside product control (when `$HOME/.local/share/codex/wrapper/config/config.toml`
is absent or drifted, `doctor` does not write to the state root; it supplies FD 34
from an ephemeral read-only temporary directory cleaned before exit and reports the
config drift in the Termux wrapper section, and validates `CODEX_SHARED_HOME`
read-only without creating symlinks or mutating logs). Non-PTY execution also
captures bounded `stderr` diagnostics instead of discarding them.

Generation descriptors written by `codex-release-builder` and `codex update` use
`codex-local-generation` and the `package-root` layout (`bin/codex`, optional
`bin/codex-code-mode-host`/`bin/codex-exec-server`/`codex-path/`/`codex-resources/`,
`codex-package.json`, `browser/{open,manual}/curl`, `wrapper`, `generation.meta`),
without reading legacy v1/v2 descriptor formats or `compat/` layouts.
## 9A. Termux compatibility extension

The upstream runtime remains the official `aarch64-unknown-linux-musl` Codex
artifact adapted by this product. Running that Linux-target executable inside
Termux does **not** activate upstream compile-time `target_os = "android"`
branches. Compatibility decisions therefore belong to an explicit Wrapper-owned
Termux boundary rather than to accidental Linux desktop behavior.

The compatibility layer preserves the independent installer/updater and
profile/session/auth boundaries. Ordinary signed installation requires no
on-device compiler; explicit source-build paths are separate opt-in operations.
Do not expand the raw-runtime patch allowlist without an observed mismatch,
bounded substitutions, a normative amendment and qualification.

### Termux launch environment

Use environment-derived HOME, PREFIX, TMPDIR and CODEX_HOME. Preserve argv,
stdio, TTY, signals and exit semantics across direct exec. Fence incompatible
LD_* / preload, X11, Wayland and WSL variables; use the verified Termux TLS and
timezone environment. FD 33 opens the owned resolver file read-only, FD 34 the
managed config directory, FD 35 the temporary/socket root read-only. Descriptor
access mode does not make a referenced directory immutable. Never write,
chmod or delete the system resolver, user auth, upstream SQLite or rollouts.

The base FD 34 config contains only the managed compatibility settings
`sandbox_mode = "danger-full-access"` and
`mcp_oauth_credentials_store = "file"` (plus its ownership marker).
Leave upstream `thread_unload_delay_secs` alone and preserve user / CLI
precedence. Materialize only on creation or content mismatch. No addon IPC,
routine network probes or retention pruning on ordinary launches; the explicitly
defined bare interactive update advisory is the bounded exception. Help/version
bypass daemon settings, shared-home writes and timezone extraction, but
generation recovery and required Wrapper-owned config/FD preparation are not
a read-only diagnostic guarantee.

### Timezone compatibility

Resolve the musl runtime's user-visible timezone mismatch through Wrapper's launch
environment. Respect explicit working POSIX/path TZ settings and resolve selected
IANA names, including the Android system timezone when TZ is unset, using the
active Android timezone data. The preferred method to qualify is a verified
zone-specific TZif supplied as `TZ=:/absolute/private-cache/zone.tzif` to the
existing runtime. Wrapper's common child environment boundary supplies the same
selection to the upstream runtime and its daemon starts. Upstream Local
conversion, including resume-picker dates, remains upstream-owned; do not add
another timezone database or parser.
Existing processes retain their launch environment until their ordinary restart.

Discover Android's active APEX tzdata first, then legacy updated tzdata and the
system image when preceding locations are absent. A present but unreadable or
invalid source is diagnosed rather than silently replaced by older data. Validate
the selected zone's index bounds and TZif structure before publishing it in a
private cache. Compare actual selected-zone bytes on each launch and atomically
replace changed data; no version-only cache hit may conceal a data update.
Explicit empty, POSIX-rule and file-path TZ settings remain under user control.
CURRENT records implementation and qualification separately; source changes do
not by themselves establish installed musl behavior.

Keep the upstream Local-based formatters and stored/server UTC timestamps. User
displays that explicitly format UTC require a separate narrow upstream-TUI fix;
do not add an unconditional offset or force Korean time on other users. Bare
Wrapper must support the result without Manager or shell edits, and timezone
discovery/data failures must be diagnosable without preventing ordinary launch.

### Browser and external URL intents

An upstream request to open an HTTP or HTTPS URL on Termux must use one
Wrapper-qualified Termux opener capability rather than Linux desktop discovery.
The preferred local capability is the absolute Termux URL opener under
`$PREFIX/bin`; the adapter passes exactly one already-formed URL argument and
must not evaluate a shell command string. Opener selection is child-local: it
must not write user shell configuration, desktop configuration, profile state,
or upstream config files. If the capability is unavailable or fails, the
operation must fail soft at the browser-open boundary and preserve the
upstream flow that exposes or otherwise allows manual use of the URL; it must
not make authentication state or the runtime unusable.

The same policy covers primary login, TUI onboarding/history URL actions, and
MCP OAuth browser intents. A fix limited to one login call site is incomplete.

### MCP OAuth registration and provider-policy boundary

MCP OAuth client registration and browser opening are separate compatibility
boundaries. An authorization-server response such as
`invalid_client_metadata` with `redirect_uri is not allowed by the account
configuration` is provider/account policy evidence, not by itself a Wrapper
compatibility defect, when Codex submitted a syntactically valid callback that
matches the selected MCP registration mode and the server simply has not
allowed that callback. Wrapper must not rewrite, relax, or bypass an
authorization server's redirect allowlist merely to turn that response into a
successful registration, and source qualification must not mutate external
OAuth account configuration.

For the selected upstream release, qualification must revalidate the actual
MCP registration path. Codex may use advertised CIMD when its prerequisites are
met or Dynamic Client Registration otherwise. Native loopback DCR can register
an HTTP callback on `127.0.0.1`/`localhost` with the active listener port and,
when issuer-bound responses are unavailable, a server-specific callback path.
The authorization server used for end-to-end qualification must therefore be
configured outside Wrapper to accept the exact callback form that the selected
upstream release legitimately requires. A provider-policy rejection before
that prerequisite is met is recorded as an external configuration blocker,
not patched in Wrapper.

TC-2 acceptance begins only after that provider prerequisite is satisfied. It
then proves the full MCP OAuth path: registration strategy selection,
authorization URL production, the shared Termux browser opener, loopback
callback receipt and validation, token exchange, and credential persistence in
a disposable `CODEX_HOME`. If the server is proven to allow the exact callback
and registration still fails because Codex generated a callback inconsistent
with the server's advertised metadata or the applicable OAuth/MCP contract,
that becomes a client compatibility defect and may be patched only after the
normative contract is updated with the observed mismatch. Credential values,
client secrets, authorization codes, and tokens never become test evidence.

### App-server daemon and remote-control authority

No Termux wrapper update command delegates runtime installation or generation
replacement to upstream (`$CODEX_HOME/packages/standalone` or upstream
self-updaters). `codex update`, `codex update --upstream`,
`codex update --path`, and `codex update --rollback` remain exclusively
Wrapper-owned.

For execution, standalone Wrapper passes `codex app-server daemon` and
`codex remote-control` directly through to the active adapted upstream runtime
with FD 33 (`resolv.conf`), FD 34 (wrapper `config.toml`), FD 35 (temporary root
for Unix domain sockets fitting the 107-byte `sockaddr_un.sun_path` limit),
clean Termux environment/timezone (`TZ` TZif), and `daemon_settings::ensure`.
Wrapper narrowly prepares
`$CODEX_HOME/app-server-daemon/settings.json` with
`updater.autoUpdateEnabled = false`, preserving unrelated settings. Non-help
launches attempt this preparation; failure blocks daemon-relevant launches
and is a warning for non-required routes. Help/version skip it.
Settings preparation is distinct from initial package-link selection.

On first eligible TUI/resume/fork/agents launch or explicit
`app-server daemon {start,restart,bootstrap}` / `remote-control [start]`,
Wrapper may create the non-clobbering link
`$CODEX_HOME/packages/app-server-daemon/current ->
$HOME/.codex/packages/standalone/current`. Existing selection (including broken
links), unsafe/non-real package roots, dedicated package markers, prior
modern/legacy daemon traces and existing sockets are preserved. Queries and
non-start daemon routes, help/version, `--no-daemon`, `--remote` and
`daemon update --from-cli` do not initialize this link. An existing symlinked
home must not allow clobbering its selections. Upstream owns the decision and
lifecycle to start a daemon, its dedicated packages and updater. Wrapper owns
[post-update package synchronization](#managed-daemon-synchronization).
It does not start a parallel shared server or interpret upstream model policy.

An app-server Unix control socket for a supported Termux path must use a
private, profile-distinct short runtime namespace. Its encoded pathname must
be at most 107 bytes so it fits the Termux/Linux `sockaddr_un.sun_path[108]`
bound including the terminating NUL. The short runtime identity may derive
from the logical `CODEX_HOME`, but it must not relocate, alias as authority, or
merge profile auth/config/session state. Different logical profiles must not
collide, and symlinks or pre-existing untrusted entries must not become socket
or profile authority. Default and externally created profiles use the same rule.

### Linux-target Android capability mismatches

The Linux-target runtime must not treat X11, Wayland, a desktop Secret Service,
or another Linux desktop facility as present merely because the compile target
is Linux. Each observed desktop-only capability is either adapted through a
bounded Termux/terminal mechanism or reported unavailable without corrupting
TUI state.

Image clipboard paste must not reach a usable Linux desktop or WSL clipboard
transport on a normal Termux session unless a separately qualified backend
exists. For an upstream artifact compiled as Linux, Wrapper may satisfy this
without a new runtime byte patch only when release-specific source review proves
the image path is bounded to desktop `arboard` plus the enumerated WSL fallback:
the child-local capability projection must make X11 and Wayland transport
unreachable before runtime launch and remove inherited WSL selector variables.
Qualification must also reject a positive WSL kernel signature when the exact
upstream kernel probe is readable. If that source is unreadable under the same
credentials the child will inherit, qualification may instead rely on that same
probe remaining unavailable together with removal of every remaining upstream
WSL selector. The upstream Linux function may then execute only far enough to
fail before a desktop connection; no PowerShell/WSL subprocess fallback may
become reachable. In the
absence of a separately qualified clipboard backend the user-visible outcome is
a clear unavailable result. Text copy may use a terminal-mediated fallback such
as the already supported OSC 52 path; native clipboard failure alone must not
make the TUI unusable. Compatibility code must not bypass Android permission or
application boundaries. This capability fence does not widen the raw-runtime
byte-patch allowlist.

The release qualification for every newly supported upstream version must
inspect material `target_os = "android"` versus `target_os = "linux"`
behavior in the upstream source used by the artifact. A new Android-specific
upstream guard that affects a Termux-visible feature is a compatibility review
input even though the shipped binary is Linux-target.

### Host-tool and credential fallback discipline

Official archives preserve static AArch64 `codex-path/rg` when supplied and fall back
to a thin Termux wrapper script delegating to `${PREFIX}/bin/rg` when absent; a
fresh Termux installation must still handle a missing host `rg` gracefully without
silently failing unrelated workflows. A feature that requires host tools must either
have a qualified helper/fallback or degrade explicitly with bounded
doctor/user-facing evidence. Wrapper installers and recovery paths must not install a
package manager dependency automatically. Bundled zsh remains excluded unless
a later accepted feature makes it an explicit requirement.

MCP OAuth `Auto` credential storage must apply one coherent authority across
load, save, refresh, and delete. If keyring storage is unavailable and file
storage is the resolved fallback, logout/delete must be able to remove the
resolved file credential without requiring a functioning desktop keyring.
Credential contents never become compatibility evidence.

### Compatibility acceptance gate

A compatibility slice is accepted only with focused tests for its exact
boundary plus the existing protected-state and workspace regressions. Tests
use disposable roots and may not mutate the live resolver, launcher/runtime,
auth, profiles, sessions, external profile state, or network configuration. For any
app-server slice, acceptance additionally proves no standalone Codex tree or
upstream installer request is created, custom-profile socket paths stay within
the pathname bound, profile identities do not collide, and foreground
remote-control behavior outside the daemon path is preserved. For browser and
clipboard slices, acceptance covers every enumerated upstream surface rather
than one observed call site.

## Release execution

Qualification includes source/lint and dependency-lock boundaries, both
umasks 0022/0077, explicit installer SIGKILL recovery, activation-journal
interruption and mock publication provenance. Linux+Bionic CI includes NDK
AArch64 and 16 KiB ELF geometry. Actual Android acceptance uses disposable
HOME/PREFIX/CODEX_HOME/TMPDIR, real official archives, upgrade/rollback,
daemon lifecycle, PTY, read-only doctor and shared-home. Authenticated and
external-client tests, publication readback and live activation are separate
boundaries as specified in SPEC.


### Stage 1 GitHub Release source and uploaded-byte binding

The standalone Wrapper publisher runs only after the exact source SHA's CI
packaging and smoke qualification. It must verify the real Git tag's peeled
commit (including annotated tags), its verified source commit, and each local
asset's actual SHA-256 before mutation. Both publishers preserve existing Git
tag refs, including lightweight tags. A changed source requires a new tag.
An existing release may be signed again only for the same peeled source commit
with a higher sequence, and its previous signed manifest must agree with that
source. A mismatched or unverified existing release requires reconciliation;
publication never moves its tag to conceal the contradiction.
Tag readback must succeed before upload and after all asset readbacks. Upload
or tag API failures cannot be suppressed or retried blindly.

Each upload is followed by GitHub API metadata and a fresh download of the exact
assets; local and downloaded SHA-256, byte size, archive checksum and Release
notes source/archive SHA must all match. `target_commitish` is a separate
Release metadata field, not proof that the Git tag moved; its mismatch is
reported independently rather than accepted as a source/asset mismatch. GitHub
Actions publishing is serialized per tag, with no cancellation of an in-flight
publisher. The verifier runs with mock GitHub responses during ordinary CI and
must never publish an actual Release as part of pull-request verification.


One maintained workflow per component owns construction and publication.
Reusable verification is bound to the same exact accepted source commit;
no second or manually mirrored producer. Job-specific permissions separate
read-only construction/smoke from signing/public mutation. Signing secrets appear
only at the signing boundary. A repository-built release requires explicit authorized publication and
a signed manifest; source-only or scheduled upstream inspection never
authorizes publication. Rebuilds use the exact qualified source and normal
next sequence with all integrity and publication gates intact.

Remove completed one-shot acceptance/deployment code paths, old mutation workflows
and experimental preview construction. Existing immutable migration releases and
required consumer compatibility remain ordinary product support, not executable
historical producer modes. Preserve normal signature/inventory verification,
LKG continuity, bounded candidate size, complete public readback and disposable
consumer proof. Where a public pointer is changed, require non-forced exact-parent
CAS rather than overwriting a concurrent publisher. No public release or installed activation
is implied by a development-plane change.
