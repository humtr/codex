#!/usr/bin/env python3
import hashlib
import fcntl
import json
import io
import os
from pathlib import Path
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
import tarfile
import tempfile
import textwrap
import time
import unittest
from contextlib import nullcontext
import signal
from types import SimpleNamespace

from unittest import mock

from scripts.runit_service import (
    ServiceSupervisor,
    SupervisionError,
    main as cli_main,
    preprocess_cli_argv,
    proc_child_exes,
    proc_start_ticks,
    _observe_owned_processes,
    atomic_symlink,
    PROVIDER_ACTIVATION_PROTOCOL,
)


class RunitSupervisionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="codex-runit-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / "home"
        self.prefix = self.root / "usr"
        self.home.mkdir(mode=0o700)
        (self.prefix / "bin").mkdir(parents=True, mode=0o700)
        trusted_dir = self.home / ".local/lib/codex/wrapper"
        trusted_dir.mkdir(parents=True)
        self.test_private_key = self.root / "test-ed25519-private.pem"
        self.test_public_key = trusted_dir / "release-public-key.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(self.test_private_key)],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(self.test_private_key), "-pubout", "-out", str(self.test_public_key)],
                       check=True, capture_output=True)
        self.state = {"pid": 1001, "ticks": 500, "exe": None, "running": False, "fail_restart": False}

        # Fake `sv` executable updates our simulated process state file
        self.sv_log = self.root / "sv.log"
        self.sv_bin = self.prefix / "bin/sv"
        self.sv_bin.write_text(
            "#!/bin/sh\n"
            f"echo \"$*\" >> '{self.sv_log}'\n"
            f"if [ -f '{self.root}/sv-fail' ]; then exit 1; fi\n"
            f"if [ \"$1\" = 'down' ]; then rm -f '{self.root}/running-exe' '{self.root}/running-mcp'; fi\n"
            f"if [ \"$1\" = 'start' ]; then\n"
            f"  target=$(readlink -f '{self.home}/.local/lib/codex/transport/tunnel-client/current/tunnel-client')\n"
            f"  printf '%s' \"$target\" > '{self.root}/running-exe'\n"
            f"  mcp='{self.home}/.local/lib/codex/mcp/termux-shell/current/termux-shell-mcp'\n"
            f"  if [ -f \"$mcp\" ]; then readlink -f \"$mcp\" > '{self.root}/running-mcp'; fi\n"
            f"  n=$(cat '{self.root}/pid-seq' 2>/dev/null || echo 1001)\n"
            f"  n=$((n + 1))\n"
            f"  printf '%s' \"$n\" > '{self.root}/pid-seq'\n"
            f"fi\n"
            "exit 0\n"
        )
        os.chmod(self.sv_bin, 0o755)

    def _install_gen(self, version: str, content: bytes = b"#!/bin/sh\nexit 0\n"):
        gdir = self.home / ".local/lib/codex/transport/tunnel-client/generations" / version
        gdir.mkdir(parents=True, exist_ok=True)
        b = gdir / "tunnel-client"
        b.write_bytes(content)
        os.chmod(b, 0o755)
        self._sign_test_generation(gdir, b)
        return b

    def _sign_test_generation(self, gdir: Path, binary: Path, *, direct=False, sequence=13, commit="a" * 40):
        signed = gdir / "signed"
        signed.mkdir(exist_ok=True)
        public = signed / "release-public-key.pem"
        public.write_bytes(self.test_public_key.read_bytes())
        sums = signed / "SHA256SUMS"
        binary_entry = f"{hashlib.sha256(binary.read_bytes()).hexdigest()}  bin/{binary.name}\n"
        if direct:
            sums.write_text(binary_entry)
        else:
            # Match install.sh: the signed release lists the archive digest,
            # while the extracted bundle lists its own files. Only the latter
            # and the signature/sidecar are retained after installation.
            packaged = gdir / "bin" / binary.name
            packaged.parent.mkdir(exist_ok=True)
            packaged.write_bytes(binary.read_bytes())
            packaged.chmod(0o755)
            bundle_sums = gdir / "SHA256SUMS"
            bundle_sums.write_text(binary_entry)
            archive = io.BytesIO()
            with tarfile.open(fileobj=archive, mode="w:gz") as bundle:
                bundle.add(packaged, arcname=f"bin/{binary.name}")
                bundle.add(bundle_sums, arcname="SHA256SUMS")
            archive_name = f"{binary.name}-aarch64-linux-android.tar.gz"
            archive_entry = f"{hashlib.sha256(archive.getvalue()).hexdigest()}  {archive_name}\n"
            (signed / f"{archive_name}.sha256").write_text(archive_entry)
            sums.write_text(
                "# format=codex-release-sums-v1\n"
                f"# component={binary.name}\n"
                f"# sequence={sequence}\n"
                f"# commit={commit}\n"
                + archive_entry
            )
        self._sign_manifest(sums)

    def _sign_manifest(self, sums: Path):
        subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", str(self.test_private_key), "-rawin",
                        "-in", str(sums), "-out", str(sums.with_name("SHA256SUMS.sig"))],
                       check=True, capture_output=True)

    def _runner_selection(self, version):
        sup = ServiceSupervisor(
            component="mcp/termux-shell",
            binary_name="termux-shell-mcp",
            service_name="termux-shell-tunnel",
            runner_component="transport/tunnel-client",
            runner_binary="tunnel-client",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
        )
        sup.runner_current_link.symlink_to(f"generations/{version}")
        return sup

    def _live_stop_fixture(self, nested=False, late=False):
        """An owned service exits before its descendant finishes cleanup."""
        fixture = self.root / "stop-fixture.py"
        release = self.root / "release-descendant"
        fixture.write_text(
            "import json,os,subprocess,sys,time\n"
            "from pathlib import Path\n"
            "role,release=sys.argv[1:]\n"
            "if role=='late':\n"
            " print('[]',flush=True);sys.stdin.readline()\n"
            "if role=='leaf':\n"
            " print('[]',flush=True)\n"
            " deadline=time.monotonic()+10\n"
            " while not Path(release).exists() and time.monotonic()<deadline: time.sleep(.01)\n"
            "else:\n"
            " child_role='branch' if role=='nested' else 'leaf'\n"
            " child=subprocess.Popen([sys.executable,'-u',__file__,child_role,release],"
            "stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True)\n"
            " descendants=json.loads(child.stdout.readline())\n"
            " print(json.dumps([child.pid,*descendants]),flush=True)\n"
            " sys.stdin.readline()\n"
            " if child_role=='branch':\n"
            "  child.stdin.write('stop\\n');child.stdin.flush();child.wait(timeout=2)\n"
        )
        process = subprocess.Popen(
            [sys.executable, "-u", str(fixture),
             "late" if late else "nested" if nested else "direct", str(release)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        children = json.loads(process.stdout.readline())
        identities = [(pid, proc_start_ticks(pid)) for pid in children]
        root_ticks = proc_start_ticks(process.pid)
        self.assertIsNotNone(root_ticks)
        self.assertTrue(all(ticks is not None for _, ticks in identities))
        spawned = False

        def stop_parent(action, _timeout):
            nonlocal spawned
            self.assertEqual(action, "down")
            if process.poll() is None:
                if late and not spawned:
                    process.stdin.write("spawn\n")
                    process.stdin.flush()
                    identities.extend((pid, proc_start_ticks(pid))
                                      for pid in json.loads(process.stdout.readline()))
                    self.assertTrue(all(ticks is not None for _, ticks in identities))
                    spawned = True
                    return
                process.stdin.write("stop\n")
                process.stdin.flush()
                process.wait(timeout=2)

        def inspect():
            if late and spawned:
                stop_parent("down", 2)
            return ({"state": "running", "pid": process.pid, "start_ticks": root_ticks}
                    if process.poll() is None else {"state": "stopped"})

        def cleanup():
            release.touch()
            stop_parent("down", 2)
            stop_parent("down", 2)
            deadline = time.monotonic() + 3
            while any(proc_start_ticks(pid) == ticks for pid, ticks in identities):
                if time.monotonic() >= deadline:
                    self.fail("owned stop fixture did not exit after releasing its cleanup gate")
                time.sleep(.01)
            for pipe in (process.stdin, process.stdout, process.stderr):
                pipe.close()

        self.addCleanup(cleanup)
        return identities, inspect, stop_parent, release

    def test_direct_service_stop_waits_for_observed_descendants(self):
        identities, inspect, stop_parent, release = self._live_stop_fixture()
        sup = ServiceSupervisor(component="providers/chatgpt", binary_name="chatgpt-provider",
                                service_name="chatgpt-provider", home=self.home, prefix=self.prefix)
        with mock.patch.object(sup, "_inspect_running", side_effect=inspect), mock.patch.object(
            sup, "_run_sv", side_effect=stop_parent,
        ):
            with self.assertRaisesRegex(SupervisionError, "children stopped"):
                sup._stop_service(timeout=.1)
            self.assertTrue(any(proc_start_ticks(pid) == ticks for pid, ticks in identities))
            # A failed stop must not forget the children when its parent is already down.
            with self.assertRaisesRegex(SupervisionError, "children stopped"):
                sup._stop_service(timeout=.1)
            release.touch()
            sup._stop_service(timeout=2)

    def test_stop_observes_child_spawned_after_initial_snapshot(self):
        identities, inspect, stop_parent, release = self._live_stop_fixture(late=True)
        sup = ServiceSupervisor(component="mcp/termux-shell", binary_name="termux-shell-mcp",
                                runner_component="transport/tunnel-client", runner_binary="tunnel-client",
                                service_name="fixture", home=self.home, prefix=self.prefix)
        with mock.patch.object(sup, "_inspect_running", side_effect=inspect), mock.patch.object(
            sup, "_run_sv", side_effect=stop_parent,
        ):
            with self.assertRaisesRegex(SupervisionError, "children stopped"):
                sup._stop_service(timeout=.1)
            self.assertEqual(len(identities), 1)
            self.assertEqual(proc_start_ticks(identities[0][0]), identities[0][1])
            release.touch()
            sup._stop_service(timeout=2)

    def test_stop_observation_retains_orphans_but_excludes_reused_parents_and_siblings(self):
        records = {100: ("S", 1, 99), 200: ("S", 1, 20), 300: ("S", 100, 30),
                   400: ("S", 200, 40), 500: ("S", 1, 50), 600: ("Z", 200, 60)}
        with mock.patch("scripts.runit_service._proc_record", side_effect=records.get), mock.patch(
            "scripts.runit_service.Path.iterdir", return_value=[Path(f"/proc/{pid}") for pid in records],
        ):
            observed = _observe_owned_processes({(100, 10), (200, 20)})
        self.assertEqual(observed, {(200, 20), (400, 40)})

    def test_stop_observation_rejects_unreadable_owned_process(self):
        ticks = proc_start_ticks(os.getpid())
        with mock.patch("scripts.runit_service.Path.read_text", side_effect=PermissionError("denied")):
            with self.assertRaisesRegex(SupervisionError, "cannot inspect process.*denied"):
                _observe_owned_processes({(os.getpid(), ticks)})

    def test_failed_observation_preserves_newly_proved_child_ownership(self):
        records = {100: ("S", 1, 10), 200: ("S", 100, 20), 300: ("S", 100, 30)}
        reads = {}

        def read(pid):
            reads[pid] = reads.get(pid, 0) + 1
            if pid == 300 and reads[pid] > 1:
                raise SupervisionError("injected process observation failure")
            return records.get(pid)

        known = {(100, 10)}
        with mock.patch("scripts.runit_service._proc_record", side_effect=read), mock.patch(
            "scripts.runit_service.Path.iterdir", return_value=[Path(f"/proc/{pid}") for pid in records],
        ):
            with self.assertRaisesRegex(SupervisionError, "observation failure"):
                _observe_owned_processes(known)
        self.assertIn((200, 20), known)

    def test_forced_stop_does_not_signal_replaced_service_incarnation(self):
        for replacement in ((200, 20), (100, 11)):
            with self.subTest(replacement=replacement):
                sup = ServiceSupervisor(component="transport/tunnel-client", binary_name="tunnel-client",
                                        service_name="fixture", home=self.home, prefix=self.prefix,
                                        proc_reader=lambda _: None)
                current = {"state": "running", "pid": 100, "start_ticks": 10}
                actions = []

                def operate(action, _timeout):
                    actions.append(action)
                    current.update(pid=replacement[0], start_ticks=replacement[1])

                with mock.patch.object(sup, "_inspect_running", side_effect=lambda: dict(current)), mock.patch.object(
                    sup, "_run_sv", side_effect=operate,
                ):
                    with self.assertRaisesRegex(SupervisionError, "incarnation changed"):
                        sup._stop_service(timeout=0, force=True)
                self.assertEqual(actions, ["down"])

    def test_service_stop_waits_for_observed_grandchild_after_both_parents_exit(self):
        identities, inspect, stop_parent, release = self._live_stop_fixture(nested=True)
        sup = ServiceSupervisor(component="transport/tunnel-client", binary_name="tunnel-client",
                                service_name="fixture", home=self.home, prefix=self.prefix)
        with mock.patch.object(sup, "_inspect_running", side_effect=inspect), mock.patch.object(
            sup, "_run_sv", side_effect=stop_parent,
        ):
            with self.assertRaisesRegex(SupervisionError, "children stopped"):
                sup._stop_service(timeout=.1)
            self.assertIsNone(proc_start_ticks(identities[0][0]))
            self.assertEqual(proc_start_ticks(identities[1][0]), identities[1][1])
            release.touch()
            sup._stop_service(timeout=2)

    def test_runner_generation_accepts_archive_and_direct_binary_signatures(self):
        binary = self._install_gen("v0.0.21-aabbccdd")
        sup = self._runner_selection(binary.parent.name)
        signed = binary.parent / "signed"
        for layout in ("current", "legacy-no-key-copy", "no-optional-sidecar", "direct-binary"):
            with self.subTest(layout=layout):
                if layout == "legacy-no-key-copy":
                    (signed / "release-public-key.pem").unlink()
                elif layout == "no-optional-sidecar":
                    (signed / "tunnel-client-aarch64-linux-android.tar.gz.sha256").unlink()
                elif layout == "direct-binary":
                    self._sign_test_generation(binary.parent, binary, direct=True)
                    (binary.parent / "SHA256SUMS").unlink()
                result = sup.selected_runner_generation()
                self.assertTrue(result["valid"])
                self.assertEqual(result["binary_sha256"], hashlib.sha256(binary.read_bytes()).hexdigest())
                self.assertEqual(result["binary_path"], str(binary.resolve()))

    def test_rotated_key_preserves_running_and_rollback_generations(self):
        old = self._install_gen("v0.0.20", b"old")
        legacy = self._install_gen("v0.0.19", b"legacy")
        (legacy.parent / "signed/release-public-key.pem").unlink()
        sup = self._sup()
        sup.activate(old.parent.name)
        sup.enroll(exec_args=["run"])
        (self.root / "running-exe").write_text(str(old.resolve()))
        retired = self.test_public_key.parent / "retired-keys"
        retired.mkdir(mode=0o700)
        old_key = self.test_public_key.read_bytes()
        (retired / (hashlib.sha256(old_key).hexdigest() + ".pem")).write_bytes(old_key)
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(self.test_private_key)],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(self.test_private_key), "-pubout", "-out", str(self.test_public_key)],
                       check=True, capture_output=True)
        new = self._install_gen("v0.0.21", b"new")
        self.assertTrue(sup.selected_generation()["valid"])
        self.assertTrue(sup._component_generation(legacy.parent.name)["valid"])
        self.assertEqual(sup.activate(new.parent.name, busy_check_cmd=["true"])["activation_state"], "active")
        self.assertEqual(sup.rollback(busy_check_cmd=["true"])["activation_state"], "active")
        self.assertEqual(sup.selected_generation()["version"], old.parent.name)
        (retired / (hashlib.sha256(old_key).hexdigest() + ".pem")).unlink()
        self.assertFalse(sup.selected_generation()["valid"])
        self.assertFalse(sup._component_generation(legacy.parent.name)["valid"])
        self.assertTrue(sup._component_generation(new.parent.name)["valid"])

    def test_runner_generation_rejects_corrupt_or_missing_evidence(self):
        for failure in (
            "root-binary", "packaged-binary", "missing-inner-manifest", "duplicate-inner-entry",
            "bad-signature", "missing-signature", "wrong-key", "missing-trusted-key", "bad-sidecar",
            "wrong-component", "missing-archive-entry", "duplicate-signed-entry", "bad-signed-digest",
            "direct-binary-mismatch", "symlink-inner-manifest",
        ):
            with self.subTest(failure=failure):
                binary = self._install_gen(failure)
                sup = self._runner_selection(failure)
                signed = binary.parent / "signed"
                release_sums = signed / "SHA256SUMS"
                inner_sums = binary.parent / "SHA256SUMS"
                if failure == "root-binary":
                    binary.write_bytes(b"tampered")
                elif failure == "packaged-binary":
                    (binary.parent / "bin/tunnel-client").write_bytes(b"tampered")
                elif failure == "missing-inner-manifest":
                    inner_sums.unlink()
                elif failure == "duplicate-inner-entry":
                    inner_sums.write_text(inner_sums.read_text() * 2)
                elif failure == "bad-signature":
                    (signed / "SHA256SUMS.sig").write_bytes(b"x" * 64)
                elif failure == "missing-signature":
                    (signed / "SHA256SUMS.sig").unlink()
                elif failure == "wrong-key":
                    (signed / "release-public-key.pem").write_bytes(b"not the trusted key")
                elif failure == "missing-trusted-key":
                    self.test_public_key.rename(self.root / "saved-key.pem")
                elif failure == "bad-sidecar":
                    (signed / "tunnel-client-aarch64-linux-android.tar.gz.sha256").write_text(
                        f"{'0' * 64}  tunnel-client-aarch64-linux-android.tar.gz\n"
                    )
                elif failure in ("wrong-component", "missing-archive-entry", "duplicate-signed-entry", "bad-signed-digest"):
                    lines = release_sums.read_text().splitlines()
                    if failure == "wrong-component":
                        lines[1] = "# component=termux-shell-mcp"
                    elif failure == "missing-archive-entry":
                        lines[-1] = lines[-1].replace("tunnel-client", "other-component")
                    elif failure == "duplicate-signed-entry":
                        lines.append(lines[-1])
                    else:
                        lines[-1] = "bad  tunnel-client-aarch64-linux-android.tar.gz"
                    release_sums.write_text("\n".join(lines) + "\n")
                    self._sign_manifest(release_sums)
                elif failure == "direct-binary-mismatch":
                    self._sign_test_generation(binary.parent, binary, direct=True)
                    binary.write_bytes(b"tampered")
                elif failure == "symlink-inner-manifest":
                    target = inner_sums.with_name("other-sums")
                    inner_sums.rename(target)
                    inner_sums.symlink_to(target)
                try:
                    result = sup.selected_runner_generation()
                    self.assertFalse(result["valid"])
                    self.assertIsNone(result["binary_sha256"])
                finally:
                    sup.runner_current_link.unlink()
                    if failure == "missing-trusted-key":
                        (self.root / "saved-key.pem").rename(self.test_public_key)

    def test_all_installer_component_names_and_generation_paths(self):
        components = (
            ("providers/chatgpt", "chatgpt-provider"),
            ("transport/tunnel-client", "tunnel-client"),
            ("mcp/termux-shell", "termux-shell-mcp"),
            ("mcp/termux-codex", "termux-codex-mcp"),
            ("mcp/termux-chatgpt", "termux-chatgpt-mcp"),
            ("mcp/termux-orch", "termux-orch"),
        )
        runner = self._install_gen("v0.0.21-aabbccdd")
        (runner.parent.parent.parent / "current").symlink_to(f"generations/{runner.parent.name}")
        for component, name in components:
            with self.subTest(component=component):
                wrapped = component.startswith("mcp/")
                sup = ServiceSupervisor(
                    component=component, binary_name=name, service_name=name,
                    runner_component="transport/tunnel-client" if wrapped else None,
                    runner_binary="tunnel-client" if wrapped else None,
                    home=self.home, prefix=self.prefix, sv_bin=str(self.sv_bin),
                    proc_reader=self._proc_reader,
                )
                for version in ("0.1.0-aaaaaaaa", "0.1.0-bbbbbbbb"):
                    binary = sup.generation_binary(version)
                    binary.parent.mkdir(parents=True)
                    if component == "providers/chatgpt":
                        # The Provider now requires its actual state
                        # compatibility command even before dormant selection.
                        data = {"activation_fence_version": PROVIDER_ACTIVATION_PROTOCOL, "writer_schema": 4,
                                "disk_schema": 0, "state_identity": "a" * 64,
                                "state_digest": None, "native_pending": 0,
                                "bind": "127.0.0.1:4319", "profile_lock": None}
                        binary.write_text(f"#!{sys.executable}\nimport sys\n"
                                          f"assert sys.argv[1:] == ['activation-check']\n"
                                          f"print({json.dumps(json.dumps(data))})\n# {version}\n")
                    else:
                        binary.write_bytes(version.encode())
                    binary.chmod(0o755)
                    self._sign_test_generation(binary.parent, binary)
                    self.assertTrue(sup.activate(version)["selected_generation"]["valid"])
                if component == "providers/chatgpt":
                    self.assertEqual(sup.selected_generation()["version"], "0.1.0-aaaaaaaa")
                    self.assertIsNone(sup.selected_generation()["previous_version"])
                    with self.assertRaisesRegex(SupervisionError, "no previous generation"):
                        sup.rollback()
                else:
                    self.assertTrue(sup.rollback()["selected_generation"]["valid"])
                    self.assertEqual(sup.selected_generation()["version"], "0.1.0-aaaaaaaa")
                    self.assertEqual(sup.selected_generation()["previous_version"], "0.1.0-bbbbbbbb")
                if wrapped:
                    self.assertTrue(sup.selected_runner_generation()["valid"])
                enrollment = sup.enroll(exec_args=["serve" if component == "providers/chatgpt" else "run"])
                self.assertTrue(enrollment["enrolled"])
                expected = sup.runner_current_link / "tunnel-client" if wrapped else sup.current_link / name
                self.assertEqual(enrollment["stable_bin"], str(expected))
                if name.endswith("-mcp"):
                    short = name.removesuffix("-mcp")
                    wrong = sup.generation_dir("0.1.0-aaaaaaaa") / short
                    wrong.write_bytes(b"wrong identity")
                    wrong.chmod(0o755)
                    wrong_sup = ServiceSupervisor(
                        component=component, binary_name=short, service_name=name,
                        home=self.home, prefix=self.prefix,
                    )
                    self.assertFalse(wrong_sup.selected_generation()["valid"])
                    sums = sup.current_link / "signed/SHA256SUMS"
                    original = sums.read_text()
                    for malformed in (
                        original.replace(f"# component={name}", f"# component={short}"),
                        original.replace(f"{name}-aarch64", f"{short}-aarch64"),
                    ):
                        sums.write_text(malformed)
                        self._sign_manifest(sums)
                        self.assertFalse(sup.selected_generation()["valid"])
                    sums.write_text(original)
                    self._sign_manifest(sums)
                    self.assertTrue(sup.selected_generation()["valid"])
                # The runner fixture must remain selected for subsequent MCP cases.
                if component == "transport/tunnel-client":
                    sup.current_link.unlink()
                    sup.current_link.symlink_to(f"generations/{runner.parent.name}")

    def test_activation_and_rollback_reject_unverified_target_before_side_effects(self):
        old = self._install_gen("v0.0.19", b"old")
        current = self._install_gen("v0.0.20", b"current")
        candidate = self._install_gen("v0.0.21", b"candidate")
        sup = self._sup()
        sup.activate(old.parent.name)
        sup.activate(current.parent.name)
        sup.enroll(exec_args=["run"])
        (self.root / "running-exe").write_text(str(current.resolve()))
        candidate.write_bytes(b"tampered candidate")
        with self.assertRaisesRegex(SupervisionError, "generation missing or invalid"):
            sup.activate(candidate.parent.name, busy_check_cmd=["true"])
        old.write_bytes(b"tampered previous")
        with self.assertRaisesRegex(SupervisionError, "generation missing or invalid"):
            sup.rollback(busy_check_cmd=["true"])
        candidate.write_bytes(b"candidate")
        current.write_bytes(b"tampered current")
        with self.assertRaisesRegex(SupervisionError, "verified rollback generation"):
            sup.activate(candidate.parent.name, busy_check_cmd=["true"])
        self.assertEqual(sup.current_link.readlink(), Path("generations/v0.0.20"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/v0.0.19"))
        self.assertFalse(self.sv_log.exists())

    def test_runner_only_reload_preserves_component_rollback_slot(self):
        old_runner = self._install_gen("v0.0.20", b"runner-old")
        new_runner = self._install_gen("v0.0.21", b"runner-new")
        sup = self._runner_selection(new_runner.parent.name)
        sup._proc_reader = self._proc_reader
        sup.runner_root.joinpath("previous").symlink_to(f"generations/{old_runner.parent.name}")
        for version in ("0.1.0", "0.2.0"):
            binary = sup.generation_binary(version)
            binary.parent.mkdir(parents=True)
            binary.write_bytes(version.encode())
            binary.chmod(0o755)
            self._sign_test_generation(binary.parent, binary)
            sup.activate(version)
        sup.enroll(exec_args=["run"])
        (self.root / "running-exe").write_text(str(old_runner.resolve()))
        (self.root / "running-mcp").write_text(str(binary.resolve()))
        pending = sup.activate("0.2.0")
        self.assertEqual(pending["activation_state"], "pending_activation")
        self.assertFalse(self.sv_log.exists())
        with self.assertRaisesRegex(SupervisionError, "recovery incomplete"):
            sup.activate("0.2.0", busy_check_cmd=["true"], readiness_cmd=["false"], restart_timeout=0.4)
        selected = sup.selected_generation()
        self.assertEqual(selected["version"], "0.2.0")
        self.assertEqual(selected["previous_version"], "0.1.0")
        self.assertTrue(selected["valid"])
        self.assertEqual(sup.runner_current_link.readlink(), Path("generations/v0.0.21"))
        self.assertEqual(sup.runner_root.joinpath("previous").readlink(), Path("generations/v0.0.20"))

    def _proc_reader(self, _service_dir: Path) -> dict:
        exe_file = self.root / "running-exe"
        if not exe_file.exists():
            return {"enrolled": True, "state": "stopped", "pid": None, "exe": None, "start_ticks": None}
        pid = int((self.root / "pid-seq").read_text()) if (self.root / "pid-seq").exists() else 1001
        child = self.root / "running-mcp"
        return {
            "enrolled": True,
            "state": "running",
            "pid": pid,
            "exe": exe_file.read_text().strip(),
            "start_ticks": pid * 10,
            "child_exes": [child.read_text().strip()] if child.exists() else [],
        }

    def _sup(self) -> ServiceSupervisor:
        return ServiceSupervisor(
            component="transport/tunnel-client",
            binary_name="tunnel-client",
            service_name="termux-shell-tunnel",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
            proc_reader=self._proc_reader,
        )

    def test_unenrolled_activate_never_auto_enrolls_service(self):
        self._install_gen("v0.0.20")
        sup = self._sup()
        res = sup.activate("v0.0.20")
        self.assertEqual(res["activation_state"], "not_enrolled")
        self.assertEqual(res["selected_generation"]["version"], "v0.0.20")
        self.assertFalse(sup.is_enrolled())

    def test_stopped_service_does_not_use_logger_pid(self):
        sup = self._sup()
        sup._proc_reader = None
        self._install_gen("v0.0.20")
        sup.activate("v0.0.20")
        sup.enroll(exec_args=[])
        output = f"down: {sup.service_dir}: 0s, normally up; run: log: (pid {os.getpid()}) 4s\n"
        stopped = subprocess.CompletedProcess([], 0, stdout=output, stderr="")
        with mock.patch("scripts.runit_service.subprocess.run", return_value=stopped):
            status = sup.status()["running_generation"]
        self.assertEqual(status["state"], "stopped")
        self.assertIsNone(status["pid"])
        self.assertIsNone(status["exe"])

    def test_health_probe_requires_a_fresh_endpoint_even_if_old_port_answers(self):
        sup = self._sup()
        sup.state_dir.mkdir(parents=True)
        health = sup.state_dir / "health.url"
        health.write_text("http://127.0.0.1:41001\n")
        old = sup._health_file_stamp()
        with mock.patch("scripts.runit_service.http.client.HTTPConnection") as connection:
            connection.return_value.getresponse.return_value.status = 200
            self.assertFalse(sup._tunnel_ready(old, 1))
            connection.assert_not_called()
            next_health = health.with_suffix(".new")
            next_health.write_text("http://127.0.0.1:41002\n")
            next_health.replace(health)
            self.assertTrue(sup._tunnel_ready(old, 1))
            connection.assert_called_once_with("127.0.0.1", 41002, timeout=1)
            connection.return_value.request.assert_called_once_with("GET", "/readyz")
            health.unlink()
            self.assertFalse(sup._tunnel_ready(None, 1, required=True))

    def test_enroll_uses_stable_current_symlink_and_tracks_three_states(self):
        b20 = self._install_gen("v0.0.20", b"bin-20")
        b21 = self._install_gen("v0.0.21", b"bin-21")
        sup = self._sup()
        sup.activate("v0.0.20")

        enr = sup.enroll(exec_args=["run", "--profile", "shell"], extra_env={"FOO": "bar"})
        self.assertTrue(enr["enrolled"])
        run_txt = (self.prefix / "var/service/termux-shell-tunnel/run").read_text()
        # Stable `current` symlink (NEVER hardcoded version path!)
        self.assertIn(".local/lib/codex/transport/tunnel-client/current/tunnel-client", run_txt)
        self.assertNotIn("v0.0.20", run_txt)

        # Simulate service running v0.0.20
        (self.root / "running-exe").write_text(str(b20.resolve()))
        (self.root / "pid-seq").write_text("1001")
        st_active = sup.status()
        self.assertEqual(st_active["activation_state"], "active")
        self.assertEqual(st_active["running_generation"]["version"], "v0.0.20")

        # Busy guard fences selection; the old generation remains selected.
        st_busy = sup.activate("v0.0.21", busy_check_cmd=["sh", "-c", "echo active_lease >&2; exit 1"])
        self.assertEqual(st_busy["activation_state"], "pending_activation")
        self.assertEqual(st_busy["selected_generation"]["version"], "v0.0.20")
        self.assertEqual(st_busy["running_generation"]["version"], "v0.0.20")
        self.assertEqual(st_busy["deferred_reason"], "active_lease")

        # Re-running activate("v0.0.21") once idle performs the deferred selection.
        st_up = sup.activate("v0.0.21", busy_check_cmd=["true"], readiness_cmd=["true"])
        self.assertEqual(st_up["activation_state"], "active")
        self.assertEqual(st_up["selected_generation"]["version"], "v0.0.21")
        self.assertEqual(st_up["running_generation"]["version"], "v0.0.21")
        self.assertEqual(st_up["running_generation"]["exe"], str(b21.resolve()))

        # Rollback restores v0.0.20 cleanly
        st_rb = sup.rollback(busy_check_cmd=["true"], readiness_cmd=["true"])
        self.assertEqual(st_rb["activation_state"], "active")
        self.assertEqual(st_rb["selected_generation"]["version"], "v0.0.20")
        self.assertEqual(st_rb["running_generation"]["version"], "v0.0.20")

    def test_busy_guard_rejection_never_changes_current_generation(self):
        b20 = self._install_gen("v0.0.20", b"bin-20")
        self._install_gen("v0.0.21", b"bin-21")
        sup = self._sup()
        sup.activate("v0.0.20")
        sup.enroll(exec_args=["run"])
        (self.root / "running-exe").write_text(str(b20.resolve()))
        (self.root / "pid-seq").write_text("1001")

        rejected = sup.activate("v0.0.21", busy_check_cmd=["sh", "-c", "exit 1"])
        self.assertEqual(rejected["activation_state"], "pending_activation")
        self.assertEqual(sup._read_link_version(sup.current_link), "v0.0.20")

        missing = sup.activate("v0.0.21")
        self.assertEqual(missing["activation_state"], "pending_activation")
        self.assertEqual(sup._read_link_version(sup.current_link), "v0.0.20")

        real_run = subprocess.run

        def unavailable_guard(cmd, *args, **kwargs):
            if cmd == ["missing-busy-check"]:
                raise OSError("guard unavailable")
            return real_run(cmd, *args, **kwargs)

        with mock.patch("scripts.runit_service.subprocess.run", side_effect=unavailable_guard):
            unknown = sup.activate("v0.0.21", busy_check_cmd=["missing-busy-check"])
        self.assertEqual(unknown["activation_state"], "pending_activation")
        self.assertEqual(sup._read_link_version(sup.current_link), "v0.0.20")

    def _provider_fixture_source(self, sup, state, identity, bind, args, version, *, conservative_originals=False):
        # This signed executable fixture models only the persistence owner's
        # response contract. The real Core census is tested in Rust, not here.
        return (f"#!{sys.executable}\n"
                "import sys, json, hashlib, os, fcntl, stat\nfrom pathlib import Path\n"
                f"p=Path({str(state)!r}); root=Path({str(self.root)!r})\n"
                f"marker_path=Path({str(sup.active_marker_path)!r})\n"
                f"activation_path=Path({str(sup.comp_root / '.activation.lock')!r})\n"
                f"serve_args={args!r}; identity={identity!r}; bind={bind!r}\n"
                f"protocol={PROVIDER_ACTIVATION_PROTOCOL}\n"
                f"conservative_originals={conservative_originals!r}\n" + textwrap.dedent('''
            def read():
                raw=p.read_bytes() if p.exists() else None
                data=json.loads(raw) if raw is not None else {'schema_version':0}
                assert data['schema_version'] in (0,3,4)
                return raw,data
            def probe():
                raw,data=read()
                lock=root/'fixture-profile.lock'
                meta=lock.stat() if lock.exists() else None
                return dict(activation_fence_version=protocol,writer_schema=4,
                    disk_schema=data['schema_version'],state_identity=identity,
                    state_digest=hashlib.sha256(raw).hexdigest() if raw is not None else None,
                    native_pending=(len(data.get('native_admissions',[])) +
                        (sum(o.get('result') is None for o in data.get('originals',[]))
                         if conservative_originals else 0)),bind=bind,
                    profile_lock=[meta.st_dev,meta.st_ino] if meta is not None else None)
            def write(data):
                temp=p.with_suffix('.owned-tmp')
                with temp.open('wb') as out:
                    out.write(json.dumps(data,separators=(',',':')).encode())
                    out.flush(); os.fsync(out.fileno())
                os.replace(temp,p)
            if sys.argv[1]=='activation-check':
                assert sys.argv[2:]==serve_args
                print(json.dumps(probe())); sys.exit(0)
            assert sys.argv[1]=='activation-cutoff'
            assert sys.argv[-len(serve_args):]==serve_args
            options=dict(zip(sys.argv[2:-len(serve_args):2],sys.argv[3:-len(serve_args):2]))
            assert set(options)=={'--mode','--activation-fd','--activation-id','--producer-route','--expected-state-digest'}
            fd=int(options['--activation-fd'])
            inherited=os.fstat(fd); named=activation_path.stat()
            assert (inherited.st_dev,inherited.st_ino)==(named.st_dev,named.st_ino)
            assert 'FLOCK  ADVISORY  WRITE' in Path(f'/proc/self/fdinfo/{fd}').read_text()
            marker=json.loads(marker_path.read_text()); mode=options['--mode']
            assert marker['phase']=='pending' and marker['activation_fence_version']==protocol
            assert marker['component']=='providers/chatgpt'
            assert marker['activation_id']==options['--activation-id']
            assert marker['cutover']['producer_route']==options['--producer-route']=='stock'
            assert marker['snapshot']['state_digest']==options['--expected-state-digest']
            assert (mode=='prepare' and marker['stage']=='cohort_preparing') or (mode=='restore' and marker['stage']=='restoring') or (mode=='inspect' and marker['stage'] in ('cohort_preparing','prepared','rollback_verified','restoring'))
            refs=[marker['target'],marker['rollback']]
            image=Path(__file__)
            assert any(ref and ref['version']==image.parent.name and ref['sha256']==hashlib.sha256(image.read_bytes()).hexdigest() for ref in refs)
            lease=(root/'fixture-profile.lock').open('rb')
            stat_lock=os.fstat(lease.fileno())
            assert stat.S_ISREG(stat_lock.st_mode) and stat_lock.st_mode & 0o077 == 0
            assert [stat_lock.st_dev,stat_lock.st_ino]==marker['cutover']['profile_lock']
            fcntl.flock(lease,fcntl.LOCK_EX|fcntl.LOCK_NB)
            raw,data=read()
            projection=json.dumps(dict(schema_version=3,entries=data['entries']),separators=(',',':')).encode()
            assert hashlib.sha256(projection).hexdigest()==options['--expected-state-digest']
            if data['schema_version']==3:
                assert raw==projection
                if mode=='prepare':
                    ids=json.loads((root/'census-input.json').read_text())
                    data=dict(schema_version=4,entries=data['entries'],producer_cohorts=[dict(activation_id=marker['activation_id'],prior_threads=ids)])
                    write(data)
                    with (root/'cutoff-preparations').open('a') as log: log.write(marker['activation_id']+'\\n')
            else:
                assert len(data['producer_cohorts'])==1
                assert data['producer_cohorts'][0]['activation_id']==marker['activation_id']
            cutoff=data.get('producer_cohorts',[None])[0]
            metadata_only=set(data) in ({'schema_version','entries'},{'schema_version','entries','producer_cohorts'})
            cutoff_digest=hashlib.sha256(json.dumps(cutoff,sort_keys=True,separators=(',',':')).encode()).hexdigest() if cutoff is not None else None
            if cutoff_digest is not None and marker['cutover']['cutoff_digest'] is not None:
                assert cutoff_digest==marker['cutover']['cutoff_digest']
            if mode=='restore':
                assert metadata_only
                if cutoff is not None:
                    write(dict(schema_version=3,entries=data['entries']))
                cutoff=None; cutoff_digest=None
            print(json.dumps(dict(activation_fence_version=protocol,activation_id=marker['activation_id'],
                producer_route=options['--producer-route'],expected_state_digest=options['--expected-state-digest'],
                state='prepared' if cutoff is not None else 'legacy',cutoff_digest=cutoff_digest,
                prior_thread_count=len(cutoff['prior_threads']) if cutoff is not None else 0,
                metadata_only=metadata_only,probe=probe())))
        ''') + f"\n# {version}\n")

    def _provider_rollback_fixture(self, *, fresh=False, conservative_originals=False):
        sup = ServiceSupervisor(
            component="providers/chatgpt", binary_name="chatgpt-provider",
            service_name="chatgpt-provider", home=self.home, prefix=self.prefix,
            sv_bin=str(self.sv_bin), proc_reader=self._proc_reader,
        )
        state = self.root / "disposable-response-state.json"
        (self.root / "fixture-profile").mkdir(mode=0o700)
        (self.root / "fixture-profile.lock").touch(mode=0o600)
        (self.root / "census-input.json").write_text('["old-thread-fixture"]')
        if not fresh:
            state.write_text('{"schema_version":3,"entries":[]}')
        identity = hashlib.sha256(str(state).encode()).hexdigest()
        fixture = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_GET(self):
                if self.path != "/healthz":
                    self.send_error(404)
                    return
                exe = fixture.root / "running-exe"
                if not exe.exists():
                    self.send_error(503)
                    return
                version = Path(exe.read_text()).parent.name
                data = {"ok": True, "service": "chatgpt-provider"}
                if version not in ("legacy-v3", "older-v3"):
                    with (sup.comp_root / ".activation.lock").open("rb") as lock:
                        try:
                            fcntl.flock(lock, fcntl.LOCK_SH | fcntl.LOCK_NB)
                            fenced = False
                        except BlockingIOError:
                            fenced = True
                    marker = json.loads(sup.active_marker_path.read_text()) if sup.active_marker_path.exists() else {}
                    rollback = sup._read_link_version(sup.previous_link)
                    committed = (marker.get("phase") == "committed"
                                 and marker.get("component_version") == version
                                 and marker.get("component_sha256") == hashlib.sha256(Path(exe.read_text()).read_bytes()).hexdigest()
                                 and marker.get("state_identity") == identity
                                 and marker.get("writer_schema") == 4
                                 and marker.get("rollback_version") == rollback
                                 and marker.get("rollback_sha256") == (
                                     hashlib.sha256(sup.generation_binary(rollback).read_bytes()).hexdigest() if rollback else None)
                                 and marker.get("activation_fence_version") == PROVIDER_ACTIVATION_PROTOCOL)
                    stored = json.loads(state.read_text()) if state.exists() else {}
                    pending = len(stored.get("native_admissions", []))
                    if conservative_originals and version == "candidate-v4":
                        pending += sum(o.get("result") is None for o in stored.get("originals", []))
                    data.update(activation_fence_version=PROVIDER_ACTIVATION_PROTOCOL, state_identity=identity,
                                activation_supervised=True, activation_fenced=fenced,
                                activation_committed=committed, activation_idle=pending == 0)
                body = json.dumps(data).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        server = HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(server.server_close)
        self.addCleanup(thread.join, 3)
        self.addCleanup(server.shutdown)
        bind = f"127.0.0.1:{server.server_port}"
        args = ["--state", str(self.root / "configured state"), "--bind", bind]
        for version in ("legacy-v3", "older-v3", "candidate-v4", "compatible-v4"):
            binary = sup.generation_binary(version)
            binary.parent.mkdir(parents=True)
            if version in ("legacy-v3", "older-v3"):
                binary.write_text(f"#!{sys.executable}\nimport sys\n"
                                  "print(\"chatgpt-provider: unknown subcommand 'activation-check'\", file=sys.stderr)\n"
                                  "sys.exit(2)\n")
            else:
                # An executable signed fixture exercises the actual supervisor
                # subprocess, exact run arguments, and compatibility receipt.
                binary.write_text(self._provider_fixture_source(sup, state, identity, bind, args, version,
                    conservative_originals=conservative_originals and version == "candidate-v4"))
            binary.chmod(0o755)
            sequence = {"older-v3":10, "legacy-v3":11, "compatible-v4":12, "candidate-v4":13}[version]
            self._sign_test_generation(binary.parent, binary, sequence=sequence, commit=f"{sequence:040x}")
        # Represent the exact already-installed legacy generation, rather
        # than asking the new supervisor to pretend the v3 image has a probe.
        if fresh:
            sup.current_link.symlink_to("generations/candidate-v4")
            sup.enroll(exec_args=["serve", *args])
        else:
            sup.current_link.symlink_to("generations/legacy-v3")
            sup.previous_link.symlink_to("generations/older-v3")
            # Actual old-generation enrollment fixture, not a new enrollment.
            sup._enroll(exec_args=["serve", *args])
            (self.root / "running-exe").write_text(str(sup.generation_binary("legacy-v3")))
        (self.root / "pid-seq").write_text("2000")
        self.sv_bin.write_text(f"#!{sys.executable}\n"
            "import sys,os,json\nfrom pathlib import Path\n"
            f"root=Path({str(self.root)!r})\n"
            f"current=Path({str(sup.current_link / sup.binary_name)!r})\n"
            f"state=Path({str(state)!r})\n"
            "with (root/'sv.log').open('a') as f: f.write(sys.argv[1]+'\\n')\n"
            "if sys.argv[1]=='down': (root/'running-exe').unlink(missing_ok=True)\n"
            "if sys.argv[1]=='start':\n"
            "    image=current.resolve()\n"
            "    with (root/'started-images').open('a') as f: f.write(image.parent.name+'\\n')\n"
            "    (root/'running-exe').write_text(str(image))\n"
            "    p=root/'pid-seq';p.write_text(str(int(p.read_text())+1))\n"
            "    if (root/'fault-state').exists() and image.parent.name=='candidate-v4':\n"
            "        data=json.loads(state.read_text());data['native_admissions']=[dict(lane_id='original-fixture')]\n"
            "        state.write_text(json.dumps(data))\n")
        self.sv_bin.chmod(0o755)
        readiness = [sys.executable, "-c",
            f"from pathlib import Path; import sys; r=Path({str(self.root)!r}); "
            "sys.exit(int((r/'fail-readiness').exists() and 'candidate-v4' in (r/'running-exe').read_text()))"]
        return sup, state, readiness


    def _provider_phase_fixture(self):
        # Domain phase classification belongs to the real Provider tests. These
        # signed executable fixtures expose the two observed decoder contracts:
        # the old owner counts a retained reservation; the qualified pair does not.
        sup, state, readiness = self._provider_rollback_fixture(fresh=True, conservative_originals=True)
        self.assertEqual(sup.activate("candidate-v4", readiness_cmd=readiness,
                                      start_provider=True)["activation_state"], "active")
        prior = sup._component_generation("candidate-v4")
        probe = sup._provider_probe(prior)
        command, _, _ = sup._provider_command(prior, "activation-check")
        for version, sequence in (("phase-rollback-v4", 14), ("phase-candidate-v4", 15)):
            binary = sup.generation_binary(version)
            binary.parent.mkdir(parents=True)
            binary.write_text(self._provider_fixture_source(sup, state, probe["state_identity"],
                                                             probe["bind"], command[2:], version))
            binary.chmod(0o755)
            self._sign_test_generation(binary.parent, binary, sequence=sequence, commit=f"{sequence:040x}")
        state.write_text(json.dumps({"schema_version": 4, "entries": [], "originals": [
            {"lane_id": "retained-pre-native", "intent": {"frozen": True}, "attempts": []}
        ]}))
        readiness = [sys.executable, "-c",
            f"from pathlib import Path; import sys; r=Path({str(self.root)!r}); "
            "sys.exit(int((r/'fail-readiness').exists() and "
            "Path((r/'running-exe').read_text()).parent.name == 'phase-candidate-v4'))"]
        return sup, state, readiness

    def _phase_activate(self, sup, readiness, **kwargs):
        return sup.activate("phase-candidate-v4", provider_rollback_generation="phase-rollback-v4",
                            readiness_cmd=readiness, **kwargs)

    def test_provider_corrected_pair_classifies_quiescence_without_changing_stored_state(self):
        sup, state, readiness = self._provider_phase_fixture()
        before = state.read_bytes()
        prior = sup._provider_probe(sup._component_generation("candidate-v4"))
        pair = sup._provider_probe_pair(sup._component_generation("phase-candidate-v4"),
                                       sup._component_generation("phase-rollback-v4"))
        self.assertEqual((prior["native_pending"], pair["native_pending"]), (1, 0))
        self.assertTrue(sup._provider_same_state(prior, pair))
        with sup._activation_lock():
            self.assertFalse(sup._provider_health(prior)["activation_idle"])
            self.assertTrue(sup._provider_health(prior)["activation_fenced"])
        # No second external idle policy is needed under the actual EX permit.
        self.assertEqual(self._phase_activate(sup, readiness)["activation_state"], "active")
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(sup._provider_links(), ("phase-candidate-v4", "phase-rollback-v4"))
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["candidate-v4", "phase-rollback-v4", "phase-candidate-v4"])

    def test_provider_replacement_pair_must_agree_on_native_quiescence(self):
        sup, state, readiness = self._provider_phase_fixture()
        before, log, marker = state.read_bytes(), self.sv_log.read_bytes(), sup.active_marker_path.read_bytes()
        with self.assertRaisesRegex(SupervisionError, "pair disagrees on unresolved native effects"):
            sup.activate("phase-candidate-v4", provider_rollback_generation="candidate-v4",
                         readiness_cmd=readiness)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(sup.active_marker_path.read_bytes(), marker)

    def test_provider_live_shared_permit_blocks_phase_replacement_before_effect(self):
        sup, state, readiness = self._provider_phase_fixture()
        before, log, marker = state.read_bytes(), self.sv_log.read_bytes(), sup.active_marker_path.read_bytes()
        with (sup.comp_root / ".activation.lock").open("rb") as request_owner:
            fcntl.flock(request_owner, fcntl.LOCK_SH | fcntl.LOCK_NB)
            with self.assertRaisesRegex(SupervisionError, "another activation is running"):
                self._phase_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(sup.active_marker_path.read_bytes(), marker)

    def test_provider_phase_replacement_keeps_declared_guards_and_prior_fence_binding(self):
        sup, state, readiness = self._provider_phase_fixture()
        before, log, marker = state.read_bytes(), self.sv_log.read_bytes(), sup.active_marker_path.read_bytes()
        for guard in (["false"], [str(self.root / "unavailable-guard")]):
            with self.subTest(guard=guard):
                self.assertEqual(self._phase_activate(sup, readiness, busy_check_cmd=guard)
                                 ["activation_state"], "pending_activation")
        real_health = sup._provider_health
        for field in ("activation_fenced", "activation_committed"):
            with self.subTest(field=field), mock.patch.object(sup, "_provider_health",
                    side_effect=lambda probe: dict(real_health(probe), **{field: False})):
                self.assertEqual(self._phase_activate(sup, readiness)["activation_state"], "pending_activation")
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(sup.active_marker_path.read_bytes(), marker)

    def test_provider_phase_replacement_still_blocks_a_native_admission(self):
        sup, state, readiness = self._provider_phase_fixture()
        data = json.loads(state.read_text())
        data["native_admissions"] = [{"lane_id": "unresolved-native"}]
        state.write_text(json.dumps(data))
        before, log, marker = state.read_bytes(), self.sv_log.read_bytes(), sup.active_marker_path.read_bytes()
        self.assertEqual(self._phase_activate(sup, readiness)["activation_state"], "pending_activation")
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(sup.active_marker_path.read_bytes(), marker)

    def test_provider_resumed_drain_rechecks_native_quiescence_before_stop(self):
        sup, state, readiness = self._provider_phase_fixture()
        class PowerLoss(BaseException):
            pass
        with mock.patch.object(sup, "_stop_service", side_effect=PowerLoss):
            with self.assertRaises(PowerLoss):
                self._phase_activate(sup, readiness)
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["stage"], "draining")
        data = json.loads(state.read_text())
        data["native_admissions"] = [{"lane_id": "unresolved-native"}]
        state.write_text(json.dumps(data))
        before, log = state.read_bytes(), self.sv_log.read_bytes()
        with self.assertRaisesRegex(SupervisionError, "native admissions remain"):
            self._phase_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(sup._provider_links(), ("candidate-v4", None))
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["phase"], "committed")

    def _assert_phase_resume_rechecks_native_quiescence(self, stage):
        sup, state, readiness = self._provider_phase_fixture()
        original_write = sup._write_activation_marker
        class PowerLoss(BaseException):
            pass
        def interrupted_write(marker):
            original_write(marker)
            if marker is not None and marker.get("phase") == "pending" and marker.get("stage") == stage:
                raise PowerLoss()
        with mock.patch.object(sup, "_write_activation_marker", side_effect=interrupted_write):
            with self.assertRaises(PowerLoss):
                self._phase_activate(sup, readiness)
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["stage"], stage)
        data = json.loads(state.read_text())
        data["native_admissions"] = [{"lane_id": "unresolved-native"}]
        state.write_text(json.dumps(data))
        before, started = state.read_bytes(), (self.root / "started-images").read_bytes()
        with self.assertRaisesRegex(SupervisionError, "native admissions remain.*recovery incomplete"):
            self._phase_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual((self.root / "started-images").read_bytes(), started)
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["stage"], "restoring")

    def test_provider_resumed_prepared_pair_rechecks_native_quiescence(self):
        self._assert_phase_resume_rechecks_native_quiescence("prepared")

    def test_provider_resumed_qualified_rollback_rechecks_native_quiescence(self):
        self._assert_phase_resume_rechecks_native_quiescence("rollback_verified")

    def test_provider_rollback_drain_rechecks_quiescence_before_candidate_start(self):
        sup, state, readiness = self._provider_phase_fixture()
        original_stop = sup._stop_service
        retained = {}
        def stop_with_late_admission(**kwargs):
            running = self.root / "running-exe"
            version = Path(running.read_text()).parent.name if running.exists() else None
            original_stop(**kwargs)
            if version == "phase-rollback-v4":
                data = json.loads(state.read_text())
                data["native_admissions"] = [{"lane_id": "late-unresolved-native"}]
                state.write_text(json.dumps(data))
                retained["state"] = state.read_bytes()
        with mock.patch.object(sup, "_stop_service", side_effect=stop_with_late_admission):
            with self.assertRaisesRegex(SupervisionError, "native admissions remain.*recovery incomplete"):
                self._phase_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), retained["state"])
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["candidate-v4", "phase-rollback-v4"])
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["stage"], "restoring")

    def test_provider_failed_phase_candidate_restores_exact_conservative_prior(self):
        sup, state, readiness = self._provider_phase_fixture()
        before, marker = state.read_bytes(), json.loads(sup.active_marker_path.read_text())
        (self.root / "fail-readiness").touch()
        with self.assertRaisesRegex(SupervisionError, "activation failed \\(rolled back\\)"):
            self._phase_activate(sup, readiness, restart_timeout=0.4)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(json.loads(sup.active_marker_path.read_text()), marker)
        self.assertEqual(sup._provider_links(), ("candidate-v4", None))
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["candidate-v4", "phase-rollback-v4", "phase-candidate-v4", "candidate-v4"])

    def _pair_activate(self, sup, readiness, **kwargs):
        return sup.activate("candidate-v4", busy_check_cmd=["true"], readiness_cmd=readiness,
                            allow_provider_state_upgrade=True,
                            provider_rollback_generation="compatible-v4", provider_producer_route="stock", **kwargs)

    def _assert_prepared_cutoff(self, state, original, activation_id=None):
        raw = state.read_bytes()
        data = json.loads(raw)
        self.assertEqual(set(data), {"schema_version", "entries", "producer_cohorts"})
        self.assertEqual(data["schema_version"], 4)
        self.assertEqual(json.dumps(dict(schema_version=3, entries=data["entries"]),
                                    separators=(",", ":")).encode(), original)
        self.assertEqual(len(data["producer_cohorts"]), 1)
        cutoff = data["producer_cohorts"][0]
        self.assertEqual(cutoff["prior_threads"], ["old-thread-fixture"])
        if activation_id is not None:
            self.assertEqual(cutoff["activation_id"], activation_id)
        return raw

    def test_provider_legacy_upgrade_requires_authority_and_failed_start_preserves_exact_state(self):
        sup, state, readiness = self._provider_rollback_fixture()
        before = state.read_bytes()
        for kwargs in ({}, {"allow_provider_state_upgrade": True},
                       {"provider_rollback_generation": "compatible-v4"}):
            with self.assertRaisesRegex(SupervisionError, "explicit authorization"):
                sup.activate("candidate-v4", busy_check_cmd=["true"], readiness_cmd=readiness, **kwargs)
        with self.assertRaisesRegex(SupervisionError, "distinct verified image"):
            sup.activate("candidate-v4", busy_check_cmd=["true"], readiness_cmd=readiness,
                         allow_provider_state_upgrade=True, provider_rollback_generation="candidate-v4",
                         provider_producer_route="stock")
        with self.assertRaisesRegex(SupervisionError, "admit the compatible Provider rollback release before"):
            sup.activate("compatible-v4", busy_check_cmd=["true"], readiness_cmd=readiness,
                         allow_provider_state_upgrade=True, provider_rollback_generation="candidate-v4",
                         provider_producer_route="stock")
        sums = sup.generation_dir("compatible-v4") / "signed/SHA256SUMS"
        original_sums = sums.read_text()
        try:
            sums.write_text(original_sums.replace(f"# commit={12:040x}", f"# commit={13:040x}"))
            self._sign_manifest(sums)
            with self.assertRaisesRegex(SupervisionError, "distinct verified signed release"):
                self._pair_activate(sup, readiness)
        finally:
            sums.write_text(original_sums)
            self._sign_manifest(sums)
        rejected = sup.activate("candidate-v4", busy_check_cmd=["false"], readiness_cmd=readiness,
                                allow_provider_state_upgrade=True, provider_rollback_generation="compatible-v4",
                                provider_producer_route="stock")
        self.assertEqual(rejected["activation_state"], "pending_activation")
        self.assertFalse(self.sv_log.exists())
        self.assertEqual(sup.current_link.readlink(), Path("generations/legacy-v3"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/older-v3"))
        (self.root / "fail-readiness").touch()
        with self.assertRaisesRegex(SupervisionError, "rolled back"):
            self._pair_activate(sup, readiness, restart_timeout=0.8)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(sup.current_link.readlink(), Path("generations/legacy-v3"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/older-v3"))
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["compatible-v4", "candidate-v4", "legacy-v3"])
        terminal = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(terminal["phase"], "rolled_back")
        self.assertEqual(terminal["restored_state_digest"], hashlib.sha256(before).hexdigest())
        self.assertEqual(sup.status(readiness_cmd=readiness)["activation_state"], "active")

    def test_provider_changed_state_blocks_automatic_incompatible_rollback(self):
        sup, state, readiness = self._provider_rollback_fixture()
        (self.root / "fault-state").touch()
        (self.root / "fail-readiness").touch()
        with self.assertRaisesRegex(SupervisionError, "recovery incomplete: Provider execution facts"):
            self._pair_activate(sup, readiness, restart_timeout=0.8)
        self.assertEqual(sup.current_link.readlink(), Path("generations/candidate-v4"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/compatible-v4"))
        self.assertEqual(json.loads(state.read_text())["native_admissions"], [{"lane_id":"original-fixture"}])
        self.assertFalse((self.root / "running-exe").exists())
        pending = json.loads(sup.active_marker_path.read_text())
        self.assertEqual((pending["phase"], pending["stage"]), ("pending", "restoring"))
        self.assertEqual(sup.status()["provider_transition"]["activation_id"], pending["activation_id"])
        before = state.read_bytes()
        with self.assertRaisesRegex(SupervisionError, "resume the exact pending"):
            sup.rollback()
        with self.assertRaisesRegex(SupervisionError, "Provider execution facts"):
            self._pair_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(sup.current_link.readlink(), Path("generations/candidate-v4"))
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["compatible-v4", "candidate-v4"])

    def test_provider_committed_and_compatible_rollback_preserves_pending_admission_fences(self):
        sup, state, readiness = self._provider_rollback_fixture()
        before = state.read_bytes()
        result = self._pair_activate(sup, readiness)
        self.assertEqual(result["activation_state"], "active")
        self._assert_prepared_cutoff(state, before)
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["compatible-v4", "candidate-v4"])
        marker = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(marker["phase"], "committed")
        self.assertEqual(marker["component_version"], "candidate-v4")
        self.assertEqual(marker["rollback_version"], "compatible-v4")
        self.assertEqual(marker["component_sequence"], 13)
        self.assertEqual(marker["rollback_sequence"], 12)
        self.assertNotEqual(marker["component_commit"], marker["rollback_commit"])
        self.assertEqual(marker["writer_schema"], 4)
        self.assertEqual(marker["activation_fence_version"], PROVIDER_ACTIVATION_PROTOCOL)
        data = json.loads(state.read_text())
        data["native_admissions"] = [dict(lane_id="original-fixture")]
        state.write_text(json.dumps(data))
        before = state.read_bytes()
        log = self.sv_log.read_bytes()
        self.assertEqual(sup.rollback(busy_check_cmd=["true"], readiness_cmd=readiness)["activation_state"], "pending_activation")
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(state.read_bytes(), before)
        # Only positive disposition of the original admission could clear
        # the real fence. This is a disposable synthetic state fixture.
        data["native_admissions"] = []
        state.write_text(json.dumps(data))
        before = state.read_bytes()
        self.assertEqual(sup.rollback(busy_check_cmd=["true"], readiness_cmd=readiness)["activation_state"], "active")
        self.assertEqual(sup.current_link.readlink(), Path("generations/compatible-v4"))
        self.assertEqual(sup.rollback(busy_check_cmd=["true"], readiness_cmd=readiness)["activation_state"], "active")
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(sup.current_link.readlink(), Path("generations/candidate-v4"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/compatible-v4"))
        self.assertTrue(sup.generation_binary("legacy-v3").is_file())

    def test_provider_interrupted_link_pair_resumes_original_transaction(self):
        sup, state, readiness = self._provider_rollback_fixture()
        before = state.read_bytes()
        original_select = sup._select
        class PowerLoss(BaseException):
            pass

        def interrupted_select(current, previous):
            if current == "candidate-v4":
                # Crash between the two actual pointer replacements.
                atomic_symlink(sup.previous_link, f"generations/{previous}")
                raise PowerLoss()
            return original_select(current, previous)

        with mock.patch.object(sup, "_select", side_effect=interrupted_select):
            with self.assertRaises(PowerLoss):
                self._pair_activate(sup, readiness)
        pending = json.loads(sup.active_marker_path.read_text())
        self.assertEqual((pending["phase"], pending["stage"]), ("pending", "rollback_verified"))
        self.assertEqual(sup.current_link.readlink(), Path("generations/compatible-v4"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/compatible-v4"))
        self.assertFalse((self.root / "running-exe").exists())
        before = self._assert_prepared_cutoff(state, before, pending["activation_id"])
        self.assertEqual(sup.status()["activation_state"], "pending_activation")
        with self.assertRaisesRegex(SupervisionError, "resume the exact pending"):
            sup.rollback()
        with self.assertRaisesRegex(SupervisionError, "resume the exact pending"):
            sup.activate("candidate-v4", busy_check_cmd=["true"], readiness_cmd=readiness)
        self.assertEqual(self._pair_activate(sup, readiness)["activation_state"], "active")
        committed = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(committed["activation_id"], pending["activation_id"])
        self.assertEqual(committed["phase"], "committed")
        self.assertEqual((self.root / "started-images").read_text().splitlines(),
                         ["compatible-v4", "candidate-v4"])
        self.assertEqual(state.read_bytes(), before)

    def test_provider_interrupted_commit_resumes_without_duplicate_restart(self):
        sup, state, readiness = self._provider_rollback_fixture()
        before = state.read_bytes()
        original_write = sup._write_activation_marker
        class PowerLoss(BaseException):
            pass

        def interrupted_write(marker):
            if marker is not None and marker["phase"] == "committed":
                raise PowerLoss()
            original_write(marker)

        with mock.patch.object(sup, "_write_activation_marker", side_effect=interrupted_write):
            with self.assertRaises(PowerLoss):
                self._pair_activate(sup, readiness)
        pending = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(pending["stage"], "rollback_verified")
        before = self._assert_prepared_cutoff(state, before, pending["activation_id"])
        log = self.sv_log.read_bytes()
        self.assertEqual(sup.status()["activation_state"], "pending_activation")
        self.assertEqual(self._pair_activate(sup, readiness)["activation_state"], "active")
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(state.read_bytes(), before)
        committed = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(committed["activation_id"], pending["activation_id"])
        self.assertEqual(committed["rollback_version"], "compatible-v4")

    def test_provider_postcommit_error_does_not_restore_precommit_owner(self):
        sup, state, readiness = self._provider_rollback_fixture()
        before = state.read_bytes()
        original_write = sup._write_activation_marker

        def interrupted_fsync(marker):
            original_write(marker)
            if marker is not None and marker["phase"] == "committed":
                raise OSError("injected error after commit publication")

        with mock.patch.object(sup, "_write_activation_marker", side_effect=interrupted_fsync):
            with self.assertRaisesRegex(SupervisionError, "pair committed; postcommit"):
                self._pair_activate(sup, readiness)
        committed = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(committed["phase"], "committed")
        self.assertEqual(sup.current_link.readlink(), Path("generations/candidate-v4"))
        self.assertEqual(sup.previous_link.readlink(), Path("generations/compatible-v4"))
        self._assert_prepared_cutoff(state, before, committed["activation_id"])
        log = self.sv_log.read_bytes()
        self.assertEqual(self._pair_activate(sup, readiness)["activation_state"], "active")
        self.assertEqual(self.sv_log.read_bytes(), log)
        self.assertEqual(json.loads(sup.active_marker_path.read_text()), committed)

    def test_provider_legacy_cutoff_uses_owned_cleanup_without_an_arbitrary_busy_command(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        result = sup.activate("candidate-v4", readiness_cmd=readiness,
            allow_provider_state_upgrade=True, provider_rollback_generation="compatible-v4",
            provider_producer_route="stock")
        self.assertEqual(result["activation_state"], "active")
        self._assert_prepared_cutoff(state, original)
        self.assertEqual(len((self.root / "cutoff-preparations").read_text().splitlines()), 1)

    def test_provider_existing_profile_lease_contention_cannot_be_replaced_by_true_guard(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        with (self.root / "fixture-profile.lock").open("rb") as owner:
            fcntl.flock(owner, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaisesRegex(SupervisionError, "recovery incomplete"):
                self._pair_activate(sup, readiness)
            self.assertEqual(state.read_bytes(), original)
            self.assertFalse((self.root / "cutoff-preparations").exists())
            pending = json.loads(sup.active_marker_path.read_text())
            self.assertEqual(pending["stage"], "restoring")
            self.assertNotIn("kill", self.sv_log.read_text().splitlines())
        with self.assertRaisesRegex(SupervisionError, "interrupted Provider activation restored"):
            self._pair_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), original)
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["phase"], "rolled_back")

    def test_provider_profile_identity_is_pinned_before_stop(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        original_stop = sup._stop_service

        def replace_after_stop(**kwargs):
            original_stop(**kwargs)
            path = self.root / "fixture-profile.lock"
            path.rename(path.with_suffix(".retained"))
            path.touch(mode=0o600)

        with mock.patch.object(sup, "_stop_service", side_effect=replace_after_stop):
            with self.assertRaisesRegex(SupervisionError, "profile lease identity is unconfirmed"):
                self._pair_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), original)
        self.assertFalse((self.root / "cutoff-preparations").exists())
        self.assertFalse((self.root / "started-images").exists())
        self.assertEqual(json.loads(sup.active_marker_path.read_text())["stage"], "restoring")

    def test_provider_missing_profile_lease_is_rejected_before_pending_or_stop(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        (self.root / "fixture-profile.lock").unlink()
        with self.assertRaisesRegex(SupervisionError, "existing profile lease identity"):
            self._pair_activate(sup, readiness)
        self.assertEqual(state.read_bytes(), original)
        self.assertFalse(sup.active_marker_path.exists())
        self.assertFalse(self.sv_log.exists())

    def test_provider_lost_prepare_receipt_reuses_cutoff_without_rescanning(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        invoke = sup._provider_cutoff
        class PowerLoss(BaseException):
            pass

        def lose_result(generation, tx, mode, fd):
            result = invoke(generation, tx, mode, fd)
            if mode == "prepare":
                raise PowerLoss()
            return result

        with mock.patch.object(sup, "_provider_cutoff", side_effect=lose_result):
            with self.assertRaises(PowerLoss):
                self._pair_activate(sup, readiness)
        pending = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(pending["stage"], "cohort_preparing")
        self.assertIsNone(pending["cutover"]["after"])
        prepared = self._assert_prepared_cutoff(state, original, pending["activation_id"])
        (self.root / "census-input.json").write_text('["old-thread-fixture","later-thread"]')
        self.assertEqual(self._pair_activate(sup, readiness)["activation_state"], "active")
        self.assertEqual(state.read_bytes(), prepared)
        self.assertEqual((self.root / "cutoff-preparations").read_text().splitlines(), [pending["activation_id"]])

    def test_provider_restore_crash_after_old_bytes_finishes_only_original_rollback(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        (self.root / "fail-readiness").touch()
        write = sup._write_activation_marker
        class PowerLoss(BaseException):
            pass

        def lose_terminal(marker):
            if marker and marker["phase"] == "rolled_back":
                raise PowerLoss()
            write(marker)

        with mock.patch.object(sup, "_write_activation_marker", side_effect=lose_terminal):
            with self.assertRaises(PowerLoss):
                self._pair_activate(sup, readiness, restart_timeout=0.4)
        pending = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(pending["stage"], "restoring")
        self.assertEqual(state.read_bytes(), original)
        self.assertFalse((self.root / "running-exe").exists())
        (self.root / "census-input.json").write_text('["later-thread"]')
        with self.assertRaisesRegex(SupervisionError, "interrupted Provider activation restored"):
            self._pair_activate(sup, readiness)
        terminal = json.loads(sup.active_marker_path.read_text())
        self.assertEqual((terminal["phase"], terminal["activation_id"]), ("rolled_back", pending["activation_id"]))
        self.assertEqual((self.root / "cutoff-preparations").read_text().splitlines(), [pending["activation_id"]])
        self.assertEqual(state.read_bytes(), original)

    def test_provider_terminal_rollback_precedes_old_restart_and_new_cutoff_has_new_identity(self):
        sup, state, readiness = self._provider_rollback_fixture()
        original = state.read_bytes()
        (self.root / "fail-readiness").touch()
        write = sup._write_activation_marker
        class PowerLoss(BaseException):
            pass

        def lose_restart(marker):
            write(marker)
            if marker and marker["phase"] == "rolled_back":
                raise PowerLoss()

        with mock.patch.object(sup, "_write_activation_marker", side_effect=lose_restart):
            with self.assertRaises(PowerLoss):
                self._pair_activate(sup, readiness, restart_timeout=0.4)
        terminal = json.loads(sup.active_marker_path.read_text())
        self.assertEqual(terminal["phase"], "rolled_back")
        self.assertEqual(state.read_bytes(), original)
        self.assertFalse((self.root / "running-exe").exists())
        profile = self.root / "fixture-profile.lock"
        pinned = profile.stat()
        self.assertEqual(terminal["profile_lock"], [pinned.st_dev, pinned.st_ino])
        retained = profile.with_suffix(".retained")
        profile.rename(retained)
        profile.touch(mode=0o600)
        with self.assertRaisesRegex(SupervisionError, "terminal Provider rollback profile lease identity differs"):
            self._pair_activate(sup, readiness)
        self.assertFalse((self.root / "running-exe").exists())
        self.assertEqual(json.loads(sup.active_marker_path.read_text()), terminal)
        self.assertEqual(state.read_bytes(), original)
        profile.unlink()
        retained.rename(profile)
        (self.root / "fail-readiness").unlink()
        with self.assertRaisesRegex(SupervisionError, "interrupted Provider activation restored"):
            self._pair_activate(sup, readiness)
        self.assertEqual(json.loads(sup.active_marker_path.read_text()), terminal)
        # Model a subsequent legitimate old-owner write after reopening. The
        # terminal digest is historical proof, never a request to rewind it.
        later = b'{"schema_version":3,"entries":[["retained",{"value":1}]]}'
        state.write_bytes(later)
        self.assertEqual(self._pair_activate(sup, readiness)["activation_state"], "active")
        committed = json.loads(sup.active_marker_path.read_text())
        self.assertNotEqual(committed["activation_id"], terminal["activation_id"])
        self._assert_prepared_cutoff(state, later, committed["activation_id"])
        self.assertEqual((self.root / "cutoff-preparations").read_text().splitlines(),
                         [terminal["activation_id"], committed["activation_id"]])

    def test_provider_cutoff_requires_protocol_three_and_keeps_profile_identity_out_of_normal_state_digest(self):
        probe = {"activation_fence_version": PROVIDER_ACTIVATION_PROTOCOL, "writer_schema": 9,
                 "disk_schema": 0, "state_identity": "a" * 64, "state_digest": None,
                 "native_pending": 0, "bind": "127.0.0.1:4319", "profile_lock": None}
        self.assertEqual(ServiceSupervisor._provider_validate_probe(probe), probe)
        self.assertTrue(ServiceSupervisor._provider_same_state(probe, dict(probe, profile_lock=[1, 2])))
        self.assertTrue(ServiceSupervisor._provider_same_state(probe, dict(probe, native_pending=1)))
        self.assertFalse(ServiceSupervisor._provider_same_state(probe, dict(probe, state_identity="b" * 64)))
        with self.assertRaisesRegex(SupervisionError, "invalid Provider compatibility receipt"):
            ServiceSupervisor._provider_validate_probe(dict(probe, activation_fence_version=2))

    def test_provider_initial_enrollment_and_stopped_selection_require_explicit_start(self):
        sup, state, readiness = self._provider_rollback_fixture(fresh=True)
        self.assertTrue((sup.service_dir / "down").is_file())
        self.assertEqual(sup.status()["activation_state"], "stopped")
        self.assertEqual(sup.activate("candidate-v4")["activation_state"], "stopped")
        self.assertFalse(self.sv_log.exists())
        self.assertEqual(sup.activate("candidate-v4", readiness_cmd=readiness,
                                      start_provider=True)["activation_state"], "active")
        self.assertFalse((sup.service_dir / "down").exists())
        self.assertFalse(state.exists())
        committed = json.loads(sup.active_marker_path.read_text())
        self.assertIsNone(committed["rollback_version"])
        with sup._activation_lock():
            sup._stop_service(timeout=2)
        (sup.service_dir / "down").write_text("user stop policy")
        state.write_text('{"schema_version":4,"entries":[],"native_admissions":[{"lane_id":"retained"}]}')
        before = state.read_bytes()
        log = self.sv_log.read_bytes()
        self.assertEqual(sup.activate("compatible-v4")["activation_state"], "pending_activation")
        self.assertEqual(sup.current_link.readlink(), Path("generations/candidate-v4"))
        self.assertEqual(self.sv_log.read_bytes(), log)
        # Restarting the same committed image must not lose an unresolved
        # admission. Replacing it is blocked until the actual owner settles.
        self.assertEqual(sup.activate("candidate-v4", readiness_cmd=readiness,
                                      start_provider=True)["activation_state"], "active")
        self.assertEqual(state.read_bytes(), before)
        self.assertEqual(json.loads(sup.active_marker_path.read_text()), committed)
        self.assertEqual((sup.service_dir / "down").read_text(), "user stop policy")
        self.assertEqual(sup.activate("compatible-v4", busy_check_cmd=["true"],
                                      readiness_cmd=readiness)["activation_state"], "pending_activation")
        self.assertEqual(state.read_bytes(), before)

    def test_failed_readiness_automatically_rolls_back_and_preserves_prior_previous(self):
        self._install_gen("v0.0.19", b"bin-19")
        b20 = self._install_gen("v0.0.20", b"bin-20")
        self._install_gen("v0.0.21", b"bin-21")
        sup = self._sup()
        sup.activate("v0.0.19")
        sup.activate("v0.0.20")
        sup.enroll(exec_args=["run"])
        (self.root / "running-exe").write_text(str(b20.resolve()))
        (self.root / "pid-seq").write_text("2000")

        with self.assertRaisesRegex(SupervisionError, "recovery incomplete"):
            sup.activate("v0.0.21", busy_check_cmd=["true"], readiness_cmd=["false"], restart_timeout=0.4)

        # Must have reverted `current` to v0.0.20 AND preserved `previous` as v0.0.19!
        sel = sup.selected_generation()
        self.assertEqual(sel["version"], "v0.0.20")
        self.assertEqual(sel["previous_version"], "v0.0.19")

    def test_cli_parses_hyphenated_readiness_cmd_and_enroll_args(self):
        norm = preprocess_cli_argv(
            [
                "--component",
                "providers/chatgpt",
                "--binary",
                "chatgpt-provider",
                "--service",
                "chatgpt-provider",
                "status",
                "--readiness-cmd",
                "curl",
                "-fsS",
                "http://127.0.0.1:4319/healthz",
            ]
        )
        self.assertIn("--readiness-cmd=curl -fsS http://127.0.0.1:4319/healthz", norm)

        norm_enroll = preprocess_cli_argv(
            [
                "--component",
                "mcp/termux-shell",
                "--binary",
                "termux-shell-mcp",
                "--runner-component",
                "transport/tunnel-client",
                "--runner-binary",
                "tunnel-client",
                "--service",
                "termux-shell-tunnel",
                "enroll",
                "--arg",
                "run",
                "--arg",
                "--profile",
                "--arg",
                "termux-shell",
            ]
        )
        self.assertIn("--arg=--profile", norm_enroll)

        # End-to-end CLI invocation with hyphenated readiness command (unenrolled)
        self._install_gen("v0.0.20")
        rc = cli_main(
            [
                "--component",
                "transport/tunnel-client",
                "--binary",
                "tunnel-client",
                "--service",
                "termux-shell-tunnel",
                "--home",
                str(self.home),
                "--prefix",
                str(self.prefix),
                "status",
                "--readiness-cmd",
                "curl",
                "-fsS",
                "http://127.0.0.1:4319/healthz",
            ]
        )
        self.assertEqual(rc, 0)

    def test_mcp_enrollment_disables_codex_bridge_through_generated_run(self):
        runner = (
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            "print(json.dumps({'args': sys.argv[1:], 'policy': os.environ.get('ADMIN_UI_CODEX_ENABLED')}))\n"
        ).encode()
        self._install_gen("mcp-policy-runner", runner)
        self._sup().activate("mcp-policy-runner")
        for short, binary in (("shell", "termux-shell-mcp"), ("codex", "termux-codex-mcp"),
                              ("chatgpt", "termux-chatgpt-mcp"), ("orch", "termux-orch")):
            with self.subTest(component=short):
                component = "mcp/termux-" + short
                gdir = self.home / ".local/lib/codex" / component / "generations/mcp-policy"
                gdir.mkdir(parents=True)
                image = gdir / binary
                image.write_bytes(b"unused MCP fixture")
                image.chmod(0o700)
                self._sign_test_generation(gdir, image)
                sup = ServiceSupervisor(
                    component=component, binary_name=binary,
                    runner_component="transport/tunnel-client", runner_binary="tunnel-client",
                    service_name="termux-" + short + "-tunnel", home=self.home, prefix=self.prefix,
                    sv_bin=str(self.sv_bin), proc_reader=self._proc_reader,
                )
                sup.activate("mcp-policy")
                profile = str(self.root / "existing-user-config.yaml")
                args = ["run", "--config", profile, "--admin-ui.codex-enabled=false"]
                with mock.patch.dict(os.environ, {"ADMIN_UI_CODEX_ENABLED": "false"}):
                    sup.enroll(exec_args=args)
                script = sup.service_dir / "run"
                result = subprocess.run(["sh", str(script)], text=True, capture_output=True, check=True)
                self.assertEqual(json.loads(result.stdout)["args"], [
                    "run", "--admin-ui.codex-enabled=false", "--config", profile])
                # Refusals preserve the established enrollment and selection.
                before = script.read_bytes()
                current = os.readlink(sup.current_link)
                for bad_args, bad_env in (
                    (["run", "--admin-ui.codex-enabled=true"], {}),
                    (["run", "--admin-ui.codex-enabled"], {}),
                    (["run", "--admin-ui.codex-enabled=maybe"], {}),
                    (["run", "--", "--admin-ui.codex-enabled=false"], {}),
                    (["codex", "status"], {}),
                    (["run"], {"ADMIN_UI_CODEX_ENABLED": "true"}),
                    (["run"], {"ADMIN_UI_CODEX_ENABLED": "maybe"}),
                ):
                    with mock.patch.dict(os.environ, {"ADMIN_UI_CODEX_ENABLED": "false"}):
                        with self.assertRaisesRegex(SupervisionError, "MCP tunnel enrollment"):
                            sup.enroll(exec_args=bad_args, extra_env=bad_env)
                    self.assertEqual(script.read_bytes(), before)
                    self.assertEqual(os.readlink(sup.current_link), current)
                with mock.patch.dict(os.environ, {"ADMIN_UI_CODEX_ENABLED": "true"}):
                    with self.assertRaisesRegex(SupervisionError, "ADMIN_UI_CODEX_ENABLED"):
                        sup.enroll(exec_args=["run"])
                self.assertEqual(script.read_bytes(), before)
                self.assertFalse(Path(profile).exists())

    def test_direct_transport_enrollment_preserves_explicit_codex_bridge(self):
        self._install_gen("explicit-codex")
        sup = self._sup()
        sup.activate("explicit-codex")
        sup.enroll(exec_args=["run", "--admin-ui.codex-enabled=true"],
                   extra_env={"ADMIN_UI_CODEX_ENABLED": "true"})
        script = (sup.service_dir / "run").read_text()
        self.assertIn("--admin-ui.codex-enabled=true", script)
        self.assertNotIn("--admin-ui.codex-enabled=false", script)

    def test_runner_wrapped_mcp_service_activation_pending_and_rollback(self):
        # Install tunnel-client runner + two MCP binary generations
        b_tunnel = self._install_gen("v0.0.21", b"tunnel-21")
        tunnel_sup = ServiceSupervisor(
            component="transport/tunnel-client",
            binary_name="tunnel-client",
            service_name="termux-shell-tunnel",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
            proc_reader=self._proc_reader,
        )
        tunnel_sup.activate("v0.0.21")

        def install_mcp(ver: str, data: bytes):
            gdir = self.home / ".local/lib/codex/mcp/termux-shell/generations" / ver
            gdir.mkdir(parents=True, exist_ok=True)
            p = gdir / "termux-shell-mcp"
            p.write_bytes(data)
            os.chmod(p, 0o755)
            self._sign_test_generation(gdir, p)
            return p

        install_mcp("0.1.0", b"mcp-0.1.0")
        install_mcp("0.2.0", b"mcp-0.2.0")
        install_mcp("0.3.0", b"mcp-0.3.0")

        mcp_sup = ServiceSupervisor(
            component="mcp/termux-shell",
            binary_name="termux-shell-mcp",
            runner_component="transport/tunnel-client",
            runner_binary="tunnel-client",
            service_name="termux-shell-tunnel",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
            proc_reader=self._proc_reader,
        )
        mcp_sup.activate("0.1.0")
        enr = mcp_sup.enroll(exec_args=["run", "--profile", "termux-shell"])
        self.assertIn("transport/tunnel-client/current/tunnel-client", enr["stable_bin"])

        # A live runner without its MCP child can't identify an active component.
        (self.root / "running-exe").write_text(str(b_tunnel.resolve()))
        (self.root / "pid-seq").write_text("3000")
        self.assertEqual(mcp_sup.status()["activation_state"], "pending_activation")
        st_init = mcp_sup.activate("0.1.0", readiness_cmd="sh -c 'exit 0'")
        self.assertEqual(st_init["activation_state"], "active")
        self.assertEqual(st_init["running_generation"]["version"], "0.1.0")
        self.assertEqual(st_init["running_generation"]["runner_version"], "v0.0.21")
        (self.root / "running-mcp").unlink()
        self.assertEqual(mcp_sup.status()["activation_state"], "pending_activation")
        mcp_sup.activate("0.1.0")

        # Upgrade MCP to 0.2.0 while busy -> pending_activation
        st_busy = mcp_sup.activate("0.2.0", busy_check_cmd="sh -c 'exit 1'")
        self.assertEqual(st_busy["activation_state"], "pending_activation")
        self.assertEqual(st_busy["selected_generation"]["version"], "0.1.0")
        self.assertEqual(st_busy["running_generation"]["version"], "0.1.0")

        # Complete upgrade when idle -> active on 0.2.0
        st_up = mcp_sup.activate("0.2.0", busy_check_cmd=["true"], readiness_cmd=["true"])
        self.assertEqual(st_up["activation_state"], "active")
        self.assertEqual(st_up["running_generation"]["version"], "0.2.0")

        # Readiness timeout on 0.3.0 MUST roll back cleanly (never crash with TimeoutExpired!)
        with self.assertRaisesRegex(SupervisionError, "recovery incomplete"):
            mcp_sup.activate("0.3.0", busy_check_cmd="true", readiness_cmd="sleep 2", restart_timeout=0.4)
        self.assertEqual(mcp_sup.selected_generation()["version"], "0.2.0")
        self.assertEqual(mcp_sup.selected_generation()["previous_version"], "0.1.0")

    def test_status_readiness_timeout_reports_error_instead_of_crashing(self):
        b20 = self._install_gen("v0.0.20", b"bin-20")
        sup = self._sup()
        sup.activate("v0.0.20")
        sup.enroll(exec_args=["run"])
        (self.root / "running-exe").write_text(str(b20.resolve()))
        (self.root / "pid-seq").write_text("4000")
        # Force an immediate timeout by using a missing executable -> OSError caught cleanly
        st = sup.status(readiness_cmd=["/nonexistent-readiness-bin-xyz"])
        self.assertEqual(st["activation_state"], "error")
        self.assertFalse(st["running_generation"]["readiness_ok"])
        self.assertIsNotNone(st["running_generation"]["readiness_error"])

    def test_child_verification_handles_deleted_overlapping_late_and_proc_failures(self):
        b_tunnel = self._install_gen("v0.0.21", b"tunnel-21")
        tunnel_sup = ServiceSupervisor(
            component="transport/tunnel-client",
            binary_name="tunnel-client",
            service_name="termux-shell-tunnel",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
            proc_reader=self._proc_reader,
        )
        tunnel_sup.activate("v0.0.21")

        def install_mcp(ver: str, data: bytes):
            gdir = self.home / ".local/lib/codex/mcp/termux-shell/generations" / ver
            gdir.mkdir(parents=True, exist_ok=True)
            p = gdir / "termux-shell-mcp"
            p.write_bytes(data)
            os.chmod(p, 0o755)
            self._sign_test_generation(gdir, p)
            return p.resolve()

        p1 = install_mcp("0.1.0", b"mcp-1")
        p2 = install_mcp("0.2.0", b"mcp-2")

        state = {
            "pid": 5000,
            "ticks": 50000,
            "child_exes": [f"{p1} (deleted)"],
            "polls": 0,
        }

        def dynamic_reader(_svc: Path) -> dict:
            state["polls"] += 1
            return {
                "enrolled": True,
                "state": "running",
                "pid": state["pid"],
                "start_ticks": state["ticks"],
                "exe": str(b_tunnel.resolve()),
                "child_exes": list(state["child_exes"]),
            }

        mcp_sup = ServiceSupervisor(
            component="mcp/termux-shell",
            binary_name="termux-shell-mcp",
            runner_component="transport/tunnel-client",
            runner_binary="tunnel-client",
            service_name="termux-shell-tunnel",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
            proc_reader=dynamic_reader,
        )
        mcp_sup.activate("0.1.0")
        mcp_sup.enroll(exec_args=["run"])

        # Deleted MCP child image must mark deleted_image=True and pending_activation!
        st_del = mcp_sup.status()
        self.assertEqual(st_del["activation_state"], "pending_activation")
        self.assertTrue(st_del["running_generation"]["deleted_image"])

        # Overlapping old + new MCP children -> pending_activation
        state["child_exes"] = [str(p1), str(p2)]
        mcp_sup.activate("0.2.0", busy_check_cmd=["sh", "-c", "exit 1"])
        self.assertEqual(mcp_sup.status()["activation_state"], "pending_activation")

        # Unreadable live child under runner -> fail-closed pending_activation
        state["child_exes"] = [str(p2), ""]
        self.assertEqual(mcp_sup.status()["activation_state"], "pending_activation")

        # Late-spawning MCP child on restart (empty initially, appears on poll 3) -> succeeds!
        state["child_exes"] = []
        sv_delay = self.prefix / "bin/sv-delay"
        sv_delay.write_text("#!/bin/sh\nexit 0\n")
        os.chmod(sv_delay, 0o755)
        mcp_sup.sv_bin = str(sv_delay)

        fail_new = False
        read_after_start = 0
        running = True
        target_exe = str(p1)

        def operate(action, _timeout):
            nonlocal running, read_after_start, target_exe
            running = action == "start"
            if not running:
                return
            target_exe = str((mcp_sup.current_link / "termux-shell-mcp").resolve())
            state["pid"] += 1
            state["ticks"] += 10
            read_after_start = 0

        def inspect():
            nonlocal read_after_start
            if not running:
                return {"state": "stopped"}
            read_after_start += 1
            state["child_exes"] = (
                [target_exe]
                if read_after_start >= 3 and not (fail_new and target_exe == str(p2))
                else []
            )
            return dynamic_reader(mcp_sup.service_dir)

        with mock.patch.object(mcp_sup, "_inspect_running", side_effect=inspect), mock.patch.object(
            mcp_sup, "_run_sv", side_effect=operate,
        ):
            self.assertEqual(mcp_sup.activate("0.2.0", busy_check_cmd=["true"], restart_timeout=2.0)["activation_state"], "active")
            read_after_start = 0
            self.assertEqual(mcp_sup.status()["activation_state"], "pending_activation")

            # A failed retry of an already selected generation restores the prior
            # running generation without duplicating the current and previous links.
            fail_new = True
            target_exe = str(p1)
            # Establish the old live child before the retry; a missing child
            # alone is not evidence that the historical previous image is running.
            read_after_start = 3
            with self.assertRaisesRegex(SupervisionError, "rolled back"):
                mcp_sup.activate("0.2.0", busy_check_cmd=["true"], restart_timeout=0.5)
            sel = mcp_sup.selected_generation()
            self.assertEqual(sel["version"], "0.1.0")
            self.assertIsNone(sel["previous_version"])
            self.assertEqual(mcp_sup.status()["activation_state"], "active")

        # Real /proc helper fail-closed tests: /proc OSError & PID start_ticks change
        with mock.patch("scripts.runit_service.Path.iterdir", side_effect=OSError("proc unavailable")):
            self.assertEqual(proc_child_exes(os.getpid(), 1), [])
        real_pid = os.getpid()
        with mock.patch("scripts.runit_service.proc_start_ticks", return_value=999999999):
            self.assertEqual(proc_child_exes(real_pid, 1), [])

    def test_coordinated_companion_activation_and_rollback_prevent_mixed_orch_ledger(self):
        b_tunnel = self._install_gen("v0.0.21", b"tunnel-21")
        tunnel_sup = ServiceSupervisor(
            component="transport/tunnel-client",
            binary_name="tunnel-client",
            service_name="termux-orch-tunnel",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(self.sv_bin),
            proc_reader=self._proc_reader,
        )
        tunnel_sup.activate("v0.0.21")

        def install_orch(ver: str, data: bytes):
            gdir = self.home / ".local/lib/codex/mcp/termux-orch/generations" / ver
            gdir.mkdir(parents=True, exist_ok=True)
            p = gdir / "termux-orch"
            p.write_bytes(data)
            os.chmod(p, 0o755)
            self._sign_test_generation(gdir, p)
            return p.resolve()

        o1 = install_orch("0.1.0", b"orch-1")
        o2 = install_orch("0.1.0-new", b"orch-2")
        o3 = install_orch("0.1.0-bad", b"orch-3")

        live = {
            "termux-orch-tunnel": {"state": "running", "pid": 7001, "ticks": 70010, "exe": str(b_tunnel.resolve()), "child_exes": [str(o1)]},
            "termux-orch-relay": {"state": "running", "pid": 7002, "ticks": 70020, "exe": str(o1), "child_exes": []},
        }
        fail_service = {"name": None}
        events: list[tuple] = []
        state_root = self.home / ".local/state/codex/orchestration"
        state_root.mkdir(parents=True, mode=0o700)
        schema = state_root / "fixture-schema"
        schema.write_text("v1")
        reader_checks = []
        incompatible = {"reader": None}
        health_root = self.home / ".local/state/codex/services/termux-orch-relay"
        health_root.mkdir(parents=True)
        (health_root / "health.url").write_text("http://127.0.0.1:43210")
        health_body = {"service": "termux-orch-relay", "state_root": str(state_root)}
        def fake_health(*args, **kwargs):
            self.assertEqual(args[:2], ("127.0.0.1", 43210))
            connection = mock.Mock()
            connection.getresponse.return_value.status = 200
            connection.getresponse.return_value.read.return_value = json.dumps(health_body).encode()
            return connection

        sv_orch = self.prefix / "bin/sv-orch"
        sv_orch.write_text("#!/bin/sh\nexit 0\n")
        os.chmod(sv_orch, 0o755)

        def reader(svc_dir: Path) -> dict:
            rec = live[svc_dir.name]
            return {
                "enrolled": True,
                "state": rec["state"],
                "pid": rec["pid"],
                "start_ticks": rec["ticks"],
                "exe": rec["exe"],
                "child_exes": list(rec["child_exes"]),
            }

        # Intercept subprocess.run(['sv-orch', 'stop|start|restart', svc]) and record event order.
        import subprocess as sp
        real_run = sp.run

        def fake_run(cmd, *args, **kwargs):
            if isinstance(cmd, list) and len(cmd) == 2 and cmd[1] == "status" and cmd[0] in {
                    str(o1), str(o2), str(o3)}:
                self.assertEqual(kwargs["env"]["ORCH_STATE_DIR"], str(state_root))
                reader_checks.append((cmd[0], schema.read_text()))
                if cmd[0] == incompatible["reader"] and schema.read_text() != "v1":
                    return sp.CompletedProcess(cmd, 1, "", "unsupported Work schema")
                return sp.CompletedProcess(cmd, 0, json.dumps({
                    "state_root": str(state_root), "total_works": 1, "active_works": 1}), "")
            if isinstance(cmd, list) and len(cmd) >= 3 and cmd[0] == str(sv_orch):
                act = cmd[1]
                svc_name = Path(cmd[2]).name
                cur_target = str((self.home / ".local/lib/codex/mcp/termux-orch/current/termux-orch").resolve())
                events.append((svc_name, act, os.readlink(self.home / ".local/lib/codex/mcp/termux-orch/current")))
                if act == "down":
                    live[svc_name]["state"] = "stopped"
                    live[svc_name]["pid"] = None
                elif not (fail_service["name"] == svc_name and cur_target == str(o3)):
                    if svc_name == "termux-orch-relay":
                        if cur_target == str(o3):
                            schema.write_text("round-v1")
                        new_health = health_root / "health.next"
                        new_health.write_text("http://127.0.0.1:43210")
                        new_health.replace(health_root / "health.url")
                    live[svc_name]["state"] = "running"
                    live[svc_name]["pid"] = (live[svc_name]["pid"] or 7000) + 10
                    live[svc_name]["ticks"] += 100
                    if svc_name == "termux-orch-tunnel":
                        live[svc_name]["child_exes"] = [cur_target]
                    else:
                        live[svc_name]["exe"] = cur_target
                return sp.CompletedProcess(cmd, 0, "", "")
            return real_run(cmd, *args, **kwargs)

        orch_sup = ServiceSupervisor(
            component="mcp/termux-orch",
            binary_name="termux-orch",
            service_name="termux-orch-tunnel",
            runner_component="transport/tunnel-client",
            runner_binary="tunnel-client",
            companion_services=["termux-orch-relay"],
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(sv_orch),
            proc_reader=reader,
        )
        relay_sup = ServiceSupervisor(
            component="mcp/termux-orch",
            binary_name="termux-orch",
            service_name="termux-orch-relay",
            home=self.home,
            prefix=self.prefix,
            sv_bin=str(sv_orch),
            proc_reader=reader,
        )
        with mock.patch("scripts.runit_service.subprocess.run", side_effect=fake_run):
            orch_sup.activate("0.1.0")
        orch_sup.enroll(exec_args=["run"])
        relay_sup.enroll(exec_args=["relay"])
        self.assertEqual(orch_sup.status()["activation_state"], "active")

        with (mock.patch("scripts.runit_service.subprocess.run", side_effect=fake_run),
              mock.patch("scripts.runit_service.http.client.HTTPConnection", side_effect=fake_health)):
            health_body["state_root"] = str(state_root / "wrong")
            with self.assertRaisesRegex(SupervisionError, "state root mismatch"):
                orch_sup.activate("0.1.0-new", busy_check_cmd=["true"], restart_timeout=1.0)
            self.assertEqual(events, [])
            health_body["state_root"] = str(state_root)
            st_ok = orch_sup.activate("0.1.0-new", busy_check_cmd=["true"], restart_timeout=1.0)
            self.assertEqual(st_ok["activation_state"], "active")
            self.assertEqual(st_ok["running_generation"]["version"], "0.1.0-new")
            self.assertEqual(st_ok["companions"][0]["running_generation"]["version"], "0.1.0-new")
            # Companion relay must have stopped BEFORE current flipped to 0.1.0-new!
            self.assertEqual(events[:4], [
                ("termux-orch-tunnel", "down", "generations/0.1.0"),
                ("termux-orch-relay", "down", "generations/0.1.0"),
                ("termux-orch-relay", "start", "generations/0.1.0-new"),
                ("termux-orch-tunnel", "start", "generations/0.1.0-new"),
            ])

            # Inject failure on companion relay start -> BOTH tunnel & relay MUST roll back to 0.1.0-new!
            fail_service["name"] = "termux-orch-tunnel"
            events.clear()
            with self.assertRaisesRegex(SupervisionError, "rolled back"):
                orch_sup.activate("0.1.0-bad", busy_check_cmd=["true"], restart_timeout=0.4)
            # The new relay has already started. Rollback must stop it and
            # the attempted tunnel before exposing the old selection.
            rollback_stop = [event for event in events if event[1] == "down"
                             and event[2] == "generations/0.1.0-bad"]
            self.assertEqual([event[0] for event in rollback_stop],
                             ["termux-orch-tunnel", "termux-orch-relay"])
            st_rb = orch_sup.status()
            self.assertEqual(st_rb["activation_state"], "active")
            self.assertEqual(st_rb["selected_generation"]["version"], "0.1.0-new")
            self.assertEqual(live["termux-orch-tunnel"]["child_exes"], [str(o2)])
            self.assertEqual(live["termux-orch-relay"]["exe"], str(o2))
            self.assertEqual(o3.exists(), True)
            # A prior reader may work before a candidate writes its new
            # schema and fail only after partial startup. It must never be
            # selected or started merely because its old /readyz says ready.
            schema.write_text("v1")
            incompatible["reader"] = str(o2)
            events.clear()
            reader_checks.clear()
            with self.assertRaisesRegex(SupervisionError, "recovery incomplete.*compatibility"):
                orch_sup.activate("0.1.0-bad", busy_check_cmd=["true"], restart_timeout=0.4)
            self.assertEqual(schema.read_text(), "round-v1")
            self.assertIn((str(o2), "v1"), reader_checks)
            self.assertIn((str(o2), "round-v1"), reader_checks)
            self.assertEqual(os.readlink(orch_sup.current_link), "generations/0.1.0-bad")
            self.assertEqual(live["termux-orch-tunnel"]["state"], "stopped")
            self.assertEqual(live["termux-orch-relay"]["state"], "stopped")
            self.assertFalse(any(act == "start" and ver == "generations/0.1.0-new"
                                 for _, act, ver in events))
            events.clear()
            with self.assertRaisesRegex(SupervisionError, "compatibility"):
                orch_sup.rollback(busy_check_cmd=["true"], restart_timeout=0.4)
            self.assertEqual(events, [])
            self.assertEqual(os.readlink(orch_sup.current_link), "generations/0.1.0-bad")


class IdleMcpRetirementTests(unittest.TestCase):
    """Receipt/authority counterexamples; real kernel/R/C crash proof is separate."""
    setUp = RunitSupervisionTests.setUp
    _install_gen = RunitSupervisionTests._install_gen
    _sign_test_generation = RunitSupervisionTests._sign_test_generation
    _sign_manifest = RunitSupervisionTests._sign_manifest
    _runner_selection = RunitSupervisionTests._runner_selection

    def fixture(self, stage="holding", *, want="u", leaf=True):
        runner = self._install_gen("runner")
        sup = self._runner_selection("runner")
        for version in ("R", "C"):
            binary = sup.generation_binary(version)
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b"#!/bin/sh\nexit 0\n")
            binary.chmod(0o700)
            self._sign_test_generation(binary.parent, binary)
        sup.current_link.symlink_to("generations/R")
        sup.previous_link.symlink_to("generations/C")
        sup.service_dir.mkdir(parents=True)
        (sup.service_dir / "run").write_text("#!/bin/sh\nexit 0\n")
        owner = {"pid": 1001, "start_ticks": 500, "exe": str(runner),
                 "sha256": hashlib.sha256(runner.read_bytes()).hexdigest()}
        child = {"pid": 1002, "start_ticks": 501, "exe": str(sup.generation_binary("R")),
                 "sha256": hashlib.sha256(sup.generation_binary("R").read_bytes()).hexdigest(),
                 "stdin": "pipe:[123]", "syscall": ["0", "0x0", "0x1", "0x2000", "0x0", "0x0", "0x0", "0x2", "0x3"]}
        tx = {"protocol": 1, "id": "a" * 32, "stage": stage, "boot_id": sup._boot_id(),
              "service": sup._service_identity(), "target": sup._image_ref(sup._component_generation("C")),
              "prior": sup._image_ref(sup._component_generation("R")), "previous": "C", "selection": "R",
              "runner_selection": sup._image_ref(sup.selected_runner_generation()),
              "running": [{"service": sup.service_name, "pid": 1001, "start_ticks": 500,
                           "exe": str(runner), "publishes_health_url": False,
                           "component_children": [str(sup.generation_binary("R"))]}],
              "owner": owner, "leaf": child if leaf else None, "want": want}
        sup._write_activation_marker({"component": sup.component, "retirement": tx})
        self.assertEqual(sup._read_retirement(), tx)
        return sup, tx

    def test_scope_and_cli_boundary_do_not_broaden_control(self):
        for component, binary in (("providers/chatgpt", "chatgpt-provider"), ("transport/tunnel-client", "tunnel-client")):
            sup = ServiceSupervisor(component=component, binary_name=binary, service_name="test",
                home=self.home, prefix=self.prefix)
            with self.assertRaisesRegex(SupervisionError, "known runner-backed"):
                sup.activate("target", retire_idle_mcp=True)
        self.assertEqual(preprocess_cli_argv(["activate", "C", "--busy-check-cmd", "true", "--retire-idle-mcp"]),
                         ["activate", "C", "--busy-check-cmd=true", "--retire-idle-mcp"])

    def test_pending_status_survives_active_companion(self):
        sup, tx = self.fixture()
        sup.companion_services = ("termux-orch-relay",)
        before = dict(tx["running"][0], enrolled=True, state="running")
        companion = SimpleNamespace(_status=lambda *_args: {"activation_state": "active"})
        with mock.patch.object(sup, "_read_retirement", return_value=tx), \
                mock.patch.object(sup, "_inspect_running", return_value=before), \
                mock.patch.object(sup, "_child_exes_for", return_value=before["component_children"]), \
                mock.patch.object(sup, "_runner_matches_selected_component", return_value=(True, "R")), \
                mock.patch.object(sup, "_companions", return_value=[companion]):
            result = sup.status()
        self.assertEqual(result["activation_state"], "pending_activation")
        self.assertEqual(result["retirement"]["id"], tx["id"])

    def test_holding_cont_cancels_pending_stop_and_only_initial_hold_clears(self):
        for stage in ("holding", "holding_attempted"):
            with self.subTest(stage=stage):
                if stage == "holding":
                    sup, tx = self.fixture(stage)
                else:
                    tx = dict(tx, stage=stage)
                    sup._write_activation_marker({"component": sup.component, "retirement": tx})
                with mock.patch.object(sup, "_retirement_alive", return_value=True), \
                        mock.patch.object(sup, "_runit_status", return_value={"pid": 1001, "state": 1, "want": "u"}), \
                        mock.patch("scripts.runit_service._process_handle", side_effect=[nullcontext(41), nullcontext(42)]), \
                        mock.patch("scripts.runit_service._pidfd_signal") as send, \
                        mock.patch("scripts.runit_service._all_tasks_stopped", side_effect=AssertionError("no T prerequisite")):
                    result = sup._restore_holding(tx)
                self.assertEqual(send.call_args_list, [mock.call(42, signal.SIGCONT), mock.call(41, signal.SIGCONT)])
                self.assertEqual(os.readlink(sup.current_link), "generations/R")
                if stage == "holding":
                    self.assertIsNone(result)
                    self.assertIsNone(sup._read_retirement())
                else:
                    self.assertEqual(result["stage"], "holding_attempted")
                    self.assertIsNone(result["leaf"])
                    self.assertEqual(result["target"], tx["target"])
                    self.assertEqual(result["running"], tx["running"])

    def test_gone_initial_owner_without_leaf_cancels_only_the_precommit(self):
        sup, initial = self.fixture(leaf=False)
        for stage, pinned in (("holding", False), ("holding", True), ("holding_attempted", False)):
            with self.subTest(stage=stage, pinned=pinned):
                tx = dict(initial, stage=stage)
                if pinned:
                    tx["leaf"] = {"pid": 1002, "start_ticks": 501, "exe": str(sup.generation_binary("R")),
                        "sha256": "b" * 64, "stdin": "pipe:[123]", "syscall": ["0"] * 9}
                sup._write_activation_marker({"component": sup.component, "retirement": tx})
                before = sup.active_marker_path.read_bytes()
                with mock.patch.object(sup, "_retirement_alive", return_value=False), \
                        mock.patch.object(sup, "_runit_status") as observe, \
                        mock.patch.object(sup, "_run_sv") as run_sv, \
                        mock.patch("scripts.runit_service._pidfd_signal") as send:
                    if stage == "holding" and not pinned:
                        self.assertIsNone(sup._restore_holding(tx))
                        self.assertIsNone(sup._read_retirement())
                    else:
                        with self.assertRaisesRegex(SupervisionError, "owner exited"):
                            sup._restore_holding(tx)
                        self.assertEqual(before, sup.active_marker_path.read_bytes())
                observe.assert_not_called()
                run_sv.assert_not_called()
                send.assert_not_called()
                self.assertEqual(os.readlink(sup.current_link), "generations/R")
                self.assertEqual(os.readlink(sup.previous_link), "generations/C")

    def test_arm64_stopped_read_requires_the_exact_saved_restart_frame(self):
        sup, tx = self.fixture()
        saved = ["63", "0x0", "0x1000", "0x2000", "0x0", "0x0", "0x0", "0x8000", "0x9004"]
        pin = dict(tx["leaf"], syscall=saved)
        cases = [
            ("read", saved, "do_signal_stop", "aarch64", True),
            ("restart", ["-1", "0x8000", "0x9000"], "do_signal_stop", "aarch64", True),
            ("wrong-sp", ["-1", "0x8010", "0x9000"], "do_signal_stop", "aarch64", False),
            ("wrong-pc", ["-1", "0x8000", "0x9004"], "do_signal_stop", "aarch64", False),
            ("wrong-width", ["-1", "0x8000", "0x9002"], "do_signal_stop", "aarch64", False),
            ("wrong-stop", ["-1", "0x8000", "0x9000"], "pipe_read", "aarch64", False),
            ("unsupported", ["-1", "0x8000", "0x9000"], "do_signal_stop", "riscv64", False),
            ("generic", ["-1"], "do_signal_stop", "aarch64", False),
            ("other-fd", ["63", "0x1", *saved[2:]], "do_signal_stop", "aarch64", False),
        ]
        for name, frame, wchan, machine, accepted in cases:
            with self.subTest(name=name):
                def read(path, *_args, **_kwargs):
                    if path.name == "status":
                        return "TracerPid:\t0\nSigBlk:\t0\nSigIgn:\t0\nSigCgt:\t0\n"
                    return " ".join(frame) if path.name == "syscall" else wchan

                with mock.patch("scripts.runit_service.proc_start_ticks", return_value=pin["start_ticks"]), \
                        mock.patch("scripts.runit_service.proc_children", return_value=[]), \
                        mock.patch("pathlib.Path.iterdir", return_value=iter([Path(str(pin["pid"]))])), \
                        mock.patch("pathlib.Path.read_text", read), \
                        mock.patch("scripts.runit_service.platform.machine", return_value=machine), \
                        mock.patch("scripts.runit_service.os.readlink", return_value=pin["stdin"]), \
                        mock.patch("scripts.runit_service._all_tasks_stopped", return_value=True):
                    if accepted:
                        self.assertEqual(sup._idle_boundary(pin, stopped=True),
                                         {"stdin": pin["stdin"], "syscall": saved})
                    else:
                        with self.assertRaises(SupervisionError):
                            sup._idle_boundary(pin, stopped=True)

    def test_pipe_writer_observation_refuses_a_second_live_writer(self):
        sup, _tx = self.fixture()
        read_fd, write_fd = os.pipe()
        child = None
        try:
            pipe = os.readlink(f"/proc/self/fd/{read_fd}")
            expected = {(os.getpid(), proc_start_ticks(os.getpid()))}
            actual_entries = Path.iterdir

            def owned_entries(path):
                # Only the namespace inventory is a fixture. Every task, FD,
                # flag and incarnation below these owned TGIDs is real.
                if str(path) == "/proc":
                    return iter([Path(f"/proc/{os.getpid()}")] +
                                ([Path(f"/proc/{child.pid}")] if child is not None else []))
                return actual_entries(path)

            with mock.patch("pathlib.Path.iterdir", owned_entries):
                self.assertEqual(sup._pipe_writers(pipe), expected)
                child = subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.buffer.read(1)"],
                                         stdin=subprocess.PIPE, pass_fds=(write_fd,))
                with self.assertRaisesRegex(SupervisionError, "sole writer"):
                    sup._require_pipe_writers(pipe, expected)
        finally:
            if child is not None:
                child.communicate(b"x", timeout=3)
            os.close(read_fd)
            os.close(write_fd)

    def test_pipe_writer_exit_is_positive_but_unknown_identity_or_work_bound_is_not_absence(self):
        pipe = "pipe:[123]"
        for failure in ("permission", "exited", "leader_exit", "reused_pid", "reused_group",
                        "reused_exited_pid", "changed_fd", "bound", "final_bound"):
            with self.subTest(failure=failure):
                def entries(path):
                    if str(path) == "/proc":
                        return iter([Path("/proc/1001")])
                    if path.name == "task":
                        return iter(([Path("/proc/1001/task/1001")] if failure == "leader_exit" else []) +
                                    [Path("/proc/1001/task/1002")])
                    return iter([Path("/proc/1001/task/1002/fd/8")])

                links = PermissionError(13, "unknown FD") if failure in ("permission", "exited", "reused_exited_pid") else [pipe, "pipe:[999]" if failure == "changed_fd" else pipe]
                calls = {1001: 0, 1002: 0, "clock": 0}

                def record(pid):
                    calls[pid] += 1
                    if pid == 1001:
                        return ("Z" if failure == "leader_exit" else "S", 1,
                                501 if failure == "reused_group" and calls[pid] > 1 else 500)
                    if calls[pid] == 1:
                        return "S", 1, 501
                    if failure == "exited":
                        return None
                    return ("Z" if failure == "reused_exited_pid" else "S", 1,
                            502 if failure in ("reused_pid", "reused_exited_pid") else 501)

                def clock():
                    calls["clock"] += 1
                    return 3 if ((failure == "bound" and calls["clock"] > 1) or
                                 (failure == "final_bound" and calls[1001] > 1)) else 0

                with mock.patch("pathlib.Path.iterdir", entries), \
                        mock.patch("pathlib.Path.read_text", return_value="flags:\t01\n"), \
                        mock.patch("scripts.runit_service.os.readlink", side_effect=links), \
                        mock.patch("scripts.runit_service._proc_record", side_effect=record), \
                        mock.patch("scripts.runit_service.time.monotonic", side_effect=clock):
                    if failure in ("exited", "leader_exit"):
                        self.assertEqual(ServiceSupervisor._pipe_writers(pipe),
                                         set() if failure == "exited" else {(1001, 500)})
                    else:
                        with self.assertRaises((OSError, SupervisionError)):
                            ServiceSupervisor._pipe_writers(pipe)

    def test_retiring_requires_a_successful_durability_barrier(self):
        sup, tx = self.fixture("retiring")
        before = sup.active_marker_path.read_bytes()
        with mock.patch("scripts.runit_service.fsync_dir", side_effect=OSError(5, "persistent fsync failure")), \
                mock.patch.object(sup, "_run_sv") as run_sv, \
                mock.patch("scripts.runit_service._pidfd_signal") as send:
            with self.assertRaises(OSError):
                sup._complete_retirement(tx, .1)
            with self.assertRaises(OSError):
                sup._resume_retirement(True, .1)
        run_sv.assert_not_called()
        send.assert_not_called()
        self.assertEqual(before, sup.active_marker_path.read_bytes())

    def test_rename_acknowledgement_loss_is_read_back_without_old_phase_cleanup(self):
        sup, tx = self.fixture()
        replacement = dict(tx, stage="retiring")
        original = sup._write_activation_marker

        def write_then_fail(value):
            original(value)
            raise OSError(5, "lost rename acknowledgement")

        with mock.patch.object(sup, "_write_activation_marker", side_effect=write_then_fail), \
                mock.patch("scripts.runit_service._pidfd_signal") as send:
            observed = sup._replace_retirement(tx, replacement)
        self.assertEqual(observed, replacement)
        self.assertEqual(sup._read_retirement(), replacement)
        send.assert_not_called()

    def test_retiring_never_once_starts_a_down_or_replacement_service(self):
        sup, tx = self.fixture("retiring")
        with mock.patch.object(sup, "_retirement_alive", return_value=False), \
                mock.patch.object(sup, "_runit_status", return_value={"pid": 9001, "state": 1, "want": "u"}), \
                mock.patch.object(sup, "_run_sv") as run_sv, \
                mock.patch("scripts.runit_service._pidfd_signal") as send:
            with self.assertRaisesRegex(SupervisionError, "owner or want-down"):
                sup._complete_retirement(tx, .1)
        run_sv.assert_not_called()
        send.assert_not_called()
        with mock.patch.object(sup, "_retirement_alive", return_value=False), \
                mock.patch.object(sup, "_runit_status", return_value={"pid": 0, "state": 0, "want": "d"}), \
                mock.patch.object(sup, "_run_sv") as run_sv:
            result = sup._complete_retirement(tx, .1)
        run_sv.assert_not_called()
        self.assertEqual(result["stage"], "retired")

    def test_original_want_mismatch_refuses_attempted_hold_before_stop(self):
        sup, tx = self.fixture("retired")
        before = sup.active_marker_path.read_bytes()
        with mock.patch.object(sup, "_inspect_running", return_value={"state": "running", "pid": 2002, "start_ticks": 600, "exe": tx["owner"]["exe"]}), \
                mock.patch.object(sup, "_runit_status", return_value={"pid": 2002, "state": 1, "paused": 0, "want": "d"}), \
                mock.patch("scripts.runit_service._pidfd_signal") as send:
            with self.assertRaisesRegex(SupervisionError, "independently running"):
                sup._retire_idle_mcp(.1)
        send.assert_not_called()
        self.assertEqual(before, sup.active_marker_path.read_bytes())

    def test_old_boot_has_no_process_signal_authority(self):
        sup, tx = self.fixture()
        with mock.patch.object(sup, "_boot_id", return_value="00000000-0000-0000-0000-000000000000"), \
                mock.patch("scripts.runit_service._pidfd_signal") as send:
            result = sup._restore_holding(tx)
        send.assert_not_called()
        self.assertEqual(result["stage"], "retired")
        self.assertEqual(result["running"], tx["running"])

    def test_same_pid_new_incarnation_is_not_an_old_live_obligation(self):
        sup, tx = self.fixture("retired")
        with mock.patch("scripts.runit_service._proc_record", return_value=("S", 1, 501)), \
                mock.patch("scripts.runit_service.proc_exe_path", side_effect=AssertionError("no foreign image read")):
            self.assertFalse(sup._retirement_alive(tx, tx["owner"]))

    def test_new_prefix_cannot_reuse_another_enrollment_receipt(self):
        sup, _tx = self.fixture()
        before = sup.active_marker_path.read_bytes()
        other = ServiceSupervisor(component=sup.component, binary_name=sup.binary_name, service_name=sup.service_name,
            runner_component=sup.runner_component, runner_binary=sup.runner_binary, home=self.home, prefix=self.root / "other")
        other.service_dir.mkdir(parents=True)
        with self.assertRaisesRegex(SupervisionError, "invalid MCP retirement"):
            other._read_retirement()
        self.assertEqual(before, sup.active_marker_path.read_bytes())

    def test_pending_obligation_cannot_be_overwritten_by_active_marker(self):
        sup, tx = self.fixture("retiring")
        before = sup.active_marker_path.read_bytes()
        with self.assertRaisesRegex(SupervisionError, "unresolved"):
            sup._write_active_marker(running=tx["running"][0], selected=sup.selected_generation(),
                                     runner_selected=sup.selected_runner_generation())
        self.assertEqual(before, sup.active_marker_path.read_bytes())

    def test_explicit_retry_required_before_any_control(self):
        sup, _tx = self.fixture("retiring")
        with mock.patch.object(sup, "_run_sv") as run_sv, mock.patch("scripts.runit_service._pidfd_signal") as send:
            with self.assertRaisesRegex(SupervisionError, "retire-idle-mcp"):
                sup.activate("C", busy_check_cmd=["true"])
        run_sv.assert_not_called()
        send.assert_not_called()

    def test_once_disposition_is_preserved_on_new_start(self):
        sup, tx = self.fixture("retired", want="d")
        before = dict(tx["running"][0])
        with mock.patch.object(sup, "_retirement_alive", return_value=False), \
                mock.patch.object(sup, "_restart_and_verify", return_value={"pid": 2002, "start_ticks": 900}) as start, \
                mock.patch.object(sup, "_write_active_marker") as commit:
            sup._start_group([(sup, before)], str(sup.generation_binary("C")), sup.selected_runner_generation(),
                             None, .1, retirement=True)
        self.assertEqual(start.call_args.kwargs["sv_action"], "once")
        self.assertEqual(commit.call_args.kwargs["retirement"], tx)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux named pidfd capability")
    def test_termux_named_libc_pidfd_binding_without_python_wrappers(self):
        from scripts import runit_service
        with mock.patch.dict(os.__dict__), mock.patch.dict(signal.__dict__):
            os.__dict__.pop("pidfd_open", None)
            signal.__dict__.pop("pidfd_send_signal", None)
            fd = runit_service._pidfd_open(os.getpid())
            try:
                runit_service._pidfd_signal(fd, 0)
            finally:
                os.close(fd)


if __name__ == "__main__":
    unittest.main()
