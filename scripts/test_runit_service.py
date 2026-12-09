#!/usr/bin/env python3
"""S13 local supervised admission/selection and readback controls.
The original pre-S13 tests and baseline literals remain in the parent commit.
Old running-rebind positives are intentionally NOT claimed: exercise the
approved no-effect fence instead. Production installer admission is also
tested separately by .github/scripts/test_install_recovery.py.
"""
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import shlex
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
from unittest import mock

from scripts import runit_service as rs
from scripts.runit_service import ServiceSupervisor, SupervisionError, preprocess_cli_argv

HELPER = Path(rs.__file__).resolve()
NATIVE = all(shutil.which(n) for n in ("runsv", "runsvdir", "sv", "svlogd"))


class RunitSupervisionTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="codex-runit-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / "home"
        self.prefix = self.root / "usr"
        self.home.mkdir(mode=0o700)
        (self.prefix / "bin").mkdir(parents=True, mode=0o700)
        self.trust = self.home / ".local/lib/codex/wrapper/release-public-key.pem"
        self.trust.parent.mkdir(parents=True, mode=0o700)
        self.private = self.root / "fixture-private.pem"
        self._key()
        self.sv_log = self.root / "sv.log"
        self.sv_bin = self.prefix / "bin/sv-fixture"
        self.sv_bin.write_text(f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{self.sv_log}'\nexit 1\n")
        self.sv_bin.chmod(0o700)

    def _key(self):
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(self.private)],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(self.private), "-pubout", "-out", str(self.trust)],
                       check=True, capture_output=True)

    def sup(self, component="transport/tunnel-client", service=None, *, runner=False,
            companions=(), reader=None, native=False):
        binary = rs.RELEASE_COMPONENTS[component]
        if service is None:
            service = "termux-shell-tunnel" if binary == "tunnel-client" else binary
        return ServiceSupervisor(component=component, binary_name=binary, service_name=service,
            runner_component="transport/tunnel-client" if runner else None,
            runner_binary="tunnel-client" if runner else None, companion_services=companions,
            home=self.home, prefix=self.prefix, sv_bin=shutil.which("sv") if native else str(self.sv_bin),
            proc_reader=reader)

    def _sign(self, manifest):
        subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", str(self.private), "-rawin",
                        "-in", str(manifest), "-out", str(manifest.with_name("SHA256SUMS.sig"))],
                       check=True, capture_output=True)

    def image(self, sup, seq, label, content=None):
        """Exact synthetic signed archive and explicit known-admitted fixture.
        Not a product first-creation or floor-publication test."""
        commit = hashlib.sha1(f"{sup.component}:{seq}:{label}".encode()).hexdigest()
        ver = label if sup.component == "transport/tunnel-client" else "0.1.0"
        tag = "termux-mcp" if sup.binary_name in rs.MCP_BUNDLE_COMPONENTS else sup.binary_name
        version = f"{ver}-{commit[:8]}" + (f"-{seq}" if tag == "termux-mcp" else "")
        g = sup.generation_dir(version)
        (g / "bin").mkdir(parents=True, mode=0o700)
        (g / "signed").mkdir(mode=0o700)
        if content is None:
            content = f"#!/bin/sh\nprintf '%s\\n' '{label}'\nexit 0\n".encode()
        files = {f"bin/{sup.binary_name}": content}
        if tag == "tunnel-client":
            files["build.json"] = json.dumps({"upstream_version": ver}).encode() + b"\n"
        sums = "".join(f"{hashlib.sha256(v).hexdigest()}  {n}\n" for n, v in files.items()).encode()
        files["SHA256SUMS"] = sums
        for name, value in files.items():
            (g / name).write_bytes(value)
            (g / name).chmod(0o700 if name.startswith("bin/") else 0o600)
        main = g / sup.binary_name
        main.write_bytes(content)
        main.chmod(0o700)
        archive_name = f"{sup.binary_name}-aarch64-linux-android.tar.gz"
        archive = g / "signed" / archive_name
        with tarfile.open(archive, "w:gz") as tf:
            for name, value in files.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(value)
                entry.mode = 0o700 if name.startswith("bin/") else 0o600
                tf.addfile(entry, io.BytesIO(value))
        digest = rs.sha256_file(archive)
        signed = g / "signed"
        (signed / "release-public-key.pem").write_bytes(self.trust.read_bytes())
        (signed / (archive_name + ".sha256")).write_text(f"{digest}  {archive_name}\n")
        manifest = signed / "SHA256SUMS"
        manifest.write_text(f"# format=codex-release-sums-v2\n# component={tag}\n"
                            f"# sequence={seq}\n# commit={commit}\n{digest}  {archive_name}\n")
        self._sign(manifest)
        floor_path, floor = rs.read_floor(self.home, sup.binary_name)
        floor_path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        floor_path.write_text(f"{max(floor,seq)}\n")
        floor_path.chmod(0o600)
        (sup.comp_root / ".activation.lock").touch(mode=0o600, exist_ok=True)
        self.assertTrue(sup._component_generation(version)["valid"])
        return version

    def seed_pair(self, sup, current, previous=None):
        """Exact preexisting pair in exclusive isolated fixture."""
        for name, version in (("current", current), ("previous", previous)):
            link = sup.comp_root / name
            if os.path.lexists(link):
                link.unlink()
            if version is not None:
                link.symlink_to("generations/" + version)
        rs.fsync_dir(sup.comp_root)

    def pair(self, sup):
        return tuple(os.readlink(sup.comp_root / n) if os.path.lexists(sup.comp_root/n) else None
                     for n in ("current","previous"))

    def three(self, sup):
        a,b,c = [self.image(sup, seq, label) for seq,label in ((10,"A"),(11,"B"),(12,"C"))]
        self.seed_pair(sup,b,a)
        return a,b,c

    def args(self,sup,*tail):
        args = ["--home",str(self.home),"--prefix",str(self.prefix),"--component",sup.component,
                "--binary",sup.binary_name,"--service",sup.service_name]
        if sup.has_runner:
            args += ["--runner-component",sup.runner_component,"--runner-binary",sup.runner_binary]
        for name in sup.companion_services:
            args += ["--companion-service",name]
        return args+list(tail)

    def cli(self,sup,*tail,expected=0,script=None,env=None):
        x = subprocess.run([sys.executable,str(script or HELPER),*self.args(sup,*tail)],
                           env=env,capture_output=True,text=True,timeout=25)
        self.assertEqual(x.returncode,expected,(tail,x.stdout,x.stderr))
        return json.loads(x.stdout) if expected == 0 else x.stderr

    def snapshot(self,sup):
        paths=[sup.current_link,sup.previous_link,sup.comp_root/".selection-intent.json"]
        return [(p.lstat().st_ino,os.readlink(p) if p.is_symlink() else p.read_bytes())
                if os.path.lexists(p) else None for p in paths]

    def enroll(self,sup):
        if sup.service_name.endswith("-tunnel"):
            short=sup.service_name.removesuffix("-tunnel")
            # Standard legacy generated script, explicit runner/component plan,
            # known fixture worker artifact, and no direct worker registration.
            worker=self.sup("mcp/"+short,service=sup.service_name,runner=True)
            if not worker.current_link.exists():
                version=self.image(worker,10,"worker")
                self.seed_pair(worker,version)
            config=self.home/".config/codex/tunnels"/(short+".yaml")
            config.parent.mkdir(parents=True,exist_ok=True,mode=0o700)
            config.write_text('mcp:\n  commands:\n    - channel: main\n      command: "'+
                              str(worker.current_link/worker.binary_name)+'"\n')
            config.chmod(0o600)
            actual=worker
            args=["run","--config",str(config),"--mcp.stdio-send-initialized-notification"]
        else:
            actual=sup
            args=["serve"] if sup.component=="providers/chatgpt" else [
                "--unix-socket",str(self.home/".local/state/codex/services"/sup.service_name/"mcp.sock")]
        tail=["enroll"]
        for arg in args:
            tail += ["--arg",arg]
        return self.cli(actual,*tail)

    def test_archive_exact_identity_and_legacy_no_key_copy(self):
        sup=self.sup()
        version=self.image(sup,10,"archive")
        g=sup.generation_dir(version); signed=g/"signed"
        self.assertTrue(sup._component_generation(version)["valid"])
        (signed/"release-public-key.pem").unlink()
        (signed/"tunnel-client-aarch64-linux-android.tar.gz.sha256").unlink()
        self.assertTrue(sup._component_generation(version)["valid"])
        archive=signed/"tunnel-client-aarch64-linux-android.tar.gz"
        archive.unlink()
        self.assertFalse(sup._component_generation(version)["valid"])
        # Headerless directly signed old binary does not establish sequence or
        # admitted archive identity under approved S13.
        manifest=signed/"SHA256SUMS"
        manifest.write_text(f"{rs.sha256_file(g/sup.binary_name)}  bin/{sup.binary_name}\n")
        self._sign(manifest)
        self.assertFalse(sup._component_generation(version)["valid"])

    def test_corrupt_archive_and_extracted_bundle_controls(self):
        sup=self.sup()
        for seq,failure in enumerate(("root-binary","packaged-binary","missing-inner-manifest",
                    "duplicate-inner-entry","bad-signature","missing-signature","wrong-key",
                    "missing-trusted-key","bad-sidecar","wrong-component","missing-archive-entry",
                    "duplicate-signed-entry","bad-signed-digest","symlink-inner-manifest",
                    "forged-local-checksums","extra-file","archive-tamper","floor"),1):
            with self.subTest(failure=failure):
                version=self.image(sup,seq,"f"+str(seq))
                g=sup.generation_dir(version); signed=g/"signed"; sums=signed/"SHA256SUMS"
                inner=g/"SHA256SUMS"; main=g/sup.binary_name; packaged=g/"bin"/sup.binary_name
                if failure=="root-binary":main.write_bytes(b"tampered")
                elif failure=="packaged-binary":packaged.write_bytes(b"tampered")
                elif failure=="missing-inner-manifest":inner.unlink()
                elif failure=="duplicate-inner-entry":inner.write_text(inner.read_text()*2)
                elif failure=="bad-signature":(signed/"SHA256SUMS.sig").write_bytes(b"x"*64)
                elif failure=="missing-signature":(signed/"SHA256SUMS.sig").unlink()
                elif failure=="wrong-key":(signed/"release-public-key.pem").write_bytes(b"bad")
                elif failure=="missing-trusted-key":self.trust.rename(self.root/"saved-key.pem")
                elif failure=="bad-sidecar":(signed/"tunnel-client-aarch64-linux-android.tar.gz.sha256").write_text("0"*64+"  tunnel-client-aarch64-linux-android.tar.gz\n")
                elif failure in ("wrong-component","missing-archive-entry","duplicate-signed-entry","bad-signed-digest"):
                    lines=sums.read_text().splitlines()
                    if failure=="wrong-component":lines[1]="# component=termux-shell-mcp"
                    elif failure=="missing-archive-entry":lines[-1]=lines[-1].replace("tunnel-client","other")
                    elif failure=="duplicate-signed-entry":lines.append(lines[-1])
                    else:lines[-1]="bad  tunnel-client-aarch64-linux-android.tar.gz"
                    sums.write_text("\n".join(lines)+"\n");self._sign(sums)
                elif failure=="symlink-inner-manifest":
                    inner.rename(g/"other-sums");inner.symlink_to(g/"other-sums")
                elif failure=="forged-local-checksums":
                    main.write_bytes(b"forged");packaged.write_bytes(b"forged")
                    inner.write_text(f"{rs.sha256_file(main)}  bin/{sup.binary_name}\n"+inner.read_text().splitlines()[-1]+"\n")
                elif failure=="extra-file":(g/"unexpected").write_bytes(b"extra")
                elif failure=="archive-tamper":(signed/"tunnel-client-aarch64-linux-android.tar.gz").write_bytes(b"bad")
                elif failure=="floor":rs.read_floor(self.home,sup.binary_name)[0].write_text("0\n")
                try:self.assertFalse(sup._component_generation(version)["valid"])
                finally:
                    if failure=="missing-trusted-key":(self.root/"saved-key.pem").rename(self.trust)

    def _archive_fixture(self):
        sup = self.sup()
        version = self.image(sup, 10, "root-controls")
        root = sup.generation_dir(version)
        signed = root / "signed"
        archive = signed / f"{sup.binary_name}-aarch64-linux-android.tar.gz"
        with tarfile.open(archive, "r:gz") as tf:
            members = [(m, tf.extractfile(m).read()) for m in tf]
        return sup, root, archive, members

    def _rewrite_fixture_archive(self, archive, members):
        # Mutate only disposable signed input. Never extract synthetic negatives.
        with tarfile.open(archive, "w:gz") as tf:
            for member, body in members:
                tf.addfile(member, io.BytesIO(body) if body is not None else None)
        self._resign_fixture_archive(archive)

    def _resign_fixture_archive(self, archive):
        digest = rs.sha256_file(archive)
        manifest = archive.parent / "SHA256SUMS"
        manifest.write_text("\n".join(manifest.read_text().splitlines()[:4] +
                            [f"{digest}  {archive.name}"]) + "\n")
        archive.with_name(archive.name + ".sha256").write_text(f"{digest}  {archive.name}\n")
        self._sign(manifest)

    @staticmethod
    def _member(name, kind=tarfile.DIRTYPE, size=0, link=""):
        member = tarfile.TarInfo(name)
        member.type = kind
        member.size = size
        member.linkname = link
        return member, None

    def test_archive_conventional_root_and_rootless(self):
        sup, root, archive, members = self._archive_fixture()
        directory = self._member("./bin")
        for label, case in (
                ("rootless", members),
                ("root-first", [self._member("."), directory, *members]),
                ("root-last", [directory, *members, self._member("./")]),
                ("root-middle", [members[0], self._member("."), *members[1:]])):
            with self.subTest(label=label):
                self._rewrite_fixture_archive(archive, case)
                result = rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
                self.assertEqual(result["archive"], rs.sha256_file(archive))
        # Ordinary AREGTYPE and exactly one leading ./ are valid too.
        import copy
        altered = copy.copy(members[0][0])
        altered.name = "./" + altered.name
        altered.type = tarfile.AREGTYPE
        self._rewrite_fixture_archive(archive, [(altered, members[0][1]), *members[1:]])
        self.assertEqual(rs.artifact_identity(self.home, root, sup.component, sup.binary_name)["sequence"], 10)

    def test_archive_rejects_noncanonical_members_and_types(self):
        sup, root, archive, members = self._archive_fixture()
        first = members[0][0].name
        cases = [
            ("empty", [self._member("")]),
            ("absolute-root", [self._member("/")]),
            ("absolute-root-repeat", [self._member("//")]),
            ("absolute", [self._member("/bin")]),
            ("dot-alias", [self._member("././")]),
            ("dot-alias2", [self._member("./.")]),
            ("traversal", [self._member("../bin")]),
            ("inside-traversal", [self._member("bin/../bin")]),
            ("repeated-prefix", [self._member("././bin")]),
            ("inside-dot", [self._member("bin/./other")]),
            ("inside-empty", [self._member("bin//other")]),
            ("control", [self._member("bin/other\nname")]),
            ("regular-trailing-slash", [self._member("other/", tarfile.REGTYPE)]),
            ("duplicate-root", [self._member("."), self._member("./")]),
            ("root-file", [self._member(".", tarfile.REGTYPE)]),
            ("root-payload", [self._member(".", size=1)]),
            ("dir-payload", [self._member("bin", size=1)]),
            ("dir-link", [self._member("bin", link="other")]),
            ("duplicate-normalized", [self._member("bin"), self._member("./bin")]),
            ("file-dir-collision", [self._member(first)]),
            ("reserved", [self._member("signed")]),
            ("reserved-child", [self._member("signed/other")]),
            ("reserved-public", [self._member(sup.binary_name, tarfile.REGTYPE)]),
            ("link", [self._member("link", tarfile.SYMTYPE, link="bin")]),
            ("hardlink-header", [self._member("link", tarfile.LNKTYPE, link=first)]),
            ("fifo", [self._member("fifo", tarfile.FIFOTYPE)]),
            ("character-device", [self._member("device", tarfile.CHRTYPE)]),
            ("block-device", [self._member("device", tarfile.BLKTYPE)]),
            ("contiguous", [self._member("contiguous", tarfile.CONTTYPE)]),
            ("regular-link-field", [self._member("other", tarfile.REGTYPE, link="bin")]),
        ]
        for label, extra in cases:
            with self.subTest(label=label):
                # Put a colliding directory after the regular file so refusal
                # cannot depend merely on an extracted-file type mismatch.
                case = [*members, *extra] if label == "file-dir-collision" else [*extra, *members]
                self._rewrite_fixture_archive(archive, case)
                with self.assertRaisesRegex(SupervisionError, "unsafe or duplicate|nonregular"):
                    rs.artifact_identity(self.home, root, sup.component, sup.binary_name)

    def test_archive_logical_member_and_byte_bounds(self):
        sup, root, archive, members = self._archive_fixture()
        dirs = []
        for n in range(4096 - len(members) - 1):
            name = f"d{n:04d}"
            (root / name).mkdir(mode=0o700)
            dirs.append(self._member(name))
        exact = [self._member("."), *members, *dirs]
        self.assertEqual(len(exact), 4096)
        self._rewrite_fixture_archive(archive, exact)
        self.assertEqual(rs.artifact_identity(self.home, root, sup.component, sup.binary_name)["sequence"], 10)
        (root / "extra-dir").mkdir(mode=0o700)
        self._rewrite_fixture_archive(archive, [*exact, self._member("extra-dir")])
        with self.assertRaisesRegex(SupervisionError, "archive extraction bound exceeded"):
            rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
        # Header only: no allocation or extraction of hundreds of MiB.
        import gzip
        for size, error in ((268435456, "archive extraction size mismatch"),
                            (268435457, "archive extraction bound exceeded")):
            member, _ = self._member(members[0][0].name, tarfile.REGTYPE, size)
            with gzip.open(archive, "wb") as stream:
                stream.write(member.tobuf())
                stream.write(b"\0" * 1024)
            self._resign_fixture_archive(archive)
            # At the exact limit the ordinary extracted-size check is reached.
            # Above it refusal precedes any attempt to read the declared body.
            with self.subTest(size=size), self.assertRaisesRegex(SupervisionError, error):
                rs.artifact_identity(self.home, root, sup.component, sup.binary_name)

    def test_archive_exposed_sparse_negative_and_extracted_metadata(self):
        sup, root, archive, members = self._archive_fixture()
        # Inject only tarfile-exposed metadata into the actual consumer, while
        # the signed input remains exact. No malformed payload is extracted.
        for label, attr, value in (("sparse", "sparse", []), ("negative", "size", -1)):
            with self.subTest(label=label):
                import copy
                member = copy.copy(members[0][0])
                setattr(member, attr, value)
                with mock.patch.object(rs.tarfile, "open") as opened:
                    opened.return_value.__enter__.return_value.__iter__.return_value = iter([member])
                    with self.assertRaisesRegex(SupervisionError, "nonregular"):
                        rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
        packaged = root / members[0][0].name
        original = packaged.read_bytes()
        packaged.chmod(0o722)
        with self.assertRaisesRegex(SupervisionError, "unsafe owner/type/mode"):
            rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
        packaged.chmod(0o700)
        packaged.write_bytes(original + b"x")
        with self.assertRaisesRegex(SupervisionError, "size mismatch"):
            rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
        packaged.write_bytes(bytes([original[0] ^ 1]) + original[1:])
        with self.assertRaisesRegex(SupervisionError, "extraction mismatch"):
            rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
        packaged.write_bytes(original)
        real_lstat = Path.lstat
        for field, value in ((3, 2), (4, os.getuid() + 1)):
            def fake_lstat(path):
                result = real_lstat(path)
                if path == packaged:
                    values = list(result)
                    values[field] = value
                    return os.stat_result(values)
                return result
            with self.subTest(field=field), mock.patch.object(Path, "lstat", fake_lstat):
                with self.assertRaisesRegex(SupervisionError, "unsafe owner/type/mode"):
                    rs.artifact_identity(self.home, root, sup.component, sup.binary_name)
        packaged.unlink()
        packaged.mkdir(mode=0o700)
        with self.assertRaisesRegex(SupervisionError, "unsafe owner/type/mode"):
            rs.artifact_identity(self.home, root, sup.component, sup.binary_name)

    def test_all_standard_component_archive_names(self):
        for component in rs.RELEASE_COMPONENTS:
            with self.subTest(component=component):
                sup=self.sup(component)
                version=self.image(sup,10,"test")
                self.seed_pair(sup,version)
                self.assertTrue(sup.selected_generation()["valid"])
                wrong=ServiceSupervisor(component=component,binary_name="wrong",service_name=sup.service_name,
                                        home=self.home,prefix=self.prefix)
                self.assertFalse(wrong.selected_generation()["valid"])

    def test_rotated_key_exact_offline_rollback(self):
        sup=self.sup();a=self.image(sup,10,"A");self.seed_pair(sup,a)
        retired=self.trust.parent/"retired-keys";retired.mkdir(mode=0o700)
        (retired/(rs.sha256_file(self.trust)+".pem")).write_bytes(self.trust.read_bytes())
        self._key();b=self.image(sup,11,"B")
        self.cli(sup,"select-offline",b)
        self.cli(sup,"select-offline","--previous")
        self.assertEqual(self.pair(sup),("generations/"+a,"generations/"+b))
        self.assertEqual(rs.read_floor(self.home,sup.binary_name)[1],11)
        next(retired.iterdir()).unlink()
        self.assertFalse(sup.selected_generation()["valid"])
        self.assertTrue(sup._component_generation(b)["valid"])

    def test_provider_reader_level_rollback_guard(self):
        sup=self.sup("providers/chatgpt")
        def reader(level):
            return (f"#!{sys.executable}\nimport sys\nassert sys.argv[1:]==['binding-reader-level']\n"
                    + (f"print({level})\n" if level else
                       "print(\"chatgpt-provider: unknown subcommand 'binding-reader-level' (try --help)\",file=sys.stderr)\nsys.exit(2)\n")).encode()
        a=self.image(sup,10,"old",reader(0));b=self.image(sup,11,"new",reader(2))
        c=self.image(sup,12,"compatible",reader(2))
        self.seed_pair(sup,a);self.cli(sup,"select-offline",b)
        before=self.snapshot(sup)
        self.assertIn("lower binding reader",self.cli(sup,"select-offline","--previous",expected=1))
        self.assertEqual(self.snapshot(sup),before)
        self.cli(sup,"select-offline",c);self.cli(sup,"select-offline","--previous")
        self.assertEqual(self.pair(sup),("generations/"+b,"generations/"+c))

    def _provider_group(self):
        # The existing generated shape, not enrollment through the proposed
        # recognizer: this reproduces the actual V9 pre-existing registration.
        sup = self.sup("providers/chatgpt")
        reader = b"#!/bin/sh\n[ \"$1\" = binding-reader-level ] || exit 2\necho 2\n"
        versions = [self.image(sup, seq, label, reader)
                    for seq, label in ((10, "A"), (11, "B"), (12, "C"))]
        self.seed_pair(sup, versions[1], versions[0])
        config_dir = self.home / ".config/codex/providers"
        config_dir.mkdir(parents=True, mode=0o700)
        (config_dir / "chatgpt.toml").write_text("[server]\nbind = \"127.0.0.1:4319\"\n")
        self.enroll(sup)
        self.assertEqual(set(sup._registry()), {sup.service_name})
        names = (sup.service_name, "chatgpt-provider-janmori101", "chatgpt-provider-szob")
        for i, name in enumerate(names[1:], 1):
            profile = name.removeprefix("chatgpt-provider-")
            config = config_dir / ("chatgpt-" + profile + ".toml")
            config.write_text(f'[server]\nbind = "127.0.0.1:{4319+i}"\nstate_dir = "{self.root}/state-{profile}"\n'
                              f'[host]\nprofile_dir = "{self.root}/profile-{profile}"\n')
            config.chmod(0o600)
            member = sup.service_dir.parent / name
            (member / "log").mkdir(parents=True, mode=0o700)
            run = member / "run"
            run.write_text("#!/bin/sh\nset -eu\nexec 2>&1\nexec " +
                           shlex.join([str(sup.current_link / sup.binary_name), "serve",
                                       "--config", str(config)]) + "\n")
            log = member / "log/run"
            log_out = self.home / ".local/state/codex/services" / name / "log"
            log_out.mkdir(parents=True, mode=0o700)
            log.write_text("#!/bin/sh\nexec svlogd -tt " + shlex.quote(str(log_out)) + "\n")
            run.chmod(0o700)
            log.chmod(0o700)
        return sup, names, versions, config_dir

    def test_provider_canonical_standalone_default_and_config(self):
        sup = self.sup("providers/chatgpt")
        version = self.image(sup, 10, "canonical")
        self.seed_pair(sup, version)
        self.enroll(sup)
        image = sup.generation_binary(version)
        sup._proc_reader = lambda _: {"enrolled": True, "state": "running", "pid": 100,
            "start_ticks": 1000, "uid": os.getuid(), "exe": str(image),
            "image": rs.identity(image.stat())}
        self.assertIsNone(sup._registry()[sup.service_name][6])
        self.assertEqual(sup.status()["activation_state"], "active")
        config = self.home / ".config/codex/providers/chatgpt.toml"
        config.parent.mkdir(parents=True, mode=0o700)
        config.write_text("[server]\nbind = \"127.0.0.1:4319\"\n")
        config.chmod(0o600)
        record = sup._registry()[sup.service_name][6]
        self.assertEqual(record[:3], (str(config), *rs.identity(config.stat())))
        self.assertEqual(record[-1], rs.sha256_file(config))
        self.assertEqual(sup.status()["required_services"], [sup.service_name])
        before = self.snapshot(sup)
        parked = self.root / "parked-config-dir"
        config.parent.rename(parked)
        config.parent.symlink_to(parked)
        try:
            with self.assertRaises(SupervisionError):
                sup.status()
            self.assertEqual(self.snapshot(sup), before)
        finally:
            config.parent.unlink()
            parked.rename(config.parent)
        self.assertEqual(sup.status()["activation_state"], "active")

    def test_provider_profile_registry_and_exact_group_readback(self):
        sup, names, versions, configs = self._provider_group()
        before = self.snapshot(sup)
        registry = sup._registry()
        self.assertEqual(set(registry), set(names))
        self.assertEqual({v[5] for v in registry.values()}, {"provider"})
        exact = self.sup("providers/chatgpt", companions=names[1:])
        self.assertEqual(exact._registry(), registry)
        image = sup.generation_binary(versions[1])
        observations = {name: {"enrolled": True, "state": "running", "pid": i + 100,
                               "start_ticks": i + 1000, "uid": os.getuid(),
                               "exe": str(image), "image": rs.identity(image.stat())}
                        for i, name in enumerate(names)}
        sup._proc_reader = exact._proc_reader = lambda path: observations[path.name].copy()
        for reader in (sup, exact):
            result = reader.status(readiness_cmd=["true"])
            self.assertEqual(result["activation_state"], "active")
            self.assertEqual(result["required_services"], sorted(names))
            self.assertEqual({x["service"] for x in result["group"] if x["matched"]}, set(names))
        # A named member is not a separate component or a narrowed owner.
        named = self.sup("providers/chatgpt", service=names[1], companions=(names[0], names[2]),
                         reader=sup._proc_reader)
        self.assertEqual(named.status()["required_services"], sorted(names))
        for name in names:
            prior = observations[name].copy()
            for changed in ({"start_ticks": None}, {"uid": os.getuid()+1},
                            {"image": None}, {"exe": str(image)+" (deleted)"},
                            {"exe": str(sup.generation_binary(versions[0]))},
                            {"state": "stopped"}):
                with self.subTest(name=name, changed=changed):
                    observations[name] = {**prior, **changed}
                    self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"], "active")
            observations[name] = prior
        self.assertEqual(sup.activate(versions[2])["activation_state"], "pending_activation")
        self.assertEqual(sup.rollback()["activation_state"], "pending_activation")
        self.assertEqual(self.snapshot(sup), before)
        self.assertFalse(self.sv_log.exists())

    def test_provider_profile_enrollment_and_scope_refusals(self):
        sup, names, versions, configs = self._provider_group()
        parent = sup.service_dir.parent
        before = self.snapshot(sup)
        config = configs / "chatgpt-janmori101.toml"
        member = parent / names[1]
        run = member / "run"
        data = run.read_bytes()
        registry = sup._registry()
        for name in names[1:]:
            exact = self.sup("providers/chatgpt", service=name, companions=tuple(n for n in names if n != name))
            cfg = configs / ("chatgpt-" + name.removeprefix("chatgpt-provider-") + ".toml")
            self.cli(exact, "enroll", "--arg", "serve", "--arg", "--config", "--arg", str(cfg))
            self.assertEqual(sup._registry(), registry)
        # New generated profile enrollment under the same existing root.
        newname = "chatgpt-provider-fixture-tunnel"
        newcfg = configs / "chatgpt-fixture-tunnel.toml"
        newcfg.write_text("[server]\nbind = \"127.0.0.1:4999\"\n")
        newcfg.chmod(0o600)
        new = self.sup("providers/chatgpt", service=newname, companions=names)
        self.cli(new, "enroll", "--arg", "serve", "--arg", "--config", "--arg", str(newcfg))
        self.assertEqual(set(sup._registry()), set(names) | {newname})
        shutil.rmtree(new.service_dir)  # owned, never launched fixture registration
        self.assertEqual(sup._registry(), registry)

        def refuse():
            with self.assertRaises((SupervisionError, OSError)):
                sup.status()
            self.assertEqual(self.snapshot(sup), before)

        for companions in ((names[1],), (*names[1:], "chatgpt-provider-missing"), ("foreign",),
                           (names[1], names[1]), names):
            with self.subTest(companions=companions):
                with self.assertRaises(SupervisionError):
                    self.sup("providers/chatgpt", companions=companions).status()
                self.assertEqual(self.snapshot(sup), before)
        # A valid-looking name cannot point to another profile, noncanonical
        # path, arbitrary args, or a different inherited HOME.
        for changed in (data.replace(str(config).encode(), str(configs/"chatgpt-szob.toml").encode()),
                        data.replace(str(config).encode(), str(configs/"../providers/chatgpt-janmori101.toml").encode()),
                        data.replace(b"serve --config", b"serve --bind 127.0.0.1:4998 --config"),
                        data.replace(b"exec 2>&1\n", b"exec 2>&1\nexport HOME=/foreign\n")):
            run.write_bytes(changed)
            refuse()
            run.write_bytes(data)
        saved = self.root / "config-original"
        config.rename(saved)
        try:
            refuse()
            config.symlink_to(saved)
            refuse()
            config.unlink()
        finally:
            saved.rename(config)
        config.chmod(0o620)
        refuse()
        config.chmod(0o600)
        lstat = Path.lstat
        def foreign(path, *a, **k):
            observed = lstat(path, *a, **k)
            if path == config:
                fields = list(observed)
                fields[4] = observed.st_uid + 1
                return os.stat_result(fields)
            return observed
        with mock.patch.object(Path, "lstat", new=foreign):
            refuse()
        for alias in ("alternate", ".codex-offline-alternate", "chatgpt-provider-alias"):
            link = parent / alias
            link.symlink_to(member)
            try: refuse()
            finally: link.unlink()
        # Existing custom consumer cannot become invisible when hidden.
        for name in ("custom-provider", ".codex-offline-custom-provider"):
            custom = parent / name
            custom.mkdir(mode=0o700)
            (custom / "run").write_bytes(data)
            try: refuse()
            finally: shutil.rmtree(custom)
        hidden = parent / (".codex-offline-" + names[1])
        member.rename(hidden)
        try: refuse()
        finally: hidden.rename(member)
        parked = self.root / "canonical-parked"
        sup.service_dir.rename(parked)
        try: refuse()
        finally: parked.rename(sup.service_dir)
        self.assertEqual(self.snapshot(sup), before)
        self.assertEqual(run.read_bytes(), data)
        self.assertFalse(self.sv_log.exists())

    def test_provider_profile_readback_config_and_roster_replacement(self):
        sup, names, versions, configs = self._provider_group()
        image = sup.generation_binary(versions[1])
        sup._proc_reader = lambda path: {"enrolled": True, "state": "running",
            "pid": 100+names.index(path.name), "start_ticks": 1000+names.index(path.name),
            "uid": os.getuid(), "exe": str(image), "image": rs.identity(image.stat())}
        before = self.snapshot(sup)
        self.assertEqual(sup.status()["activation_state"], "active")
        config = configs / "chatgpt-janmori101.toml"
        saved = self.root / "saved-config"
        def replace_config(*_):
            config.rename(saved)
            config.write_bytes(saved.read_bytes())
            config.chmod(0o600)
            return None
        with mock.patch.object(rs, "command_failure", side_effect=replace_config):
            self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"], "active")
        config.unlink()
        saved.rename(config)
        original_bytes = config.read_bytes()
        def change_config(*_):
            config.write_bytes(original_bytes + b"# changed during readback\n")
            return None
        with mock.patch.object(rs, "command_failure", side_effect=change_config):
            self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"], "active")
        config.write_bytes(original_bytes)
        member = sup.service_dir.parent / names[2]
        parked = self.root / "parked-member"
        def remove_member(*_):
            member.rename(parked)
            return None
        with mock.patch.object(rs, "command_failure", side_effect=remove_member):
            self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"], "active")
        parked.rename(member)
        self.assertEqual(self.snapshot(sup), before)
        self.assertEqual(sup.status()["activation_state"], "active")

    @unittest.skipUnless(NATIVE, "native runit required for actual isolated fixture")
    def test_provider_profile_offline_native_and_intent_origin(self):
        sup, names, (a,b,c), configs = self._provider_group()
        parent = sup.service_dir.parent
        for name in names:
            path = parent / name
            (path / "down").write_bytes(b"operator-down\n")
            self.initialize_stopped_native(path)
            path.rename(parent / (".codex-offline-" + name))
        rs.fsync_dir(parent)
        full = self.sup("providers/chatgpt", companions=names[1:])
        original = self.snapshot(sup)
        for name in names:
            lock = parent / (".codex-offline-" + name) / "supervise/lock"
            with rs.stable_lock(lock):
                self.cli(full, "select-offline", c, expected=1)
                self.assertEqual(self.snapshot(sup), original)
        driver = self._fault_driver()
        self.cli(full, "select-offline", c, expected=37, script=driver,
                 env={**os.environ, "S13_TEST_FAULT": "before-current"})
        self.assertEqual(self.pair(sup), ("generations/"+b, "generations/"+b))
        intent = sup.comp_root / ".selection-intent.json"
        record = json.loads(intent.read_text())
        self.assertEqual(set(record["domain"]["services"]), set(names))
        self.assertEqual(record["domain"]["names"], sorted(names))
        self.assertEqual(record["domain"]["plan"]["required"], {n:"provider" for n in names})
        for name in names:
            cfg = configs / ("chatgpt" + name.removeprefix("chatgpt-provider") + ".toml")
            bound = record["domain"]["services"][name]["registration"][6]
            self.assertEqual(bound[:3], [str(cfg), *rs.identity(cfg.stat())])
            self.assertEqual(bound[-1], rs.sha256_file(cfg))
        pending = self.snapshot(sup)
        # Original config inode/digest must remain bound, even if replacement
        # has identical bytes; original service and native scope must match.
        cfg = configs / "chatgpt-szob.toml"
        saved = self.root / "saved-config"
        cfg.rename(saved)
        cfg.write_bytes(saved.read_bytes())
        cfg.chmod(0o600)
        self.cli(full, "select-offline", "--previous", expected=1)
        self.assertEqual(self.snapshot(sup), pending)
        cfg.unlink()
        saved.rename(cfg)
        hidden = parent / (".codex-offline-" + names[2])
        parked = self.root / "parked-member"
        hidden.rename(parked)
        for owner in (sup, full):
            self.cli(owner, "select-offline", "--previous", expected=1)
            self.assertEqual(self.snapshot(sup), pending)
        parked.rename(hidden)
        lock = hidden / "supervise/lock"
        saved_lock = self.root / "saved-native-lock"
        lock.rename(saved_lock)
        lock.touch(mode=0o600)
        self.cli(full, "select-offline", "--previous", expected=1)
        self.assertEqual(self.snapshot(sup), pending)
        lock.unlink()
        saved_lock.rename(lock)
        self.cli(full, "select-offline", "--previous")
        self.assertEqual(self.pair(sup), ("generations/"+a, "generations/"+b))
        self.assertFalse(intent.exists())
        self.assertEqual(rs.read_floor(self.home, sup.binary_name)[1], 12)
        self.assertTrue(all((parent / (".codex-offline-" + n) / "down").exists() for n in names))
        self.assertFalse(any((parent / n).exists() for n in names))

    def test_first_epoch_exact_lock_guard_no_wildcard(self):
        import copy
        sup = self.sup("ext")
        sup.comp_root.mkdir(parents=True)
        (sup.comp_root / "generations/0.1.0-aaaaaaaa").mkdir(parents=True)
        sup.current_link.symlink_to("generations/0.1.0-aaaaaaaa")
        (self.prefix / "var/service").mkdir(parents=True)
        lock = sup.comp_root / ".activation.lock"
        lock.touch(mode=0o600)
        with sup._activation_lock() as check:
            with sup._offline_domain(check) as (verify, bound):
                verify()
        expected = copy.deepcopy(bound)
        expected["roots"][str(sup.comp_root)][1] = None
        sup._retirement_scope = {"domain": expected}
        original = self.root / "original-lock"
        lock.rename(original)
        lock.touch(mode=0o600)
        for phase in ("preflight", "commit"):
            with self.subTest(phase=phase), self.assertRaisesRegex(SupervisionError, "root/lock scope differs"):
                with sup._retirement_locked(lambda: None) as (verify, domain):
                    verify()
            lock.rename(self.root / (phase + "-lock"))
            lock.touch(mode=0o600)
        sup._retirement_scope = {"domain": bound}
        with self.assertRaisesRegex(SupervisionError, "originating native/root domain differs"):
            with sup._retirement_locked(lambda: None) as (verify, domain):
                verify()
        # Exclusive preparation cannot adopt an arbitrary extant lock.
        with self.assertRaises(FileExistsError):
            with sup._activation_lock(exclusive_create=bound["roots"][str(sup.comp_root)][0]):
                pass
        lock.unlink()
        original.rename(lock)
        with sup._retirement_locked(lambda: None) as (verify, domain):
            self.assertEqual(domain, bound)
            verify()

    def test_unregistered_offline_pair_positive_and_lock_contention(self):
        sup=self.sup();a,b,c=self.three(sup);before=self.snapshot(sup)
        root_mode=stat.S_IMODE(sup.comp_root.stat().st_mode)
        with rs.stable_lock(sup.comp_root/".activation.lock"):
            self.assertIn("another activation",self.cli(sup,"select-offline",c,expected=1))
            self.cli(sup,"status",expected=1)
            self.cli(sup,"enroll","--arg","run",expected=1)
            self.assertEqual(self.snapshot(sup),before)
        self.cli(sup,"select-offline",c)
        self.assertEqual(self.pair(sup),("generations/"+c,"generations/"+b))
        self.cli(sup,"select-offline","--previous")
        self.assertEqual(self.pair(sup),("generations/"+b,"generations/"+c))
        self.assertEqual(stat.S_IMODE(sup.comp_root.stat().st_mode),root_mode)
        self.assertFalse(sup.service_dir.exists())
        self.assertFalse(self.sv_log.exists())

    def test_unknown_precreated_unregistered_root_is_not_fresh(self):
        sup=self.sup();v=self.image(sup,10,"A")
        self.cli(sup,"select-offline",v,expected=1)
        self.cli(sup,"enroll","--arg","run",expected=1)
        self.assertIsNone(self.pair(sup)[0])
        self.assertFalse(sup.service_dir.exists())

    def test_exact_atomic_enrollment_and_hidden_refusal(self):
        sup=self.sup();a,b,c=self.three(sup)
        first=self.enroll(sup);run=sup.service_dir/"run";before=(run.stat().st_ino,run.read_bytes())
        self.assertEqual(self.enroll(sup),first)
        self.assertEqual((run.stat().st_ino,run.read_bytes()),before)
        self.assertIn(str(sup.current_link/sup.binary_name),run.read_text())
        self.assertIn("--admin-ui.codex-enabled=false",run.read_text())
        self.cli(sup,"enroll","--arg","run","--arg","--profile","--arg","different",expected=1)
        self.cli(sup,"enroll","--selected-version",c,"--arg","run",expected=1)
        hidden=sup.service_dir.with_name(".codex-offline-"+sup.service_name)
        sup.service_dir.rename(hidden)
        self.cli(sup,"enroll","--arg","run",expected=1)
        self.cli(sup,"select-offline",c,expected=1)  # no actual native lock/control
        self.assertFalse(sup.service_dir.exists())
        self.assertEqual((hidden/"run").read_bytes(),before[1])

    def test_v11_prospective_mixed_and_missing_selected_refuse(self):
        # Exact V11 public CLI: legacy first, direct worker would previously
        # become visible before the mixed-group error.
        runner=self.sup()
        a=self.image(runner,10,"runner");self.seed_pair(runner,a)
        self.enroll(runner)
        worker=self.sup("mcp/termux-shell",service="termux-shell-mcp")
        sock=self.home/".local/state/codex/services"/worker.service_name/"mcp.sock"
        args=("enroll","--arg","--unix-socket","--arg",str(sock))
        before=(runner.service_dir/"run").stat().st_ino,(runner.service_dir/"run").read_bytes()
        err=self.cli(worker,*args,expected=1)
        self.assertIn("mixed legacy and direct MCP consumers",err)
        self.assertFalse(os.path.lexists(worker.service_dir))
        self.assertEqual(((runner.service_dir/"run").stat().st_ino,(runner.service_dir/"run").read_bytes()),before)
        print("V11 legacy->direct: refused before visible worker; original unchanged",flush=True)

        # Exact opposite direction and missing selected required worker.
        # Dispose only the isolated legacy registration; keep signed roots.
        runner.service_dir.rename(self.root/"legacy-registration")
        config=self.home/".config/codex/tunnels/termux-shell.yaml"
        config.unlink()
        self.cli(worker,*args)
        worker_before=(worker.service_dir/"run").stat().st_ino,(worker.service_dir/"run").read_bytes()
        config.write_text('mcp:\n  commands:\n    - channel: main\n      command: "'+
                          str(worker.current_link/worker.binary_name)+'"\n')
        legacy=self.sup("mcp/termux-shell",service=runner.service_name,runner=True)
        self.cli(legacy,"enroll","--arg","run","--arg","--config","--arg",str(config),
                 "--arg","--mcp.stdio-send-initialized-notification",expected=1)
        self.assertFalse(os.path.lexists(runner.service_dir))
        self.assertEqual(((worker.service_dir/"run").stat().st_ino,(worker.service_dir/"run").read_bytes()),worker_before)
        config.write_text('mcp:\n  server_urls:\n    - channel: main\n      unix_socket: "'+str(sock)+'"\n')
        worker_version=worker.selected_generation()["version"]
        worker.current_link.unlink()
        err=self.cli(runner,"enroll","--arg","run","--arg","--config","--arg",str(config),expected=1)
        self.assertIn("required group selected artifact",err)
        self.assertFalse(os.path.lexists(runner.service_dir))
        self.assertFalse(os.path.lexists(worker.current_link))
        self.assertEqual(((worker.service_dir/"run").stat().st_ino,(worker.service_dir/"run").read_bytes()),worker_before)
        print("V11 required worker current absent: refused before visible tunnel; original unchanged",flush=True)
        self.seed_pair(worker,worker_version)
        self.cli(runner,"enroll","--arg","run","--arg","--config","--arg",str(config))
        self.assertTrue((runner.service_dir/"run").is_file())
        # A different caller role cannot publish a canonical name using a
        # different stable executable. Existing exact group stays unchanged.
        wrong=self.sup(service=worker.service_name)
        self.cli(wrong,*args,expected=1)
        self.assertEqual(((worker.service_dir/"run").stat().st_ino,(worker.service_dir/"run").read_bytes()),worker_before)

    def test_v11_worker_first_requires_selected_runner(self):
        worker=self.sup("mcp/termux-shell",service="termux-shell-mcp")
        w=self.image(worker,10,"worker");self.seed_pair(worker,w)
        config=self.home/".config/codex/tunnels/termux-shell.yaml"
        config.parent.mkdir(parents=True,mode=0o700)
        sock=self.home/".local/state/codex/services"/worker.service_name/"mcp.sock"
        config.write_text('mcp:\n  server_urls:\n    - channel: main\n      unix_socket: "'+str(sock)+'"\n')
        self.cli(worker,"enroll","--arg","--unix-socket","--arg",str(sock),expected=1)
        self.assertFalse(os.path.lexists(worker.service_dir))
        runner=self.sup();v=self.image(runner,10,"runner");self.seed_pair(runner,v)
        self.enroll(worker)
        self.assertTrue((worker.service_dir/"run").is_file())
        self.assertFalse(os.path.lexists(runner.service_dir))
        self.cli(runner,"enroll","--arg","run","--arg","--config","--arg",str(config))
        self.assertTrue((runner.service_dir/"run").is_file())

    def test_partial_and_unknown_enrollment_refused(self):
        sup=self.sup();a,b,c=self.three(sup)
        sup.service_dir.mkdir(parents=True,mode=0o700)
        before=sup.service_dir.stat().st_ino
        self.cli(sup,"enroll","--arg","run",expected=1)
        self.assertEqual(sup.service_dir.stat().st_ino,before)
        self.assertFalse(list(sup.service_dir.iterdir()))
        sup.service_dir.rmdir()
        stage=sup.service_dir.parent/(".codex-enroll-"+sup.service_name+".old")
        stage.mkdir(mode=0o700)
        self.cli(sup,"enroll","--arg","run",expected=1)
        self.assertTrue(stage.is_dir())
        self.assertFalse(sup.service_dir.exists())

    def test_admin_bridge_flags_and_environment_rejected(self):
        sup=self.sup();a,b,c=self.three(sup)
        for args,env in ((["run","--admin-ui.codex-enabled=true"],{}),
                         (["run","--admin-ui.codex-enabled"],{}),
                         (["run","--"],{}),(["codex","status"],{}),
                         (["run"],{"ADMIN_UI_CODEX_ENABLED":"true"})):
            with self.subTest(args=args,env=env):
                with self.assertRaises(SupervisionError):
                    sup.enroll(exec_args=args,extra_env=env)
                self.assertFalse(sup.service_dir.exists())
        self.enroll(sup)
        self.assertIn("--admin-ui.codex-enabled=false",(sup.service_dir/"run").read_text())

    def test_cli_hyphenated_args(self):
        norm=preprocess_cli_argv(["status","--readiness-cmd","curl","-fsS","http://127.0.0.1:4319/healthz"])
        self.assertIn("--readiness-cmd=curl -fsS http://127.0.0.1:4319/healthz",norm)
        self.assertIn("--arg=--profile",preprocess_cli_argv(["enroll","--arg","--profile"]))

    def test_ordinary_deferred_running_fence_same_target_and_drift(self):
        sup=self.sup();a,b,c=self.three(sup);self.enroll(sup)
        before=self.snapshot(sup)
        sup._proc_reader=lambda _:{"enrolled":True,"state":"running","pid":1001,
            "start_ticks":500,"uid":os.getuid(),"exe":str(sup.generation_binary(a))}
        with mock.patch("scripts.runit_service.subprocess.run",wraps=subprocess.run) as calls:
            for target in (b,c):
                for guard in (None,["false"],["true"]):
                    st=sup.activate(target,busy_check_cmd=guard)
                    self.assertEqual(st["activation_state"],"pending_activation")
            self.assertEqual(sup.rollback(busy_check_cmd=["true"])["activation_state"],"pending_activation")
            self.assertFalse(any(call.args and call.args[0][0]==sup.sv_bin
                                 for call in calls.call_args_list))
        self.assertEqual(self.snapshot(sup),before)
        self.assertFalse(self.sv_log.exists())
        # Not a D-RESTART, actual-A recovery, or direct fresh health closure.

    def test_old_health_predicate_preserved_nonclosure(self):
        sup=self.sup();sup.state_dir.mkdir(parents=True,mode=0o700)
        health=sup.state_dir/"health.url";health.write_text("http://127.0.0.1:12345\n")
        stamp=sup._health_file_stamp()
        self.assertFalse(sup._tunnel_ready(stamp,.05,required=True))
        health.unlink()
        self.assertFalse(sup._tunnel_ready(stamp,.05,required=True))
        self.assertTrue(sup._tunnel_ready(None,.05,required=False))

    def test_missing_ticks_and_stopped_joint_no_false_active(self):
        sup=self.sup();a,b,c=self.three(sup);self.enroll(sup)
        sup._proc_reader=lambda _:{"enrolled":True,"state":"running","pid":1001,
            "start_ticks":None,"uid":os.getuid(),"exe":str(sup.generation_binary(b))}
        self.assertNotEqual(sup.status()["activation_state"],"active")
        sup._proc_reader=lambda _:{"enrolled":True,"state":"stopped","pid":None,"exe":None,"start_ticks":None}
        self.assertEqual(sup.status()["activation_state"],"stopped")

    @unittest.skipUnless(NATIVE and shutil.which("clang"),"native runit and local compiler required")
    def test_readback_real_native_group_and_readiness_exit(self):
        # Real signed ELF fixtures, no real service/config/socket/network.
        # Legacy runner spawns exactly one inert MCP child; both are under
        # the disposable native runsv's supervision.
        sup=self.sup(native=True)
        worker=self.sup("mcp/termux-shell",service=sup.service_name,runner=True,native=True)
        cc=shutil.which("clang")
        source=self.root/"worker.c"
        elf=self.root/"worker-elf"
        source.write_text("#include <unistd.h>\nint main(void){for(;;)pause();}\n")
        subprocess.run([cc,str(source),"-o",str(elf)],check=True,capture_output=True,timeout=20)
        v=self.image(worker,10,"worker",elf.read_bytes())
        self.seed_pair(worker,v)
        child=str(worker.generation_binary(v))
        source=self.root/"runner.c";elf=self.root/"runner-elf"
        source.write_text("#include <unistd.h>\n#include <signal.h>\n#include <sys/wait.h>\n"
            "static volatile sig_atomic_t done=0;static void stop(int sig){(void)sig;done=1;}\n"
            "int main(void){signal(SIGTERM,stop);pid_t p=fork();"
            "if(p==0){execl("+json.dumps(child)+",\"worker\",(char*)0);_exit(111);}"
            "if(p<0)return 111;while(!done)pause();kill(p,SIGTERM);waitpid(p,0,0);return 0;}\n")
        subprocess.run([cc,str(source),"-o",str(elf)],check=True,capture_output=True,timeout=20)
        selected=self.image(sup,10,"runner",elf.read_bytes())
        self.seed_pair(sup,selected)
        self.enroll(sup)
        p=sup.service_dir
        proc=subprocess.Popen([shutil.which("runsv"),str(p)],cwd=self.root,
                               stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        def cleanup():
            if proc.poll() is None:
                subprocess.run([shutil.which("sv"),"-w","5","shutdown",str(p)],
                               capture_output=True,timeout=8)
            proc.wait(timeout=8)
        self.addCleanup(cleanup)
        self.wait(lambda:self.native_status(p).startswith("run:"),"actual native running")
        self.wait(lambda:sup.status(readiness_cmd=["true"])["activation_state"]=="active",
                  "actual signed runner and child active",seconds=12)
        initial=self.snapshot(sup);worker_initial=self.snapshot(worker)
        result=sup.status(readiness_cmd=["true"])
        self.assertEqual(result["activation_state"],"active")
        self.assertTrue(result["running_generation"]["readiness_checked"])
        self.assertTrue(result["running_generation"]["readiness_ok"])
        self.assertEqual(len(result["group"]),1)
        member=result["group"][0]
        self.assertEqual(member["mode"],"legacy")
        self.assertTrue(member["matched"])
        self.assertEqual(member["children"][0]["exe"],child)
        self.assertEqual(member["process"]["uid"],os.getuid())
        self.assertGreater(member["process"]["start_ticks"],0)
        self.assertEqual(worker.status(readiness_cmd=["true"])["running_generation"]["version"],v)
        noop=sup.activate(selected,busy_check_cmd=["false"],readiness_cmd=["true"])
        self.assertEqual(noop["activation_state"],"active")
        self.assertEqual(noop["running_generation"]["pid"],result["running_generation"]["pid"])
        self.assertEqual(self.snapshot(sup),initial)
        self.assertEqual(self.snapshot(worker),worker_initial)
        self.assertFalse(sup.active_marker_path.exists())
        # Actual declared readiness succeeds as a command but the exact
        # prior process/child are stopped before readback. Not active.
        stopped=sup.status(readiness_cmd=[shutil.which("sv"),"-w","5","down",str(p)])
        self.assertNotEqual(stopped["activation_state"],"active")
        self.assertFalse(stopped["running_generation"]["readiness_ok"])
        self.wait(lambda:self.native_status(p).startswith("down:"),"stopped service")
        final=sup.status()
        self.assertEqual(final["activation_state"],"stopped")
        self.assertIsNone(final["running_generation"]["pid"])
        self.assertEqual(self.snapshot(sup),initial)
        self.assertEqual(self.snapshot(worker),worker_initial)
        print("actual signed ELF native runner/child healthy noop, successful readiness exits prior process, stopped/logger verified",flush=True)

    def test_readback_group_identity_negative_controls(self):
        # Exact synthetic identity records test loss/replacement, without
        # claiming real running state. The separate native ELF fixture
        # exercises real proc identity and readiness.
        sup=self.sup();a,b,c=self.three(sup);self.enroll(sup)
        worker=self.sup("mcp/termux-shell",service=sup.service_name,runner=True)
        w=worker.selected_generation()["version"]
        def observation(pid,path):
            return {"pid":pid,"start_ticks":1000+pid,"uid":os.getuid(),
                    "exe":str(path),"image":rs.identity(path.stat())}
        runner=observation(101,sup.generation_binary(b))
        child=observation(102,worker.generation_binary(w))
        def state(**overrides):
            return {"enrolled":True,"state":"running",**runner,"children":[child],**overrides}
        for name,kwargs in (("missing-ticks",{"start_ticks":None}),
                            ("wrong-uid",{"uid":os.getuid()+1}),
                            ("missing-image",{"image":None}),
                            ("deleted",{"exe":runner["exe"]+" (deleted)"}),
                            ("drift",{"exe":str(sup.generation_binary(a))}),
                            ("missing-child",{"children":[]}),
                            ("extra-child",{"children":[child,dict(child,pid=103)]}),
                            ("wrong-child-uid",{"children":[dict(child,uid=os.getuid()+1)]})):
            with self.subTest(name=name):
                sup._proc_reader=lambda _,k=kwargs:state(**k)
                self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"],"active")
        sup._proc_reader=lambda _:state()
        self.assertEqual(sup.status(readiness_cmd=["true"])["activation_state"],"active")
        self.assertEqual(sup.status(readiness_cmd=["false"])["activation_state"],"error")
        reads=iter([state(),state(pid=201,start_ticks=1201)])
        sup._proc_reader=lambda _:next(reads)
        self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"],"active")
        with rs.stable_lock(sup.comp_root/".activation.lock"):
            with self.assertRaises(SupervisionError):
                sup.status()
        sup._proc_reader=lambda _:state()
        worker.comp_root.joinpath(".selection-intent.json").write_text("pending")
        with self.assertRaises(SupervisionError):
            sup.status()
        self.assertTrue(worker.comp_root.joinpath(".selection-intent.json").exists())
        self.assertFalse(sup.active_marker_path.exists())
        self.assertFalse(self.sv_log.exists())

    def test_readback_required_companion_absence_and_drift(self):
        sup=self.sup();a,b,c=self.three(sup)
        worker=self.sup("mcp/termux-shell",service="termux-shell-mcp")
        v=self.image(worker,10,"worker");self.seed_pair(worker,v)
        self.enroll(worker)
        config=self.home/".config/codex/tunnels/termux-shell.yaml"
        config.parent.mkdir(parents=True,mode=0o700)
        sock=self.home/".local/state/codex/services/termux-shell-mcp/mcp.sock"
        config.write_text('mcp:\n  server_urls:\n    - channel: main\n      unix_socket: "'+str(sock)+'"\n')
        self.cli(sup,"enroll","--arg","run","--arg","--config","--arg",str(config))
        def obs(pid,path):
            return {"enrolled":True,"state":"running","pid":pid,"start_ticks":pid+1000,
                    "uid":os.getuid(),"exe":str(path),"image":rs.identity(path.stat())}
        def reader(path):
            return obs(101,sup.generation_binary(b)) if path==sup.service_dir else obs(102,worker.generation_binary(v))
        sup._proc_reader=reader
        good=sup.status(readiness_cmd=["true"])
        self.assertEqual(good["activation_state"],"active")
        self.assertEqual(len(good["group"]),2)
        self.assertEqual(good["required_services"],sorted([worker.service_name,sup.service_name]))
        original=config.read_text()
        changed=original+"  max_concurrent_requests: 10\n"
        command=[sys.executable,"-c","from pathlib import Path;Path("+repr(str(config))+").write_text("+repr(changed)+")"]
        result=sup.status(readiness_cmd=command)
        self.assertNotEqual(result["activation_state"],"active")
        self.assertFalse(result["running_generation"]["readiness_ok"])
        config.write_text(original)
        for ambiguous in (original+"mcp: {}\n",original.replace("mcp:","mcp: &anchor",1),
                          original.replace("server_urls:","commands:",1)):
            config.write_text(ambiguous)
            with self.assertRaises(SupervisionError):
                sup.status(readiness_cmd=["true"])
        config.write_text(original)
        def drift(path):
            info=reader(path)
            if path==worker.service_dir:info["start_ticks"]=None
            return info
        sup._proc_reader=drift
        self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"],"active")
        worker.service_dir.rename(worker.service_dir.with_name(".codex-offline-"+worker.service_name))
        self.assertNotEqual(sup.status(readiness_cmd=["true"])["activation_state"],"active")
        worker.service_dir.with_name(".codex-offline-"+worker.service_name).rename(self.root/"removed-worker")
        with self.assertRaises(SupervisionError):
            sup.status(readiness_cmd=["true"])
        self.assertFalse(sup.active_marker_path.exists())

    def _fault_driver(self):
        """Actual production CLI, test-only injection at durable operation."""
        path=self.root/"fault-driver.py"
        path.write_text(f"""import os,sys,runpy
sys.path.insert(0,{str(HELPER.parent.parent)!r})
from scripts import runit_service as m
fault=os.environ['S13_TEST_FAULT']
write=m.atomic_write_private
pointer=m.ServiceSupervisor._write_pointer
clear=m.Path.unlink
sync=m.fsync_dir
def fs(path):
 if fault.startswith('sync-') and (path/'.selection-intent.json').is_file():
  phase=fault.removeprefix('sync-')
  record=m.json.loads((path/'.selection-intent.json').read_text())
  def link(name):
   p=path/name
   return p.readlink().name if p.is_symlink() else None
  def version(pair,name):
   a=pair[name]
   return a['version'] if a else None
  b,a=record['before'],record['after']
  states={{'intent':(version(b,'current'),version(b,'previous')),
          'previous':(version(b,'current'),version(a,'previous')),
          'current':(version(a,'current'),version(a,'previous'))}}
  if (link('current'),link('previous'))==states[phase]:
   raise OSError('fixture fsync failure '+phase)
 return sync(path)
def w(path,body,*a,**k):
 if path.name=='.selection-intent.json' and fault=='before-intent':os._exit(37)
 out=write(path,body,*a,**k)
 if path.name=='.selection-intent.json' and fault=='after-intent':os._exit(37)
 return out
def p(self,name,entry,verify):
 if fault=='before-current' and name=='current':os._exit(37)
 out=pointer(self,name,entry,verify)
 if fault=='after-'+name:os._exit(37)
 if fault=='contender' and name=='previous':
  import subprocess,shutil
  hidden=self.service_dir.with_name('.codex-offline-'+self.service_name)
  r=subprocess.run([shutil.which('runsv'),str(hidden)],capture_output=True,timeout=5)
  assert r.returncode==111,(r.returncode,r.stderr)
 return out
def u(self,*a,**k):
 if self.name=='.selection-intent.json' and fault=='before-clear':os._exit(37)
 out=clear(self,*a,**k)
 if self.name=='.selection-intent.json' and fault=='after-clear':os._exit(37)
 return out
m.atomic_write_private=w
m.fsync_dir=fs
m.ServiceSupervisor._write_pointer=p
m.Path.unlink=u
raise SystemExit(m.main(sys.argv[1:]))
""")
        return path

    def test_pair_all_durable_crash_boundaries(self):
        sup=self.sup();a,b,c=self.three(sup);driver=self._fault_driver()
        intent=sup.comp_root/".selection-intent.json"
        for fault in ("before-intent","after-intent","after-previous","before-current",
                      "after-current","before-clear","after-clear"):
            with self.subTest(fault=fault):
                self.seed_pair(sup,b,a)
                self.cli(sup,"select-offline",c,expected=37,script=driver,
                         env={**os.environ,"S13_TEST_FAULT":fault})
                # Status never repairs intent or starts a native process.
                before=self.snapshot(sup)
                if intent.exists():self.cli(sup,"status",expected=1)
                self.assertEqual(self.snapshot(sup),before)
                self.cli(sup,"select-offline","--previous")
                expected=(b,c) if fault in ("after-current","before-clear","after-clear") else (a,b)
                self.assertEqual(self.pair(sup),tuple("generations/"+v for v in expected))
                self.assertFalse(intent.exists())
                self.assertEqual(rs.read_floor(self.home,sup.binary_name)[1],12)
        self.assertFalse(sup.service_dir.exists())
        self.assertFalse(self.sv_log.exists())

    def test_pair_sync_failure_and_recovery(self):
        sup=self.sup();a,b,c=self.three(sup)
        driver=self._fault_driver()
        for fault in ("sync-intent","sync-previous","sync-current"):
            with self.subTest(fault=fault):
                self.seed_pair(sup,b,a)
                self.cli(sup,"select-offline",c,expected=1,script=driver,
                         env={**os.environ,"S13_TEST_FAULT":fault})
                self.assertTrue((sup.comp_root/".selection-intent.json").exists())
                before=self.snapshot(sup)
                self.cli(sup,"status",expected=1)
                self.assertEqual(self.snapshot(sup),before)
                self.cli(sup,"select-offline","--previous")
                expected=(b,c) if fault=="sync-current" else (a,b)
                self.assertEqual(self.pair(sup),tuple("generations/"+v for v in expected))
                self.assertFalse((sup.comp_root/".selection-intent.json").exists())
                self.assertEqual(rs.read_floor(self.home,sup.binary_name)[1],12)

    def test_corrupt_foreign_unexpected_intent_preserves_evidence(self):
        sup=self.sup();a,b,c=self.three(sup);driver=self._fault_driver()
        intent=sup.comp_root/".selection-intent.json"
        self.cli(sup,"select-offline",c,expected=37,script=driver,
                 env={**os.environ,"S13_TEST_FAULT":"after-intent"})
        original=intent.read_bytes()
        for value in (b"{",json.dumps({**json.loads(original),"root":"/foreign"}).encode(),
                      original):
            intent.write_bytes(value)
            if value==original:self.seed_pair(sup,a,c)
            before=self.snapshot(sup)
            self.cli(sup,"select-offline","--previous",expected=1)
            self.cli(sup,"status",expected=1)
            self.assertEqual(self.snapshot(sup),before)

    def test_v11_unregistered_origin_registration_and_root_change(self):
        sup=self.sup();a,b,c=self.three(sup)
        # Produce a genuine registration under the CLI first, then exclude
        # it in a fixture-owned unregistered domain; no native watcher.
        self.enroll(sup)
        p=sup.service_dir;parked=self.root/"parked-registration"
        p.rename(parked);rs.fsync_dir(p.parent)
        driver=self._fault_driver()
        self.cli(sup,"select-offline",c,expected=37,script=driver,
                 env={**os.environ,"S13_TEST_FAULT":"before-current"})
        intent=sup.comp_root/".selection-intent.json"
        original=intent.read_bytes()
        record=json.loads(original)
        self.assertEqual(record["domain"]["mode"],"unregistered")
        before=self.snapshot(sup)
        parked.rename(p);rs.fsync_dir(p.parent)
        try:
            self.cli(sup,"select-offline","--previous",expected=1)
            self.assertEqual(self.snapshot(sup),before)
        finally:p.rename(parked);rs.fsync_dir(p.parent)
        # Replace a related root lock by a new inode, with original exact
        # lock retained; even valid current group may not downgrade origin.
        worker=self.sup("mcp/termux-shell",service="termux-shell-mcp")
        lock=worker.comp_root/".activation.lock"
        old=lock.with_name(".old-lock-fixture")
        lock.rename(old);lock.touch(mode=0o600)
        try:
            self.cli(sup,"select-offline","--previous",expected=1)
            self.assertEqual(self.snapshot(sup),before)
        finally:lock.unlink();old.rename(lock)
        legacy=dict(record);del legacy["domain"]
        intent.write_text(json.dumps(legacy))
        prior=self.snapshot(sup)
        self.cli(sup,"select-offline","--previous",expected=1)
        self.assertEqual(self.snapshot(sup),prior)
        intent.write_bytes(original)
        self.cli(sup,"select-offline","--previous")
        self.assertEqual(self.pair(sup),("generations/"+a,"generations/"+b))
        self.assertFalse(intent.exists())

    @staticmethod
    def wait(pred,label,seconds=15):
        until=time.monotonic()+seconds
        while time.monotonic()<until:
            try:
                if pred():return
            except (FileNotFoundError,OSError):pass
            time.sleep(.04)
        raise AssertionError(label)

    def native_status(self,path):
        return subprocess.run([shutil.which("sv"),"status",str(path)],capture_output=True,
                              text=True,timeout=3).stdout.strip()

    def cleanup_native(self,proc,path,hidden):
        if proc.poll() is None:proc.terminate()
        proc.wait(timeout=6)
        current=path if path.exists() else hidden
        subprocess.run([shutil.which("sv"),"-w","3","shutdown",str(current)],
                       capture_output=True,timeout=6)
        lp=current/"supervise/lock"
        if lp.is_file():
            def free():
                try:
                    with rs.stable_lock(lp):return True
                except SupervisionError:return False
            self.wait(free,"owned native receiver did not exit",7)

    def initialize_stopped_native(self,path):
        # Actual disposable receiver establishes native layout and exits;
        # never a simulated native lock or visible watched registration.
        native=subprocess.Popen([shutil.which("runsv"),str(path)],cwd=self.root,
                                stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        try:
            self.wait(lambda:self.native_status(path).startswith("down:"),"isolated native down")
            x=subprocess.run([shutil.which("sv"),"-w","5","shutdown",str(path)],
                             capture_output=True,timeout=8)
            self.assertEqual(x.returncode,0,x.stderr)
            native.wait(timeout=8)
        finally:
            if native.poll() is None:
                subprocess.run([shutil.which("sv"),"-w","5","shutdown",str(path)],
                               capture_output=True,timeout=8)
                native.wait(timeout=8)

    @unittest.skipUnless(NATIVE,"native runit required for actual isolated fixture")
    def test_actual_native_offline_pair_old_fd_and_reentry(self):
        sup=self.sup(native=True);a,b,c=self.three(sup);self.enroll(sup)
        p=sup.service_dir;hidden=p.with_name(".codex-offline-"+p.name)
        marker=p/"down";marker.write_bytes(b"operator-down\n")
        with marker.open("rb") as f:os.fsync(f.fileno())
        rs.fsync_dir(p);rs.fsync_dir(p.parent)
        other=self.sup("mcp/termux-codex",service="termux-codex-mcp")
        other_version=self.image(other,10,"other-worker");self.seed_pair(other,other_version)
        self.enroll(other)
        (other.service_dir/"down").write_bytes(b"operator-down-other\n")
        parked_other=self.root/"parked-other-registration"
        other.service_dir.rename(parked_other)
        self.initialize_stopped_native(parked_other)
        rs.fsync_dir(p.parent)
        proc=subprocess.Popen([shutil.which("runsvdir"),str(p.parent)],cwd=self.root,
                               stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        self.addCleanup(self.cleanup_native,proc,p,hidden)
        self.wait(lambda:self.native_status(p).startswith("down:"),"native watched down")
        lock=p/"supervise/lock";fd=os.open(lock,os.O_RDWR|os.O_NOFOLLOW)
        old=os.open(p/"supervise/control",os.O_WRONLY|os.O_NONBLOCK)
        try:
            lock_id=(os.fstat(fd).st_dev,os.fstat(fd).st_ino);dir_id=p.stat().st_ino
            mark_id=marker.stat().st_ino
            before=self.snapshot(sup)
            self.cli(sup,"select-offline",c,expected=1)
            st=self.cli(sup,"activate",c,"--busy-check-cmd","true")
            self.assertNotEqual(st["activation_state"],"active")
            self.assertEqual(self.snapshot(sup),before)
            # Fixture controls the entire disposable native registration domain.
            p.rename(hidden);rs.fsync_dir(p.parent)
            def exclusive():
                try:fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB);return True
                except BlockingIOError:return False
            self.wait(exclusive,"native unwatch and exact receiver exit",18)
            self.assertEqual(rs.identity((hidden/"supervise/lock").stat()),lock_id)
            self.assertEqual(hidden.stat().st_ino,dir_id)
            self.cli(sup,"select-offline",c,expected=1)  # actual native lock busy
            self.assertEqual(self.snapshot(sup),before)
            fcntl.flock(fd,fcntl.LOCK_UN)
            driver=self._fault_driver()
            # Actual helper crash at literal original B/A -> B/B boundary.
            self.cli(sup,"select-offline",c,expected=37,script=driver,
                     env={**os.environ,"S13_TEST_FAULT":"before-current"})
            self.assertEqual(self.pair(sup),("generations/"+b,"generations/"+b))
            intent=sup.comp_root/".selection-intent.json"
            self.assertTrue(intent.is_file())
            record=json.loads(intent.read_text())
            self.assertEqual(record["domain"]["mode"],"offline")
            self.assertIn(sup.service_name,record["domain"]["services"])
            before=self.snapshot(sup)
            # V11 exact counterexample: actual original hidden directory
            # disappears while the old FIFO FD and native lock inode survive.
            moved=self.root/"unavailable-original-registration"
            hidden.rename(moved);rs.fsync_dir(hidden.parent)
            try:
                self.cli(sup,"status",expected=1)
                self.cli(sup,"select-offline","--previous",expected=1)
                self.assertEqual(self.snapshot(sup),before)
                self.assertEqual(rs.identity((moved/"supervise/lock").stat()),lock_id)
                self.assertEqual(moved.stat().st_ino,dir_id)
                self.assertFalse(p.exists())
                print("V11 missing original hidden registration: B/B and intent preserved; old FD still open",flush=True)
                # Replacement with actual fresh native layout, identical
                # generated bytes and a down marker, not original inode.
                replacement=self.root/"replacement-registration"
                shutil.copytree(moved,replacement,ignore=shutil.ignore_patterns("supervise"))
                self.initialize_stopped_native(replacement)
                replacement.rename(hidden);rs.fsync_dir(hidden.parent)
                try:
                    self.cli(sup,"select-offline","--previous",expected=1)
                    self.assertEqual(self.snapshot(sup),before)
                    self.assertNotEqual(hidden.stat().st_ino,dir_id)
                finally:hidden.rename(replacement);rs.fsync_dir(hidden.parent)
            finally:
                moved.rename(hidden);rs.fsync_dir(hidden.parent)
            # Change the actual finite group while preserving the exact
            # original directory/lock. It may not be inferred as the origin.
            extra=other.service_dir.with_name(".codex-offline-"+other.service_name)
            parked_other.rename(extra);rs.fsync_dir(extra.parent)
            try:
                self.assertIn("originating selection domain differs",
                              self.cli(sup,"select-offline","--previous",expected=1))
                self.assertEqual(self.snapshot(sup),before)
                print("V11 changed complete hidden native group refused; original intent retained",flush=True)
            finally:extra.rename(parked_other);rs.fsync_dir(extra.parent)
            # Same exact original hidden domain persists, old writer still exists.
            time.sleep(5.2)
            self.assertTrue(exclusive());fcntl.flock(fd,fcntl.LOCK_UN)
            self.assertFalse(p.exists())
            # --previous must recover exact B/A before target resolution.
            self.cli(sup,"select-offline","--previous")
            self.assertEqual(self.pair(sup),("generations/"+a,"generations/"+b))
            self.cli(sup,"select-offline",b)
            self.cli(sup,"select-offline",c,script=driver,
                     env={**os.environ,"S13_TEST_FAULT":"contender"})
            self.assertEqual(self.pair(sup),("generations/"+c,"generations/"+b))
            self.cli(sup,"select-offline","--previous")
            self.assertEqual(self.pair(sup),("generations/"+b,"generations/"+c))
            self.cli(sup,"enroll","--arg","run",expected=1)
            # Alternate watched alias is forbidden while hidden.
            alias=p.parent/"alternate"
            alias.symlink_to(hidden)
            try:self.cli(sup,"select-offline",a,expected=1)
            finally:alias.unlink()
            self.assertFalse(p.exists())
            self.assertEqual((hidden/"down").stat().st_ino,mark_id)
            self.assertEqual((hidden/"down").read_bytes(),b"operator-down\n")
            self.assertEqual(rs.read_floor(self.home,sup.binary_name)[1],12)
            # Only the fixture's external owner re-registers after closing
            # its known old handle; the product never does.
            os.close(old);old=None
            self.assertTrue(exclusive())
            hidden.rename(p);rs.fsync_dir(p.parent)
            fcntl.flock(fd,fcntl.LOCK_UN)
            self.wait(lambda:self.native_status(p).startswith("down:"),"controlled reentry",18)
            self.assertEqual(p.stat().st_ino,dir_id)
            self.assertEqual((p/"down").stat().st_ino,mark_id)
            print("actual native offline B/A crash, --previous A, normal C/B, held native lock, contender111, old FD and hidden no-start/reentry verified",flush=True)
        finally:
            if old is not None:os.close(old)
            os.close(fd)

    def test_proc_child_failure_controls_retained(self):
        with mock.patch("scripts.runit_service.Path.iterdir",side_effect=OSError("proc unavailable")):
            self.assertEqual(rs.proc_child_exes(os.getpid(),1),[])
        with mock.patch("scripts.runit_service.proc_start_ticks",return_value=999999999):
            self.assertEqual(rs.proc_child_exes(os.getpid(),1),[])


if __name__ == "__main__":
    unittest.main()
