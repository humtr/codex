#!/usr/bin/env python3
"""Exercise the installed artifact consumer on exact package bytes, with a fixture key."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

from release_sign import sign_release

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from scripts import runit_service as rs


def check_archive(archive: Path, component: str, commit: str) -> dict:
    binary = rs.RELEASE_COMPONENTS[component]
    tag = "termux-mcp" if binary in rs.MCP_BUNDLE_COMPONENTS else binary
    name = f"{binary}-aarch64-linux-android.tar.gz"
    if archive.name != name:
        raise ValueError(f"expected {name}")
    sidecar = archive.with_name(name + ".sha256")
    before = (rs.sha256_file(archive), rs.sha256_file(sidecar))
    if archive.stat().st_size > 67108864 or rs.read_checksums(sidecar) != {name: before[0]}:
        raise ValueError("package archive/sidecar mismatch")

    with tempfile.TemporaryDirectory(prefix="component-consumer-") as temp:
        fixture = Path(temp).resolve()
        home = fixture / "home"
        stage = fixture / "generation"
        stage.mkdir(mode=0o700)
        # Only this private disposable staging directory is extracted. No
        # executable from the package is run. The actual consumer below owns
        # canonical member, signature, and extracted inventory acceptance.
        count = total = 0
        with tarfile.open(archive, "r:gz") as tf:
            for member in tf:
                count += 1
                total += member.size
                if (count > 4096 or total > 268435456 or member.size < 0
                        or member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE, tarfile.DIRTYPE)
                        or member.linkname or member.sparse is not None):
                    raise ValueError("unsafe fixture extraction")
                tf.extract(member, path=stage, filter="data")
        signed = stage / "signed"
        signed.mkdir(mode=0o700)
        shutil.copyfile(archive, signed / name)
        shutil.copyfile(sidecar, signed / sidecar.name)
        key = fixture / "fixture-private.pem"
        trust = home / ".local/lib/codex/wrapper/release-public-key.pem"
        trust.parent.mkdir(parents=True, mode=0o700)
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(key)],
                       check=True, capture_output=True)
        subprocess.run(["openssl", "pkey", "-in", str(key), "-pubout", "-out", str(trust)],
                       check=True, capture_output=True)
        shutil.copyfile(trust, signed / trust.name)
        sign_release(component=tag, sequence=1, commit=commit, dist=signed,
                     files=[name], private_key=key)
        main = stage / binary
        if main.exists() or main.is_symlink():
            raise ValueError("package contains reserved public binary path")
        shutil.copyfile(stage / "bin" / binary, main)
        main.chmod(0o700)
        result = rs.artifact_identity(home, stage, component, binary)
        if (result["sequence"] != 1 or result["commit"] != commit
                or result["archive"] != before[0]
                or result["binary"] != rs.sha256_file(main)):
            raise ValueError("consumer identity mismatch")
    if (rs.sha256_file(archive), rs.sha256_file(sidecar)) != before:
        raise ValueError("package input changed")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("--component", choices=sorted(rs.RELEASE_COMPONENTS), required=True)
    parser.add_argument("--commit", required=True)
    args = parser.parse_args()
    print(json.dumps(check_archive(args.archive, args.component, args.commit), sort_keys=True))


if __name__ == "__main__":
    main()
