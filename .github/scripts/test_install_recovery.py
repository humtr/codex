#!/usr/bin/env python3
"""Owned-PREFIX fault injection for the standalone POSIX installer.

All SIGKILL targets are Popen children of this harness. This is an actual
filesystem/process-boundary test using deterministic shims, not a power cut or
a test of official upstream archive acquisition.
"""
import hashlib
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time
import unittest
from unittest import mock

INSTALL = Path(__file__).resolve().parents[2] / "install.sh"
ARCHIVE = "codex-aarch64-linux-android.tar.gz"
OLD_ARCHIVE = "codex-wrapper-aarch64-linux-android.tar.gz"
IS_ANDROID_LINKER = Path("/system/bin/linker64").is_file()


class InstallerRecovery(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="wrapper-install-p0-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.prefix = self.root / "prefix"
        self.home = self.root / "home"
        self.temp = self.root / "tmp"
        self.shims = self.root / "shims"
        self.codex_home = self.root / "codex-home"
        for path in (self.prefix / "bin", self.home, self.temp, self.shims, self.codex_home):
            path.mkdir(parents=True)
        self.old = self.root / "old"
        self.new = self.root / "new"
        self.old.write_text("#!/bin/sh\necho ORIGINAL_WRAPPER\n")
        self.new.write_text("""#!/bin/sh
if [ "${1:-}" = update ] && [ "${2:-}" = --help ]; then
  if [ -f "$HOME/pause-validation" ]; then
    : > "$HOME/hit"
    x=0
    while [ ! -f "$HOME/release-shim" ] && [ "$x" -lt 160 ]; do
      sleep 0.05; x=$((x+1))
    done
  fi
  if [ ! -f "$HOME/legacy-capability" ]; then echo 'usage: codex update --verify'; fi
  exit 0
fi
if [ "${1:-}" = update ] && [ "${2:-}" = --verify ]; then
  printf '%s\n' "$*" >> "$HOME/verify-args"
  [ ! -f "$HOME/legacy-capability" ] || exit 2
  if [ -f "$HOME/verify-exit" ]; then exit "$(cat "$HOME/verify-exit")"; fi
  state="$HOME/.local/share/codex/wrapper/activation-state"
  [ -f "$state" ] || exit 10
  shift 2
  req_sha=; req_ver=
  while [ $# -gt 0 ]; do
    case "$1" in
      --wrapper-sha256) shift; req_sha=${1:-} ;;
      --upstream-version) shift; req_ver=${1:-} ;;
      --json) ;;
    esac
    shift
  done
  [ ! -f "$HOME/reject-verify" ] || exit 10
  gen=$(awk -F= '$1 == "current" { print $2 }' "$state")
  meta="$HOME/.codex/packages/standalone/releases/$gen/generation.meta"
  [ -f "$meta" ] || exit 10
  policy=$(awk -F '\t' '$1 == "patch_policy_id" { print $2 }' "$meta")
  [ "$policy" = termux-fd-remap ] || exit 10
  if [ -n "$req_sha" ]; then
    meta_sha=$(awk -F '\t' '$1 == "wrapper_artifact_digest" { print $2 }' "$meta")
    [ "$meta_sha" = "$req_sha" ] || exit 10
  fi
  if [ -n "$req_ver" ]; then
    meta_ver=$(awk -F '\t' '$1 == "upstream_package_version" { print $2 }' "$meta")
    [ "$meta_ver" = "$req_ver" ] || exit 10
  fi
  printf '{"qualified":true}\n'
  exit 0
fi
if [ "${1:-}" = update ] && [ "${2:-}" = --upstream ]; then
  echo "$$" > "$HOME/updater-pid"
  : > "$HOME/update-started"
  mode=$(cat "$HOME/mode")
  if [ "$mode" = fail ]; then exit 57; fi
  if [ "$mode" = block ]; then
    x=0
    while [ ! -f "$HOME/release-updater" ] && [ "$x" -lt 200 ]; do
      sleep 0.05; x=$((x+1))
    done
    exit 0
  fi
  if [ "$mode" = commit ] || [ "$mode" = commit-block ] || [ "$mode" = commit-wrong-wrapper ]; then
    root="$HOME/.local/share/codex/wrapper"
    generation="$HOME/.codex/packages/standalone/releases/gen-stub"
    mkdir -p "$root" "$generation"
    digest=$(sha256sum "$PREFIX/bin/codex" | awk '{print $1}')
    if [ "$mode" = commit-wrong-wrapper ]; then digest=$(printf '%064d' 0); fi
    printf 'format=codex-activation-state\nupdate_key=%064d\ncurrent=gen-stub\ncurrent_key=%064d\nprevious_present=0\nprevious=\nprevious_key=\n' 0 0 > "$root/activation-state"
    printf 'wrapper_artifact_digest\t%s\nupstream_package_version\t0.169.0\npatch_policy_id\ttermux-fd-remap\n' "$digest" > "$generation/generation.meta"
    if [ "$mode" = commit-block ]; then
      : > "$HOME/activation-committed"
      x=0
      while [ ! -f "$HOME/release-updater" ] && [ "$x" -lt 200 ]; do
        sleep 0.05; x=$((x+1))
      done
    fi
    exit 0
  fi
fi
exit 0
""")
        for p in (self.old, self.new):
            p.chmod(0o755)
        shutil.copyfile(self.old, self.prefix / "bin/codex")
        (self.home / "mode").write_text("fail")
        self.shim = """#!/bin/sh
op=${0##*/}
real="$TEST_REAL_TOOLS/$op"
case "$TEST_HOOK:$op" in
  stage-partial:cp|backup-partial:cp)
    match='.codex.tmp.'
    dest="${2:-}"
    if [ "$TEST_HOOK" = backup-partial ]; then
      match='.codex.previous.'
      dest="${3:-}"
    fi
    case "$dest" in
      *"$match"*)
        if [ "$TEST_HOOK" = backup-partial ]; then from="$2"; else from="$1"; fi
        dd if="$from" of="$dest" bs=1 count=6 2>/dev/null
        : > "$HOME/hit"
        x=0
        while [ ! -f "$HOME/release-shim" ] && [ "$x" -lt 160 ]; do sleep 0.05; x=$((x+1)); done
        exit 77 ;;
    esac ;;
  swap-before:mv|swap-after:mv)
    case "${2:-}" in
      *.codex.tmp.*)
        if [ "$TEST_HOOK" = swap-after ]; then "$real" "$@"; fi
        : > "$HOME/hit"
        x=0
        while [ ! -f "$HOME/release-shim" ] && [ "$x" -lt 160 ]; do sleep 0.05; x=$((x+1)); done
        if [ "$TEST_HOOK" = swap-before ]; then exec "$real" "$@"; fi
        exit 0 ;;
    esac ;;
  updated-after:mv|swapped-after:mv|committing-after:mv|sequence-after:mv|key-after:mv)
    phase=${TEST_HOOK%-after}
    hit=0
    case "$phase:${2:-}" in
      sequence:*/.release-sequence.tmp.*|key:*/.release-public-key.pem.tmp.*) hit=1 ;;
      *:*/transaction.next) if grep -q "^phase=$phase$" "$2"; then hit=1; fi ;;
    esac
    if [ "$hit" = 1 ]; then
          "$real" "$@"
          : > "$HOME/hit"
          x=0
          while [ ! -f "$HOME/release-shim" ] && [ "$x" -lt 160 ]; do sleep 0.05; x=$((x+1)); done
          exit 0
    fi ;;
esac
exec "$real" "$@"
"""
        tools_dir = self.root / "realtools"
        tools_dir.mkdir()
        for tool in ("cp", "mv", "sync"):
            resolved = shutil.which(tool)
            assert resolved, tool
            (tools_dir / tool).symlink_to(resolved)
            shim = self.shims / tool
            shim.write_text(self.shim)
            shim.chmod(0o755)
        self.env = dict(os.environ, HOME=str(self.home), PREFIX=str(self.prefix),
                        TMPDIR=str(self.temp), CODEX_HOME=str(self.codex_home),
                        PATH=f"{self.shims}:{os.environ['PATH']}",
                        TEST_REAL_TOOLS=str(tools_dir), TEST_HOOK="")
        self.log = self.root / "installer.log"

    def run_install(self, *flags, hook="", timeout=20):
        env = dict(self.env, TEST_HOOK=hook)
        return subprocess.run(["sh", str(INSTALL), "--prefix", str(self.prefix),
                               "--binary", str(self.new), *flags],
                              env=env, capture_output=True, text=True, timeout=timeout)

    def recover(self):
        return subprocess.run(["sh", str(INSTALL), "--prefix", str(self.prefix),
                               "--recover"], env=self.env, capture_output=True,
                              text=True, timeout=20)

    def launch(self, *flags, hook=""):
        env = dict(self.env, TEST_HOOK=hook)
        self.log.write_text("")
        out = self.log.open("w")
        self.addCleanup(out.close)
        proc = subprocess.Popen(["sh", str(INSTALL), "--prefix", str(self.prefix),
                                 "--binary", str(self.new), *flags],
                                env=env, stdout=out, stderr=subprocess.STDOUT)
        self.addCleanup(self.cleanup_process, proc)
        return proc

    def cleanup_process(self, proc):
        (self.home / "release-shim").touch()
        (self.home / "release-updater").touch()
        if proc.poll() is None:
            proc.kill()  # Only the Popen-owned installer test process.
            proc.wait(timeout=4)

    def await_marker(self, marker, timeout=12):
        marker = self.home / marker
        limit = time.monotonic() + timeout
        while not marker.exists():
            if time.monotonic() > limit:
                self.fail(f"timeout waiting for owned fixture marker {marker}: {self.log.read_text()}")
            time.sleep(0.04)

    def await_updater_receipt(self, timeout=12):
        receipt = self.prefix / "bin/.codex-install.lock/updater"
        limit = time.monotonic() + timeout
        while not receipt.is_file():
            if time.monotonic() > limit:
                self.fail(f"missing updater admission receipt: {self.log.read_text()}")
            time.sleep(0.02)
        return receipt

    def await_updater_quiescent(self, receipt, timeout=12):
        values = dict(line.split("=", 1) for line in receipt.read_text().splitlines())
        pid = int(values["pid"])
        group = int(values["pgid"])
        limit = time.monotonic() + timeout
        while time.monotonic() < limit:
            state_path = Path(f"/proc/{pid}/stat")
            try:
                state = state_path.read_text().rsplit(") ", 1)[-1].split()[0]
            except (FileNotFoundError, ProcessLookupError):
                # procfs may lose the process during open/read, even if the
                # path existed just before. Still check the entire group.
                state = "X"
            groups = subprocess.run(["ps", "-eo", "stat=,pgid="], text=True,
                                    capture_output=True, check=True).stdout
            live_group = any(
                len(parts) >= 2 and parts[1] == str(group) and
                parts[0][:1] not in ("Z", "X")
                for line in groups.splitlines()
                if (parts := line.split())
            ) if group else False
            if state in ("Z", "X") and not live_group:
                return
            time.sleep(0.04)
        self.fail("owned updater or its process group did not quiesce")

    def test_quiescence_handles_proc_exit_race_without_ignoring_live_group(self):
        receipt = self.root / "race-receipt"
        pid = os.getpid()
        group = os.getpgrp()
        receipt.write_text(f"pid={pid}\npgid={group}\n")
        state_path = Path(f"/proc/{pid}/stat")
        self.assertTrue(state_path.exists())
        real_read_text = Path.read_text
        failures = iter((ProcessLookupError(), FileNotFoundError()))

        def read_text(path, *args, **kwargs):
            if path == state_path:
                raise next(failures)
            return real_read_text(path, *args, **kwargs)

        with mock.patch.object(Path, "read_text", autospec=True,
                               side_effect=read_text), mock.patch.object(
                                   subprocess, "run", side_effect=[
                                       subprocess.CompletedProcess([], 0, f"S {group}\n"),
                                       subprocess.CompletedProcess([], 0, f"Z {group}\n"),
                                   ]) as ps:
            self.await_updater_quiescent(receipt)
            self.assertEqual(ps.call_count, 2)

    def interrupt(self, proc):
        self.assertIsNone(proc.poll(), self.log.read_text())
        proc.send_signal(signal.SIGKILL)
        self.assertEqual(proc.wait(timeout=4), -signal.SIGKILL)
        (self.home / "release-shim").touch()

    def old_bytes(self):
        return (self.prefix / "bin/codex").read_bytes() == self.old.read_bytes()

    def has_lock(self):
        return (self.prefix / "bin/.codex-install.lock").exists()

    def seed_existing_activation(self, policy="termux-fd-remap"):
        state = self.home / ".local/share/codex/wrapper/activation-state"
        state.parent.mkdir(parents=True)
        standalone = self.home / ".codex/packages/standalone"
        active = standalone / "releases/gen-existing/generation.meta"
        previous = standalone / "releases/gen-previous/generation.meta"
        old_sha = hashlib.sha256(self.old.read_bytes()).hexdigest()
        for descriptor, version in ((active, "0.169.0"), (previous, "0.168.0")):
            descriptor.parent.mkdir(parents=True)
            descriptor.write_text(
                f"wrapper_artifact_digest\t{old_sha}\n"
                f"upstream_package_version\t{version}\npatch_policy_id\t{policy}\n"
            )
        zero = "0" * 64
        state.write_text(
            f"format=codex-activation-state\nupdate_key={zero}\n"
            f"current=gen-existing\ncurrent_key={zero}\nprevious_present=1\n"
            f"previous=gen-previous\nprevious_key={zero}\n"
        )
        (standalone / "current").symlink_to("releases/gen-existing")
        return state, active, previous

    def assert_wrapper_only_upgrade(self, *flags, expected_verify):
        paths = self.seed_existing_activation()
        original = [path.read_bytes() for path in paths]
        r = self.run_install(*flags)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), self.new.read_bytes())
        self.assertEqual([path.read_bytes() for path in paths], original)
        current = paths[1].parents[2] / "current"
        self.assertEqual(current.readlink(), Path("releases/gen-existing"))
        self.assertFalse((self.home / "update-started").exists())
        self.assertFalse(self.has_lock())
        self.assertEqual((self.home / "verify-args").read_text().splitlines(),
                         [expected_verify])

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_compatible_generation_skips_updater_and_preserves_previous(self):
        self.assert_wrapper_only_upgrade(expected_verify="update --verify --json")

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_matching_explicit_version_skips_updater_and_preserves_previous(self):
        self.assert_wrapper_only_upgrade(
            "--version", "0.169.0",
            expected_verify="update --verify --upstream-version 0.169.0 --json",
        )

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_incompatible_generation_runs_updater_and_verifies_candidate_sha(self):
        state, _, _ = self.seed_existing_activation(policy="old-policy")
        (self.home / "mode").write_text("commit")
        r = self.run_install("--version", "0.169.0")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("current=gen-stub\n", state.read_text())
        self.assertTrue((self.home / "update-started").is_file())
        self.assertFalse(self.has_lock())
        candidate_sha = hashlib.sha256(self.new.read_bytes()).hexdigest()
        self.assertEqual((self.home / "verify-args").read_text().splitlines(), [
            "update --verify --upstream-version 0.169.0 --json",
            f"update --verify --wrapper-sha256 {candidate_sha} --upstream-version 0.169.0 --json",
        ])

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_incompatible_generation_rejects_activation_with_wrong_wrapper_sha(self):
        self.seed_existing_activation(policy="old-policy")
        (self.home / "mode").write_text("commit-wrong-wrapper")
        r = self.run_install()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not qualified against this Wrapper SHA-256", r.stderr)
        self.assertTrue((self.home / "update-started").is_file())
        r = self.recover()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("completed updater receipt contradicts activation metadata", r.stderr)
        self.assertTrue(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_zombie_updater_with_matching_start_ticks_is_quiescent(self):
        (self.home / "mode").write_text("commit")
        installer = self.launch("--version", "0.169.0", hook="updated-after")
        self.await_marker("hit")
        self.interrupt(installer)

        # Hold an owned session leader as a real zombie for the entire recovery.
        # Substitute its identity into the fixture's interrupted updater receipt.
        zombie = subprocess.Popen(["sh", "-c", "exit 0"], start_new_session=True)
        self.addCleanup(zombie.wait)
        os.waitid(os.P_PID, zombie.pid, os.WEXITED | os.WNOWAIT)
        proc_stat = Path(f"/proc/{zombie.pid}/stat").read_text().rsplit(") ", 1)[1].split()
        self.assertEqual(proc_stat[0], "Z")
        lock = self.prefix / "bin/.codex-install.lock"
        transaction = lock / "transaction"
        transaction.write_text(transaction.read_text().replace("phase=updated", "phase=updating"))
        (lock / "updater").write_text(
            f"pid={zombie.pid}\nstart={proc_stat[19]}\npgid={zombie.pid}\n"
        )

        r = self.recover()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("reconciled already activated generation", r.stdout)
        self.assertFalse(self.has_lock())
        self.assertFalse(self.old_bytes())

    def test_stdin_install_ignores_cwd_bundle(self):
        bundle = self.root / "bundle"
        (bundle / "bin").mkdir(parents=True)
        shutil.copy2(self.new, bundle / "bin/codex")
        bundle_sha = hashlib.sha256(self.new.read_bytes()).hexdigest()
        (bundle / "SHA256SUMS").write_text(f"{bundle_sha}  bin/codex\n")
        curl = self.shims / "curl"
        curl.write_text("""#!/bin/sh
for url do :; done
printf '%s\n' "$url" > "$HOME/curl-url"
exit 22
""")
        curl.chmod(0o755)
        # Feed actual stdin to sh -s. The curl shim keeps the negative test offline.
        r = subprocess.run(["sh", "-s", "--", "--prefix", str(self.prefix), "--skip-upstream"],
                           input=INSTALL.read_text(), cwd=bundle, env=self.env,
                           capture_output=True, text=True, timeout=20)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("HTTPS download failed", r.stderr)
        self.assertEqual((self.home / "curl-url").read_text().strip(),
                         "https://github.com/humtr/codex/releases/download/wrapper/"
                         "SHA256SUMS")
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())

    def test_version_with_slash_is_rejected_before_install(self):
        r = self.run_install("--version", "0.170.0/bad")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("upstream version contains unsupported characters: 0.170.0/bad", r.stderr)
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())
        self.assertFalse((self.home / "update-started").exists())

    def test_i01_copy_staging_partial_kill(self):
        p = self.launch("--skip-upstream", hook="stage-partial")
        self.await_marker("hit")
        self.interrupt(p)
        self.assertTrue(self.old_bytes())
        r = self.recover()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.has_lock())

    def test_i02_staged_validation_kill(self):
        (self.home / "pause-validation").touch()
        p = self.launch("--skip-upstream")
        self.await_marker("hit")
        self.interrupt(p)
        self.assertTrue(self.old_bytes())
        self.assertEqual(self.recover().returncode, 0)

    def test_i03_backup_partial_kill(self):
        p = self.launch("--skip-upstream", hook="backup-partial")
        self.await_marker("hit")
        self.interrupt(p)
        self.assertTrue(self.old_bytes())
        self.assertEqual(self.recover().returncode, 0)

    def test_i04_before_swap_kill(self):
        p = self.launch("--skip-upstream", hook="swap-before")
        self.await_marker("hit")
        self.interrupt(p)
        self.assertTrue(self.old_bytes())
        self.assertEqual(self.recover().returncode, 0)

    def test_i05_after_swap_kill_restores_old(self):
        p = self.launch("--version", "0.169.0", hook="swap-after")
        self.await_marker("hit")
        self.interrupt(p)
        self.assertFalse(self.old_bytes())
        self.assertTrue(self.has_lock())
        r = self.recover()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_i06_i09_child_survives_parent_kill_and_recovery_refuses(self):
        (self.home / "mode").write_text("block")
        p = self.launch("--version", "0.169.0")
        self.await_marker("update-started")
        self.interrupt(p)
        child = int((self.home / "updater-pid").read_text())
        os.kill(child, 0)
        r = self.recover()
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue(self.has_lock())
        (self.home / "release-updater").touch()

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_i07_activation_then_parent_killed_fails_closed_while_child_alive(self):
        (self.home / "mode").write_text("commit-block")
        p = self.launch("--version", "0.169.0")
        self.await_marker("activation-committed")
        # Capture the receipt so recovery can check the same admitted updater.
        receipt = self.await_updater_receipt()
        self.interrupt(p)
        r = self.recover()
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue(self.has_lock())
        (self.home / "release-updater").touch()
        self.await_updater_quiescent(receipt)
        recovered = self.recover()
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertFalse(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_missing_updater_receipt_after_kill_remains_fail_closed(self):
        (self.home / "mode").write_text("commit-block")
        p = self.launch("--version", "0.169.0")
        self.await_marker("activation-committed")
        receipt = self.await_updater_receipt()
        self.interrupt(p)
        receipt.unlink()  # Only the disposable owned test transaction.
        (self.home / "release-updater").touch()
        r = self.recover()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("updater launch receipt missing", r.stderr)
        self.assertTrue(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_i08_after_activation_and_wait_kill_recovers_without_rerun(self):
        (self.home / "mode").write_text("commit")
        p = self.launch("--version", "0.169.0", hook="updated-after")
        self.await_marker("hit")
        self.interrupt(p)
        r = self.recover()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.has_lock())
        self.assertFalse(self.old_bytes())

    def test_i10_pid_reuse_must_not_reclaim(self):
        p = self.launch("--skip-upstream", hook="swap-before")
        self.await_marker("hit")
        self.interrupt(p)
        owner = self.prefix / "bin/.codex-install.lock/owner"
        value = owner.read_text()
        lines = value.splitlines()
        owner.write_text("\n".join(f"pid={os.getpid()}" if v.startswith("pid=") else
                                   "start=9" if v.startswith("start=") else v
                                   for v in lines) + "\n")
        r = self.recover()
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue(self.has_lock())

    def test_i11_competing_writers(self):
        p = self.launch("--skip-upstream", hook="swap-before")
        self.await_marker("hit")
        other = self.run_install("--skip-upstream")
        self.assertNotEqual(other.returncode, 0)
        self.assertIn("install", other.stderr)
        (self.home / "release-shim").touch()
        self.assertEqual(p.wait(timeout=10), 0, self.log.read_text())
        self.assertFalse(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_i12_i13_failed_bootstrap_restores_or_clears(self):
        before = (self.prefix / "bin/codex").read_bytes()
        r = self.run_install("--version", "0.169.0")
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), before)
        self.assertFalse(self.has_lock())
        (self.prefix / "bin/codex").unlink()
        r = self.run_install("--version", "0.169.0")
        self.assertNotEqual(r.returncode, 0)
        self.assertFalse((self.prefix / "bin/codex").exists())
        self.assertFalse(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_instant_updater_failure_restores_and_leaves_recovery_clear(self):
        header, script = self.new.read_text().split("\n", 1)
        self.new.write_text(header + '\nif [ "$1 $2" = "update --upstream" ]; then exit 57; fi\n' + script)
        result = self.run_install()
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("upstream updater exited with status 57", result.stderr)
        self.assertIn("restored verified previous executable", result.stdout)
        self.assertNotIn('"qualified"', result.stdout)
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())
        self.assertFalse(list((self.prefix / "bin").glob(".codex.previous.*")))
        recovery = self.recover()
        self.assertEqual(recovery.returncode, 0, recovery.stderr)
        self.assertTrue(self.old_bytes())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_updater_starts_with_its_own_process_identity_durably_recorded(self):
        header, script = self.new.read_text().split("\n", 1)
        check = r'''
if [ "$1 $2" = "update --upstream" ]; then
  receipt="$PREFIX/bin/.codex-install.lock/updater"
  expected=$(awk -v pid="$$" '
    { sub(/^.*[)] /, ""); printf "pid=%s\nstart=%s\npgid=%s", pid, $20, $3 }
  ' "/proc/$$/stat")
  [ "$(cat "$receipt")" = "$expected" ] || exit 58
  exit 57
fi
'''
        self.new.write_text(header + check + script)
        result = self.run_install()
        self.assertIn("upstream updater exited with status 57", result.stderr)
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())

    def test_i14_skip_upstream(self):
        r = self.run_install("--skip-upstream")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.has_lock())
        self.assertFalse(self.old_bytes())

    def test_i15_safe_reentry_replaces_one_writer(self):
        p = self.launch("--skip-upstream", hook="swap-after")
        self.await_marker("hit")
        self.interrupt(p)
        r = self.run_install("--skip-upstream")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(self.has_lock())
        self.assertFalse(self.old_bytes())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_i16_wrapper_verify_rejection_fails_activation_and_recovers(self):
        (self.home / "mode").write_text("commit")
        (self.home / "reject-verify").touch()
        r = self.run_install("--version", "0.169.0")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not qualified", r.stderr)
        self.assertTrue(self.has_lock())
        (self.home / "reject-verify").unlink()
        rec = self.recover()
        self.assertEqual(rec.returncode, 0, rec.stderr)
        self.assertFalse(self.has_lock())
        self.assertFalse(self.old_bytes())

    def _build_signed_release_dir(self, release_dir: Path, priv: Path, sequence: int,
                                  payload_script: bytes, rot_pub: Path | None = None,
                                  rot_sig: Path | None = None, *, archive=ARCHIVE, installer=INSTALL, commit="a" * 40):
        import importlib.util, tarfile
        spec = importlib.util.spec_from_file_location(
            "release_sign", Path(__file__).with_name("release_sign.py")
        )
        rs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rs)

        release_dir.mkdir(parents=True, exist_ok=True)
        bundle = release_dir / "_bundle"
        (bundle / "bin").mkdir(parents=True, exist_ok=True)
        bin_path = bundle / "bin/codex"
        bin_path.write_bytes(payload_script)
        bin_path.chmod(0o755)
        bin_sha = hashlib.sha256(payload_script).hexdigest()
        (bundle / "SHA256SUMS").write_text(f"{bin_sha}  bin/codex\n")
        tarball = release_dir / archive
        with tarfile.open(tarball, "w:gz") as tf:
            tf.add(bin_path, arcname="bin/codex")
            tf.add(bundle / "SHA256SUMS", arcname="SHA256SUMS")
        tar_sha = hashlib.sha256(tarball.read_bytes()).hexdigest()
        (release_dir / (archive + ".sha256")).write_text(
            f"{tar_sha}  {archive}\n"
        )
        (release_dir / "install.sh").write_bytes(installer.read_bytes())
        rs.sign_release(
            component="wrapper",
            sequence=sequence,
            commit=commit,
            dist=release_dir,
            files=[archive, "install.sh"],
            private_key=priv,
        )
        if rot_pub and rot_sig:
            (release_dir / "release-public-key.pem").write_bytes(rot_pub.read_bytes())
            (release_dir / "release-public-key.pem.sig").write_bytes(rot_sig.read_bytes())

    def _install_curl_shim(self, release_dir: Path):
        curl = self.shims / "curl"
        curl.write_text(
            "#!/bin/sh\n"
            "out=''\n"
            "url=''\n"
            "while [ $# -gt 0 ]; do\n"
            "  case $1 in\n"
            "    --output) out=$2; shift 2 ;;\n"
            "    --proto|--proto-redir|--connect-timeout|--max-time|--max-filesize) shift 2 ;;\n"
            "    -*) shift ;;\n"
            "    *) url=$1; shift ;;\n"
            "  esac\n"
            "done\n"
            "name=${url##*/}\n"
            f"src='{release_dir}/'\"$name\"\n"
            "[ -f \"$src\" ] || exit 22\n"
            "cp \"$src\" \"$out\"\n"
        )
        curl.chmod(0o755)

    def _run_release_install(self, *args, installer=INSTALL):
        return subprocess.run(
            ["/bin/sh", str(installer), "--prefix", str(self.prefix),
             "--release", "wrapper", "--skip-upstream", *args],
            env=self.env, capture_output=True, text=True,
        )

    def test_archive_transition_rejects_mixed_release_before_replacement(self):
        previous_installer = self.root / "previous-install.sh"
        snapshot = subprocess.run(
            ["git", "show", "a498398505538c6828708be21d36ebde1b7cf85a:install.sh"],
            cwd=INSTALL.parent, capture_output=True,
        )
        # Shallow CI checkouts may no longer contain the original installer.
        # The release verification path uses the same code and its old basename.
        previous_installer.write_bytes(snapshot.stdout if snapshot.returncode == 0 else
                                       INSTALL.read_bytes().replace(ARCHIVE.encode(), OLD_ARCHIVE.encode()))
        priv, pub, _ = self._gen_key("archive-transition")
        old = self.root / "old-release"
        new = self.root / "new-release"
        mixed = self.root / "mixed-release"
        self._build_signed_release_dir(old, priv, 1, self.old.read_bytes(),
                                       archive=OLD_ARCHIVE, installer=previous_installer)
        self._build_signed_release_dir(new, priv, 2, self.new.read_bytes())
        mixed.mkdir()
        self._install_curl_shim(mixed)

        scenarios = [
            (previous_installer, new, new, (old, new)),
            (INSTALL, old, old, (old, new)),
            (INSTALL, new, old, (old, new)),
            (INSTALL, old, new, (old, new)),
            (INSTALL, new, new, (old,)),
            (previous_installer, new, new, (new,)),
        ]
        for installer, manifest, signature, archives in scenarios:
            with self.subTest(installer=installer.name, manifest=manifest.name,
                              signature=signature.name, archives=archives):
                for file in mixed.iterdir():
                    file.unlink()
                shutil.copyfile(manifest / "SHA256SUMS", mixed / "SHA256SUMS")
                shutil.copyfile(signature / "SHA256SUMS.sig", mixed / "SHA256SUMS.sig")
                for release in archives:
                    archive = OLD_ARCHIVE if release == old else ARCHIVE
                    for name in (archive, archive + ".sha256"):
                        shutil.copyfile(release / name, mixed / name)
                result = self._run_release_install("--verify-key", str(pub), installer=installer)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("SHA256SUMS", result.stderr + result.stdout)
                self.assertNotIn("installed codex wrapper to", result.stdout)
                self.assertTrue(self.old_bytes())
                self.assertFalse(self.has_lock())
                self.assertFalse(list((self.prefix / "bin").glob(".codex.previous.*")))
                self.assertFalse((self.home / "update-started").exists())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_blocked_verification_never_starts_updater(self):
        for code in (11, 42):
            with self.subTest(code=code):
                (self.home / "verify-exit").write_text(str(code))
                result = self.run_install()
                self.assertEqual(result.returncode, 1)
                self.assertIn(f"verification blocked (exit {code})", result.stderr)
                self.assertTrue(self.old_bytes())
                self.assertFalse((self.home / "update-started").exists())

    def test_staged_candidate_requires_verify_even_when_skipping_upstream(self):
        (self.home / "legacy-capability").touch()
        result = self.run_install("--skip-upstream")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not advertise update --verify", result.stderr)
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_caught_signal_preserves_transaction_while_updater_can_write(self):
        self.assert_caught_signal_preserves_transaction(missing_receipt=False)

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_caught_signal_preserves_transaction_without_receipt(self):
        self.assert_caught_signal_preserves_transaction(missing_receipt=True)

    def assert_caught_signal_preserves_transaction(self, *, missing_receipt):
        (self.home / "mode").write_text("block")
        process = self.launch()
        receipt = self.await_updater_receipt()
        observed = self.root / "observed-updater"
        shutil.copyfile(receipt, observed)
        if missing_receipt:
            receipt.unlink()
        try:
            process.terminate()
            self.assertEqual(process.wait(timeout=8), 1, self.log.read_text())
            self.assertFalse(self.old_bytes())
            self.assertTrue(self.has_lock())
            self.assertTrue(list((self.prefix / "bin").glob(".codex.previous.*")))
        finally:
            (self.home / "release-updater").touch()
            self.await_updater_quiescent(observed)

    def test_updated_unsupported_verifier_preserves_recovery_lock(self):
        (self.home / "legacy-capability").touch()
        candidate = self.prefix / "bin/codex"
        shutil.copyfile(self.new, candidate)
        candidate.chmod(0o755)
        candidate_sha = hashlib.sha256(candidate.read_bytes()).hexdigest()
        _, active, _ = self.seed_existing_activation()
        active.write_text(active.read_text().replace(hashlib.sha256(self.old.read_bytes()).hexdigest(), candidate_sha))
        lock = self.prefix / "bin/.codex-install.lock"
        lock.mkdir()
        (lock / "owner").write_text("pid=12345\nstart=1\nboot=prior-boot\n")
        (lock / "transaction").write_text(
            "format=codex-install-v1\nphase=updated\nold_sha=none\n"
            f"new_sha={candidate_sha}\nstate_before=none\nskip_upstream=0\nrequested_version=none\n"
        )
        transaction = (lock / "transaction").read_bytes()
        activation = active.read_bytes()
        result = self.recover()
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("completed updater receipt contradicts activation metadata", result.stderr)
        self.assertTrue(self.has_lock())
        self.assertEqual((lock / "transaction").read_bytes(), transaction)
        self.assertEqual(active.read_bytes(), activation)
        self.assertEqual(candidate.read_bytes(), self.new.read_bytes())
        self.assertEqual((self.home / "verify-args").read_text().strip(),
                         f"update --verify --wrapper-sha256 {candidate_sha} --json")
        self.assertFalse((self.home / "update-started").exists())

    def _gen_key(self, name):
        priv = self.root / f"{name}.priv.pem"
        pub = self.root / f"{name}.pub.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)],
                       check=True, capture_output=True)
        return priv, pub, hashlib.sha256(pub.read_bytes()).hexdigest()

    def test_signed_v2_manifest_canonical_line_grammar(self):
        import runpy
        rs = runpy.run_path(str(Path(__file__).with_name("release_sign.py")))
        priv, pub, pin = self._gen_key("strict-reader")
        release = self.root / "strict-release"
        self._build_signed_release_dir(release, priv, 2, self.new.read_bytes())
        self._install_curl_shim(release)
        manifest, sig = release / "SHA256SUMS", release / "SHA256SUMS.sig"
        raw = manifest.read_bytes()
        self.assertTrue(raw.endswith(b"\n"))
        before = (self.prefix / "bin/codex").read_bytes()
        floor = self.home / ".local/share/codex/wrapper/release-sequence"
        args = ("--wrapper-only", "--no-services", "--no-setup", "--require-signed",
                "--verify-key", str(pub), "--key-sha256", pin)
        for name, bad in (
            ("missing-terminal-LF", raw[:-1]),
            ("duplicate-entry", raw + raw.splitlines(keepends=True)[-1]),
            ("path-entry", raw.replace(b"install.sh\n", b"../install.sh\n")),
        ):
            with self.subTest(name=name):
                manifest.write_bytes(bad)
                rs["sign_ed25519_file"]("openssl", priv, manifest, sig)
                rs["verify_ed25519_file"]("openssl", pub, manifest, sig)
                with self.assertRaises(rs["SigningError"]):
                    rs["parse_sums"](bad)
                denied = self._run_release_install(*args)
                self.assertNotEqual(denied.returncode, 0, denied.stdout)
                self.assertIn("invalid signed SHA256SUMS entries", denied.stderr)
                self.assertEqual((self.prefix / "bin/codex").read_bytes(), before)
                self.assertFalse(floor.exists())
                print("REFUSED coherent signature with", name, flush=True)
        manifest.write_bytes(raw)
        rs["sign_ed25519_file"]("openssl", priv, manifest, sig)
        actual = self._run_release_install(*args)
        self.assertEqual(actual.returncode, 0, actual.stderr + actual.stdout)
        self.assertEqual(floor.read_text(), "2\n")
        print("canonical signed v2 positive PASS", flush=True)

    def test_i17_signed_release_verify_rollback_tamper_and_key_rotation(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "release_sign", Path(__file__).with_name("release_sign.py")
        )
        rs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rs)
        priv1, pub1, sha1 = self._gen_key("k1")
        priv2, pub2, sha2 = self._gen_key("k2")
        rel = self.root / "release-srv"
        self._install_curl_shim(rel)
        payload = self.new.read_bytes()

        # 1. Release signed by untrusted key fails closed against embedded pinned key
        self._build_signed_release_dir(rel, priv1, 5, payload)
        r0 = self._run_release_install("--require-signed")
        self.assertNotEqual(r0.returncode, 0)
        self.assertIn("signature verification failed", r0.stderr)

        # 2. Valid signed install (seq 5) with explicit pinned test key succeeds and persists sequence + key
        r1 = self._run_release_install("--verify-key", str(pub1), "--key-sha256", sha1)
        self.assertEqual(r1.returncode, 0, r1.stderr)
        self.assertEqual(
            (self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(),
            "5",
        )
        self.assertEqual(
            hashlib.sha256((self.home / ".local/lib/codex/wrapper/release-public-key.pem").read_bytes()).hexdigest(),
            sha1,
        )

        # 3. Sequence rollback (seq 4 < 5) rejected before executable swap
        self._build_signed_release_dir(rel, priv1, 4, payload)
        r2 = self._run_release_install()
        self.assertNotEqual(r2.returncode, 0)
        self.assertIn("rollback rejected", r2.stderr)

        # 4. Tampered SHA256SUMS.sig rejected
        self._build_signed_release_dir(rel, priv1, 6, payload)
        sig_path = rel / "SHA256SUMS.sig"
        sig_bytes = sig_path.read_bytes()
        sig_path.write_bytes(bytes([sig_bytes[0] ^ 0xFF]) + sig_bytes[1:])
        r3 = self._run_release_install()
        self.assertNotEqual(r3.returncode, 0)
        self.assertIn("signature verification failed", r3.stderr)

        # 5. Authorized key rotation k1 -> k2 (seq 7) succeeds and updates stored key
        rot_sig = self.root / "rot.sig"
        rs.sign_key_rotation(old_private_key=priv1, new_public_key=pub2, output_sig=rot_sig)
        self._build_signed_release_dir(rel, priv2, 7, payload, rot_pub=pub2, rot_sig=rot_sig)
        r4 = self._run_release_install()
        self.assertEqual(r4.returncode, 0, r4.stderr)
        self.assertEqual(
            (self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(),
            "7",
        )
        self.assertEqual(
            hashlib.sha256((self.home / ".local/lib/codex/wrapper/release-public-key.pem").read_bytes()).hexdigest(),
            sha2,
        )

        retired_key = self.home / ".local/lib/codex/wrapper/retired-keys" / f"{sha1}.pem"
        self.assertEqual(retired_key.read_bytes(), pub1.read_bytes())
        self.assertEqual(retired_key.stat().st_mode & 0o777, 0o600)

        # 6. Re-running install.sh against the same rotated release after k2 is already saved succeeds
        r5 = self._run_release_install()
        self.assertEqual(r5.returncode, 0, r5.stderr)
        self.assertEqual(
            (self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(),
            "7",
        )

        # A retired key cannot authorize a new download even at a higher sequence.
        self._build_signed_release_dir(rel, priv1, 8, payload)
        (rel / "release-public-key.pem.sig").unlink()
        (rel / "release-public-key.pem").unlink()
        rejected = self._run_release_install()
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("signature verification failed", rejected.stderr)
        self.assertEqual((self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(), "7")

        # 7. --recover rejects signing flags
        r_rec = subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix), "--recover", "--require-signed"],
            env=self.env, capture_output=True, text=True,
        )
        self.assertNotEqual(r_rec.returncode, 0)
        self.assertIn("--recover may only be combined with --prefix", r_rec.stderr)

    def test_signed_recovery_at_each_commit_boundary(self):
        priv1, pub1, sha1 = self._gen_key("old")
        priv2, pub2, sha2 = self._gen_key("new")
        rel = self.root / "release-srv"
        self._install_curl_shim(rel)
        self.old.write_bytes(self.new.read_bytes() + b"\n# previous capable wrapper\n")
        self._build_signed_release_dir(rel, priv1, 5, self.old.read_bytes())
        result = self._run_release_install("--verify-key", str(pub1), "--key-sha256", sha1)
        self.assertEqual(result.returncode, 0, result.stderr)
        rot_sig = self.root / "rotation.sig"
        subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", str(priv1), "-rawin",
                        "-in", str(pub2), "-out", str(rot_sig)], check=True)
        self._build_signed_release_dir(rel, priv2, 6, self.new.read_bytes(), pub2, rot_sig)
        seq = self.home / ".local/share/codex/wrapper/release-sequence"
        key = self.home / ".local/lib/codex/wrapper/release-public-key.pem"
        lock = self.prefix / "bin/.codex-install.lock"
        retired = key.parent / "retired-keys" / f"{sha1}.pem"
        # All fixtures are isolated. Reset only their initial signed state
        # between independently injected interruption points.
        for hook in ("swapped-after", "committing-after", "sequence-after", "key-after"):
            with self.subTest(hook=hook):
                seq.write_text("5\n")
                key.write_bytes(pub1.read_bytes())
                shutil.copyfile(self.old, self.prefix / "bin/codex")
                retired.unlink(missing_ok=True)
                for marker in ("hit", "release-shim"):
                    (self.home / marker).unlink(missing_ok=True)
                with self.log.open("w") as out:
                    proc = subprocess.Popen(
                        ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix), "--release", "wrapper",
                         "--skip-upstream", "--no-setup"],
                        env=dict(self.env, TEST_HOOK=hook), stdout=out, stderr=subprocess.STDOUT,
                    )
                    self.addCleanup(self.cleanup_process, proc)
                    self.await_marker("hit")
                    self.interrupt(proc)
                self.assertEqual((lock / "release-public-key.pem").read_bytes(), pub2.read_bytes())
                self.assertEqual(seq.read_text().strip(), "6" if hook in ("sequence-after", "key-after") else "5")
                self.assertEqual(key.read_bytes(), pub2.read_bytes() if hook == "key-after" else pub1.read_bytes())
                # Discard volatile download artifacts: recovery must use the journal.
                for work in self.temp.glob(".codex-wrapper-install.*"):
                    shutil.rmtree(work)
                if hook == "sequence-after":
                    # A corrupt admitted key must not advance or discard the journal.
                    (lock / "release-public-key.pem").write_bytes(b"invalid")
                    denied = self.recover()
                    self.assertNotEqual(denied.returncode, 0)
                    self.assertTrue(self.has_lock())
                    self.assertEqual(seq.read_text().strip(), "6")
                    self.assertEqual(key.read_bytes(), pub1.read_bytes())
                    (lock / "release-public-key.pem").write_bytes(pub2.read_bytes())
                result = self.recover()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(self.has_lock())
                if hook == "swapped-after":
                    self.assertTrue(self.old_bytes())
                    self.assertEqual(seq.read_text().strip(), "5")
                    self.assertEqual(key.read_bytes(), pub1.read_bytes())
                else:
                    self.assertEqual((self.prefix / "bin/codex").read_bytes(), self.new.read_bytes())
                    self.assertEqual(seq.read_text().strip(), "6")
                    self.assertEqual(hashlib.sha256(key.read_bytes()).hexdigest(), sha2)
                    self.assertEqual(retired.read_bytes(), pub1.read_bytes())
                self.assertEqual(self.recover().returncode, 0)
                self.assertFalse((self.home / "update-started").exists())

    def test_legacy_signed_journal_recovers_without_replay(self):
        _, pub, sha = self._gen_key("legacy")
        seq = self.home / ".local/share/codex/wrapper/release-sequence"
        key = self.home / ".local/lib/codex/wrapper/release-public-key.pem"
        for path in (seq, key):
            path.parent.mkdir(parents=True)
        key.write_bytes(pub.read_bytes())
        lock = self.prefix / "bin/.codex-install.lock"
        candidate = self.prefix / "bin/codex"
        for phase in ("swapped", "committing", "committed"):
            with self.subTest(phase=phase):
                seq.write_text("6\n" if phase == "committed" else "5\n")
                lock.mkdir()
                # Different boot identity proves the recorded writer is gone.
                (lock / "owner").write_text("pid=12345\nstart=1\nboot=prior-boot\n")
                shutil.copyfile(self.new, candidate)
                shutil.copyfile(self.old, candidate.parent / ".codex.previous.12345")
                (lock / "transaction").write_text(
                    f"format=codex-install-v1\nphase={phase}\n"
                    f"old_sha={hashlib.sha256(self.old.read_bytes()).hexdigest()}\n"
                    f"new_sha={hashlib.sha256(self.new.read_bytes()).hexdigest()}\n"
                    f"state_before=none\nskip_upstream=1\nrequested_version=none\n"
                    f"signed_sequence=6\nsigned_key_sha={sha}\n")
                result = self.recover()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(self.has_lock())
                self.assertEqual(seq.read_text().strip(), "5" if phase == "swapped" else "6")
                self.assertEqual(key.read_bytes(), pub.read_bytes())
                self.assertEqual(self.old_bytes(), phase == "swapped")

    def _build_signed_component_dir(
        self, tag_dir: Path, component: str, bin_name: str, tarball_name: str,
        priv: Path, sequence: int, commit_hex: str, extra_files: dict[str, bytes] | None = None,
        *, payload: bytes | None = None, producer_root: bool = False,
    ) -> bytes:
        import importlib.util, tarfile
        spec = importlib.util.spec_from_file_location(
            "release_sign", Path(__file__).with_name("release_sign.py")
        )
        rs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rs)

        tag_dir.mkdir(parents=True, exist_ok=True)
        bundle = tag_dir / "_bundle"
        (bundle / "bin").mkdir(parents=True, exist_ok=True)
        if payload is None:
            payload = f"#!/bin/sh\necho '{component} {sequence}'\n".encode()
        bin_path = bundle / "bin" / bin_name
        bin_path.write_bytes(payload)
        bin_path.chmod(0o755)
        sums_lines = [f"{hashlib.sha256(payload).hexdigest()}  bin/{bin_name}\n"]
        added = [("bin/" + bin_name, bin_path)]
        for rel_path, content in (extra_files or {}).items():
            full = bundle / rel_path
            full.parent.mkdir(parents=True, exist_ok=True)
            full.write_bytes(content)
            full.chmod(0o755 if rel_path.endswith(".py") else 0o644)
            sums_lines.append(f"{hashlib.sha256(content).hexdigest()}  {rel_path}\n")
            added.append((rel_path, full))
        (bundle / "SHA256SUMS").write_text("".join(sums_lines))
        tarball = tag_dir / tarball_name
        if producer_root:
            raw = subprocess.run(["tar", "--sort=name", "--mtime=UTC 2026-01-01",
                                  "--owner=0", "--group=0", "--numeric-owner",
                                  "-cf", "-", "-C", str(bundle), "."],
                                 check=True, capture_output=True).stdout
            with tarball.open("wb") as out:
                subprocess.run(["gzip", "-n", "-9"], input=raw, stdout=out, check=True)
        else:
            with tarfile.open(tarball, "w:gz") as tf:
                for arc, path in added:
                    tf.add(path, arcname=arc)
                tf.add(bundle / "SHA256SUMS", arcname="SHA256SUMS")
        tar_sha = hashlib.sha256(tarball.read_bytes()).hexdigest()
        (tag_dir / f"{tarball_name}.sha256").write_text(f"{tar_sha}  {tarball_name}\n")
        rs.sign_release(
            component=component,
            sequence=sequence,
            commit=commit_hex,
            dist=tag_dir,
            files=[tarball_name],
            private_key=priv,
        )
        return payload

    def _s13_release_fixture(self, tag="codex-ext", *, producer_root=False):
        """Actual signed installer path; no real service, account or signer."""
        import sys
        rel=self.root/"release-s13"
        priv=self.root/"s13-private.pem";pub=self.root/"s13-public.pem"
        subprocess.run(["openssl","genpkey","-algorithm","ED25519","-out",str(priv)],check=True,capture_output=True)
        subprocess.run(["openssl","pkey","-in",str(priv),"-pubout","-out",str(pub)],check=True,capture_output=True)
        self._build_signed_release_dir(rel/"wrapper",priv,2,self.new.read_bytes())
        archive=tag+"-aarch64-linux-android.tar.gz"
        component_root=self.home/".local/lib/codex"/{"codex-ext":"ext", "tunnel-client":"transport/tunnel-client",
                                                       "chatgpt-provider":"providers/chatgpt"}[tag]
        floor=self.home/".local/share/codex/components"/(tag+".sequence")
        curl=self.shims/"curl"
        curl.write_text("""#!/bin/sh
out=; url=
while [ $# -gt 0 ]; do
 case $1 in
 --output) out=$2; shift 2;;
 --proto|--proto-redir|--connect-timeout|--max-time|--max-filesize) shift 2;;
 -*) shift;;
 *) url=$1; shift;;
 esac
done
name=${url##*/}; dir=${url%/*}; tag=${dir##*/}
src="""+repr(str(rel))+"""/"$tag/$name"
[ -f "$src" ] || exit 22
cp "$src" "$out"
""")
        curl.chmod(0o700)
        pin=hashlib.sha256(pub.read_bytes()).hexdigest()
        args=("--components",tag,"--no-services","--no-setup","--verify-key",str(pub),"--key-sha256",pin)
        helper=INSTALL.parent/"scripts/runit_service.py"
        driver=self.root/"python-fault.py"
        driver.write_text(f"""import os,sys
if len(sys.argv)<2 or not sys.argv[1].endswith('runit_service.py') or 'admit-install' not in sys.argv or not os.environ.get('S13_COMPONENT_FAULT'):
 os.execv({sys.executable!r},[{sys.executable!r},*sys.argv[1:]])
sys.path.insert(0,{str(INSTALL.parent)!r})
from scripts import runit_service as m
fault=os.environ.get('S13_COMPONENT_FAULT','')
floor=m.Path({str(floor)!r})
expected={tag!r}+'.sequence'
write=m.atomic_write_private
sync=m.fsync_dir
publish=m.rename_noreplace
def w(path,body,*a,**k):
 if path==floor and fault=='floor-write':raise OSError('injected floor write failure')
 return write(path,body,*a,**k)
def fs(path):
 if path==floor.parent and fault=='floor-sync' and floor.exists() and floor.read_text()=='12\\n':
  raise OSError('injected floor directory sync failure')
 return sync(path)
def p(src,dst):
 if dst.parent.name=='generations' and fault=='publish':raise OSError('injected public generation publication failure')
 return publish(src,dst)
m.atomic_write_private=w;m.fsync_dir=fs;m.rename_noreplace=p
raise SystemExit(m.main(sys.argv[2:]))
""")
        py=self.shims/"python3"
        py.write_text(f"#!/bin/sh\nexec '{sys.executable}' '{driver}' \"$@\"\n");py.chmod(0o700)
        def release(seq,commit):
            extra=None
            if tag=="tunnel-client":
                extra={"build.json":b'{"upstream_version":"v1.0.0"}\n',
                       "scripts/runit_service.py":helper.read_bytes()}
            return self._build_signed_component_dir(rel/tag,tag,tag,archive,priv,seq,commit*40,extra,
                                                    producer_root=producer_root)
        def run(*,fault="",installer=INSTALL):
            return subprocess.run(["sh",str(installer),"--prefix",str(self.prefix),
                "--release","wrapper","--skip-upstream",*args],
                env={**self.env,"S13_COMPONENT_FAULT":fault},
                capture_output=True,text=True,timeout=45)
        return release,run,component_root,floor

    def _ext_pair_fixture(self):
        import sys
        release,run,root,floor=self._s13_release_fixture()
        driver=self.root/"python-fault.py"
        body=driver.read_text()
        body=body.replace("'admit-install' not in sys.argv",
                          "not any(op in sys.argv for op in ('admit-install','recover-ext-selection'))")
        anchor="raise SystemExit(m.main(sys.argv[2:]))"
        assert body.count(anchor)==1
        driver.write_text(body.replace(anchor,f"""# Actual CLI/installer with fault injection at the selected filesystem operation.
root=m.Path({str(root)!r})
intent=root/'.selection-intent.json'
public=m.Path({str(self.prefix/"bin/codex-ext")!r})
alias=public.with_name('cdx')
pointer=m.ServiceSupervisor._write_pointer
entry=m.ServiceSupervisor._publish_ext_entry
atomic=m.atomic_write_private
fsync=m.fsync_dir
file_sync=m.os.fsync
replace=m.os.replace
symlink=m.os.symlink
unlink=m.Path.unlink
phase=''
def hit(name):
 if fault==name:
  print('fixture Ext fault '+name,file=sys.stderr,flush=True)
  os._exit(37)
def ext_write(path,body,*a,**k):
 global phase
 if path==intent:
  hit('before-intent')
  phase='intent'
 out=atomic(path,body,*a,**k)
 if path==intent:
  hit('after-intent')
  phase=''
 return out
def ptr(self,name,value,verify):
 global phase
 hit('before-'+name)
 phase=name
 out=pointer(self,name,value,verify)
 hit('after-'+name)
 phase=''
 return out
def publish_entry(self,target,verify,observation):
 hit('before-prefix')
 return entry(self,target,verify,observation)
def rep(src,dst,*a,**k):
 global phase
 if m.Path(dst)==public:
  hit('before-public')
  out=replace(src,dst,*a,**k)
  phase='public'
  hit('after-public')
  return out
 return replace(src,dst,*a,**k)
def sl(src,dst,*a,**k):
 global phase
 if m.Path(dst)==alias:
  hit('before-alias')
  out=symlink(src,dst,*a,**k)
  phase='alias'
  hit('after-alias')
  return out
 return symlink(src,dst,*a,**k)
def remove(path,*a,**k):
 global phase
 if path==intent:
  hit('before-clear')
  out=unlink(path,*a,**k)
  phase='clear'
  hit('after-clear')
  return out
 return unlink(path,*a,**k)
def sync_file(fd):
 try:path=m.Path(os.readlink('/proc/self/fd/'+str(fd)))
 except OSError:path=None
 is_public_temp=path is not None and path.parent==public.parent and path.name.startswith('.codex-ext.tmp.')
 if is_public_temp:
  hit('before-public-file-sync')
  if fault=='sync-public-file':raise OSError('fixture Ext fault sync-public-file')
 out=file_sync(fd)
 if is_public_temp:hit('after-public-file-sync')
 return out
def sync_dir(path):
 global phase
 active=(phase in ('intent','previous','current','clear') and path==root
         or phase in ('public','alias') and path==public.parent)
 if active and fault=='sync-'+phase:
  raise OSError('fixture Ext fault sync-'+phase)
 out=fsync(path)
 if active:
  hit('after-'+phase+'-sync')
  if phase in ('public','alias','clear'):phase=''
 return out
m.atomic_write_private=ext_write
m.ServiceSupervisor._write_pointer=ptr
m.ServiceSupervisor._publish_ext_entry=publish_entry
m.os.replace=rep
m.os.symlink=sl
m.Path.unlink=remove
m.fsync_dir=sync_dir
m.os.fsync=sync_file
if fault=='hold-owner':
 import time
 marker=m.Path({str(self.root/"ext-owner-held")!r})
 marker.touch()
 deadline=time.monotonic()+15
 while not marker.with_name('ext-owner-release').exists():
  if time.monotonic()>deadline:raise RuntimeError('fixture owner wait expired')
  time.sleep(.05)
 os._exit(37)
"""+anchor))
        def recover(*,fault="",extra=(),installer=INSTALL):
            return subprocess.run(["sh",str(installer),"--prefix",str(self.prefix),
                "--recover-ext-selection",*extra],env={**self.env,"S13_COMPONENT_FAULT":fault},
                capture_output=True,text=True,timeout=45)
        def helper(*args):
            return subprocess.run([sys.executable,str(INSTALL.parent/"scripts/runit_service.py"),
                "--home",str(self.home),"--prefix",str(self.prefix),"--component","ext",
                "--binary","codex-ext","--service","codex-ext",*args],
                env=self.env,capture_output=True,text=True,timeout=15)
        return release,run,recover,helper,root,floor

    @staticmethod
    def _ext_pair(root):
        return tuple(os.readlink(root/n) if (root/n).is_symlink() else None
                     for n in ("current","previous"))

    def _ext_snapshot(self,root,floor):
        paths=[root/"current",root/"previous",root/".selection-intent.json",
               self.prefix/"bin/codex-ext",self.prefix/"bin/cdx",floor]
        return [(p.lstat().st_ino,p.lstat().st_mode,os.readlink(p) if p.is_symlink() else p.read_bytes())
                if os.path.lexists(p) else None for p in paths]

    def _ext_upgrade_setup(self):
        release,run,recover,helper,root,floor=self._ext_pair_fixture()
        release(10,"a");r=run();self.assertEqual(r.returncode,0,r.stderr)
        old=release(11,"b");r=run();self.assertEqual(r.returncode,0,r.stderr)
        new=release(12,"c")
        return release,run,recover,helper,root,floor,old,new

    def _ext_assert_complete(self,root,floor,pair,digest_bytes,sequence):
        self.assertEqual(self._ext_pair(root),pair)
        self.assertEqual((self.prefix/"bin/codex-ext").read_bytes(),digest_bytes)
        self.assertEqual(os.readlink(self.prefix/"bin/cdx"),"codex-ext")
        self.assertEqual(floor.read_text(),str(sequence)+"\n")
        self.assertFalse((root/".selection-intent.json").exists())
        self.assertFalse(self.has_lock())

    def _ext_pair_upgrade_boundaries(self,faults):
        release,run,recover,helper,root,floor,old,new=self._ext_upgrade_setup()
        before=self._ext_pair(root);after=("generations/0.1.0-cccccccc",before[0])
        entry=self.prefix/"bin/codex-ext";alias=self.prefix/"bin/cdx"
        alias_id=alias.lstat().st_ino
        intent=root/".selection-intent.json"
        # Reconstruct the same verified old pair between independent trials in
        # this disposable unregistered fixture only. Never a product rollback.
        pre=("after-intent","sync-intent","after-intent-sync","before-previous",
             "after-previous","sync-previous","after-previous-sync","before-current")
        cleared=("after-clear","sync-clear","after-clear-sync")
        for fault in faults:
            with self.subTest(fault=fault):
                self.assertFalse(intent.exists())
                for name,target in zip(("current","previous"),before):
                    p=root/name;p.unlink();p.symlink_to(target)
                entry.write_bytes(old);entry.chmod(0o755)
                old_id=entry.stat().st_ino
                r=run(fault=fault)
                self.assertNotEqual(r.returncode,0,r.stderr)
                self.assertIn("fixture Ext fault "+fault,r.stderr)
                self.assertEqual(floor.read_text(),"12\n")
                self.assertEqual(alias.lstat().st_ino,alias_id)
                if fault in pre:
                    self.assertTrue(intent.exists())
                    self.assertEqual(entry.read_bytes(),old)
                if fault not in ("before-intent",*cleared):
                    self.assertTrue(intent.is_file())
                    snapshot=self._ext_snapshot(root,floor)
                    self.assertNotEqual(helper("status").returncode,0)
                    self.assertEqual(self._ext_snapshot(root,floor),snapshot)
                x=recover();self.assertEqual(x.returncode,0,x.stderr)
                want=before if fault in ("before-intent",*pre) else after
                self._ext_assert_complete(root,floor,want,old if want==before else new,12)
                if want==before:self.assertEqual(entry.stat().st_ino,old_id)
                self.assertEqual(alias.lstat().st_ino,alias_id)
                complete=self._ext_snapshot(root,floor)
                x=recover();self.assertEqual(x.returncode,0,x.stderr)
                self.assertIn('"recovered": false',x.stdout)
                self.assertEqual(self._ext_snapshot(root,floor),complete)
                print("Ext upgrade fault",fault,"->",want,"durable floor12, exact alias, settled noop",flush=True)
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self._ext_assert_complete(root,floor,after,new,12)

    def test_v12_ext_upgrade_intent_boundaries(self):
        self._ext_pair_upgrade_boundaries(("before-intent","sync-intent",
             "after-intent-sync","after-intent"))

    def test_v12_ext_upgrade_previous_boundaries(self):
        self._ext_pair_upgrade_boundaries(("before-previous","sync-previous",
             "after-previous-sync","after-previous","before-current"))

    def test_v12_ext_upgrade_current_boundaries(self):
        self._ext_pair_upgrade_boundaries(("sync-current","after-current-sync",
             "after-current","before-prefix"))

    def test_v12_ext_upgrade_public_file_boundaries(self):
        self._ext_pair_upgrade_boundaries(("before-public-file-sync","sync-public-file",
             "after-public-file-sync","before-public"))

    def test_v12_ext_upgrade_public_dir_boundaries(self):
        self._ext_pair_upgrade_boundaries(("after-public","sync-public","after-public-sync"))

    def test_v12_ext_upgrade_clear_boundaries(self):
        self._ext_pair_upgrade_boundaries(("before-clear","after-clear","sync-clear","after-clear-sync"))

    def _ext_first_publication_boundaries(self,faults):
        release,run,recover,helper,root,floor=self._ext_pair_fixture()
        new=release(10,"a")
        entry=self.prefix/"bin/codex-ext";alias=self.prefix/"bin/cdx"
        after=("generations/0.1.0-aaaaaaaa",None)
        for index,fault in enumerate(faults):
            with self.subTest(fault=fault):
                # Fresh genuinely creator-owned namespace for each trial.
                self.assertFalse(root.exists())
                self.assertFalse(os.path.lexists(entry));self.assertFalse(os.path.lexists(alias))
                r=run(fault=fault);self.assertNotEqual(r.returncode,0,r.stderr)
                self.assertIn("fixture Ext fault "+fault,r.stderr)
                intent=root/".selection-intent.json"
                if fault not in ("after-clear","sync-clear","after-clear-sync"):
                    self.assertTrue(intent.exists())
                self.assertEqual(floor.read_text(),"10\n")
                x=recover();self.assertEqual(x.returncode,0,x.stderr)
                self._ext_assert_complete(root,floor,after,new,10)
                complete=self._ext_snapshot(root,floor)
                x=recover();self.assertEqual(x.returncode,0,x.stderr)
                self.assertIn('"recovered": false',x.stdout)
                self.assertEqual(self._ext_snapshot(root,floor),complete)
                print("Ext initial fault",fault,"-> exact first publication, durable floor10, settled noop",flush=True)
                # Preserve old fixture evidence outside the product namespace.
                archive=self.root/("initial-ext-trial-"+str(index));archive.mkdir()
                root.rename(archive/"ext");floor.rename(archive/"floor")
                entry.rename(archive/"codex-ext");alias.rename(archive/"cdx")

    def test_v12_ext_initial_intent_boundaries(self):
        self._ext_first_publication_boundaries(("sync-intent","after-intent-sync",
             "after-intent","before-current"))

    def test_v12_ext_initial_current_boundaries(self):
        self._ext_first_publication_boundaries(("sync-current","after-current-sync",
             "after-current","before-prefix"))

    def test_v12_ext_initial_public_file_boundaries(self):
        self._ext_first_publication_boundaries(("before-public-file-sync","sync-public-file",
             "after-public-file-sync","before-public"))

    def test_v12_ext_initial_public_dir_boundaries(self):
        self._ext_first_publication_boundaries(("after-public","sync-public","after-public-sync"))

    def test_v12_ext_initial_alias_boundaries(self):
        self._ext_first_publication_boundaries(("before-alias","after-alias",
             "sync-alias","after-alias-sync"))

    def test_v12_ext_initial_clear_boundaries(self):
        self._ext_first_publication_boundaries(("before-clear","after-clear","sync-clear","after-clear-sync"))

    def test_v12_ext_initial_without_intent_refuses(self):
        release,run,recover,helper,root,floor=self._ext_pair_fixture()
        release(10,"a")
        r=run(fault="before-intent")
        self.assertNotEqual(r.returncode,0,r.stderr)
        self.assertIn("fixture Ext fault before-intent",r.stderr)
        self.assertFalse((root/".selection-intent.json").exists())
        self.assertEqual(self._ext_pair(root),(None,None))
        self.assertEqual(floor.read_text(),"10\n")
        snap=self._ext_snapshot(root,floor)
        r=recover();self.assertNotEqual(r.returncode,0,r.stderr)
        self.assertEqual(self._ext_snapshot(root,floor),snap)
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertIn("selection pending",r.stdout)
        self.assertEqual(self._ext_pair(root),(None,None))
        self.assertFalse((self.prefix/"bin/codex-ext").exists())
        self.assertFalse(os.path.lexists(self.prefix/"bin/cdx"))
        print("Ext no creator intent: empty reused root remains staged; no adoption",flush=True)

    def test_v12_ext_initial_origin_and_entry_refuses(self):
        release,run,recover,helper,root,floor=self._ext_pair_fixture()
        new=release(10,"a")
        r=run(fault="after-intent");self.assertNotEqual(r.returncode,0,r.stderr)
        self.assertIn("fixture Ext fault after-intent",r.stderr)
        intent=root/".selection-intent.json"
        self.assertTrue(intent.is_file())
        self.assertEqual(self._ext_pair(root),(None,None))
        entry=self.prefix/"bin/codex-ext";alias=self.prefix/"bin/cdx"
        self.assertFalse(os.path.lexists(entry));self.assertFalse(os.path.lexists(alias))
        def refuse(label):
            before=self._ext_snapshot(root,floor)
            x=recover();self.assertNotEqual(x.returncode,0,x.stderr)
            self.assertEqual(self._ext_snapshot(root,floor),before)
            print("Ext initial refusal",label,x.stderr.strip(),flush=True)
        alias.symlink_to("codex-ext")
        try:refuse("alias exists before current and prefix")
        finally:alias.unlink()
        entry.write_bytes(new);entry.chmod(0o755)
        try:refuse("even intended signed prefix before initial current commit")
        finally:entry.unlink()
        canonical=root/".activation.lock";old=root/".fixture-original-lock"
        canonical.rename(old);canonical.touch(mode=0o600)
        try:refuse("different creator root lock")
        finally:canonical.unlink();old.rename(canonical)
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        self._ext_assert_complete(root,floor,("generations/0.1.0-aaaaaaaa",None),new,10)

    def _ext_pending_setup(self):
        import fcntl,json
        release,run,recover,helper,root,floor,old,new=self._ext_upgrade_setup()
        before=self._ext_pair(root);after=("generations/0.1.0-cccccccc",before[0])
        entry=self.prefix/"bin/codex-ext";alias=self.prefix/"bin/cdx"
        intent=root/".selection-intent.json"
        failed=run(fault="before-current");self.assertNotEqual(failed.returncode,0)
        self.assertIn("fixture Ext fault before-current",failed.stderr)
        raw=intent.read_bytes();record=json.loads(raw)
        signed_release=self.root/"release-s13/codex-ext"
        exact_release={p.name:p.read_bytes() for p in signed_release.iterdir() if p.is_file()}
        # All negative trials preserve the exact currently observed evidence.
        def refuse(label,fn=recover):
            snap=self._ext_snapshot(root,floor)
            r=fn();self.assertNotEqual(r.returncode,0,(label,r.stdout,r.stderr))
            self.assertEqual(self._ext_snapshot(root,floor),snap,label)
            print("Ext recovery refusal",label," | ".join(r.stderr.strip().splitlines()),flush=True)
        return release,run,recover,helper,root,floor,old,new,before,after,entry,alias,intent,raw,record,signed_release,exact_release,refuse

    def test_v12_ext_recovery_negative_owner_origin(self):
        import fcntl,json
        (release,run,recover,helper,root,floor,old,new,before,after,entry,alias,
         intent,raw,record,signed_release,exact_release,refuse)=self._ext_pending_setup()
        refuse("direct helper without installer owner",lambda:helper("recover-ext-selection"))
        refuse("arbitrary offline rollback",lambda:helper("select-offline","--previous"))
        refuse("arbitrary offline target",lambda:helper("select-offline","0.1.0-cccccccc"))
        refuse("recovery with caller target",lambda:recover(extra=("--version","0.1.0")))
        refuse("Stage1 recovery combined",lambda:recover(extra=("--recover",)))
        remote=self.root/"ext-recovery-without-helper.sh";shutil.copyfile(INSTALL,remote)
        refuse("missing reviewed helper",lambda:recover(installer=remote))
        lock=self.prefix/"bin/.codex-install.lock"
        lock.mkdir(mode=0o700)
        try:refuse("held or unowned installer lock")
        finally:lock.rmdir()
        snap=self._ext_snapshot(root,floor)
        owner=subprocess.Popen(["sh",str(INSTALL),"--prefix",str(self.prefix),
            "--recover-ext-selection"],env={**self.env,"S13_COMPONENT_FAULT":"hold-owner"},
            stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        try:
            deadline=time.monotonic()+10
            while not (self.root/"ext-owner-held").exists():
                self.assertIsNone(owner.poll())
                self.assertLess(time.monotonic(),deadline)
                time.sleep(.05)
            self.assertTrue((lock/"owner").is_file())
            refuse("actual live recovery installer owner")
        finally:
            (self.root/"ext-owner-release").touch()
            output=owner.communicate(timeout=20)
        self.assertNotEqual(owner.returncode,0,output)
        self.assertFalse(self.has_lock())
        self.assertEqual(self._ext_snapshot(root,floor),snap)
        with (root/".activation.lock").open("r+b") as fd:
            fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
            refuse("held canonical root lock")
        for invalid in (b"{",raw.replace(b'"operation": "select"',b'"operation": "rollback"'),
                        json.dumps({**record,"root":"/foreign"}).encode(),
                        json.dumps({k:v for k,v in record.items() if k!="domain"}).encode(),
                        json.dumps({**record,"domain":{**record["domain"],"mode":"offline"}}).encode()):
            intent.write_bytes(invalid);refuse("corrupt foreign legacy or invalid origin")
        intent.write_bytes(raw)
        # Changed actual parent and canonical root lock identities.
        parent=self.prefix/"var/service"
        self.assertFalse(parent.exists())
        parent.mkdir(parents=True,mode=0o700)
        try:refuse("changed registration parent")
        finally:parent.rmdir()
        canonical=root/".activation.lock";parked=root/".old-fixture-lock"
        canonical.rename(parked)
        try:
            refuse("missing canonical root lock")
            refuse("ordinary pending retry cannot recreate lock",run)
            self.assertFalse(canonical.exists())
            canonical.touch(mode=0o600)
            refuse("replaced canonical root lock")
        finally:
            if canonical.exists():canonical.unlink()
            parked.rename(canonical)

    def test_v12_ext_recovery_negative_entry_floor(self):
        (release,run,recover,helper,root,floor,old,new,before,after,entry,alias,
         intent,raw,record,signed_release,exact_release,refuse)=self._ext_pending_setup()
        for value in ("11\n","13\n","invalid\n"):
            floor.write_text(value);refuse("wrong or unproved floor")
        floor.write_text("12\n")
        floor.rename(floor.with_suffix(".saved"))
        try:refuse("missing durable floor")
        finally:floor.with_suffix(".saved").rename(floor)
        entry.write_bytes(new)
        refuse("new prefix before current commit")
        entry.write_bytes(b"not a signed prefix");refuse("tampered public entry")
        entry.write_bytes(old);entry.chmod(0o755)
        entry.rename(entry.with_name(".saved-ext-entry"))
        try:refuse("missing existing prefix")
        finally:entry.with_name(".saved-ext-entry").rename(entry)
        alias.rename(alias.with_name(".saved-cdx"))
        try:
            refuse("missing required alias")
            alias.symlink_to("wrong-target")
            try:refuse("foreign alias")
            finally:alias.unlink()
        finally:alias.with_name(".saved-cdx").rename(alias)
        # Unexpected pair, and actual signed artifact proof missing.
        current=root/"current";current.unlink();current.symlink_to(before[1])
        try:refuse("unexpected pair")
        finally:current.unlink();current.symlink_to(before[0])
        archive=root/after[0]/"signed/codex-ext-aarch64-linux-android.tar.gz"
        archive.rename(archive.with_suffix(".saved"))
        try:refuse("missing intended signed archive")
        finally:archive.with_suffix(".saved").rename(archive)

    def test_v12_ext_recovery_reentry(self):
        (release,run,recover,helper,root,floor,old,new,before,after,entry,alias,
         intent,raw,record,signed_release,exact_release,refuse)=self._ext_pending_setup()
        # Ordinary different release may not advance a pending floor.
        release(13,"d");refuse("ordinary different release pending",run)
        for name,data in exact_release.items():(signed_release/name).write_bytes(data)
        snapshot=self._ext_snapshot(root,floor)
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertIn("selection pending",r.stdout)
        self.assertEqual(self._ext_snapshot(root,floor),snapshot)
        # Actual recovery interruption after restoring previous is repeatable.
        x=recover(fault="after-previous");self.assertNotEqual(x.returncode,0)
        self.assertIn("fixture Ext fault after-previous",x.stderr)
        self.assertEqual(self._ext_pair(root),before);self.assertEqual(intent.read_bytes(),raw)
        self.assertEqual(entry.read_bytes(),old)
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        self._ext_assert_complete(root,floor,before,old,12)
        # Actual committed pair before public entry; recovery itself may
        # interrupt on public replacement or clear, then retry deterministically.
        r=run(fault="after-current");self.assertNotEqual(r.returncode,0)
        self.assertIn("fixture Ext fault after-current",r.stderr)
        self.assertEqual(self._ext_pair(root),after)
        self.assertEqual(entry.read_bytes(),old);self.assertTrue(intent.exists())
        x=recover(fault="after-public");self.assertNotEqual(x.returncode,0,x.stderr)
        self.assertIn("fixture Ext fault after-public",x.stderr)
        self.assertEqual(self._ext_pair(root),after);self.assertEqual(entry.read_bytes(),new)
        self.assertTrue(intent.exists())
        x=recover(fault="before-clear");self.assertNotEqual(x.returncode,0)
        self.assertIn("fixture Ext fault before-clear",x.stderr)
        self.assertTrue(intent.exists())
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        self._ext_assert_complete(root,floor,after,new,12)
        # No intent is not a repair authority for a mismatched prefix.
        entry.write_bytes(old);refuse("unjournaled public mismatch")
        entry.write_bytes(new)
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        self._ext_assert_complete(root,floor,after,new,12)

    def test_v12_ext_recovery_legacy_higher_floor(self):
        (release,run,recover,helper,root,floor,old,new,before,after,entry,alias,
         intent,raw,record,signed_release,exact_release,refuse)=self._ext_pending_setup()
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self._ext_assert_complete(root,floor,after,new,12)
        # Reconstruct an older compatible writer's reachable pending-floor
        # reservation using actual authenticated public13 from real install.
        # No new product lower reservation or arbitrary rollback is invoked.
        latest=release(13,"d");r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertEqual(floor.read_text(),"13\n")
        for name,target in zip(("current","previous"),(before[0],before[0])):
            p=root/name;p.unlink();p.symlink_to(target)
        entry.write_bytes(old);intent.write_bytes(raw)
        floor.write_text("12\n")
        refuse("authenticated public13 above regressed floor12")
        floor.write_text("13\n")
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        self._ext_assert_complete(root,floor,before,old,13)
        print("Ext legacy higher actual authenticated floor13 preserved on precommit12 recovery",flush=True)
        floor.write_text("12\n")
        refuse("settled no-intent with regressed floor")
        floor.write_text("13\n")
        # Committed pair from the same retained intent with old public entry.
        for name,target in zip(("current","previous"),after):
            p=root/name;p.unlink();p.symlink_to(target)
        intent.write_bytes(raw)
        x=recover();self.assertEqual(x.returncode,0,x.stderr)
        self._ext_assert_complete(root,floor,after,new,13)
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self._ext_assert_complete(root,floor,("generations/0.1.0-dddddddd",after[0]),latest,13)

    def test_s13_floor_write_uncertain_sync_and_exact_retry(self):
        self._assert_floor_write_uncertain_sync_and_exact_retry(producer_root=False)

    def test_gnu_tar_floor_write_uncertain_sync_and_exact_retry(self):
        self._assert_floor_write_uncertain_sync_and_exact_retry(producer_root=True)

    def _assert_floor_write_uncertain_sync_and_exact_retry(self, *, producer_root):
        release,run,root,floor=self._s13_release_fixture(producer_root=producer_root)
        old=release(10,"a");r=run();self.assertEqual(r.returncode,0,r.stderr)
        entry=self.prefix/"bin/codex-ext";previous=root/"previous"
        self.assertEqual(entry.read_bytes(),old)
        self.assertEqual(floor.read_text(),"10\n")
        before=(os.readlink(root/"current"),os.path.lexists(previous),entry.read_bytes())
        candidate=release(12,"b")
        saved={p.name:p.read_bytes() for p in (self.root/"release-s13/codex-ext").iterdir() if p.is_file()}
        pending=floor.parent/".codex-ext.admission"
        final=root/"generations/0.1.0-bbbbbbbb"
        r=run(fault="floor-write");self.assertNotEqual(r.returncode,0);self.assertIn("injected floor write failure",r.stderr)
        self.assertTrue((pending/"signed/codex-ext-aarch64-linux-android.tar.gz").is_file())
        self.assertEqual(floor.read_text(),"10\n");self.assertFalse(final.exists())
        self.assertEqual((os.readlink(root/"current"),os.path.lexists(previous),entry.read_bytes()),before)
        r=run(fault="floor-sync");self.assertNotEqual(r.returncode,0);self.assertIn("injected floor directory sync failure",r.stderr)
        self.assertEqual(floor.read_text(),"12\n");self.assertTrue(pending.is_dir());self.assertFalse(final.exists())
        self.assertEqual((os.readlink(root/"current"),os.path.lexists(previous),entry.read_bytes()),before)
        release(11,"c");r=run();self.assertNotEqual(r.returncode,0);self.assertIn("rollback rejected",r.stderr)
        release(12,"d");r=run();self.assertNotEqual(r.returncode,0);self.assertIn("exact retry required",r.stderr)
        for name,data in saved.items():(self.root/"release-s13/codex-ext"/name).write_bytes(data)
        r=run(fault="publish");self.assertNotEqual(r.returncode,0);self.assertIn("injected public generation publication failure",r.stderr)
        self.assertEqual(floor.read_text(),"12\n");self.assertFalse(final.exists());self.assertTrue(pending.is_dir())
        self.assertEqual((os.readlink(root/"current"),os.path.lexists(previous),entry.read_bytes()),before)
        r=run();self.assertEqual(r.returncode,0,r.stderr);self.assertFalse(pending.exists())
        self.assertEqual(entry.read_bytes(),candidate)
        self.assertEqual(os.readlink(root/"current"),"generations/0.1.0-bbbbbbbb")
        self.assertEqual(os.readlink(previous),before[0])
        self.assertEqual(floor.read_text(),"12\n")
        self.assertTrue((final/"signed/codex-ext-aarch64-linux-android.tar.gz").is_file())
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        release(13,"e");r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertEqual(floor.read_text(),"13\n")
        release(12,"b");r=run();self.assertNotEqual(r.returncode,0);self.assertIn("rollback rejected",r.stderr)
        self.assertFalse(self.has_lock())
        print("actual signed floor10 -> write/sync/publish failures leave no public12, durable12 rejects11, equal conflict rejects, exact retry12 and higher13 pass",flush=True)

    def test_s13_held_root_and_missing_equal_proof(self):
        import fcntl
        release,run,root,floor=self._s13_release_fixture()
        release(10,"a");r=run();self.assertEqual(r.returncode,0,r.stderr)
        entry=self.prefix/"bin/codex-ext"
        before=(os.readlink(root/"current"),entry.read_bytes(),floor.read_bytes())
        release(12,"b")
        with (root/".activation.lock").open("r+b") as lock:
            fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
            r=run();self.assertNotEqual(r.returncode,0);self.assertIn("another activation",r.stderr)
            self.assertEqual((os.readlink(root/"current"),entry.read_bytes(),floor.read_bytes()),before)
        self.assertFalse((root/"generations/0.1.0-bbbbbbbb").exists())
        # Missing authenticated identity at an already durable sequence.
        floor.write_text("12\n")
        r=run();self.assertNotEqual(r.returncode,0);self.assertIn("missing equal-sequence",r.stderr)
        self.assertEqual((os.readlink(root/"current"),entry.read_bytes()),before[:2])
        self.assertFalse((root/"generations/0.1.0-bbbbbbbb").exists())

    def test_s13_legacy_lagging_floor_and_public_prefix_proof(self):
        release,run,root,floor=self._s13_release_fixture()
        old=release(10,"a");r=run();self.assertEqual(r.returncode,0,r.stderr)
        new=release(12,"b");r=run();self.assertEqual(r.returncode,0,r.stderr)
        entry=self.prefix/"bin/codex-ext"
        final=root/"generations/0.1.0-bbbbbbbb"
        # Original old writer could publish the prefix before updating
        # selected/current or the numeric floor. Exact actual public bytes.
        (root/"current").unlink();(root/"current").symlink_to("generations/0.1.0-aaaaaaaa")
        (root/"previous").unlink()
        floor.write_text("10\n")
        self.assertEqual(entry.read_bytes(),new)
        release(11,"c");r=run();self.assertNotEqual(r.returncode,0);self.assertIn("rollback rejected",r.stderr)
        self.assertEqual(floor.read_text(),"12\n")
        self.assertEqual(entry.read_bytes(),new)
        self.assertFalse((root/"generations/0.1.0-cccccccc").exists())
        # An ambiguous/tampered prefix is not authenticated provenance.
        entry.write_bytes(b"ambiguous-public")
        release(13,"d");r=run();self.assertNotEqual(r.returncode,0);self.assertIn("ambiguous codex-ext public entry",r.stderr)
        self.assertEqual(floor.read_text(),"12\n")
        self.assertFalse((root/"generations/0.1.0-dddddddd").exists())

    def test_v11_unselected_public_legacy_floor(self):
        # Exact old public generation before prefix/pair/floor interruption,
        # reconstructed from actual locally signed installs as in V11.
        release,run,root,floor=self._s13_release_fixture()
        old=release(10,"a");r=run();self.assertEqual(r.returncode,0,r.stderr)
        high=release(12,"b");r=run();self.assertEqual(r.returncode,0,r.stderr)
        entry=self.prefix/"bin/codex-ext"
        final=root/"generations/0.1.0-bbbbbbbb"
        archive=final/"signed/codex-ext-aarch64-linux-android.tar.gz"
        saved_archive=archive.read_bytes()
        high_release={p.name:p.read_bytes() for p in (self.root/"release-s13/codex-ext").iterdir() if p.is_file()}
        (root/"current").unlink();(root/"current").symlink_to("generations/0.1.0-aaaaaaaa")
        (root/"previous").unlink();entry.write_bytes(old)
        initial=(os.readlink(root/"current"),entry.read_bytes())
        release(11,"c")
        manifest=final/"signed/SHA256SUMS"
        signed_manifest=manifest.read_bytes()
        for kind in ("absent-archive","forged-sequence","tampered-extraction","authenticated"):
            with self.subTest(kind=kind):
                floor.write_text("10\n")
                if kind=="absent-archive":archive.unlink()
                elif kind=="forged-sequence":manifest.write_bytes(signed_manifest.replace(b"# sequence=12",b"# sequence=9"))
                elif kind=="tampered-extraction":(final/"codex-ext").write_bytes(b"forged")
                r=run()
                self.assertNotEqual(r.returncode,0,r.stderr)
                self.assertFalse((root/"generations/0.1.0-cccccccc").exists())
                self.assertEqual((os.readlink(root/"current"),entry.read_bytes()),initial)
                self.assertFalse(os.path.lexists(root/"previous"))
                self.assertTrue(final.is_dir())
                self.assertEqual(floor.read_text(),"12\n" if kind=="authenticated" else "10\n")
                print("V11 unselected legacy public12:",kind,"exit",r.returncode,"floor",floor.read_text().strip(),"no public11",flush=True)
                if kind=="absent-archive":archive.write_bytes(saved_archive)
                elif kind=="forged-sequence":manifest.write_bytes(signed_manifest)
                elif kind=="tampered-extraction":(final/"codex-ext").write_bytes(high)
        # Actual exact same authenticated12 then higher13 remains useful.
        for name,data in high_release.items():(self.root/"release-s13/codex-ext"/name).write_bytes(data)
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertEqual(entry.read_bytes(),high)
        self.assertEqual(floor.read_text(),"12\n")
        release(13,"d");r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertEqual(floor.read_text(),"13\n")
        self.assertFalse(self.has_lock())

    def test_s13_legacy_archive_reattest_exact_not_local_sums(self):
        release,run,root,floor=self._s13_release_fixture()
        old=release(10,"a");r=run();self.assertEqual(r.returncode,0,r.stderr)
        final=root/"generations/0.1.0-aaaaaaaa"
        archive=final/"signed/codex-ext-aarch64-linux-android.tar.gz"
        archive.unlink();floor.write_text("9\n")
        r=run();self.assertEqual(r.returncode,0,r.stderr)
        self.assertTrue(archive.is_file());self.assertEqual(floor.read_text(),"10\n")
        self.assertEqual((self.prefix/"bin/codex-ext").read_bytes(),old)
        archive.unlink()
        (final/"bin/codex-ext").write_bytes(b"forged")
        (final/"codex-ext").write_bytes(b"forged")
        (final/"SHA256SUMS").write_text(hashlib.sha256(b"forged").hexdigest()+"  bin/codex-ext\n")
        floor.write_text("9\n")
        r=run();self.assertNotEqual(r.returncode,0)
        self.assertEqual(floor.read_text(),"9\n")
        self.assertFalse(archive.exists())

    def test_s13_unknown_root_and_remote_no_helper_private_stage_only(self):
        release,run,root,floor=self._s13_release_fixture()
        release(10,"a")
        # Actual non-checkout installer with no authenticated staged tunnel helper.
        remote=self.root/"remote-install.sh";shutil.copyfile(INSTALL,remote)
        r=run(installer=remote);self.assertEqual(r.returncode,0,r.stderr)
        self.assertIn("private verified stage",r.stdout)
        self.assertFalse(root.exists());self.assertFalse(floor.exists())
        self.assertFalse((self.prefix/"bin/codex-ext").exists())
        staged=list(floor.parent.glob(".codex-ext.unselected.*"));self.assertEqual(len(staged),1)
        self.assertTrue((staged[0]/"signed/codex-ext-aarch64-linux-android.tar.gz").is_file())
        # An actual pre-existing empty root is not a first creator proof.
        root.mkdir(parents=True,mode=0o700)
        r=run();self.assertEqual(r.returncode,0,r.stderr);self.assertIn("selection pending",r.stdout)
        self.assertEqual(floor.read_text(),"10\n")
        self.assertFalse(os.path.lexists(root/"current"))
        self.assertFalse((self.prefix/"bin/codex-ext").exists())
        self.assertTrue((root/"generations/0.1.0-aaaaaaaa").is_dir())

    def test_s13_tunnel_remote_verified_helper_and_watched_no_services(self):
        release,run,root,floor=self._s13_release_fixture("tunnel-client")
        release(10,"a")
        remote=self.root/"remote-install.sh";shutil.copyfile(INSTALL,remote)
        r=run(installer=remote);self.assertEqual(r.returncode,0,r.stderr)
        before=os.readlink(root/"current")
        self.assertEqual(before,"generations/v1.0.0-aaaaaaaa")
        helper=root/"current/scripts/runit_service.py"
        # Actual signed worker admission and canonical UDS companion
        # enrollment; no native watcher in this particular fixture.
        import sys
        rel=self.root/"release-s13/termux-mcp"
        archive="termux-shell-mcp-aarch64-linux-android.tar.gz"
        self._build_signed_component_dir(rel,"termux-mcp","termux-shell-mcp",archive,
            self.root/"s13-private.pem",10,"c"*40)
        worker_install=self._run_release_install("--components","termux-shell-mcp","--no-services","--no-setup")
        self.assertEqual(worker_install.returncode,0,worker_install.stderr)
        worker="termux-shell-mcp"
        socket=self.home/".local/state/codex/services"/worker/"mcp.sock"
        prefix_args=[sys.executable,str(helper),"--home",str(self.home),"--prefix",str(self.prefix)]
        worker_enroll=subprocess.run([*prefix_args,"--component","mcp/termux-shell","--binary",worker,
            "--service",worker,"enroll","--arg","--unix-socket","--arg",str(socket)],
            capture_output=True,text=True,timeout=15)
        self.assertEqual(worker_enroll.returncode,0,worker_enroll.stderr)
        svc="termux-shell-tunnel"
        config=self.home/".config/codex/tunnels/termux-shell.yaml"
        config.parent.mkdir(parents=True,mode=0o700)
        config.write_text('mcp:\n  server_urls:\n    - channel: main\n      unix_socket: "'+str(socket)+'"\n')
        config.chmod(0o600)
        proc=subprocess.run([*prefix_args,
            "--component","transport/tunnel-client","--binary","tunnel-client","--service",svc,
            "enroll","--arg","run","--arg","--config","--arg",str(config)],
            capture_output=True,text=True,timeout=15)
        self.assertEqual(proc.returncode,0,proc.stderr)
        service=self.prefix/"var/service"/svc
        run_script=(service/"run").read_bytes()
        (service/"down").write_bytes(b"operator-down\n")
        mark=(service/"down").stat().st_ino
        release(12,"b");r=run(installer=remote);self.assertEqual(r.returncode,0,r.stderr)
        self.assertIn("selection pending",r.stdout)
        self.assertEqual(os.readlink(root/"current"),before)
        self.assertFalse(os.path.lexists(root/"previous"))
        self.assertEqual((service/"run").read_bytes(),run_script)
        self.assertEqual((service/"down").stat().st_ino,mark)
        self.assertEqual(floor.read_text(),"12\n")
        self.assertTrue((root/"generations/v1.0.0-bbbbbbbb").is_dir())

    @unittest.skipUnless(all(shutil.which(n) for n in ("clang","runsv","sv","svlogd")),
                         "actual local compiler and native runit required")
    def test_s13_installer_readback_real_group_skip_and_stopped(self):
        import sys
        release,run,root,floor=self._s13_release_fixture("tunnel-client")
        release(10,"a")
        rel=self.root/"release-s13"
        source=self.root/"inert.c";elf=self.root/"inert"
        source.write_text("#include <unistd.h>\nint main(void){for(;;)pause();}\n")
        subprocess.run([shutil.which("clang"),str(source),"-o",str(elf)],
                       check=True,capture_output=True,timeout=20)
        payload=elf.read_bytes()
        key=self.root/"s13-private.pem"
        helper=INSTALL.parent/"scripts/runit_service.py"
        self._build_signed_component_dir(rel/"tunnel-client","tunnel-client","tunnel-client",
            "tunnel-client-aarch64-linux-android.tar.gz",key,10,"a"*40,
            {"build.json":b'{"upstream_version":"v1.0.0"}\n',"scripts/runit_service.py":helper.read_bytes()},
            payload=payload)
        first=run();self.assertEqual(first.returncode,0,first.stderr)
        worker="termux-shell-mcp";tunnel="termux-shell-tunnel"
        self._build_signed_component_dir(rel/"termux-mcp","termux-mcp",worker,
            worker+"-aarch64-linux-android.tar.gz",key,10,"b"*40,payload=payload)
        installed=self._run_release_install("--components",worker,"--no-services","--no-setup")
        self.assertEqual(installed.returncode,0,installed.stderr)
        prefix_args=[sys.executable,str(helper),"--home",str(self.home),"--prefix",str(self.prefix)]
        sock=self.home/".local/state/codex/services"/worker/"mcp.sock"
        w=subprocess.run([*prefix_args,"--component","mcp/termux-shell","--binary",worker,
             "--service",worker,"enroll","--arg","--unix-socket","--arg",str(sock)],
             capture_output=True,text=True,timeout=15)
        self.assertEqual(w.returncode,0,w.stderr)
        # Real independent worker-only positive: no configured tunnel.
        paths=[self.prefix/"var/service"/name for name in (worker,tunnel)]
        processes=[]
        def start(path):
            processes.append(subprocess.Popen([shutil.which("runsv"),str(path)],cwd=self.root,
                              stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
        def cleanup():
            for proc,path in zip(processes,paths):
                if proc.poll() is None:
                    subprocess.run([shutil.which("sv"),"-w","5","shutdown",str(path)],
                                   capture_output=True,timeout=8)
                proc.wait(timeout=8)
        self.addCleanup(cleanup)
        status=lambda path: subprocess.run([shutil.which("sv"),"status",str(path)],
                                    capture_output=True,text=True,timeout=3).stdout
        start(paths[0])
        deadline=time.monotonic()+15
        while not status(paths[0]).startswith("run:"):
            self.assertLess(time.monotonic(),deadline,"isolated worker startup")
            time.sleep(.04)
        import json
        worker_status=[*prefix_args,"--component","mcp/termux-shell","--binary",worker,
                       "--service",worker,"status"]
        def observe_worker():
            x=subprocess.run(worker_status,env=self.env,capture_output=True,text=True,timeout=15)
            self.assertEqual(x.returncode,0,x.stderr)
            return json.loads(x.stdout)
        initial=observe_worker()
        self.assertEqual(initial["activation_state"],"active")
        self.assertEqual(initial["required_services"],[worker])
        pid=paths[0].joinpath("supervise/pid").read_text()
        actual=self._run_release_install("--components",worker,"--no-setup")
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertIn("already active (verified read-only noop)",actual.stdout)
        self.assertEqual(paths[0].joinpath("supervise/pid").read_text(),pid)
        self.assertFalse(paths[1].exists())
        # Exact V11 configured UDS plan with selected runner but missing tunnel.
        config=self.home/".config/codex/tunnels/termux-shell.yaml"
        config.parent.mkdir(parents=True,mode=0o700)
        config.write_text('mcp:\n  server_urls:\n    - channel: main\n      url: "http://localhost/mcp"\n      unix_socket: "'+str(sock)+'"\n  oauth_discovery: disabled\n  startup_wait_timeout: 30s\n  max_concurrent_requests: 10\n')
        config.chmod(0o600)
        incomplete=observe_worker()
        self.assertEqual(incomplete["activation_state"],"pending_activation")
        self.assertEqual(incomplete["required_services"],sorted([worker,tunnel]))
        self.assertEqual([m["service"] for m in incomplete["group"]],[worker])
        self.assertTrue(incomplete["group"][0]["matched"])
        self.assertFalse(incomplete["running_generation"]["readiness_ok"])
        actual=self._run_release_install("--components",worker,"--no-setup")
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertIn("selection pending",actual.stdout)
        self.assertNotIn("already active",actual.stdout)
        self.assertFalse(paths[1].exists())
        self.assertEqual(paths[0].joinpath("supervise/pid").read_text(),pid)
        print("V11 actual worker-only independent active/skip, then configured missing tunnel pending/no skip; same PID, no enrollment",flush=True)
        t=subprocess.run([*prefix_args,"--component","transport/tunnel-client","--binary","tunnel-client",
             "--service",tunnel,"enroll","--arg","run","--arg","--config","--arg",str(config)],
             capture_output=True,text=True,timeout=15)
        self.assertEqual(t.returncode,0,t.stderr)
        start(paths[1])
        deadline=time.monotonic()+15
        while not all(status(path).startswith("run:") for path in paths):
            self.assertLess(time.monotonic(),deadline,"isolated group startup")
            time.sleep(.04)
        full=observe_worker()
        self.assertEqual(full["activation_state"],"active")
        self.assertEqual(full["required_services"],sorted([worker,tunnel]))
        # Actual ordinary installer re-run, not a test-only status caller.
        previous=os.readlink(root/"current")
        script_ids=[(p.joinpath("run").stat().st_ino,p.joinpath("run").read_bytes()) for p in paths]
        pids=[p.joinpath("supervise/pid").read_text() for p in paths]
        observe=[*prefix_args,"--component","transport/tunnel-client","--binary","tunnel-client",
                 "--service",tunnel,"status"]
        direct=subprocess.run(observe,env=self.env,capture_output=True,text=True,timeout=15)
        self.assertEqual(direct.returncode,0,direct.stderr)
        import json
        self.assertEqual(json.loads(direct.stdout)["activation_state"],"active",direct.stdout)
        actual=self._run_release_install("--components","tunnel-client","--no-setup")
        self.assertEqual(actual.returncode,0,actual.stderr)
        if "already active (verified read-only noop)" not in actual.stdout:
            check=subprocess.run(observe,env=self.env,capture_output=True,text=True,timeout=15)
            print("direct before:",direct.stdout,"after:",check.stdout,check.stderr,
                  "installer stderr:",actual.stderr,flush=True)
        self.assertIn("already active (verified read-only noop)",actual.stdout)
        self.assertEqual([p.joinpath("supervise/pid").read_text() for p in paths],pids)
        # Actual stopped required companion cannot be skipped/started.
        stopped=subprocess.run([shutil.which("sv"),"-w","5","down",str(paths[0])],
                               capture_output=True,text=True,timeout=8)
        self.assertEqual(stopped.returncode,0,stopped.stderr)
        actual=self._run_release_install("--components","tunnel-client","--no-setup")
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertIn("selection pending",actual.stdout)
        self.assertNotIn("already active",actual.stdout)
        self.assertTrue(status(paths[0]).startswith("down:"))
        self.assertEqual(os.readlink(root/"current"),previous)
        self.assertEqual([p.joinpath("run").stat().st_ino for p in paths],[x[0] for x in script_ids])
        self.assertEqual([p.joinpath("run").read_bytes() for p in paths],[x[1] for x in script_ids])
        print("actual signed installer healthy UDS group skip; required stopped companion remains pending, no rebind",flush=True)

    def test_provider_profile_group_signed_installer_path(self):
        import json, shlex, sys
        release, run, root, floor = self._s13_release_fixture("chatgpt-provider")
        rel = self.root / "release-s13"
        # Inert local ELF gives real runit PID/executable evidence without any
        # Provider/account/network activity. Non-serve commands terminate.
        source = self.root / "provider-fixture.c"
        elf = self.root / "provider-fixture"
        source.write_text('#include <unistd.h>\n#include <string.h>\n'
                          'int main(int n,char **a){if(n>1&&!strcmp(a[1],"serve"))'
                          'for(;;)pause();return 2;}\n')
        subprocess.run([shutil.which("clang"), str(source), "-o", str(elf)],
                       check=True, capture_output=True, timeout=20)
        payload = elf.read_bytes()
        key = self.root / "s13-private.pem"
        binary = "chatgpt-provider"
        names = (binary, binary+"-janmori101", binary+"-szob")
        def publish(seq, commit):
            self._build_signed_component_dir(rel/binary, binary, binary,
                binary+"-aarch64-linux-android.tar.gz", key, seq, commit*40,
                payload=payload)
        publish(10, "a")
        first = run()
        self.assertEqual(first.returncode, 0, first.stderr)
        initial_pair = os.readlink(root/"current")
        configs = self.home/".config/codex/providers"
        configs.mkdir(parents=True, mode=0o700)
        paths = [self.prefix/"var/service"/name for name in names]
        for i, (name, path) in enumerate(zip(names, paths)):
            cfg = configs/("chatgpt.toml" if i==0 else name.replace(binary,"chatgpt",1)+".toml")
            cfg.write_text(f'[server]\nbind = "127.0.0.1:{4319+i}"\nstate_dir = "{self.root}/state-{i}"\n'
                           f'[host]\nprofile_dir = "{self.root}/profile-{i}"\n')
            cfg.chmod(0o600)
            args = ["serve"] if i==0 else ["serve","--config",str(cfg)]
            (path/"log").mkdir(parents=True,mode=0o700)
            (path/"run").write_text("#!/bin/sh\nset -eu\nexec 2>&1\nexec "+
                                    shlex.join([str(root/"current"/binary),*args])+"\n")
            logdir = self.home/".local/state/codex/services"/name/"log"
            logdir.mkdir(parents=True,mode=0o700)
            (path/"log/run").write_text("#!/bin/sh\nexec svlogd -tt "+shlex.quote(str(logdir))+"\n")
            (path/"run").chmod(0o700)
            (path/"log/run").chmod(0o700)
        scripts = [(p.joinpath("run").stat().st_ino,p.joinpath("run").read_bytes(),
                    p.joinpath("log/run").stat().st_ino,p.joinpath("log/run").read_bytes())
                   for p in paths]
        def unchanged():
            self.assertEqual(os.readlink(root/"current"),initial_pair)
            self.assertFalse(os.path.lexists(root/"previous"))
            self.assertEqual([(p.joinpath("run").stat().st_ino,p.joinpath("run").read_bytes(),
                               p.joinpath("log/run").stat().st_ino,p.joinpath("log/run").read_bytes())
                              for p in paths],scripts)
        # Actual canonical installer admission must include all three registrations
        # before selecting or publishing; pre-existing generated scripts are exact.
        staged = run()
        self.assertEqual(staged.returncode,0,staged.stderr)
        self.assertIn("selection pending",staged.stdout)
        unchanged()
        processes=[]
        def cleanup():
            for proc,path in zip(processes,paths):
                if proc.poll() is None:
                    subprocess.run([shutil.which("sv"),"-w","5","shutdown",str(path)],
                                   capture_output=True,timeout=8)
                proc.wait(timeout=8)
        self.addCleanup(cleanup)
        for path in paths:
            processes.append(subprocess.Popen([shutil.which("runsv"),str(path)],cwd=self.root,
                stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL))
        def status(path):
            return subprocess.run([shutil.which("sv"),"status",str(path)],
                capture_output=True,text=True,timeout=3).stdout
        deadline=time.monotonic()+15
        while not all(status(path).startswith("run:") for path in paths):
            self.assertLess(time.monotonic(),deadline,"isolated three-profile startup")
            time.sleep(.04)
        helper=INSTALL.parent/"scripts/runit_service.py"
        args=[sys.executable,str(helper),"--home",str(self.home),"--prefix",str(self.prefix),
              "--component","providers/chatgpt","--binary",binary,"--service",binary,"status"]
        def observe():
            x=subprocess.run(args,env=self.env,capture_output=True,text=True,timeout=20)
            self.assertEqual(x.returncode,0,x.stderr)
            return json.loads(x.stdout)
        readback=observe()
        self.assertEqual(readback["activation_state"],"active")
        self.assertEqual(readback["required_services"],sorted(names))
        self.assertTrue(all(m["matched"] for m in readback["group"]))
        pids=[p.joinpath("supervise/pid").read_text() for p in paths]
        actual=self._run_release_install("--components",binary,"--no-setup")
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertIn("already active (verified read-only noop)",actual.stdout)
        self.assertEqual([p.joinpath("supervise/pid").read_text() for p in paths],pids)
        stopped=subprocess.run([shutil.which("sv"),"-w","5","down",str(paths[-1])],
                               capture_output=True,timeout=8)
        self.assertEqual(stopped.returncode,0,stopped.stderr)
        actual=self._run_release_install("--components",binary,"--no-setup")
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertIn("selection pending",actual.stdout)
        self.assertNotIn("already active",actual.stdout)
        self.assertTrue(status(paths[-1]).startswith("down:"))
        unchanged()
        self.assertEqual([p.joinpath("supervise/pid").read_text() for p in paths[:2]],pids[:2])
        # Higher signed release is stage-only in an enrolled group. A malformed
        # member must fail before the component floor/generation or pair changes.
        publish(11,"b")
        member_cfg=configs/"chatgpt-szob.toml"
        saved=self.root/"saved-config"
        member_cfg.rename(saved)
        try:
            denied=run()
            self.assertNotEqual(denied.returncode,0,denied.stdout)
            self.assertEqual(floor.read_text(),"10\n")
            self.assertFalse((root/"generations/0.1.0-bbbbbbbb").exists())
            unchanged()
        finally:
            saved.rename(member_cfg)
        actual=run()
        self.assertEqual(actual.returncode,0,actual.stderr)
        self.assertIn("selection pending",actual.stdout)
        self.assertEqual(floor.read_text(),"11\n")
        self.assertTrue((root/"generations/0.1.0-bbbbbbbb").is_dir())
        unchanged()
        print("actual signed canonical installer: all 3 Provider members, active exact noop, stopped companion pending, missing config preeffect refusal, higher stage-only",flush=True)

    def _gnu_signed_fixture(self, *, retirement=False):
        """Use the real standalone installer and the helper in its signed tunnel."""
        import json
        import runpy
        import sys
        rel = self.root / "gnu-release"
        priv, pub, pin = self._gen_key("gnu")
        remote = self.root / "standalone-install.sh"
        shutil.copyfile(INSTALL, remote)
        remote.chmod(0o700)
        self._build_signed_release_dir(rel / "wrapper", priv, 2, self.new.read_bytes(), installer=remote)
        components = {
            "tunnel-client": ("transport/tunnel-client", 5, {
                "build.json": b'{"upstream_version":"v0.0.22"}\n',
                "LICENSE": b"fixture\n",
                "scripts/runit_service.py": (INSTALL.parent / "scripts/runit_service.py").read_bytes(),
            }),
            "codex-ext": ("ext", 11, {}),
            "chatgpt-provider": ("providers/chatgpt", 12, {
                "host/manager.py": b"#!/usr/bin/env python3\n",
                "host/openai-apt-keyring.gpg": b"fixture\n",
            }),
            **{f"termux-{n}-mcp": (f"mcp/termux-{n}", 8, {})
               for n in ("shell", "codex", "chatgpt")},
        }
        commit = "b" * 40
        sign_release = runpy.run_path(str(Path(__file__).with_name("release_sign.py")))["sign_release"]
        grouped = rel / "termux-mcp"
        grouped.mkdir()
        mcp_files = []
        for binary, (_, seq, extras) in components.items():
            name = binary + "-aarch64-linux-android.tar.gz"
            reader = b'#!/bin/sh\n[ "$1" = binding-reader-level ] || exit 2\necho 2\n'
            self._build_signed_component_dir(rel / binary, binary, binary, name, priv,
                                             seq, commit, extras, producer_root=True,
                                             payload=reader if retirement and binary == "chatgpt-provider" else None)
            if binary.endswith("-mcp"):
                for asset in (name, name + ".sha256"):
                    shutil.move(rel / binary / asset, grouped / asset)
                mcp_files.append(name)
        sign_release(component="termux-mcp", sequence=8, commit=commit, dist=grouped,
                     files=mcp_files, private_key=priv)
        # Strict local fixture routing; never run curl against a real endpoint.
        curl = self.shims / "curl"
        curl.write_text(f"""#!{sys.executable}
import pathlib, shutil, sys
args = iter(sys.argv[1:])
out = url = None
for arg in args:
    if arg == '--output':
        out = next(args)
    elif arg in ('--proto','--proto-redir','--connect-timeout','--max-time','--max-filesize'):
        next(args)
    elif arg.startswith('-'):
        continue
    elif url is None:
        url = arg
    else:
        sys.exit(99)
prefix = 'https://github.com/humtr/codex/releases/download/'
if not out or not url or not url.startswith(prefix):
    sys.exit(99)
parts = url[len(prefix):].split('/')
if len(parts) != 2 or parts[0] not in {set(components) | {'wrapper', 'termux-mcp'}!r}:
    sys.exit(99)
tag, name = parts
if name in ('', '.', '..') or not all(c.isascii() and (c.isalnum() or c in '._-') for c in name):
    sys.exit(99)
source = pathlib.Path({str(rel)!r}) / tag / name
if not source.is_file() or source.is_symlink():
    sys.exit(22)
shutil.copyfile(source, out)
""")
        curl.chmod(0o700)
        service_log = self.root / "service-called"
        for tool in ("sv", "runsv", "runsvdir", "sv-enable", "sv-disable"):
            script = self.shims / tool
            script.write_text(f"#!/bin/sh\nprintf '%s\\n' service >> '{service_log}'\nexit 98\n")
            script.chmod(0o700)
        self.env = {k: self.env[k] for k in ("HOME", "PREFIX", "TMPDIR", "CODEX_HOME",
                                            "PATH", "TEST_REAL_TOOLS", "TEST_HOOK")}
        self.env.update(LANG="C", PYTHONDONTWRITEBYTECODE="1", CODEX_DISABLE_UPDATE_PROMPT="1")
        def run(*args):
            return subprocess.run(
                ["/bin/sh", str(remote), "--prefix", str(self.prefix), "--release", "wrapper",
                 "--skip-upstream", "--no-services", "--no-setup", "--require-signed",
                 "--verify-key", str(pub), "--key-sha256", pin, *args],
                env=self.env, cwd=self.root, capture_output=True, text=True, timeout=120)

        def assert_no_services():
            self.assertFalse(service_log.exists())
            self.assertFalse((self.prefix / "var/service").exists())

        def assert_installed(binary):
            component, seq, _ = components[binary]
            version = ("v0.0.22" if binary == "tunnel-client" else "0.1.0") + "-bbbbbbbb"
            if binary.endswith("-mcp"):
                version += "-8"
            root = self.home / ".local/lib/codex" / component
            self.assertEqual(os.readlink(root / "current"), "generations/" + version)
            self.assertFalse(os.path.lexists(root / "previous"))
            floor = self.home / ".local/share/codex/components" / (binary + ".sequence")
            self.assertEqual(floor.read_text(), str(seq) + "\n")
            selected = root / "current"
            archive = binary + "-aarch64-linux-android.tar.gz"
            source = rel / ("termux-mcp" if binary.endswith("-mcp") else binary) / archive
            self.assertEqual(hashlib.sha256((selected / "signed" / archive).read_bytes()).hexdigest(),
                             hashlib.sha256(source.read_bytes()).hexdigest())
            helper = self.home / ".local/lib/codex/transport/tunnel-client/current/scripts/runit_service.py"
            self.assertEqual(helper.read_bytes(), (INSTALL.parent / "scripts/runit_service.py").read_bytes())
            service = "termux-shell-tunnel" if binary == "tunnel-client" else binary
            status = subprocess.run([sys.executable, str(helper), "--home", str(self.home),
                                     "--prefix", str(self.prefix), "--component", component,
                                     "--binary", binary, "--service", service, "status"],
                                    env=self.env, cwd=self.root, capture_output=True, text=True, timeout=30)
            self.assertEqual(status.returncode, 0, status.stderr)
            record = json.loads(status.stdout)
            self.assertEqual(record["activation_state"], "not_enrolled")
            self.assertEqual(record["selected_generation"]["version"], version)
            self.assertTrue(record["selected_generation"]["valid"])
            self.assertIsNone(record["running_generation"]["version"])
            if binary == "codex-ext":
                self.assertEqual((self.prefix / "bin/codex-ext").read_bytes(), (selected / binary).read_bytes())
                self.assertEqual(os.readlink(self.prefix / "bin/cdx"), "codex-ext")

        return rel, priv, components, mcp_files, sign_release, run, assert_installed, assert_no_services

    def _first_epoch_fixture(self, *, expanded_inventory=False, prepare_missing_lock=False):
        """Fixture keys, actual installer owner, actual isolated native receivers."""
        import importlib.util, json, shlex, sys
        rel, priv, components, mcp_files, sign_release, run, _, _ = self._gnu_signed_fixture(retirement=True)
        original = run("--all")
        self.assertEqual(original.returncode, 0, original.stderr)
        spec = importlib.util.spec_from_file_location("epoch_supervisor", INSTALL.parent / "scripts/runit_service.py")
        rs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(rs)
        spec = importlib.util.spec_from_file_location("epoch_signer", Path(__file__).with_name("release_sign.py"))
        signing = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(signing)
        key = self.home / ".local/lib/codex/wrapper/release-public-key.pem"
        digest = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
        tags = ("wrapper", "chatgpt-provider", "codex-ext", "tunnel-client", "termux-mcp")
        packet = self.root / "epoch-packet"
        packet.mkdir(mode=0o700)
        def v1(directory):
            sums, sig = directory / "SHA256SUMS", directory / "SHA256SUMS.sig"
            sums.write_bytes(sums.read_bytes().replace(b"codex-release-sums-v2", b"codex-release-sums-v1"))
            signing.sign_ed25519_file("openssl", priv, sums, sig)
        def capture(epoch):
            result = {}
            for number, tag in enumerate(tags, 1):
                directory = packet / epoch / tag
                directory.mkdir(parents=True, mode=0o700)
                files = sorted(p for p in (rel / tag).iterdir() if p.is_file())
                for source in files:
                    shutil.copyfile(source, directory / source.name)
                    (directory / source.name).chmod(0o600)
                manifest = signing._parse_sums((directory / "SHA256SUMS").read_bytes(),
                                               "codex-release-sums-" + ("v1" if epoch == "old" else "v2"))
                result[tag] = {"id": number, "ref": manifest["commit"], "sequence": manifest["sequence"],
                    "assets": {p.name: {"id": number * 100 + i, "sha256": digest(directory / p.name)}
                               for i, p in enumerate(files, 1)}}
            return result
        for tag in tags:
            v1(rel / tag)
        old_public = capture("old")
        scopes, supervisors = {}, {}
        roots = self.home / ".local/lib/codex"
        for binary, (component, sequence, extras) in components.items():
            root = roots / component
            version = os.readlink(root / "current").split("/")[-1]
            current = root / "generations" / version
            tag = "termux-mcp" if binary.endswith("-mcp") else binary
            archive = binary + "-aarch64-linux-android.tar.gz"
            for name in ("SHA256SUMS", "SHA256SUMS.sig"):
                shutil.copyfile(packet / "old" / tag / name, current / "signed" / name)
            # One metadata-only original previous per root, including the
            # historical singleton MCP naming, with no original archive.
            prior_version = ("v0.0.22" if binary == "tunnel-client" else "0.1.0") + "-dddddddd"
            prior = root / "generations" / prior_version
            (prior / "signed").mkdir(parents=True, mode=0o700)
            shutil.copyfile(packet / "old" / tag / archive, prior / "signed" / archive)
            sign_release(component=binary, sequence=1, commit="d" * 40,
                         dist=prior / "signed", files=[archive], private_key=priv)
            v1(prior / "signed")
            (prior / "signed" / archive).unlink()
            (prior / "historical-bytes").write_bytes(b"preserve exactly; not an executable proof")
            (root / "previous").symlink_to("generations/" + prior_version)
            (current / "signed" / archive).unlink()
            def entry(path, tag):
                signed = path / "signed"
                m = rs._verified_release_manifest(self.home, signed, tag, predecessor=True)
                return {"inode": list(rs.identity(path.stat())), "sequence": m["sequence"],
                        "commit": m["commit"], "manifest": m["manifest"], "signature": m["signature"],
                        "key": m["key"], "archive": m["files"][archive], "tag": m["tag"]}
            scope = {"old_floor": sequence, "current": version, "previous": prior_version,
                     "entries": {version: entry(current, tag), prior_version: entry(prior, binary)},
                     "original": f"old/{tag}/{archive}", "domain": None,
                     "ext_alias": list(rs.identity((self.prefix / "bin/cdx").lstat())) if component == "ext" else None}
            if expanded_inventory:
                # Match V7's finite 23-directory shape: six active originals,
                # six previous and eleven noncurrent histories (seven historical
                # singleton MCP manifests). All history remains metadata-only.
                extra = {"codex-ext": 2, "chatgpt-provider": 3, "tunnel-client": 2,
                         "termux-shell-mcp": 1, "termux-codex-mcp": 2,
                         "termux-chatgpt-mcp": 1}[binary]
                for number in range(2, 2 + extra):
                    old_commit = f"{number:08x}" + "e" * 32
                    old_version = ("v0.0.21" if binary == "tunnel-client" else "0.1.0") + "-" + old_commit[:8]
                    history = root / "generations" / old_version
                    (history / "signed").mkdir(parents=True, mode=0o700)
                    shutil.copyfile(packet / "old" / tag / archive, history / "signed" / archive)
                    sign_release(component=binary, sequence=number, commit=old_commit,
                                 dist=history / "signed", files=[archive], private_key=priv)
                    v1(history / "signed")
                    (history / "signed" / archive).unlink()
                    (history / "historical-bytes").write_bytes(("original history " + old_version).encode())
                    scope["entries"][old_version] = entry(history, binary)
            scopes[component] = scope
            service = "termux-shell-tunnel" if binary == "tunnel-client" else binary
            companions = ["chatgpt-provider-janmori101", "chatgpt-provider-szob"] if binary == "chatgpt-provider" else []
            supervisors[component] = rs.ServiceSupervisor(home=self.home, prefix=self.prefix, component=component,
                                                         binary_name=binary, service_name=service,
                                                         companion_services=companions)
            with self.assertRaises(rs.SupervisionError):
                rs.artifact_identity(self.home, current, component, binary,
                                     archive_source=packet / "old" / tag / archive)
        # Build the exact generated registration shape and let actual isolated
        # runsv receivers create and settle native lock/FIFO state.
        services = {}
        for short in ("termux-shell", "termux-codex", "termux-chatgpt"):
            worker, tunnel = short + "-mcp", short + "-tunnel"
            socket = self.home / ".local/state/codex/services" / worker / "mcp.sock"
            config = self.home / ".config/codex/tunnels" / (short + ".yaml")
            config.parent.mkdir(parents=True, exist_ok=True)
            config.write_text('mcp:\n  server_urls:\n    - channel: main\n      url: "http://localhost/mcp"\n      unix_socket: "' + str(socket) + '"\n  oauth_discovery: disabled\n  startup_wait_timeout: 30s\n  max_concurrent_requests: 10\n')
            config.chmod(0o600)
            services[worker] = (roots / "mcp" / short / "current" / worker, ["--unix-socket", str(socket)])
            services[tunnel] = (roots / "transport/tunnel-client/current/tunnel-client",
                                ["run", "--admin-ui.codex-enabled=false", "--config", str(config)])
        for i, suffix in enumerate(("", "-janmori101", "-szob")):
            name = "chatgpt-provider" + suffix
            config = self.home / ".config/codex/providers" / ("chatgpt" + suffix + ".toml")
            config.parent.mkdir(parents=True, exist_ok=True)
            config.write_text(f'[server]\nbind = "127.0.0.1:{4319+i}"\nstate_dir = "{self.root}/state-{i}"\n'
                              f'[host]\nprofile_dir = "{self.root}/profile-{i}"\n')
            config.chmod(0o600)
            services[name] = (roots / "providers/chatgpt/current/chatgpt-provider",
                              ["serve"] if not suffix else ["serve", "--config", str(config)])
        for name, (image, args) in services.items():
            path = self.prefix / "var/service" / (".codex-offline-" + name)
            (path / "log").mkdir(parents=True, mode=0o700)
            log = self.home / ".local/state/codex/services" / name / "log"
            log.mkdir(parents=True, mode=0o700)
            (path / "run").write_text("#!/bin/sh\nset -eu\nexec 2>&1\nexec " + shlex.join([str(image), *args]) + "\n")
            (path / "log/run").write_text("#!/bin/sh\nexec svlogd -tt " + shlex.quote(str(log)) + "\n")
            (path / "run").chmod(0o700)
            (path / "log/run").chmod(0o700)
            (path / "down").touch(mode=0o600)
            proc = subprocess.Popen([shutil.which("runsv"), str(path)], cwd=self.root,
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                deadline = time.monotonic() + 12
                while True:
                    out = subprocess.run([shutil.which("sv"), "status", str(path)], capture_output=True, text=True)
                    if out.stdout.startswith("down:"):
                        break
                    self.assertLess(time.monotonic(), deadline, "isolated native receiver startup")
                    time.sleep(.04)
                stopped = subprocess.run([shutil.which("sv"), "-w", "5", "shutdown", str(path)],
                                         capture_output=True, timeout=8)
                self.assertEqual(stopped.returncode, 0, stopped.stderr)
                proc.wait(timeout=8)
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=8)
        for component, sup in supervisors.items():
            with sup._activation_lock() as check:
                with sup._offline_domain(check) as (verify, domain):
                    scopes[component]["domain"] = domain
        ext = supervisors["ext"]
        lock = ext.comp_root / ".activation.lock"
        if prepare_missing_lock:
            lock.unlink()
            scopes["ext"]["domain"]["roots"][str(ext.comp_root)][1] = None
        wrapper_old = digest(self.prefix / "bin/codex")
        # Retain exact fixture public v1 originals outside the release tree.
        for tag in tags:
            shutil.rmtree(rel / tag)
        new_commit = "c" * 40
        new_payload = self.new.read_bytes() + b"\n# exact first-epoch successor\n"
        self._build_signed_release_dir(rel / "wrapper", priv, 3, new_payload,
                                       installer=INSTALL, commit=new_commit)
        (rel / "termux-mcp").mkdir()
        for binary, (_, sequence, extras) in components.items():
            archive = binary + "-aarch64-linux-android.tar.gz"
            # Old singleton fixture directories were left by the grouped producer.
            if (rel / binary).exists():
                shutil.rmtree(rel / binary)
            reader = b'#!/bin/sh\n[ "$1" = binding-reader-level ] || exit 2\necho 3\n'
            self._build_signed_component_dir(rel / binary, binary, binary, archive, priv,
                sequence + 1, new_commit, extras, producer_root=True,
                payload=reader if binary == "chatgpt-provider" else None)
            if binary.endswith("-mcp"):
                for name in (archive, archive + ".sha256"):
                    shutil.move(rel / binary / name, rel / "termux-mcp" / name)
        sign_release(component="termux-mcp", sequence=9, commit=new_commit,
                     dist=rel / "termux-mcp", files=mcp_files, private_key=priv)
        new_public = capture("new")
        upstream = self.home / ".local/share/codex/wrapper/activation-state"
        data = {"repo": "humtr/codex", "home": str(self.home), "prefix": str(self.prefix),
                "key": digest(key), "commit": new_commit, "public": {"old": old_public, "new": new_public},
                "wrapper": {"old_floor": 2, "old_binary": wrapper_old,
                            "new_binary": hashlib.sha256(new_payload).hexdigest(),
                            "upstream": digest(upstream) if upstream.exists() else "none",
                            "original": {"path": "old/wrapper",
                                         "assets": {name: v["sha256"] for name, v in old_public["wrapper"]["assets"].items()}}},
                "components": scopes}
        document = packet / "packet.json"
        document.write_text(json.dumps(data, sort_keys=True) + "\n")
        document.chmod(0o600)
        approved = packet.with_name(digest(document))
        packet.rename(approved)
        def invoke(*extra, fault="", selection=("--all",), packet_path=None):
            return subprocess.run(["/bin/sh", str(INSTALL), "--prefix", str(self.prefix), "--release", "wrapper",
                 "--skip-upstream", "--no-services", "--no-setup", "--require-signed", "--key-sha256", digest(key),
                 *selection, "--retire-legacy", str(packet_path or approved), *extra],
                 env=dict(self.env, EPOCH_TEST_FAULT=fault), cwd=self.root,
                 capture_output=True, text=True, timeout=240)
        if prepare_missing_lock:
            draft = approved
            original_packet = (draft / "packet.json").read_bytes()
            before = self._gnu_component_snapshot(components)
            # A draft is not an approved transition. No lock creation on normal preflight.
            result = invoke()
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertFalse(lock.exists())
            self.assertEqual(self._gnu_component_snapshot(components), before)
            # Refuse arbitrary adoption even with explicit preparation.
            lock.touch(mode=0o600)
            foreign = self._gnu_component_snapshot(components)
            result = invoke("--prepare-retire-legacy-lock")
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertEqual(self._gnu_component_snapshot(components), foreign)
            lock.unlink()
            # Keep generation/entry identities but replace the root itself.
            # The draft must not grant creation in a new root.
            old_root = self.root / "original-ext-root"
            ext.comp_root.rename(old_root)
            ext.comp_root.mkdir(mode=old_root.stat().st_mode & 0o777)
            for child in old_root.iterdir():
                child.rename(ext.comp_root / child.name)
            try:
                replaced_root = self._gnu_component_snapshot(components)
                result = invoke("--prepare-retire-legacy-lock")
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("original Ext is not eligible", result.stderr)
                self.assertFalse(lock.exists())
                self.assertEqual(self._gnu_component_snapshot(components), replaced_root)
            finally:
                for child in ext.comp_root.iterdir():
                    child.rename(old_root / child.name)
                ext.comp_root.rmdir()
                old_root.rename(ext.comp_root)
            result = invoke("--prepare-retire-legacy-lock")
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            # The installer prints ordinary progress before the helper's JSON.
            observed, _ = json.JSONDecoder().raw_decode(result.stdout[result.stdout.index('{\n  "domain"'):])
            self.assertEqual(observed["phase"], "prepare-lock")
            domain = observed["domain"]
            with ext._activation_lock() as check:
                with ext._offline_domain(check) as (verify, actual):
                    self.assertEqual(actual, domain)
                    verify()
            self.assertEqual(domain["roots"][str(ext.comp_root)][1][1:3], list(rs.identity(lock.stat())))
            after = self._gnu_component_snapshot(components)
            self.assertEqual({k:v for k,v in after.items() if k != str(lock)}, before)
            self.assertEqual(digest(self.prefix / "bin/codex"), wrapper_old)
            self.assertEqual((self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(), "2")
            self.assertFalse((self.home / ".local/state/codex/retired-signed-v1").exists())
            self.assertEqual((draft / "packet.json").read_bytes(), original_packet)
            repeated = invoke("--prepare-retire-legacy-lock", packet_path=draft)
            self.assertNotEqual(repeated.returncode, 0, repeated.stdout)
            self.assertEqual(self._gnu_component_snapshot(components), after)
            # Test operator's independent approval: preserve draft, make a new
            # immutable packet containing the exact lock identity before effects.
            data["components"]["ext"]["domain"] = domain
            final = self.root / "approved-epoch"
            shutil.copytree(draft, final)
            document = final / "packet.json"
            document.write_text(json.dumps(data, sort_keys=True) + "\n")
            approved = final.with_name(digest(document))
            final.rename(approved)
            self.assertEqual((draft / "packet.json").read_bytes(), original_packet)
            print("OBSERVED owner-exclusive absent Ext lock preparation; draft/adoption refused; exact approved identity", flush=True)
        return rs, rel, components, supervisors, data, approved, invoke

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_ext_creation_bound_to_approved_root(self):
        import copy
        rs, rel, components, sups, data, packet, invoke = self._first_epoch_fixture()
        ext = sups["ext"]
        root = ext.comp_root
        lock = root / ".activation.lock"
        lock.unlink()
        scope = data["components"]["ext"]
        scope["domain"]["roots"][str(root)][1] = None
        scope["target"] = {"generation": "0.1.0-cccccccc", "sequence": data["public"]["new"]["codex-ext"]["sequence"]}
        scope["archive_source"] = packet / scope["original"]
        ext._retirement_scope = scope
        self.assertTrue(ext._retirement_state()["initial"])
        self.assertEqual(ext._selection_domain({}, absent_ext_lock=True), scope["domain"])
        baseline = self._gnu_component_snapshot(components)
        original_id = rs.identity(root.stat())
        original = self.root / "retained-original-ext-root"
        original_open, original_fsync = os.open, os.fsync
        def replace_root():
            root.rename(original)
            root.mkdir(mode=original.stat().st_mode & 0o777)
            for child in list(original.iterdir()):
                child.rename(root / child.name)
        def restore_root():
            for child in list(root.iterdir()):
                child.rename(original / child.name)
            root.rmdir()
            original.rename(root)
        def unchanged():
            after = self._gnu_component_snapshot(components)
            self.assertEqual({k:v for k,v in after.items() if k not in (str(root), str(lock))},
                             {k:v for k,v in baseline.items() if k not in (str(root), str(lock))})
        with self.assertRaisesRegex(rs.SupervisionError, "approved Ext root identity changed"):
            ext._prepare_retirement_lock(replace_root)
        self.assertNotEqual(rs.identity(root.stat()), original_id)
        self.assertFalse(lock.exists())
        self.assertFalse((original / lock.name).exists())
        unchanged()
        restore_root()
        print("OBSERVED exact V14 owner-callback root replacement: neither root receives lock")
        for boundary in ("syscall", "concurrent", "interrupted"):
            with self.subTest(boundary=boundary):
                called = []
                synced = []
                def open_hook(path, flags, mode=0o777, *, dir_fd=None):
                    if flags & os.O_EXCL and Path(path).name == lock.name:
                        called.append(dir_fd)
                        self.assertIsNotNone(dir_fd)
                        self.assertEqual(rs.identity(os.fstat(dir_fd)), original_id)
                        if boundary == "syscall":
                            replace_root()
                        elif boundary == "concurrent":
                            fd = original_open(lock.name, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600, dir_fd=dir_fd)
                            os.write(fd, b"foreign")
                            os.close(fd)
                    return original_open(path, flags, mode, dir_fd=dir_fd)
                def fsync_hook(fd):
                    synced.append(rs.identity(os.fstat(fd)))
                    if boundary == "interrupted" and lock.exists() and rs.identity(os.fstat(fd)) == rs.identity(lock.stat()):
                        raise OSError("injected uncertain fsync")
                    return original_fsync(fd)
                with mock.patch.object(rs.os, "open", side_effect=open_hook), mock.patch.object(rs.os, "fsync", side_effect=fsync_hook):
                    if boundary == "concurrent":
                        with self.assertRaises(FileExistsError):
                            ext._prepare_retirement_lock(lambda: None)
                    else:
                        with self.assertRaisesRegex(rs.SupervisionError, "original-owner reconciliation required") as result:
                            ext._prepare_retirement_lock(lambda: None)
                self.assertEqual(len(called), 1)
                unchanged()
                if boundary == "syscall":
                    self.assertFalse(lock.exists())
                    retained = original / lock.name
                    self.assertTrue(retained.is_file())
                    self.assertIn(original_id, synced)
                    self.assertIn(rs.identity(retained.stat()), synced)
                    self.assertIn(str(original_id), str(result.exception))
                    self.assertIn(str(rs.identity(retained.stat())), str(result.exception))
                    with self.assertRaises(rs.SupervisionError):
                        ext._prepare_retirement_lock(lambda: None)
                    self.assertFalse(lock.exists())
                    restore_root()
                else:
                    self.assertTrue(lock.is_file())
                    if boundary == "concurrent":
                        self.assertEqual(lock.read_bytes(), b"foreign")
                retained_id = rs.identity(lock.stat())
                with self.assertRaises(rs.SupervisionError):
                    ext._prepare_retirement_lock(lambda: None)
                self.assertEqual(rs.identity(lock.stat()), retained_id)
                # Fixture-only original owner reconciliation, never production cleanup.
                lock.unlink()
                self.assertEqual(ext._selection_domain({}, absent_ext_lock=True), scope["domain"])
                print("OBSERVED", boundary, "refusal; no replacement-root effect or adoption")
        prepared = ext._prepare_retirement_lock(lambda: None)
        self.assertEqual(prepared["roots"][str(root)][1][1:3], list(rs.identity(lock.stat())))
        unchanged()
        with self.assertRaises(rs.SupervisionError):
            ext._prepare_retirement_lock(lambda: None)
        ext._retirement_scope = dict(scope, domain=copy.deepcopy(prepared))
        with ext._retirement_locked(lambda: None) as (verify, domain):
            self.assertEqual(domain, prepared)
            verify()
        print("OBSERVED initial absent preparation and exact separately approved lock retry")

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_complete_signed_native_group(self):
        import stat
        rs, rel, components, supervisors, data, packet, invoke = self._first_epoch_fixture(expanded_inventory=True, prepare_missing_lock=True)
        self.assertEqual(sum(len(s["entries"]) for s in data["components"].values()), 23)
        before = self._gnu_component_snapshot(components)
        old_wrapper = (self.prefix / "bin/codex").read_bytes()
        # Reject changed fetched bytes and a partial/duplicate component set
        # before any Wrapper or component effect.
        asset = rel / "termux-mcp/termux-chatgpt-mcp-aarch64-linux-android.tar.gz"
        saved = asset.read_bytes()
        asset.write_bytes(saved + b"bad")
        refused = invoke()
        self.assertNotEqual(refused.returncode, 0, refused.stdout)
        self.assertEqual(self._gnu_component_snapshot(components), before)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), old_wrapper)
        asset.write_bytes(saved)
        for selection in (("--components", "codex-ext"), ("--components", ",".join([*components, "codex-ext"]))):
            refused = invoke(selection=selection)
            self.assertNotEqual(refused.returncode, 0, refused.stdout)
            self.assertEqual(self._gnu_component_snapshot(components), before)
        lock = supervisors["ext"].comp_root / ".activation.lock"
        original_lock = self.root / "exact-ext-lock"
        def replaced_lock_refused():
            lock.rename(original_lock)
            try:
                lock.touch(mode=0o600)
                self.assertNotEqual(lock.stat().st_ino, original_lock.stat().st_ino)
                replaced = self._gnu_component_snapshot(components)
                wrapper_floor = self.home / ".local/share/codex/wrapper/release-sequence"
                wrapper = self.prefix / "bin/codex"
                original = (wrapper.read_bytes(), wrapper_floor.read_bytes())
                custody = self.home / ".local/state/codex/retired-signed-v1"
                def custody_snapshot():
                    return {str(p): (p.lstat().st_ino, p.lstat().st_mode,
                                     hashlib.sha256(p.read_bytes()).hexdigest() if p.is_file() else None)
                            for p in custody.rglob("*")}
                retained = custody_snapshot()
                refusal = invoke()
                self.assertNotEqual(refusal.returncode, 0, refusal.stdout)
                self.assertIn("first-epoch originating native/root domain differs", refusal.stderr)
                self.assertEqual(self._gnu_component_snapshot(components), replaced)
                self.assertEqual((wrapper.read_bytes(), wrapper_floor.read_bytes()), original)
                self.assertEqual(custody_snapshot(), retained)
            finally:
                lock.unlink()
                original_lock.rename(lock)
        replaced_lock_refused()
        actual = invoke(selection=("--components", ",".join(components)))
        self.assertEqual(actual.returncode, 0, actual.stdout + actual.stderr)
        self.assertIn("all nine registrations remain offline", actual.stdout)
        for component, sup in supervisors.items():
            scope = data["components"][component]
            pair = sup._pair()
            self.assertIsNone(pair["previous"])
            self.assertEqual(pair["current"]["artifact"]["commit"], data["commit"])
            custody = sup._retirement_custody()
            self.assertEqual(set(p.name for p in custody.iterdir()), set(scope["entries"]))
            for version, entry in scope["entries"].items():
                self.assertEqual(list(rs.identity((custody / version).stat())), entry["inode"])
                source = sup.generation_dir(version)
                for path, original in before.items():
                    if path == str(source) or path.startswith(str(source) + "/"):
                        destination = custody / version / Path(path).relative_to(source)
                        meta = destination.lstat()
                        value = (os.readlink(destination) if stat.S_ISLNK(meta.st_mode) else
                                 hashlib.sha256(destination.read_bytes()).hexdigest() if stat.S_ISREG(meta.st_mode) else None)
                        self.assertEqual((meta.st_ino, meta.st_mode, value), original, str(destination))
            archive = custody / scope["current"] / "signed" / (sup.binary_name + "-aarch64-linux-android.tar.gz")
            self.assertEqual(hashlib.sha256(archive.read_bytes()).hexdigest(),
                             scope["entries"][scope["current"]]["archive"])
            self.assertEqual(len(sup._public_inventory()[0]), 1)
            self.assertFalse(rs.exists(sup._admission_stage()))
            self.assertFalse(rs.exists(sup.comp_root / ".selection-intent.json"))
        after = self._gnu_component_snapshot(components)
        complete = invoke()
        self.assertEqual(complete.returncode, 0, complete.stdout + complete.stderr)
        self.assertIn("already complete (read-only)", complete.stdout)
        self.assertEqual(self._gnu_component_snapshot(components), after)
        replaced_lock_refused()
        self.assertEqual(self._gnu_component_snapshot(components), after)
        self.assertFalse((self.root / "service-called").exists())
        print("OBSERVED replacement lock refused before effects and after intent clear/complete; exact retry", flush=True)
        print("OBSERVED 23 original directories, exact inode/file custody, six original archives, nine offline registrations, explicit complete CSV and read-only retry", flush=True)

    def _first_epoch_preflight_refusals(self, group):
        import json
        rs, rel, components, supervisors, data, packet, invoke = self._first_epoch_fixture()
        root = supervisors["providers/chatgpt"]
        scope = data["components"][root.component]
        current = root.generation_dir(scope["current"])
        history = root.generation_dir(scope["previous"])
        floor = self.home / ".local/share/codex/components/chatgpt-provider.sequence"
        wrapper = self.prefix / "bin/codex"
        original_wrapper = wrapper.read_bytes()
        initial = self._gnu_component_snapshot(components)
        reasons = {"aliased packet": "retirement packet path must be canonical",
                   "unsupported upstream": "retirement requires explicit signed full offline release install",
                   "alternate key": "retirement requires explicit signed full offline release install",
                   "changed packet digest": "retirement input differs",
                   "above approved floor": "sequence rollback rejected",
                   "equal floor without stage": "unproved first-epoch floor",
                   "forged current executable": "public generation binary mismatch",
                   "invalid history signature": "untrusted artifact signature",
                   "changed original archive": "retirement input differs",
                   "unknown public generation": "unknown, missing or duplicate legacy custody",
                   "duplicate custody": "unknown, missing or duplicate legacy custody",
                   "changed original config": "first-epoch originating native/root domain differs",
                   "mixed native visibility": "mixed visible and hidden Provider group",
                   "foreign intent": "unexpected first-epoch interrupted selection state"}
        def refuse(label, *args, **kw):
            observed = self._gnu_component_snapshot(components)
            result = invoke(*args, **kw)
            self.assertNotEqual(result.returncode, 0, label + result.stdout)
            self.assertIn(reasons[label], result.stderr + result.stdout, label)
            self.assertEqual(wrapper.read_bytes(), original_wrapper, label)
            self.assertEqual(self._gnu_component_snapshot(components), observed, label)
            self.assertFalse((self.root / "service-called").exists())
            print("REFUSED", label, (result.stderr + result.stdout).splitlines()[-2:], flush=True)
        def mutate_file(path, content, label):
            old = path.read_bytes()
            try:
                path.write_bytes(content)
                refuse(label)
            finally:
                path.write_bytes(old)
        if group == "authority":
            alias = self.root / "packet-alias"
            alias.symlink_to(packet)
            refuse("aliased packet", packet_path=alias)
            refuse("unsupported upstream", "--version", "0.174.0")
            refuse("alternate key", "--verify-key", str(self.root / "gnu.pub.pem"))
            mutate_file(packet / "packet.json", (packet / "packet.json").read_bytes() + b" ", "changed packet digest")
            archive = packet / scope["original"]
            mutate_file(archive, archive.read_bytes() + b"bad", "changed original archive")
        elif group == "inventory":
            mutate_file(floor, b"2147483647\n", "above approved floor")
            mutate_file(floor, (str(data["public"]["new"]["chatgpt-provider"]["sequence"]) + "\n").encode(),
                        "equal floor without stage")
            mutate_file(current / root.binary_name, b"#!/bin/sh\nexit 0\n", "forged current executable")
            mutate_file(history / "signed/SHA256SUMS.sig", b"x" * 64, "invalid history signature")
        elif group == "custody":
            unknown = root.generations_dir / "unknown"
            unknown.mkdir()
            try:
                refuse("unknown public generation")
            finally:
                unknown.rmdir()
            custody = root._retirement_custody()
            custody.mkdir(parents=True)
            duplicate = custody / scope["previous"]
            shutil.copytree(history, duplicate)
            try:
                refuse("duplicate custody")
            finally:
                shutil.rmtree(custody)
            foreign = root.comp_root / ".selection-intent.json"
            foreign.write_text(json.dumps({"foreign": True}))
            try:
                refuse("foreign intent")
            finally:
                foreign.unlink()
        elif group == "native":
            hidden = self.prefix / "var/service/.codex-offline-chatgpt-provider-szob"
            other = hidden.with_name("chatgpt-provider-szob")
            hidden.rename(other)
            try:
                refuse("mixed native visibility")
            finally:
                other.rename(hidden)
            config = self.home / ".config/codex/providers/chatgpt-janmori101.toml"
            mutate_file(config, config.read_bytes() + b"\n# changed config identity\n", "changed original config")
        else:
            self.fail("unknown refusal group")
        # Rewrites in these fixture-only negatives may alter ctime but never
        # generation inode, bytes, permissions, pair or floor. No acceptance.
        self.assertEqual(self._gnu_component_snapshot(components), initial)
        self.assertEqual(wrapper.read_bytes(), original_wrapper)

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_refuse_authority(self):
        self._first_epoch_preflight_refusals("authority")

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_refuse_inventory(self):
        self._first_epoch_preflight_refusals("inventory")

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_refuse_custody(self):
        self._first_epoch_preflight_refusals("custody")

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_refuse_native(self):
        self._first_epoch_preflight_refusals("native")

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_refuse_coherent_public_mismatch(self):
        import copy, json, runpy
        rs, rel, components, supervisors, data, packet, invoke = self._first_epoch_fixture()
        signer = runpy.run_path(str(Path(__file__).with_name("release_sign.py")))
        priv = self.root / "gnu.priv.pem"
        digest = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
        wrapper = self.prefix / "bin/codex"
        floor = self.home / ".local/share/codex/wrapper/release-sequence"
        initial = self._gnu_component_snapshot(components)
        old_wrapper, old_floor = wrapper.read_bytes(), floor.read_bytes()
        def refuse(label, tag, modify, reason):
            directory = rel / tag
            original = {p.name: p.read_bytes() for p in directory.iterdir() if p.is_file()}
            variant = self.root / "public-variant"
            shutil.copytree(packet, variant)
            approved = None
            try:
                altered = copy.deepcopy(data)
                record = altered["public"]["new"][tag]
                manifest = signer["parse_sums"]((directory / "SHA256SUMS").read_bytes())
                modify(directory, manifest)
                observed = signer["parse_sums"]((directory / "SHA256SUMS").read_bytes())
                record["ref"], record["sequence"] = observed["commit"], observed["sequence"]
                for name, info in record["assets"].items():
                    target = variant / "new" / tag / name
                    shutil.copyfile(directory / name, target)
                    info["sha256"] = digest(target)
                doc = variant / "packet.json"
                doc.write_text(json.dumps(altered, sort_keys=True) + "\n")
                approved = variant.with_name(digest(doc))
                variant.rename(approved)
                result = invoke(packet_path=approved)
                self.assertNotEqual(result.returncode, 0, label + result.stdout)
                self.assertIn(reason, result.stderr + result.stdout, label)
                self.assertEqual(self._gnu_component_snapshot(components), initial, label)
                self.assertEqual((wrapper.read_bytes(), floor.read_bytes()), (old_wrapper, old_floor), label)
                self.assertFalse((self.root / "service-called").exists())
                print("REFUSED coherent public", label, reason, flush=True)
            finally:
                for name, content in original.items():
                    (directory / name).write_bytes(content)
                shutil.rmtree(approved or variant)
        def resign(directory, manifest, *, files=None, commit=None, sequence=None):
            signer["sign_release"](component=manifest["component"],
                sequence=manifest["sequence"] if sequence is None else sequence,
                commit=commit or manifest["commit"], dist=directory,
                files=list(manifest["files"]) if files is None else files, private_key=priv)
        def missing_mcp(directory, manifest):
            resign(directory, manifest, files=[n for n in manifest["files"] if not n.startswith("termux-chatgpt-mcp-")])
        refuse("signed missing MCP member", "termux-mcp", missing_mcp, "missing unique SHA-256 entry")
        refuse("cross-commit v2 group", "chatgpt-provider",
               lambda d, m: resign(d, m, commit="e" * 40), "first-epoch source or public sequence differs")
        refuse("non-increasing signed group sequence", "termux-mcp",
               lambda d, m: resign(d, m, sequence=data["public"]["old"]["termux-mcp"]["sequence"]),
               "first-epoch source or public sequence differs")
        def wrong_installer(directory, manifest):
            path = directory / "install.sh"
            path.write_bytes(path.read_bytes() + b"\n# different signed installer\n")
            resign(directory, manifest)
        refuse("different signed installer", "wrapper", wrong_installer,
               "reviewed installer differs from signed first-epoch asset")
        def wrong_helper(directory, manifest):
            _, _, extras = components["tunnel-client"]
            extras = dict(extras)
            extras["scripts/runit_service.py"] += b"\n# different signed helper\n"
            self._build_signed_component_dir(directory, "tunnel-client", "tunnel-client",
                "tunnel-client-aarch64-linux-android.tar.gz", priv, manifest["sequence"],
                manifest["commit"], extras, producer_root=True)
        refuse("different signed tunnel helper", "tunnel-client", wrong_helper,
               "verified tunnel helper differs from reviewed checkout")

    @unittest.skipUnless(shutil.which("runsv") and shutil.which("sv"), "actual isolated runit required")
    def test_first_epoch_interrupted_existing_owners(self):
        import json, shlex, sys
        rs, rel, components, supervisors, data, packet, invoke = self._first_epoch_fixture()
        driver = self.root / "epoch-fault-driver.py"
        driver.write_text('''import importlib.util, os, sys
from pathlib import Path
path = Path(sys.argv[1])
spec = importlib.util.spec_from_file_location("epoch_exact_helper", path)
m = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = m
spec.loader.exec_module(m)
fault = os.environ["EPOCH_TEST_FAULT"]
if fault == "replace-ext-lock-before-commit":
    home = Path(sys.argv[sys.argv.index("--home")+1])
    lock = home / ".local/lib/codex/ext/.activation.lock"
    lock.rename(home / "exact-ext-lock")
    lock.touch(mode=0o600)
def die(name):
    if fault == name:
        print("epoch fixture interruption " + name, file=sys.stderr, flush=True)
        os._exit(37)
pointer = m.ServiceSupervisor._write_pointer
def write_pointer(self, name, entry, verify):
    if self.component == "ext" and name == "previous" and entry is None:
        current = self._strict_link(self.current_link)
        point = ("initial-previous" if current == self._retirement_scope["current"] else "final-previous")
        die("before-" + point)
        pointer(self, name, entry, verify)
        die("after-" + point)
    else:
        pointer(self, name, entry, verify)
        if self.component == "ext" and entry is not None:
            die("after-pointer-" + name)
m.ServiceSupervisor._write_pointer = write_pointer
rename = m.rename_noreplace
def move(src, dst):
    src, dst = Path(src), Path(dst)
    rename(src, dst)
    if "retired-signed-v1" in dst.parts and dst.parent.name == "ext":
        die("after-custody-rename")
    if dst.name == ".codex-ext.admission":
        die("after-stage")
    if src.name == ".codex-ext.admission" and dst.parent.name == "generations":
        die("after-final")
m.rename_noreplace = move
atomic = m.atomic_write_private
def write(path, body, *args, **kwargs):
    atomic(path, body, *args, **kwargs)
    if path.name == "codex-ext.sequence":
        die("after-floor")
    if path.name == ".selection-intent.json" and path.parent.name == "ext":
        die("after-intent")
m.atomic_write_private = write
replace = m.os.replace
def swap(src, dst, *args, **kwargs):
    replace(src, dst, *args, **kwargs)
    if Path(dst).name == "codex-ext" and Path(dst).parent.name == "bin":
        die("after-ext-entry")
m.os.replace = swap
unlink = m.Path.unlink
def clear(path, *args, **kwargs):
    unlink(path, *args, **kwargs)
    if path.name == ".selection-intent.json" and path.parent.name == "ext":
        die("after-intent-clear")
m.Path.unlink = clear
sys.argv = [str(path), *sys.argv[2:]]
sys.exit(m.main())
''')
        shim = self.shims / "python3"
        python = shlex.quote(sys.executable)
        shim.write_text("#!/bin/sh\ncase \"$1\" in */comp-tunnel-client/candidate/scripts/runit_service.py)\n"
                        "  if [ -n \"$EPOCH_TEST_FAULT\" ]; then\n"
                        "    case \" $* \" in *' retire-install commit '*) exec " + python + " "
                        + shlex.quote(str(driver)) + " \"$@\" ;; esac\n  fi ;; esac\nexec "
                        + python + " \"$@\"\n")
        shim.chmod(0o755)
        ext = supervisors["ext"]
        lock = ext.comp_root / ".activation.lock"
        original_lock = self.home / "exact-ext-lock"
        before = self._gnu_component_snapshot(components)
        result = invoke(fault="replace-ext-lock-before-commit")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("first-epoch originating native/root domain differs", result.stderr)
        self.assertNotEqual(lock.stat().st_ino, original_lock.stat().st_ino)
        self.assertEqual({k:v for k,v in self._gnu_component_snapshot(components).items() if k != str(lock)},
                         {k:v for k,v in before.items() if k != str(lock)})
        self.assertFalse((self.home / ".local/state/codex/retired-signed-v1").exists())
        lock.unlink()
        original_lock.rename(lock)
        self.assertEqual(self._gnu_component_snapshot(components), before)
        print("OBSERVED substituted Ext lock refused at actual commit; no component effect; exact original restored", flush=True)
        # Advance the same immutable approved packet, never restore a copied
        # tree between interruption attempts. Original durable identities stay.
        for fault in ("after-initial-previous", "after-custody-rename", "after-stage",
                      "after-floor", "after-final", "after-intent", "after-pointer-previous",
                      "after-pointer-current", "after-ext-entry", "after-intent-clear",
                      "after-final-previous"):
            with self.subTest(fault=fault):
                result = invoke(fault=fault)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("epoch fixture interruption " + fault, result.stdout + result.stderr)
                self.assertFalse((self.root / "service-called").exists())
                for component, sup in supervisors.items():
                    scope = data["components"][component]
                    for version, entry in scope["entries"].items():
                        source = sup.generation_dir(version)
                        dest = sup._retirement_custody() / version
                        self.assertNotEqual(source.exists(), dest.exists())
                        self.assertEqual(list(rs.identity((source if source.exists() else dest).stat())), entry["inode"])
                print("OBSERVED", fault, flush=True)
        result = invoke()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for component, sup in supervisors.items():
            self.assertIsNone(sup._pair()["previous"])
            self.assertEqual(sup._pair()["current"]["artifact"]["commit"], data["commit"])
            self.assertFalse(rs.exists(sup._admission_stage()))
            self.assertFalse(rs.exists(sup.comp_root / ".selection-intent.json"))
        self.assertFalse((self.root / "service-called").exists())

    def _gnu_component_snapshot(self, components):
        """Exact public component state; the distinct Wrapper may commit on refusal."""
        import stat
        roots = [self.home / ".local/lib/codex" / v[0] for v in components.values()]
        roots += [self.home / ".local/share/codex/components",
                  self.prefix / "bin/codex-ext", self.prefix / "bin/cdx"]
        records = {}
        def visit(path):
            if not os.path.lexists(path):
                records[str(path)] = None
                return
            meta = path.lstat()
            if stat.S_ISLNK(meta.st_mode):
                value = os.readlink(path)
            elif stat.S_ISREG(meta.st_mode):
                value = hashlib.sha256(path.read_bytes()).hexdigest()
            else:
                self.assertTrue(stat.S_ISDIR(meta.st_mode))
                value = None
            records[str(path)] = (meta.st_ino, meta.st_mode, value)
            if stat.S_ISDIR(meta.st_mode):
                for child in sorted(path.iterdir()):
                    visit(child)
        for root in roots:
            visit(root)
        return records

    def test_gnu_tar_signed_all_components_and_refusals(self):
        import fcntl
        rel, priv, components, mcp_files, sign, run, check, no_services = self._gnu_signed_fixture()
        result = run("--all")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for binary in components:
            self.assertIn("admitted and selected " + binary, result.stdout)
            check(binary)
        no_services()
        before = self._gnu_component_snapshot(components)
        lock_path = self.home / ".local/lib/codex/transport/tunnel-client/.activation.lock"
        with lock_path.open("r+b") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            rejected = run("--components", "tunnel-client")
            self.assertNotEqual(rejected.returncode, 0)
            self.assertIn("another activation", rejected.stderr)
            self.assertEqual(self._gnu_component_snapshot(components), before)
        # Substitution of one member under a different group's signed filename.
        group = rel / "termux-mcp"
        name = "termux-codex-mcp-aarch64-linux-android.tar.gz"
        sibling = "termux-shell-mcp-aarch64-linux-android.tar.gz"
        shutil.copyfile(group / sibling, group / name)
        rejected = run("--components", "termux-codex-mcp")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertEqual(self._gnu_component_snapshot(components), before)
        digest = hashlib.sha256((group / name).read_bytes()).hexdigest()
        (group / (name + ".sha256")).write_text(f"{digest}  {name}\n")
        sign(component="termux-mcp", sequence=9, commit="c" * 40, dist=group,
             files=mcp_files, private_key=priv)
        rejected = run("--components", "termux-codex-mcp")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("termux-codex-mcp", rejected.stderr)
        self.assertEqual(self._gnu_component_snapshot(components), before)
        no_services()

    def test_gnu_tar_root_refusals_before_component_effect(self):
        import io
        import tarfile
        rel, priv, components, _, sign, run, _, no_services = self._gnu_signed_fixture()
        tag = "tunnel-client"
        name = tag + "-aarch64-linux-android.tar.gz"
        archive = rel / tag / name
        original = archive.read_bytes()
        before = self._gnu_component_snapshot(components)
        for label, root_name in (("duplicate", "."), ("alias", "././")):
            with self.subTest(label=label):
                with tarfile.open(fileobj=io.BytesIO(original), mode="r:gz") as src, \
                        tarfile.open(archive, "w:gz") as dst:
                    for m in src:
                        dst.addfile(m, src.extractfile(m) if m.isfile() else None)
                    root = tarfile.TarInfo(root_name)
                    root.type = tarfile.DIRTYPE
                    root.mode = 0o755
                    dst.addfile(root)
                digest = hashlib.sha256(archive.read_bytes()).hexdigest()
                archive.with_name(name + ".sha256").write_text(f"{digest}  {name}\n")
                sign(component=tag, sequence=5, commit="b" * 40, dist=rel / tag,
                     files=[name], private_key=priv)
                result = run("--components", tag)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("unsafe or duplicate archive member", result.stderr)
                self.assertEqual(self._gnu_component_snapshot(components), before)
                self.assertEqual((self.home / ".local/share/codex/wrapper/release-sequence").read_text(), "2\n")
                no_services()

    def test_gnu_tar_existing_unselected_root_stays_pending(self):
        _, _, components, _, _, run, check, no_services = self._gnu_signed_fixture()
        root = self.home / ".local/lib/codex/ext"
        root.mkdir(parents=True, mode=0o700)
        result = run("--components", "tunnel-client,codex-ext")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        check("tunnel-client")
        self.assertIn("codex-ext generation 0.1.0-bbbbbbbb (sequence 11); selection pending", result.stdout)
        self.assertFalse(os.path.lexists(root / "current"))
        self.assertFalse(os.path.lexists(root / "previous"))
        self.assertFalse((self.prefix / "bin/codex-ext").exists())
        self.assertFalse(os.path.lexists(self.prefix / "bin/cdx"))
        self.assertTrue((root / "generations/0.1.0-bbbbbbbb/signed/SHA256SUMS.sig").is_file())
        self.assertEqual((self.home / ".local/share/codex/components/codex-ext.sequence").read_text(), "11\n")
        no_services()

    def test_i18_full_component_signed_install_and_rollback_rejection(self):
        rel = self.root / "release-all"
        priv = self.root / "rel.priv.pem"
        pub = self.root / "rel.pub.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)], check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)], check=True, capture_output=True)
        pub_sha = hashlib.sha256(pub.read_bytes()).hexdigest()

        commit_hex = "b" * 40
        self._build_signed_release_dir(rel / "wrapper", priv, 2, self.new.read_bytes())
        components = [
            ("codex-ext", "codex-ext", "codex-ext-aarch64-linux-android.tar.gz", 11, None),
            ("tunnel-client", "tunnel-client", "tunnel-client-aarch64-linux-android.tar.gz", 5, {
                "build.json": b'{"upstream_version":"v0.0.22"}\n',
                "LICENSE": b"Apache-2.0\n",
                "scripts/runit_service.py": b"#!/usr/bin/env python3\n",
            }),
            ("termux-shell-mcp", "termux-shell-mcp", "termux-shell-mcp-aarch64-linux-android.tar.gz", 8, None),
            ("termux-codex-mcp", "termux-codex-mcp", "termux-codex-mcp-aarch64-linux-android.tar.gz", 5, None),
            ("chatgpt-provider", "chatgpt-provider", "chatgpt-provider-aarch64-linux-android.tar.gz", 12, {
                "host/manager.py": b"#!/usr/bin/env python3\n",
                "host/openai-apt-keyring.gpg": b"keyring\n",
            }),
            ("termux-chatgpt-mcp", "termux-chatgpt-mcp", "termux-chatgpt-mcp-aarch64-linux-android.tar.gz", 5, None),
        ]
        for tag, bin_name, tb, seq, extras in components:
            self._build_signed_component_dir(rel / tag, tag, bin_name, tb, priv, seq, commit_hex, extras)

        import shutil
        import runpy
        sign_release = runpy.run_path(str(Path(__file__).with_name("release_sign.py")))["sign_release"]
        mcp_release = rel / "termux-mcp"
        mcp_release.mkdir()
        mcp_archive_names = [archive for tag, _, archive, _, _ in components if tag.endswith("-mcp")]
        for tag, _, archive, _, _ in components:
            if archive in mcp_archive_names:
                for name in (archive, archive + ".sha256"):
                    shutil.move(rel / tag / name, mcp_release / name)

        def sign_bundle(sequence):
            sign_release(component="termux-mcp", sequence=sequence, commit=commit_hex,
                         dist=mcp_release, files=mcp_archive_names, private_key=priv)

        sign_bundle(8)

        curl = self.shims / "curl"
        curl.write_text(
            "#!/bin/sh\n"
            "out=''; url=''\n"
            "while [ $# -gt 0 ]; do\n"
            "  case $1 in\n"
            "    --output) out=$2; shift 2 ;;\n"
            "    --proto|--proto-redir|--connect-timeout|--max-time|--max-filesize) shift 2 ;;\n"
            "    -*) shift ;;\n"
            "    *) url=$1; shift ;;\n"
            "  esac\n"
            "done\n"
            "name=${url##*/}; dir=${url%/*}; tag=${dir##*/}\n"
            f"src='{rel}/'\"$tag/$name\"\n"
            "[ -f \"$src\" ] || exit 22\n"
            "cp \"$src\" \"$out\"\n"
        )
        curl.chmod(0o755)

        external_root = self.home / ".local/lib/codex/mcp/external-worker"
        (external_root / "generations/independent").mkdir(parents=True)
        external_current = external_root / "current"
        external_current.symlink_to("generations/independent")
        external_sequence = self.home / ".local/share/codex/components/external-worker.sequence"
        external_sequence.parent.mkdir(parents=True, exist_ok=True)
        external_sequence.write_text("10\n")

        r = self._run_release_install(
            "--all", "--no-services", "--no-setup",
            "--verify-key", str(pub), "--key-sha256", pub_sha,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue((self.prefix / "bin/codex-ext").is_file())
        self.assertEqual(os.readlink(self.prefix / "bin/cdx"), "codex-ext")
        expected_roots = [
            "ext", "transport/tunnel-client", "mcp/termux-shell",
            "mcp/termux-codex", "providers/chatgpt", "mcp/termux-chatgpt",
        ]
        for comp_root in expected_roots:
            cur = self.home / ".local/lib/codex" / comp_root / "current"
            self.assertTrue(cur.is_symlink(), f"missing current link for {comp_root}")
            self.assertTrue((cur / "signed/SHA256SUMS.sig").is_file())
        rejected = self._run_release_install("--components", "external-worker", "--no-setup")
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("unknown component in --components: external-worker", rejected.stderr)
        self.assertEqual(os.readlink(external_current), "generations/independent")
        self.assertEqual(external_sequence.read_text(), "10\n")
        self.assertTrue(
            (self.home / ".local/lib/codex/transport/tunnel-client/current/scripts/runit_service.py").is_file()
        )
        self.assertEqual(
            os.readlink(self.home / ".local/lib/codex/transport/tunnel-client/current"),
            f"generations/v0.0.22-{commit_hex[:8]}",
        )

        # The selected component is staged and advances its own floor even when
        # an unrelated archive is unavailable. The other floor and link stay split.
        sign_bundle(9)
        chat_archive = next(name for name in mcp_archive_names if name.startswith("termux-chatgpt-"))
        (mcp_release / chat_archive).unlink()
        chat_current = self.home / ".local/lib/codex/mcp/termux-chatgpt/current"
        chat_link = os.readlink(chat_current)
        updated = self._run_release_install("--components", "termux-codex-mcp", "--no-services", "--no-setup")
        self.assertEqual(updated.returncode, 0, updated.stderr)
        floors = self.home / ".local/share/codex/components"
        self.assertEqual((floors / "termux-codex-mcp.sequence").read_text(), "9\n")
        self.assertEqual((floors / "termux-chatgpt-mcp.sequence").read_text(), "8\n")
        self.assertEqual(os.readlink(chat_current), chat_link)
        codex_root = self.home / ".local/lib/codex/mcp/termux-codex"
        staged = codex_root / f"generations/0.1.0-{commit_hex[:8]}-9/signed/SHA256SUMS"
        self.assertEqual(staged.read_bytes(), (mcp_release / "SHA256SUMS").read_bytes())

        # Recreate the archived inputs to sign an older bundle. Its selected
        # Codex component must be rejected before any artifact is used.
        self._build_signed_component_dir(
            mcp_release, "termux-chatgpt-mcp", "termux-chatgpt-mcp", chat_archive,
            priv, 5, commit_hex,
        )
        sign_bundle(8)
        rb = self._run_release_install("--components", "termux-codex-mcp", "--no-services", "--no-setup")
        self.assertNotEqual(rb.returncode, 0)
        self.assertIn("rollback rejected", rb.stderr)

        # A new signed Wrapper commits before an independently failing Stage 2 install.
        new_payload = self.new.read_bytes() + b"\n# updated wrapper\n"
        self._build_signed_release_dir(rel / "wrapper", priv, 3, new_payload)
        codex_current = self.home / ".local/lib/codex/mcp/termux-codex/current"
        previous_link = os.readlink(codex_current)
        failed = self._run_release_install("--components", "termux-codex-mcp", "--no-services", "--no-setup")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("rollback rejected", failed.stderr)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), new_payload)
        self.assertEqual((self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(), "3")
        self.assertEqual((self.home / ".local/lib/codex/wrapper/release-public-key.pem").read_bytes(), pub.read_bytes())
        self.assertEqual(os.readlink(codex_current), previous_link)
        self.assertFalse(self.has_lock())

    def test_i19_setup_only_device_auth_and_wrapper_only(self):
        log = self.home / "login.log"
        codex_bin = self.prefix / "bin/codex"
        codex_bin.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{log}'\nexit 0\n")
        codex_bin.chmod(0o755)
        r = subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix),
             "--setup-only", "--login-method", "device"],
            env=self.env, capture_output=True, text=True,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("login --device-auth", log.read_text())

        # --wrapper-only must not touch or fetch companion components
        r_wo = subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix),
             "--binary", str(self.new), "--skip-upstream", "--wrapper-only"],
            env=self.env, capture_output=True, text=True,
        )
        self.assertEqual(r_wo.returncode, 0, r_wo.stderr)
        self.assertFalse((self.prefix / "bin/codex-ext").exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
