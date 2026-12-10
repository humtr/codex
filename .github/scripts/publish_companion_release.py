#!/usr/bin/env python3
"""Fail-closed signed GitHub Release publisher for standalone Companion Components.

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
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import zipfile

HEX_SHA = re.compile(r"^[0-9a-f]{40}$")
COMPONENTS = frozenset({
    "chatgpt-provider", "codex-ext", "tunnel-client",
    "termux-shell-mcp", "termux-codex-mcp", "termux-chatgpt-mcp",
})


class CompanionPublicationError(RuntimeError):
    pass


def _load_release_sign():
    script = Path(__file__).resolve().with_name("release_sign.py")
    spec = importlib.util.spec_from_file_location("release_sign", script)
    mod = importlib.util.module_from_spec(spec)
    assert spec and spec.loader
    spec.loader.exec_module(mod)
    return mod


release_sign = _load_release_sign()


class CompanionPublisher:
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
    ):
        if not HEX_SHA.fullmatch(source_sha):
            raise CompanionPublicationError(f"invalid source commit SHA: {source_sha!r}")
        if sequence < 1:
            raise CompanionPublicationError(f"sequence must be >= 1, got {sequence}")
        if component not in COMPONENTS or tag != component:
            raise CompanionPublicationError("canonical component tag required")
        if tarballs != [f"{component}-aarch64-linux-android.tar.gz"]:
            raise CompanionPublicationError("exact singleton component archive required")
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
            raise CompanionPublicationError(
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
            raise CompanionPublicationError(f"malformed GitHub API JSON for {path}") from exc
        if not isinstance(data, dict):
            raise CompanionPublicationError(f"unexpected GitHub API response type for {path}")
        return data

    def _resolve_tag_commit(self, *, allow_404: bool = False) -> tuple[str, str, str] | None:
        ref = self._api_json(f"git/ref/tags/{self.tag}", allow_404=allow_404)
        if ref is None:
            return None
        obj = ref.get("object", {})
        root_type = obj.get("type", "")
        for _ in range(5):
            kind, sha = obj.get("type"), obj.get("sha", "")
            if not HEX_SHA.fullmatch(sha):
                raise CompanionPublicationError(f"tag ref contains malformed SHA: {sha!r}")
            if kind == "commit":
                return sha, root_type, ref["object"].get("sha")
            if kind != "tag":
                raise CompanionPublicationError(f"unsupported Git tag object type: {kind!r}")
            tag_obj = self._api_json(f"git/tags/{sha}")
            assert tag_obj is not None
            obj = tag_obj.get("object", {})
        raise CompanionPublicationError("annotated tag chain exceeded max depth")

    def enforce_existing_release_guards(self, existing: dict, current_ref) -> None:
        try:
            release_sign._authenticate_predecessor(
                "openssl", self.public_key, existing=existing, ref=current_ref,
                tag=self.tag, component=self.component, files=self.tarballs,
                successor_sequence=self.sequence,
                download=lambda name, tmp: self._run_gh(
                    "release", "download", self.tag, "--repo", self.repo,
                    "--pattern", name, "--dir", tmp),
                read_ref=self._resolve_tag_commit,
                read_release=lambda: self._api_json(f"releases/tags/{self.tag}"))
        except release_sign.SigningError as exc:
            raise CompanionPublicationError(f"existing signed predecessor invalid: {exc}") from exc

    def publish(self) -> None:
        assets = []
        for tarball in self.tarballs:
            release_sign.validate_filename(tarball)
            tar_path = self.dist / tarball
            sha_path = self.dist / f"{tarball}.sha256"
            if not tar_path.is_file() or not sha_path.is_file():
                raise CompanionPublicationError(f"missing release artifacts for {tarball} in {self.dist}")
            expected_checksum = f"{release_sign.sha256_file(tar_path)}  {tarball}\n".encode("ascii")
            if release_sign.require_regular(sha_path, "archive checksum", 1024) != expected_checksum:
                raise CompanionPublicationError(f"archive checksum mismatch for {tarball}")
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

        if existing is not None:
            self.enforce_existing_release_guards(existing, current_ref)
            if current_ref is None:
                raise CompanionPublicationError(f"existing release '{self.tag}' has no Git tag ref")
            if current_ref[0] != self.source_sha:
                if current_ref[1] != "commit":
                    raise CompanionPublicationError(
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
            observed_ref = self._resolve_tag_commit()
            if observed_ref is None or observed_ref[0] != self.source_sha:
                raise CompanionPublicationError("successor ref not established before upload")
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
                raise CompanionPublicationError(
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
            raise CompanionPublicationError(
                f"post-publish tag commit mismatch: expected {self.source_sha}, got {verified_ref}"
            )
        readback_snapshot = release_sign._release_asset_identity(
            self._api_json(f"releases/tags/{self.tag}"), expected, self.tag)
        if existing is not None and readback_snapshot[0] != existing["id"]:
            raise CompanionPublicationError("release identity changed")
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
                raise CompanionPublicationError("signed readback identity mismatch")
            for name, digest in expected.items():
                if release_sign.sha256_file(Path(rb) / name) != digest:
                    raise CompanionPublicationError(f"readback asset bytes differ: {name}")
            release_sign._check_release_asset_bytes(Path(rb), readback_snapshot)
        release = self._api_json(f"releases/tags/{self.tag}")
        if release.get("tag_name") != self.tag:
            raise CompanionPublicationError("readback release tag mismatch")
        names = [a.get("name") for a in release.get("assets", [])]
        if len(names) != len(expected) or set(names) != set(expected):
            raise CompanionPublicationError("readback asset set mismatch")
        if release_sign._release_asset_identity(release, expected, self.tag) != readback_snapshot:
            raise CompanionPublicationError("release assets changed during readback")
        if self._resolve_tag_commit() != verified_ref:
            raise CompanionPublicationError("tag changed during readback")
        print(
            f"STAGE2_RELEASE_VERIFIED component={self.component} tag={self.tag} "
            f"commit={self.source_sha} sequence={self.sequence}"
        )


PROVIDER_STAGE_SUBJECT = "chatgpt-provider-staging"
PROVIDER_ARCHIVE = "chatgpt-provider-aarch64-linux-android.tar.gz"
STAGE_LIMITS = {
    PROVIDER_ARCHIVE: 64 * 1024 * 1024,
    f"{PROVIDER_ARCHIVE}.sha256": 1024,
    "SHA256SUMS": release_sign.MAX_SUMS_BYTES,
    "SHA256SUMS.sig": 64,
}


def provider_stage_name(source_sha: str, sequence: int) -> str:
    if not HEX_SHA.fullmatch(source_sha) or sequence < 1:
        raise CompanionPublicationError("staging needs a full commit SHA and positive sequence")
    return f"{PROVIDER_STAGE_SUBJECT}-{source_sha}-{sequence}.zip"


def require_separate_stage_key(
    public_key: Path, production_key: Path, *, signing_key: Path | None = None,
) -> None:
    def identity(key: Path) -> bytes:
        release_sign.require_regular(key, "public key", release_sign.MAX_PUBKEY_BYTES)
        return release_sign.run_openssl(
            "openssl", ["pkey", "-pubin", "-in", str(key), "-outform", "DER"], "read key identity")

    stage_identity = identity(public_key)
    if stage_identity == identity(production_key):
        raise CompanionPublicationError("staging and production trust keys must differ")
    if signing_key is not None:
        # Deliberately no private key copy in the artifact store. The runner must
        # own the supplied key path and keep its bytes stable for this invocation.
        release_sign.require_regular(signing_key, "staging signing key", release_sign.MAX_PUBKEY_BYTES)
        signer_identity = release_sign.run_openssl(
            "openssl", ["pkey", "-in", str(signing_key), "-pubout", "-outform", "DER"],
            "derive staging signing key identity",
        )
        if signer_identity != stage_identity:
            raise CompanionPublicationError("staging private key does not match the staging public key")


def verify_provider_stage(
    bundle: Path, *, source_sha: str, sequence: int, public_key: Path, production_key: Path,
) -> dict:
    provider_stage_name(source_sha, sequence)
    require_separate_stage_key(public_key, production_key)
    if (bundle.is_symlink() or not bundle.is_file()
            or bundle.stat().st_size > sum(STAGE_LIMITS.values()) + 8192):
        raise CompanionPublicationError("staging bundle must be regular and bounded")
    with tempfile.TemporaryDirectory(prefix="provider-stage-check-") as tmp:
        dist = Path(tmp)
        try:
            with zipfile.ZipFile(bundle) as zf:
                entries = zf.infolist()
                if len(entries) != len(STAGE_LIMITS) or {e.filename for e in entries} != set(STAGE_LIMITS):
                    raise CompanionPublicationError("staging bundle must contain exactly the four expected files")
                for entry in entries:
                    if (entry.compress_type != zipfile.ZIP_STORED
                            or entry.file_size > STAGE_LIMITS[entry.filename]):
                        raise CompanionPublicationError(f"invalid staging file size/encoding: {entry.filename}")
                    # Fixed local paths, not general ZIP extraction.
                    (dist / entry.filename).write_bytes(zf.read(entry))
        except (zipfile.BadZipFile, RuntimeError) as exc:
            if isinstance(exc, CompanionPublicationError):
                raise
            raise CompanionPublicationError("invalid staging ZIP") from exc
        identity = release_sign.verify_release(
            component=PROVIDER_STAGE_SUBJECT, dist=dist, public_key=public_key, min_sequence=sequence)
        checksum = (dist / f"{PROVIDER_ARCHIVE}.sha256").read_bytes()
        if (identity["commit"] != source_sha or identity["sequence"] != sequence
                or set(identity["files"]) != {PROVIDER_ARCHIVE}
                or checksum != f"{identity['files'][PROVIDER_ARCHIVE]}  {PROVIDER_ARCHIVE}\n".encode("ascii")):
            raise CompanionPublicationError("staging commit, sequence or checksum identity mismatch")
        return identity


def stage_provider(
    dist: Path, store: Path, *, source_sha: str, sequence: int, signing_key: Path,
    public_key: Path, production_key: Path,
) -> Path:
    name = provider_stage_name(source_sha, sequence)
    if sys.platform != "linux" or not callable(getattr(os, "link", None)):
        raise CompanionPublicationError("staging output requires Linux with hard-link support")
    if store.is_symlink() or not store.is_dir():
        raise CompanionPublicationError("staging store must be an isolated real directory")
    require_separate_stage_key(public_key, production_key, signing_key=signing_key)
    final = store / name
    # Only this attempt's scratch is cleaned. Commit one file without replacing anything.
    with tempfile.TemporaryDirectory(prefix=".provider-stage-", dir=store) as tmp:
        tmp = Path(tmp)
        # Same store filesystem, before signing. Actual commit can still fail
        # later (for example if the output directory changes).
        probe, probe_link = tmp / ".link-probe", tmp / ".link-probe-target"
        probe.touch(exist_ok=False)
        try:
            os.link(probe, probe_link, follow_symlinks=False)
        except (OSError, NotImplementedError) as exc:
            raise CompanionPublicationError(f"staging filesystem hard-link preflight failed: {exc}") from exc
        probe_link.unlink()
        probe.unlink()
        for member in (PROVIDER_ARCHIVE, f"{PROVIDER_ARCHIVE}.sha256"):
            (tmp / member).write_bytes(release_sign.require_regular(
                dist / member, "staging input", STAGE_LIMITS[member]))
        release_sign.sign_release(
            component=PROVIDER_STAGE_SUBJECT, sequence=sequence, commit=source_sha,
            dist=tmp, files=[PROVIDER_ARCHIVE], private_key=signing_key)
        pending = tmp / name
        with zipfile.ZipFile(pending, "x", compression=zipfile.ZIP_STORED) as zf:
            for member in STAGE_LIMITS:
                zf.writestr(zipfile.ZipInfo(member), (tmp / member).read_bytes())
        args = dict(source_sha=source_sha, sequence=sequence, public_key=public_key, production_key=production_key)
        verify_provider_stage(pending, **args)
        try:
            os.link(pending, final, follow_symlinks=False)
        except FileExistsError:
            # A retry may observe a complete exact artifact, but cannot overwrite it.
            verify_provider_stage(final, **args)
            with zipfile.ZipFile(pending) as new, zipfile.ZipFile(final) as old:
                if any(new.read(member) != old.read(member) for member in STAGE_LIMITS):
                    raise CompanionPublicationError("staging slot already holds a different artifact")
        except (OSError, NotImplementedError) as exc:
            raise CompanionPublicationError(f"staging final hard-link commit failed: {exc}") from exc
        verify_provider_stage(final, **args)
    return final


def stage_main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description="Prepare or verify a non-production Provider staging bundle")
    parser.add_argument("action", choices=("stage-provider", "verify-provider-stage"))
    parser.add_argument("--source-sha", required=True)
    parser.add_argument("--sequence", required=True, type=int)
    parser.add_argument("--stage-public-key", required=True, type=Path)
    parser.add_argument("--production-public-key", required=True, type=Path)
    values = ("--dist", "--store", "--stage-signing-key") if argv[0] == "stage-provider" else ("--bundle",)
    for opt in values:
        parser.add_argument(opt, required=True, type=Path)
    args = parser.parse_args(argv)
    kw = dict(source_sha=args.source_sha, sequence=args.sequence, public_key=args.stage_public_key,
              production_key=args.production_public_key)
    if args.action == "stage-provider":
        path = stage_provider(args.dist, args.store, signing_key=args.stage_signing_key, **kw)
        print(f"{path.name} sha256:{release_sign.sha256_file(path)}")
    else:
        print(json.dumps(verify_provider_stage(args.bundle, **kw), sort_keys=True))
    return 0


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv and argv[0] in ("stage-provider", "verify-provider-stage"):
        try:
            return stage_main(argv)
        except (CompanionPublicationError, release_sign.SigningError, OSError) as err:
            print(f"provider staging: {err}", file=sys.stderr)
            return 1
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
    args = parser.parse_args(argv)
    try:
        CompanionPublisher(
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
        ).publish()
        return 0
    except (CompanionPublicationError, release_sign.SigningError, OSError) as err:
        print(f"stage2 release: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
