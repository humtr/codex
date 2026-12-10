#!/usr/bin/env python3
"""Unit tests for fail-closed Companion Component release publication guards."""
import importlib.util
import errno
import hashlib
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock
import zipfile


def _load(name: str):
    path = Path(__file__).resolve().with_name(f"{name}.py")
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(mod)
    return mod


pub_mod = _load("publish_companion_release")
rs_mod = _load("release_sign")


class FakeProc:
    def __init__(self, rc: int = 0, stdout: str = "", stderr: str = ""):
        self.returncode = rc
        self.stdout = stdout
        self.stderr = stderr


class CompanionReleasePublishTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="stage2-pub-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.priv = self.root / "priv.pem"
        self.pub = self.root / "pub.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(self.priv)], check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(self.priv), "-pubout", "-out", str(self.pub)], check=True, capture_output=True)
        for component in ("termux-codex-mcp", "termux-chatgpt-mcp"):
            name = component + "-aarch64-linux-android.tar.gz"
            archive = self.dist / name
            archive.write_bytes(b"tarball-bytes")
            (self.dist / (name + ".sha256")).write_text(f"{rs_mod.sha256_file(archive)}  {name}\n")
        self.sha_old = "a" * 40
        self.sha_new = "b" * 40

    def test_exact_canonical_subject_and_singleton_archive(self):
        target = "termux-shell-mcp"
        archive = target + "-aarch64-linux-android.tar.gz"
        for tag, component, archives in (
                ("foreign", target, [archive]),
                (target, target, ["termux-codex-mcp-aarch64-linux-android.tar.gz"]),
                (target, target, [archive, archive]),
                ("foreign", "foreign", ["foreign-aarch64-linux-android.tar.gz"])):
            with self.subTest(tag=tag, archives=archives), self.assertRaises(pub_mod.CompanionPublicationError):
                pub_mod.CompanionPublisher(
                    repo="owner/repo", tag=tag, component=component,
                    source_sha=self.sha_new, dist=self.dist, tarballs=archives,
                    title="Singleton", notes="Notes", sequence=80,
                    signing_key=self.priv, public_key=self.pub,
                )

    def test_cross_component_tag_clobber_and_sequence_regression_fail_closed(self):
        # Create an existing signed SHA256SUMS belonging to another component
        prev_dir = self.root / "prev-other"
        prev_dir.mkdir()
        (prev_dir / "termux-codex-mcp-aarch64-linux-android.tar.gz").write_bytes(b"other")
        (prev_dir / "termux-codex-mcp-aarch64-linux-android.tar.gz.sha256").write_text(f"{rs_mod.sha256_file(prev_dir / 'termux-codex-mcp-aarch64-linux-android.tar.gz')}  termux-codex-mcp-aarch64-linux-android.tar.gz\n")
        rs_mod.sign_release(
            component="termux-chatgpt-mcp",
            sequence=5,
            commit=self.sha_old,
            dist=prev_dir,
            files=["termux-codex-mcp-aarch64-linux-android.tar.gz"],
            private_key=self.priv,
        )

        def existing():
            return {"id": 1, "tag_name": "termux-codex-mcp", "assets": [
                {"name": f.name, "id": i+1, "size": f.stat().st_size,
                 "digest": "sha256:" + rs_mod.sha256_file(f)}
                for i, f in enumerate(sorted(prev_dir.iterdir()))]}
        ref = (self.sha_old, "commit", self.sha_old)
        def fake_gh(argv):
            if argv[:2] == ["gh", "api"]:
                if "git/ref/tags/" in argv[2]:
                    return FakeProc(0, json.dumps({"object": {"type": "commit", "sha": self.sha_old}}))
                return FakeProc(0, json.dumps(existing()))
            if argv[:3] == ["gh", "release", "download"]:
                d = Path(argv[argv.index("--dir") + 1])
                pat = argv[argv.index("--pattern") + 1]
                (d / pat).write_bytes((prev_dir / pat).read_bytes())
                return FakeProc(0)
            return FakeProc(0)

        p = pub_mod.CompanionPublisher(
            repo="owner/repo",
            tag="termux-codex-mcp",
            component="termux-codex-mcp",
            source_sha=self.sha_new,
            dist=self.dist,
            tarballs=["termux-codex-mcp-aarch64-linux-android.tar.gz"],
            title="Test",
            notes="Notes",
            sequence=6,
            signing_key=self.priv,
            public_key=self.pub,
            runner=fake_gh,
        )
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "cross-component tag clobber"):
            p.enforce_existing_release_guards(existing(), ref)

        rs_mod.sign_release(component="termux-codex-mcp", sequence=5,
                            commit=self.sha_old, dist=prev_dir,
                            files=["termux-codex-mcp-aarch64-linux-android.tar.gz"],
                            private_key=self.priv)

        # Same component with non-increasing sequence must also fail closed
        p2 = pub_mod.CompanionPublisher(
            repo="owner/repo",
            tag="termux-codex-mcp",
            component="termux-codex-mcp",
            source_sha=self.sha_new,
            dist=self.dist,
            tarballs=["termux-codex-mcp-aarch64-linux-android.tar.gz"],
            title="Test",
            notes="Notes",
            sequence=5,
            signing_key=self.priv,
            public_key=self.pub,
            runner=fake_gh,
        )
        missing = existing()
        missing["assets"] = [a for a in missing["assets"] if a["name"] != "SHA256SUMS.sig"]
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "asset set differs"):
            p2.enforce_existing_release_guards(missing, ref)
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "must exceed existing published sequence 5"):
            p2.enforce_existing_release_guards(existing(), ref)

        (prev_dir / "SHA256SUMS").write_bytes((prev_dir / "SHA256SUMS").read_bytes().replace(b"sequence=5", b"sequence=1"))
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "invalid"):
            p2.enforce_existing_release_guards(existing(), ref)

    def test_existing_release_moves_lightweight_tag_and_verifies_readback(self):
        prev_dir = self.root / "prev-same"
        prev_dir.mkdir()
        (prev_dir / "termux-chatgpt-mcp-aarch64-linux-android.tar.gz").write_bytes(b"old")
        (prev_dir / "termux-chatgpt-mcp-aarch64-linux-android.tar.gz.sha256").write_text(f"{rs_mod.sha256_file(prev_dir / 'termux-chatgpt-mcp-aarch64-linux-android.tar.gz')}  termux-chatgpt-mcp-aarch64-linux-android.tar.gz\n")
        rs_mod.sign_release(
            component="termux-chatgpt-mcp",
            sequence=2,
            commit=self.sha_old,
            dist=prev_dir,
            files=["termux-chatgpt-mcp-aarch64-linux-android.tar.gz"],
            private_key=self.priv,
        )
        tag_sha = {"sha": self.sha_old}
        uploaded = {}
        fault = None
        alternate = {}

        def fake_gh(argv):
            if argv[:2] == ["gh", "api"] and "releases/tags/" in argv[2]:
                assets = uploaded or {f.name: f.read_bytes() for f in prev_dir.iterdir()}
                return FakeProc(0, json.dumps({"id": 123, "tag_name": "termux-chatgpt-mcp", "assets": [
                    {"name": n, "id": i+1, "size": len(b), "digest": "sha256:" + hashlib.sha256(b).hexdigest()}
                    for i, (n,b) in enumerate(sorted(assets.items()))]}))
            if argv[:2] == ["gh", "api"] and "git/ref/tags/" in argv[2]:
                return FakeProc(0, json.dumps({"object": {"type": "commit", "sha": tag_sha["sha"]}}))
            if argv[:4] == ["gh", "api", "-X", "PATCH"]:
                tag_sha["sha"] = self.sha_new
                return FakeProc(0, "{}")
            if argv[:3] == ["gh", "release", "upload"]:
                for tok in argv[4:]:
                    if tok.startswith("--"):
                        break
                    p = Path(tok)
                    uploaded[p.name] = p.read_bytes()
                return FakeProc(0)
            if argv[:3] == ["gh", "release", "download"]:
                pat = argv[argv.index("--pattern") + 1]
                d = Path(argv[argv.index("--dir") + 1])
                if uploaded:
                    # Inject faults only into post-upload readback, not the
                    # existing-release manifest used by the sequence guard.
                    data = uploaded[pat]
                    if d.name.startswith("stage2-readback-"):
                        data = alternate.get(pat, data) + (b"bad" if fault == pat else b"")
                    (d / pat).write_bytes(data)
                else:
                    (d / pat).write_bytes((prev_dir / pat).read_bytes())
                return FakeProc(0)
            return FakeProc(0)

        p = pub_mod.CompanionPublisher(
            repo="owner/repo",
            tag="termux-chatgpt-mcp",
            component="termux-chatgpt-mcp",
            source_sha=self.sha_new,
            dist=self.dist,
            tarballs=["termux-chatgpt-mcp-aarch64-linux-android.tar.gz"],
            title="Test",
            notes="Notes",
            sequence=3,
            signing_key=self.priv,
            public_key=self.pub,
            runner=fake_gh,
        )
        checksum = self.dist / "termux-chatgpt-mcp-aarch64-linux-android.tar.gz.sha256"
        valid = checksum.read_bytes()
        checksum.write_bytes(b"bad")
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "checksum mismatch"):
            p.publish()
        checksum.write_bytes(valid)
        p.publish()
        self.assertEqual(tag_sha["sha"], self.sha_new)
        self.assertIn("SHA256SUMS.sig", uploaded)
        p.sequence = 4
        fault = "termux-chatgpt-mcp-aarch64-linux-android.tar.gz.sha256"
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "readback asset bytes differ"):
            p.publish()
        fault = None
        p.sequence = 5
        alt = self.root / "alternate"
        alt.mkdir()
        (alt / "termux-chatgpt-mcp-aarch64-linux-android.tar.gz").write_bytes(b"different valid archive")
        rs_mod.sign_release(component=p.component, sequence=6, commit=self.sha_old,
                            dist=alt, files=[p.tarballs[0]], private_key=self.priv)
        alternate.update({name: (alt / name).read_bytes()
                          for name in (p.tarballs[0], "SHA256SUMS", "SHA256SUMS.sig")})
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "readback identity mismatch"):
            p.publish()

    def test_ordinary_canonical_all_publication_subjects(self):
        for component in ("chatgpt-provider", "codex-ext", "tunnel-client",
                          "termux-shell-mcp", "termux-codex-mcp", "termux-chatgpt-mcp"):
            archives = [component + "-aarch64-linux-android.tar.gz"]
            dist = self.root / ("new-" + component)
            prior = self.root / ("old-" + component)
            for directory in (dist, prior):
                directory.mkdir()
                for name in archives:
                    path = directory / name
                    path.write_bytes((directory.name + name).encode())
                    (directory / (name + ".sha256")).write_text(f"{rs_mod.sha256_file(path)}  {name}\n")
            rs_mod.sign_release(component=component, sequence=7, commit=self.sha_old,
                                dist=prior, files=archives, private_key=self.priv)
            predecessor = {p.name: p.read_bytes() for p in prior.iterdir()}
            faults = ("archive", "sidecar", "extra", "missing-signature", "ignored-patch", "fresh")
            for fault in (*faults, "wrong-ref", "missing", "stale", "asset-drift", "ref-drift",
                          "partial-upload", "readback-drift", None):
                with self.subTest(component=component, fault=fault):
                    assets = dict(predecessor)
                    if fault == "missing":
                        del assets[archives[-1]]
                    elif fault == "archive":
                        assets[archives[-1]] += b"wrong"
                    elif fault == "sidecar":
                        assets[archives[-1] + ".sha256"] = b"wrong"
                    elif fault == "extra":
                        assets["unexpected"] = b"extra"
                    elif fault == "missing-signature":
                        del assets["SHA256SUMS.sig"]
                    before = dict(assets)
                    ref = None if fault == "fresh" else self.sha_new if fault == "wrong-ref" else self.sha_old
                    if fault == "fresh":
                        assets.clear()
                    calls, reads, ref_reads, mutations = [], 0, 0, []
                    def fake(argv):
                        nonlocal ref, reads, ref_reads
                        calls.append(argv)
                        if argv[1:3] == ["api", "-X"]:
                            mutations.append("patch")
                            if fault != "ignored-patch":
                                ref = self.sha_new
                            return FakeProc(0, "{}")
                        if argv[1] == "api":
                            if "git/ref/tags/" in argv[2]:
                                ref_reads += 1
                                if fault == "ref-drift" and ref_reads == 2:
                                    ref = "c"*40
                                if ref is None:
                                    return FakeProc(1, stderr="HTTP 404")
                                return FakeProc(0, json.dumps({"object": {"type": "commit", "sha": ref}}))
                            if "releases/tags/" in argv[2]:
                                reads += 1
                                if fault == "fresh" and not assets:
                                    return FakeProc(1, stderr="HTTP 404")
                                ident = (1 if fault == "asset-drift" and reads == 2 else 0)
                                return FakeProc(0, json.dumps({"id": 123, "tag_name": component,
                                    "assets": [{"name": n, "id": i+100+ident, "size": len(b),
                                    "digest": "sha256:"+hashlib.sha256(b).hexdigest()}
                                    for i,(n,b) in enumerate(sorted(assets.items()))]}))
                            raise AssertionError(argv)
                        if argv[1:3] == ["release", "download"]:
                            name = argv[argv.index("--pattern")+1]
                            dest = Path(argv[argv.index("--dir")+1])
                            value = assets[name]
                            if fault == "readback-drift" and dest.name.startswith("stage2-readback-") and name == archives[0]:
                                value += b"wrong"
                            (dest / name).write_bytes(value)
                            return FakeProc()
                        if argv[1:3] in (["release", "upload"], ["release", "create"]):
                            mutations.append(argv[2])
                            if argv[2] == "create":
                                ref = self.sha_new
                            for path in argv[4:]:
                                if path.startswith("--"):
                                    break
                                f = Path(path)
                                assets[f.name] = f.read_bytes()
                                if fault == "partial-upload":
                                    return FakeProc(1, stderr="partial upload")
                            return FakeProc()
                        if argv[1:3] == ["release", "edit"]:
                            mutations.append("edit")
                            return FakeProc()
                        raise AssertionError(argv)
                    publisher = pub_mod.CompanionPublisher(repo="humtr/codex", tag=component,
                        component=component, source_sha=self.sha_new, dist=dist, tarballs=archives,
                        title="fixture", notes="fixture", sequence=7 if fault=="stale" else 8,
                        signing_key=self.priv, public_key=self.pub, runner=fake)
                    if fault in (None, "fresh"):
                        publisher.publish()
                        self.assertEqual(ref, self.sha_new)
                        self.assertEqual(rs_mod.parse_sums(assets["SHA256SUMS"])["sequence"],8)
                        expected_mutations = ["create"] if fault == "fresh" else ["patch","upload","edit"]
                        self.assertEqual(mutations, expected_mutations)
                        # Ordinary sequence cannot repeat.
                        before = dict(assets)
                        with self.assertRaises((pub_mod.CompanionPublicationError, pub_mod.release_sign.SigningError)):
                            publisher.publish()
                        self.assertEqual(assets, before)
                        self.assertEqual(mutations, expected_mutations)
                    else:
                        with self.assertRaises((pub_mod.CompanionPublicationError, pub_mod.release_sign.SigningError)):
                            publisher.publish()
                        if fault not in ("ignored-patch","partial-upload","readback-drift"):
                            self.assertEqual(mutations, [])
                            self.assertEqual(assets, before)
                        elif fault == "ignored-patch":
                            self.assertEqual(mutations, ["patch"])


class ProviderStageTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="provider-stage-test-")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.store = self.root / "store"
        self.store.mkdir()
        self.dist = self.root / "dist"
        self.dist.mkdir()
        self.write_package(b"provider archive fixture")
        self.stage_priv, self.stage_pub = self.key("stage")
        self.prod_priv, self.prod_pub = self.key("production")
        self.kw = dict(source_sha="a" * 40, sequence=169, public_key=self.stage_pub, production_key=self.prod_pub)

    def key(self, label):
        priv, pub = self.root / f"{label}.pem", self.root / f"{label}-pub.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)], check=True,
                       capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)], check=True,
                       capture_output=True)
        return priv, pub

    def write_package(self, body):
        archive = self.dist / pub_mod.PROVIDER_ARCHIVE
        archive.write_bytes(body)
        (self.dist / f"{archive.name}.sha256").write_text(f"{rs_mod.sha256_file(archive)}  {archive.name}\n")

    def stage(self):
        return pub_mod.stage_provider(self.dist, self.store, signing_key=self.stage_priv, **self.kw)

    def test_stage_and_verified_readback_are_distinct_from_canonical(self):
        output = self.stage()
        identity = pub_mod.verify_provider_stage(output, **self.kw)
        self.assertEqual(identity["component"], "chatgpt-provider-staging")
        self.assertEqual((identity["commit"], identity["sequence"]), (self.kw["source_sha"], 169))
        self.assertEqual(tuple(self.store.iterdir()), (output,))
        with zipfile.ZipFile(output) as zf:
            for name in pub_mod.STAGE_LIMITS:
                (self.dist / name).write_bytes(zf.read(name))
        for key in (self.prod_pub, self.stage_pub):
            with self.subTest(key=key), self.assertRaises(pub_mod.release_sign.SigningError):
                pub_mod.release_sign.verify_release(component="chatgpt-provider", dist=self.dist, public_key=key)
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "canonical component tag"):
            pub_mod.CompanionPublisher(
                repo="owner/repo", tag=output.stem, component="chatgpt-provider",
                source_sha=self.kw["source_sha"], dist=self.dist, tarballs=[pub_mod.PROVIDER_ARCHIVE],
                title="fixture", notes="", sequence=169, signing_key=self.prod_priv, public_key=self.prod_pub)
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "trust keys must differ"):
            pub_mod.verify_provider_stage(output, **(self.kw | {"production_key": self.stage_pub}))

        pub_mod.release_sign.sign_release(
            component="chatgpt-provider", sequence=169, commit=self.kw["source_sha"],
            dist=self.dist, files=[pub_mod.PROVIDER_ARCHIVE], private_key=self.stage_priv)
        canonical = self.root / "canonical.zip"
        with zipfile.ZipFile(canonical, "w") as zf:
            for name in pub_mod.STAGE_LIMITS:
                zf.writestr(name, (self.dist / name).read_bytes())
        with self.assertRaisesRegex(pub_mod.release_sign.SigningError, "signed component mismatch"):
            pub_mod.verify_provider_stage(canonical, **self.kw)

    def test_private_path_mismatch_never_enters_signer(self):
        other_priv, _ = self.key("foreign")
        with mock.patch.object(pub_mod.release_sign, "sign_release", wraps=pub_mod.release_sign.sign_release) as sign:
            for path in (self.prod_priv, other_priv):
                with self.subTest(path=path), self.assertRaisesRegex(
                    pub_mod.CompanionPublicationError, "private key does not match",
                ):
                    pub_mod.stage_provider(self.dist, self.store, signing_key=path, **self.kw)
            self.assertEqual(sign.call_count, 0)
            self.assertFalse(tuple(self.store.iterdir()))
            self.stage()
            self.assertEqual(sign.call_count, 1)

    def test_output_capability_failure_never_enters_signer(self):
        with mock.patch.object(pub_mod.release_sign, "sign_release", wraps=pub_mod.release_sign.sign_release) as sign:
            with mock.patch.object(pub_mod.sys, "platform", "android"), self.assertRaisesRegex(
                pub_mod.CompanionPublicationError, "requires Linux",
            ):
                self.stage()
            with mock.patch.object(pub_mod.os, "link", None), self.assertRaisesRegex(
                pub_mod.CompanionPublicationError, "requires Linux",
            ):
                self.stage()
            for error in (OSError(errno.EOPNOTSUPP, "fixture filesystem"), NotImplementedError()):
                with mock.patch.object(pub_mod.os, "link", side_effect=error), self.assertRaisesRegex(
                    pub_mod.CompanionPublicationError, "filesystem hard-link preflight failed",
                ):
                    self.stage()
                self.assertFalse(tuple(self.store.iterdir()))
            self.assertEqual(sign.call_count, 0)
            self.assertTrue(self.stage().is_file())
            self.assertEqual(sign.call_count, 1)

    def test_wrong_identity_and_content_tamper_fail_closed(self):
        output = self.stage()
        for field, value in (("source_sha", "b" * 40), ("sequence", 168), ("sequence", 170)):
            with self.subTest(field=field, value=value), self.assertRaises(
                (pub_mod.release_sign.SigningError, pub_mod.CompanionPublicationError)
            ):
                pub_mod.verify_provider_stage(output, **(self.kw | {field: value}))
        with zipfile.ZipFile(output) as zf:
            files = {n: zf.read(n) for n in pub_mod.STAGE_LIMITS}
        damaged = self.root / "damaged.zip"
        for altered in (pub_mod.PROVIDER_ARCHIVE, f"{pub_mod.PROVIDER_ARCHIVE}.sha256", "SHA256SUMS.sig", "unexpected"):
            with self.subTest(altered=altered), zipfile.ZipFile(damaged, "w") as zf:
                for name, body in (files | {altered: b"wrong"}).items():
                    zf.writestr(name, body)
            with self.subTest(altered=altered), self.assertRaises(
                (pub_mod.release_sign.SigningError, pub_mod.CompanionPublicationError)
            ):
                pub_mod.verify_provider_stage(damaged, **self.kw)

    def test_commit_and_retry_never_overwrite_or_clean_other_jobs(self):
        unrelated = self.store / ".provider-stage-other-job"
        unrelated.mkdir()
        real_link = pub_mod.os.link

        def commit_before_link(src, dst, **kwargs):
            if Path(dst).parent == self.store:
                raise InterruptedError("before commit")
            real_link(src, dst, **kwargs)

        with mock.patch.object(pub_mod.os, "link", side_effect=commit_before_link):
            with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "final hard-link commit failed"):
                self.stage()
        self.assertEqual(tuple(self.store.iterdir()), (unrelated,))

        def commit_then_lose_receipt(src, dst, **kwargs):
            real_link(src, dst, **kwargs)
            if Path(dst).parent == self.store:
                raise InterruptedError("after commit")

        with mock.patch.object(pub_mod.os, "link", side_effect=commit_then_lose_receipt):
            with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "final hard-link commit failed"):
                self.stage()
        output = self.store / pub_mod.provider_stage_name(self.kw["source_sha"], self.kw["sequence"])
        digest = rs_mod.sha256_file(output)
        self.assertEqual(self.stage(), output)
        self.write_package(b"different signed package with same staging identity")
        with self.assertRaisesRegex(pub_mod.CompanionPublicationError, "different artifact"):
            self.stage()
        self.assertEqual(rs_mod.sha256_file(output), digest)
        self.assertEqual(set(self.store.iterdir()), {output, unrelated})

if __name__ == "__main__":
    unittest.main()
