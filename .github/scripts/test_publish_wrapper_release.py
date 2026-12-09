#!/usr/bin/env python3
"""Fully offline GitHub API/gh negative tests: never creates a real Release."""
from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import hashlib
from io import StringIO
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest


spec = importlib.util.spec_from_file_location(
    "publish_wrapper_release", Path(__file__).with_name("publish_wrapper_release.py")
)
publish = importlib.util.module_from_spec(spec)
spec.loader.exec_module(publish)

SOURCE = "a" * 40
OTHER = "b" * 40
OBJECT = "c" * 40
REPO = "humtr/codex"
TAG = "wrapper"


class FakeGh:
    def __init__(self, *, source=SOURCE, existing=True, annotated=False,
                 prerelease=False, fault=None):
        self.source = source
        self.ref = source if existing else None
        self.annotated = annotated
        self.fault = fault
        self.release = (
            {"id": 123, "tag_name": TAG, "target_commitish": OTHER, "body": "prior release",
             "prerelease": prerelease}
            if existing else None
        )
        self.assets = {}
        self.calls = []
        self.ref_reads = 0
        self.release_reads = 0

    def _api_data(self, path):
        if path.endswith("/git/commits/" + SOURCE):
            if self.fault == "source-not-commit":
                return {"sha": OTHER}
            return {"sha": SOURCE}
        if path.endswith("/releases/tags/" + TAG):
            if self.release is None:
                return None
            self.release_reads += 1
            drift = 1 if self.fault == "asset-drift" and self.release_reads == 2 else 0
            return {
                **self.release,
                "assets": [
                    {"name": name, "id": i + 100 + drift, "size": len(data),
                     "digest": "sha256:" + hashlib.sha256(data).hexdigest()}
                    for i, (name, data) in enumerate(sorted(self.assets.items()))
                ],
            }
        if path.endswith("/git/ref/tags/" + TAG):
            self.ref_reads += 1
            if self.fault == "tag-lookup-error":
                raise RuntimeError("500")
            if self.ref is None:
                return None
            if self.fault == "ref-drift" and self.ref_reads == 2:
                self.ref = "d" * 40
            elif self.fault == "drift-on-final-ref" and any(
                c[1:3] == ["release", "upload"] for c in self.calls
            ):
                self.ref = OTHER
            if self.annotated:
                return {"object": {"sha": OBJECT, "type": "tag"}}
            return {"object": {"sha": self.ref, "type": "commit"}}
        if path.endswith("/git/tags/" + OBJECT):
            return {"object": {"sha": self.ref, "type": "commit"}}
        raise AssertionError(f"unexpected gh API read: {path}")

    def __call__(self, argv, *, text, capture_output):
        assert argv[0] == "gh"
        self.calls.append(argv)
        if argv[1] == "api":
            if "-X" in argv:
                assert argv[2:4] == ["-X", "PATCH"]
                if self.fault == "patch-error":
                    return SimpleNamespace(returncode=1, stdout="", stderr="gh: denied (HTTP 422)")
                if self.fault != "patch-ignored":
                    self.ref = argv[argv.index("-f") + 1].split("=", 1)[-1]
                return SimpleNamespace(returncode=0, stdout="{}", stderr="")
            path = argv[2]
            try:
                body = self._api_data(path)
            except RuntimeError:
                return SimpleNamespace(returncode=1, stdout="", stderr="gh: unavailable (HTTP 500)")
            if body is None:
                return SimpleNamespace(returncode=1, stdout="", stderr="gh: Not Found (HTTP 404)")
            import json
            return SimpleNamespace(returncode=0, stdout=json.dumps(body), stderr="")
        if argv[1:3] == ["release", "upload"]:
            for path in argv[4:]:
                if path.startswith("--"):
                    break
                file = Path(path)
                self.assets[file.name] = file.read_bytes()
                if self.fault == "partial-upload":
                    return SimpleNamespace(returncode=1, stdout="", stderr="gh: partial upload")
            if self.fault == "concurrent-tag-change":
                self.ref = OTHER
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[1:3] == ["release", "edit"]:
            self.release["body"] = argv[argv.index("--notes") + 1]
            if self.fault == "notes-mismatch":
                self.release["body"] = "incorrect source/asset"
            if self.fault != "stale-target":
                self.release["target_commitish"] = argv[argv.index("--target") + 1]
            if self.fault != "prerelease-edit-ignored":
                if "--prerelease" in argv:
                    self.release["prerelease"] = True
                elif "--prerelease=false" in argv:
                    self.release["prerelease"] = False
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[1:3] == ["release", "create"]:
            self.ref = self.source if self.ref is None else self.ref
            self.release = {
                "id": 123, "tag_name": TAG,
                "target_commitish": argv[argv.index("--target") + 1],
                "body": argv[argv.index("--notes") + 1],
                "prerelease": "--prerelease" in argv,
            }
            for path in argv[4:]:
                if path.startswith("--"):
                    break
                file = Path(path)
                self.assets[file.name] = file.read_bytes()
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[1:3] == ["release", "delete-asset"]:
            name = argv[4]
            assert name in publish.RETIRED_ASSETS
            if self.fault != "stale-asset-delete-ignored":
                del self.assets[name]
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        if argv[1:3] == ["release", "download"]:
            name = argv[argv.index("--pattern") + 1]
            dest = Path(argv[argv.index("--dir") + 1]) / name
            value = self.assets[name]
            if name == publish.ARCHIVE and self.fault == "corrupt-readback" and "wrapper-release-readback-" in str(dest):
                value += b"unauthorized-extra-byte"
            if name == "SHA256SUMS.sig" and self.fault == "corrupt-sig-readback" and "wrapper-release-readback-" in str(dest):
                value = bytes([value[0] ^ 0xFF]) + value[1:]
            dest.write_bytes(value)
            return SimpleNamespace(returncode=0, stdout="", stderr="")
        raise AssertionError(f"unexpected fake gh invocation: {argv}")


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="wrapper-release-mock-")
        self.addCleanup(self.temp.cleanup)
        self.dist = Path(self.temp.name)
        archive = b"deterministic-candidate-release-bytes"
        digest = hashlib.sha256(archive).hexdigest()
        for name, data in {
            publish.ARCHIVE: archive,
            publish.ARCHIVE + ".sha256": f"{digest}  {publish.ARCHIVE}\n".encode(),
            "install.sh": b"#!/bin/sh\nexit 0\n",
            "SHA256SUMS": b"candidate-checksums\n",
        }.items():
            (self.dist / name).write_bytes(data)

    def make(self, fake, *, source=SOURCE, dispatch=True, prerelease=False):
        # Existing publication cases exercise the now mandatory signed v2 path.
        import subprocess
        key = self.dist / "ordinary-fixture.priv"
        pub = self.dist / "ordinary-fixture.pub"
        if not key.exists():
            subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(key)],
                           check=True, capture_output=True)
            pub.write_bytes(publish.release_sign.derive_public_key_pem("openssl", key))
        if fake.release is not None and not fake.assets:
            prior = publish.Publication(REPO, TAG, fake.ref, self.dist, dispatch=True,
                                        signing_key=key, public_key=pub, sequence=1, runner=fake)
            fake.assets = {name: (self.dist / name).read_bytes() for name in prior.assets}
        return publish.Publication(REPO, TAG, source, self.dist, dispatch=dispatch,
                                   prerelease=prerelease, signing_key=key,
                                   public_key=pub, sequence=2, runner=fake)

    def test_existing_release_readback_succeeds_even_if_target_commitish_is_stale(self):
        fake = FakeGh(fault="stale-target")
        warnings = StringIO()
        with redirect_stderr(warnings):
            self.make(fake).publish()
        self.assertIn("WARNING: target_commitish=", warnings.getvalue())
        self.assertEqual(fake.release["target_commitish"], OTHER)
        self.assertTrue(any("download" in argv for argv in fake.calls))
        self.assertEqual(len(fake.assets), 5)

    def test_existing_prerelease_is_updated_to_stable(self):
        fake = FakeGh(prerelease=True)
        output = StringIO()
        with redirect_stdout(output):
            self.make(fake, prerelease=False).publish()
        edit = next(argv for argv in fake.calls if argv[1:3] == ["release", "edit"])
        self.assertIn("--prerelease=false", edit)
        self.assertIs(fake.release["prerelease"], False)
        self.assertRegex(output.getvalue(), r"^RELEASE_VERIFIED .* prerelease=False signed=True sequence=2 key_sha256=[0-9a-f]{64}\n$")

    def test_existing_stable_release_is_updated_to_prerelease(self):
        fake = FakeGh(prerelease=False)
        output = StringIO()
        with redirect_stdout(output):
            self.make(fake, prerelease=True).publish()
        edit = next(argv for argv in fake.calls if argv[1:3] == ["release", "edit"])
        self.assertIn("--prerelease", edit)
        self.assertIs(fake.release["prerelease"], True)
        self.assertRegex(output.getvalue(), r"^RELEASE_VERIFIED .* prerelease=True signed=True sequence=2 key_sha256=[0-9a-f]{64}\n$")

    def test_release_prerelease_readback_mismatch_fails_closed(self):
        for expected in (True, False):
            with self.subTest(expected=expected):
                fake = FakeGh(prerelease=not expected, fault="prerelease-edit-ignored")
                with self.assertRaisesRegex(publish.PublicationError, "release prerelease mismatch"):
                    self.make(fake, prerelease=expected).publish()
                self.assertFalse(any(argv[1:3] == ["release", "download"] and
                                     "wrapper-release-readback-" in str(argv) for argv in fake.calls))

    def test_annotated_tag_peels_to_commit(self):
        fake = FakeGh(annotated=True)
        self.make(fake).publish()
        self.assertEqual(fake.ref, SOURCE)
        self.assertTrue(any("/git/tags/" + OBJECT in str(call) for call in fake.calls))

    def test_absent_release_created_and_verified(self):
        fake = FakeGh(existing=False)
        self.make(fake).publish()
        self.assertEqual(fake.ref, SOURCE)
        self.assertEqual(len(fake.assets), 5)

    def test_tag_lookup_http_failure_is_not_absence(self):
        fake = FakeGh(fault="tag-lookup-error")
        with self.assertRaisesRegex(publish.PublicationError, "HTTP 500"):
            self.make(fake).publish()

    def test_tag_update_failure_does_not_succeed(self):
        fake = FakeGh(source=OTHER, fault="patch-error")
        with self.assertRaisesRegex(publish.PublicationError, "HTTP 422"):
            self.make(fake).publish()

    def test_patch_without_matching_readback_fails(self):
        fake = FakeGh(source=OTHER, fault="patch-ignored")
        with self.assertRaisesRegex(publish.PublicationError, "tag commit mismatch"):
            self.make(fake).publish()

    def test_wrong_archive_sha_rejected_before_api(self):
        (self.dist / (publish.ARCHIVE + ".sha256")).write_text("0" * 64 + "  " + publish.ARCHIVE + "\n")
        with self.assertRaisesRegex(publish.PublicationError, "archive SHA256SUMS"):
            self.make(FakeGh())

    def test_invalid_source_sha_and_source_api_mismatch_are_rejected(self):
        with self.assertRaisesRegex(publish.PublicationError, "invalid repository"):
            self.make(FakeGh(), source="short")
        with self.assertRaisesRegex(publish.PublicationError, "verified Git commit"):
            self.make(FakeGh(fault="source-not-commit")).publish()

    def test_release_notes_mismatch_is_not_silenced(self):
        with self.assertRaisesRegex(publish.PublicationError, "notes source/archive"):
            self.make(FakeGh(fault="notes-mismatch")).publish()

    def test_partial_upload_reports_failure(self):
        fake = FakeGh(fault="partial-upload")
        candidate = self.make(fake)
        old = dict(fake.assets)
        with self.assertRaisesRegex(publish.PublicationError, "partial upload"):
            candidate.publish()
        self.assertEqual(set(fake.assets), set(old))
        self.assertEqual({k:v for k,v in fake.assets.items() if k != publish.ARCHIVE},
                         {k:v for k,v in old.items() if k != publish.ARCHIVE})

    def test_uploaded_archive_byte_mismatch_rejected(self):
        with self.assertRaisesRegex(publish.PublicationError, "asset bytes differ"):
            self.make(FakeGh(fault="corrupt-readback")).publish()

    def test_concurrent_writer_tag_change_is_rejected(self):
        with self.assertRaisesRegex(publish.PublicationError, "tag commit mismatch"):
            self.make(FakeGh(fault="concurrent-tag-change")).publish()

    def test_tag_drift_after_successful_upload_is_detected(self):
        fake = FakeGh(fault="drift-on-final-ref")
        with self.assertRaisesRegex(publish.PublicationError, "tag commit mismatch"):
            self.make(fake).publish()
        self.assertTrue(any(c[1:3] == ["release", "upload"] for c in fake.calls))

    def test_push_tag_event_mismatch_never_moves_tag(self):
        fake = FakeGh(source=OTHER)
        with self.assertRaisesRegex(publish.PublicationError, "tag/source mismatch"):
            self.make(fake, dispatch=False).publish()
        self.assertFalse(any("-X" in args for args in fake.calls))

    def test_annotated_tag_different_commit_is_preserved(self):
        fake = FakeGh(source=OTHER, annotated=True)
        with self.assertRaisesRegex(publish.PublicationError, "annotated tag targets"):
            self.make(fake).publish()
        self.assertFalse(any("-X" in args for args in fake.calls))

    def test_release_job_has_serialized_per_tag_concurrency(self):
        text = (Path(__file__).resolve().parents[1] / "workflows/wrapper.yml").read_text()
        self.assertIn("wrapper-publish-", text)
        self.assertIn("cancel-in-progress: false", text)

    def test_signed_publication_and_readback_verify_ed25519_signature(self):
        import subprocess
        priv = Path(self.temp.name) / "ed25519.priv.pem"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        pub = priv.with_suffix(".pub.pem")
        pub.write_bytes(publish.release_sign.derive_public_key_pem("openssl", priv))
        fake = FakeGh(existing=False)
        output = StringIO()
        with redirect_stdout(output):
            publish.Publication(
                REPO, TAG, SOURCE, self.dist,
                dispatch=True, prerelease=False,
                signing_key=priv, public_key=pub, sequence=7, runner=fake,
            ).publish()
        self.assertIn("SHA256SUMS.sig", fake.assets)
        self.assertEqual(len(fake.assets), 5)
        self.assertRegex(output.getvalue(), r"signed=True sequence=7 key_sha256=[0-9a-f]{64}")

        bad_fake = FakeGh(existing=False, fault="corrupt-sig-readback")
        with self.assertRaisesRegex(publish.PublicationError, "asset bytes differ"):
            publish.Publication(
                REPO, TAG, SOURCE, self.dist,
                dispatch=True, prerelease=False,
                signing_key=priv, public_key=pub, sequence=8, runner=bad_fake,
            ).publish()

        # Publisher-side monotonic sequence guard rejects seq <= existing published seq (7)
        with self.assertRaisesRegex(publish.PublicationError, "must exceed existing published sequence 7"):
            publish.Publication(
                REPO, TAG, SOURCE, self.dist,
                dispatch=True, prerelease=False,
                signing_key=priv, public_key=pub, sequence=7, runner=fake,
            ).publish()

        # Strictly newer sequence (8 > 7) against existing signed release succeeds
        output2 = StringIO()
        with redirect_stdout(output2):
            publish.Publication(
                REPO, TAG, SOURCE, self.dist,
                dispatch=True, prerelease=False,
                signing_key=priv, public_key=pub, sequence=8, runner=fake,
            ).publish()
        self.assertRegex(output2.getvalue(), r"signed=True sequence=8 ")

        # Mismatched --rotation-key vs --signing-key is rejected before mutation
        priv2 = Path(self.temp.name) / "ed25519-other.priv.pem"
        pub2 = Path(self.temp.name) / "ed25519-other.pub.pem"
        rot_sig = Path(self.temp.name) / "rot.sig"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv2)],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        subprocess.run(
            ["openssl", "pkey", "-in", str(priv2), "-pubout", "-out", str(pub2)],
            check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        rot_sig.write_bytes(b"\x00" * 64)
        with self.assertRaisesRegex(publish.PublicationError, "does not match the public key derived"):
            publish.Publication(
                REPO, TAG, SOURCE, self.dist,
                dispatch=True, prerelease=False,
                signing_key=priv, public_key=pub, sequence=9,
                rotation_key=pub2, rotation_sig=rot_sig,
                runner=fake,
            )

    def test_archive_transition_removes_only_retired_assets_after_signed_readback(self):
        import subprocess

        priv = Path(self.temp.name) / "archive-transition.pem"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ed25519", "-out", str(priv)], check=True)
        pub = priv.with_suffix(".pub.pem")
        pub.write_bytes(publish.release_sign.derive_public_key_pem("openssl", priv))
        for fault in (None, "partial-upload", "corrupt-sig-readback", "stale-asset-delete-ignored"):
            with self.subTest(fault=fault):
                fake = FakeGh(fault=fault)
                fake.assets.update({name: b"old" for name in publish.RETIRED_ASSETS})
                publication = publish.Publication(
                    REPO, TAG, SOURCE, self.dist, dispatch=True, prerelease=False,
                    signing_key=priv, public_key=pub, sequence=2,
                    allow_unsigned_migration=True, runner=fake,
                )
                if fault:
                    with self.assertRaises(publish.PublicationError):
                        publication.publish()
                else:
                    publication.publish()
                deletes = [i for i, call in enumerate(fake.calls)
                           if call[1:3] == ["release", "delete-asset"]]
                if fault in ("partial-upload", "corrupt-sig-readback"):
                    self.assertFalse(deletes)
                    self.assertTrue(set(publish.RETIRED_ASSETS) <= fake.assets.keys())
                else:
                    verified_download = next(i for i, call in enumerate(fake.calls)
                                             if call[1:3] == ["release", "download"]
                                             and "SHA256SUMS.sig" in call)
                    self.assertEqual(len(deletes), 2)
                    self.assertGreater(min(deletes), verified_download)
                    if not fault:
                        self.assertFalse(set(publish.RETIRED_ASSETS) & fake.assets.keys())

    def test_existing_signed_guards_and_rotation(self):
        import subprocess
        def keypair(name):
            priv = self.dist / (name + ".priv")
            pub = self.dist / (name + ".pub")
            subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)], check=True, capture_output=True)
            pub.write_bytes(publish.release_sign.derive_public_key_pem("openssl", priv))
            return priv, pub
        old, trusted = keypair("old")
        new, replacement = keypair("new")
        fake = FakeGh(existing=False)
        def candidate(seq=1, **kwargs):
            return publish.Publication(REPO, TAG, SOURCE, self.dist, signing_key=kwargs.pop("signing_key", old),
                                       public_key=trusted, sequence=seq, dispatch=True, runner=fake, **kwargs)
        candidate().publish()
        original = dict(fake.assets)
        with self.assertRaisesRegex(publish.PublicationError, "downgrade"):
            publish.Publication(REPO, TAG, SOURCE, self.dist, dispatch=True, runner=fake).publish()
        for fault in ("missing", "tampered", "foreign"):
            fake.assets = dict(original)
            if fault == "missing":
                del fake.assets["SHA256SUMS.sig"]
            elif fault == "tampered":
                fake.assets["SHA256SUMS"] = original["SHA256SUMS"].replace(b"sequence=1", b"sequence=9")
            else:
                publish.release_sign.sign_release(component="other", sequence=1, commit=SOURCE,
                    dist=self.dist, files=[publish.ARCHIVE], private_key=old)
                for name in ("SHA256SUMS", "SHA256SUMS.sig"):
                    fake.assets[name] = (self.dist / name).read_bytes()
            fake.calls.clear()
            with self.assertRaises(publish.PublicationError):
                candidate(2).publish()
            self.assertFalse(any("upload" in call or "PATCH" in call for call in fake.calls))
        fake.assets = original
        with self.assertRaisesRegex(publish.PublicationError, "trusted public key"):
            candidate(2, signing_key=new)
        rot = self.dist / "rotation.sig"
        rot.write_bytes(bytes(64))
        with self.assertRaises(publish.PublicationError):
            candidate(2, signing_key=new, rotation_key=replacement, rotation_sig=rot)
        publish.release_sign.sign_key_rotation(old_private_key=old, new_public_key=replacement, output_sig=rot)
        candidate(2, signing_key=new, rotation_key=replacement, rotation_sig=rot).publish()
        rotated = dict(fake.assets)
        for name in (publish.ARCHIVE, publish.ROTATION_ASSETS[1]):
            fake.assets = dict(rotated)
            fake.assets[name] = b"wrong" * 13
            fake.calls.clear()
            with self.assertRaises(publish.PublicationError):
                candidate(3, signing_key=new, rotation_key=replacement, rotation_sig=rot).publish()
            self.assertFalse(any("PATCH" in c or "upload" in c for c in fake.calls))
        fake.assets = rotated
        candidate(3, signing_key=new, rotation_key=replacement, rotation_sig=rot).publish()

    def test_authenticated_rotation_continuity(self):
        import subprocess
        rs = publish.release_sign
        def pair(name):
            priv, pub = self.dist / (name + ".priv"), self.dist / (name + ".pub")
            subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
                           check=True, capture_output=True)
            pub.write_bytes(rs.derive_public_key_pem("openssl", priv))
            return priv, pub
        k0, p0 = pair("original")
        k1, p1 = pair("first")
        k2, p2 = pair("second")
        sig1, sig2, next_sig, wrong_sig = (self.dist / n for n in ("first.sig", "second.sig", "next.sig", "wrong.sig"))
        for old, new, sig in ((k0, p1, sig1), (k0, p2, sig2), (k1, p2, next_sig), (k2, p1, wrong_sig)):
            rs.sign_key_rotation(old_private_key=old, new_public_key=new, output_sig=sig)
        fake = FakeGh(existing=False)
        def candidate(seq, key, trust=p0, rot=None, sig=None):
            # Each dispatch has its own clean build output. Never let local
            # rotation assets from a rejected candidate select another key.
            dist = Path(tempfile.mkdtemp(prefix="dispatch-", dir=self.dist))
            for name in (publish.ARCHIVE, publish.ARCHIVE + ".sha256", "install.sh"):
                (dist / name).write_bytes((self.dist / name).read_bytes())
            return publish.Publication(REPO, TAG, SOURCE, dist, signing_key=key,
                public_key=trust, sequence=seq, dispatch=True, rotation_key=rot,
                rotation_sig=sig, runner=fake)
        candidate(1, k0).publish()
        candidate(2, k1, rot=p1, sig=sig1).publish()
        original = dict(fake.assets)
        for label, args, damage, reason in (
                ("fork", (k2, p0, p2, sig2), None, "same authenticated replacement"),
                ("unreconciled next", (k2, p1, p2, next_sig), None, "predecessor invalid"),
                ("reconciliation fence", (k1, p1, None, None), None, "require reconciliation"),
                ("wrong trust", (k1, p2, p1, wrong_sig), None, "predecessor invalid"),
                ("missing rotation", (k1, p0, p1, sig1), "missing", "incomplete"),
                ("tampered rotation", (k1, p0, p1, sig1), "tampered", "predecessor invalid")):
            with self.subTest(label=label):
                fake.assets = dict(original)
                if damage == "missing":
                    del fake.assets[publish.ROTATION_ASSETS[1]]
                elif damage == "tampered":
                    fake.assets[publish.ROTATION_ASSETS[1]] = bytes(64)
                before, ref, release = dict(fake.assets), fake.ref, dict(fake.release)
                fake.calls.clear()
                publication = candidate(3, *args)
                self.assertEqual(fake.calls, [])
                with self.assertRaisesRegex(publish.PublicationError, reason):
                    publication.publish()
                self.assertTrue(any("/releases/tags/" + TAG in str(c) for c in fake.calls))
                self.assertEqual((fake.assets, fake.ref, fake.release), (before, ref, release))
                self.assertFalse(any("PATCH" in c or c[1:3] in (["release", "upload"], ["release", "edit"], ["release", "create"], ["release", "delete-asset"]) for c in fake.calls))
                print("REFUSED", label, "without public effect")
        fake.assets = dict(original)
        fake.calls.clear()
        candidate(3, k1, rot=p1, sig=sig1).publish()
        self.assertTrue(any(c[1:3] == ["release", "upload"] for c in fake.calls))
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp)
            for name, raw in fake.assets.items():
                (dest / name).write_bytes(raw)
            for trust in (p0, p1):
                parsed = rs.verify_release(component="wrapper", dist=dest, public_key=trust, min_sequence=3)
                self.assertEqual(parsed["sequence"], 3)
        print("OBSERVED exact K0->K1 continuation consumable by K0 and K1")

    def test_ordinary_v2_complete_predecessor_before_effect(self):
        for fault in ("missing", "archive", "sidecar", "installer", "extra",
                      "signed-entry", "wrong-ref", "asset-drift", "ref-drift", None):
            with self.subTest(fault=fault):
                fake = FakeGh(source=OTHER, fault=fault)
                candidate = self.make(fake)
                if fault == "missing":
                    del fake.assets[publish.ARCHIVE]
                elif fault == "archive":
                    fake.assets[publish.ARCHIVE] += b"mismatch"
                elif fault == "sidecar":
                    fake.assets[publish.ARCHIVE + ".sha256"] = b"mismatch"
                elif fault == "installer":
                    fake.assets["install.sh"] += b"mismatch"
                elif fault == "extra":
                    fake.assets["unexpected"] = b"extra"
                elif fault == "signed-entry":
                    rs = publish.release_sign
                    rs.sign_release(component="wrapper", sequence=1, commit=OTHER,
                        dist=self.dist, files=[publish.ARCHIVE],
                        private_key=self.dist / "ordinary-fixture.priv")
                    for name in ("SHA256SUMS", "SHA256SUMS.sig"):
                        fake.assets[name] = (self.dist / name).read_bytes()
                    candidate = self.make(fake)
                elif fault == "wrong-ref":
                    fake.ref = "d" * 40
                before, ref, metadata = dict(fake.assets), fake.ref, dict(fake.release)
                if fault is None:
                    candidate.publish()
                    self.assertEqual(fake.ref, SOURCE)
                    self.assertEqual(publish.release_sign.parse_sums(fake.assets["SHA256SUMS"])["sequence"], 2)
                else:
                    with self.assertRaises(publish.PublicationError):
                        candidate.publish()
                    self.assertEqual(fake.assets, before)
                    self.assertEqual(fake.release, metadata)
                    self.assertFalse(any("PATCH" in c or c[1:3] in (["release","upload"],["release","edit"])
                                         for c in fake.calls))
                    if fault != "ref-drift":
                        self.assertEqual(fake.ref, ref)

    def test_first_epoch_exact_signed_v1_predecessor(self):
        import subprocess
        rs = publish.release_sign
        priv = self.dist / "first-epoch.priv"
        pub = self.dist / "first-epoch.pub"
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
                       check=True, capture_output=True)
        pub.write_bytes(rs.derive_public_key_pem("openssl", priv))
        first = publish.Publication(REPO, TAG, OTHER, self.dist, dispatch=True,
                                    signing_key=priv, public_key=pub, sequence=7, runner=FakeGh())
        sums, sig = self.dist / "SHA256SUMS", self.dist / "SHA256SUMS.sig"
        sums.write_bytes(sums.read_bytes().replace(b"codex-release-sums-v2", b"codex-release-sums-v1"))
        rs.sign_ed25519_file("openssl", priv, sums, sig)
        predecessor = {name: (self.dist / name).read_bytes() for name in first.assets}
        digest = hashlib.sha256(predecessor["SHA256SUMS"]).hexdigest()
        for fault in ("absent", "wrong-digest", "wrong-ref", "missing-asset", "stale-sequence", "v2", "partial-upload", None):
            with self.subTest(fault=fault):
                fake = FakeGh(source=SOURCE if fault == "wrong-ref" else OTHER,
                              fault=fault if fault == "partial-upload" else None)
                fake.assets = dict(predecessor)
                if fault == "missing-asset":
                    del fake.assets[publish.ARCHIVE + ".sha256"]
                if fault == "v2":
                    publish.Publication(REPO, TAG, OTHER, self.dist, dispatch=True,
                                        signing_key=priv, public_key=pub, sequence=7, runner=fake)
                    for name in ("SHA256SUMS", "SHA256SUMS.sig"):
                        fake.assets[name] = (self.dist / name).read_bytes()
                flag = None if fault == "absent" else "0" * 64 if fault == "wrong-digest" else digest
                candidate = publish.Publication(REPO, TAG, SOURCE, self.dist, dispatch=True,
                    signing_key=priv, public_key=pub, sequence=7 if fault == "stale-sequence" else 8,
                    runner=fake, legacy_predecessor_sha256=flag)
                if fault is not None:
                    with self.assertRaises((publish.PublicationError, rs.SigningError)):
                        candidate.publish()
                    if fault != "partial-upload":
                        self.assertFalse(any("PATCH" in call or "upload" in call for call in fake.calls))
                else:
                    candidate.publish()
                    self.assertEqual(fake.ref, SOURCE)
                    self.assertEqual(rs.parse_sums(fake.assets["SHA256SUMS"])["sequence"], 8)


if __name__ == "__main__":
    unittest.main(verbosity=2)
