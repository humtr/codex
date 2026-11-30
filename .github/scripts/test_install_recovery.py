#!/usr/bin/env python3
"""Owned-PREFIX fault injection for the standalone POSIX installer.

All SIGKILL targets are Popen children of this harness. This is an actual
filesystem/process-boundary test using deterministic shims, not a power cut or
a test of official upstream archive acquisition.
"""
import fcntl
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
  exit 0
fi
if [ "${1:-}" = wrapper ]; then
  printf '%s\n' "$*" >> "$HOME/verify-args"
  state="$HOME/.local/share/codex/wrapper/activation-state"
  [ -f "$state" ] || exit 1
  shift
  if [ "${1:-}" = status ]; then
    shift
    verify=0; req_sha=; req_ver=
    while [ $# -gt 0 ]; do
      case "$1" in
        --verify) verify=1 ;;
        --wrapper-sha256) shift; req_sha=${1:-} ;;
        --upstream-version) shift; req_ver=${1:-} ;;
        --json) ;;
      esac
      shift
    done
    if [ "$verify" -eq 1 ]; then
      [ ! -f "$HOME/reject-verify" ] || exit 1
      gen=$(awk -F= '$1 == "current" { print $2 }' "$state")
      meta="$HOME/.codex/packages/standalone/releases/$gen/generation.meta"
      [ -f "$meta" ] || exit 1
      policy=$(awk -F '\t' '$1 == "patch_policy_id" { print $2 }' "$meta")
      [ "$policy" = termux-fd-remap ] || exit 1
      if [ -n "$req_sha" ]; then
        meta_sha=$(awk -F '\t' '$1 == "wrapper_artifact_digest" { print $2 }' "$meta")
        [ "$meta_sha" = "$req_sha" ] || exit 1
      fi
      if [ -n "$req_ver" ]; then
        meta_ver=$(awk -F '\t' '$1 == "upstream_package_version" { print $2 }' "$meta")
        [ "$meta_ver" = "$req_ver" ] || exit 1
      fi
    fi
  fi
  printf '{"status":"active","qualified":true}\n'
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
  component-selected:mv)
    case "${3:-}" in
      */mcp/termux-orch/current)
        "$real" "$@"
        : > "$HOME/hit"
        x=0
        while [ ! -f "$HOME/release-shim" ] && [ "$x" -lt 160 ]; do sleep 0.05; x=$((x+1)); done
        exit 0 ;;
    esac ;;
  component-floor-before:mv)
    case "${3:-}" in
      */components/termux-orch.sequence)
        : > "$HOME/hit"
        x=0
        while [ ! -f "$HOME/release-shim" ] && [ "$x" -lt 160 ]; do sleep 0.05; x=$((x+1)); done
        exec "$real" "$@" ;;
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

    def await_component_admission_idle(self, timeout=12):
        root = self.home / ".local/share/codex/components"
        fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            limit = time.monotonic() + timeout
            while time.monotonic() < limit:
                try:
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    return
                except BlockingIOError:
                    time.sleep(0.02)
            self.fail("owned companion helper did not release its admission lease")
        finally:
            os.close(fd)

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
                         [expected_verify, expected_verify])

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_compatible_generation_skips_updater_and_preserves_previous(self):
        self.assert_wrapper_only_upgrade(expected_verify="wrapper status --verify --json")

    @unittest.skipUnless(IS_ANDROID_LINKER, "requires real Android linker branch")
    def test_matching_explicit_version_skips_updater_and_preserves_previous(self):
        self.assert_wrapper_only_upgrade(
            "--version", "0.169.0",
            expected_verify="wrapper status --verify --upstream-version 0.169.0 --json",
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
            "wrapper status --verify --upstream-version 0.169.0 --json",
            f"wrapper status --verify --wrapper-sha256 {candidate_sha} --upstream-version 0.169.0 --json",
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
        # A very fast child can commit activation before the parent publishes
        # its updater receipt. That ambiguous interval must fail closed, not be
        # mistaken for the quiescent, durably admitted recovery case here.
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
                                  rot_sig: Path | None = None):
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
        tarball = release_dir / "codex-wrapper-aarch64-linux-android.tar.gz"
        with tarfile.open(tarball, "w:gz") as tf:
            tf.add(bin_path, arcname="bin/codex")
            tf.add(bundle / "SHA256SUMS", arcname="SHA256SUMS")
        tar_sha = hashlib.sha256(tarball.read_bytes()).hexdigest()
        (release_dir / "codex-wrapper-aarch64-linux-android.tar.gz.sha256").write_text(
            f"{tar_sha}  codex-wrapper-aarch64-linux-android.tar.gz\n"
        )
        (release_dir / "install.sh").write_bytes(INSTALL.read_bytes())
        rs.sign_release(
            component="wrapper",
            sequence=sequence,
            commit="a" * 40,
            dist=release_dir,
            files=["codex-wrapper-aarch64-linux-android.tar.gz", "install.sh"],
            private_key=priv,
        )
        if rot_pub and rot_sig:
            (release_dir / "release-public-key.pem").write_bytes(rot_pub.read_bytes())
            (release_dir / "release-public-key.pem.sig").write_bytes(rot_sig.read_bytes())

    def _install_curl_shim(self, release_dir: Path, *, tagged=False):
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
            'printf \'%s\\n\' "$url" >> "$HOME/curl-calls"\n'
            + ('dir=${url%/*}; tag=${dir##*/}\n' if tagged else '')
            + f"src='{release_dir}/'\"{'$tag/' if tagged else ''}$name\"\n"
            + "[ -f \"$src\" ] || exit 22\n"
            "cp \"$src\" \"$out\"\n"
        )
        curl.chmod(0o755)

    def _run_release_install(self, *args):
        return subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix),
             "--release", "wrapper", "--skip-upstream", *args],
            env=self.env, capture_output=True, text=True,
        )

    def _run_component_stage(self, *args):
        return subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix), "--stage-only", *args],
            env=self.env, capture_output=True, text=True,
        )

    def _gen_key(self, name):
        priv = self.root / f"{name}.priv.pem"
        pub = self.root / f"{name}.pub.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)],
                       check=True, capture_output=True)
        return priv, pub, hashlib.sha256(pub.read_bytes()).hexdigest()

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
                "build.json": b'{"version":"v0.0.21"}\n',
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
            ("termux-orch", "termux-orch", "termux-orch-aarch64-linux-android.tar.gz", 10, None),
        ]
        release_tags = {"codex-ext": "codex-ext-source-b", "chatgpt-provider": "provider-source-b"}
        for tag, bin_name, tb, seq, extras in components:
            self._build_signed_component_dir(rel / release_tags.get(tag, tag), tag, bin_name,
                                             tb, priv, seq, commit_hex, extras)

        self._install_curl_shim(rel, tagged=True)

        # The same signed admission path can stage every component before a
        # Wrapper install, without selecting even a first generation.
        original_wrapper = (self.prefix / "bin/codex").stat().st_ino
        staged_all = self._run_component_stage(
            "--all", "--require-signed",
            "--component-release", "codex-ext=codex-ext-source-b",
            "--component-release", "chatgpt-provider=provider-source-b",
            "--verify-key", str(pub), "--key-sha256", pub_sha,
        )
        self.assertEqual(staged_all.returncode, 0, staged_all.stderr)
        self.assertTrue(self.old_bytes())
        self.assertEqual((self.prefix / "bin/codex").stat().st_ino, original_wrapper)
        self.assertFalse((self.prefix / "bin/codex-ext").exists())
        self.assertFalse((self.prefix / "bin/cdx").exists())
        self.assertEqual(list((self.home / ".local/lib/codex").rglob("current")), [])
        self.assertFalse((self.home / ".codex/chatgpt.config.toml").exists())

        r = self._run_release_install(
            "--all", "--no-services", "--no-setup",
            "--component-release", "codex-ext=codex-ext-source-b",
            "--component-release", "chatgpt-provider=provider-source-b",
            "--component-release", "chatgpt-provider=provider-source-b",
            "--verify-key", str(pub), "--key-sha256", pub_sha,
        )
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue((self.prefix / "bin/codex-ext").is_file())
        self.assertEqual(os.readlink(self.prefix / "bin/cdx"), "codex-ext")
        expected_roots = [
            "ext", "transport/tunnel-client", "mcp/termux-shell",
            "mcp/termux-codex", "providers/chatgpt", "mcp/termux-chatgpt", "mcp/termux-orch",
        ]
        for comp_root in expected_roots:
            cur = self.home / ".local/lib/codex" / comp_root / "current"
            self.assertTrue(cur.is_symlink(), f"missing current link for {comp_root}")
            self.assertTrue((cur / "signed/SHA256SUMS.sig").is_file())
        self.assertEqual(
            (self.home / ".local/share/codex/components/termux-orch.sequence").read_text().strip(),
            "10",
        )
        self.assertTrue(
            (self.home / ".local/lib/codex/transport/tunnel-client/current/scripts/runit_service.py").is_file()
        )

        # A later supervisor/CDX generation can also be staged without moving
        # shared runner selection, previous links, or installed prefix binaries.
        roots = [self.home / ".local/lib/codex" / component
                 for component in ("ext", "transport/tunnel-client")]
        for component in roots:
            (component / "previous").symlink_to("generations/retained-rollback")
        links = {path: (path.lstat().st_ino, os.readlink(path))
                 for component in roots for path in (component / "current", component / "previous")}
        binaries = {path: (path.lstat().st_ino, path.read_bytes())
                    for path in (self.prefix / "bin/codex", self.prefix / "bin/codex-ext", self.prefix / "bin/cdx")}
        for tag, bin_name, tb, seq, extras in components:
            if tag in ("codex-ext", "tunnel-client"):
                self._build_signed_component_dir(rel / (tag + "-source-c"), tag, bin_name,
                                                 tb, priv, seq + 1, "c" * 40, extras)
        staged = self._run_component_stage(
            "--components", "codex-ext,tunnel-client", "--require-signed",
            "--component-release", "codex-ext=codex-ext-source-c",
            "--component-release", "tunnel-client=tunnel-client-source-c",
        )
        self.assertEqual(staged.returncode, 0, staged.stderr)
        self.assertEqual(links, {path: (path.lstat().st_ino, os.readlink(path)) for path in links})
        self.assertEqual(binaries, {path: (path.lstat().st_ino, path.read_bytes()) for path in binaries})
        self.assertEqual((self.home / ".local/share/codex/components/tunnel-client.sequence").read_text().strip(), "6")

        # A signed Provider update without an activation owner only
        # stages the new generation; it must not overwrite current or
        # consume the verified prior rollback selection.
        provider = self.home / ".local/lib/codex/providers/chatgpt"
        prior_provider = os.readlink(provider / "current")
        tag, name, archive, _, extras = next(c for c in components if c[0] == "chatgpt-provider")
        # Release names are locators, never the signed component authority.
        self._build_signed_component_dir(rel / "wrong-component", "termux-orch", name,
                                         archive, priv, 13, "c" * 40, extras)
        rejected = self._run_release_install(
            "--components", tag, "--component-release", "chatgpt-provider=wrong-component",
            "--no-services", "--no-setup",
        )
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("unexpected SHA256SUMS component header", rejected.stderr)
        self.assertEqual(os.readlink(provider / "current"), prior_provider)
        self.assertEqual((self.home / ".local/share/codex/components/chatgpt-provider.sequence").read_text().strip(), "12")
        self._build_signed_component_dir(rel / tag, tag, name, archive, priv, 13, "c" * 40, extras)
        staged = self._run_release_install("--components", tag, "--no-services", "--no-setup")
        self.assertEqual(staged.returncode, 0, staged.stderr)
        self.assertEqual(os.readlink(provider / "current"), prior_provider)
        self.assertFalse((provider / "previous").is_symlink())
        self.assertEqual(len(list((provider / "generations").iterdir())), 2)
        self.assertEqual((self.home / ".local/share/codex/components/chatgpt-provider.sequence").read_text().strip(), "13")

        # Component rollback (seq 9 < 10) must fail closed.
        self._build_signed_component_dir(
            rel / "termux-orch", "termux-orch", "termux-orch",
            "termux-orch-aarch64-linux-android.tar.gz", priv, 9, commit_hex, None,
        )
        rb = self._run_release_install("--components", "termux-orch", "--no-services", "--no-setup")
        self.assertNotEqual(rb.returncode, 0)
        self.assertIn("rollback rejected", rb.stderr)

        # A new signed Wrapper commits before an independently failing Stage 2 install.
        new_payload = self.new.read_bytes() + b"\n# updated wrapper\n"
        self._build_signed_release_dir(rel / "wrapper", priv, 3, new_payload)
        previous_link = os.readlink(self.home / ".local/lib/codex/mcp/termux-orch/current")
        failed = self._run_release_install("--components", "termux-orch", "--no-services", "--no-setup")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("rollback rejected", failed.stderr)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), new_payload)
        self.assertEqual((self.home / ".local/share/codex/wrapper/release-sequence").read_text().strip(), "3")
        self.assertEqual((self.home / ".local/lib/codex/wrapper/release-public-key.pem").read_bytes(), pub.read_bytes())
        self.assertEqual(os.readlink(self.home / ".local/lib/codex/mcp/termux-orch/current"), previous_link)
        self.assertFalse(self.has_lock())

    def test_component_release_selectors_fail_before_install_effects(self):
        calls = self.root / "network-called"
        curl = self.shims / "curl"
        curl.write_text(f"#!/bin/sh\n: > '{calls}'\nexit 99\n")
        curl.chmod(0o755)
        cases = [
            ("--components", "termux-orch", "--component-release", "termux-orch"),
            ("--components", "termux-orch", "--component-release", "=source-a"),
            ("--components", "termux-orch", "--component-release", "unknown=source-a"),
            ("--components", "termux-orch", "--component-release", "codex-ext tunnel-client=source-a"),
            ("--components", "termux-orch", "--component-release", "termux-orch="),
            ("--components", "termux-orch", "--component-release", "termux-orch=../escape"),
            ("--components", "termux-orch", "--component-release", "termux-orch=bad/tag"),
            ("--components", "termux-orch", "--component-release", "termux-orch=bad tag"),
            ("--components", "termux-orch", "--component-release", "termux-orch=tag?query"),
            ("--components", "termux-orch", "--component-release", "termux-orch=tag=extra"),
            ("--components", "termux-orch", "--component-release", "termux-orch=source-a",
             "--component-release", "termux-orch=source-b"),
            ("--components", "termux-orch", "--component-release", "codex-ext=source-a"),
            ("--component-release", "termux-orch=source-a"),
            ("--wrapper-only", "--component-release", "termux-orch=source-a"),
            ("--all", "--recover", "--component-release", "termux-orch=source-a"),
        ]
        for flags in cases:
            with self.subTest(flags=flags):
                result = self._run_release_install(*flags)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertFalse(calls.exists())
                self.assertTrue(self.old_bytes())
                self.assertFalse(self.has_lock())
                self.assertEqual(list(self.temp.iterdir()), [])

        for flags in [(), ("--all", "--release", "wrapper"), ("--all", "--build"),
                      ("--all", "--binary", str(self.new)), ("--all", "--version", "0.1.0"),
                      ("--all", "--setup"), ("--all", "--recover"),
                      ("--components", "termux-orch", "--wrapper-only"),
                      ("--all", "--login-method", "device")]:
            with self.subTest(stage_flags=flags):
                result = self._run_component_stage(*flags)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(calls.exists())
                self.assertTrue(self.old_bytes())
                self.assertFalse(self.has_lock())
                self.assertEqual(list(self.temp.iterdir()), [])

    def test_component_staging_recovery_never_replays_or_replaces_wrapper(self):
        # Only the dead owner's established staging receipt may be released.
        # A stage-only invocation itself must not recover an earlier transaction.
        lock = self.prefix / "bin/.codex-install.lock"
        lock.mkdir()
        (lock / "owner").write_text("pid=2147483647\nstart=1\nboot=prior-boot\n")
        digest = hashlib.sha256(self.old.read_bytes()).hexdigest()
        (lock / "transaction").write_text(
            f"format=codex-install-v2\nphase=components_staging\nold_sha={digest}\nnew_sha={digest}\n"
            "state_before=none\nskip_upstream=1\nrequested_version=none\n"
            "signed_sequence=none\nsigned_key_sha=none\n"
            "signed_previous_sequence=none\nsigned_previous_key_sha=none\n")
        original = (self.prefix / "bin/codex").stat().st_ino
        retained = [self.prefix / "bin/.codex.tmp.2147483647",
                    self.prefix / "bin/.codex.previous.2147483647"]
        for path in retained:
            path.write_bytes(b"not-created-by-this-staging-operation")
        blocked = self._run_component_stage("--components", "termux-orch")
        self.assertNotEqual(blocked.returncode, 0)
        self.assertTrue((lock / "transaction").is_file())
        result = self.recover()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("without replaying installation", result.stdout)
        self.assertFalse(lock.exists())
        self.assertTrue(self.old_bytes())
        self.assertEqual((self.prefix / "bin/codex").stat().st_ino, original)
        for path in retained:
            self.assertEqual(path.read_bytes(), b"not-created-by-this-staging-operation")
        self.assertFalse((self.home / "update-started").exists())

    def _component_admission_pair(self):
        priv, pub, pin = self._gen_key("companion-admission")
        releases = self.root / "companion-releases"
        for tag, sequence, commit in (("lower", 10, "a" * 40), ("higher", 11, "b" * 40)):
            self._build_signed_component_dir(
                releases / tag, "termux-orch", "termux-orch",
                "termux-orch-aarch64-linux-android.tar.gz", priv, sequence, commit)
        self._install_curl_shim(releases, tagged=True)
        other_prefix = self.root / "other-prefix"
        (other_prefix / "bin").mkdir(parents=True)
        shutil.copyfile(self.old, other_prefix / "bin/codex")

        def command(prefix, tag):
            return ["sh", str(INSTALL), "--prefix", str(prefix), "--stage-only",
                    "--components", "termux-orch", "--component-release", f"termux-orch={tag}",
                    "--verify-key", str(pub), "--key-sha256", pin]

        return command(self.prefix, "lower"), command(other_prefix, "higher")

    def test_shared_component_admission_serializes_distinct_prefixes(self):
        lower, higher = self._component_admission_pair()
        owner = self.prefix / "bin/.codex-install.lock"
        other_owner = self.root / "other-prefix/bin/.codex-install.lock"
        state = self.home / ".local/share/codex/components"
        floor = state / "termux-orch.sequence"
        with self.log.open("w") as output:
            proc = subprocess.Popen(lower, env=dict(self.env, TEST_HOOK="component-floor-before"),
                                    stdout=output, stderr=subprocess.STDOUT)
            self.addCleanup(self.cleanup_process, proc)
            self.await_marker("hit")
            retained = {name: (owner / name).read_bytes() for name in ("owner", "transaction")}
            state_inode = state.stat().st_ino
            blocked = subprocess.run(higher, env=self.env, capture_output=True, text=True, timeout=10)
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn("shared companion admission is busy", blocked.stderr)
            self.assertFalse(floor.exists())
            self.assertFalse(other_owner.exists())
            self.assertEqual(retained, {name: (owner / name).read_bytes() for name in retained})
            (self.home / "release-shim").touch()
            self.assertEqual(proc.wait(timeout=10), 0, self.log.read_text())
        self.assertEqual(floor.read_text().strip(), "10")
        admitted = subprocess.run(higher, env=self.env, capture_output=True, text=True, timeout=10)
        self.assertEqual(admitted.returncode, 0, admitted.stderr)
        self.assertEqual(floor.read_text().strip(), "11")
        rejected = subprocess.run(lower, env=self.env, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertIn("sequence rollback rejected", rejected.stderr)
        self.assertEqual(floor.read_text().strip(), "11")
        self.assertEqual(state.stat().st_ino, state_inode)
        self.assertFalse(owner.exists())
        self.assertFalse(other_owner.exists())
        self.assertTrue(self.old_bytes())

    def test_shared_component_admission_survives_parent_kill_until_helper_exit(self):
        lower, higher = self._component_admission_pair()
        owner = self.prefix / "bin/.codex-install.lock"
        floor = self.home / ".local/share/codex/components/termux-orch.sequence"
        with self.log.open("w") as output:
            proc = subprocess.Popen(lower, env=dict(self.env, TEST_HOOK="component-floor-before"),
                                    stdout=output, stderr=subprocess.STDOUT)
            self.addCleanup(self.cleanup_process, proc)
            self.await_marker("hit")
            retained = {name: (owner / name).read_bytes() for name in ("owner", "transaction")}
            proc.kill()  # Only the Popen-owned parent; keep its owned helper alive.
            self.assertEqual(proc.wait(timeout=4), -signal.SIGKILL)
            blocked = subprocess.run(higher, env=self.env, capture_output=True, text=True, timeout=10)
            self.assertNotEqual(blocked.returncode, 0)
            self.assertIn("shared companion admission is busy", blocked.stderr)
            recovery = self.recover()
            self.assertNotEqual(recovery.returncode, 0)
            self.assertIn("shared companion admission is busy", recovery.stderr)
            self.assertEqual(retained, {name: (owner / name).read_bytes() for name in retained})
            self.assertFalse(floor.exists())
            (self.home / "release-shim").touch()
            self.await_component_admission_idle()
        self.assertEqual(floor.read_text().strip(), "10")
        downloads = (self.home / "curl-calls").read_bytes()
        recovered = self.recover()
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertFalse(owner.exists())
        self.assertEqual((self.home / "curl-calls").read_bytes(), downloads)
        self.assertEqual(floor.read_text().strip(), "10")
        admitted = subprocess.run(higher, env=self.env, capture_output=True, text=True, timeout=10)
        self.assertEqual(admitted.returncode, 0, admitted.stderr)
        self.assertEqual(floor.read_text().strip(), "11")
        self.assertTrue(self.old_bytes())

    def test_shared_component_admission_rejects_unsafe_directory(self):
        state = self.home / ".local/share/codex/components"
        state.parent.mkdir(parents=True)
        retained = self.root / "unrelated-directory"
        retained.mkdir(mode=0o755)
        sentinel = retained / "retain"
        sentinel.write_text("unrelated")
        state.symlink_to(retained, target_is_directory=True)
        before = (retained.stat().st_ino, retained.stat().st_mode)
        blocked = self._run_component_stage("--components", "termux-orch")
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("must be a real directory", blocked.stderr)
        self.assertEqual((retained.stat().st_ino, retained.stat().st_mode), before)
        self.assertEqual(sentinel.read_text(), "unrelated")
        self.assertTrue(state.is_symlink())
        self.assertFalse(self.has_lock())

        # Inject an independently reported foreign UID before chmod/open.
        state.unlink()
        state.mkdir(mode=0o755)
        state.chmod(0o755)
        real_stat = shutil.which("stat")
        stat_shim = self.shims / "stat"
        stat_shim.write_text(
            '#!/bin/sh\nif [ "${3:-}" = "$HOME/.local/share/codex/components" ]; then\n'
            f"  printf '1:2:{os.geteuid() + 1}\\n'; exit 0\nfi\nexec '{real_stat}' \"$@\"\n")
        stat_shim.chmod(0o755)
        before = state.stat().st_mode
        blocked = self._run_component_stage("--components", "termux-orch")
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("has another owner", blocked.stderr)
        self.assertEqual(state.stat().st_mode, before)
        self.assertEqual(list(state.iterdir()), [])
        self.assertFalse(self.has_lock())
        self.assertTrue(self.old_bytes())

    def test_companion_flock_dependency_does_not_affect_standalone_wrapper(self):
        limited = self.root / "without-flock"
        limited.mkdir()
        for name in ("awk", "cat", "chmod", "cp", "dirname", "id", "mkdir", "mv",
                     "rm", "rmdir", "sed", "sh", "sha256sum", "stat", "sync", "tr"):
            target = shutil.which(name)
            self.assertIsNotNone(target, name)
            (limited / name).symlink_to(target)
        env = dict(self.env, PATH=str(limited))
        blocked = subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix), "--stage-only",
             "--components", "termux-orch"], env=env, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("flock is required for shared companion admission", blocked.stderr)
        self.assertFalse((self.home / ".local/share/codex/components").exists())
        self.assertTrue(self.old_bytes())
        self.assertFalse(self.has_lock())
        standalone = subprocess.run(
            ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix), "--binary", str(self.new),
             "--wrapper-only", "--skip-upstream"], env=env, capture_output=True, text=True, timeout=10)
        self.assertEqual(standalone.returncode, 0, standalone.stderr)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), self.new.read_bytes())

    def test_component_floor_survives_kill_after_selection(self):
        priv, pub, pub_sha = self._gen_key("component-floor")
        rel = self.root / "component-release"
        self._build_signed_release_dir(rel / "wrapper", priv, 2, self.new.read_bytes())
        tag = "termux-orch"
        asset = "termux-orch-aarch64-linux-android.tar.gz"
        tag_dir = rel / tag
        self._build_signed_component_dir(tag_dir, tag, tag, asset, priv, 10, "a" * 40)
        self._install_curl_shim(rel, tagged=True)
        flags = ("--components", tag, "--no-services", "--no-setup")
        installed = self._run_release_install(*flags, "--verify-key", str(pub), "--key-sha256", pub_sha)
        self.assertEqual(installed.returncode, 0, installed.stderr)
        component = self.home / ".local/lib/codex/mcp/termux-orch"
        floor = self.home / ".local/share/codex/components/termux-orch.sequence"
        old_link = os.readlink(component / "current")
        old_bin = (component / old_link / tag).read_bytes()
        old_assets = {p.name: p.read_bytes() for p in tag_dir.iterdir() if p.is_file()}
        self._build_signed_component_dir(tag_dir, tag, tag, asset, priv, 11, "b" * 40)
        new_assets = {p.name: p.read_bytes() for p in tag_dir.iterdir() if p.is_file()}
        with self.log.open("w") as out:
            proc = subprocess.Popen(
                ["/bin/sh", str(INSTALL), "--prefix", str(self.prefix),
                 "--release", "wrapper", "--skip-upstream", *flags],
                env=dict(self.env, TEST_HOOK="component-selected"),
                stdout=out, stderr=subprocess.STDOUT,
            )
            self.addCleanup(self.cleanup_process, proc)
            self.await_marker("hit")
            new_link = os.readlink(component / "current")
            self.assertNotEqual(new_link, old_link)
            self.interrupt(proc)
        self.assertEqual(floor.read_text().strip(), "11")
        self.await_component_admission_idle()
        recovered = self.recover()
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        self.assertFalse(self.has_lock())
        for name, data in old_assets.items():
            (tag_dir / name).write_bytes(data)
        denied = self._run_release_install(*flags)
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn("rollback rejected", denied.stderr)
        for name, data in new_assets.items():
            (tag_dir / name).write_bytes(data)
        retried = self._run_release_install(*flags)
        self.assertEqual(retried.returncode, 0, retried.stderr)
        self.assertEqual(os.readlink(component / "current"), new_link)
        self.assertEqual(os.readlink(component / "previous"), old_link)
        self.assertEqual((component / old_link / tag).read_bytes(), old_bin)
        self.assertEqual((self.prefix / "bin/codex").read_bytes(), self.new.read_bytes())
        self.assertEqual(floor.read_text().strip(), "11")
        self._build_signed_component_dir(tag_dir, tag, tag, asset, priv, 12, "c" * 40)
        with (tag_dir / asset).open("ab") as archive:
            archive.write(b"invalid candidate")
        invalid = self._run_release_install(*flags)
        self.assertNotEqual(invalid.returncode, 0)
        self.assertEqual(floor.read_text().strip(), "11")
        self.assertEqual(os.readlink(component / "current"), new_link)
        self.assertEqual(os.readlink(component / "previous"), old_link)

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
