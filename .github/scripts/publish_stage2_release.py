#!/usr/bin/env python3
"""Fail-closed signed GitHub Release publisher for Stage 2 standalone components.

Mirrors the safety invariants of `.github/scripts/publish_wrapper_release.py`:
- Signs `SHA256SUMS` + `SHA256SUMS.sig` with Ed25519 and verifies locally before any upload.
- Checks existing GitHub Releases via API (distinguishing 404 from API errors).
- Fails closed if an existing release belongs to a different component (prevents cross-component tag clobbering).
- Fails closed if the existing release's `SHA256SUMS` cannot be downloaded/verified or if `sequence <= previous_sequence`.
- Moves lightweight Git tag refs cleanly on `workflow_dispatch` re-releases (refusing to overwrite annotated tags).
- Performs mandatory post-upload readback verification against the pinned repository public key.
"""
from __future__ import annotations

import argparse
import importlib.util
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HEX_SHA = re.compile(r"^[0-9a-f]{40}$")
MCP_ARCHIVES = frozenset(
    f"termux-{name}-mcp-aarch64-linux-android.tar.gz" for name in ("shell", "codex", "chatgpt")
)


class Stage2PublicationError(RuntimeError):
    pass


def _load_release_sign():
    script = Path(__file__).resolve().with_name("release_sign.py")
    spec = importlib.util.spec_from_file_location("release_sign", script)
    mod = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(mod)
    return mod


release_sign = _load_release_sign()


class Stage2Publisher:
    def __init__(
        self,
        *,
        repo: str,
        tag: str,
        component: str,
        source_sha: str,
        dist: Path,
        tarballs: list[str],
        title: str,
        notes: str,
        sequence: int,
        signing_key: Path,
        public_key: Path,
        prerelease: bool = False,
        runner=None,
        legacy_predecessor_sha256: str | None = None,
    ):
        if not HEX_SHA.fullmatch(source_sha):
            raise Stage2PublicationError(f"invalid source commit SHA: {source_sha!r}")
        if sequence < 1:
            raise Stage2PublicationError(f"sequence must be >= 1, got {sequence}")
        if component == "termux-mcp":
            if len(tarballs) != len(MCP_ARCHIVES) or set(tarballs) != MCP_ARCHIVES:
                raise Stage2PublicationError("termux-mcp requires all three distinct MCP archives")
        elif len(tarballs) != 1:
            raise Stage2PublicationError("a standalone component requires exactly one archive")
        self.repo = repo
        self.tag = tag
        self.component = component
        self.source_sha = source_sha
        self.dist = dist
        self.tarballs = tuple(tarballs)
        self.title = title
        self.notes = notes
        self.sequence = sequence
        self.signing_key = signing_key
        self.public_key = public_key
        self.prerelease = prerelease
        self._runner = runner
        self.legacy_predecessor_sha256 = legacy_predecessor_sha256
        if legacy_predecessor_sha256 is not None:
            archives = (MCP_ARCHIVES if component == "termux-mcp" else
                        {f"{component}-aarch64-linux-android.tar.gz"})
            if (repo != "humtr/codex" or component not in {"chatgpt-provider", "codex-ext", "tunnel-client", "termux-mcp"}
                    or tag != component or set(tarballs) != archives
                    or not release_sign.HEX64_RE.fullmatch(legacy_predecessor_sha256)):
                raise Stage2PublicationError("invalid first-epoch predecessor scope")

    def _run_gh(self, *args: str, allow_404: bool = False) -> str | None:
        argv = ["gh", *args]
        if self._runner is not None:
            res = self._runner(argv)
        else:
            res = subprocess.run(argv, capture_output=True, text=True)
        if res.returncode != 0:
            combined = f"{res.stderr or ''}\n{res.stdout or ''}"
            if allow_404 and ("404" in combined or "Not Found" in combined or "release not found" in combined):
                return None
            raise Stage2PublicationError(
                f"{' '.join(argv[:5])} failed ({res.returncode}): {combined.strip()[:400]}"
            )
        return res.stdout

    def _api_json(self, path: str, *, allow_404: bool = False) -> dict | None:
        raw = self._run_gh("api", f"repos/{self.repo}/{path}", allow_404=allow_404)
        if raw is None:
            return None
        try:
            data = json.loads(raw)
        except (ValueError, TypeError) as exc:
            raise Stage2PublicationError(f"malformed GitHub API JSON for {path}") from exc
        if not isinstance(data, dict):
            raise Stage2PublicationError(f"unexpected GitHub API response type for {path}")
        return data

    def _resolve_tag_commit(self, *, allow_404: bool = False) -> tuple[str, str] | None:
        ref = self._api_json(f"git/ref/tags/{self.tag}", allow_404=allow_404)
        if ref is None:
            return None
        obj = ref.get("object", {})
        root_type = obj.get("type", "")
        for _ in range(5):
            kind, sha = obj.get("type"), obj.get("sha", "")
            if not HEX_SHA.fullmatch(sha):
                raise Stage2PublicationError(f"tag ref contains malformed SHA: {sha!r}")
            if kind == "commit":
                return sha, root_type
            if kind != "tag":
                raise Stage2PublicationError(f"unsupported Git tag object type: {kind!r}")
            tag_obj = self._api_json(f"git/tags/{sha}")
            assert tag_obj is not None
            obj = tag_obj.get("object", {})
        raise Stage2PublicationError("annotated tag chain exceeded max depth")

    def enforce_existing_release_guards(self, existing: dict, current_ref=None) -> None:
        if self.legacy_predecessor_sha256 is not None:
            if current_ref is None:
                raise Stage2PublicationError("legacy predecessor ref absent")
            names = {"SHA256SUMS", "SHA256SUMS.sig", *self.tarballs,
                     *(name + ".sha256" for name in self.tarballs)}
            snapshot = release_sign._release_asset_identity(existing, names, self.tag)
            with tempfile.TemporaryDirectory(prefix="stage2-legacy-predecessor-") as tmp:
                for name in sorted(names):
                    self._run_gh("release", "download", self.tag, "--repo", self.repo,
                                 "--pattern", name, "--dir", tmp)
                release_sign._verify_legacy_predecessor(
                    "openssl", self.public_key, Path(tmp),
                    manifest_sha256=self.legacy_predecessor_sha256,
                    component=self.component, commit=current_ref[0], files=self.tarballs,
                    successor_sequence=self.sequence)
                release_sign._check_release_asset_bytes(Path(tmp), snapshot)
            if (self._resolve_tag_commit() != current_ref
                    or release_sign._release_asset_identity(
                        self._api_json(f"releases/tags/{self.tag}"), names, self.tag) != snapshot):
                raise Stage2PublicationError("legacy predecessor changed before effect")
            return
        asset_names = [a.get("name") for a in existing.get("assets", [])]
        if any(asset_names.count(name) != 1 for name in ("SHA256SUMS", "SHA256SUMS.sig")):
            raise Stage2PublicationError(
                f"existing release '{self.tag}' is missing SHA256SUMS/signature or has duplicates; refusing to clobber unverified release"
            )
        with tempfile.TemporaryDirectory(prefix="stage2-prev-seq-") as tmp:
            self._run_gh(
                "release",
                "download",
                self.tag,
                "--repo",
                self.repo,
                "--pattern",
                "SHA256SUMS",
                "--dir",
                tmp,
            )
            sums_path = Path(tmp) / "SHA256SUMS"
            if not sums_path.is_file() or sums_path.is_symlink():
                raise Stage2PublicationError("failed to read downloaded existing SHA256SUMS")
            self._run_gh("release", "download", self.tag, "--repo", self.repo,
                         "--pattern", "SHA256SUMS.sig", "--dir", tmp)
            try:
                prev = release_sign.verify_manifest("openssl", self.public_key, Path(tmp))
            except release_sign.SigningError as exc:
                raise Stage2PublicationError(
                    f"existing release SHA256SUMS is invalid: {exc}"
                ) from exc
            if prev["component"] != self.component:
                raise Stage2PublicationError(
                    f"refusing cross-component tag clobber: tag '{self.tag}' belongs to "
                    f"component '{prev['component']}', expected '{self.component}'"
                )
            if self.sequence <= prev["sequence"]:
                raise Stage2PublicationError(
                    f"{self.component} sequence {self.sequence} must exceed published sequence {prev['sequence']}"
                )

    def publish(self) -> None:
        assets = []
        for tarball in self.tarballs:
            release_sign.validate_filename(tarball)
            tar_path = self.dist / tarball
            sha_path = self.dist / f"{tarball}.sha256"
            if not tar_path.is_file() or not sha_path.is_file():
                raise Stage2PublicationError(f"missing release artifacts for {tarball} in {self.dist}")
            expected_checksum = f"{release_sign.sha256_file(tar_path)}  {tarball}\n".encode("ascii")
            if release_sign.require_regular(sha_path, "archive checksum", 1024) != expected_checksum:
                raise Stage2PublicationError(f"archive checksum mismatch for {tarball}")
            assets.extend((str(tar_path), str(sha_path)))

        # 1. Sign and locally verify BEFORE touching GitHub.
        release_sign.sign_release(
            component=self.component,
            sequence=self.sequence,
            commit=self.source_sha,
            dist=self.dist,
            files=list(self.tarballs),
            private_key=self.signing_key,
        )
        release_sign.verify_release(
            component=self.component,
            dist=self.dist,
            public_key=self.public_key,
            min_sequence=self.sequence,
        )

        assets.extend((str(self.dist / "SHA256SUMS"), str(self.dist / "SHA256SUMS.sig")))

        expected = {Path(path).name: release_sign.sha256_file(Path(path)) for path in assets}

        # 2. Check existing release & tag ref fail-closed.
        existing = self._api_json(f"releases/tags/{self.tag}", allow_404=True)
        current_ref = self._resolve_tag_commit(allow_404=True)

        if self.legacy_predecessor_sha256 is not None and existing is None:
            raise Stage2PublicationError("explicit legacy predecessor missing")
        if existing is not None:
            self.enforce_existing_release_guards(existing, current_ref)
            if current_ref is None:
                raise Stage2PublicationError(f"existing release '{self.tag}' has no Git tag ref")
            if current_ref[0] != self.source_sha:
                if current_ref[1] != "commit":
                    raise Stage2PublicationError(
                        f"annotated tag '{self.tag}' targets {current_ref[0]}; refusing overwrite"
                    )
                self._run_gh(
                    "api",
                    "-X",
                    "PATCH",
                    f"repos/{self.repo}/git/refs/tags/{self.tag}",
                    "-f",
                    f"sha={self.source_sha}",
                    "-F",
                    "force=true",
                )
            if self.legacy_predecessor_sha256 is not None:
                observed_ref = self._resolve_tag_commit()
                if observed_ref is None or observed_ref[0] != self.source_sha:
                    raise Stage2PublicationError("successor ref not established before upload")
            self._run_gh("release", "upload", self.tag, *assets, "--repo", self.repo, "--clobber")
            edit_args = [
                "release",
                "edit",
                self.tag,
                "--repo",
                self.repo,
                "--target",
                self.source_sha,
                "--notes",
                self.notes,
                "--prerelease" if self.prerelease else "--prerelease=false",
            ]
            self._run_gh(*edit_args)
        else:
            if current_ref is not None and current_ref[0] != self.source_sha:
                raise Stage2PublicationError(
                    f"unpublished existing tag '{self.tag}' targets {current_ref[0]} != {self.source_sha}"
                )
            create_args = [
                "release",
                "create",
                self.tag,
                *assets,
                "--repo",
                self.repo,
                "--target",
                self.source_sha,
                "--title",
                self.title,
                "--notes",
                self.notes,
            ]
            if self.prerelease:
                create_args.append("--prerelease")
            self._run_gh(*create_args)

        # 3. Verify peeled tag ref & mandatory post-upload signed readback.
        verified_ref = self._resolve_tag_commit(allow_404=False)
        if not verified_ref or verified_ref[0] != self.source_sha:
            raise Stage2PublicationError(
                f"post-publish tag commit mismatch: expected {self.source_sha}, got {verified_ref}"
            )
        readback_snapshot = None
        if self.legacy_predecessor_sha256 is not None:
            readback_snapshot = release_sign._release_asset_identity(
                self._api_json(f"releases/tags/{self.tag}"), expected, self.tag)
            if readback_snapshot[0] != existing["id"]:
                raise Stage2PublicationError("release identity changed")
        with tempfile.TemporaryDirectory(prefix="stage2-readback-") as rb:
            for name in expected:
                self._run_gh(
                    "release",
                    "download",
                    self.tag,
                    "--repo",
                    self.repo,
                    "--pattern",
                    name,
                    "--dir",
                    rb,
                )
            observed = release_sign.verify_release(
                component=self.component,
                dist=Path(rb),
                public_key=self.public_key,
                min_sequence=self.sequence,
            )
            if (observed["commit"] != self.source_sha or observed["sequence"] != self.sequence
                    or observed["files"] != {name: expected[name] for name in self.tarballs}):
                raise Stage2PublicationError("signed readback identity mismatch")
            if readback_snapshot is not None:
                release_sign._check_release_asset_bytes(Path(rb), readback_snapshot)
            for name, digest in expected.items():
                if release_sign.sha256_file(Path(rb) / name) != digest:
                    raise Stage2PublicationError(f"readback asset bytes differ: {name}")
        release = self._api_json(f"releases/tags/{self.tag}")
        if release.get("tag_name") != self.tag:
            raise Stage2PublicationError("readback release tag mismatch")
        names = [a.get("name") for a in release.get("assets", [])]
        if len(names) != len(expected) or set(names) != set(expected):
            raise Stage2PublicationError("readback asset set mismatch")
        if (readback_snapshot is not None and release_sign._release_asset_identity(
                release, expected, self.tag) != readback_snapshot):
            raise Stage2PublicationError("release assets changed during readback")
        if self._resolve_tag_commit() != verified_ref:
            raise Stage2PublicationError("tag changed during readback")
        print(
            f"STAGE2_RELEASE_VERIFIED component={self.component} tag={self.tag} "
            f"commit={self.source_sha} sequence={self.sequence}"
        )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--component", required=True)
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--dist", type=Path, required=True)
    parser.add_argument("--tarball", required=True, nargs="+")
    parser.add_argument("--title", required=True)
    parser.add_argument("--notes", required=True)
    parser.add_argument("--sequence", type=int, required=True)
    parser.add_argument("--signing-key", type=Path, required=True)
    parser.add_argument("--public-key", type=Path, required=True)
    parser.add_argument("--prerelease", action="store_true")
    parser.add_argument("--legacy-predecessor-sha256")
    args = parser.parse_args(argv)
    try:
        Stage2Publisher(
            repo=args.repo,
            tag=args.tag,
            component=args.component,
            source_sha=args.source_sha,
            dist=args.dist,
            tarballs=args.tarball,
            title=args.title,
            notes=args.notes,
            sequence=args.sequence,
            signing_key=args.signing_key,
            public_key=args.public_key,
            prerelease=args.prerelease,
            legacy_predecessor_sha256=args.legacy_predecessor_sha256,
        ).publish()
        return 0
    except (Stage2PublicationError, release_sign.SigningError, OSError) as err:
        print(f"stage2 release: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
