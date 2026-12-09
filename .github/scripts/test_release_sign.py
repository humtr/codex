#!/usr/bin/env python3
"""Offline tests for universal Ed25519 SHA256SUMS.sig signing and verification."""
import hashlib
import os
from types import SimpleNamespace
from unittest.mock import patch
import importlib.util
from pathlib import Path
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "release_sign", Path(__file__).with_name("release_sign.py")
)
rs = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rs)

COMMIT = "1" * 40


def gen_ed25519_keypair(root: Path, prefix: str) -> tuple[Path, Path, str]:
    priv = root / f"{prefix}.priv.pem"
    pub = root / f"{prefix}.pub.pem"
    subprocess.run(
        ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    subprocess.run(
        ["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    return priv, pub, hashlib.sha256(pub.read_bytes()).hexdigest()


class ReleaseSignTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="codex-release-sign-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.dist = self.root / "dist"
        self.dist.mkdir()
        (self.dist / "codex-aarch64-linux-android.tar.gz").write_bytes(b"tarball-bytes")
        (self.dist / "install.sh").write_bytes(b"#!/bin/sh\nexit 0\n")
        self.priv, self.pub, self.pub_sha = gen_ed25519_keypair(self.root, "k1")

    def sign(self, *, component="wrapper", sequence=1, priv=None):
        return rs.sign_release(
            component=component,
            sequence=sequence,
            commit=COMMIT,
            dist=self.dist,
            files=["codex-aarch64-linux-android.tar.gz", "install.sh"],
            private_key=priv or self.priv,
        )

    def test_sign_and_verify_roundtrip(self):
        res = self.sign(sequence=5)
        self.assertEqual(res["component"], "wrapper")
        self.assertEqual(res["sequence"], 5)
        self.assertEqual(res["commit"], COMMIT)
        self.assertFalse(res["rotated"])
        self.assertEqual(res["active_key_sha256"], self.pub_sha)

        verified = rs.verify_release(
            component="wrapper",
            dist=self.dist,
            public_key=self.pub,
            min_sequence=5,
            expected_key_sha256=self.pub_sha,
        )
        self.assertEqual(verified["sequence"], 5)
        self.assertEqual(len(verified["files"]), 2)

    def test_v2_contract_and_exact_legacy_predecessor(self):
        self.sign(sequence=7)
        sums = self.dist / "SHA256SUMS"
        sig = self.dist / "SHA256SUMS.sig"
        raw = sums.read_bytes()
        self.assertTrue(raw.startswith(b"# format=codex-release-sums-v2\n"))
        archive = "codex-aarch64-linux-android.tar.gz"
        side = self.dist / (archive + ".sha256")
        side.write_text(f"{rs.sha256_file(self.dist / archive)}  {archive}\n")
        legacy = raw.replace(b"codex-release-sums-v2", b"codex-release-sums-v1")
        sums.write_bytes(legacy)
        rs.sign_ed25519_file("openssl", self.priv, sums, sig)
        with self.assertRaises(rs.SigningError):
            rs.verify_release(component="wrapper", dist=self.dist, public_key=self.pub)
        with self.assertRaises(rs.SigningError):
            rs.parse_sums(legacy)
        args = dict(manifest_sha256=hashlib.sha256(legacy).hexdigest(), component="wrapper",
                    commit=COMMIT, files=[archive, "install.sh"], successor_sequence=8)
        self.assertEqual(rs._verify_legacy_predecessor("openssl", self.pub, self.dist, **args)["sequence"], 7)
        for change in ({"successor_sequence": 7}, {"commit": "f"*40},
                       {"manifest_sha256": "0"*64}, {"component": "codex-ext"},
                       {"files": [archive]}):
            with self.subTest(change=change), self.assertRaises(rs.SigningError):
                rs._verify_legacy_predecessor("openssl", self.pub, self.dist, **(args | change))
        for bad in (raw[:-1], raw + raw.splitlines(keepends=True)[-1],
                    raw.replace(b"sequence=7", b"sequence=2147483648"),
                    raw.replace(b"sequence=7", b"sequence=07"),
                    raw.replace(b"install.sh", b"../install.sh"),
                    raw.replace(b"install.sh", b"SHA256SUMS"),
                    raw.replace(b"commit="+COMMIT.encode(), b"commit="+b"X"*40)):
            with self.subTest(bad=bad), self.assertRaises(rs.SigningError):
                rs.parse_sums(bad)

    def test_rejects_tampered_sums_signature_and_asset(self):
        self.sign(sequence=2)
        orig_sums = (self.dist / "SHA256SUMS").read_bytes()
        orig_sig = (self.dist / "SHA256SUMS.sig").read_bytes()

        # Tampered SHA256SUMS body
        (self.dist / "SHA256SUMS").write_bytes(orig_sums.replace(b"sequence=2", b"sequence=9"))
        with self.assertRaises(rs.SigningError):
            rs.verify_release(component="wrapper", dist=self.dist, public_key=self.pub)
        (self.dist / "SHA256SUMS").write_bytes(orig_sums)

        # Tampered signature byte
        bad_sig = bytes([orig_sig[0] ^ 0xFF]) + orig_sig[1:]
        (self.dist / "SHA256SUMS.sig").write_bytes(bad_sig)
        with self.assertRaises(rs.SigningError):
            rs.verify_release(component="wrapper", dist=self.dist, public_key=self.pub)
        (self.dist / "SHA256SUMS.sig").write_bytes(orig_sig)

        # Tampered asset bytes
        (self.dist / "install.sh").write_bytes(b"#!/bin/sh\necho pwned\n")
        with self.assertRaises(rs.SigningError):
            rs.verify_release(component="wrapper", dist=self.dist, public_key=self.pub)

    def test_rejects_sequence_rollback_component_mismatch_and_wrong_key_pin(self):
        self.sign(sequence=3)
        with self.assertRaises(rs.SigningError):
            rs.verify_release(
                component="wrapper", dist=self.dist, public_key=self.pub, min_sequence=4
            )
        with self.assertRaises(rs.SigningError):
            rs.verify_release(component="codex-ext", dist=self.dist, public_key=self.pub)
        with self.assertRaises(rs.SigningError):
            rs.verify_release(
                component="wrapper",
                dist=self.dist,
                public_key=self.pub,
                expected_key_sha256="0" * 64,
            )

    def test_authorized_key_rotation_succeeds_and_forged_rotation_fails(self):
        priv2, pub2, pub2_sha = gen_ed25519_keypair(self.root, "k2")
        priv3, _, _ = gen_ed25519_keypair(self.root, "k3")

        # Sign release under new key k2 + authorize k2 with old key k1
        self.sign(sequence=6, priv=priv2)
        (self.dist / "release-public-key.pem").write_bytes(pub2.read_bytes())
        rs.sign_key_rotation(
            old_private_key=self.priv,
            new_public_key=self.dist / "release-public-key.pem",
            output_sig=self.dist / "release-public-key.pem.sig",
        )
        res = rs.verify_release(
            component="wrapper",
            dist=self.dist,
            public_key=self.pub,
            min_sequence=6,
            expected_key_sha256=self.pub_sha,
        )
        self.assertTrue(res["rotated"])
        self.assertEqual(res["active_key_sha256"], pub2_sha)

        # Idempotent re-verification when verifier already trusts rotated key pub2
        res_repeat = rs.verify_release(
            component="wrapper",
            dist=self.dist,
            public_key=pub2,
            min_sequence=6,
            expected_key_sha256=pub2_sha,
        )
        self.assertFalse(res_repeat["rotated"])
        self.assertEqual(res_repeat["active_key_sha256"], pub2_sha)

        # Forged rotation signed by unauthorized k3 must fail
        rs.sign_key_rotation(
            old_private_key=priv3,
            new_public_key=self.dist / "release-public-key.pem",
            output_sig=self.dist / "release-public-key.pem.sig",
        )
        with self.assertRaises(rs.SigningError):
            rs.verify_release(component="wrapper", dist=self.dist, public_key=self.pub)

    def test_unsafe_signature_outputs_do_not_modify_target(self):
        target = self.root / "protected"
        target.write_bytes(b"protected")
        for name in ("SHA256SUMS", "SHA256SUMS.sig"):
            output = self.dist / name
            for kind in ("symlink", "dangling"):
                with self.subTest(name=name, kind=kind):
                    if output.exists() or output.is_symlink():
                        output.unlink()
                    output.symlink_to(target if kind == "symlink" else self.root / "absent")
                    with self.assertRaises(rs.SigningError):
                        self.sign()
                    self.assertEqual(target.read_bytes(), b"protected")
                    self.assertFalse((self.root / "absent").exists())
                    output.unlink()

    def test_hardlinked_output_metadata_rejected(self):
        output = self.dist / "SHA256SUMS"
        output.write_bytes(b"protected")
        st = output.stat()
        # Android/Termux prohibits creation of hardlinks. Exercise the rejection
        # predicate with an explicit link-count fixture on that platform.
        with patch.object(Path, "lstat", return_value=SimpleNamespace(st_mode=st.st_mode, st_nlink=2)):
            with self.assertRaises(rs.SigningError):
                rs.check_output(output)
        self.assertEqual(output.read_bytes(), b"protected")
        if hasattr(os, "link"):
            alias = self.root / "alias"
            os.link(output, alias)
            with self.assertRaises(rs.SigningError):
                self.sign()
            self.assertEqual(alias.read_bytes(), b"protected")

    def test_rotation_signature_symlink_rejected(self):
        target = self.root / "protected"
        target.write_bytes(b"protected")
        output = self.root / "rotation.sig"
        output.symlink_to(target)
        with self.assertRaises(rs.SigningError):
            rs.sign_key_rotation(old_private_key=self.priv, new_public_key=self.pub, output_sig=output)
        self.assertEqual(target.read_bytes(), b"protected")

    def test_rejects_symlinked_assets(self):
        real = self.root / "real.sh"
        real.write_bytes(b"#!/bin/sh\nexit 0\n")
        (self.dist / "install.sh").unlink()
        (self.dist / "install.sh").symlink_to(real)
        with self.assertRaises(rs.SigningError):
            self.sign(sequence=1)


if __name__ == "__main__":
    unittest.main()
