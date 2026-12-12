#!/usr/bin/env python3
"""Mechanically enforce repository architecture, decoupling, and hygiene invariants.

Replaces unstructured prose rules from AGENTS.md, SPEC.md, ARCHITECTURE.md, and
docs/spec/* with deterministic CI checks:
  1. Standalone Wrapper workspace scope & libc-only dependency boundary.
  2. companion independent workspaces & 3-MCP fault-isolation dependency graph.
  3. Wrapper runtime prohibitions (zero companion coupling, zero bwrap, FD 34 base config).
  4. Zero hardcoded user-account home paths in production code.
  5. Retired paths/architectures permanently fenced (contrib/codex-account, local-tools, DDPE).
  6. Runtime companion XDG namespace hygiene (no ~/.cache runtime state).
  7. Repository hygiene (no committed HANDOFF.md; release-bundled README.md & SPEC.md present).
"""
from __future__ import annotations

from pathlib import Path
import re
import subprocess
import tomllib

from cargo_dependencies import dependencies

ROOT = Path(__file__).resolve().parents[2]

WRAPPER_WORKSPACE_MEMBERS = ["crates/wrapper", "crates/release-builder"]
WRAPPER_LOCK_PACKAGES = ["codex", "codex-release-builder", "libc"]

COMPANION_WORKSPACES = (
    "crates/codex-daemon-client",
    "crates/codex-ext",
    "crates/mcp-kit",
    "mcp/termux-shell",
    "mcp/termux-codex",
    "mcp/termux-chatgpt",
    "providers/chatgpt",
)

# Authoritative cross-component dependency allowlist (Cargo path deps + #[path = ...] includes).
ALLOWED_CROSS_EDGES: dict[str, set[str]] = {
    "crates/wrapper": {"crates/release-builder"},
    "crates/release-builder": set(),
    "crates/mcp-kit": set(),
    "crates/codex-daemon-client": set(),
    "crates/codex-ext": {"crates/codex-daemon-client", "crates/loopback_http.rs"},
    "mcp/termux-shell": {"crates/mcp-kit"},
    "mcp/termux-codex": {"crates/mcp-kit", "crates/codex-daemon-client"},
    "mcp/termux-chatgpt": {
        "crates/mcp-kit",
        "crates/loopback_http.rs",
        "providers/chatgpt/src/chatgpt_control.rs",
    },
    "providers/chatgpt": {"crates/codex-daemon-client", "crates/loopback_http.rs"},
}

WRAPPER_FORBIDDEN_REFS = re.compile(
    r"\b(?:bwrap|chatgpt-provider|tunnel-client|termux-shell-mcp|termux-codex-mcp|termux-chatgpt-mcp)\b"
)
HARDCODED_HOME = re.compile(
    r"/data/data/com\.termux/files/home\b|/home/[A-Za-z0-9._-]+/|/Users/[A-Za-z0-9._-]+/"
)
RETIRED_ARCHITECTURE = re.compile(
    r"contrib/codex-account|\b(?:local_function_names|local_function_signatures|DDPE|shared_server|update-index-base|asset-map\.json)\b"
)
COMPANION_RUNTIME_CACHE = re.compile(r"['\"][^'\"]*\.cache/codex|XDG_CACHE_HOME")
MCP_FORBIDDEN_ANNOTATION = re.compile(
    r'"readOnlyHint"\s*:\s*false|\bnew_effectful\b|\bdestructiveHint"\s*:\s*true|\bopenWorldHint"\s*:\s*true'
)
HARDCODED_UPSTREAM_VERSION = re.compile(r"\b0\.1[0-9]{2}(?:\.[0-9]+)?\b")

AGENTS_MAX_BYTES = 1024
HYGIENE_SUFFIXES = (".rs", ".py", ".sh", ".yml", ".md")

EXPECTED_FD34_CONFIG = (
    '# codex-termux-wrapper\\nsandbox_mode = \\"danger-full-access\\"\\n'
    'mcp_oauth_credentials_store = \\"file\\"\\n'
)


def strip_rust_cfg_test(source: str) -> str:
    """Return Rust source truncated before the top-level #[cfg(test)] mod block."""
    match = re.search(
        r"^#\[cfg\(test\)\]\s*(?:\n#\[[^\]]+\]\s*)*\n(?:pub\s+)?mod\s+",
        source,
        re.M,
    )
    return source[: match.start()] if match else source


def strip_line_comments(source: str, suffix: str) -> str:
    """Strip single-line comments so docstrings explaining exclusions do not trip guards."""
    prefix = "//" if suffix in (".rs", ".js", ".mjs") else "#"
    lines = []
    for line in source.splitlines():
        if line.lstrip().startswith(prefix):
            lines.append("")
        else:
            lines.append(line)
    return "\n".join(lines)


def is_production_source(rel: str) -> bool:
    p = Path(rel)
    if p.suffix not in (".rs", ".py", ".sh", ".js", ".mjs"):
        return False
    if "/archive/" in rel or "/tests/" in rel or p.name.startswith("test_"):
        return False
    if rel.startswith(".github/scripts/") or p.name == "tests.rs" or p.name.endswith("_tests.rs"):
        return False
    return True


def check_workspaces(root: Path, tracked: set[str]) -> list[str]:
    errors: list[str] = []

    root_cargo = tomllib.loads((root / "Cargo.toml").read_text())
    members = root_cargo.get("workspace", {}).get("members")
    if members != WRAPPER_WORKSPACE_MEMBERS:
        errors.append(
            f"Cargo.toml: workspace.members must be {WRAPPER_WORKSPACE_MEMBERS}, got {members}"
        )

    root_lock = tomllib.loads((root / "Cargo.lock").read_text())
    pkg_names = sorted(pkg["name"] for pkg in root_lock.get("package", []))
    if pkg_names != WRAPPER_LOCK_PACKAGES:
        errors.append(
            f"Cargo.lock: packages must be strictly {WRAPPER_LOCK_PACKAGES}, got {pkg_names}"
        )

    for component, required in (("crates/wrapper", {"codex-release-builder", "libc"}),
                                ("crates/release-builder", {"libc"})):
        rel = f"{component}/Cargo.toml"
        deps = list(dependencies(root / rel, root))
        base = {d.package for d in deps if not d.targeted and d.kind == "dependencies"}
        if base != required:
            errors.append(f"{rel}: dependencies must be {sorted(required)}, got {sorted(base)}")
        for dep in deps:
            if dep.kind != "dependencies" or dep.package not in required:
                errors.append(f"{rel}: unexpected {dep.kind} entry {dep.package!r}")

    for ws_dir in COMPANION_WORKSPACES:
        manifest_rel = f"{ws_dir}/Cargo.toml"
        lock_rel = f"{ws_dir}/Cargo.lock"
        if manifest_rel not in tracked:
            errors.append(f"{manifest_rel}: missing tracked companion Cargo.toml")
            continue
        if lock_rel not in tracked:
            errors.append(f"{lock_rel}: missing tracked independent companion Cargo.lock")
        cargo = tomllib.loads((root / manifest_rel).read_text())
        if "workspace" not in cargo:
            errors.append(f"{manifest_rel}: companion crate must declare its own [workspace]")
        for dep in dependencies(root / manifest_rel, root):
            if dep.package in ("codex", "codex-release-builder"):
                errors.append(f"{manifest_rel}: companion crate must not depend on wrapper crate {dep.package}")

    return errors


def check_dependency_graph(root: Path, tracked: set[str]) -> list[str]:
    errors: list[str] = []
    for comp, allowed in ALLOWED_CROSS_EDGES.items():
        manifest = root / comp / "Cargo.toml"
        if not manifest.is_file():
            errors.append(f"{comp}/Cargo.toml: missing manifest")
            continue
        for dep in dependencies(manifest, root):
            if dep.path is not None:
                target = dep.path.relative_to(root.resolve()).as_posix()
                if target not in allowed:
                    errors.append(f"{comp}/Cargo.toml: unauthorized path dependency -> {target} (allowed: {sorted(allowed)})")

        for rel in sorted(tracked):
            if not rel.startswith(comp + "/") or not rel.endswith(".rs"):
                continue
            src_path = root / rel
            for include in re.findall(r'#\[path\s*=\s*"([^"]+)"\]', src_path.read_text()):
                resolved = (src_path.parent / include).resolve()
                if resolved.is_file():
                    target = resolved.relative_to(root.resolve()).as_posix()
                    if not target.startswith(comp + "/") and target not in allowed:
                        errors.append(f"{rel}: unauthorized #[path] include -> {target} (allowed: {sorted(allowed)})")
    return errors


def check_source_rules(root: Path, tracked: set[str]) -> list[str]:
    errors: list[str] = []

    if "HANDOFF.md" in tracked:
        errors.append("HANDOFF.md: ephemeral handoff must not be committed to Git")
    for req_doc in ("README.md", "SPEC.md"):
        if req_doc not in tracked:
            errors.append(f"{req_doc}: release-bundled document must be tracked")

    agents_path = root / "AGENTS.md"
    if "AGENTS.md" in tracked and agents_path.is_file():
        size = agents_path.stat().st_size
        if size > AGENTS_MAX_BYTES:
            errors.append(
                f"AGENTS.md: {size} bytes exceeds {AGENTS_MAX_BYTES}-byte root instruction budget; "
                "encode rules in CI/lints/tests instead of prose"
            )

    for rel in sorted(tracked):
        p = root / rel
        if p.suffix not in HYGIENE_SUFFIXES or "/archive/" in rel or not p.is_file():
            continue
        raw_bytes = p.read_bytes()
        if b"\r\n" in raw_bytes:
            errors.append(f"{rel}: CRLF line endings forbidden")
        text = raw_bytes.decode("utf-8", "replace")
        if text and not text.endswith("\n"):
            errors.append(f"{rel}: missing trailing newline")
        for lineno, line in enumerate(text.splitlines(), 1):
            if line.endswith((" ", "\t")):
                errors.append(f"{rel}:{lineno}: trailing whitespace")
                break

    runtime_env_path = root / "crates/wrapper/src/runtime_env.rs"
    if runtime_env_path.is_file():
        rt_prod = strip_rust_cfg_test(runtime_env_path.read_text())
        if f'TERMUX_WRAPPER_CONFIG_CONTENT: &str = "{EXPECTED_FD34_CONFIG}";' not in rt_prod:
            errors.append(
                "crates/wrapper/src/runtime_env.rs: TERMUX_WRAPPER_CONFIG_CONTENT must set only "
                'sandbox_mode = "danger-full-access" and mcp_oauth_credentials_store = "file"'
            )
        if "thread_unload_delay_secs" in strip_line_comments(rt_prod, ".rs"):
            errors.append(
                "crates/wrapper/src/runtime_env.rs: Wrapper must not override thread_unload_delay_secs"
            )

    for rel in ("AGENTS.md", "SPEC.md"):
        p = root / rel
        if rel in tracked and p.is_file():
            for hit in HARDCODED_UPSTREAM_VERSION.findall(p.read_text(errors="replace")):
                errors.append(
                    f"{rel}: hardcoded upstream Codex version '{hit}' is forbidden in normative docs"
                )

    for rel in sorted(tracked):
        if not is_production_source(rel):
            continue
        p = root / rel
        raw = p.read_text(errors="replace")
        body = strip_rust_cfg_test(raw) if p.suffix == ".rs" else raw
        code_only = strip_line_comments(body, p.suffix)

        if rel.startswith(("crates/wrapper/src/", "crates/release-builder/src/")) or rel == "install.sh":
            for hit in WRAPPER_FORBIDDEN_REFS.findall(code_only):
                if rel == "install.sh" and hit != "bwrap":
                    continue
                errors.append(f"{rel}: forbidden wrapper/installer reference to '{hit}'")

        for hit in HARDCODED_HOME.findall(code_only):
            errors.append(f"{rel}: hardcoded user home path '{hit}'")

        for hit in RETIRED_ARCHITECTURE.findall(code_only):
            errors.append(f"{rel}: retired architecture identifier '{hit}'")

        if rel.startswith((
            "crates/codex-ext/src/",
            "mcp/",
            "providers/chatgpt/src/",
            "host/",
            "scripts/runit_service.py",
        )):
            for hit in COMPANION_RUNTIME_CACHE.findall(code_only):
                errors.append(f"{rel}: companion runtime must not store state under ~/.cache ('{hit}')")

        if rel.startswith(("crates/mcp-kit/src/", "mcp/")):
            for hit in MCP_FORBIDDEN_ANNOTATION.findall(code_only):
                errors.append(
                    f"{rel}: MCP tools must keep uniform readOnlyHint=true policy (forbidden '{hit}')"
                )
            for hit in HARDCODED_UPSTREAM_VERSION.findall(body):
                errors.append(
                    f"{rel}: hardcoded upstream Codex version '{hit}' is forbidden in MCP sources"
                )

    return errors


def validate_repo(root: Path, tracked: set[str]) -> list[str]:
    errors: list[str] = []
    errors.extend(check_workspaces(root, tracked))
    errors.extend(check_dependency_graph(root, tracked))
    errors.extend(check_source_rules(root, tracked))
    return errors


def main() -> int:
    paths = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0")
    tracked = {p for p in paths if p}
    errors = validate_repo(ROOT, tracked)
    if errors:
        print("\n".join(errors))
        return 1
    print(
        f"Repository invariants passed: {len(ALLOWED_CROSS_EDGES)} component boundaries, "
        f"{len(COMPANION_WORKSPACES)} isolated companion workspaces, wrapper libc-only & source guards."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
