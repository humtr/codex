#!/usr/bin/env python3
"""Verify actual explicit push/PR module path filters, not a second dispatcher."""
from pathlib import Path
import re
import subprocess
import tomllib

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github/workflows"
MODULES = {
    "wrapper": "wrapper", "ext": "codex-ext", "provider": "chatgpt-provider",
    "tunnel": "tunnel-client", "shell": "termux-shell-mcp",
    "codex": "termux-codex-mcp", "chatgpt": "termux-chatgpt-mcp",
    "contract": "delivery-contract",
}


def paths_for(workflow, event):
    text = (WORKFLOWS / (workflow + ".yml")).read_text()
    match = re.search(rf"^  {event}:\n(.*?)(?=^  [a-z_]+:|^\S|\Z)", text, re.M | re.S)
    assert match, (workflow, event)
    paths = re.search(r"^    paths:\n((?:      - '[^'\n]+'\n)+)", match[1], re.M)
    assert paths, (workflow, event, "explicit paths required")
    values = re.findall(r"^      - '([^']+)'$", paths[1], re.M)
    assert len(values) == len(set(values))
    for value in values:
        assert not any(c in value.removesuffix("/**") for c in "*?[]!"), value
    return set(values)


FILTERS = {module: paths_for(workflow, "push") for module, workflow in MODULES.items()}


def accepts(module, path):
    return any(path.startswith(p[:-2]) if p.endswith("/**") else path == p
               for p in FILTERS[module])


def assert_fanout(path, expected):
    actual = {module for module in MODULES if accepts(module, path)}
    assert actual == set(expected.split()), (path, actual, expected)


def main():
    # The lightweight repository-wide guard must not be path-filtered.
    # Component build filters below still have exact dependency fanout.
    cheap = (WORKFLOWS / "delivery-paths.yml").read_text()
    for event in ("push", "pull_request"):
        block = re.search(rf"^  {event}:\n(.*?)(?=^  [a-z_]+:|^\S|\Z)", cheap, re.M | re.S)
        assert block and block[1].strip() == "branches: [main]", (event, "cheap checks must run on every main change")
    for check in ("check_delivery_paths.py", "check_contract_identifiers.py",
                  "check_doc_links.py", "test_check_doc_links.py",
                  "check_repo_invariants.py", "test_check_repo_invariants.py"):
        assert "python3 .github/scripts/" + check in cheap, check
    for module, workflow in MODULES.items():
        assert FILTERS[module] == paths_for(workflow, "pull_request"), workflow
    cases = {
        "Cargo.toml": "wrapper",
        "Cargo.lock": "wrapper",
        ".cargo/config.toml": "wrapper ext provider shell codex chatgpt",
        "crates/wrapper/src/main.rs": "wrapper",
        "crates/release-builder/src/lib.rs": "wrapper",
        "crates/codex-ext/Cargo.lock": "ext",
        "providers/chatgpt/src/main.rs": "provider",
        "host/chatgpt-desktop/manager.py": "provider",
        "transport/tunnel-client/recipe.json": "tunnel",
        "scripts/build_tunnel_client.py": "tunnel",
        "mcp/termux-shell/src/main.rs": "shell",
        "mcp/termux-codex/Cargo.lock": "codex",
        "mcp/termux-chatgpt/src/main.rs": "chatgpt",
        "crates/mcp-kit/src/lib.rs": "shell codex chatgpt",
        "crates/codex-daemon-client/src/lib.rs": "ext provider codex",
        "crates/loopback_http.rs": "ext provider chatgpt",
        "providers/chatgpt/src/chatgpt_control.rs": "provider chatgpt",
        "install.sh": "wrapper contract",
        "scripts/runit_service.py": "tunnel contract",
        ".github/scripts/release_sign.py": "contract",
        ".github/scripts/publish_stage2_release.py": "contract",
        ".github/scripts/check_component_archive.py": "contract",
        "release/release-public-key.pem": "wrapper contract",
        ".github/scripts/qualify_wrapper.py": "wrapper ext provider tunnel shell codex chatgpt",
        ".github/workflows/mcp-verify.yml": "shell codex chatgpt",
        ".github/workflows/termux-shell-mcp.yml": "shell",
        ".github/workflows/termux-codex-mcp.yml": "codex",
        ".github/workflows/termux-chatgpt-mcp.yml": "chatgpt",
        "README.md": "",
        "docs/spec/DELIVERY.md": "",
    }
    for path, expected in cases.items():
        assert_fanout(path, expected)
    # Prove direct Cargo path dependencies and external source includes
    # are represented by the trigger, not just by the examples above.
    crates = {
        "wrapper": ("crates/wrapper", "crates/release-builder"),
        "ext": ("crates/codex-ext",), "provider": ("providers/chatgpt",),
        "shell": ("mcp/termux-shell",), "codex": ("mcp/termux-codex",),
        "chatgpt": ("mcp/termux-chatgpt",),
    }
    tracked = subprocess.check_output(
        ["git", "ls-files", "*.rs"], cwd=ROOT, text=True).splitlines()
    edges = set()
    for module, directories in crates.items():
        for directory in directories:
            manifest = ROOT / directory / "Cargo.toml"
            cargo = tomllib.loads(manifest.read_text())
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for dep in cargo.get(section, {}).values():
                    if isinstance(dep, dict) and "path" in dep:
                        path = (manifest.parent / dep["path"] / "Cargo.toml").resolve()
                        rel = path.relative_to(ROOT).as_posix()
                        assert accepts(module, rel), (module, rel)
                        edges.add((module, rel))
            for filename in tracked:
                if not filename.startswith(directory + "/"):
                    continue
                source = ROOT / filename
                for include in re.findall(r'#\[path\s*=\s*"([^"]+)"\]', source.read_text()):
                    path = (source.parent / include).resolve()
                    if path.is_file():
                        rel = path.relative_to(ROOT).as_posix()
                        assert accepts(module, rel), (module, rel)
                        if not rel.startswith(directory + "/"):
                            edges.add((module, rel))
    assert not (WORKFLOWS / "termux-mcp.yml").exists()
    print(f"delivery path matrix: {len(cases)} positive/negative fanout cases; "
          f"{len(edges)} actual Cargo/include edges; {len(MODULES)} symmetric push/PR filters; unfiltered cheap checks")
    for module, path in sorted(edges):
        print(f"{module}: {path}")


if __name__ == "__main__":
    main()
