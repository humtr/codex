#!/usr/bin/env python3
"""Focused pre-major owned contract regression gate.

This is deliberately a guard for the known identifier families, not a
substitute for review of all new semantic contracts. The explicit exceptions
are fixed retry identity-domain bytes and the exact already-issued signed
artifact grammar, never an alternate compatibility read path.
"""
from collections import Counter
from pathlib import Path
import re
import subprocess

ROOT = Path(__file__).resolve().parents[2]
OWNED = re.compile(
    r"(?<![A-Za-z0-9_-])(?:codex|termux|chatgpt|control-user|retired-signed)"
    r"[a-z0-9_-]*[-_]v[0-9]+(?![A-Za-z0-9_-])|\b(?:schema_version|format_version)\b"
)
# Stable retry-domain bytes and the sole authenticated, already-issued signed
# manifest grammar are fixed external identities, not pre-major schema families.
# Exact file/token/count only: no old-format or additional reader is exempt.
IDENTITY_BYTES = {
    ("providers/chatgpt/src/control.rs", "control-user-v1"): 1,
    (".github/scripts/release_sign.py", "codex-release-sums-v2"): 1,
    ("install.sh", "codex-release-sums-v2"): 1,
    ("scripts/runit_service.py", "codex-release-sums-v2"): 1,
}
RETIRED_ENTRY = re.compile(
    r"retire-legacy|retire-install|legacy_predecessor_sha256|allow_unsigned_migration"
    r"|--runner-component|--runner-binary|mcp\.stdio-send-initialized-notification"
)


def violations(path: str, text: str) -> list[str]:
    return [f"{path}: {token} ({count} > {IDENTITY_BYTES.get((path, token), 0)})"
            for token, count in sorted(Counter(OWNED.findall(text) + RETIRED_ENTRY.findall(text)).items())
            if count > IDENTITY_BYTES.get((path, token), 0)]


def main() -> None:
    # Positive/negative guard controls; upstream /v1, package semver and
    # actual monotonic anti-rollback sequences are not owned schemas.
    assert not violations("new.rs", '"/v1/models" "0.1.0" "project_v2" sequence')
    assert violations("new.rs", '"codex-contract-v2"')
    assert violations("new.rs", 'schema_version: 2')
    for path in (".github/scripts/release_sign.py", "install.sh", "scripts/runit_service.py"):
        assert not violations(path, '"codex-release-sums-v2"')
        assert violations(path, '"codex-release-sums-v2" "codex-release-sums-v2"')
        assert violations(path, '"codex-release-sums-v1"')
        assert violations(path, '"codex-release-sums-v3"')
    assert violations("new.rs", '"codex-release-sums-v2"')
    errors = []
    for path in subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0"):
        p = Path(path)
        if (not path or p.suffix not in (".rs", ".py", ".sh", ".json", ".yml", ".yaml", ".js")
                or "/archive/" in path or "/tests/" in path
                or p.name.startswith("test_") or p.name == Path(__file__).name):
            continue
        errors.extend(violations(path, (ROOT / p).read_text()))
    if errors:
        raise SystemExit("\n".join(errors))
    print("Owned contract identifier regression guard passed.")


if __name__ == "__main__":
    main()
