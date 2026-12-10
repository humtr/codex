"""Cargo dependency identities and local paths used by the repository's CI guards."""
from pathlib import Path
import tomllib
from typing import Iterator, NamedTuple


class Dependency(NamedTuple):
    kind: str
    package: str
    path: Path | None
    targeted: bool


def workspace(manifest: Path, cargo: dict, root: Path) -> tuple[Path, dict]:
    """Resolve Cargo's local workspace, without reading outside this checkout."""
    explicit = cargo.get("package", {}).get("workspace")
    candidates = [(manifest.parent / explicit).resolve()] if explicit else manifest.parents
    for folder in candidates:
        if not folder.is_relative_to(root):
            break
        parent = folder / "Cargo.toml"
        if parent.is_file():
            data = cargo if parent == manifest else tomllib.loads(parent.read_text())
            if "workspace" in data:
                return folder, data["workspace"].get("dependencies", {})
    raise ValueError(f"{manifest}: inherited dependency without a repository workspace")


def dependencies(manifest: Path, root: Path) -> Iterator[Dependency]:
    root, manifest = root.resolve(), manifest.resolve()
    cargo = tomllib.loads(manifest.read_text())
    inherited = None
    for target, tables in [(None, cargo), *cargo.get("target", {}).items()]:
        for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
            for key, spec in tables.get(kind, {}).items():
                base = manifest.parent
                if isinstance(spec, dict) and spec.get("workspace") is True:
                    if inherited is None:
                        inherited = workspace(manifest, cargo, root)
                    base, declarations = inherited
                    if key not in declarations:
                        raise ValueError(f"{manifest}: missing workspace dependency {key!r}")
                    spec = declarations[key]
                entry = spec if isinstance(spec, dict) else {}
                path = (base / entry["path"]).resolve() if "path" in entry else None
                yield Dependency(kind, entry.get("package", key), path, target is not None)
