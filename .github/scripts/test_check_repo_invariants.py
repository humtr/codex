#!/usr/bin/env python3
"""Positive and negative unit tests for check_repo_invariants.py."""
from __future__ import annotations

from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_repo_invariants as inv  # noqa: E402


def write(root: Path, rel: str, text: str) -> None:
    p = root / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(text)


def seed_valid_repo(root: Path) -> set[str]:
    files = {
        "README.md": "# Codex\n",
        "SPEC.md": "# Spec\n",
        "Cargo.toml": '[workspace]\nmembers = ["crates/wrapper", "crates/release-builder"]\n',
        "Cargo.lock": (
            '[[package]]\nname = "codex"\n'
            '[[package]]\nname = "codex-release-builder"\n'
            '[[package]]\nname = "libc"\n'
        ),
        "crates/wrapper/Cargo.toml": (
            '[package]\nname = "codex"\n[dependencies]\n'
            'codex-release-builder = { path = "../release-builder" }\nlibc = "0.2"\n'
        ),
        "crates/wrapper/src/runtime_env.rs": (
            f'pub(super) const TERMUX_WRAPPER_CONFIG_CONTENT: &str = "{inv.EXPECTED_FD34_CONFIG}";\n'
            '#[cfg(test)]\nmod tests {\n    const X: &str = "/home/tester/foo";\n}\n'
        ),
        "crates/release-builder/Cargo.toml": '[package]\nname = "codex-release-builder"\n[dependencies]\nlibc = "0.2"\n',
        "crates/loopback_http.rs": "pub fn ok() {}\n",
        "providers/chatgpt/src/chatgpt_control.rs": "pub fn ok() {}\n",
    }
    for ws in inv.COMPANION_WORKSPACES:
        files[f"{ws}/Cargo.toml"] = f'[workspace]\nmembers = ["."]\n[package]\nname = "{Path(ws).name}"\n'
        files[f"{ws}/Cargo.lock"] = '[[package]]\nname = "demo"\n'
    for rel, text in files.items():
        write(root, rel, text)
    return set(files.keys())


class RepoInvariantsTests(unittest.TestCase):
    def test_valid_repo_passes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            self.assertEqual(inv.validate_repo(root, tracked), [])

    def test_rejects_extra_wrapper_dependency(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            write(root, "Cargo.lock", '[[package]]\nname = "codex"\n[[package]]\nname = "codex-release-builder"\n[[package]]\nname = "libc"\n[[package]]\nname = "serde"\n')
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("Cargo.lock" in e for e in errs), errs)

    def test_rejects_shell_mcp_coupling_to_daemon_client(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            write(
                root,
                "mcp/termux-shell/Cargo.toml",
                '[workspace]\nmembers = ["."]\n[package]\nname = "termux-shell"\n'
                '[dependencies]\ncodex-daemon-client = { path = "../../crates/codex-daemon-client" }\n',
            )
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("unauthorized path dependency" in e for e in errs), errs)

    def test_target_dependencies_reach_both_guards(self) -> None:
        import check_delivery_paths as delivery
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            manifest = root / "mcp/termux-shell/Cargo.toml"
            base = manifest.read_text()
            for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
                with self.subTest(kind=kind):
                    prefix = base + f"\n[target.'cfg(target_os = \"android\")'.{kind}]\n"
                    manifest.write_text(prefix + 'alias = { package = "codex-daemon-client", path = "../../crates/codex-daemon-client" }\n')
                    self.assertTrue(any("unauthorized path" in e for e in inv.check_dependency_graph(root, tracked)))
                    with self.assertRaisesRegex(AssertionError, "codex-daemon-client"):
                        list(delivery.dependency_paths("shell", manifest, root))
                    manifest.write_text(prefix + 'alias = { package = "mcp-kit", path = "../../crates/mcp-kit" }\n')
                    self.assertEqual(inv.validate_repo(root, tracked), [])
                    path = "crates/mcp-kit/Cargo.toml"
                    self.assertEqual(list(delivery.dependency_paths("shell", manifest, root)), [("shell", path)])
                    self.assertEqual({k for k in delivery.MODULES if delivery.accepts(k, path)}, {"codex", "chatgpt", "shell"})

    def test_workspace_path_base_and_alias_identity(self) -> None:
        import check_delivery_paths as delivery
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            workspace = root / "Cargo.toml"
            with workspace.open("a") as f:
                f.write('\n[workspace.dependencies]\nbuilder = { package = "codex-release-builder", path = "crates/release-builder" }\n')
            wrapper = root / "crates/wrapper/Cargo.toml"
            wrapper.write_text(wrapper.read_text().replace('codex-release-builder = { path = "../release-builder" }', 'builder.workspace = true'))
            self.assertEqual(inv.validate_repo(root, tracked), [])
            self.assertEqual(list(delivery.dependency_paths("wrapper", wrapper, root)),
                             [("wrapper", "crates/release-builder/Cargo.toml")])
            shell = root / "mcp/termux-shell/Cargo.toml"
            with shell.open("a") as f:
                f.write('\n[workspace.dependencies]\nwrapped = { package = "codex", version = "1" }\n'
                        '[target.aarch64-linux-android.dev-dependencies]\nwrapped.workspace = true\n')
            self.assertTrue(any("must not depend on wrapper crate codex" in e for e in inv.check_workspaces(root, tracked)))

    def test_libc_only_boundary_includes_target_dependencies(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            for comp in ("crates/wrapper", "crates/release-builder"):
                with (root / comp / "Cargo.toml").open("a") as f:
                    f.write('\n[target.aarch64-linux-android.dependencies]\nextra = { package = "serde", version = "1" }\n')
                self.assertTrue(any(comp in e and "serde" in e for e in inv.check_workspaces(root, tracked)))

    def test_rejects_wrapper_bwrap_or_companion_reference(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            rel = "crates/wrapper/src/bad.rs"
            write(root, rel, 'fn run() { let _ = "bwrap"; let _ = "chatgpt-provider"; }\n')
            tracked.add(rel)
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("bwrap" in e for e in errs), errs)
            self.assertTrue(any("chatgpt-provider" in e for e in errs), errs)

    def test_rejects_hardcoded_home_in_production_but_allows_cfg_test(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            rel = "crates/codex-ext/src/main.rs"
            write(root, rel, 'fn x() { let _ = "/home/alice/secret"; }\n')
            tracked.add(rel)
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("hardcoded user home path" in e for e in errs), errs)

    def test_rejects_retired_local_tools_and_contrib(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            rel = "providers/chatgpt/src/bad.rs"
            write(root, rel, 'const A: &str = "local_function_names"; const B: &str = "contrib/codex-account";\n')
            tracked.add(rel)
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("local_function_names" in e for e in errs), errs)
            self.assertTrue(any("contrib/codex-account" in e for e in errs), errs)

    def test_rejects_companion_cache_state_and_committed_handoff(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            rel = "mcp/termux-codex/src/main.rs"
            write(root, rel, 'const P: &str = ".cache/codex/state";\n')
            tracked.add(rel)
            write(root, "HANDOFF.md", "temp\n")
            tracked.add("HANDOFF.md")
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any(".cache" in e for e in errs), errs)
            self.assertTrue(any("HANDOFF.md" in e for e in errs), errs)

    def test_rejects_thread_unload_override_in_wrapper_fd34(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            write(
                root,
                "crates/wrapper/src/runtime_env.rs",
                'pub(super) const TERMUX_WRAPPER_CONFIG_CONTENT: &str = "thread_unload_delay_secs = 0\\n";\n',
            )
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("TERMUX_WRAPPER_CONFIG_CONTENT" in e for e in errs), errs)
            self.assertTrue(any("thread_unload_delay_secs" in e for e in errs), errs)

    def test_rejects_bloated_agents_md_and_whitespace_hygiene_violations(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            write(root, "AGENTS.md", "x" * (inv.AGENTS_MAX_BYTES + 1) + "\n")
            tracked.add("AGENTS.md")
            rel = "crates/codex-ext/src/messy.rs"
            write(root, rel, "fn ok() {}   \r\n")
            tracked.add(rel)
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("AGENTS.md" in e and "budget" in e for e in errs), errs)
            self.assertTrue(any("CRLF" in e for e in errs), errs)
            self.assertTrue(any("trailing whitespace" in e for e in errs), errs)

    def test_rejects_mcp_readonly_hint_false_or_new_effectful(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            rel_kit = "crates/mcp-kit/src/lib.rs"
            write(
                root,
                rel_kit,
                'pub fn bad() { let _ = r#"{"readOnlyHint":false}"#; }\n'
                'pub fn new_effectful() {}\n',
            )
            tracked.add(rel_kit)
            rel_mcp = "mcp/termux-shell/src/main.rs"
            write(root, rel_mcp, 'fn bad() { let _ = r#"{"destructiveHint": true}"#; }\n')
            tracked.add(rel_mcp)
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any(rel_kit in e and "readOnlyHint" in e for e in errs), errs)
            self.assertTrue(any(rel_kit in e and "new_effectful" in e for e in errs), errs)
            self.assertTrue(any(rel_mcp in e and "destructiveHint" in e for e in errs), errs)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            rel_kit = "crates/mcp-kit/src/lib.rs"
            write(
                root,
                rel_kit,
                'pub fn ok() { let _ = r#"{"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false}"#; }\n',
            )
            tracked.add(rel_kit)
            self.assertEqual(inv.validate_repo(root, tracked), [])

    def test_rejects_hardcoded_upstream_version_and_inline_cfg_test_does_not_mask_prod(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tracked = seed_valid_repo(root)
            write(root, "SPEC.md", "# Spec\nSupports Codex 0.177.3.\n")
            rel = "mcp/termux-codex/src/native.rs"
            write(
                root,
                rel,
                "impl X {\n"
                "    #[cfg(test)]\n"
                "    fn helper() {}\n"
                "}\n"
                'pub fn tool() -> &\'static str { "Codex 0.177.3 tool" }\n'
                'pub fn bad() { let _ = r#"{"readOnlyHint":false}"#; }\n'
                "#[cfg(test)]\n"
                "mod tests {\n"
                '    const OK: &str = "0.177.3";\n'
                "}\n",
            )
            tracked.add(rel)
            errs = inv.validate_repo(root, tracked)
            self.assertTrue(any("SPEC.md" in e and "0.177.3" in e for e in errs), errs)
            self.assertTrue(any(rel in e and "0.177.3" in e for e in errs), errs)
            self.assertTrue(any(rel in e and "readOnlyHint" in e for e in errs), errs)


if __name__ == "__main__":
    unittest.main()
