#!/bin/sh
set -eu
umask 077
LC_ALL=C
export LC_ALL

DEFAULT_PREFIX='/data/data/com.termux/files/usr'
DEFAULT_REPO='humtr/codex'
DEFAULT_RELEASE_TAG='wrapper'
ASSET_NAME='codex-wrapper-aarch64-linux-android.tar.gz'
PINNED_RELEASE_PUBKEY_SHA256='0df170dae2d7234b4425fcdddaa4bd9b6e2104794d0541955b022631b1105fca'
MAX_TARBALL_BYTES=20971520
MAX_COMPONENT_TARBALL_BYTES=67108864
MAX_SHA256_BYTES=4096
MAX_SUMS_BYTES=65536
MAX_PUBKEY_BYTES=4096
ED25519_SIG_BYTES=64
ALL_COMPONENTS='codex-ext tunnel-client termux-shell-mcp termux-codex-mcp chatgpt-provider termux-chatgpt-mcp termux-orch'

fail() {
  printf '%s\n' "codex install: $*" >&2
  exit 1
}

note() {
  printf '%s\n' "codex install: $*"
}

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install the Termux codex wrapper into $PREFIX/bin/codex and optionally
install standalone companion components, services, and account setup.

Options:
  --prefix <DIR>     Install root prefix (default: $PREFIX or /data/data/com.termux/files/usr)
  --binary <PATH>    Install a specific local codex wrapper binary
  --build            Build codex locally with `cargo build --release --locked -p codex`
  --release <TAG>    Download tarball from GitHub Releases tag (default: wrapper)
  --repo <OWNER/REPO>
                     GitHub repository for --release (default: humtr/codex)
  --verify-key <PEM> Ed25519 public key PEM used to verify release SHA256SUMS.sig
  --key-sha256 <HEX> Pin expected 64-hex SHA-256 digest of the verifier public key
  --require-signed   Fail closed if no verifier key or SHA256SUMS.sig is available
  --version <X.Y.Z>  Install a specific upstream Codex version after wrapper install
  --skip-upstream    Install wrapper only without running `codex update --upstream`
  --all              Install all signed companion components & runit services too
  --wrapper-only     Install only the core Wrapper (+ upstream Codex unless --skip-upstream)
  --components <CSV> Install selected signed components (comma-separated list)
  --component-release <COMPONENT=TAG>
                     Choose an exact companion Release tag; repeat for components selected by --components/--all
  --stage-only       Admit selected signed companions without replacing Wrapper, selecting generations, or running services/setup
  --no-services      Stage companion binaries/generations without enrolling runit services
  --setup            Run interactive account, profile, ChatGPT & tunnel setup wizard
  --setup-only       Skip binary installation and run only the setup wizard
  --no-setup         Skip interactive setup prompts after installation
  --login-method <device|browser|api-key|skip>
                     Select Codex login method during setup (device = --device-auth)
  --recover          Reconcile a verified interrupted install (no updater replay)
  -h, --help         Show this help text

Source resolution when --binary, --build, and --release are omitted:
  1. ./bin/codex or ./codex beside install.sh (unpacked release bundle)
  2. ./target/release/codex in a built git checkout
  3. GitHub Release tag 'wrapper' from humtr/codex (default for stdin; on Android
     also installs all signed companion components and launches guided setup when TTY)
EOF
}

require_value() {
  flag=$1
  if [ "$#" -lt 2 ] || [ -z "$2" ]; then
    fail "$flag requires a non-empty value"
  fi
}

require_regular_file() {
  path=$1
  label=$2
  if [ ! -f "$path" ] || [ -L "$path" ]; then
    fail "$label must be a regular non-symlink file: $path"
  fi
}

validate_simple_token() {
  label=$1
  value=$2
  [ -n "$value" ] || fail "$label must not be empty"
  case $value in
    *[!A-Za-z0-9._/-]* | /* | */ | *//* | *..* )
      fail "$label contains unsupported characters: $value"
      ;;
  esac
}

find_tool() {
  tool=$1
  if command -v "$tool" >/dev/null 2>&1; then
    command -v "$tool"
    return 0
  fi
  if [ -n "${prefix:-}" ] && [ -x "$prefix/bin/$tool" ]; then
    printf '%s\n' "$prefix/bin/$tool"
    return 0
  fi
  return 1
}

sha256_hex() {
  file=$1
  if command -v sha256sum >/dev/null 2>&1; then
    digest=$(sha256sum "$file" | awk '{print $1}')
  else
    openssl_bin=$(find_tool openssl) || fail 'neither sha256sum nor openssl is available'
    digest=$("$openssl_bin" dgst -sha256 -r "$file" 2>/dev/null | awk '{print $1}') ||
      fail "OpenSSL SHA-256 failed for $file"
  fi
  [ "${#digest}" -eq 64 ] || fail "invalid SHA-256 output for $file"
  case $digest in *[!0-9a-f]*) fail "malformed SHA-256 digest for $file" ;; esac
  printf '%s\n' "$digest"
}

verify_sha256_file() {
  target_file=$1
  sum_file=$2
  expected_entry=${3:-}
  require_regular_file "$sum_file" 'checksum file'
  if [ -n "$expected_entry" ]; then
    expected=$(awk -v name="$expected_entry" '
      NF == 2 && !/^#/ && ($2 == name || $2 == "./" name || $2 == "*" name) { print $1; count++ }
      END { if (count != 1) exit 1 }
    ' "$sum_file" 2>/dev/null) || fail "missing unique SHA-256 entry for $expected_entry in $sum_file"
  else
    expected=$(awk 'NR == 1 { print $1; count++ } END { if (count != 1) exit 1 }' "$sum_file" 2>/dev/null) ||
      fail "malformed checksum file: $sum_file"
  fi
  [ "${#expected}" -eq 64 ] || fail "invalid expected SHA-256 length in $sum_file"
  case $expected in *[!0-9a-f]*) fail "malformed expected SHA-256 hex in $sum_file" ;; esac
  actual=$(sha256_hex "$target_file")
  [ "$actual" = "$expected" ] || fail "SHA-256 mismatch for $target_file (expected $expected, got $actual)"
}

# Required and optional downloads share transport and byte bounds.
fetch_asset() {
  f_url=$1 f_out=$2 f_max=$3 f_mode=$4
  f_curl=$(find_tool curl) || fail 'curl is required to download release assets'
  set -- --fail --silent --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
    --connect-timeout 15 --max-filesize "$f_max" --output "$f_out"
  if [ "$f_mode" = optional ]; then
    "$f_curl" "$@" --max-time 60 "$f_url" 2>/dev/null || { rm -f "$f_out"; return 1; }
  else
    "$f_curl" "$@" --show-error --max-time 300 "$f_url" || fail "HTTPS download failed: $f_url"
  fi
  require_regular_file "$f_out" 'downloaded asset'
  f_size=$(wc -c < "$f_out" | tr -d '[:space:]')
  case $f_size in ''|*[!0-9]*) fail "invalid downloaded byte size for $f_out" ;; esac
  if [ "$f_size" -le 0 ] || [ "$f_size" -gt "$f_max" ]; then
    rm -f "$f_out"
    fail "downloaded file out of bounds: $f_out"
  fi
}

fetch_https() { fetch_asset "$@" required; }
fetch_optional_https() { fetch_asset "$@" optional; }

write_embedded_release_pubkey() {
  cat > "$1" <<'EOF'
-----BEGIN PUBLIC KEY-----
MCowBQYDK2VwAyEAgx0w1LvXUvnWBt+0eGnCrd2XrkfFZZmFuBdOR8H/2kM=
-----END PUBLIC KEY-----
EOF
  chmod 0600 "$1"
}

verify_ed25519_sig() {
  v_openssl=$1
  v_pubkey=$2
  v_data=$3
  v_sig=$4
  require_regular_file "$v_pubkey" 'Ed25519 public key'
  require_regular_file "$v_data" 'signed payload'
  require_regular_file "$v_sig" 'Ed25519 signature'
  v_sig_size=$(wc -c < "$v_sig" | tr -d '[:space:]')
  [ "$v_sig_size" = "$ED25519_SIG_BYTES" ] ||
    fail "Ed25519 signature must be $ED25519_SIG_BYTES bytes (got $v_sig_size)"
  "$v_openssl" pkeyutl -verify -pubin -inkey "$v_pubkey" -rawin \
    -in "$v_data" -sigfile "$v_sig" >/dev/null 2>&1 ||
    fail "Ed25519 signature verification failed for $(basename -- "$v_data")"
}

fetch_release_manifest() {
  fetch_https "$1/SHA256SUMS" "$2/SHA256SUMS" "$MAX_SUMS_BYTES"
  fetch_https "$1/SHA256SUMS.sig" "$2/SHA256SUMS.sig" "$ED25519_SIG_BYTES"
}

verify_component_sums_headers() {
  sums_file=$1
  expected_component=${2:-wrapper}
  h_fmt=$(sed -n '1p' "$sums_file")
  h_cmp=$(sed -n '2p' "$sums_file")
  h_seq=$(sed -n '3p' "$sums_file")
  h_cmt=$(sed -n '4p' "$sums_file")
  [ "$h_fmt" = '# format=codex-release-sums-v1' ] ||
    fail "unexpected SHA256SUMS format header: $h_fmt"
  [ "$h_cmp" = "# component=$expected_component" ] ||
    fail "unexpected SHA256SUMS component header: $h_cmp (expected $expected_component)"
  case $h_seq in
    '# sequence='[1-9]*)
      seq_val=${h_seq#'# sequence='}
      validate_release_sequence "$seq_val" 'SHA256SUMS sequence'
      ;;
    *) fail "missing or invalid SHA256SUMS sequence header: $h_seq" ;;
  esac
  case $h_cmt in
    '# commit='*)
      cmt_val=${h_cmt#'# commit='}
      [ "${#cmt_val}" -eq 40 ] || fail "malformed SHA256SUMS commit header"
      case $cmt_val in *[!0-9a-f]*) fail "malformed SHA256SUMS commit hex" ;; esac
      ;;
    *) fail "missing SHA256SUMS commit header" ;;
  esac
  printf '%s\n' "$seq_val"
}

parse_signed_sums_commit() {
  h_cmt=$(sed -n '4p' "$1")
  cmt_val=${h_cmt#'# commit='}
  printf '%s\n' "$cmt_val"
}

verify_bundle_checksums() {
  b_dir=$1
  b_sums=$2
  b_entries=$(awk 'NF == 2 && !/^#/ { print $2 }' "$b_sums") ||
    fail "cannot parse bundle SHA256SUMS: $b_sums"
  [ -n "$b_entries" ] || fail "empty bundle SHA256SUMS: $b_sums"
  for b_entry in $b_entries; do
    b_clean=${b_entry#./}
    b_clean=${b_clean#\*}
    require_regular_file "$b_dir/$b_clean" "extracted asset $b_clean"
    verify_sha256_file "$b_dir/$b_clean" "$b_sums" "$b_clean"
  done
}

validate_release_sequence() {
  v_seq=$1
  v_label=$2
  case $v_seq in ''|*[!0-9]*) fail "invalid $v_label" ;; esac
  case $v_seq in 0|[1-9]*) ;; *) fail "non-canonical $v_label" ;; esac
  [ "${#v_seq}" -le 10 ] || fail "$v_label exceeds supported integer range"
  [ "${#v_seq}" -lt 10 ] || [ "$v_seq" -le 2147483647 ] ||
    fail "$v_label exceeds supported integer range"
}

read_recorded_release_sequence() {
  seq_file=$1
  if [ ! -e "$seq_file" ] && [ ! -L "$seq_file" ]; then
    printf '0\n'
    return 0
  fi
  require_regular_file "$seq_file" 'release sequence file'
  rec=$(tr -d '\r\n' < "$seq_file")
  validate_release_sequence "$rec" "recorded release sequence $seq_file"
  printf '%s\n' "$rec"
}

require_release_sequence() {
  [ "$1" -ge "$2" ] || fail "$3 sequence rollback rejected (got $1, installed $2)"
}

# Both install and recovery publish the same durable file records.
publish_install_file() {
  install_sync "$1"
  mv -f "$1" "$2" || fail "cannot publish $2"
  install_sync "$(dirname -- "$2")"
}

validate_signed_journal() {
  if [ "$signed_sequence" = none ]; then
    [ "$signed_key_sha" = none ] || fail 'contradictory unsigned install journal'
  else
    validate_release_sequence "$signed_sequence" 'journal signed sequence'
    if ! { [ "$signed_sequence" != 0 ] && valid_sha_or_none "$signed_key_sha" &&
           [ "$signed_key_sha" != none ]; }; then
      fail 'invalid signed install journal'
    fi
  fi
}

# Preserve the verifier that admitted existing generations before replacing it.
# Retired keys are local verification evidence, not download trust roots.
retain_release_key() {
  retired_dir="$key_dir/retired-keys"
  mkdir -p "$retired_dir"
  if [ -L "$retired_dir" ] || [ ! -d "$retired_dir" ]; then
    fail 'retired release key directory is unsafe'
  fi
  chmod 0700 "$retired_dir"
  retired_key="$retired_dir/$(sha256_hex "$key_dest").pem"
  if [ -e "$retired_key" ] || [ -L "$retired_key" ]; then
    require_regular_file "$retired_key" 'retired release public key'
    cmp -s "$key_dest" "$retired_key" || fail 'retired release key digest conflict'
  else
    retired_tmp="$retired_dir/.key.tmp.$owner_pid"
    remove_owned_install_file "$retired_tmp"
    (umask 077; set -C; cat "$key_dest" > "$retired_tmp")
    install_sync "$retired_tmp"
    mv -f "$retired_tmp" "$retired_key"
  fi
  install_sync "$retired_dir"
  install_sync "$key_dir"
}

# Complete the same signed transaction during normal installation or recovery.
# The journal's admitted key is durable before the executable can be swapped.
persist_signed_release_state() {
  [ "$signed_sequence" != none ] || return 0
  state_dir="$HOME/.local/share/codex/wrapper"
  key_dir="$HOME/.local/lib/codex/wrapper"
  seq_dest="$state_dir/release-sequence"
  key_dest="$key_dir/release-public-key.pem"
  for signed_dir in "$state_dir" "$key_dir"; do
    if [ -L "$signed_dir" ] || { [ -e "$signed_dir" ] && [ ! -d "$signed_dir" ]; }; then
      fail 'signed release state directories must be real non-symlink directories'
    fi
  done
  seq_now=$(read_recorded_release_sequence "$seq_dest")
  key_now=$(digest_or_none "$key_dest")
  validate_signed_journal
  [ "$seq_now" -le "$signed_sequence" ] || fail 'signed release sequence advanced outside installer transaction'

  if [ "$install_format" = codex-install-v2 ]; then
    validate_release_sequence "$signed_previous_sequence" 'journal prior sequence'
    valid_sha_or_none "$signed_previous_key_sha" || fail 'invalid journal prior key digest'
    [ "$signed_previous_sequence" -le "$signed_sequence" ] || fail 'invalid signed sequence transition'
    if [ "$seq_now" != "$signed_sequence" ] && [ "$seq_now" != "$signed_previous_sequence" ]; then
      fail 'signed release sequence differs from both transaction states'
    fi
    if [ "$key_now" != "$signed_previous_key_sha" ] &&
       ! { [ "$key_now" = "$signed_key_sha" ] && [ "$seq_now" = "$signed_sequence" ]; }; then
      fail 'signed release key differs from transaction state'
    fi
    if [ "$key_now" != "$signed_key_sha" ]; then
      [ "$(digest_or_none "$install_lock/release-public-key.pem")" = "$signed_key_sha" ] ||
        fail 'admitted recovery public key missing or corrupt'
    elif [ "$signed_previous_key_sha" != none ] && [ "$signed_previous_key_sha" != "$signed_key_sha" ]; then
      [ "$(digest_or_none "$key_dir/retired-keys/$signed_previous_key_sha.pem")" = "$signed_previous_key_sha" ] ||
        fail 'retired release key missing or corrupt'
    fi
  elif [ "$key_now" != "$signed_key_sha" ]; then
    # Older journals did not save the admitted verifier. Never invent it or
    # trust a new download; only an already staged exact key can finish.
    if ! { [ "$seq_now" = "$signed_sequence" ] &&
           [ "$(digest_or_none "$key_dir/.release-public-key.pem.tmp.$owner_pid")" = "$signed_key_sha" ]; }; then
      fail 'legacy signed recovery lacks the admitted public key; preserving journal'
    fi
  fi

  signed_commit_started=1
  write_install_phase committing
  mkdir -p "$state_dir" "$key_dir"
  chmod 0700 "$state_dir" "$key_dir"
  if [ "$key_now" != none ] && [ "$key_now" != "$signed_key_sha" ]; then
    retain_release_key
  fi
  seq_tmp="$state_dir/.release-sequence.tmp.$owner_pid"
  remove_owned_install_file "$seq_tmp"
  printf '%s\n' "$signed_sequence" > "$seq_tmp"
  chmod 0600 "$seq_tmp"
  publish_install_file "$seq_tmp" "$seq_dest"
  key_tmp="$key_dir/.release-public-key.pem.tmp.$owner_pid"
  if [ "$key_now" != "$signed_key_sha" ]; then
    if [ "$install_format" = codex-install-v2 ]; then
      remove_owned_install_file "$key_tmp"
      cp "$install_lock/release-public-key.pem" "$key_tmp"
    fi
    chmod 0600 "$key_tmp"
    install_sync "$key_tmp"
    mv -f "$key_tmp" "$key_dest"
  fi
  remove_owned_install_file "$key_tmp"
  install_sync "$key_dest"
  install_sync "$key_dir"
}


# The installer has a separate filesystem transaction from the Wrapper's
# activation journal. Only a verified, quiescent transaction may be reclaimed.
install_sync() {
  sync "$1" || fail "cannot durably sync $1"
}

digest_or_none() {
  if [ -e "$1" ] || [ -L "$1" ]; then
    require_regular_file "$1" 'transaction asset'
    sha256_hex "$1"
  else
    printf 'none\n'
  fi
}

record_value() {
  awk -v key="$1" '
    index($0, key "=") == 1 { value=substr($0, length(key)+2); count++ }
    END { if (count != 1 || value == "") exit 1; print value }
  ' "$2"
}

proc_start_ticks() {
  [ -r "/proc/$1/stat" ] || return 1
  sed 's/^.*) //' "/proc/$1/stat" | awk 'NF >= 20 { print $20 }'
}

boot_identity() {
  [ -r /proc/sys/kernel/random/boot_id ] || return 1
  cat /proc/sys/kernel/random/boot_id
}

activation_state_file() {
  printf '%s\n' "$HOME/.local/share/codex/wrapper/activation-state"
}

activation_snapshot() {
  root="$HOME/.local/share/codex/wrapper"
  for name in activation-journal activation-journal.tmp activation-state.tmp; do
    if [ -e "$root/$name" ] || [ -L "$root/$name" ]; then
      fail "activation transaction is pending ($name); resolve it before installing"
    fi
  done
  digest_or_none "$(activation_state_file)"
}

valid_sha_or_none() {
  [ "$1" = none ] && return 0
  [ "${#1}" -eq 64 ] || return 1
  case $1 in *[!0-9a-f]*) return 1 ;; esac
}

write_install_phase() {
  phase=$1
  printf 'format=%s\nphase=%s\nold_sha=%s\nnew_sha=%s\nstate_before=%s\nskip_upstream=%s\nrequested_version=%s\nsigned_sequence=%s\nsigned_key_sha=%s\n' \
    "$install_format" "$phase" "$before_sha" "$candidate_sha" "$state_before_sha" "$skip_upstream" "${upstream_version:-none}" "$signed_sequence" "$signed_key_sha" \
    > "$install_lock/transaction.next"
  if [ "$install_format" = codex-install-v2 ]; then
    printf 'signed_previous_sequence=%s\nsigned_previous_key_sha=%s\n' \
      "$signed_previous_sequence" "$signed_previous_key_sha" >> "$install_lock/transaction.next"
  fi
  publish_install_file "$install_lock/transaction.next" "$install_lock/transaction"
}

install_record_owner() {
  start=$(proc_start_ticks "$$") || fail 'cannot identify installer process start time'
  boot=$(boot_identity) || fail 'cannot identify kernel boot for install ownership'
  if [ -z "$start" ] || [ -z "$boot" ]; then
    fail 'incomplete installer process identity'
  fi
  printf 'pid=%s\nstart=%s\nboot=%s\n' "$$" "$start" "$boot" > "$install_lock/owner.next"
  publish_install_file "$install_lock/owner.next" "$install_lock/owner"
}

# PREFIX owns the executable transaction; HOME owns companion generations and
# admission floors. Always acquire in that order. Lock the existing directory
# inode, not another owner record. Foreground filesystem helpers inherit fd 9,
# so killing the installer cannot admit another writer while its helper lives.
acquire_component_admission() {
  [ "$component_admission_open" -eq 0 ] || return 0
  ca_mode=$1
  ca_dir="$HOME/.local/share/codex/components"
  if [ ! -e "$ca_dir" ] && [ ! -L "$ca_dir" ] && [ "$ca_mode" = recover ]; then
    return 0
  fi
  ca_flock=$(find_tool flock) || fail 'flock is required for shared companion admission (Termux util-linux)'
  ca_stat=$(find_tool stat) || fail 'stat is required for shared companion admission'
  if [ "$ca_mode" = install ] && [ ! -e "$ca_dir" ] && [ ! -L "$ca_dir" ]; then
    mkdir -p "$ca_dir"
  fi
  if [ ! -d "$ca_dir" ] || [ -L "$ca_dir" ]; then
    fail "shared companion admission directory must be a real directory: $ca_dir"
  fi
  ca_identity=$("$ca_stat" -c '%d:%i:%u' "$ca_dir") || fail 'cannot identify companion admission directory'
  case $ca_identity in
    *":$(id -u)") ;;
    *) fail "shared companion admission directory has another owner: $ca_dir" ;;
  esac
  exec 9<"$ca_dir"
  component_admission_open=1
  "$ca_flock" -n -x 9 || fail "shared companion admission is busy or unavailable: $ca_dir"
  if [ -L "$ca_dir" ] ||
     [ "$("$ca_stat" -Lc '%d:%i:%u' "/proc/$$/fd/9")" != "$ca_identity" ] ||
     [ "$("$ca_stat" -c '%d:%i:%u' "$ca_dir")" != "$ca_identity" ]; then
    fail 'shared companion admission directory changed while acquiring its lock'
  fi
  if [ "$ca_mode" = install ]; then
    chmod 0700 "$ca_dir"
  fi
}

release_component_admission() {
  if [ "$component_admission_open" -eq 1 ]; then
    # Close only our descriptor. Explicit LOCK_UN would also release an
    # inherited helper's lease on the same open file description.
    exec 9<&-
    component_admission_open=0
  fi
}

qualified_generation_status() {
  state=$(activation_state_file)
  [ -f "$state" ] && [ ! -L "$state" ] || return 1
  root="$HOME/.local/share/codex/wrapper"
  for name in activation-journal activation-journal.tmp activation-state.tmp; do
    [ ! -e "$root/$name" ] && [ ! -L "$root/$name" ] || return 1
  done
  [ "$(sed -n '1p' "$state")" = 'format=codex-activation-state' ] || return 1
  gen=$(record_value current "$state") || return 1
  case $gen in ''|.|..|*/*) return 1 ;; esac
  meta="$HOME/.codex/packages/standalone/releases/$gen/generation.meta"
  [ -f "$meta" ] && [ ! -L "$meta" ] || return 1
  if [ -n "$upstream_version" ]; then
    set -- "$@" --upstream-version "$upstream_version"
  fi
  "$dest_bin" wrapper status --verify "$@" --json >/dev/null 2>&1
}

# Recovery uses the candidate binding as evidence of the updater's activation.
qualified_new_activation() {
  qualified_generation_status --wrapper-sha256 "$candidate_sha"
}

# Do not infer a dead owner solely from kill -0; same-boot PID reuse, unreadable
# /proc and a still-running updater are independent reasons to refuse.
owner_is_quiescent() {
  owner_pid=$(record_value pid "$install_lock/owner") || fail 'invalid install lock owner PID'
  owner_start=$(record_value start "$install_lock/owner") || fail 'invalid install lock start'
  owner_boot=$(record_value boot "$install_lock/owner") || fail 'invalid install lock boot'
  case $owner_pid in ''|*[!0-9]*) fail 'malformed owner PID' ;; esac
  case $owner_start in ''|*[!0-9]*) fail 'malformed owner start time' ;; esac
  now_boot=$(boot_identity) || fail 'cannot establish current kernel boot'
  if [ "$owner_boot" = "$now_boot" ]; then
    if [ -d "/proc/$owner_pid" ]; then
      now_start=$(proc_start_ticks "$owner_pid") ||
        fail "cannot read install lock owner $owner_pid; refusing recovery"
      if [ "$owner_start" = "$now_start" ]; then
        fail "install lock belongs to live process $owner_pid; refusing recovery"
      fi
      fail "install lock PID $owner_pid was reused; manual verification required"
    fi
    [ -d /proc/self ] || fail 'procfs unavailable; refusing lock reclamation'
  fi
}

updater_is_quiescent() {
  updater_file="$install_lock/updater"
  if [ ! -f "$updater_file" ] || [ -L "$updater_file" ]; then
    fail 'updater launch receipt missing; cannot safely settle this install'
  fi
  update_pid=$(record_value pid "$updater_file") || fail 'invalid updater PID receipt'
  update_start=$(record_value start "$updater_file") || fail 'invalid updater start receipt'
  update_group=$(record_value pgid "$updater_file") || fail 'invalid updater process-group receipt'
  case $update_pid:$update_start:$update_group in
    *[!0-9:]*|:*|*::*) fail 'malformed updater process identity' ;;
  esac
  if [ "$owner_boot" = "$now_boot" ]; then
    if [ -d "/proc/$update_pid" ]; then
      actual=$(proc_start_ticks "$update_pid") || fail 'updater PID is unreadable'
      if [ "$actual" = "$update_start" ]; then
        proc_state=$(sed 's/^.*) //' "/proc/$update_pid/stat" | awk '{print $1}') ||
          fail 'cannot inspect updater process state'
        case $proc_state in Z|X) ;; *) fail "updater process $update_pid is still alive; refusing recovery" ;; esac
      else
        fail 'updater PID was reused; refusing automatic settlement'
      fi
    fi
    [ "$update_group" != 0 ] || fail 'updater group was not independently tracked'
    groups=$(ps -eo stat=,pgid= 2>/dev/null) ||
      fail 'cannot verify updater process-group quiescence'
    if printf '%s\n' "$groups" | awk -v pgid="$update_group" '
        $2 == pgid && substr($1,1,1) != "Z" && substr($1,1,1) != "X" { found=1 }
        END { exit !found }
      '; then
      fail "updater process group $update_group still has live members"
    fi
  fi
}

remove_owned_install_file() {
  if [ -e "$1" ] || [ -L "$1" ]; then
    require_regular_file "$1" 'install temporary/backup'
    rm -f "$1" || fail "cannot clean owned installer asset $1"
  fi
}


verify_recovered_signed_state() {
  [ "$signed_sequence" = none ] && return 0
  validate_signed_journal
  [ "$(read_recorded_release_sequence "$HOME/.local/share/codex/wrapper/release-sequence")" = "$signed_sequence" ] ||
    fail 'signed release sequence was not durably committed; preserving recovery journal'
  [ "$(digest_or_none "$HOME/.local/lib/codex/wrapper/release-public-key.pem")" = "$signed_key_sha" ] ||
    fail 'signed release key was not durably committed; preserving recovery journal'
}

restore_prior_executable() {
  # Caller already proved the activation state unchanged and owns the lock.
  r_actual=$1 r_backup=$2
  [ "$r_actual" != "$before_sha" ] || return 0
  [ "$r_actual" = "$candidate_sha" ] || return 1
  if [ "$before_sha" = none ]; then
    rm -f "$dest_bin" || return 1
  else
    [ "$(digest_or_none "$r_backup")" = "$before_sha" ] || return 1
    mv -f "$r_backup" "$dest_bin" || return 1
  fi
  install_sync "$dest_dir"
}

clear_install_lock() {
  for name in release-public-key.pem owner owner.next transaction transaction.next updater updater.next; do
    remove_owned_install_file "$install_lock/$name"
  done
  rmdir "$install_lock" && install_sync "$dest_dir"
}

# Recovery is serialized separately so two stale-lock reclaimers cannot both
# modify the same executable. An unrecognized or unowned lock remains closed.
recover_install_lock() {
  if ! mkdir "$recovery_gate" 2>/dev/null; then
    fail "another install recovery is active or left an uncertain gate: $recovery_gate"
  fi
  recovery_gate_owned=1
  if [ ! -d "$install_lock" ] || [ -L "$install_lock" ]; then
    fail 'install lock is not a real directory'
  fi
  for name in owner transaction; do
    if [ ! -f "$install_lock/$name" ] || [ -L "$install_lock/$name" ]; then
      fail "install lock missing valid $name; manual inspection required"
    fi
  done
  owner_is_quiescent
  install_format=$(record_value format "$install_lock/transaction")
  case $install_format in codex-install-v1|codex-install-v2) ;; *) fail 'unknown install transaction format' ;; esac
  recovered_phase=$(record_value phase "$install_lock/transaction")
  before_sha=$(record_value old_sha "$install_lock/transaction")
  candidate_sha=$(record_value new_sha "$install_lock/transaction")
  state_before_sha=$(record_value state_before "$install_lock/transaction")
  skip_upstream=$(record_value skip_upstream "$install_lock/transaction")
  upstream_version=$(record_value requested_version "$install_lock/transaction")
  if [ "$install_format" = codex-install-v2 ]; then
    signed_sequence=$(record_value signed_sequence "$install_lock/transaction") || fail 'missing journal signed sequence'
    signed_key_sha=$(record_value signed_key_sha "$install_lock/transaction") || fail 'missing journal signed key digest'
    signed_previous_sequence=$(record_value signed_previous_sequence "$install_lock/transaction") || fail 'missing journal prior sequence'
    signed_previous_key_sha=$(record_value signed_previous_key_sha "$install_lock/transaction") || fail 'missing journal prior key digest'
  else
    signed_sequence=$(record_value signed_sequence "$install_lock/transaction" 2>/dev/null || printf 'none')
    signed_key_sha=$(record_value signed_key_sha "$install_lock/transaction" 2>/dev/null || printf 'none')
  fi
  validate_signed_journal
  if ! { valid_sha_or_none "$before_sha" && valid_sha_or_none "$candidate_sha" &&
         valid_sha_or_none "$state_before_sha" &&
         { [ "$candidate_sha" != none ] || [ "$recovered_phase" = components_staging ]; }; }; then
    fail 'invalid digest in install transaction'
  fi
  case $skip_upstream in 0|1) ;; *) fail 'invalid install transaction mode' ;; esac
  case $upstream_version in
    none) upstream_version='' ;;
    *[!A-Za-z0-9._-]*|'') fail 'invalid requested version in transaction' ;;
  esac
  # Every recovery path checks the installed bytes before any destructive step.
  recovered_tmp="$dest_dir/.codex.tmp.$owner_pid"
  recovered_backup="$dest_dir/.codex.previous.$owner_pid"
  actual_sha=$(digest_or_none "$dest_bin")
  case $actual_sha in
    "$before_sha"|"$candidate_sha") ;;
    *) fail 'installed executable differs from both recorded SHA-256 values' ;;
  esac
  case $recovered_phase in
    components_staging|components_installing) acquire_component_admission recover ;;
  esac
  case $recovered_phase in
    components_staging)
      if [ "$before_sha" != "$candidate_sha" ] || [ "$skip_upstream" -ne 1 ] ||
         [ -n "$upstream_version" ] || [ "$state_before_sha" != none ] ||
         [ "$signed_sequence" != none ] || [ "$signed_key_sha" != none ]; then
        fail 'invalid component staging transaction'
      fi
      note 'recovered component staging lock without replaying installation'
      ;;
    preparing|ready|swapped)
      [ "$(activation_snapshot)" = "$state_before_sha" ] ||
        fail 'activation state changed before updater admission; manual reconciliation required'
      if [ "$install_format" = codex-install-v2 ] && [ "$signed_sequence" != none ]; then
        if ! { [ "$(read_recorded_release_sequence "$HOME/.local/share/codex/wrapper/release-sequence")" = "$signed_previous_sequence" ] &&
               [ "$(digest_or_none "$HOME/.local/lib/codex/wrapper/release-public-key.pem")" = "$signed_previous_key_sha" ]; }; then
          fail 'signed state changed before commit; preserving recovery journal'
        fi
      fi
      if [ "$recovered_phase" = preparing ] && [ "$actual_sha" != "$before_sha" ]; then
        fail 'executable changed during uncommitted preparation'
      fi
      if [ "$recovered_phase" = swapped ] && [ "$skip_upstream" -eq 1 ] &&
         [ "$actual_sha" = "$candidate_sha" ] && [ "$signed_sequence" = none ]; then
        note 'recovered committed --skip-upstream executable without rerunning updater'
      elif [ "$actual_sha" = "$candidate_sha" ] && [ "$before_sha" != "$candidate_sha" ]; then
        restore_prior_executable "$actual_sha" "$recovered_backup" ||
          fail 'previous executable backup is missing or corrupt'
        note 'restored verified prior executable after interrupted pre-updater install'
      fi
      ;;
    updating|updated)
      [ "$recovered_phase" != updating ] || updater_is_quiescent
      if ! { [ "$actual_sha" = "$candidate_sha" ] && qualified_new_activation; }; then
        [ "$recovered_phase" != updated ] || fail 'completed updater receipt contradicts activation metadata'
        fail 'updater outcome remains uncertain; preserving executable, backup and lock'
      fi
      persist_signed_release_state
      note 'reconciled already activated generation; updater was not replayed'
      ;;
    committing|committed|components_installing)
      [ "$actual_sha" = "$candidate_sha" ] || fail 'committed Wrapper executable mismatch'
      if [ "$recovered_phase" = committing ]; then
        persist_signed_release_state
      else
        verify_recovered_signed_state
      fi
      note 'recovered committed Wrapper without replaying components or updater'
      ;;
    *)
      fail "unknown install phase $recovered_phase"
      ;;
  esac
  case $recovered_phase in
    updating|updated|committing) write_install_phase committed ;;
  esac
  if [ "$recovered_phase" != components_staging ]; then
    remove_owned_install_file "$recovered_tmp"
    remove_owned_install_file "$recovered_backup"
  fi
  release_component_admission
  clear_install_lock || fail 'install lock contains unknown assets; refusing to remove'
  rmdir "$recovery_gate" || fail 'cannot release installer recovery gate'
  recovery_gate_owned=0
  signed_commit_started=0
}

prefix=${PREFIX:-$DEFAULT_PREFIX}
repo=$DEFAULT_REPO
release_tag=''
source_mode=''
binary_path=''
verify_key=''
key_sha256=''
require_signed=0
verified_release_sequence=''
verified_active_pubkey=''
upstream_version=''
skip_upstream=0
recover_only=0
all_components=0
wrapper_only=0
selected_components=''
component_releases=''
stage_only=0
no_services=0
setup_mode='auto'
setup_only=0
login_method=''

validate_component_list() {
  raw_csv=$1
  parsed=''
  old_ifs=$IFS
  IFS=','
  for item in $raw_csv; do
    [ -n "$item" ] || fail '--components must not contain empty entries'
    case $item in
      *[!A-Za-z0-9-]*) fail "unknown component in --components: $item (supported: $ALL_COMPONENTS)" ;;
    esac
    case " $ALL_COMPONENTS " in
      *" $item "*) ;;
      *) fail "unknown component in --components: $item (supported: $ALL_COMPONENTS)" ;;
    esac
    case " $parsed " in
      *" $item "*) ;;
      *) parsed="${parsed:+$parsed }$item" ;;
    esac
  done
  IFS=$old_ifs
  [ -n "$parsed" ] || fail '--components requires at least one component name'
  printf '%s\n' "$parsed"
}

record_component_release() {
  case $1 in
    *=*) cr_component=${1%%=*}; cr_tag=${1#*=} ;;
    *) fail '--component-release requires COMPONENT=TAG' ;;
  esac
  case $cr_component in
    ''|*[!A-Za-z0-9-]*) fail "invalid component in --component-release: $cr_component" ;;
  esac
  case " $ALL_COMPONENTS " in
    *" $cr_component "*) ;;
    *) fail "unknown component in --component-release: $cr_component" ;;
  esac
  validate_simple_token 'component release tag' "$cr_tag"
  case $cr_tag in
    */*) fail 'component release tag must not contain a slash' ;;
  esac
  for cr_entry in $component_releases; do
    if [ "${cr_entry%%=*}" = "$cr_component" ]; then
      [ "${cr_entry#*=}" = "$cr_tag" ] || fail "conflicting release tags for $cr_component"
      return 0
    fi
  done
  component_releases="${component_releases:+$component_releases }$cr_component=$cr_tag"
}

component_release_tag() {
  for crt_entry in $component_releases; do
    if [ "${crt_entry%%=*}" = "$1" ]; then
      printf '%s\n' "${crt_entry#*=}"
      return 0
    fi
  done
  printf '%s\n' "$1"
}

while [ "$#" -gt 0 ]; do
  case $1 in
    --prefix|--binary|--release|--repo|--verify-key|--key-sha256|--version|--components|--component-release|--login-method)
      require_value "$1" "${2:-}" ;;
  esac
  case $1 in
    --prefix)
      prefix=$2
      shift 2
      ;;
    --binary)
      [ -z "$source_mode" ] || fail 'specify at most one of --binary, --build, or --release'
      source_mode='binary'
      binary_path=$2
      shift 2
      ;;
    --build)
      [ -z "$source_mode" ] || fail 'specify at most one of --binary, --build, or --release'
      source_mode='build'
      shift
      ;;
    --release)
      [ -z "$source_mode" ] || fail 'specify at most one of --binary, --build, or --release'
      source_mode='release'
      release_tag=$2
      shift 2
      ;;
    --repo)
      repo=$2
      shift 2
      ;;
    --verify-key)
      verify_key=$2
      shift 2
      ;;
    --key-sha256)
      [ "${#2}" -eq 64 ] || fail '--key-sha256 must be 64 lowercase hex characters'
      case $2 in *[!0-9a-f]*) fail '--key-sha256 must be 64 lowercase hex characters' ;; esac
      key_sha256=$2
      shift 2
      ;;
    --require-signed)
      require_signed=1
      shift
      ;;
    --version)
      upstream_version=$2
      shift 2
      ;;
    --recover)
      recover_only=1
      shift
      ;;
    --skip-upstream)
      skip_upstream=1
      shift
      ;;
    --all)
      all_components=1
      shift
      ;;
    --wrapper-only)
      wrapper_only=1
      shift
      ;;
    --components)
      selected_components=$(validate_component_list "$2")
      shift 2
      ;;
    --component-release)
      record_component_release "$2"
      shift 2
      ;;
    --stage-only)
      stage_only=1
      shift
      ;;
    --no-services)
      no_services=1
      shift
      ;;
    --setup)
      setup_mode='always'
      shift
      ;;
    --setup-only)
      setup_only=1
      setup_mode='always'
      shift
      ;;
    --no-setup)
      setup_mode='never'
      shift
      ;;
    --login-method)
      case $2 in
        device|browser|api-key|skip) login_method=$2 ;;
        *) fail "--login-method must be one of: device, browser, api-key, skip (got $2)" ;;
      esac
      setup_mode='always'
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      fail "unknown option: $1 (try --help)"
      ;;
  esac
done

if [ "$wrapper_only" -eq 1 ] && { [ "$all_components" -eq 1 ] || [ -n "$selected_components" ]; }; then
  fail '--wrapper-only cannot be combined with --all or --components'
fi
if [ "$setup_only" -eq 1 ] && { [ -n "$source_mode" ] || [ "$recover_only" -eq 1 ] || [ "$all_components" -eq 1 ] || [ -n "$selected_components" ]; }; then
  fail '--setup-only cannot be combined with install or recovery flags'
fi
if [ -n "$component_releases" ]; then
  if [ "$recover_only" -ne 0 ] || [ "$setup_only" -ne 0 ]; then
    fail '--component-release cannot be combined with recovery or setup-only'
  fi
  for cr_selection in $component_releases; do
    cr_name=${cr_selection%%=*}
    if [ "$all_components" -ne 1 ]; then
      case " $selected_components " in
        *" $cr_name "*) ;;
        *) fail "--component-release $cr_name requires that component in --components or --all" ;;
      esac
    fi
  done
fi
if [ "$stage_only" -eq 1 ]; then
  if [ -n "$source_mode" ] || [ -n "$upstream_version" ] || [ "$recover_only" -eq 1 ] ||
     [ "$wrapper_only" -eq 1 ] || [ "$setup_only" -eq 1 ] || [ "$setup_mode" = always ] ||
     [ -n "$login_method" ]; then
    fail '--stage-only cannot be combined with Wrapper source, upstream, recovery, or setup requests'
  fi
  [ "$all_components" -eq 1 ] || [ -n "$selected_components" ] ||
    fail '--stage-only requires explicit --components or --all'
  skip_upstream=1
  no_services=1
  setup_mode=never
fi

if [ -z "${HOME:-}" ] || [ ! -d "$HOME" ]; then
  fail 'HOME must point to an existing directory'
fi
validate_simple_token 'repository' "$repo"
case $repo in
  */*) ;;
  *) fail "repository must look like owner/repo: $repo" ;;
esac

if [ -n "$upstream_version" ]; then
  case $upstream_version in
    *[!A-Za-z0-9._-]*) fail "upstream version contains unsupported characters: $upstream_version" ;;
  esac
fi

script_dir=''
if [ -f "$0" ]; then
  script_dir=$(
    CDPATH='' cd -- "$(dirname -- "$0")" 2>/dev/null &&
      pwd -P
  ) || fail 'cannot resolve script directory'
fi

work_parent=${TMPDIR:-"$prefix/tmp"}
if [ ! -d "$work_parent" ]; then
  if [ -d "$HOME/.cache" ]; then
    work_parent="$HOME/.cache"
  elif [ -d /tmp ]; then
    work_parent=/tmp
  else
    work_parent="$HOME"
  fi
fi
work="$work_parent/.codex-wrapper-install.$$"
if ! mkdir "$work" 2>/dev/null; then
  fail "installer temporary directory already exists: $work"
fi
chmod 0700 "$work"

# The installed executable and activation pointer cannot be renamed atomically
# together. This transaction records both expected byte states before swap and
# never repeats an updater whose completion is unknown.
staged_tmp=''
backup_bin=''
install_lock=''
recovery_gate=''
lock_owned=0
recovery_gate_owned=0
component_admission_open=0
swap_pending=0
install_committed=0
signed_commit_started=0
before_sha=none
candidate_sha=none
state_before_sha=none

finish_install() {
  result=$1
  trap - EXIT HUP INT TERM
  set +e

  if [ "$swap_pending" -eq 1 ] && [ "$install_committed" -eq 0 ] && [ "$signed_commit_started" -eq 0 ]; then
    # A failed updater may already have committed the new generation. Never
    # restore an old Wrapper over changed authoritative activation state.
    installed_now=$(digest_or_none "$dest_bin")
    state_now=$(activation_snapshot)
    if [ "$state_now" = "$state_before_sha" ] &&
       restore_prior_executable "$installed_now" "$backup_bin"; then
      swap_pending=0
      note 'restored verified previous executable after failed install'
    fi

    if [ "$swap_pending" -eq 1 ]; then
      printf '%s\n' "codex install: unsafe to restore executable; preserving $install_lock and backup for explicit --recover" >&2
      result=1
    fi
  fi

  if [ "$signed_commit_started" -eq 1 ] && [ "$install_committed" -eq 0 ]; then
    printf '%s\n' "codex install: signed commit incomplete; preserving $install_lock for explicit --recover" >&2
    result=1
  fi
  release_component_admission
  if [ "$swap_pending" -eq 0 ] || [ "$install_committed" -eq 1 ]; then
    remove_owned_install_file "$backup_bin"
    remove_owned_install_file "$staged_tmp"
    if [ "$lock_owned" -eq 1 ] && ! clear_install_lock; then
      printf '%s\n' "codex install: install lock cleanup failed: $install_lock" >&2
      result=1
    fi
  fi
  if [ "$recovery_gate_owned" -eq 1 ]; then
    if ! rmdir "$recovery_gate"; then
      printf '%s\n' "codex install: recovery gate cleanup failed: $recovery_gate" >&2
      result=1
    fi
  fi
  rm -rf "$work"
  exit "$result"
}
trap 'finish_install "$?"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

commit_wrapper_transaction() {
  # Retain the installer lock for component serialization, but never undo
  # the qualified Wrapper if independent component installation fails.
  write_install_phase committed
  install_committed=1
  swap_pending=0
}

# The child Wrapper must use the installer's runtime roots, including in recovery.
PREFIX=$prefix
export PREFIX
if [ -n "${TMPDIR:-}" ]; then
  export TMPDIR
fi

dest_dir="$prefix/bin"
dest_bin="$dest_dir/codex"
install_lock="$dest_dir/.codex-install.lock"
recovery_gate="$dest_dir/.codex-install.recovering"
if [ "$recover_only" -eq 1 ]; then
  if [ -n "$source_mode" ] || [ -n "$upstream_version" ] || [ "$skip_upstream" -ne 0 ] ||
     [ -n "$verify_key" ] || [ -n "$key_sha256" ] || [ "$require_signed" -ne 0 ] ||
     [ "$all_components" -ne 0 ] || [ "$wrapper_only" -ne 0 ] || [ -n "$selected_components" ] ||
     [ "$no_services" -ne 0 ] || [ "$setup_mode" != 'auto' ] || [ "$setup_only" -ne 0 ] ||
     [ -n "$login_method" ]; then
    fail '--recover may only be combined with --prefix'
  fi
  [ -d "$dest_dir" ] || fail "install directory does not exist: $dest_dir"
  if [ -e "$install_lock" ] || [ -L "$install_lock" ]; then
    recover_install_lock
  else
    [ ! -e "$recovery_gate" ] || fail 'unsettled recovery gate; manual review required'
    note 'no unfinished installer transaction'
  fi
  exit 0
fi

if [ "$require_signed" -eq 1 ] && [ "$source_mode" != release ] && [ "$stage_only" -ne 1 ]; then
  fail '--require-signed is supported only with --release; local bundle/binary/build sources have no signature proof'
fi

component_verify_key_path=''
default_key="$HOME/.local/lib/codex/wrapper/release-public-key.pem"

select_release_verifier() {
  [ -z "$verify_key" ] || return 0
  if [ -e "$default_key" ] || [ -L "$default_key" ]; then
    verify_key=$default_key
  elif [ -n "$PINNED_RELEASE_PUBKEY_SHA256" ]; then
    verify_key="$work/embedded-release-public-key.pem"
    write_embedded_release_pubkey "$verify_key"
    key_sha256=${key_sha256:-$PINNED_RELEASE_PUBKEY_SHA256}
  fi
}

check_verifier_pin() {
  require_regular_file "$1" 'verifier public key'
  if [ -n "$key_sha256" ]; then
    pin_actual=$(sha256_hex "$1")
    [ "$pin_actual" = "$key_sha256" ] ||
      fail "verifier public key SHA-256 mismatch (expected $key_sha256, got $pin_actual)"
  fi
}

ensure_component_verify_key() {
  [ -z "$component_verify_key_path" ] || return 0
  if [ -n "$verified_active_pubkey" ]; then
    require_regular_file "$verified_active_pubkey" 'component verifier public key'
    component_verify_key_path=$verified_active_pubkey
  else
    select_release_verifier
    [ -n "$verify_key" ] || fail 'signed component verification requires --verify-key or installed release-public-key.pem'
    check_verifier_pin "$verify_key"
    component_verify_key_path=$verify_key
  fi
}

publish_generation_link() (
  l_path=$1 l_target=$2
  l_tmp="$(dirname -- "$l_path")/.$(basename -- "$l_path").tmp.$$"
  rm -f "$l_tmp"
  ln -s "$l_target" "$l_tmp"
  # -T is supported by Termux coreutils; never unlink the active link first.
  mv -Tf "$l_tmp" "$l_path" || { rm -f "$l_tmp"; fail "cannot publish $l_path"; }
  install_sync "$(dirname -- "$l_path")"
)

update_generation_links() {
  u_root=$1 u_gen=$2
  mkdir -p "$u_root/generations"
  chmod 0700 "$u_root" "$u_root/generations"
  u_prev=$(readlink "$u_root/current" 2>/dev/null || :)
  if [ -n "$u_prev" ] && [ "$u_prev" != "generations/$u_gen" ]; then
    publish_generation_link "$u_root/previous" "$u_prev"
  fi
  publish_generation_link "$u_root/current" "generations/$u_gen"
}

find_runit_service_script() {
  # An explicitly invoked checkout ships the matching supervisor source.
  # Remote/stdin installers use the helper from the selected tunnel bundle.
  if [ -n "$script_dir" ] && [ -f "$script_dir/scripts/runit_service.py" ] &&
     [ ! -L "$script_dir/scripts/runit_service.py" ]; then
    printf '%s\n' "$script_dir/scripts/runit_service.py"
    return 0
  fi
  r_installed="$HOME/.local/lib/codex/transport/tunnel-client/current/scripts/runit_service.py"
  if [ -f "$r_installed" ] && [ ! -L "$r_installed" ]; then
    printf '%s\n' "$r_installed"
    return 0
  fi
  return 1
}

component_specs() {
  c_tag=$1 c_version=0.1.0
  case $c_tag in
    codex-ext) c_path=ext ;;
    tunnel-client) c_path=transport/tunnel-client; c_version=v0.0.21 ;;
    termux-shell-mcp|termux-codex-mcp|termux-chatgpt-mcp) c_path="mcp/${c_tag%-mcp}" ;;
    chatgpt-provider) c_path=providers/chatgpt ;;
    termux-orch) c_path=mcp/termux-orch ;;
    *) fail "unsupported component: $c_tag" ;;
  esac
  printf '%s:%s\n' "$c_path" "$c_version"
}

tunnel_client_updated=0

install_atomic_prefix_binary() {
  i_src=$1
  i_name=$2
  i_tmp="$dest_dir/.${i_name}.tmp.$$"
  rm -f "$i_tmp"
  cp "$i_src" "$i_tmp"
  chmod 0755 "$i_tmp"
  publish_install_file "$i_tmp" "$dest_dir/$i_name"
}

run_runit_service_action() {
  a_py=$1
  a_script=$2
  shift 2
  a_out=$("$a_py" "$a_script" --home "$HOME" --prefix "$prefix" "$@") || return 1
  # A successful CLI invocation is not proof that the requested image is active.
  printf '%s\n' "$a_out" | "$a_py" -c '
import json, sys
result = json.load(sys.stdin)
state = result.get("activation_state")
if result.get("enrolled") is True:
    sys.exit(0)
if state == "pending_activation":
    print("codex install: activation pending for " + result["service"] + ": "
          + result.get("deferred_reason", "selected and running images differ"), file=sys.stderr)
elif state in ("stopped", "not_enrolled"):
    print("codex install: generation selected; service " + result["service"]
          + " is " + state, file=sys.stderr)
elif state != "active":
    print("codex install: service activation could not be verified", file=sys.stderr)
    sys.exit(1)
'
}

service_matches_target() {
  m_py=$1
  m_script=$2
  m_comp=$3
  m_bin=$4
  m_svc=$5
  m_gen=$6
  m_runner_comp=${7:-}
  m_runner_bin=${8:-}
  [ -d "$prefix/var/service/$m_svc" ] || return 1
  set -- --component "$m_comp" --binary "$m_bin" --service "$m_svc"
  if [ -n "$m_runner_comp" ]; then
    set -- "$@" --runner-component "$m_runner_comp" --runner-binary "$m_runner_bin"
  fi
  m_out=$("$m_py" "$m_script" --home "$HOME" --prefix "$prefix" "$@" status 2>/dev/null) || return 1
  printf '%s\n' "$m_out" | "$m_py" -c '
import json, sys
target = sys.argv[1]
d = json.load(sys.stdin)
ok = (
    d.get("activation_state") == "active"
    and (d.get("running_generation") or {}).get("version") == target
    and (d.get("selected_generation") or {}).get("version") == target
    and not (d.get("running_generation") or {}).get("deleted_image")
)
raise SystemExit(0 if ok else 1)
' "$m_gen" >/dev/null 2>&1
}

ensure_chatgpt_profile_config() {
  e_bin=$1
  e_cfg="$HOME/.codex/chatgpt.config.toml"
  if [ -e "$e_cfg" ] || [ -L "$e_cfg" ]; then
    return 0
  fi
  [ -x /system/bin/linker64 ] || return 0
  mkdir -p "$HOME/.codex"
  chmod 0700 "$HOME/.codex"
  e_tmp="$HOME/.codex/.chatgpt.config.toml.tmp.$$"
  rm -f "$e_tmp"
  if "$e_bin" print-codex-profile --standalone > "$e_tmp" 2>/dev/null; then
    chmod 0600 "$e_tmp"
    publish_install_file "$e_tmp" "$e_cfg"
    note "generated default $e_cfg"
  else
    rm -f "$e_tmp"
  fi
}

# Helpers inherit the component plan from activate_component_service, and use
# the same supervisor command for enrollment and activation (including Orch).
component_action() {
  ca_service=$1; shift
  run_runit_service_action "$ac_py" "$ac_script" --component "$ac_comp" \
    --binary "$ac_bin" --service "$ca_service" "$@" >/dev/null
}

component_matches() {
  service_matches_target "$ac_py" "$ac_script" "$ac_comp" "$ac_bin" "$1" "$ac_gen" "${2:-}" "${3:-}"
}

enroll_direct_service() {
  ed_service=$1; shift
  if [ ! -d "$prefix/var/service/$ed_service" ]; then
    update_generation_links "$ac_root" "$ac_gen"
    component_action "$ed_service" enroll "$@"
  fi
}

# Provider state-format changes must not bypass the compatible activation
# owner by publishing current during a stage-only or unavailable-supervisor
# install. First installation has no prior generation to preserve.
select_component_without_activation() {
  if [ "$ac_tag" = chatgpt-provider ] &&
     { [ -e "$ac_root/current" ] || [ -L "$ac_root/current" ]; }; then
    if [ ! -L "$ac_root/current" ] ||
       [ "$(readlink "$ac_root/current")" != "generations/$ac_gen" ]; then
      note "staged $ac_tag ($ac_gen); explicit compatible Provider activation required"
    fi
    # Do not even republish an unchanged existing Provider selection.
    return 0
  fi
  update_generation_links "$ac_root" "$ac_gen"
}

activate_component_service() {
  ac_tag=$1 ac_comp=$2 ac_bin=$3 ac_root=$4 ac_gen=$5
  if [ "$no_services" -eq 1 ] || [ ! -x /system/bin/linker64 ] || [ "$ac_tag" = tunnel-client ]; then
    select_component_without_activation
    return 0
  fi
  ac_py=$(find_tool python3 || :)
  ac_sv=$(find_tool sv || :)
  ac_script=$(find_runit_service_script || :)
  if [ -z "$ac_py" ] || [ -z "$ac_sv" ] || [ -z "$ac_script" ]; then
    select_component_without_activation
    note "staged $ac_tag ($ac_gen); install python and termux-services to supervise runit service"
    return 0
  fi

  case $ac_tag in
    chatgpt-provider)
      # The signed tunnel bundle supplies the supervisor. An older helper
      # cannot safely perform Provider selection/enrollment or rollback.
      if [ "$("$ac_py" "$ac_script" --provider-activation-protocol 2>/dev/null || :)" != 3 ]; then
        select_component_without_activation
        note "staged $ac_tag ($ac_gen); compatible Provider activation supervisor required"
        return 0
      fi
      ac_start_provider=0
      if [ ! -f "$prefix/var/service/chatgpt-provider/run" ]; then
        if [ -L "$ac_root/current" ] &&
           [ "$(readlink "$ac_root/current")" != "generations/$ac_gen" ]; then
          note "staged $ac_tag ($ac_gen); existing Provider selection requires compatible activation"
          return 0
        fi
        # Select only the first generation, under the actual supervisor.
        component_action chatgpt-provider activate "$ac_gen"
        component_action chatgpt-provider enroll --arg serve
        ac_start_provider=1
      fi
      if ! component_matches chatgpt-provider; then
        if [ "$ac_start_provider" -eq 1 ]; then
          component_action chatgpt-provider activate "$ac_gen" --start-provider --readiness-cmd 'curl -fsS http://127.0.0.1:4319/healthz'
        else
          component_action chatgpt-provider activate "$ac_gen" --readiness-cmd 'curl -fsS http://127.0.0.1:4319/healthz'
        fi
      fi
      return 0 ;;
    termux-orch)
      ac_relay_health="$HOME/.local/state/codex/services/termux-orch-relay/health.url"
      enroll_direct_service termux-orch-relay --arg relay --arg --bind --arg 127.0.0.1:0 \
        --arg --health-url-file --arg "$ac_relay_health" --arg --poll-ms --arg 2000 ;;
    termux-shell-mcp|termux-codex-mcp|termux-chatgpt-mcp) ;;
    *) fail "unsupported service component: $ac_tag" ;;
  esac
  ac_short=${ac_tag%-mcp}
  ac_yaml="$HOME/.config/codex/tunnels/$ac_short.yaml"
  ac_svc="$ac_short-tunnel"
  if [ ! -f "$ac_yaml" ]; then
    if [ "$ac_tag" = termux-orch ]; then
      if ! component_matches termux-orch-relay; then
        component_action termux-orch-relay activate "$ac_gen"
      fi
    else
      update_generation_links "$ac_root" "$ac_gen"
    fi
    note "staged $ac_tag ($ac_gen); tunnel config missing ($ac_yaml)"
    return 0
  fi
  set -- --runner-component transport/tunnel-client --runner-binary tunnel-client
  if [ ! -d "$prefix/var/service/$ac_svc" ]; then
    if [ "$ac_tag" != termux-orch ]; then
      update_generation_links "$ac_root" "$ac_gen"
    fi
    component_action "$ac_svc" "$@" enroll --arg run --arg --config --arg "$ac_yaml" \
      --arg --mcp.stdio-send-initialized-notification
  fi
  if [ "$ac_tag" = termux-orch ]; then
    set -- "$@" --companion-service termux-orch-relay
  fi
  if [ "$tunnel_client_updated" -eq 1 ] ||
     ! component_matches "$ac_svc" transport/tunnel-client tunnel-client ||
     { [ "$ac_tag" = termux-orch ] && ! component_matches termux-orch-relay; }; then
    component_action "$ac_svc" "$@" activate "$ac_gen"
  fi
}

unpack_release_archive() (
  archive=$1 target=$2 tar_cmd=$3
  listing=$("$tar_cmd" -tzf "$archive") || fail "cannot list archive $archive"
  if printf '%s\n' "$listing" | grep -E '(^/|(^|/)\.\.(/|$))' >/dev/null 2>&1; then
    fail 'release tarball contains unsafe path entries'
  fi
  mkdir -p "$target"
  "$tar_cmd" -xzf "$archive" -C "$target"
)

matches_regular_file() {
  [ -f "$1" ] && [ ! -L "$1" ] && cmp -s "$1" "$2"
}

install_signed_component() {
  ic_tag=$1
  ic_release=$(component_release_tag "$ic_tag")
  ic_spec=$(component_specs "$ic_tag")
  ic_comp=${ic_spec%%:*}
  ic_bin=$ic_tag
  ic_asset="$ic_tag-aarch64-linux-android.tar.gz"
  ic_default_ver=${ic_spec#*:}

  ensure_component_verify_key
  ic_openssl=$(find_tool openssl) || fail 'openssl is required for Ed25519 signed component verification'
  ic_tar=$(find_tool tar) || fail 'tar is required to unpack component release assets'
  find_tool gzip >/dev/null 2>&1 || fail 'gzip is required to unpack component release assets'

  ic_work="$work/comp-$ic_tag"
  mkdir -p "$ic_work/extract"
  chmod 0700 "$ic_work" "$ic_work/extract"
  ic_url="https://github.com/$repo/releases/download/$ic_release"
  ic_sums="$ic_work/SHA256SUMS"
  ic_sig="$ic_work/SHA256SUMS.sig"
  ic_tb="$ic_work/$ic_asset"
  ic_tb_sha="$ic_work/$ic_asset.sha256"

  note "downloading signed $ic_tag from release $ic_release ($repo)"
  fetch_release_manifest "$ic_url" "$ic_work"
  verify_ed25519_sig "$ic_openssl" "$component_verify_key_path" "$ic_sums" "$ic_sig"
  ic_seq=$(verify_component_sums_headers "$ic_sums" "$ic_tag")
  ic_cmt=$(parse_signed_sums_commit "$ic_sums")
  ic_cmt8=$(printf '%.8s\n' "$ic_cmt")

  ic_seq_dir="$HOME/.local/share/codex/components"
  ic_seq_file="$ic_seq_dir/${ic_tag}.sequence"
  ic_prev_seq=$(read_recorded_release_sequence "$ic_seq_file")
  require_release_sequence "$ic_seq" "$ic_prev_seq" "$ic_tag"

  fetch_https "$ic_url/$ic_asset" "$ic_tb" "$MAX_COMPONENT_TARBALL_BYTES"
  verify_sha256_file "$ic_tb" "$ic_sums" "$ic_asset"
  if fetch_optional_https "$ic_url/$ic_asset.sha256" "$ic_tb_sha" "$MAX_SHA256_BYTES"; then
    verify_sha256_file "$ic_tb" "$ic_tb_sha" "$ic_asset"
  fi

  unpack_release_archive "$ic_tb" "$ic_work/extract" "$ic_tar"
  require_regular_file "$ic_work/extract/bin/$ic_bin" "$ic_tag bin/$ic_bin"
  require_regular_file "$ic_work/extract/SHA256SUMS" "$ic_tag bundle checksums"
  verify_bundle_checksums "$ic_work/extract" "$ic_work/extract/SHA256SUMS"
  verify_sha256_file "$ic_work/extract/bin/$ic_bin" "$ic_work/extract/SHA256SUMS" "bin/$ic_bin"
  if [ "$ic_tag" = 'tunnel-client' ]; then
    require_regular_file "$ic_work/extract/scripts/runit_service.py" 'tunnel supervisor'
    verify_sha256_file "$ic_work/extract/scripts/runit_service.py" "$ic_work/extract/SHA256SUMS" 'scripts/runit_service.py'
  fi

  ic_ver=$ic_default_ver
  if [ "$ic_tag" = 'tunnel-client' ] && [ -f "$ic_work/extract/build.json" ]; then
    ic_parsed_ver=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$ic_work/extract/build.json" | head -n 1)
    case $ic_parsed_ver in
      ''|*[!A-Za-z0-9._-]*) ;;
      *) ic_ver=$ic_parsed_ver ;;
    esac
  fi
  ic_gen="${ic_ver}-${ic_cmt8}"
  ic_root="$HOME/.local/lib/codex/$ic_comp"
  ic_gen_dir="$ic_root/generations/$ic_gen"
  mkdir -p "$ic_root/generations"
  chmod 0700 "$ic_root" "$ic_root/generations"

  ic_new_bin_sha=$(sha256_hex "$ic_work/extract/bin/$ic_bin")
  ic_cur_bin_sha=$(digest_or_none "$ic_root/current/$ic_bin")
  if [ "$ic_tag" = 'tunnel-client' ] && [ "$ic_new_bin_sha" != "$ic_cur_bin_sha" ]; then
    tunnel_client_updated=1
  fi

  if [ -e "$ic_gen_dir" ] || [ -L "$ic_gen_dir" ]; then
    if ! { [ -d "$ic_gen_dir" ] && [ ! -L "$ic_gen_dir" ]; }; then
      fail "generation path is not a real directory: $ic_gen_dir"
    fi
    if ! { [ -d "$ic_gen_dir/signed" ] && [ ! -L "$ic_gen_dir/signed" ] &&
      matches_regular_file "$ic_gen_dir/bin/$ic_bin" "$ic_work/extract/bin/$ic_bin" &&
      [ -x "$ic_gen_dir/$ic_bin" ] &&
      matches_regular_file "$ic_gen_dir/$ic_bin" "$ic_work/extract/bin/$ic_bin" &&
      matches_regular_file "$ic_gen_dir/SHA256SUMS" "$ic_work/extract/SHA256SUMS" &&
      matches_regular_file "$ic_gen_dir/signed/SHA256SUMS" "$ic_sums" &&
      matches_regular_file "$ic_gen_dir/signed/SHA256SUMS.sig" "$ic_sig"; }; then
      fail "immutable generation identity conflict; refusing to replace $ic_gen_dir"
    fi
    verify_bundle_checksums "$ic_gen_dir" "$ic_work/extract/SHA256SUMS"
    ic_key="$ic_gen_dir/signed/release-public-key.pem"
    if [ -e "$ic_key" ] || [ -L "$ic_key" ]; then
      require_regular_file "$ic_key" 'generation release public key'
      cmp -s "$ic_key" "$component_verify_key_path" ||
        fail "immutable generation public key conflict; refusing to reuse $ic_gen_dir"
    else
      ic_key_tmp="$ic_gen_dir/signed/.release-public-key.pem.tmp.$$"
      if [ -e "$ic_key_tmp" ] || [ -L "$ic_key_tmp" ]; then
        fail "generation public key staging collision: $ic_key_tmp"
      fi
      cp "$component_verify_key_path" "$ic_key_tmp"
      chmod 0600 "$ic_key_tmp"
      publish_install_file "$ic_key_tmp" "$ic_key"
    fi
  else
    ic_stage="$ic_root/generations/.${ic_gen}.stage.$$"
    if [ -e "$ic_stage" ] || [ -L "$ic_stage" ]; then
      fail "generation staging collision: $ic_stage"
    fi
    mkdir -p "$ic_stage/signed"
    cp -R "$ic_work/extract/." "$ic_stage/"
    cp "$ic_work/extract/bin/$ic_bin" "$ic_stage/$ic_bin"
    cp "$ic_sums" "$ic_sig" "$ic_stage/signed/"
    cp "$component_verify_key_path" "$ic_stage/signed/release-public-key.pem"
    if [ -f "$ic_tb_sha" ]; then
      cp "$ic_tb_sha" "$ic_stage/signed/"
    fi
    chmod 0700 "$ic_stage" "$ic_stage/bin" "$ic_stage/signed" "$ic_stage/bin/$ic_bin" "$ic_stage/$ic_bin"
    chmod 0600 "$ic_stage/signed/"*
    chmod 0600 "$ic_stage/SHA256SUMS"
    if [ -d "$ic_stage/scripts" ]; then
      chmod 0700 "$ic_stage/scripts"
      chmod 0755 "$ic_stage/scripts/"* 2>/dev/null || :
    fi
    if [ -d "$ic_stage/host" ]; then
      chmod 0700 "$ic_stage/host"
      chmod 0600 "$ic_stage/host/"* 2>/dev/null || :
      if [ -f "$ic_stage/host/manager.py" ]; then
        chmod 0700 "$ic_stage/host/manager.py"
      fi
    fi
    install_sync "$ic_stage/$ic_bin"
    install_sync "$ic_stage"
    mv "$ic_stage" "$ic_gen_dir" || fail "cannot publish immutable generation $ic_gen_dir"
    install_sync "$ic_root/generations"
  fi

  # Admission is durable before any selection or execution.
  mkdir -p "$ic_seq_dir"
  chmod 0700 "$ic_seq_dir"
  install_sync "$(dirname -- "$ic_seq_dir")"
  ic_seq_tmp="$ic_seq_dir/.${ic_tag}.sequence.tmp.$$"
  printf '%s\n' "$ic_seq" > "$ic_seq_tmp"
  chmod 0600 "$ic_seq_tmp"
  publish_install_file "$ic_seq_tmp" "$ic_seq_file"

  if [ "$stage_only" -eq 1 ]; then
    note "staged verified $ic_tag generation $ic_gen (sequence $ic_seq); selection unchanged"
    return 0
  fi

  if [ "$ic_tag" = 'codex-ext' ]; then
    install_atomic_prefix_binary "$ic_gen_dir/bin/codex-ext" codex-ext
    publish_generation_link "$dest_dir/cdx" codex-ext
    update_generation_links "$ic_root" "$ic_gen"
  else
    activate_component_service "$ic_tag" "$ic_comp" "$ic_bin" "$ic_root" "$ic_gen"
    if [ "$ic_tag" = 'chatgpt-provider' ]; then
      ensure_chatgpt_profile_config "$ic_gen_dir/bin/chatgpt-provider"
    fi
  fi

  note "installed $ic_tag generation $ic_gen (sequence $ic_seq)"
}

tty_available() {
  [ -t 1 ] && [ -r /dev/tty ] && [ -w /dev/tty ]
}

tty_prompt() {
  tp_msg=$1
  tp_def=${2:-}
  if tty_available; then
    printf '%s' "$tp_msg" > /dev/tty
    IFS= read -r tp_ans < /dev/tty || tp_ans=''
    if [ -z "$tp_ans" ] && [ -n "$tp_def" ]; then
      tp_ans=$tp_def
    fi
    printf '%s\n' "$tp_ans"
  else
    printf '%s\n' "$tp_def"
  fi
}

tty_prompt_secret() {
  ts_msg=$1
  tty_available || return 1
  printf '%s' "$ts_msg" > /dev/tty
  stty -echo < /dev/tty 2>/dev/null || :
  IFS= read -r ts_val < /dev/tty || ts_val=''
  stty echo < /dev/tty 2>/dev/null || :
  printf '\n' > /dev/tty
  printf '%s' "$ts_val"
}

perform_codex_login() {
  pl_method=$1; shift
  [ "$#" -ne 0 ] || set -- "$dest_bin"
  case $pl_method in
    device|1)
      note "starting Device Code login (follow URL and one-time code on screen)..."
      "$@" login --device-auth ;;
    browser|2) "$@" login ;;
    api-key|3)
      pl_key=${OPENAI_API_KEY:-}
      if [ -z "$pl_key" ]; then
        pl_key=$(tty_prompt_secret 'OpenAI API key (input hidden, empty skips): ') || return 0
      fi
      [ -n "$pl_key" ] || { note 'skipped API key login'; return 0; }
      printf '%s\n' "$pl_key" | "$@" login --with-api-key
      pl_key='' ;;
    skip|4|'') return 0 ;;
    *) fail "unknown login method: $pl_method" ;;
  esac
}

setup_codex_accounts() {
  [ -x "$dest_bin" ] || fail "codex binary not found at $dest_bin; install wrapper first"
  if [ -n "$login_method" ]; then
    perform_codex_login "$login_method"
    return 0
  fi
  tty_available || return 0

  printf '\n=== Codex Account Setup ===\n' > /dev/tty
  sca_relogin=y
  if "$dest_bin" login status >/dev/tty 2>&1; then
    sca_relogin=$(tty_prompt 'Default account already configured. Re-authenticate default account? [y/N]: ' 'n')
  else
    printf 'Default account is not logged in. ' > /dev/tty
  fi
  case $sca_relogin in
    y|Y|yes|YES)
      printf 'Select login method:\n  1) Device Code (codex login --device-auth) [default]\n  2) Browser OAuth (codex login)\n  3) API Key (hidden input)\n  4) Skip\n' > /dev/tty
      sca_choice=$(tty_prompt 'Choice [1]: ' '1')
      perform_codex_login "$sca_choice" ;;
  esac

  if [ -x "$dest_dir/cdx" ]; then
    printf '\nConfigured cdx profiles:\n' > /dev/tty
    "$dest_dir/cdx" profile list --no-daemon-check > /dev/tty 2>&1 || :
    while true; do
      sca_add=$(tty_prompt 'Create/login an additional cdx account profile? [y/N]: ' 'n')
      case $sca_add in
        y|Y|yes|YES)
          sca_name=$(tty_prompt 'Profile name (e.g. work, alt): ' '')
          [ -n "$sca_name" ] || break
          if ! "$dest_dir/cdx" profile create "$sca_name" >/dev/tty 2>&1; then
            note "using existing or failed profile '$sca_name'"
          fi
          printf 'Login "%s" using:\n  1) Device Code (cdx use %s login --device-auth) [default]\n  2) Browser OAuth\n  3) API Key (hidden input)\n  4) Skip\n' \
            "$sca_name" "$sca_name" > /dev/tty
          sca_pchoice=$(tty_prompt 'Choice [1]: ' '1')
          perform_codex_login "$sca_pchoice" "$dest_dir/cdx" use "$sca_name"
          ;;
        *)
          break
          ;;
      esac
    done
  fi
}

setup_chatgpt_provider() {
  tty_available || return 0
  scp_bin="$HOME/.local/lib/codex/providers/chatgpt/current/chatgpt-provider"
  [ -x "$scp_bin" ] || return 0
  scp_py=$(find_tool python3 || :)
  scp_tok="$HOME/.local/state/codex/providers/chatgpt/control.token"
  scp_auth='unknown'
  if [ -n "$scp_py" ] && [ -f "$scp_tok" ]; then
    scp_auth=$("$scp_py" - "$scp_tok" <<'PYEOF' 2>/dev/null || printf 'stopped'
import json, sys, urllib.request
tok = open(sys.argv[1]).read().strip()
req = urllib.request.Request("http://127.0.0.1:4319/control/status", headers={"Authorization": f"Bearer {tok}"})
with urllib.request.urlopen(req, timeout=15) as r:
    d = json.loads(r.read().decode())
print(d.get("auth_state") or "unknown")
PYEOF
)
  fi
  printf '\n=== ChatGPT Desktop Provider ===\n' > /dev/tty
  printf 'Current status: %s\n' "$scp_auth" > /dev/tty
  if [ "$scp_auth" = 'authenticated' ]; then
    return 0
  fi
  scp_host="$HOME/.local/lib/codex/host/chatgpt-desktop/current"
  scp_mgr="$HOME/.local/lib/codex/providers/chatgpt/current/host/manager.py"
  if [ ! -e "$scp_host" ] && [ -f "$scp_mgr" ] && [ -n "$scp_py" ]; then
    scp_inst=$(tty_prompt 'ChatGPT Desktop AppHost is not installed yet. Install it now (~400 MB)? [y/N]: ' 'n')
    case $scp_inst in
      y|Y|yes|YES)
        "$scp_py" "$scp_mgr" install --provider-bin "$scp_bin" >/dev/tty 2>&1 ||
          note 'AppHost install failed; run manager.py install later'
        ;;
    esac
  fi
  if [ -e "$scp_host" ] && [ -n "$scp_py" ] && [ -f "$scp_tok" ]; then
    scp_open=$(tty_prompt 'Open ChatGPT Desktop viewer in browser to sign in (if needed)? [y/N]: ' 'n')
    case $scp_open in
      y|Y|yes|YES)
        "$scp_py" - "$scp_tok" <<'PYEOF' >/dev/tty 2>&1 || :
import json, sys, urllib.request
tok = open(sys.argv[1]).read().strip()
for path in ("/control/host/restart", "/control/viewer/open"):
    req = urllib.request.Request(f"http://127.0.0.1:4319{path}", data=b"", method="POST", headers={"Authorization": f"Bearer {tok}"})
    with urllib.request.urlopen(req, timeout=90) as r:
        print(path, r.read().decode())
PYEOF
        ;;
    esac
  fi
}

setup_tunnels() {
  tty_available || return 0
  st_dir="$HOME/.config/codex/tunnels"
  st_missing=0
  printf '\n=== OpenAI MCP Tunnels ===\n' > /dev/tty
  for st_name in termux-shell termux-codex termux-chatgpt termux-orch; do
    if [ -f "$st_dir/${st_name}.yaml" ]; then
      printf '  * %-15s configured\n' "$st_name" > /dev/tty
    else
      printf '  * %-15s not configured\n' "$st_name" > /dev/tty
      st_missing=1
    fi
  done
  [ "$st_missing" -eq 1 ] || return 0
  st_cfg=$(tty_prompt 'Configure missing MCP tunnel YAML files now (optional)? [y/N]: ' 'n')
  case $st_cfg in
    y|Y|yes|YES) ;;
    *) return 0 ;;
  esac
  if [ -n "${CONTROL_PLANE_API_KEY:-}" ]; then
    st_api_key=$CONTROL_PLANE_API_KEY
  else
    st_api_key=$(tty_prompt_secret 'CONTROL_PLANE_API_KEY (hidden, empty cancels): ') || return 0
  fi
  [ -n "$st_api_key" ] || return 0
  mkdir -p "$st_dir"
  chmod 0700 "$st_dir"
  for st_tag in termux-shell-mcp termux-codex-mcp termux-chatgpt-mcp termux-orch; do
    st_n=${st_tag%-mcp}
    st_spec=$(component_specs "$st_tag")
    st_comp=${st_spec%%:*}
    st_bin=$st_tag
    st_svc="$st_n-tunnel"
    [ ! -f "$st_dir/${st_n}.yaml" ] || continue
    st_tid=$(tty_prompt "Tunnel ID for $st_n (e.g. tunnel_..., blank skips): " '')
    [ -n "$st_tid" ] || continue
    validate_simple_token 'tunnel_id' "$st_tid"
    st_yaml="$st_dir/${st_n}.yaml"
    st_ytmp="$st_dir/.${st_n}.yaml.tmp.$$"
    cat > "$st_ytmp" <<EOF
config_version: 1
control_plane:
  base_url: "https://api.openai.com"
  tunnel_id: "$st_tid"
  api_key: "$st_api_key"
health:
  listen_addr: "127.0.0.1:0"
  url_file: "$HOME/.local/state/codex/services/$st_svc/health.url"
admin_ui:
  codex_enabled: false
  open_browser: false
log:
  level: info
  format: json
mcp:
  commands:
    - channel: main
      command: "$HOME/.local/lib/codex/$st_comp/current/$st_bin"
EOF
    chmod 0600 "$st_ytmp"
    publish_install_file "$st_ytmp" "$st_yaml"
    if [ "$no_services" -eq 0 ] && [ -L "$HOME/.local/lib/codex/$st_comp/current" ]; then
      st_cur_ver=$(basename -- "$(readlink "$HOME/.local/lib/codex/$st_comp/current")")
      activate_component_service "$st_tag" "$st_comp" "$st_bin" "$HOME/.local/lib/codex/$st_comp" "$st_cur_ver" || :
    fi
  done
  st_api_key=''
}

run_setup_wizard() {
  setup_codex_accounts
  setup_chatgpt_provider
  setup_tunnels
  note "setup complete (run 'codex', 'cdx', 'cdx -p chatgpt', or 'codex login --device-auth' anytime)"
}

maybe_run_components_and_setup() {
  mr_list=''
  if [ "$all_components" -eq 1 ]; then
    mr_list=$ALL_COMPONENTS
  elif [ -n "$selected_components" ]; then
    mr_list=$selected_components
  elif [ "$wrapper_only" -eq 0 ] && [ "$skip_upstream" -eq 0 ] && \
       [ "$source_mode" = 'release' ] && [ "$release_tag" = 'wrapper' ] && \
       [ -x /system/bin/linker64 ]; then
    mr_list=$ALL_COMPONENTS
  fi

  if [ -n "$mr_list" ]; then
    acquire_component_admission install
    if [ "$stage_only" -ne 1 ]; then
      write_install_phase components_installing
    fi
    for mr_tag in $mr_list; do
      install_signed_component "$mr_tag"
    done
    if [ "$stage_only" -ne 1 ]; then
      write_install_phase committed
    fi
    release_component_admission
  fi

  mr_setup=0
  case $setup_mode in
    always) mr_setup=1 ;;
    never) mr_setup=0 ;;
    auto)
      if [ "$wrapper_only" -eq 0 ] && [ "$skip_upstream" -eq 0 ] && \
         [ "$source_mode" = 'release' ] && [ "$release_tag" = 'wrapper' ] && \
         [ -t 1 ] && [ -x /system/bin/linker64 ] && tty_available && [ -z "${CI:-}" ]; then
        mr_setup=1
      fi
      ;;
  esac
  if [ "$mr_setup" -eq 1 ]; then
    run_setup_wizard
  fi
}

if [ "$setup_only" -eq 1 ]; then
  run_setup_wizard
  exit 0
fi

if [ "$stage_only" -eq 1 ]; then
  # Reuse the installer's one serialization and recovery receipt. Staging has
  # no Wrapper transaction to recover or selection to restore; never reconcile
  # an earlier install as a side effect of this explicitly limited operation.
  if [ -e "$recovery_gate" ] || [ -L "$recovery_gate" ]; then
    fail "unsettled installer recovery: $recovery_gate"
  fi
  mkdir -p "$dest_dir"
  if ! mkdir "$install_lock" 2>/dev/null; then
    fail "installation in progress or unsettled; inspect and --recover before staging: $install_lock"
  fi
  lock_owned=1
  owner_pid=$$
  install_record_owner
  install_format=codex-install-v2
  signed_sequence=none
  signed_key_sha=none
  signed_previous_sequence=none
  signed_previous_key_sha=none
  before_sha=$(digest_or_none "$dest_bin")
  candidate_sha=$before_sha
  write_install_phase components_staging
  maybe_run_components_and_setup
  exit 0
fi

if [ -e "$recovery_gate" ] || [ -L "$recovery_gate" ]; then
  fail "unsettled installer recovery: $recovery_gate"
fi
# An existing lock may be safely reconciled only if its durable receipt
# proves it never launched an updater, or proves activation finished.
if [ -d "$install_lock" ] && [ ! -L "$install_lock" ]; then
  wanted_skip=$skip_upstream
  wanted_version=$upstream_version
  recover_install_lock
  skip_upstream=$wanted_skip
  upstream_version=$wanted_version
fi

if [ -z "$source_mode" ]; then
  if [ -z "$script_dir" ]; then
    source_mode='release'
    release_tag=$DEFAULT_RELEASE_TAG
  elif [ -f "$script_dir/bin/codex" ] && [ ! -L "$script_dir/bin/codex" ] && [ -f "$script_dir/SHA256SUMS" ]; then
    source_mode='bundle'
    binary_path="$script_dir/bin/codex"
  elif [ -f "$script_dir/codex" ] && [ ! -L "$script_dir/codex" ] && [ -f "$script_dir/SHA256SUMS" ]; then
    source_mode='bundle_root'
    binary_path="$script_dir/codex"
  elif [ -f "$script_dir/Cargo.toml" ] && [ -f "$script_dir/target/release/codex" ] && [ ! -L "$script_dir/target/release/codex" ]; then
    source_mode='binary'
    binary_path="$script_dir/target/release/codex"
  else
    source_mode='release'
    release_tag=$DEFAULT_RELEASE_TAG
  fi
fi

case $source_mode in
  bundle|bundle_root)
    bundle_entry=${binary_path#"$script_dir/"}
    if [ -f "$script_dir/SHA256SUMS" ]; then
      verify_sha256_file "$binary_path" "$script_dir/SHA256SUMS" "$bundle_entry"
      note "verified bundled $bundle_entry against SHA256SUMS"
    fi
    ;;
  binary)
    require_regular_file "$binary_path" '--binary'
    if [ -f "$binary_path.sha256" ]; then
      verify_sha256_file "$binary_path" "$binary_path.sha256"
      note "verified $(basename -- "$binary_path") against .sha256"
    fi
    ;;
  build)
    if [ -z "$script_dir" ] || [ ! -f "$script_dir/Cargo.toml" ]; then
      fail '--build must be run from the codex repository root'
    fi
    cargo_bin=$(find_tool cargo) || fail 'cargo is required for --build'
    note 'building codex wrapper in release mode'
    "$cargo_bin" build --release --locked --manifest-path "$script_dir/Cargo.toml" -p codex
    binary_path="$script_dir/target/release/codex"
    require_regular_file "$binary_path" 'cargo build output'
    ;;
  release)
    validate_simple_token 'release tag' "$release_tag"
    tar_bin=$(find_tool tar) || fail 'tar is required to unpack release assets'
    find_tool gzip >/dev/null 2>&1 || fail 'gzip is required to unpack release assets'
    base_url="https://github.com/$repo/releases/download/$release_tag"
    tarball="$work/$ASSET_NAME"
    tarball_sha="$work/$ASSET_NAME.sha256"

    initial_key_sha=$(digest_or_none "$default_key")
    select_release_verifier
    if [ -n "$verify_key" ] || [ "$require_signed" -eq 1 ] || [ -n "$key_sha256" ]; then
      [ -n "$verify_key" ] ||
        fail 'signed release verification requested, but no --verify-key or installed release-public-key.pem was found'
      require_regular_file "$verify_key" 'verifier public key'
      cp "$verify_key" "$work/verifier-public-key.pem"
      if [ "$verify_key" = "$default_key" ]; then
        [ "$(sha256_hex "$work/verifier-public-key.pem")" = "$initial_key_sha" ] ||
          fail 'release trust key changed during verification'
      fi
      verify_key="$work/verifier-public-key.pem"
      key_size=$(wc -c < "$verify_key" | tr -d '[:space:]')
      if [ "$key_size" -le 0 ] || [ "$key_size" -gt "$MAX_PUBKEY_BYTES" ]; then
        fail "verifier public key out of bounds: $verify_key"
      fi
      check_verifier_pin "$verify_key"
      openssl_bin=$(find_tool openssl) ||
        fail 'openssl is required for Ed25519 signed release verification'
      sums_file="$work/SHA256SUMS"
      sig_file="$work/SHA256SUMS.sig"
      note "downloading signed SHA256SUMS from tag $release_tag ($repo)"
      fetch_release_manifest "$base_url" "$work"

      active_key="$verify_key"
      rot_sig="$work/release-public-key.pem.sig"
      rot_key="$work/release-public-key.pem"
      if fetch_optional_https "$base_url/release-public-key.pem.sig" "$rot_sig" "$ED25519_SIG_BYTES"; then
        fetch_https "$base_url/release-public-key.pem" "$rot_key" "$MAX_PUBKEY_BYTES"
        require_regular_file "$rot_key" 'rotated public key'
        grep -F 'BEGIN PUBLIC KEY' "$rot_key" >/dev/null 2>&1 ||
          fail 'rotated public key is not a PEM public key'
        if [ "$(sha256_hex "$rot_key")" = "$(sha256_hex "$verify_key")" ]; then
          active_key="$verify_key"
        else
          verify_ed25519_sig "$openssl_bin" "$verify_key" "$rot_key" "$rot_sig"
          active_key="$rot_key"
          note 'verified Ed25519 key rotation'
        fi
      fi
      verify_ed25519_sig "$openssl_bin" "$active_key" "$sums_file" "$sig_file"
      seq_val=$(verify_component_sums_headers "$sums_file" wrapper)
      prev_seq=$(read_recorded_release_sequence "$HOME/.local/share/codex/wrapper/release-sequence")
      require_release_sequence "$seq_val" "$prev_seq" release
      verified_release_sequence=$seq_val
      verified_active_pubkey=$active_key
      note "verified Ed25519 release signature (sequence $seq_val)"

    fi
    note "downloading $ASSET_NAME from tag $release_tag ($repo)"
    fetch_https "$base_url/$ASSET_NAME" "$tarball" "$MAX_TARBALL_BYTES"
    if [ -n "$verified_release_sequence" ]; then
      verify_sha256_file "$tarball" "$sums_file" "$ASSET_NAME"
      note 'verified release archive SHA-256 against signed SHA256SUMS'
    else
      fetch_https "$base_url/$ASSET_NAME.sha256" "$tarball_sha" "$MAX_SHA256_BYTES"
      verify_sha256_file "$tarball" "$tarball_sha"
      note 'verified release archive SHA-256'
    fi

    extract_dir="$work/extract"
    unpack_release_archive "$tarball" "$extract_dir" "$tar_bin"
    binary_path="$extract_dir/bin/codex"
    require_regular_file "$binary_path" 'release archive bin/codex'
    if [ -f "$extract_dir/SHA256SUMS" ]; then
      verify_sha256_file "$binary_path" "$extract_dir/SHA256SUMS" 'bin/codex'
      note 'verified extracted bin/codex against SHA256SUMS'
    fi
    ;;
  *)
    fail "internal error: unexpected source mode $source_mode"
    ;;
esac

if [ "$skip_upstream" -eq 0 ]; then
  for req in curl gzip; do
    find_tool "$req" >/dev/null 2>&1 || fail "runtime dependency missing from PATH/PREFIX: $req"
  done
fi

mkdir -p "$dest_dir"
if [ -e "$recovery_gate" ] || [ -L "$recovery_gate" ]; then
  fail "unsettled installer recovery: $recovery_gate"
fi
if ! mkdir "$install_lock" 2>/dev/null; then
  fail "installation already in progress or unowned lock: $install_lock (run --recover after inspection)"
fi
lock_owned=1
owner_pid=$$
install_record_owner
install_format=codex-install-v2
signed_sequence=${verified_release_sequence:-none}
signed_key_sha=none
signed_previous_sequence=none
signed_previous_key_sha=none
signed_commit_started=0

if [ -n "$verified_release_sequence" ]; then
  [ "$(digest_or_none "$default_key")" = "$initial_key_sha" ] ||
    fail 'release trust key changed during download; verify again before installing'
  locked_seq=$(read_recorded_release_sequence "$HOME/.local/share/codex/wrapper/release-sequence")
  [ "$verified_release_sequence" -ge "$locked_seq" ] ||
    fail "release sequence rollback rejected under install lock (got $verified_release_sequence, installed $locked_seq)"
  signed_previous_sequence=$locked_seq
  signed_previous_key_sha=$initial_key_sha
  signed_key_sha=$(sha256_hex "$verified_active_pubkey")
fi

if [ -L "$dest_bin" ] || { [ -e "$dest_bin" ] && [ ! -f "$dest_bin" ]; }; then
  fail "install destination must be absent or a regular non-symlink file: $dest_bin"
fi

before_sha=$(digest_or_none "$dest_bin")
candidate_sha=$(sha256_hex "$binary_path")
state_before_sha=$(activation_snapshot)
write_install_phase preparing
if [ "$signed_sequence" != none ]; then
  cp "$verified_active_pubkey" "$install_lock/release-public-key.pem"
  chmod 0600 "$install_lock/release-public-key.pem"
  [ "$(sha256_hex "$install_lock/release-public-key.pem")" = "$signed_key_sha" ] ||
    fail 'admitted public key changed during staging'
  install_sync "$install_lock/release-public-key.pem"
  install_sync "$install_lock"
fi

staged_tmp="$dest_dir/.codex.tmp.$$"
if [ -e "$staged_tmp" ] || [ -L "$staged_tmp" ]; then
  fail "staging collision: $staged_tmp"
fi
cp "$binary_path" "$staged_tmp"
chmod 0755 "$staged_tmp"
[ "$(sha256_hex "$staged_tmp")" = "$candidate_sha" ] ||
  fail 'staged executable checksum changed during copy'
install_sync "$staged_tmp"
install_sync "$dest_dir"

if [ -x /system/bin/linker64 ]; then
  "$staged_tmp" update --help >/dev/null 2>&1 ||
    fail 'staged codex wrapper failed execution check under /system/bin/linker64'
fi

if [ "$before_sha" != none ]; then
  backup_bin="$dest_dir/.codex.previous.$$"
  if [ -e "$backup_bin" ] || [ -L "$backup_bin" ]; then
    fail "backup collision: $backup_bin"
  fi
  cp -p "$dest_bin" "$backup_bin" || fail "cannot preserve previous codex binary in $dest_dir"
  [ "$(sha256_hex "$backup_bin")" = "$before_sha" ] ||
    fail 'previous executable backup failed integrity verification'
  install_sync "$backup_bin"
  install_sync "$dest_dir"
fi

[ "$(activation_snapshot)" = "$state_before_sha" ] ||
  fail 'activation changed while preparing installer transaction'
write_install_phase ready

# The backup and transaction are durable before the executable rename.
# If killed in this gap, recovery compares actual bytes to both digests.
swap_pending=1
mv -f "$staged_tmp" "$dest_bin"
staged_tmp=''
install_sync "$dest_dir"
write_install_phase swapped
note "installed codex wrapper to $dest_bin"

if [ "$skip_upstream" -eq 1 ]; then
  note "skipped upstream bootstrap (--skip-upstream); run '$dest_bin update --upstream' when ready"
elif [ -x /system/bin/linker64 ]; then
  needs_update=1
  if qualified_generation_status; then
    note 'retaining the qualified active upstream generation'
    needs_update=0
  elif [ -n "$upstream_version" ]; then
    note "fetching upstream Codex v$upstream_version"
  else
    note 'bootstrapping or requalifying upstream generation for the new Wrapper'
  fi
  if [ "$needs_update" -eq 1 ]; then
    [ "$(activation_snapshot)" = "$state_before_sha" ] ||
      fail 'activation changed before updater admission'
    write_install_phase updating
    update_group=0
    set -- "$dest_bin" update --upstream
    [ -z "$upstream_version" ] || set -- "$@" --version "$upstream_version"
    if command -v setsid >/dev/null 2>&1; then
      setsid "$@" &
      updater_pid=$!
      observed_group=0
      retries=0
      while [ "$retries" -lt 30 ]; do
        observed_group=$(sed 's/^.*) //' "/proc/$updater_pid/stat" 2>/dev/null | awk '{print $3}')
        [ "$observed_group" != "$updater_pid" ] || break
        retries=$((retries+1))
        sleep 0.01
      done
      if [ "$observed_group" = "$updater_pid" ]; then update_group=$updater_pid; fi
    else
      "$@" &
      updater_pid=$!
    fi
    updater_start=$(proc_start_ticks "$updater_pid" || :)
    if [ -z "$updater_start" ]; then updater_start=0; fi
    printf 'pid=%s\nstart=%s\npgid=%s\n' "$updater_pid" "$updater_start" "$update_group" > "$install_lock/updater.next"
    publish_install_file "$install_lock/updater.next" "$install_lock/updater"
    if wait "$updater_pid"; then
      write_install_phase updated
    else
      result=$?
      fail "upstream updater exited with status $result; activation must be reconciled"
    fi
    qualified_new_activation ||
      fail 'updater returned but active generation is not qualified against this Wrapper SHA-256'
  else
    qualified_generation_status ||
      fail 'retained active generation is no longer qualified'
  fi
  note "installation complete; try '$dest_bin doctor' or '$dest_bin wrapper status'"
else
  note "non-Android host detected; skipping on-device upstream bootstrap"
fi
persist_signed_release_state
commit_wrapper_transaction
maybe_run_components_and_setup
