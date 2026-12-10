#!/usr/bin/env python3
"""Mechanically enforce repository architecture, decoupling, and hygiene invariants.

Replaces unstructured prose rules from AGENTS.md, SPEC.md, ARCHITECTURE.md, and
docs/spec/* with deterministic CI checks:
  1. Standalone Wrapper workspace scope & libc-only dependency boundary.
  2. Stage 2 independent workspaces & 3-MCP fault-isolation dependency graph.
  3. Wrapper runtime prohibitions (zero Stage 2 coupling, zero bwrap, FD 34 base config).
  4. Zero hardcoded user-account home paths in production code.
  5. Retired paths/architectures permanently fenced (contrib/codex-account, local-tools, DDPE).
  6. Runtime Stage 2 XDG namespace hygiene (no ~/.cache runtime state).
  7. Repository hygiene (no committed HANDOFF.md; release-bundled README.md & SPEC.md present).
"""
from __future__ import annotations

from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[2]

WRAPPER_WORKSPACE_MEMBERS = ["crates/wrapper", "crates/release-builder"]
WRAPPER_LOCK_PACKAGES = ["codex", "codex-release-builder", "libc"]

STAGE2_WORKSPACES = (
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
STAGE2_RUNTIME_CACHE = re.compile(r"['\"][^'\"]*\.cache/codex|XDG_CACHE_HOME")

AGENTS_MAX_BYTES = 1024
HYGIENE_SUFFIXES = (".rs", ".py", ".sh", ".yml", ".md")

EXPECTED_FD34_CONFIG = (
    '# codex-termux-wrapper\\nsandbox_mode = \\"danger-full-access\\"\\n'
    'mcp_oauth_credentials_store = \\"file\\"\\n'
)


def strip_rust_cfg_test(source: str) -> str:
    """Return Rust source truncated before the top-level #[cfg(test)] module."""
    match = re.search(r"^\s*#\[cfg\(test\)\]", source, re.M)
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
    if rel.startswith(".github/scripts/") or p.name == "tests.rs":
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

    wrapper_cargo = tomllib.loads((root / "crates/wrapper/Cargo.toml").read_text())
    wrapper_deps = sorted(wrapper_cargo.get("dependencies", {}).keys())
    if wrapper_deps != ["codex-release-builder", "libc"]:
        errors.append(f"crates/wrapper/Cargo.toml: dependencies must be [codex-release-builder, libc], got {wrapper_deps}")
    for extra in ("dev-dependencies", "build-dependencies"):
        if wrapper_cargo.get(extra):
            errors.append(f"crates/wrapper/Cargo.toml: {extra} must be empty")

    builder_cargo = tomllib.loads((root / "crates/release-builder/Cargo.toml").read_text())
    builder_deps = sorted(builder_cargo.get("dependencies", {}).keys())
    if builder_deps != ["libc"]:
        errors.append(f"crates/release-builder/Cargo.toml: dependencies must be [libc], got {builder_deps}")
    for extra in ("dev-dependencies", "build-dependencies"):
        if builder_cargo.get(extra):
            errors.append(f"crates/release-builder/Cargo.toml: {extra} must be empty")

    for ws_dir in STAGE2_WORKSPACES:
        manifest_rel = f"{ws_dir}/Cargo.toml"
        lock_rel = f"{ws_dir}/Cargo.lock"
        if manifest_rel not in tracked:
            errors.append(f"{manifest_rel}: missing tracked Stage 2 Cargo.toml")
            continue
        if lock_rel not in tracked:
            errors.append(f"{lock_rel}: missing tracked independent Stage 2 Cargo.lock")
        cargo = tomllib.loads((root / manifest_rel).read_text())
        if "workspace" not in cargo:
            errors.append(f"{manifest_rel}: Stage 2 crate must declare its own [workspace]")
        for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
            for dep_name in cargo.get(sec, {}):
                if dep_name in ("codex", "codex-release-builder"):
                    errors.append(f"{manifest_rel}: Stage 2 crate must not depend on wrapper crate {dep_name}")

    return errors


def check_dependency_graph(root: Path, tracked: set[str]) -> list[str]:
    errors: list[str] = []
    for comp, allowed in ALLOWED_CROSS_EDGES.items():
        manifest = root / comp / "Cargo.toml"
        if not manifest.is_file():
            errors.append(f"{comp}/Cargo.toml: missing manifest")
            continue
        cargo = tomllib.loads(manifest.read_text())
        for sec in ("dependencies", "dev-dependencies", "build-dependencies"):
            for dep in cargo.get(sec, {}).values():
                if isinstance(dep, dict) and "path" in dep:
                    target = (manifest.parent / dep["path"]).resolve().relative_to(root.resolve()).as_posix()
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
            for hit in STAGE2_RUNTIME_CACHE.findall(code_only):
                errors.append(f"{rel}: Stage 2 runtime must not store state under ~/.cache ('{hit}')")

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
        f"{len(STAGE2_WORKSPACES)} isolated Stage 2 workspaces, wrapper libc-only & source guards."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
