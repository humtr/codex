#!/usr/bin/env python3
"""Opt-in runit 3-state generation supervision for standalone services.

Manages immutable component generations under:
  $HOME/.local/lib/codex/<component>/{generations/<version>/<bin>, current, previous}

And opt-in Termux runit services under:
  $PREFIX/var/service/<service>/{run, log/run}
  (logs under $HOME/.local/state/codex/services/<service>/log)

For tunnel-wrapped MCP services (e.g. `termux-shell-tunnel`, `termux-codex-tunnel`,
`termux-chatgpt-tunnel`), pass `--runner-component transport/tunnel-client
--runner-binary tunnel-client` alongside `--component mcp/<name> --binary <mcp-bin>`.
The `run` script executes `<runner>/current/<runner-bin>`, while `status` / `activate`
verify BOTH the running tunnel image (`/proc/<pid>/exe`) and the linked MCP component
generation (recording verified active generations under
`$HOME/.local/state/codex/services/<service>/active-generation.json`).

Invariants:
- Installing/updating a component generation NEVER auto-enrolls a new runit service.
- Service `run` scripts execute the stable `current/<bin>` symlink (never hardcoded
  versioned paths), surviving reboots and upgrades cleanly.
- `status` reports 3 separate states:
    1. `selected_generation` (from `current` symlink + binary SHA-256)
    2. `running_generation` (from live PID `/proc/<pid>/exe` + start ticks)
    3. `activation_state` (`active` | `pending_activation` | `stopped` | `not_enrolled` | `error`)
- Safe activation checks the busy guard, stops the selected services, changes
  generation links, and starts and verifies each service. A failed activation
  restores the old generation after stopping the attempted services.
"""
import argparse
from contextlib import ExitStack, contextmanager, suppress
import ctypes
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import tarfile
import subprocess
import sys
import time

NAME_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
VER_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$")
PROVIDER_SERVICE_RE = re.compile(r"chatgpt-provider(?:-[a-z0-9][a-z0-9._-]*)?")

# Match install.sh component_specs: installation directories are not release tags.
RELEASE_COMPONENTS = {
    "ext": "codex-ext",
    "providers/chatgpt": "chatgpt-provider",
    "transport/tunnel-client": "tunnel-client",
    "mcp/termux-shell": "termux-shell-mcp",
    "mcp/termux-codex": "termux-codex-mcp",
    "mcp/termux-chatgpt": "termux-chatgpt-mcp",
}
MCP_BUNDLE_COMPONENTS = frozenset({"termux-shell-mcp", "termux-codex-mcp", "termux-chatgpt-mcp"})

KNOWN_CLI_FLAGS = frozenset(
    {
        "--component",
        "--binary",
        "--service",
        "--runner-component",
        "--runner-binary",
        "--companion-service",
        "--home",
        "--prefix",
        "--readiness-cmd",
        "--require-provider-reader-guard",
        "--busy-check-cmd",
        "--timeout",
        "--arg",
        "--env",
        "-h",
        "--help",
    }
)


class SupervisionError(RuntimeError):
    pass


def validate_token(value: str, regex: re.Pattern, label: str) -> str:
    if not regex.fullmatch(value) or value in (".", ".."):
        raise SupervisionError(f"invalid {label}: {value!r}")
    return value


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def regular_file(path: Path) -> bool:
    return not path.is_symlink() and path.is_file()


def read_checksums(path: Path) -> dict[str, str]:
    """Parse unique SHA-256 entries in release and extracted bundle manifests."""
    if not regular_file(path):
        raise ValueError("checksum manifest is not a regular file")
    entries = {}
    for line in path.read_text(encoding="ascii").splitlines():
        if not line.strip() or line.startswith("#"):
            continue
        fields = line.split()
        if len(fields) != 2 or not re.fullmatch(r"[0-9a-fA-F]{64}", fields[0]):
            raise ValueError("malformed checksum entry")
        name = fields[1].removeprefix("*").removeprefix("./")
        if name in entries:
            raise ValueError("duplicate checksum entry")
        entries[name] = fields[0].lower()
    return entries


def fsync_dir(path: Path) -> None:
    fd = os.open(str(path), os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def atomic_write_private(path: Path, body: str, mode: int = 0o600) -> None:
    parent = path.parent
    # Creators already establish the parent. A compatible existing directory
    # is validated, never chmodded or recreated during a bound transaction.
    real_dirs(parent)
    owned(parent, stat.S_ISDIR)
    tmp = parent / f".{path.name}.tmp.{os.getpid()}.{time.time_ns()}"
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    fd = os.open(str(tmp), flags, mode)
    try:
        os.fchmod(fd, mode)
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            fd = -1
            f.write(body)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, path)
    except BaseException:
        if fd >= 0:
            with suppress(OSError):
                os.close(fd)
        with suppress(OSError):
            tmp.unlink()
        raise
    fsync_dir(parent)


def atomic_symlink(link_path: Path, target: str) -> None:
    parent = link_path.parent
    # Creators already establish the parent. A compatible existing directory
    # is validated, never chmodded or recreated during a bound transaction.
    real_dirs(parent)
    owned(parent, stat.S_ISDIR)
    tmp = parent / f".{link_path.name}.tmp.{os.getpid()}.{time.time_ns()}"
    os.symlink(target, tmp)
    try:
        os.replace(tmp, link_path)
    except BaseException:
        with suppress(OSError):
            tmp.unlink()
        raise
    fsync_dir(parent)


def exists(path: Path) -> bool:
    return os.path.lexists(path)


def owned(path: Path, kind, *, single=False):
    meta = path.lstat()
    if (not kind(meta.st_mode) or meta.st_uid != os.getuid()
            or meta.st_mode & 0o022 or (single and meta.st_nlink != 1)):
        raise SupervisionError(f"unsafe owner/type/mode: {path}")
    return meta


def identity(meta):
    return meta.st_dev, meta.st_ino


def real_dirs(path: Path, *, create=False) -> None:
    if not path.is_absolute() or ".." in path.parts:
        raise SupervisionError(f"noncanonical directory: {path}")
    for part in reversed((path, *path.parents)):
        if create and not exists(part):
            try:
                part.mkdir(mode=0o700)
                fsync_dir(part.parent)
            except FileExistsError:
                pass
        if not stat.S_ISDIR(part.lstat().st_mode):
            raise SupervisionError(f"non-real directory: {part}")


def rename_noreplace(src: Path, dst: Path) -> None:
    # Never silently fall back to overwriting an existing empty directory.
    libc = ctypes.CDLL(None, use_errno=True)
    fn = getattr(libc, "renameat2", None)
    if fn is None:
        raise SupervisionError("atomic no-replace rename unavailable")
    fn.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    fn.restype = ctypes.c_int
    if fn(-100, os.fsencode(src), -100, os.fsencode(dst), 1):
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code), str(dst))


def sync_tree(root: Path) -> None:
    for directory, dirs, files in os.walk(root, topdown=False, followlinks=False):
        here = Path(directory)
        owned(here, stat.S_ISDIR)
        for name in dirs:
            owned(here / name, stat.S_ISDIR)
        for name in files:
            path = here / name
            owned(path, stat.S_ISREG, single=True)
            with path.open("rb") as f:
                os.fsync(f.fileno())
        fsync_dir(here)


@contextmanager
def stable_lock(path: Path, *, create=False, exclusive_create=None):
    flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
    with ExitStack() as stack:
        root_fd = None
        if exclusive_create is not None:
            # Bind the actual creation to the approved directory, not a new
            # lookup of its pathname. The only caller is Ext preparation.
            flags |= os.O_CREAT | os.O_EXCL
            root_fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            stack.callback(os.close, root_fd)

            def verify_root():
                held = os.fstat(root_fd)
                named = owned(path.parent, stat.S_ISDIR)
                for meta in (held, named):
                    if [str(path.parent), *identity(meta), meta.st_uid, meta.st_mode, None] != exclusive_create:
                        raise SupervisionError("approved Ext root identity changed before or during lock preparation")
            verify_root()
        elif create:
            flags |= os.O_CREAT
        else:
            owned(path, stat.S_ISREG, single=True)
        fd = os.open(path if root_fd is None else path.name, flags, 0o600, dir_fd=root_fd)
        stack.callback(os.close, fd)
        try:
            def verify():
                named = owned(path, stat.S_ISREG, single=True)
                held = os.fstat(fd)
                if identity(named) != identity(held) or not stat.S_ISREG(held.st_mode):
                    raise SupervisionError(f"lock identity changed: {path}")
                if root_fd is not None:
                    verify_root()
                    relative = os.stat(path.name, dir_fd=root_fd, follow_symlinks=False)
                    if identity(relative) != identity(held):
                        raise SupervisionError(f"held-directory lock identity changed: {path}")
            # Even a detached original must retain its newly created inode;
            # never fsync a replacement pathname or silently unlink/adopt it.
            if root_fd is not None:
                os.fsync(fd)
                os.fsync(root_fd)
            verify()
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as err:
                raise SupervisionError(f"another activation or native receiver owns {path}") from err
            verify()
            if create and root_fd is None:
                os.fsync(fd)
                fsync_dir(path.parent)
            yield verify
            verify()
        except BaseException as exc:
            if root_fd is not None:
                raise SupervisionError(
                    f"Ext lock preparation unsettled; original root={identity(os.fstat(root_fd))}, "
                    f"created lock={identity(os.fstat(fd))}; original-owner reconciliation required: {exc}") from exc
            raise


def _verified_release_manifest(home: Path, signed: Path, tag: str, *,
                               predecessor=False, singleton=None):
    real_dirs(signed)
    owned(signed, stat.S_ISDIR)
    sums, sig = signed / "SHA256SUMS", signed / "SHA256SUMS.sig"
    key = signed / "release-public-key.pem"
    for path in (sums, sig):
        owned(path, stat.S_ISREG, single=True)
    if sig.stat().st_size != 64 or sums.stat().st_size > 65536:
        raise SupervisionError("invalid signature/manifest size")
    raw, signature = sums.read_bytes(), sig.read_bytes()
    trust = home / ".local/lib/codex/wrapper/release-public-key.pem"
    owned(trust, stat.S_ISREG, single=True)
    keys = [trust]
    retired = trust.parent / "retired-keys"
    if not predecessor and exists(retired):
        owned(retired, stat.S_ISDIR)
        keys += [k for k in sorted(retired.glob("*.pem"))
                 if re.fullmatch(r"[0-9a-f]{64}", k.stem)
                 and regular_file(k) and sha256_file(k) == k.stem]
    if exists(key):
        owned(key, stat.S_ISREG, single=True)
        keys = [k for k in keys if k.read_bytes() == key.read_bytes()]
    for k in keys:
        verified_key = sha256_file(k)
        if subprocess.run(
                ["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", str(k),
                 "-rawin", "-in", str(sums), "-sigfile", str(sig)],
                capture_output=True, timeout=10).returncode == 0:
            if (sha256_file(k) != verified_key or sums.read_bytes() != raw
                    or sig.read_bytes() != signature):
                raise SupervisionError("authenticated release bytes changed")
            break
    else:
        raise SupervisionError("untrusted artifact signature")
    text = raw.decode("ascii")
    if not text.endswith("\n") or "\r" in text:
        raise SupervisionError("invalid authenticated manifest line endings")
    lines = text[:-1].split("\n")
    fmt = "codex-release-sums-v1" if predecessor else "codex-release-sums-v2"
    tags = {f"# component={tag}"}
    if predecessor and singleton is not None:
        tags.add(f"# component={singleton}")
    if (len(lines) < 5 or lines[0] != f"# format={fmt}" or lines[1] not in tags
            or not re.fullmatch(r"# sequence=[1-9][0-9]{0,9}", lines[2])
            or not re.fullmatch(r"# commit=[0-9a-f]{40}", lines[3])):
        raise SupervisionError("invalid authenticated manifest headers")
    seq = int(lines[2].removeprefix("# sequence="))
    if seq > 2147483647:
        raise SupervisionError("invalid release sequence")
    entries = {}
    for line in lines[4:]:
        m = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9._-]{1,128})", line)
        if not m or m[2] in entries or m[2] in (".", "..", "SHA256SUMS", "SHA256SUMS.sig"):
            raise SupervisionError("invalid authenticated manifest entry")
        entries[m[2]] = m[1]
    return {"sequence": seq, "commit": lines[3].removeprefix("# commit="),
            "manifest": hashlib.sha256(raw).hexdigest(),
            "signature": hashlib.sha256(signature).hexdigest(), "key": verified_key,
            "tag": lines[1].removeprefix("# component="), "files": entries}


def artifact_identity(home: Path, root: Path, component: str, binary: str,
                      *, archive_source: Path | None = None) -> dict:
    """Ordinary full signed v2 identity; exact archive bytes and every extracted file."""
    return _artifact_identity(home, root, component, binary, archive_source=archive_source)


def _artifact_identity(home: Path, root: Path, component: str, binary: str,
                       *, archive_source: Path | None = None, predecessor=False) -> dict:
    release = RELEASE_COMPONENTS.get(component)
    if release != binary:
        raise SupervisionError("unsupported component artifact")
    real_dirs(root)
    owned(root, stat.S_ISDIR)
    signed = root / "signed"
    tag = "termux-mcp" if release in MCP_BUNDLE_COMPONENTS else release
    manifest = _verified_release_manifest(home, signed, tag, predecessor=predecessor)
    seq, commit = manifest["sequence"], manifest["commit"]
    archive_name = f"{release}-aarch64-linux-android.tar.gz"
    archive = signed / archive_name
    if not exists(archive) and archive_source is not None:
        archive = archive_source
    owned(archive, stat.S_ISREG, single=True)
    digest = sha256_file(archive)
    if archive.stat().st_size > 67108864 or manifest["files"].get(archive_name) != digest:
        raise SupervisionError("signed archive mismatch")
    sidecar = signed / (archive_name + ".sha256")
    if exists(sidecar) and read_checksums(sidecar).get(archive_name) != digest:
        raise SupervisionError("archive sidecar mismatch")
    extracted = {}
    total = 0
    # Never extract from the archive here: compare actual existing files to its
    # authenticated regular members. Reject duplicate/unsafe/special entries.
    with tarfile.open(archive, "r:gz") as tf:
        seen = set()
        for member in tf:
            name = member.name
            if (not name or name.startswith("/")
                    or any(ord(c) < 32 or 127 <= ord(c) <= 159
                           or 0xD800 <= ord(c) <= 0xDFFF for c in name)):
                raise SupervisionError("unsafe or duplicate archive member")
            if (member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE, tarfile.DIRTYPE)
                    or member.linkname or member.sparse is not None or member.size < 0
                    or (member.type == tarfile.DIRTYPE and member.size != 0)):
                raise SupervisionError("nonregular archive member")
            # GNU tar -C bundle . emits a single conventional directory root.
            # Only that exposed spelling is special; empty and aliases are not.
            if name in (".", "./"):
                if member.type != tarfile.DIRTYPE:
                    raise SupervisionError("unsafe or duplicate archive member")
                name = "."
                path = root
            else:
                name = name.removeprefix("./")
                rel = Path(name)
                if (not rel.parts or rel.is_absolute() or ".." in rel.parts or str(rel) != name
                        or rel.parts[0] == "signed" or name == binary):
                    raise SupervisionError("unsafe or duplicate archive member")
                path = root / rel
            if name in seen:
                raise SupervisionError("unsafe or duplicate archive member")
            seen.add(name)
            if len(seen) > 4096:
                raise SupervisionError("archive extraction bound exceeded")
            if member.type == tarfile.DIRTYPE:
                owned(path, stat.S_ISDIR)
                continue
            total += member.size
            if total > 268435456:
                raise SupervisionError("archive extraction bound exceeded")
            for parent in path.parents:
                if parent == root:
                    break
                owned(parent, stat.S_ISDIR)
            meta = owned(path, stat.S_ISREG, single=True)
            if meta.st_size != member.size:
                raise SupervisionError("archive extraction size mismatch")
            source = tf.extractfile(member)
            if source is None:
                raise SupervisionError("missing archive member bytes")
            with source:
                expected = hashlib.file_digest(source, "sha256").hexdigest()
            if sha256_file(path) != expected:
                raise SupervisionError(f"archive extraction mismatch: {path}")
            extracted[name] = expected
    entry = f"bin/{binary}"
    bundle_sums = read_checksums(root / "SHA256SUMS")
    if (entry not in bundle_sums or bundle_sums != {
            n: h for n, h in extracted.items() if n != "SHA256SUMS"}):
        raise SupervisionError("authenticated bundle inventory/checksums mismatch")
    main = root / binary
    owned(main, stat.S_ISREG, single=True)
    if not os.access(main, os.X_OK) or sha256_file(main) != extracted[entry]:
        raise SupervisionError("public generation binary mismatch")
    # Reject unverified extra files in executable bundle subtrees.
    actual = set()
    for directory, dirs, files in os.walk(root, followlinks=False):
        here = Path(directory)
        if here == root:
            dirs.remove("signed")
        for name in dirs:
            owned(here / name, stat.S_ISDIR)
        for name in files:
            path = here / name
            owned(path, stat.S_ISREG, single=True)
            actual.add(str(path.relative_to(root)))
    if actual != set(extracted) | {binary}:
        raise SupervisionError("generation contains unverified files")
    version = "0.1.0"
    if component == "transport/tunnel-client":
        build = json.loads((root / "build.json").read_text())
        version = validate_token(build.get("upstream_version", build.get("version", "")), VER_RE, "version")
    generation = f"{version}-{commit[:8]}" + (f"-{seq}" if tag == "termux-mcp" else "")
    validate_token(generation, VER_RE, "generation")
    return {"sequence": seq, "generation": generation, "commit": commit,
            "manifest": manifest["manifest"], "signature": manifest["signature"],
            "key": manifest["key"], "archive": digest, "binary": extracted[entry]}



def _retirement_json(path):
    def unique(items):
        result = {}
        for name, value in items:
            if name in result:
                raise SupervisionError("duplicate retirement packet field")
            result[name] = value
        return result
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique)


def _retirement_stamp(path):
    meta = owned(path, stat.S_ISREG, single=True)
    if meta.st_mode & 0o077 or not 0 < meta.st_size <= 67108864:
        raise SupervisionError(f"retirement packet file is not private/bounded: {path}")
    return (identity(meta), meta.st_mode, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns)


def _retirement_fields(value, names):
    if not isinstance(value, dict) or set(value) != set(names.split()):
        raise SupervisionError("unexpected retirement input fields")
    return value


def _retirement_hex(value, width=64):
    if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{%d}" % width, value):
        raise SupervisionError("invalid retirement digest")
    return value


def _retirement_sequence(value):
    if type(value) is not int or not 0 < value <= 2147483647:
        raise SupervisionError("invalid retirement sequence")
    return value


def _retirement_wrapper_binary(archive):
    # Compare the original signed archive, not an extracted legacy executable
    # claimed by local checksums. No archive extraction here.
    inventory, sums = {}, None
    seen = set()
    total = 0
    with tarfile.open(archive, "r:gz") as tf:
        for member in tf:
            name = member.name.removeprefix("./")
            if name in ("", ".") and member.isdir():
                name = "."
            elif (not name or name.startswith("/") or str(Path(name)) != name
                  or ".." in Path(name).parts or any(ord(c) < 32 for c in name)):
                raise SupervisionError("unsafe Wrapper archive member")
            if (name in seen or member.linkname or member.sparse is not None
                    or member.type not in (tarfile.REGTYPE, tarfile.AREGTYPE, tarfile.DIRTYPE)
                    or member.size < 0 or (member.isdir() and member.size != 0)):
                raise SupervisionError("invalid Wrapper archive member")
            seen.add(name)
            total += member.size
            if len(seen) > 4096 or total > 268435456:
                raise SupervisionError("Wrapper archive bound exceeded")
            if member.isdir():
                continue
            with tf.extractfile(member) as stream:
                if name == "SHA256SUMS":
                    if member.size > 65536:
                        raise SupervisionError("oversized Wrapper bundle checksums")
                    sums = stream.read().decode("ascii")
                else:
                    inventory[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    entries = {}
    for line in (sums or "").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  ([A-Za-z0-9._/-]+)", line)
        if not match or match[2] in entries:
            raise SupervisionError("invalid Wrapper bundle checksums")
        entries[match[2]] = match[1]
    if entries != inventory or "bin/codex" not in inventory:
        raise SupervisionError("Wrapper bundle inventory mismatch")
    return inventory["bin/codex"]


def _retirement_inputs(home, prefix, packet, work, installer):
    """Immutable input evidence. Only the live existing installer authorizes effects."""
    directories = {}
    def check_directory(directory):
        real_dirs(directory)
        meta = owned(directory, stat.S_ISDIR)
        if not directory.is_absolute() or directory.resolve() != directory:
            raise SupervisionError("noncanonical retirement directory")
        stamp = (identity(meta), meta.st_mode, meta.st_uid)
        if directory in directories and directories[directory] != stamp:
            raise SupervisionError("retirement directory identity changed")
        directories[directory] = stamp
    for directory in (home, prefix, packet, work):
        check_directory(directory)
    if packet.stat().st_mode & 0o077:
        raise SupervisionError("retirement packet directory must be private")
    document = packet / "packet.json"
    digest = _retirement_hex(packet.name)
    if document.stat().st_size > 262144:
        raise SupervisionError("oversized retirement packet")
    files = {}
    def checked(path, expected=None, *, private=True):
        check_directory(path.parent)
        if private:
            stamp = _retirement_stamp(path)
        else:
            meta = owned(path, stat.S_ISREG, single=True)
            if not 0 < meta.st_size <= 67108864:
                raise SupervisionError("retirement input size outside bound")
            stamp = (identity(meta), meta.st_mode, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns)
        actual = sha256_file(path)
        after = path.lstat()
        if (stamp != (identity(after), after.st_mode, after.st_size, after.st_mtime_ns, after.st_ctime_ns)
                or (expected is not None and actual != _retirement_hex(expected))):
            raise SupervisionError(f"retirement input differs: {path}")
        files[path] = stamp
        return actual
    def verify_inputs():
        for directory in directories:
            check_directory(directory)
        for path, stamp in files.items():
            real_dirs(path.parent)
            meta = owned(path, stat.S_ISREG, single=True)
            if stamp != (identity(meta), meta.st_mode, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns):
                raise SupervisionError("retirement input identity changed")
    checked(document, digest)
    data = _retirement_fields(_retirement_json(document),
                              "repo home prefix key commit public wrapper components")
    if (data["repo"] != "humtr/codex" or data["home"] != str(home)
            or data["prefix"] != str(prefix)):
        raise SupervisionError("retirement repo/HOME/PREFIX differs")
    key = checked(home / ".local/lib/codex/wrapper/release-public-key.pem", data["key"], private=False)
    commit = _retirement_hex(data["commit"], 40)
    archives = {tag: {f"{tag}-aarch64-linux-android.tar.gz"}
                for tag in ("codex-ext", "chatgpt-provider", "tunnel-client")}
    archives["termux-mcp"] = {f"{name}-aarch64-linux-android.tar.gz" for name in MCP_BUNDLE_COMPONENTS}
    archives["wrapper"] = {"codex-aarch64-linux-android.tar.gz", "install.sh"}
    public = _retirement_fields(data["public"], "old new")
    for epoch in ("old", "new"):
        _retirement_fields(public[epoch], " ".join(archives))
        for tag, signed_files in archives.items():
            release = _retirement_fields(public[epoch][tag], "id ref sequence assets")
            if type(release["id"]) is not int or release["id"] <= 0:
                raise SupervisionError("invalid approved release ID")
            ref = _retirement_hex(release["ref"], 40)
            seq = _retirement_sequence(release["sequence"])
            names = signed_files | {"SHA256SUMS", "SHA256SUMS.sig"} | {
                n + ".sha256" for n in signed_files if n.endswith(".tar.gz")}
            assets = _retirement_fields(release["assets"], " ".join(names))
            asset_ids = set()
            directory = packet / epoch / tag
            real_dirs(directory)
            if set(p.name for p in directory.iterdir()) != names:
                raise SupervisionError("approved public asset set differs")
            for name, info in assets.items():
                _retirement_fields(info, "id sha256")
                if type(info["id"]) is not int or info["id"] <= 0 or info["id"] in asset_ids:
                    raise SupervisionError("invalid approved asset ID")
                asset_ids.add(info["id"])
                checked(directory / name, info["sha256"])
                if epoch == "new":
                    if tag == "wrapper":
                        fetched = work / name
                    elif name in ("SHA256SUMS", "SHA256SUMS.sig"):
                        fetched = work / ("manifest-" + tag) / name
                    else:
                        binary = name.split("-aarch64-linux-android.tar.gz")[0]
                        fetched = work / ("comp-" + binary) / name
                    checked(fetched, info["sha256"])
            signed = _verified_release_manifest(home, directory, tag, predecessor=epoch == "old")
            if (signed["key"] != key or signed["commit"] != ref or signed["sequence"] != seq
                    or signed["files"] != {name: assets[name]["sha256"] for name in signed_files}):
                raise SupervisionError("approved signed public identity differs")
            for name in signed_files:
                if name.endswith(".tar.gz") and (directory / (name + ".sha256")).read_bytes() != (
                        f'{assets[name]["sha256"]}  {name}\n'.encode("ascii")):
                    raise SupervisionError("approved archive sidecar differs")
            if epoch == "new" and (ref != commit or seq <= public["old"][tag]["sequence"]
                                   or release["id"] != public["old"][tag]["id"]):
                raise SupervisionError("first-epoch source or public sequence differs")
    checked(installer, public["new"]["wrapper"]["assets"]["install.sh"]["sha256"], private=False)
    wrapper = _retirement_fields(data["wrapper"], "old_floor old_binary new_binary upstream original")
    old_floor = _retirement_sequence(wrapper["old_floor"])
    new_sequence = public["new"]["wrapper"]["sequence"]
    if new_sequence <= old_floor:
        raise SupervisionError("first-epoch Wrapper sequence must exceed installed floor")
    # An installed original can differ from the previous public tag. Its
    # actual archived signed evidence must be separately provided, not rebuilt.
    original_spec = _retirement_fields(wrapper["original"], "path assets")
    original = Path(original_spec["path"])
    if original.is_absolute() or ".." in original.parts or str(original) != original_spec["path"]:
        raise SupervisionError("noncanonical original Wrapper directory")
    original = packet / original
    original_names = archives["wrapper"] | {"SHA256SUMS", "SHA256SUMS.sig", "codex-aarch64-linux-android.tar.gz.sha256"}
    if set(p.name for p in original.iterdir()) != original_names:
        raise SupervisionError("original Wrapper asset set differs")
    _retirement_fields(original_spec["assets"], " ".join(original_names))
    for name in original_names:
        checked(original / name, original_spec["assets"][name])
    signed = _verified_release_manifest(home, original, "wrapper", predecessor=True)
    if (signed["sequence"] != old_floor or signed["key"] != key
            or signed["files"] != {name: sha256_file(original / name) for name in archives["wrapper"]}):
        raise SupervisionError("original Wrapper signed identity differs")
    archive = "codex-aarch64-linux-android.tar.gz"
    if (original / (archive + ".sha256")).read_bytes() != f'{signed["files"][archive]}  {archive}\n'.encode():
        raise SupervisionError("original Wrapper sidecar differs")
    if (_retirement_wrapper_binary(original / archive) != _retirement_hex(wrapper["old_binary"])
            or _retirement_wrapper_binary(packet / "new/wrapper" / archive) != _retirement_hex(wrapper["new_binary"])
            or checked(work / "extract/bin/codex", wrapper["new_binary"], private=False) != wrapper["new_binary"]):
        raise SupervisionError("Wrapper original/successor executable differs")
    if wrapper["upstream"] != "none":
        _retirement_hex(wrapper["upstream"])
    scopes = _retirement_fields(data["components"], " ".join(RELEASE_COMPONENTS))
    for component, binary in RELEASE_COMPONENTS.items():
        scope = _retirement_fields(scopes[component], "old_floor current previous entries original domain ext_alias")
        old_floor = _retirement_sequence(scope["old_floor"])
        current = validate_token(scope["current"], VER_RE, "legacy current")
        previous = scope["previous"]
        if previous is not None:
            validate_token(previous, VER_RE, "legacy previous")
        if (not isinstance(scope["entries"], dict) or not 0 < len(scope["entries"]) <= 512
                or current not in scope["entries"] or previous == current
                or (previous is not None and previous not in scope["entries"])):
            raise SupervisionError("invalid approved legacy inventory")
        sequences = set()
        for name, entry in scope["entries"].items():
            validate_token(name, VER_RE, "legacy generation")
            _retirement_fields(entry, "inode sequence commit manifest signature key archive tag")
            if (not isinstance(entry["inode"], list) or len(entry["inode"]) != 2
                    or any(type(n) is not int or n <= 0 for n in entry["inode"])):
                raise SupervisionError("invalid approved legacy inode")
            seq = _retirement_sequence(entry["sequence"])
            if seq > old_floor or seq in sequences:
                raise SupervisionError("conflicting/above-floor legacy inventory")
            sequences.add(seq)
            _retirement_hex(entry["commit"], 40)
            for field in ("manifest", "signature", "key", "archive"):
                _retirement_hex(entry[field])
            if entry["key"] != key:
                raise SupervisionError("legacy metadata key differs")
        original = Path(scope["original"])
        if original.is_absolute() or ".." in original.parts or str(original) != scope["original"]:
            raise SupervisionError("noncanonical original component archive")
        scope["archive_source"] = packet / original
        checked(scope["archive_source"], scope["entries"][current]["archive"])
        tag = "termux-mcp" if binary in MCP_BUNDLE_COMPONENTS else binary
        scope["source"] = work / ("comp-" + binary) / "candidate"
        target = artifact_identity(home, scope["source"], component, binary)
        new = public["new"][tag]
        name = f"{binary}-aarch64-linux-android.tar.gz"
        if (target["key"] != key or target["commit"] != commit or target["sequence"] != new["sequence"]
                or target["sequence"] <= old_floor or target["generation"] in scope["entries"]
                or target["archive"] != new["assets"][name]["sha256"]
                or target["manifest"] != new["assets"]["SHA256SUMS"]["sha256"]
                or target["signature"] != new["assets"]["SHA256SUMS.sig"]["sha256"]):
            raise SupervisionError("prepared successor identity differs")
        scope.update(target=target, all=scopes, verify_inputs=verify_inputs)
    helper = scopes["transport/tunnel-client"]["source"] / "scripts/runit_service.py"
    helper_hash = checked(helper, private=False)
    if (checked(installer.parent / "scripts/runit_service.py", helper_hash, private=False) != helper_hash
            or Path(__file__).resolve() != helper):
        raise SupervisionError("not the exact verified successor tunnel helper")
    verify_inputs()
    return data, verify_inputs

def read_floor(home: Path, binary: str) -> tuple[Path, int]:
    path = home / ".local/share/codex/components" / (binary + ".sequence")
    if not exists(path):
        return path, 0
    owned(path, stat.S_ISREG, single=True)
    value = path.read_text()
    if not re.fullmatch(r"(0|[1-9][0-9]{0,9})\n?", value) or int(value) > 2147483647:
        raise SupervisionError("invalid component floor")
    return path, int(value)


def proc_start_ticks(pid: int) -> int | None:
    try:
        raw = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return None
    parts = raw.rsplit(") ", 1)
    if len(parts) != 2:
        return None
    fields = parts[1].split()
    if len(fields) < 20 or fields[0] in ("Z", "X"):
        return None
    try:
        return int(fields[19])
    except ValueError:
        return None


def proc_exe_path(pid: int) -> str | None:
    try:
        return os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None


def proc_identity(pid: int) -> dict:
    """Contemporaneous positive process identity, never infer from pid alone."""
    try:
        if not isinstance(pid, int) or pid <= 0:
            return {}
        start = proc_start_ticks(pid)
        if not start or start <= 0:
            return {}
        root = Path(f"/proc/{pid}")
        uid = root.stat().st_uid
        status = (root / "status").read_text()
        uids = re.search(r"^Uid:\s+(\d+)\s+(\d+)\s+(\d+)\s+(\d+)\s*$", status, re.M)
        exe = os.readlink(root / "exe")
        image = identity((root / "exe").stat())
        if (not uids or any(int(value) != uid for value in uids.groups())
                or uid != os.getuid() or proc_start_ticks(pid) != start
                or os.readlink(root / "exe") != exe
                or identity((root / "exe").stat()) != image):
            return {}
        return {"pid": pid, "start_ticks": start, "uid": uid, "exe": exe, "image": image}
    except (OSError, ValueError):
        return {}


def proc_children(pid: int, start_ticks: int) -> list[tuple[int, int, str]] | None:
    children: list[tuple[int, int, str]] = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError:
        return None
    for entry in entries:
        if not entry.name.isdigit():
            continue
        try:
            fields = (entry / "stat").read_text().rsplit(") ", 1)[1].split()
            if int(fields[1]) == pid and fields[0] not in ("Z", "X"):
                try:
                    exe = os.readlink(entry / "exe")
                except OSError:
                    exe = ""
                child_pid, child_ticks = int(entry.name), int(fields[19])
                if proc_start_ticks(child_pid) == child_ticks:
                    children.append((child_pid, child_ticks, exe))
        except (OSError, ValueError, IndexError):
            continue
    return children if proc_start_ticks(pid) == start_ticks else None


def proc_child_exes(pid: int, start_ticks: int) -> list[str]:
    return [exe for _, _, exe in proc_children(pid, start_ticks) or ()]


def normalize_command(cmd: list[str] | str | None) -> list[str] | None:
    if cmd is None:
        return None
    if isinstance(cmd, str):
        tokens = shlex.split(cmd)
    elif len(cmd) == 1 and any(ch.isspace() for ch in cmd[0]):
        tokens = shlex.split(cmd[0])
    else:
        tokens = list(cmd)
    if not tokens:
        raise SupervisionError("command must not be empty")
    return tokens


def command_failure(cmd: list[str], label: str, fallback: str | None = None, *, timeout: float = 10) -> str | None:
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return f"{label} timed out"
    except OSError as err:
        return str(err)
    if result.returncode != 0:
        return (result.stderr or result.stdout).strip()[:200] or fallback or f"exit {result.returncode}"
    return None


def preprocess_cli_argv(argv: list[str]) -> list[str]:
    """Normalize `--arg <val>` and `--readiness-cmd`/`--busy-check-cmd` tokens
    so hyphenated subcommand flags (e.g. `curl -fsS http://...` or `--arg --profile`)
    are never misparsed as `runit_service.py` options by argparse.
    """
    out: list[str] = []
    i = 0
    n = len(argv)
    while i < n:
        tok = argv[i]
        if tok == "--arg" and i + 1 < n:
            out.append(f"--arg={argv[i + 1]}")
            i += 2
            continue
        if tok in ("--readiness-cmd", "--busy-check-cmd"):
            j = i + 1
            collected: list[str] = []
            while j < n:
                nxt = argv[j]
                flag_name = nxt.split("=", 1)[0]
                if flag_name in KNOWN_CLI_FLAGS:
                    break
                collected.append(nxt)
                j += 1
            if not collected:
                # Let argparse produce its normal missing-argument error.
                out.append(tok)
                i += 1
                continue
            if len(collected) == 1:
                cmd_str = collected[0]
            else:
                cmd_str = shlex.join(collected)
            out.append(f"{tok}={cmd_str}")
            i = j
            continue
        out.append(tok)
        i += 1
    return out


def validate_component_path(value: str) -> str:
    parts = value.split("/")
    if not (1 <= len(parts) <= 3):
        raise SupervisionError(f"invalid component path: {value!r}")
    for seg in parts:
        validate_token(seg, NAME_RE, "component")
    return "/".join(parts)


class ServiceSupervisor:
    def __init__(
        self,
        *,
        component: str,
        binary_name: str,
        service_name: str,
        runner_component: str | None = None,
        runner_binary: str | None = None,
        companion_services: list[str] | tuple[str, ...] | None = None,
        home: Path | None = None,
        prefix: Path | None = None,
        sv_bin: str = "sv",
        proc_reader=None,
    ):
        self.component = validate_component_path(component)
        self.binary_name = validate_token(binary_name, NAME_RE, "binary_name")
        self.service_name = validate_token(service_name, NAME_RE, "service_name")
        if (runner_component is None) != (runner_binary is None):
            raise SupervisionError(
                "--runner-component and --runner-binary must either both be set or both be omitted"
            )
        self.runner_component = (
            validate_component_path(runner_component) if runner_component is not None else None
        )
        self.runner_binary = (
            validate_token(runner_binary, NAME_RE, "runner_binary")
            if runner_binary is not None
            else None
        )
        companions = tuple(validate_token(name, NAME_RE, "companion_service")
                           for name in companion_services or ())
        self.companion_services = tuple(dict.fromkeys(
            name for name in companions if name != self.service_name
        ))
        if self.component == "providers/chatgpt" and companions != self.companion_services:
            raise SupervisionError("duplicate or primary Provider companion declaration")
        self.home = home or Path.home()
        self.prefix = prefix or Path(os.environ.get("PREFIX", "/data/data/com.termux/files/usr"))
        self.sv_bin = sv_bin
        self._proc_reader = proc_reader
        self._retirement_scope = None  # Direct-child, packet-bound predecessor only.

        self.comp_root = self.home / ".local/lib/codex" / self.component
        self.generations_dir = self.comp_root / "generations"
        self.current_link = self.comp_root / "current"
        self.previous_link = self.comp_root / "previous"
        self.service_dir = self.prefix / "var/service" / self.service_name
        self.state_dir = self.home / ".local/state/codex/services" / self.service_name
        self.active_marker_path = self.state_dir / "active-generation.json"

        if self.runner_component is not None and self.runner_binary is not None:
            self.runner_root: Path | None = self.home / ".local/lib/codex" / self.runner_component
            self.runner_generations_dir: Path | None = self.runner_root / "generations"
            self.runner_current_link: Path | None = self.runner_root / "current"
        else:
            self.runner_root = None
            self.runner_generations_dir = None
            self.runner_current_link = None

    @property
    def has_runner(self) -> bool:
        return self.runner_component is not None and self.runner_binary is not None

    def generation_dir(self, version: str) -> Path:
        validate_token(version, VER_RE, "version")
        return self.generations_dir / version

    def generation_binary(self, version: str) -> Path:
        return self.generation_dir(version) / self.binary_name

    def _read_link_version(self, link: Path) -> str | None:
        if not link.is_symlink():
            return None
        target = os.readlink(link)
        prefix = "generations/"
        if not target.startswith(prefix):
            return None
        ver = target[len(prefix) :].strip("/")
        if VER_RE.fullmatch(ver):
            return ver
        return None

    def _selected_from_links(self, root: Path, binary_name: str, component: str) -> dict:
        return self._generation_info(
            version=self._read_link_version(root / "current"),
            previous=self._read_link_version(root / "previous"),
            generations_dir=root / "generations", binary_name=binary_name, component=component,
        )

    def _generation_info(
        self, *, version: str | None, previous: str | None,
        generations_dir: Path, binary_name: str, component: str,
    ) -> dict:
        directory = generations_dir / version if version is not None else None
        bin_path = directory / binary_name if directory is not None else None
        info = {"version": version, "previous_version": previous,
                "binary_path": str(bin_path) if bin_path is not None else None,
                "binary_sha256": None, "valid": False}
        if directory is None:
            return info
        try:
            real_dirs(directory)
            exact = (self._artifact(version) if self._retirement_scope is not None
                     and component == self.component and generations_dir == self.generations_dir
                     else artifact_identity(self.home, directory, component, binary_name))
            if exact["generation"] != version or exact["sequence"] > read_floor(self.home, binary_name)[1]:
                return info
        except (SupervisionError, OSError, ValueError, subprocess.TimeoutExpired, tarfile.TarError):
            return info
        info.update(binary_path=str(bin_path.resolve()), binary_sha256=exact["binary"], valid=True)
        return info

    def _strict_link(self, link: Path) -> str | None:
        if not exists(link):
            return None
        meta = link.lstat()
        if not stat.S_ISLNK(meta.st_mode) or meta.st_uid != os.getuid():
            raise SupervisionError(f"invalid selection pointer: {link}")
        target = os.readlink(link)
        if not target.startswith("generations/"):
            raise SupervisionError(f"invalid selection pointer: {link}")
        return validate_token(target.removeprefix("generations/"), VER_RE, "generation")

    def _artifact(self, version: str, *, archive_source=None) -> dict:
        if self._retirement_scope is not None and version == self._retirement_scope["current"]:
            info = self._retirement_predecessor(self.generation_dir(version))
        else:
            info = artifact_identity(self.home, self.generation_dir(version),
                                     self.component, self.binary_name, archive_source=archive_source)
        if info["generation"] != version:
            raise SupervisionError("artifact generation name differs from signed identity")
        return info

    def _pair(self, *, admitted=True) -> dict:
        pair = {}
        _, floor = read_floor(self.home, self.binary_name)
        for name, path in (("current", self.current_link), ("previous", self.previous_link)):
            version = self._strict_link(path)
            if version is None:
                pair[name] = None
            else:
                info = self._artifact(version)
                if admitted and info["sequence"] > floor:
                    raise SupervisionError("selected artifact above durable floor")
                pair[name] = {"version": version, "artifact": info}
        if pair["current"] is None and pair["previous"] is not None:
            raise SupervisionError("previous without current")
        if pair["current"] is not None and pair["current"] == pair["previous"]:
            # A legal intermediate pair is handled by intent reconciliation.
            if not exists(self.comp_root / ".selection-intent.json"):
                raise SupervisionError("ambiguous equal selection pair")
        return pair

    def _intent_free(self) -> None:
        if exists(self.comp_root / ".selection-intent.json"):
            raise SupervisionError("selection intent pending; explicit offline recovery required")

    def _check_related_pairs(self):
        for root in self._component_roots():
            if root == self.comp_root or not exists(root):
                continue
            component = str(root.relative_to(self.home / ".local/lib/codex"))
            other = ServiceSupervisor(component=component, binary_name=RELEASE_COMPONENTS[component],
                                      service_name=self.service_name, home=self.home, prefix=self.prefix)
            if self._retirement_scope is not None:
                other._retirement_scope = self._retirement_scope["all"][component]
                other._retirement_state(require_prepared=True)
            other._intent_free()
            other._pair()

    def _component_roots(self):
        """Finite existing managed domain; no custom service or arbitrary script parser."""
        if RELEASE_COMPONENTS.get(self.component) != self.binary_name:
            raise SupervisionError("unknown managed component")
        base = self.home / ".local/lib/codex"
        components = {self.component}
        if self.component == "transport/tunnel-client":
            components.update(c for c in RELEASE_COMPONENTS if c.startswith("mcp/"))
        elif self.component.startswith("mcp/"):
            components.add("transport/tunnel-client")
        if self.runner_component is not None and (
                not self.component.startswith("mcp/") or
                self.runner_component != "transport/tunnel-client" or
                self.runner_binary != "tunnel-client"):
            raise SupervisionError("unsupported runner domain")
        return sorted(base / c for c in components)

    def _service_names(self):
        if self.component == "ext":
            return []
        if self.component == "providers/chatgpt":
            return ["chatgpt-provider"]
        if self.component == "transport/tunnel-client":
            return sorted(f"termux-{name}-{suffix}" for name in ("shell", "codex", "chatgpt")
                          for suffix in ("mcp", "tunnel"))
        short = self.component.split("/")[-1]
        return [short + "-mcp", short + "-tunnel"]

    @staticmethod
    def _service_component(name):
        return ("providers/chatgpt" if NAME_RE.fullmatch(name) and PROVIDER_SERVICE_RE.fullmatch(name) else
                "transport/tunnel-client" if name.endswith("-tunnel") else
                "mcp/" + name.removesuffix("-mcp"))

    def _configured_tunnel(self, short):
        config = self.home / ".config/codex/tunnels" / (short + ".yaml")
        if not exists(config):
            for ancestor in config.parents:
                if exists(ancestor) and not stat.S_ISDIR(ancestor.lstat().st_mode):
                    raise SupervisionError("non-real tunnel config ancestor")
            return None
        real_dirs(config.parent)
        meta = owned(config, stat.S_ISREG, single=True)
        if meta.st_size > 65536:
            raise SupervisionError("unsupported tunnel config size")
        # Recognize only the existing generated scalar/list layout of the MCP
        # section. This is deliberately not a general YAML interpreter. The
        # actual external owner must exclude custom/overridden consumers.
        section = None
        mode = None
        sockets = []
        commands = []
        seen = set()
        fields = set()
        data = config.read_bytes()
        after = owned(config, stat.S_ISREG, single=True)
        if (len(data) != meta.st_size or len(data) > 65536
                or (identity(meta), meta.st_mode, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns)
                != (identity(after), after.st_mode, after.st_size, after.st_mtime_ns, after.st_ctime_ns)):
            raise SupervisionError("tunnel config changed")
        for raw in data.decode("utf-8").splitlines():
            if not raw.strip() or raw.lstrip().startswith("#"):
                continue
            if "\t" in raw:
                raise SupervisionError("unsupported tunnel config indentation")
            indent = len(raw) - len(raw.lstrip(" "))
            line = raw.strip()
            if indent == 0:
                top = re.fullmatch(r"([A-Za-z_][A-Za-z0-9_-]*):(?: (.*))?", line)
                if not top or top[1] in seen:
                    raise SupervisionError("unknown or duplicate top-level tunnel config")
                seen.add(top[1])
                if top[1] == "mcp" and top[2]:
                    raise SupervisionError("noncanonical MCP config section")
                section = top[1] if not top[2] else None
                continue
            if section != "mcp":
                continue
            if indent == 2 and line in ("server_urls:", "commands:"):
                if mode is not None:
                    raise SupervisionError("ambiguous tunnel MCP config")
                mode = line[:-1]
                continue
            if indent == 2 and re.fullmatch(
                    r"(?:oauth_discovery|startup_wait_timeout|max_concurrent_requests): [A-Za-z0-9_-]+", line):
                key = line.split(":", 1)[0]
                if key in fields:
                    raise SupervisionError("duplicate MCP option")
                fields.add(key)
                continue
            if indent == 4 and line == "- channel: main" and mode and "channel" not in fields:
                fields.add("channel")
                continue
            if indent == 6 and mode == "server_urls" and re.fullmatch(
                    r'url: "?http://localhost/mcp"?', line) and "url" not in fields:
                fields.add("url")
                continue
            match = re.fullmatch(r"(unix_socket|command): (.+)", line)
            if match and indent == 6 and "channel" in fields:
                value = match[2]
                # Only exact plain or quoted scalar paths are supported.
                if value.startswith('"'):
                    value = json.loads(value)
                elif value.startswith("'") and value.endswith("'"):
                    value = value[1:-1]
                if not isinstance(value, str):
                    raise SupervisionError("unknown tunnel MCP path")
                (sockets if match[1] == "unix_socket" else commands).append(value)
                continue
            raise SupervisionError("unsupported MCP config structure")
        worker = short + "-mcp"
        worker_path = self.home / ".local/lib/codex/mcp" / short / "current" / worker
        socket = self.home / ".local/state/codex/services" / worker / "mcp.sock"
        digest = hashlib.sha256(data).hexdigest()
        if mode == "server_urls" and sockets == [str(socket)] and not commands:
            return "uds", digest
        if mode == "commands" and commands == [str(worker_path)] and not sockets:
            return "legacy", digest
        raise SupervisionError("unrecognized or contradictory tunnel MCP domain")

    def _provider_config_identity(self, name, args, environment):
        profile = name.removeprefix("chatgpt-provider")
        config = self.home / ".config/codex/providers" / ("chatgpt" + profile + ".toml")
        expected = ["serve", "--config", str(config)] if profile else ["serve"]
        if args != expected or environment.get("HOME", str(self.home)) != str(self.home):
            raise SupervisionError("unknown Provider service arguments or home")
        # The Provider owns TOML semantics. Bind only the exact owned config
        # identity and digest here; no config contents or effective profile
        # claims leave the supervisor. An absent canonical default is supported.
        if not exists(config) and not profile:
            for ancestor in config.parents:
                if exists(ancestor) and not stat.S_ISDIR(ancestor.lstat().st_mode):
                    raise SupervisionError("non-real Provider config ancestor")
            return None
        real_dirs(config.parent)
        parent = owned(config.parent, stat.S_ISDIR)
        meta = owned(config, stat.S_ISREG, single=True)
        def observed(m):
            return (identity(m), m.st_uid, m.st_mode, m.st_nlink, m.st_size,
                    m.st_mtime_ns, m.st_ctime_ns)
        digest = hashlib.sha256()
        fd = os.open(config, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as stream:
            if observed(os.fstat(stream.fileno())) != observed(meta):
                raise SupervisionError("Provider config changed")
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
            if observed(os.fstat(stream.fileno())) != observed(meta):
                raise SupervisionError("Provider config changed")
        real_dirs(config.parent)
        if (identity(owned(config.parent, stat.S_ISDIR)) != identity(parent)
                or observed(owned(config, stat.S_ISREG, single=True)) != observed(meta)):
            raise SupervisionError("Provider config changed")
        return (str(config), *identity(meta), meta.st_uid, meta.st_mode,
                *identity(parent), digest.hexdigest())

    def _registration_plan(self, name, args, environment):
        if self._service_component(name) == "providers/chatgpt":
            return "provider", self._provider_config_identity(name, args, environment)
        if name.endswith("-mcp"):
            socket = self.home / ".local/state/codex/services" / name / "mcp.sock"
            if args != ["--unix-socket", str(socket)]:
                raise SupervisionError("unknown direct MCP worker arguments")
            return "worker", None
        short = name.removesuffix("-tunnel")
        config = self.home / ".config/codex/tunnels" / (short + ".yaml")
        expected = ["run", "--admin-ui.codex-enabled=false", "--config", str(config)]
        plan = self._configured_tunnel(short)
        if not plan or args != (expected if plan[0] == "uds" else
                               [*expected, "--mcp.stdio-send-initialized-notification"]):
            raise SupervisionError("unknown tunnel service arguments or config")
        if environment.get("ADMIN_UI_CODEX_ENABLED", "") not in ("","false","False","FALSE","f","F","0"):
            raise SupervisionError("enabled Codex bridge in registration")
        return plan

    def _check_group(self, registry):
        """One finite actual/prospective plan, including configured absent members.
        A valid worker-first UDS enrollment may be incomplete as registration,
        never as selected-artifact proof or active readback.
        """
        configs = {name.removesuffix("-tunnel"): self._configured_tunnel(name.removesuffix("-tunnel"))
                   for name in self._service_names() if name.endswith("-tunnel")}
        required = {name: registration[5] for name, registration in registry.items()}
        if self.component == "providers/chatgpt":
            if registry and "chatgpt-provider" not in registry:
                raise SupervisionError("required canonical Provider registration absent")
            if self.companion_services and set(registry) - {self.service_name} != set(self.companion_services):
                raise SupervisionError("expected Provider companions differ from actual group")
            if len({v[0].name.startswith(".codex-offline-") for v in registry.values()}) > 1:
                raise SupervisionError("mixed visible and hidden Provider group")
            identities = [v[6][1:3] for v in registry.values() if v[6] is not None]
            if len(set(identities)) != len(identities):
                raise SupervisionError("aliased Provider config")
        for short, configured in configs.items():
            worker, tunnel = short + "-mcp", short + "-tunnel"
            direct, transport = registry.get(worker), registry.get(tunnel)
            if transport and (not configured or transport[5:] != configured):
                raise SupervisionError("tunnel registration differs from configured plan")
            if direct and (direct[5] != "worker" or (configured and configured[0] == "legacy")):
                raise SupervisionError("mixed legacy and direct MCP consumers")
            if configured and configured[0] == "uds" and (direct or transport):
                required.update({worker: "worker", tunnel: "uds"})
                if not direct:
                    raise SupervisionError("required direct MCP companion absent")
        if self.has_runner:
            entry = registry.get(self.service_name)
            if entry is not None and entry[5] != "legacy":
                raise SupervisionError("runner declaration differs from actual registration")
        if self.component.startswith("mcp/") and self.service_name.endswith("-tunnel") and not self.has_runner:
            raise SupervisionError("missing legacy runner declaration")
        return {"configs": configs, "required": required}

    def _required_components(self, plan):
        result = {self._service_component(name) for name in plan["required"]}
        result.update("mcp/" + name.removesuffix("-tunnel")
                      for name, mode in plan["required"].items() if mode == "legacy")
        return result

    def _group_selected(self, plan, selections):
        return all(selections.get(component, {}).get("pair", {}).get("current") is not None
                   for component in self._required_components(plan))

    def _registration_descriptor(self, path, name, parent_meta, *, published_path=None):
        meta = owned(path, stat.S_ISDIR)
        run = path / "run"
        log = path / "log"
        owned(run, stat.S_ISREG, single=True)
        owned(log, stat.S_ISDIR)
        owned(log / "run", stat.S_ISREG, single=True)
        # Only the generated shell format is recognized. Validate complete
        # syntax without executing the script or interpreting arbitrary shell.
        lines = run.read_text().splitlines()
        if lines[:3] != ["#!/bin/sh", "set -eu", "exec 2>&1"] or len(lines) < 4:
            raise SupervisionError(f"unknown generated run script: {run}")
        environment = {}
        for line in lines[3:-1]:
            parts = shlex.split(line)
            if len(parts) != 2 or parts[0] != "export" or not re.fullmatch(
                    r"[A-Za-z_][A-Za-z0-9_]*=.*", parts[1]):
                raise SupervisionError("unknown generated environment")
            if line != f"export {shlex.quote(parts[1].split('=',1)[0])}={shlex.quote(parts[1].split('=',1)[1])}":
                raise SupervisionError("noncanonical generated environment")
            k, v = parts[1].split("=",1)
            if k in environment:
                raise SupervisionError("duplicate generated environment")
            environment[k] = v
        argv = shlex.split(lines[-1])
        if len(argv) < 2 or argv[0] != "exec" or lines[-1] != "exec " + shlex.join(argv[1:]):
            raise SupervisionError("unknown generated exec")
        base = self.home / ".local/lib/codex"
        comp = self._service_component(name)
        expected = base / comp / "current" / RELEASE_COMPONENTS[comp]
        if argv[1] != str(expected):
            raise SupervisionError("unexpected service executable domain")
        mode, config_digest = self._registration_plan(name, argv[2:], environment)
        log_out = self.home / ".local/state/codex/services" / name / "log"
        if (log / "run").read_text() != f"#!/bin/sh\nexec svlogd -tt {shlex.quote(str(log_out))}\n":
            raise SupervisionError("unknown generated logger")
        if not os.access(run, os.X_OK) or not os.access(log / "run", os.X_OK):
            raise SupervisionError("non-executable registration")
        return (published_path or path, identity(meta), sha256_file(run),
                        sha256_file(log / "run"), identity(parent_meta), mode, config_digest)

    def _registry(self):
        """Snapshot exact standard visible/hidden registrations, including invalid aliases.
        Custom/alternate registration proof remains an external transition prerequisite.
        """
        parent = self.prefix / "var/service"
        names = self._service_names()
        provider = self.component == "providers/chatgpt"
        def supported(name):
            return self._service_component(name) == self.component if provider else name in names
        if not supported(self.service_name) and self.component != "ext":
            raise SupervisionError("unsupported service name")
        if any(not supported(name) for name in self.companion_services):
            raise SupervisionError("unknown required companion")
        if not exists(parent):
            # No directory creation while merely checking registration.
            for ancestor in parent.parents:
                if exists(ancestor) and not stat.S_ISDIR(ancestor.lstat().st_mode):
                    raise SupervisionError("non-real registration ancestor")
            return {}
        real_dirs(parent)
        parent_meta = owned(parent, stat.S_ISDIR)
        if provider:
            # Observe the complete existing generated roster, not just the
            # caller's expected companions. Include physically hidden names.
            names = sorted(set(names) | {name for path in parent.iterdir()
                            if supported(name := path.name.removeprefix(".codex-offline-"))})
        result = {}
        for name in names:
            visible, hidden = parent / name, parent / (".codex-offline-" + name)
            paths = [x for x in (visible, hidden) if exists(x)]
            if len(paths) > 1:
                raise SupervisionError("both hidden and visible registration")
            if not paths:
                continue
            path = paths[0]
            result[name] = self._registration_descriptor(path, name, parent_meta)
        # An alternate visible alias to a known hidden/visible inode is not a
        # distinct valid native registration. Refuse rather than follow it.
        identities = {v[1] for v in result.values()}
        for path in parent.iterdir():
            name = path.name.removeprefix(".codex-offline-") if provider else path.name
            if name in names or (path.name.startswith(".") and name == path.name):
                continue
            try:
                meta = path.stat()
            except FileNotFoundError:
                if path.is_symlink():
                    raise SupervisionError("unknown dangling watched alias")
                continue
            if identity(meta) in identities:
                raise SupervisionError("alternate watched registration")
            # Other custom scripts using a managed stable binary cannot be
            # inferred absent; external inventory remains required.
            if stat.S_ISDIR(meta.st_mode):
                run = path / "run"
                if not regular_file(run):
                    continue
                script = run.read_text()
                # An exact standard sibling tunnel uses the shared runner,
                # not this MCP's selected image. Validate its actual generated
                # registration/config with the same finite parser. The shared
                # runner lock serializes compatible sibling writers; selecting
                # this MCP does not change the sibling or the runner.
                siblings = {c.removeprefix("mcp/") + "-tunnel" for c in RELEASE_COMPONENTS
                            if c.startswith("mcp/")}
                if self.component.startswith("mcp/") and path.name in siblings:
                    self._registration_descriptor(path, path.name, parent_meta)
                    if str(self.comp_root / "current") in script:
                        raise SupervisionError("custom managed consumer")
                    continue
                if any(str(root / "current") in script for root in self._component_roots()):
                    raise SupervisionError("custom managed consumer")
        return result

    @contextmanager
    def _activation_lock(self, *, installer=False, exclusive_create=None):
        # Existing roots are never silently created by selection.
        roots = self._component_roots()
        if exclusive_create is not None and (self.component != "ext" or roots != [self.comp_root]):
            raise SupervisionError("exclusive initial lock creation limited to Ext")
        with ExitStack() as stack:
            checks = []
            root_ids = {}
            present = [root for root in roots if exists(root)]
            if self.comp_root not in present:
                raise SupervisionError("component root is not published by its creator")
            for root in present:
                real_dirs(root)
                root_ids[root] = identity(owned(root, stat.S_ISDIR))
                checks.append(stack.enter_context(stable_lock(
                    root / ".activation.lock", create=installer, exclusive_create=exclusive_create)))
            def verify():
                if [root for root in roots if exists(root)] != present:
                    raise SupervisionError("affected root scope changed")
                for root in present:
                    real_dirs(root)
                    if identity(owned(root, stat.S_ISDIR)) != root_ids[root]:
                        raise SupervisionError("component root identity changed")
                for check in checks:
                    check()
            verify()
            yield verify
            verify()

    def _selection_domain(self, registry, *, absent_ext_lock=False):
        # Captured only while the existing canonical root/native locks are
        # held. Persist exactly this transient transaction's originating
        # domain, not a reusable maintenance assertion.
        def item(path, kind, *, single=False, content=False):
            meta = owned(path, kind, single=single)
            return [str(path), *identity(meta), meta.st_uid, meta.st_mode,
                    sha256_file(path) if content else None]

        roots = {}
        for root in self._component_roots():
            roots[str(root)] = ([item(root, stat.S_ISDIR),
                                 (None if absent_ext_lock and self.component == "ext"
                                  and not exists(root / ".activation.lock") else
                                  item(root / ".activation.lock", stat.S_ISREG, single=True))]
                                if exists(root) else None)
        parent = self.prefix / "var/service"
        services = {}
        for name, registration in sorted(registry.items()):
            path = registration[0]
            native, logger = path / "supervise", path / "log/supervise"
            if path.name != ".codex-offline-" + name:
                raise SupervisionError("watched registration is not offline")
            services[name] = {
                "registration": registration,
                "run": item(path / "run", stat.S_ISREG, single=True, content=True),
                "log": item(path / "log", stat.S_ISDIR),
                "log_run": item(path / "log/run", stat.S_ISREG, single=True, content=True),
                "native": item(native, stat.S_ISDIR),
                "native_lock": item(native / "lock", stat.S_ISREG, single=True),
                "control": item(native / "control", stat.S_ISFIFO),
                "logger": item(logger, stat.S_ISDIR),
                "logger_control": item(logger / "control", stat.S_ISFIFO),
                "logger_lock": (item(logger / "lock", stat.S_ISREG, single=True)
                                if exists(logger / "lock") else None),
                "down": item(path / "down", stat.S_ISREG, single=True, content=True),
            }
        plan = self._check_group(registry)
        configs = {short: (item(self.home / ".config/codex/tunnels" / (short + ".yaml"),
                                stat.S_ISREG, single=True, content=True)
                           if configured else None)
                   for short, configured in plan["configs"].items()}
        if any(configured and configs[short][-1] != configured[1]
               for short, configured in plan["configs"].items()):
            raise SupervisionError("selection config changed")
        # JSON canonical form is identical in memory and after process exit.
        return json.loads(json.dumps({
            "mode": "offline" if registry else "unregistered",
            "roots": roots, "names": sorted(set(self._service_names()) | registry.keys()),
            "service_parent": item(parent, stat.S_ISDIR) if exists(parent) else [str(parent), None],
            "plan": plan, "configs": configs, "services": services,
        }, default=str, sort_keys=True))

    @contextmanager
    def _offline_domain(self, verify_roots):
        original = self._registry()
        plan = self._check_group(original)
        if original and self.service_name not in original:
            raise SupervisionError("required primary registration absent")
        if set(plan["required"]) != set(original) or any(n not in original for n in self.companion_services):
            raise SupervisionError("required companion absent")
        if any(path.name != ".codex-offline-" + name
               for name, (path, *_) in original.items()):
            raise SupervisionError("watched registration is not offline")
        if not original and not exists(self.current_link) and not (
                self.component == "ext" and exists(self.comp_root / ".selection-intent.json")):
            raise SupervisionError("unknown unregistered namespace")
        domain = self._selection_domain(original)
        with ExitStack() as stack:
            checks = []
            for name, (path, *_rest) in sorted(original.items()):
                native, logger = path / "supervise", path / "log/supervise"
                real_dirs(native)
                real_dirs(logger)
                checks.append(stack.enter_context(stable_lock(native / "lock")))
                if exists(logger / "lock"):
                    checks.append(stack.enter_context(stable_lock(logger / "lock")))
                marker = path / "down"
                mark = owned(marker, stat.S_ISREG, single=True)
                fd = os.open(marker, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                stack.callback(os.close, fd)
                if identity(os.fstat(fd)) != identity(mark):
                    raise SupervisionError("down marker identity changed")
                os.fsync(fd)
                for directory in (logger, native, path, path.parent):
                    fsync_dir(directory)
                def check_marker(marker=marker, fd=fd):
                    if identity(owned(marker, stat.S_ISREG, single=True)) != identity(os.fstat(fd)):
                        raise SupervisionError("down marker identity changed")
                checks.append(check_marker)
            def verify():
                verify_roots()
                for check in checks:
                    check()
                if self._selection_domain(self._registry()) != domain:
                    raise SupervisionError("offline native or registration domain changed")
            verify()
            yield verify, domain
            verify()

    def _verify_record_pair(self, pair):
        if not isinstance(pair, dict) or set(pair) != {"current", "previous"}:
            raise SupervisionError("invalid pair intent")
        _, floor = read_floor(self.home, self.binary_name)
        for entry in pair.values():
            if entry is not None:
                if not isinstance(entry, dict) or set(entry) != {"version", "artifact"}:
                    raise SupervisionError("invalid intent identity")
                actual = self._artifact(entry["version"])
                if actual != entry["artifact"] or actual["sequence"] > floor:
                    raise SupervisionError("intent artifact identity changed")
        if pair["current"] is None and pair["previous"] is not None:
            raise SupervisionError("invalid intent pair")
        if pair["current"] is not None and pair["current"] == pair["previous"]:
            raise SupervisionError("invalid repeated pair")
        return pair

    def _write_pointer(self, name, entry, verify):
        verify()
        path = self.comp_root / name
        if entry is None:
            if self._strict_link(path) is not None:
                path.unlink()
                fsync_dir(self.comp_root)
        else:
            atomic_symlink(path, "generations/" + entry["version"])
        if self._strict_link(path) != (entry and entry["version"]):
            raise SupervisionError("selection pointer readback failed")
        verify()

    def _read_selection_intent(self, intent):
        owned(intent, stat.S_ISREG, single=True)
        if intent.stat().st_size > 32768:
            raise SupervisionError("oversized selection intent")
        def unique(items):
            result = {}
            for key, val in items:
                if key in result:
                    raise SupervisionError("duplicate intent field")
                result[key] = val
            return result
        record = json.loads(intent.read_text(), object_pairs_hook=unique)
        if (not isinstance(record, dict) or set(record) != {"root","operation","before","after","domain"}
                or record["root"] != str(self.comp_root)
                or record["operation"] not in ("select", "rollback")):
            raise SupervisionError("foreign or invalid selection intent")
        return record

    def _recover_selection(self, verify, domain):
        intent = self.comp_root / ".selection-intent.json"
        verify()
        if not exists(intent):
            fsync_dir(self.comp_root)
            self._pair()
            return
        record = self._read_selection_intent(intent)
        if record["domain"] != domain:
            raise SupervisionError("originating selection domain differs; intent remains pending")
        before = self._verify_record_pair(record["before"])
        after = self._verify_record_pair(record["after"])
        if (before["current"] == after["current"]
                or after["previous"] != before["current"] or after["current"] is None
                or (self.component != "ext" and before["previous"] == after["previous"])):
            raise SupervisionError("invalid selection transition")
        actual = self._pair()
        intermediate = {**before, "previous": after["previous"]}
        committed = actual == after
        if not committed and actual not in (before, intermediate):
            raise SupervisionError("unexpected interrupted selection pair")
        expected = after if committed else before
        ext = self.component == "ext"
        pointer_verify = verify
        after_clear = verify
        if ext:
            if record["operation"] != "select" or domain["mode"] != "unregistered":
                raise SupervisionError("invalid Ext installer selection origin")
            observation = self._ext_transition(before, after, committed)
            verify = self._ext_floor_check(after, verify, recovering=True)
            after_clear = verify
            verify = self._bound_intent(intent, record, verify)
            pointer_verify = self._bound_ext_entry(observation, verify)
        # Validate the public entry before even restoring the previous link.
        if ext and not committed and before["current"] is None:
            # The retained exact initial creator intent, unlike an empty
            # reused root, proves the already admitted initial publication.
            # Finish only that image; there is no prior usable entry to restore.
            self._write_pointer("current", after["current"], pointer_verify)
            expected, committed = after, True
        elif not committed and actual != before:
            self._write_pointer("previous", before["previous"], pointer_verify)
        if self._pair() != expected:
            raise SupervisionError("selection recovery readback failed")
        if ext:
            if committed:
                self._publish_ext_entry(after["current"], verify, observation)
            else:
                pointer_verify()
            self._verify_ext_pair(expected, verify)
        self._clear_selection_intent(intent, verify, after_clear=after_clear)

    def _clear_selection_intent(self, intent, verify, *, after_clear=None):
        verify()
        fsync_dir(self.comp_root)
        verify()
        intent.unlink()
        fsync_dir(self.comp_root)
        (after_clear or verify)()

    def _select(self, current: str, previous: str | None, *, verify, domain, operation="select"):
        self._intent_free()
        before = self._pair()
        def entry(version):
            return None if version is None else {"version": version, "artifact": self._artifact(version)}
        after = self._verify_record_pair({"current": entry(current), "previous": entry(previous)})
        changes = [name for name in ("previous", "current") if before[name] != after[name]]
        ext = self.component == "ext"
        if not changes:
            if ext:
                self._verify_ext_pair(after, verify)
            return
        verify()
        intent = self.comp_root / ".selection-intent.json"
        journal = ext or len(changes) == 2
        after_clear = verify
        if journal:
            if before["current"] == after["current"] or after["previous"] != before["current"]:
                raise SupervisionError("unsupported selection transition")
            if ext:
                if operation != "select" or domain["mode"] != "unregistered":
                    raise SupervisionError("invalid Ext installer selection origin")
                observation = self._ext_transition(before, after, False)
                verify = self._ext_floor_check(after, verify)
                after_clear = verify
                verify()
            record = {"root": str(self.comp_root), "operation": operation,
                      "before": before, "after": after, "domain": domain}
            body = json.dumps(record, sort_keys=True) + "\n"
            if len(body.encode()) > 32768:
                raise SupervisionError("selection intent exceeds recovery bound")
            atomic_write_private(intent, body)
            if ext:
                verify = self._bound_intent(intent, record, verify)
            verify()
        pointer_verify = self._bound_ext_entry(observation, verify) if ext else verify
        for name in changes:
            self._write_pointer(name, after[name], pointer_verify)
        if self._pair() != after:
            raise SupervisionError("selection commit readback failed")
        if ext:
            self._publish_ext_entry(after["current"], verify, observation)
            self._verify_ext_pair(after, verify)
        if journal:
            self._clear_selection_intent(intent, verify, after_clear=after_clear)
        after_clear()

    def select_offline(self, version: str | None = None, *, previous=False):
        if (version is None) != previous:
            raise SupervisionError("select-offline requires VERSION or --previous")
        if self.component == "ext":
            raise SupervisionError("codex-ext public entry is installer-owned")
        with self._activation_lock() as roots:
            with self._offline_domain(roots) as (verify, domain):
                self._check_related_pairs()
                self._recover_selection(verify, domain)
                pair = self._pair()
                current = pair["current"] and pair["current"]["version"]
                target = (pair["previous"] and pair["previous"]["version"]) if previous else version
                if target is None:
                    raise SupervisionError("no previous generation")
                candidate = self._artifact(target)
                if candidate["sequence"] > read_floor(self.home, self.binary_name)[1]:
                    raise SupervisionError("target is not admitted")
                self._check_provider_transition(current, self._component_generation(target))
                self._select(target, current if target != current else (
                    pair["previous"] and pair["previous"]["version"]),
                    verify=verify, domain=domain, operation="rollback" if previous else "select")
                return {"activation_state": "stopped" if self._registry() else "not_enrolled",
                        "service": self.service_name, "selected_generation": self.selected_generation(),
                        "offline": bool(self._registry())}

    def _admission_stage(self):
        return self.home / ".local/share/codex/components" / ("." + self.binary_name + ".admission")

    def _verify_install_owner(self, *, recovery=False):
        # The same installer directory excludes both ordinary admission and
        # explicit component recovery. Recovery does not forge a Stage1
        # committed transaction or reclaim an unresolved installer lock.
        lock = self.prefix / "bin/.codex-install.lock"
        real_dirs(lock)
        lock_meta = owned(lock, stat.S_ISDIR)
        owner = lock / "owner"
        owner_meta = owned(owner, stat.S_ISREG, single=True)
        fields = dict(line.split("=", 1) for line in owner.read_text().splitlines())
        pid = int(fields["pid"])
        if (pid != os.getppid() or proc_start_ticks(pid) != int(fields["start"])
                or fields.get("boot") != Path("/proc/sys/kernel/random/boot_id").read_text().strip()):
            raise SupervisionError("component operation requires existing live installer owner")
        if exists(self.prefix / "bin/.codex-install.recovering"):
            raise SupervisionError("unsettled installer recovery gate")
        if recovery:
            if {p.name for p in lock.iterdir()} != {"owner"}:
                raise SupervisionError("component recovery requires separate idle installer ownership")
        else:
            receipt = lock / "transaction"
            owned(receipt, stat.S_ISREG, single=True)
            if "phase=committed" not in receipt.read_text().splitlines():
                raise SupervisionError("installer transaction not committed")
        return identity(owned(lock.parent, stat.S_ISDIR)), identity(lock_meta), identity(owner_meta)

    def recover_ext_selection(self):
        if (self.component, self.binary_name, self.service_name) != ("ext", "codex-ext", "codex-ext"):
            raise SupervisionError("recovery-only operation is limited to Ext")
        if self.has_runner or self.companion_services:
            raise SupervisionError("unsupported Ext recovery domain")
        owner = self._verify_install_owner(recovery=True)
        with self._activation_lock() as roots:
            def verify_owner():
                roots()
                if self._verify_install_owner(recovery=True) != owner:
                    raise SupervisionError("installer recovery owner changed")
            with self._offline_domain(verify_owner) as (verify, domain):
                if domain["mode"] != "unregistered":
                    raise SupervisionError("Ext recovery requires originating unregistered domain")
                pending = exists(self.comp_root / ".selection-intent.json")
                if pending:
                    self._recover_selection(verify, domain)
                else:
                    # A settled retry is read-only; never repair an unrelated
                    # unjournaled public-entry mismatch or choose a version.
                    pair = self._pair()
                    if pair["current"] is None:
                        raise SupervisionError("no Ext selection or pending intent")
                    settled_verify = self._ext_floor_check(pair, verify, recovering=True)
                    self._verify_ext_pair(pair, settled_verify)
                    fsync_dir(self.comp_root)
                    settled_verify()
                verify()
                return {"recovered": pending, "selection": self._pair(),
                        "sequence_floor": read_floor(self.home, self.binary_name)[1]}

    def admit_install(self, source: Path):
        self._verify_install_owner()
        exact = artifact_identity(self.home, source, self.component, self.binary_name)
        seq, version = exact["sequence"], exact["generation"]
        sync_tree(source)
        fsync_dir(source.parent)
        floor_path, _ = read_floor(self.home, self.binary_name)
        intent = self.comp_root / ".selection-intent.json"
        pending_ext = self.component == "ext" and exists(intent)
        creator = False
        # Ordinary exact retry may observe a pending Ext transaction, but
        # must not recreate a missing lock or directory in its origin.
        if not pending_ext:
            real_dirs(floor_path.parent, create=True)
            real_dirs(self.comp_root.parent, create=True)
            try:
                self.comp_root.mkdir(mode=0o700)
                fsync_dir(self.comp_root.parent)
                creator = True
            except FileExistsError:
                pass
        with self._activation_lock(installer=not pending_ext) as roots:
            owner = self._verify_install_owner()
            registry = self._registry()
            plan = self._check_group(registry)
            def verify():
                roots()
                if self._verify_install_owner() != owner:
                    raise SupervisionError("installer admission owner changed")
                actual = self._registry()
                if actual != registry or self._check_group(actual) != plan:
                    raise SupervisionError("admission registration/config scope changed")
            verify()
            return self._admit_install_locked(source, exact, creator, registry, plan, verify)

    def _admit_install_locked(self, source, exact, creator, registry, plan, verify,
                              *, select_unregistered=True):
        # The caller holds the existing activation lock and verified installer
        # owner. First-epoch retirement also holds the originating offline domain.
        seq, version = exact["sequence"], exact["generation"]
        intent = self.comp_root / ".selection-intent.json"
        stage = self._admission_stage()
        floor_path, floor = read_floor(self.home, self.binary_name)
        if self.component == "ext" and exists(intent):
            record = self._read_selection_intent(intent)
            if (record["operation"] != "select" or seq > floor
                    or record["after"]["current"] != {"version": version, "artifact": exact}
                    or self._artifact(version) != exact):
                raise SupervisionError("Ext selection pending; explicit recovery required")
            verify()
            return {"admitted": True, "selected": False, "activation_state": "pending_activation",
                    "service": self.service_name, "generation": version, "sequence": seq,
                    "enrollment_mode": "none"}
        if seq < floor:
            raise SupervisionError(f"sequence rollback rejected (got {seq}, installed {floor})")
        if exists(stage) and artifact_identity(self.home, stage, self.component, self.binary_name) != exact:
            raise SupervisionError("unsettled private admission; exact retry required")
        # The legacy writer published immutable generation directories
        # before the floor/prefix/pair. An unreferenced directory can
        # therefore be actual prior public evidence. Authenticate the
        # entire finite public inventory, not claimed sequence headers.
        real_dirs(self.generations_dir, create=True)
        final = self.generation_dir(version)
        public, proven, by_sequence, reattest = self._public_inventory(source=source, exact=exact)
        referenced = {self._strict_link(self.comp_root / name) for name in ("current", "previous")}
        referenced.discard(None)
        if not referenced <= proven.keys():
            raise SupervisionError("selected public artifact absent")
        ext_observation = None
        if self.component == "ext":
            ext_observation = self._ext_entry_observation()
            public_digest = ext_observation[0] and ext_observation[0][1]
            if public_digest and not any(proven[n]["binary"] == public_digest for n in referenced):
                matching = [n for n, old in proven.items() if old["binary"] == public_digest]
                if len(matching) != 1:
                    raise SupervisionError("ambiguous codex-ext public entry provenance")
        if seq in by_sequence and by_sequence[seq] != exact:
            raise SupervisionError("conflicting equal-sequence public identity")
        if version in proven and proven[version] != exact:
            raise SupervisionError("immutable generation identity conflict")
        def verify_inventory():
            verify()
            if sorted(p.name for p in self.generations_dir.iterdir()
                      if not p.name.startswith(".")) != public:
                raise SupervisionError("public generation inventory changed")
        verify_inventory()
        # Exact incoming archive can reauthenticate a legacy image;
        # only after the entire inventory and prefix proof are checked.
        for name in reattest:
            self._retain_archive(self.generation_dir(name), source, proven[name])
            if self._artifact(name) != proven[name]:
                raise SupervisionError("legacy artifact readback mismatch")
        highest = max(by_sequence, default=floor)
        if highest > floor:
            for name, old in proven.items():
                if old["sequence"] > floor:
                    sync_tree(self.generation_dir(name))
            fsync_dir(self.generations_dir)
            verify_inventory()
            atomic_write_private(floor_path, str(highest) + "\n")
            floor = read_floor(self.home, self.binary_name)[1]
            if floor != highest:
                raise SupervisionError("legacy floor readback mismatch")
        if seq < floor:
            raise SupervisionError(f"sequence rollback rejected (got {seq}, installed {floor})")
        if exists(stage):
            if artifact_identity(self.home, stage, self.component, self.binary_name) != exact:
                raise SupervisionError("unsettled private admission; exact retry required")
        elif exists(final):
            # Existing final has exact authenticated bytes, potentially
            # from a legacy layout. Retain the archive before relying on
            # it. No new selection or public executable yet.
            self._retain_archive(final, source, exact)
            if self._artifact(version) != exact:
                raise SupervisionError("existing final identity mismatch")
            sync_tree(final)
            fsync_dir(self.generations_dir)
        else:
            if seq == floor:
                raise SupervisionError("missing equal-sequence admission evidence")
            temp = stage.with_name(f"{stage.name}.tmp.{os.getpid()}.{time.time_ns()}")
            shutil.copytree(source, temp, symlinks=False)
            sync_tree(temp)
            if artifact_identity(self.home, temp, self.component, self.binary_name) != exact:
                raise SupervisionError("private admission readback mismatch")
            rename_noreplace(temp, stage)
            fsync_dir(stage.parent)
        verify_inventory()
        # The stage is already durable and outside generations. Any
        # uncertain floor write leaves stage intact and cannot publish.
        atomic_write_private(floor_path, str(seq) + "\n")
        if read_floor(self.home, self.binary_name)[1] != seq:
            raise SupervisionError("component floor readback mismatch")
        verify_inventory()
        if not exists(final):
            rename_noreplace(stage, final)
            fsync_dir(self.generations_dir)
            fsync_dir(stage.parent)
        if exists(stage):
            self._retain_archive(final, stage, exact)
        if self._artifact(version) != exact:
            raise SupervisionError("published artifact readback mismatch")
        sync_tree(final)
        fsync_dir(self.generations_dir)
        fsync_dir(stage.parent)
        verify()
        # An exact surviving duplicate stage is removed only after the
        # durable floor and authenticated immutable final are read back.
        if exists(stage):
            if artifact_identity(self.home, stage, self.component, self.binary_name) != exact:
                raise SupervisionError("private stage identity changed")
            # Remove the exact duplicate from the pending name atomically.
            # A crash during cleanup cannot leave a partial pending artifact.
            completed = stage.with_name(f"{stage.name}.complete.{os.getpid()}.{time.time_ns()}")
            rename_noreplace(stage, completed)
            fsync_dir(stage.parent)
            shutil.rmtree(completed)
            fsync_dir(stage.parent)
        selected = False
        if select_unregistered and not exists(self.comp_root / ".selection-intent.json"):
            pair = self._pair()
            current = pair["current"] and pair["current"]["version"]
            # First root exclusive creation remains in this synchronous
            # owner. An already authenticated unregistered namespace
            # retains its explicit supported no-consumer path.
            can_select = not registry and (
                (creator and current is None and pair["previous"] is None)
                or current is not None)
            if can_select:
                self._check_related_pairs()
                self._check_provider_transition(current, self._component_generation(version))
                if self.component == "ext" and self._ext_entry_observation() != ext_observation:
                    raise SupervisionError("codex-ext public entry changed before selection")
                domain = self._selection_domain(registry)
                def verify_selection():
                    verify()
                    if self._selection_domain(self._registry()) != domain:
                        raise SupervisionError("unregistered selection domain changed")
                self._select(version, current if current != version else (
                    pair["previous"] and pair["previous"]["version"]),
                    verify=verify_selection, domain=domain)
                selected = True
        verify()
        return {"admitted": True, "selected": selected,
                "activation_state": "not_enrolled" if selected else "pending_activation",
                "service": self.service_name, "generation": version,
                "sequence": seq,
                "enrollment_mode": (plan["configs"].get(self.service_name.removesuffix("-mcp"))
                                    or ("none", None))[0]}

    def _retirement_metadata(self, directory, version):
        scope = self._retirement_scope
        expected = scope["entries"][version]
        real_dirs(directory)
        if list(identity(owned(directory, stat.S_ISDIR))) != expected["inode"]:
            raise SupervisionError("legacy directory identity differs")
        tag = "termux-mcp" if self.binary_name in MCP_BUNDLE_COMPONENTS else self.binary_name
        singleton = self.binary_name if tag == "termux-mcp" and version != scope["current"] else None
        signed = directory / "signed"
        proof = _verified_release_manifest(self.home, signed, tag,
                                           predecessor=True, singleton=singleton)
        name = f"{self.binary_name}-aarch64-linux-android.tar.gz"
        names = ({f"{b}-aarch64-linux-android.tar.gz" for b in MCP_BUNDLE_COMPONENTS}
                 if proof["tag"] == "termux-mcp" else {name})
        if (set(proof["files"]) != names or proof["files"][name] != expected["archive"]
                or any(proof[field] != expected[field]
                       for field in ("sequence", "commit", "manifest", "signature", "key", "tag"))):
            raise SupervisionError("legacy signed metadata differs")
        suffix = "-" + proof["commit"][:8]
        if proof["tag"] == "termux-mcp":
            suffix += "-" + str(proof["sequence"])
        if (not version.endswith(suffix)
                or (self.component != "transport/tunnel-client" and version != "0.1.0" + suffix)):
            raise SupervisionError("legacy generation name differs")
        if set(p.name for p in signed.iterdir()) - {
                "SHA256SUMS", "SHA256SUMS.sig", "release-public-key.pem", name, name + ".sha256"}:
            raise SupervisionError("unknown legacy signed evidence")
        archive = signed / name
        if exists(archive):
            owned(archive, stat.S_ISREG, single=True)
            if sha256_file(archive) != expected["archive"]:
                raise SupervisionError("legacy retained archive differs")
        sidecar = signed / (name + ".sha256")
        if exists(sidecar):
            owned(sidecar, stat.S_ISREG, single=True)
            if sidecar.read_bytes() != f'{expected["archive"]}  {name}\n'.encode("ascii"):
                raise SupervisionError("legacy archive sidecar differs")
        return proof

    def _retirement_predecessor(self, directory):
        scope = self._retirement_scope
        version = scope["current"]
        self._retirement_metadata(directory, version)
        exact = _artifact_identity(self.home, directory, self.component, self.binary_name,
                                   archive_source=scope["archive_source"], predecessor=True)
        expected = scope["entries"][version]
        if (exact["generation"] != version or any(exact[field] != expected[field]
                for field in ("sequence", "commit", "manifest", "signature", "key", "archive"))):
            raise SupervisionError("original selected archive identity differs")
        return exact

    def _retirement_custody(self):
        return self.home / ".local/state/codex/retired-signed-v1" / self.component

    def _retirement_state(self, *, require_prepared=False, domain=None):
        scope = self._retirement_scope
        target = scope["target"]
        old_name, new_name = scope["current"], target["generation"]
        root, generations, custody = self.comp_root, self.generations_dir, self._retirement_custody()
        real_dirs(generations)
        owned(generations, stat.S_ISDIR)
        if set(p.name for p in root.iterdir()) - {
                "generations", "current", "previous", ".activation.lock", ".selection-intent.json"}:
            raise SupervisionError("unknown component root evidence")
        public = set(p.name for p in generations.iterdir())
        retired = set()
        if exists(custody):
            real_dirs(custody)
            owned(custody, stat.S_ISDIR)
            retired = set(p.name for p in custody.iterdir())
        legacy = set(scope["entries"])
        if ((public - {new_name}) | retired != legacy
                or public & retired or retired - legacy):
            raise SupervisionError("unknown, missing or duplicate legacy custody")
        for version in legacy:
            self._retirement_metadata((custody if version in retired else generations) / version, version)
        original = (custody if old_name in retired else generations) / old_name
        old = self._retirement_predecessor(original)
        archive = original / "signed" / f"{self.binary_name}-aarch64-linux-android.tar.gz"
        retained = exists(archive)
        if old_name in retired and not retained:
            raise SupervisionError("original archive not retained in custody")
        stage = self._admission_stage()
        floor_path, floor = read_floor(self.home, self.binary_name)
        for path in floor_path.parent.iterdir():
            if (path.name.startswith("." + self.binary_name + ".")
                    or path.name.startswith("." + floor_path.name + ".")) and path != stage:
                raise SupervisionError("unknown private admission or floor evidence")
        staged, final = exists(stage), new_name in public
        for path in ([stage] if staged else []) + ([generations / new_name] if final else []):
            if artifact_identity(self.home, path, self.component, self.binary_name) != target:
                raise SupervisionError("first-epoch candidate identity differs")
        if (floor not in (scope["old_floor"], target["sequence"])
                or (floor == target["sequence"] and not (staged or final))
                or (final and floor != target["sequence"])):
            raise SupervisionError("unproved first-epoch floor")
        current = self._strict_link(self.current_link)
        previous = self._strict_link(self.previous_link)
        intent_path = root / ".selection-intent.json"
        intent = exists(intent_path)
        before = {"current": {"version": old_name, "artifact": old}, "previous": None}
        after = {"current": {"version": new_name, "artifact": target}, "previous": before["current"]}
        histories_prepared = legacy - {old_name} <= retired
        prepared = histories_prepared and retained and previous in (None, old_name)
        if intent:
            if (not prepared or not final or staged or old_name in retired
                    or (current, previous) not in ((old_name, None), (old_name, old_name), (new_name, old_name))):
                raise SupervisionError("unexpected first-epoch interrupted selection state")
            if domain is None:
                raise SupervisionError("related selection intent requires its originating owner first")
            expected = {"root": str(root), "operation": "select",
                        "before": before, "after": after, "domain": domain}
            if self._read_selection_intent(intent_path) != expected:
                raise SupervisionError("foreign first-epoch selection intent")
        elif current == old_name:
            if (old_name in retired or previous not in (None, scope["previous"])
                    or (previous is not None and (retired or staged or final))
                    or ((staged or final) and not prepared)):
                raise SupervisionError("unexpected original selected pair")
        elif current == new_name:
            if (not prepared or not final or staged or previous not in (None, old_name)
                    or (old_name in retired and previous is not None)):
                raise SupervisionError("unexpected successor selected pair")
        else:
            raise SupervisionError("unknown first-epoch current")
        if require_prepared and not prepared:
            raise SupervisionError("related legacy root is not prepared")
        if self.component == "ext":
            entry, alias = self._ext_entry_observation()
            legal = {old["binary"]} if current == old_name else {target["binary"]}
            if intent and current == new_name:
                legal.add(old["binary"])
            if (entry is None or entry[1] not in legal or alias is None
                    or list(alias) != scope["ext_alias"]):
                raise SupervisionError("first-epoch Ext public entry differs")
        elif scope["ext_alias"] is not None:
            raise SupervisionError("unexpected component public alias evidence")
        return {"old": old, "current": current, "previous": previous, "intent": intent,
                "staged": staged, "final": final, "retired": retired, "prepared": prepared,
                "initial": current == old_name and previous == scope["previous"] and not retired
                           and not (intent or staged or final) and floor == scope["old_floor"],
                "complete": current == new_name and previous is None and retired == legacy and not intent}

    def _retirement_move(self, version, verify):
        custody = self._retirement_custody()
        source, destination = self.generation_dir(version), custody / version
        verify()
        if version in (self._strict_link(self.current_link), self._strict_link(self.previous_link)):
            raise SupervisionError("cannot retire a referenced generation")
        real_dirs(custody, create=True)
        owned(custody, stat.S_ISDIR)
        if exists(source) == exists(destination):
            raise SupervisionError("legacy custody source/destination collision or loss")
        if exists(source):
            self._retirement_metadata(source, version)
            if source.stat().st_dev != custody.stat().st_dev:
                raise SupervisionError("legacy custody must use the same device")
            verify()
            rename_noreplace(source, destination)
        self._retirement_metadata(destination, version)
        if exists(source):
            raise SupervisionError("legacy custody readback differs")
        fsync_dir(source.parent)
        fsync_dir(destination.parent)
        verify()

    def _prepare_retirement_lock(self, verify_owner):
        """Existing idle installer owner; prepare only, before packet approval."""
        expected = self._retirement_scope["domain"]
        if (self.component != "ext" or self._registry()
                or exists(self.comp_root / ".activation.lock")
                or not self._retirement_state()["initial"]
                or self._selection_domain({}, absent_ext_lock=True) != expected):
            raise SupervisionError("original Ext is not eligible for lock initialization")
        verify_owner()
        # O_EXCL: never adopt a lock appearing between absence and creation.
        with self._activation_lock(exclusive_create=expected["roots"][str(self.comp_root)][0]) as roots:
            def verify_roots():
                roots()
                verify_owner()
            with self._offline_domain(verify_roots) as (verify, domain):
                before = json.loads(json.dumps(domain))
                before["roots"][str(self.comp_root)][1] = None
                if before != expected or not self._retirement_state(domain=domain)["initial"]:
                    raise SupervisionError("original Ext domain changed during lock preparation")
                verify()
                return domain

    @contextmanager
    def _retirement_locked(self, verify_owner):
        expected = self._retirement_scope["domain"]
        if (not isinstance(expected, dict) or set(expected.get("roots", {})) !=
                {str(p) for p in self._component_roots()}
                or (self.component == "ext" and
                    expected["roots"][str(self.comp_root)][1] is None)):
            raise SupervisionError("approved originating root/lock scope differs")
        with self._activation_lock() as roots:
            def verify_roots():
                roots()
                verify_owner()
            with self._offline_domain(verify_roots) as (verify, domain):
                if domain != expected:
                    raise SupervisionError("first-epoch originating native/root domain differs")
                services = set(domain["services"])
                if self.component == "providers/chatgpt":
                    required = {"chatgpt-provider", *self.companion_services}
                    if len(required) != 3 or services != required:
                        raise SupervisionError("incomplete approved Provider group")
                elif services != set(self._service_names()):
                    raise SupervisionError("incomplete approved component group")
                if self.component != "ext" and domain["mode"] != "offline":
                    raise SupervisionError("first-epoch service domain must be offline")
                yield verify, domain
                verify()

    def _retirement_prepare(self, verify, domain):
        state = self._retirement_state(domain=domain)
        if state["prepared"] or state["complete"]:
            if state["retired"]:
                fsync_dir(self.generations_dir)
                fsync_dir(self._retirement_custody())
            verify()
            return
        scope = self._retirement_scope
        original = self.generation_dir(scope["current"])
        verify()
        self._retain_archive(original, scope["source"], state["old"],
                             archive_source=scope["archive_source"])
        if self._retirement_predecessor(original) != state["old"]:
            raise SupervisionError("retained original archive differs")
        self._retirement_state(domain=domain)
        self._write_pointer("previous", None, verify)
        if self._pair() != {"current": {"version": scope["current"], "artifact": state["old"]},
                            "previous": None}:
            raise SupervisionError("original pair readback differs")
        for version in sorted(set(scope["entries"]) - {scope["current"]}):
            self._retirement_move(version, verify)
        self._retirement_state(require_prepared=True, domain=domain)

    def _retirement_commit(self, verify, domain):
        scope = self._retirement_scope
        state = self._retirement_state(require_prepared=True, domain=domain)
        if state["intent"]:
            self._recover_selection(verify, domain)
            state = self._retirement_state(require_prepared=True, domain=domain)
        if state["complete"]:
            return
        old, target = scope["current"], scope["target"]
        version = target["generation"]
        if state["current"] == old:
            source = scope["source"]
            if artifact_identity(self.home, source, self.component, self.binary_name) != target:
                raise SupervisionError("prepared candidate changed")
            sync_tree(source)
            fsync_dir(source.parent)
            registry = self._registry()
            self._admit_install_locked(source, target, False, registry, self._check_group(registry),
                                       verify, select_unregistered=False)
            self._check_related_pairs()
            self._check_provider_transition(old, self._component_generation(version))
            self._select(version, old, verify=verify, domain=domain)
        state = self._retirement_state(require_prepared=True, domain=domain)
        if state["current"] != version or state["intent"] or state["staged"]:
            raise SupervisionError("first-epoch selection has not settled")
        if self.component == "ext":
            self._verify_ext_pair(self._pair(), verify)
        self._write_pointer("previous", None, verify)
        self._retirement_move(old, verify)
        if not self._retirement_state(require_prepared=True, domain=domain)["complete"]:
            raise SupervisionError("first-epoch retirement readback differs")

    def retire_install(self, phase, packet, work, installer):
        # A single direct installer child; no service stop/start or independent
        # maintenance authority. The immutable packet never stores progress.
        if ((self.component, self.binary_name, self.service_name) != ("ext", "codex-ext", "codex-ext")
                or self.has_runner or self.companion_services):
            raise SupervisionError("invalid first-epoch installer owner")
        prepare_lock = phase == "prepare-lock"
        preflight = phase != "commit"
        owner = self._verify_install_owner(recovery=preflight)
        data, verify_inputs = _retirement_inputs(self.home, self.prefix, packet, work, installer)
        wrapper = data["wrapper"]
        seq = data["public"]["new"]["wrapper"]["sequence"]
        state_root = self.home / ".local/share/codex/wrapper"
        def wrapper_state():
            if any(exists(state_root / n) for n in ("activation-journal", "activation-journal.tmp", "activation-state.tmp")):
                raise SupervisionError("unsettled upstream activation")
            def digest(path):
                if not exists(path):
                    return "none"
                owned(path, stat.S_ISREG, single=True)
                return sha256_file(path)
            if digest(state_root / "activation-state") != wrapper["upstream"]:
                raise SupervisionError("upstream activation changed")
            floor = state_root / "release-sequence"
            owned(floor, stat.S_ISREG, single=True)
            raw = floor.read_text()
            if not re.fullmatch(r"[1-9][0-9]{0,9}\n?", raw):
                raise SupervisionError("invalid Wrapper floor")
            actual = (digest(self.prefix / "bin/codex"), int(raw))
            if actual == (wrapper["new_binary"], seq):
                return "new"
            if preflight and actual == (wrapper["old_binary"], wrapper["old_floor"]):
                return "old"
            raise SupervisionError("Wrapper differs from original or exact successor")
        wrapper_before = wrapper_state()
        receipt_identity = None
        if not preflight:
            receipt = self.prefix / "bin/.codex-install.lock/transaction"
            def receipt_state():
                meta = owned(receipt, stat.S_ISREG, single=True)
                raw = receipt.read_bytes()
                if not 0 < len(raw) <= 8192:
                    raise SupervisionError("invalid committed Wrapper transaction size")
                return identity(meta), meta.st_mode, meta.st_mtime_ns, meta.st_ctime_ns, raw
            receipt_identity = receipt_state()
            lines = receipt_identity[-1].decode("ascii").splitlines()
            fields = dict(line.split("=", 1) for line in lines)
            if len(fields) != len(lines):
                raise SupervisionError("duplicate committed Wrapper transaction field")
            expected = {"format": "codex-install-v2", "phase": "committed",
                        "new_sha": wrapper["new_binary"], "signed_sequence": str(seq),
                        "signed_key_sha": data["key"], "signed_previous_key_sha": data["key"],
                        "state_before": wrapper["upstream"], "skip_upstream": "1", "requested_version": "none"}
            if (any(fields.get(k) != v for k, v in expected.items())
                    or (fields.get("old_sha"), fields.get("signed_previous_sequence")) not in (
                        (wrapper["old_binary"], str(wrapper["old_floor"])), (wrapper["new_binary"], str(seq)))):
                raise SupervisionError("committed Wrapper transaction differs from approved transition")
        def verify_owner():
            if self._verify_install_owner(recovery=preflight) != owner:
                raise SupervisionError("first-epoch installer owner changed")
            if receipt_identity is not None and receipt_state() != receipt_identity:
                raise SupervisionError("committed Wrapper transaction changed")
            verify_inputs()
            if wrapper_state() != wrapper_before:
                raise SupervisionError("Wrapper changed during first-epoch component effect")
        supervisors = []
        order = ("ext", "providers/chatgpt", "transport/tunnel-client",
                 "mcp/termux-shell", "mcp/termux-codex", "mcp/termux-chatgpt")
        for component in order:
            scope = data["components"][component]
            binary = RELEASE_COMPONENTS[component]
            service = "termux-shell-tunnel" if binary == "tunnel-client" else binary
            companions = sorted(set(scope["domain"]["services"]) - {service}) if component == "providers/chatgpt" else []
            sup = ServiceSupervisor(component=component, binary_name=binary, service_name=service,
                                    companion_services=companions, home=self.home, prefix=self.prefix)
            sup._retirement_scope = scope
            supervisors.append(sup)
        states = {}
        # Validate every other group before the separately authorized lock-only
        # preparation. No legacy removal or admission during either preflight.
        for sup in supervisors[1:] + ([] if prepare_lock else supervisors[:1]):
            with sup._retirement_locked(verify_owner) as (verify, domain):
                states[sup.component] = sup._retirement_state(domain=domain)
                verify()
        if prepare_lock:
            if wrapper_before != "old" or not all(s["initial"] for s in states.values()):
                raise SupervisionError("lock preparation requires exact original group")
            return {"phase": phase, "domain": supervisors[0]._prepare_retirement_lock(verify_owner)}
        pending = [s for s in supervisors if any(states[s.component][k] for k in ("intent", "staged"))
                   or (states[s.component]["final"] and states[s.component]["current"] == s._retirement_scope["current"])]
        if len(pending) > 1 or (pending and not all(s["prepared"] for s in states.values())):
            raise SupervisionError("multiple or unprepared first-epoch operations")
        if wrapper_before == "old" and not all(s["initial"] for s in states.values()):
            raise SupervisionError("component retirement predates Wrapper commit")
        complete = wrapper_before == "new" and all(s["complete"] for s in states.values())
        if preflight:
            if complete:
                for sup in supervisors:
                    with sup._retirement_locked(verify_owner) as (verify, domain):
                        if not sup._retirement_state(require_prepared=True, domain=domain)["complete"]:
                            raise SupervisionError("completed first-epoch state changed")
                        fsync_dir(sup.generations_dir)
                        fsync_dir(sup._retirement_custody())
                        fsync_dir(sup.comp_root)
                        scope = sup._retirement_scope
                        sup._retirement_scope = None
                        try:
                            target = scope["target"]
                            public, proven, _, _ = sup._public_inventory()
                            if (public != [target["generation"]] or proven[target["generation"]] != target
                                    or sup._pair() != {"current": {"version": target["generation"], "artifact": target},
                                                       "previous": None}):
                                raise SupervisionError("completed strict successor readback differs")
                        finally:
                            sup._retirement_scope = scope
                        verify()
            return {"complete": complete, "phase": phase}
        for sup in supervisors:
            with sup._retirement_locked(verify_owner) as (verify, domain):
                sup._retirement_prepare(verify, domain)
        for sup in pending + [s for s in supervisors if s not in pending]:
            with sup._retirement_locked(verify_owner) as (verify, domain):
                sup._retirement_commit(verify, domain)
        for sup in supervisors:
            with sup._retirement_locked(verify_owner) as (verify, domain):
                if not sup._retirement_state(require_prepared=True, domain=domain)["complete"]:
                    raise SupervisionError("incomplete first-epoch group")
                target = sup._retirement_scope["target"]
                sup._retirement_scope = None
                public, proven, _, _ = sup._public_inventory()
                if (public != [target["generation"]] or proven[target["generation"]] != target
                        or sup._pair() != {"current": {"version": target["generation"], "artifact": target},
                                           "previous": None}):
                    raise SupervisionError("strict successor group readback differs")
                verify()
        verify_owner()
        return {"complete": True, "phase": phase}

    def _public_inventory(self, *, source=None, exact=None):
        real_dirs(self.generations_dir)
        public = sorted(p.name for p in self.generations_dir.iterdir()
                        if not p.name.startswith("."))
        proven = {}
        by_sequence = {}
        reattest = []
        for name in public:
            directory = self.generation_dir(name)
            owned(directory, stat.S_ISDIR)
            try:
                old = self._artifact(name)
            except (SupervisionError, FileNotFoundError):
                if source is None:
                    raise
                old = self._artifact(name, archive_source=source / "signed" /
                                     f"{self.binary_name}-aarch64-linux-android.tar.gz")
                if old != exact:
                    raise SupervisionError("ambiguous legacy artifact provenance")
                reattest.append(name)
            number = old["sequence"]
            if number in by_sequence and by_sequence[number] != old:
                raise SupervisionError("conflicting public sequence identities")
            by_sequence[number] = old
            proven[name] = old
        return public, proven, by_sequence, reattest

    def _retain_archive(self, final, source, exact, *, archive_source=None):
        name = f"{self.binary_name}-aarch64-linux-android.tar.gz"
        archive = final / "signed" / name
        if exists(archive):
            return
        supplied = archive_source if archive_source is not None else source / "signed" / name
        if (self._retirement_predecessor(final) if self._retirement_scope is not None
                and final.name == self._retirement_scope["current"] else
                artifact_identity(self.home, final, self.component, self.binary_name,
                                  archive_source=supplied)) != exact:
            raise SupervisionError("legacy reauthentication mismatch")
        tmp = archive.with_name(f".{name}.tmp.{os.getpid()}.{time.time_ns()}")
        with tmp.open("xb") as out, supplied.open("rb") as src:
            shutil.copyfileobj(src, out)
            out.flush()
            os.fsync(out.fileno())
        rename_noreplace(tmp, archive)
        fsync_dir(archive.parent)

    def _bound_intent(self, intent, record, verify):
        inode = identity(owned(intent, stat.S_ISREG, single=True))
        def check():
            verify()
            if (identity(owned(intent, stat.S_ISREG, single=True)) != inode
                    or self._read_selection_intent(intent) != record):
                raise SupervisionError("Ext selection intent changed")
        check()
        return check

    def _bound_ext_entry(self, observation, verify):
        def check():
            verify()
            if self._ext_entry_observation() != observation:
                raise SupervisionError("Ext public entry changed before selection effect")
        check()
        return check

    def _ext_entry_observation(self):
        public = self.prefix / "bin/codex-ext"
        alias = self.prefix / "bin/cdx"
        real_dirs(public.parent)
        owned(public.parent, stat.S_ISDIR)
        entry = None
        if exists(public):
            meta = owned(public, stat.S_ISREG, single=True)
            if not meta.st_mode & stat.S_IXUSR or meta.st_mode & (stat.S_ISUID | stat.S_ISGID):
                raise SupervisionError("invalid Ext public executable mode")
            digest = sha256_file(public)
            after = owned(public, stat.S_ISREG, single=True)
            def stamp(m):
                return identity(m), m.st_mode, m.st_size, m.st_mtime_ns, m.st_ctime_ns
            if stamp(meta) != stamp(after):
                raise SupervisionError("Ext public executable changed during observation")
            entry = (identity(meta), digest, meta.st_mode)
        alias_id = None
        if exists(alias):
            meta = alias.lstat()
            if (not stat.S_ISLNK(meta.st_mode) or meta.st_uid != os.getuid()
                    or os.readlink(alias) != "codex-ext"):
                raise SupervisionError("unverified cdx public entry")
            alias_id = identity(meta)
        return entry, alias_id

    @staticmethod
    def _ext_digest(pair):
        return pair["current"] and pair["current"]["artifact"]["binary"]

    def _ext_floor_check(self, after, verify, *, recovering=False):
        target = after["current"]["artifact"]["sequence"]
        path, floor = read_floor(self.home, self.binary_name)
        if floor < target or (not recovering and floor != target):
            raise SupervisionError("Ext selection intent differs from durable floor")
        floor_id = identity(owned(path, stat.S_ISREG, single=True))
        if recovering:
            # A higher public generation must never be ignored just because
            # the retained intent's target equals the recorded floor. Older
            # writers may have staged higher exact signed evidence; no floor
            # is repaired or lowered by this recovery-only operation.
            public, _, evidence, _ = self._public_inventory()
            stage = self._admission_stage()
            staged = artifact_identity(self.home, stage, self.component, self.binary_name) if exists(stage) else None
            if any(seq > floor for seq in evidence):
                raise SupervisionError("public Ext artifact exceeds durable floor")
            if staged is not None:
                if staged["sequence"] != floor or (floor in evidence and evidence[floor] != staged):
                    raise SupervisionError("ambiguous private Ext floor reservation")
            if floor not in evidence and staged is None:
                raise SupervisionError("unproved Ext floor")
        def check():
            verify()
            if (read_floor(self.home, self.binary_name)[1] != floor
                    or identity(owned(path, stat.S_ISREG, single=True)) != floor_id):
                raise SupervisionError("Ext durable floor changed during recovery")
            if recovering and (sorted(p.name for p in self.generations_dir.iterdir()
                                      if not p.name.startswith(".")) != public
                               or exists(stage) != (staged is not None)):
                raise SupervisionError("Ext floor evidence scope changed during recovery")
        check()
        return check

    def _ext_transition(self, before, after, committed):
        observation = self._ext_entry_observation()
        entry, alias = observation
        digest = entry and entry[1]
        old, new = self._ext_digest(before), self._ext_digest(after)
        sequence = after["current"]["artifact"]["sequence"]
        if any(e["artifact"]["sequence"] >= sequence for e in before.values() if e is not None):
            raise SupervisionError("invalid non-increasing Ext installer selection")
        # Existing installations must retain their original valid cdx alias.
        # Only a genuine first publication can have a missing alias; its
        # actual legal sequence is absent/absent -> new/absent -> new/alias.
        if old is None:
            legal = ((digest is None and alias is None)
                     or (committed and digest == new))
        else:
            legal = alias is not None and (digest == old or (committed and digest == new))
        if not legal:
            raise SupervisionError("ambiguous Ext public entry for selection intent")
        return observation

    def _verify_ext_pair(self, pair, verify):
        verify()
        observation = self._ext_entry_observation()
        entry, alias = observation
        if (entry and entry[1]) != self._ext_digest(pair) or (entry is None) != (alias is None):
            raise SupervisionError("Ext selected pair and public entry differ")
        public = self.prefix / "bin/codex-ext"
        if entry:
            with public.open("rb") as f:
                if identity(os.fstat(f.fileno())) != entry[0]:
                    raise SupervisionError("Ext public executable identity changed")
                os.fsync(f.fileno())
        fsync_dir(public.parent)
        if self._ext_entry_observation() != observation or self._pair() != pair:
            raise SupervisionError("Ext public entry or selection readback changed")
        verify()

    def _publish_ext_entry(self, target, verify, observation):
        verify()
        if self._artifact(target["version"]) != target["artifact"]:
            raise SupervisionError("Ext intended signed artifact changed")
        public = self.prefix / "bin/codex-ext"
        alias = public.with_name("cdx")
        digest = target["artifact"]["binary"]
        if self._ext_entry_observation() != observation:
            raise SupervisionError("codex-ext public entry changed before publication")
        entry, alias_id = observation
        if entry is None or entry[1] != digest:
            temp = public.with_name(f".codex-ext.tmp.{os.getpid()}.{time.time_ns()}")
            with temp.open("xb") as out, self.generation_binary(target["version"]).open("rb") as src:
                shutil.copyfileobj(src, out)
                os.fchmod(out.fileno(), 0o755)
                out.flush()
                os.fsync(out.fileno())
            verify()
            if sha256_file(temp) != digest or self._ext_entry_observation() != observation:
                raise SupervisionError("codex-ext staged bytes or public entry changed")
            os.replace(temp, public)
            fsync_dir(public.parent)
            entry, actual_alias = self._ext_entry_observation()
            if entry is None or entry[1] != digest or actual_alias != alias_id:
                raise SupervisionError("codex-ext public entry readback mismatch")
        verify()
        if self._ext_entry_observation() != (entry, alias_id):
            raise SupervisionError("codex-ext entry changed before alias publication")
        if alias_id is None:
            os.symlink("codex-ext", alias)
            fsync_dir(alias.parent)
            alias_id = identity(alias.lstat())
        if self._ext_entry_observation() != (entry, alias_id):
            raise SupervisionError("cdx entry readback mismatch")
        verify()

    def selected_generation(self) -> dict:
        return self._selected_from_links(self.comp_root, self.binary_name, self.component)

    def _component_generation(self, version: str) -> dict:
        return self._generation_info(
            version=validate_token(version, VER_RE, "version"), previous=None,
            generations_dir=self.generations_dir, binary_name=self.binary_name,
            component=self.component,
        )

    def selected_runner_generation(self) -> dict | None:
        if not self.has_runner:
            return None
        assert self.runner_root is not None and self.runner_binary is not None and self.runner_component is not None
        return self._selected_from_links(self.runner_root, self.runner_binary, self.runner_component)

    def is_enrolled(self) -> bool:
        return regular_file(self.service_dir / "run")

    def _inspect_running(self) -> dict:
        info = dict(enrolled=self.is_enrolled(), state="not_enrolled", pid=None, exe=None, start_ticks=None)
        if not info["enrolled"]:
            return info
        if self._proc_reader is not None:
            return self._proc_reader(self.service_dir)
        try:
            res = subprocess.run(
                [self.sv_bin, "status", str(self.service_dir)], capture_output=True, text=True, timeout=10,
            )
        except (OSError, subprocess.TimeoutExpired):
            return dict(info, state="error", raw="sv status unavailable")
        line = (res.stdout or res.stderr).strip()
        if res.returncode != 0:
            return dict(info, state="error", raw=line)
        # The logger has its own PID even when the service has stopped.
        match = re.match(r"^(run|finish):\s+.*?\(pid\s+(\d+)\)", line.split("; ", 1)[0])
        if not match:
            return dict(info, state="stopped" if line.startswith("down:") else "error", raw=line)
        state, pid = match[1], int(match[2])
        return dict(info, state="running" if state == "run" else state,
                    raw=line) | {"pid": pid, **proc_identity(pid)}

    def _version_from_exe(
        self,
        exe: str | None,
        generations_dir: Path | None = None,
        binary_name: str | None = None,
    ) -> str | None:
        if not exe:
            return None
        gdir = generations_dir or self.generations_dir
        bname = binary_name or self.binary_name
        cleaned = exe[:-10] if exe.endswith(" (deleted)") else exe
        try:
            rel = Path(cleaned).relative_to(gdir.resolve())
            if len(rel.parts) == 2 and rel.parts[1] == bname:
                return rel.parts[0]
        except ValueError:
            pass
        return None

    def status(self, *, readiness_cmd: list[str] | str | None = None) -> dict:
        with self._activation_lock() as verify:
            return self._status(normalize_command(readiness_cmd), verify)

    def _readback_selections(self):
        base = self.home / ".local/lib/codex"
        result = {}
        for root in self._component_roots():
            if not exists(root):
                continue
            component = str(root.relative_to(base))
            sup = ServiceSupervisor(component=component, binary_name=RELEASE_COMPONENTS[component],
                                    service_name=self.service_name, home=self.home, prefix=self.prefix)
            sup._intent_free()
            pair = sup._pair()
            record = {"pair": pair, "images": {}}
            for label in ("current", "previous"):
                entry = pair[label]
                if entry:
                    image = sup.generation_binary(entry["version"])
                    record["images"][label] = identity(owned(image, stat.S_ISREG, single=True))
            result[component] = record
        return result

    def _readback_image(self, selections, component):
        record = selections.get(component)
        pair = record and record["pair"]
        entry = pair and pair["current"]
        previous = pair and pair["previous"]
        version = entry and entry["version"]
        path = (self.home / ".local/lib/codex" / component / "generations" /
                version / RELEASE_COMPONENTS[component]) if version else None
        return {"version": version, "previous_version": previous and previous["version"],
                "binary_path": str(path) if path else None,
                "binary_sha256": entry and entry["artifact"]["binary"],
                "valid": bool(entry), "image": record["images"]["current"] if entry else None}

    @staticmethod
    def _positive_process(process, expected):
        pid, ticks = process.get("pid"), process.get("start_ticks")
        return (isinstance(pid, int) and pid > 0 and isinstance(ticks, int) and ticks > 0
                and process.get("uid") == os.getuid() and expected["valid"]
                and process.get("exe") == expected["binary_path"]
                and process.get("image") == expected["image"])

    def _readback_member(self, name, registration, selections):
        mode = registration[5]
        short = name.removesuffix("-tunnel").removesuffix("-mcp")
        component = self._service_component(name)
        sup = ServiceSupervisor(component=component, binary_name=RELEASE_COMPONENTS[component],
                                service_name=name, home=self.home, prefix=self.prefix,
                                sv_bin=self.sv_bin, proc_reader=self._proc_reader)
        expected = self._readback_image(selections, component)
        child_expected = self._readback_image(selections, "mcp/" + short) if mode == "legacy" else None
        # A hidden registration is deliberately not queried by native status.
        if registration[0] != sup.service_dir:
            running = {"state": "offline", "enrolled": True}
        else:
            running = sup._inspect_running()
        process = {k: running.get(k) for k in ("pid", "start_ticks", "uid", "exe", "image")}
        children = []
        child_ok = child_expected is None
        if child_expected is not None and running.get("state") == "running":
            if isinstance(process["pid"], int) and isinstance(process["start_ticks"], int):
                if self._proc_reader is not None:
                    records = running.get("children")
                else:
                    observed = proc_children(process["pid"], process["start_ticks"])
                    records = None if observed is None else [
                        proc_identity(pid) for pid, _, _ in observed]
                    if records is not None and any(
                            (r.get("pid"), r.get("start_ticks"), r.get("exe")) != item
                            for r, item in zip(records, observed)):
                        records = None
                if records is not None:
                    children = sorted(records, key=lambda r: r.get("pid") or 0)
                    # The generated legacy plan has one exact MCP child.
                    # Other/unknown children are an ambiguous domain, not a match.
                    child_ok = len(children) == 1 and self._positive_process(children[0], child_expected)
        deleted = any(str(p.get("exe") or "").endswith(" (deleted)")
                      for p in [process, *children])
        state = running.get("state")
        matched = (state == "running" and running.get("enrolled") is True
                   and not deleted and self._positive_process(process, expected) and child_ok)
        return {"service": name, "component": component, "mode": mode,
                "selected": expected, "child_selected": child_expected,
                "process": process, "children": children, "state": state,
                "deleted_image": deleted, "matched": matched}

    def _status(self, norm_readiness: list[str] | None, verify) -> dict:
        def snapshot():
            verify()
            registry = self._registry()
            plan = self._check_group(registry)
            if any(name not in registry for name in self.companion_services):
                raise SupervisionError("required companion registration absent")
            selections = self._readback_selections()
            members = {name: self._readback_member(name, reg, selections)
                       for name, reg in sorted(registry.items())}
            verify()
            return registry, selections, members, plan

        before = snapshot()
        registry, selections, members, plan = before
        primary = members.get(self.service_name)
        selected = self._readback_image(selections, self.component)
        runner_selected = self._readback_image(selections, self.runner_component) if self.has_runner else None
        primary_role = bool(primary and (
            (primary["mode"] == "legacy" and primary["child_selected"] is not None
             and self.has_runner and primary["child_selected"] == selected)
            or (not self.has_runner and primary["component"] == self.component)))
        complete = bool(primary_role and selected["valid"]
                        and set(registry) == set(plan["required"])
                        and self._group_selected(plan, selections)
                        and all(m["matched"] for m in members.values()))
        readiness_error = None
        readiness_checked = bool(complete and norm_readiness)
        if readiness_checked:
            readiness_error = command_failure(norm_readiness, "readiness command")
        after = snapshot()
        identical = before == after
        # No positive receipt based on an earlier process/group/readiness.
        if not primary:
            activation_state = "pending_activation" if registry else "not_enrolled"
        elif not identical or readiness_error:
            activation_state = "pending_activation" if not identical else "error"
        elif (set(registry) == set(plan["required"]) and self._group_selected(plan, selections)
              and primary["state"] == "stopped" and all(m["state"] == "stopped" for m in members.values())):
            activation_state = "stopped"
        elif complete:
            activation_state = "active"
        else:
            activation_state = "pending_activation"
        running = (after[2].get(self.service_name) or {}) if not identical else (primary or {})
        process = running.get("process", {})
        exe = process.get("exe")
        run_version = self._version_from_exe(exe)
        if self.has_runner:
            children = running.get("children", [])
            run_version = self._version_from_exe(children[0].get("exe")) if len(children) == 1 else None
        out = {"component": self.component, "service": self.service_name,
               "selected_generation": selected,
               "running_generation": {"version": run_version, "state": running.get("state", "not_enrolled"),
                                      **process, "deleted_image": running.get("deleted_image", False),
                                      "readiness_checked": readiness_checked,
                                      "readiness_ok": (not bool(readiness_error) and identical and complete),
                                      "readiness_error": readiness_error},
               "activation_state": activation_state,
               "group": list(after[2].values()),
               "required_services": sorted(after[3]["required"])}
        if self.has_runner:
            out["runner_component"] = self.runner_component
            out["selected_runner_generation"] = runner_selected
            out["running_generation"]["runner_version"] = self._version_from_exe(
                exe, self.runner_generations_dir, self.runner_binary)
        if self.companion_services:
            out["companions"] = [after[2][name] for name in self.companion_services]
        if not identical:
            out["deferred_reason"] = "process, admitted pair or managed group changed during readback"
        elif activation_state == "pending_activation":
            missing = sorted(set(plan["required"]) - set(registry))
            out["deferred_reason"] = ("required configured companion absent: " + ", ".join(missing)
                                      if missing else "complete contemporaneous group identity not verified")
        return out

    def _is_mcp_tunnel_service(self) -> bool:
        if (
            self.component in RELEASE_COMPONENTS
            and self.component.startswith("mcp/")
            and self.runner_component == "transport/tunnel-client"
            and self.runner_binary == "tunnel-client"
        ):
            return True
        return (
            self.component == "transport/tunnel-client"
            and self.binary_name == "tunnel-client"
            and self.service_name.startswith("termux-")
            and self.service_name.endswith("-tunnel")
        )

    def _mcp_enrollment_args(self, exec_args: list[str], extra_env: dict[str, str] | None) -> list[str]:
        args = list(exec_args)
        if not self._is_mcp_tunnel_service():
            return args
        flag = "--admin-ui.codex-enabled"
        disabled = {"false", "False", "FALSE", "f", "F", "0"}
        if not args or args[0] != "run" or "--" in args:
            raise SupervisionError("MCP tunnel enrollment requires an unambiguous run command")
        for arg in args[1:]:
            if arg == flag or (
                arg.startswith(flag + "=") and arg.split("=", 1)[1] not in disabled
            ):
                raise SupervisionError("MCP tunnel enrollment conflicts with an enabled Codex bridge")
        env_value = (extra_env or {}).get(
            "ADMIN_UI_CODEX_ENABLED", os.environ.get("ADMIN_UI_CODEX_ENABLED", "")
        )
        if env_value and env_value not in disabled:
            raise SupervisionError("MCP tunnel enrollment conflicts with ADMIN_UI_CODEX_ENABLED")
        return [
            "run",
            flag + "=false",
            *(arg for arg in args[1:] if not arg.startswith(flag + "=")),
        ]

    def enroll(self, *, exec_args: list[str], extra_env: dict[str, str] | None = None,
               selected_version: str | None = None) -> dict:
        with self._activation_lock() as verify:
            return self._enroll(exec_args=exec_args, extra_env=extra_env,
                                selected_version=selected_version, verify=verify)

    def _enroll(self, *, exec_args, extra_env, selected_version, verify):
        selections = self._readback_selections()
        registry = self._registry()
        self._check_group(registry)
        if any(path.name.startswith(".codex-offline-") for path, *_ in registry.values()):
            raise SupervisionError("hidden registration cannot be enrolled")
        if any(name not in registry for name in self.companion_services):
            raise SupervisionError("required companion absent")
        exec_args = self._mcp_enrollment_args(exec_args, extra_env)
        if (self.component.startswith("mcp/")
                and self.has_runner != self.service_name.endswith("-tunnel")):
            raise SupervisionError("service and runner declaration disagree")
        if self.component == "ext":
            raise SupervisionError("unsupervised component cannot enroll")
        mode, config_digest = self._registration_plan(self.service_name, exec_args, extra_env or {})
        if self._service_component(self.service_name) == "transport/tunnel-client":
            if self.has_runner != (mode == "legacy") and self.component != "transport/tunnel-client":
                raise SupervisionError("legacy runner plan differs from enrollment")
            if mode == "legacy" and not self.has_runner:
                raise SupervisionError("legacy enrollment requires explicit runner/component plan")
            if mode == "uds" and self.service_name.removesuffix("-tunnel") + "-mcp" not in registry:
                raise SupervisionError("required direct MCP companion absent")
        selected = self._readback_image(selections, self.component)
        if selected_version is not None and selected["version"] != selected_version:
            raise SupervisionError("selected generation changed before enrollment")
        if not selected["valid"]:
            raise SupervisionError(
                f"cannot enroll '{self.service_name}': no valid selected generation under {self.current_link}"
            )
        if self.has_runner:
            runner_selected = self._readback_image(selections, self.runner_component)
            if runner_selected is None or not runner_selected["valid"]:
                raise SupervisionError(
                    f"cannot enroll '{self.service_name}': no valid runner generation under {self.runner_current_link}"
                )
            assert self.runner_current_link is not None
            assert self.runner_binary is not None
            stable_bin = self.runner_current_link / self.runner_binary
        else:
            stable_bin = self.current_link / self.binary_name

        component = self._service_component(self.service_name)
        expected_bin = self.home / ".local/lib/codex" / component / "current" / RELEASE_COMPONENTS[component]
        if stable_bin != expected_bin:
            raise SupervisionError("enrollment executable role differs from managed plan")
        log_out = self.state_dir / "log"

        env_lines = []
        for k, v in sorted((extra_env or {}).items()):
            if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", k):
                raise SupervisionError(f"invalid env key: {k!r}")
            env_lines.append(f"export {k}={shlex.quote(v)}")
        exec_line = "exec " + shlex.join([str(stable_bin), *exec_args])
        run_script = "\n".join(["#!/bin/sh", "set -eu", "exec 2>&1", *env_lines, exec_line, ""])
        log_script = f"#!/bin/sh\nexec svlogd -tt {shlex.quote(str(log_out))}\n"

        result = {"enrolled": True, "service_dir": str(self.service_dir), "stable_bin": str(stable_bin)}
        # Prospective descriptor includes the exact intended mode/config.
        # Validate all required selections, even a configured UDS peer that
        # has not yet been registered during the supported worker-first path.
        expected = (self.service_dir, None, hashlib.sha256(run_script.encode()).hexdigest(),
                    hashlib.sha256(log_script.encode()).hexdigest(), None, mode, config_digest)
        prospective = {**registry, self.service_name: expected}
        plan = self._check_group(prospective)
        if not self._group_selected(plan, selections):
            raise SupervisionError("required group selected artifact absent or invalid")
        def preflight():
            verify()
            if self._registry() != registry or self._readback_selections() != selections:
                raise SupervisionError("registration or selected artifacts changed during enrollment")
            if (self._registration_plan(self.service_name, exec_args, extra_env or {}) != (mode, config_digest)
                    or self._check_group(prospective) != plan):
                raise SupervisionError("enrollment config/group plan changed")
        preflight()
        if self.service_name in registry:
            if ((self.service_dir / "run").read_text() != run_script
                    or (self.service_dir / "log/run").read_text() != log_script):
                raise SupervisionError("existing enrollment differs; refusing rewrite")
            preflight()
            return result
        parent = self.service_dir.parent
        real_dirs(parent, create=True)
        if any(parent.glob(f".codex-enroll-{self.service_name}.*")):
            raise SupervisionError("unresolved private enrollment stage")
        real_dirs(log_out, create=True)
        stage = parent / f".codex-enroll-{self.service_name}.{os.getpid()}.{time.time_ns()}"
        stage.mkdir(mode=0o700)
        (stage / "log").mkdir(mode=0o700)
        atomic_write_private(stage / "run", run_script, mode=0o700)
        atomic_write_private(stage / "log/run", log_script, mode=0o700)
        sync_tree(stage)
        descriptor = self._registration_descriptor(stage, self.service_name,
                                                   owned(parent, stat.S_ISDIR),
                                                   published_path=self.service_dir)
        if descriptor[2:4] != expected[2:4] or descriptor[5:] != expected[5:]:
            raise SupervisionError("private enrollment descriptor differs from intended plan")
        prospective[self.service_name] = descriptor
        preflight()
        if self._registration_descriptor(stage, self.service_name, owned(parent, stat.S_ISDIR),
                                         published_path=self.service_dir) != descriptor:
            raise SupervisionError("private enrollment descriptor changed")
        rename_noreplace(stage, self.service_dir)
        fsync_dir(parent)
        published = self._registry()
        if (published != prospective or self._check_group(published) != plan
                or self._readback_selections() != selections):
            raise SupervisionError("enrollment domain readback mismatch")
        verify()
        return result

    def activate(
        self,
        version: str,
        *,
        busy_check_cmd: list[str] | str | None = None,
        readiness_cmd: list[str] | str | None = None,
        restart_timeout: float = 15.0,
    ) -> dict:
        with self._activation_lock() as verify:
            return self._activate(version, normalize_command(busy_check_cmd),
                                  normalize_command(readiness_cmd), restart_timeout, verify)

    def _check_provider_transition(self, current: str | None, target: dict) -> None:
        if self.component != "providers/chatgpt" or current is None or current == target["version"]:
            return

        def level(generation: dict) -> int:
            if not generation["valid"]:
                raise SupervisionError("cannot verify Provider binding reader")
            try:
                result = subprocess.run(
                    [generation["binary_path"], "binding-reader-level"],
                    capture_output=True, timeout=5,
                )
            except (OSError, subprocess.TimeoutExpired) as err:
                raise SupervisionError("cannot verify Provider binding reader") from err
            if result.returncode == 0 and re.fullmatch(rb"[1-9][0-9]{0,8}\n", result.stdout):
                return int(result.stdout)
            if (result.returncode == 2 and not result.stdout and result.stderr ==
                    b"chatgpt-provider: unknown subcommand 'binding-reader-level' (try --help)\n"):
                return 0
            raise SupervisionError("cannot verify Provider binding reader")

        if level(target) < level(self._component_generation(current)):
            raise SupervisionError("Provider transition to a lower binding reader level refused")

    def _activate(self, version: str, busy: list[str] | None,
                  readiness: list[str] | None, timeout: float, verify) -> dict:
        self._intent_free()
        pair = self._pair()
        self._check_related_pairs()
        self._check_group(self._registry())
        candidate = self._artifact(version)
        if candidate["sequence"] > read_floor(self.home, self.binary_name)[1]:
            raise SupervisionError("target is not admitted")
        current = pair["current"] and pair["current"]["version"]
        self._check_provider_transition(current, self._component_generation(version))
        status = self._status(readiness, verify)
        if current == version and status["activation_state"] == "active":
            return status
        status.update(activation_state="pending_activation",
                      deferred_reason="ordinary rebind requires offline selection or future guarded activation")
        return status

    def rollback(
        self,
        *,
        busy_check_cmd: list[str] | str | None = None,
        readiness_cmd: list[str] | str | None = None,
        restart_timeout: float = 15.0,
    ) -> dict:
        with self._activation_lock() as verify:
            self._intent_free()
            self._pair()
            previous = self._strict_link(self.previous_link)
            if not previous:
                raise SupervisionError(f"no previous generation recorded at {self.previous_link}")
            return self._activate(previous, normalize_command(busy_check_cmd),
                                  normalize_command(readiness_cmd), restart_timeout, verify)

    # Historical deferred fresh-publisher predicate retained only for
    # explicit nonclosure regression; no production activation calls it.
    def _health_file_stamp(self) -> tuple[int, int] | None:
        try:
            observed = (self.state_dir / "health.url").stat()
            return observed.st_ino, observed.st_mtime_ns
        except FileNotFoundError:
            return None

    def _tunnel_ready(self, before: tuple[int, int] | None, timeout: float, *, required: bool = False) -> bool:
        try:
            after = self._health_file_stamp()
            if after is None:
                return before is None and not required
            if after == before:
                return False
            url = (self.state_dir / "health.url").read_text().strip()
            match = re.fullmatch(r"http://127\.0\.0\.1:(\d{1,5})", url)
            if not match or not 0 < int(match[1]) <= 65535:
                return False
            conn = http.client.HTTPConnection("127.0.0.1", int(match[1]), timeout=timeout)
            try:
                conn.request("GET", "/readyz")
                return conn.getresponse().status == 200
            finally:
                conn.close()
        except (OSError, http.client.HTTPException, ValueError):
            return False


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    norm_argv = preprocess_cli_argv(raw_argv)

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--component", required=True)
    parser.add_argument("--binary", required=True)
    parser.add_argument("--service", required=True)
    parser.add_argument(
        "--runner-component",
        default=None,
        help="Optional supervisor runner component (e.g. transport/tunnel-client for MCP tunnels)",
    )
    parser.add_argument(
        "--runner-binary",
        default=None,
        help="Optional supervisor runner binary name (e.g. tunnel-client)",
    )
    parser.add_argument(
        "--companion-service",
        action="append",
        default=[],
        help="Additional service name sharing the same component generation",
    )
    parser.add_argument("--home", type=Path, default=None)
    parser.add_argument("--prefix", type=Path, default=None)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_status = sub.add_parser("status", help="report selected, running, and activation state")
    p_status.add_argument("--readiness-cmd", default=None)

    p_enroll = sub.add_parser("enroll", help="explicitly opt-in and create runit service scripts")
    p_enroll.add_argument("--selected-version", default=None)
    p_enroll.add_argument("--arg", action="append", default=[])
    p_enroll.add_argument("--env", action="append", default=[], help="KEY=VALUE")

    p_act = sub.add_parser("activate", help="read-only exact-target noop or pending; no rebind")
    p_act.add_argument("version")
    p_act.add_argument("--require-provider-reader-guard", action="store_true",
                       help="require the Provider binding-transition contract")
    p_rb = sub.add_parser("rollback", help="read-only ordinary rollback fence")
    p_offline = sub.add_parser("select-offline", help="select only in a physically offline domain")
    p_offline.add_argument("version", nargs="?")
    p_offline.add_argument("--previous", action="store_true")
    p_admit = sub.add_parser("admit-install", help="finalize authenticated installer component admission")
    p_admit.add_argument("source", type=Path)
    p_retire = sub.add_parser("retire-install", help="packet-bound first-epoch installer child only")
    p_retire.add_argument("phase", choices=("prepare-lock", "preflight", "commit"))
    for name in ("packet", "work", "installer"):
        p_retire.add_argument(name, type=Path)
    sub.add_parser("recover-ext-selection", help="installer-owned explicit Ext intent recovery only")
    for command in (p_act, p_rb):
        command.add_argument("--busy-check-cmd", default=None)
        command.add_argument("--readiness-cmd", default=None)
        command.add_argument("--timeout", type=float, default=15.0)

    args = parser.parse_args(norm_argv)
    try:
        if getattr(args, "require_provider_reader_guard", False) and args.component != "providers/chatgpt":
            raise SupervisionError("the binding reader guard requires the ChatGPT Provider")
        sup = ServiceSupervisor(
            component=args.component,
            binary_name=args.binary,
            service_name=args.service,
            runner_component=args.runner_component,
            runner_binary=args.runner_binary,
            companion_services=args.companion_service,
            home=args.home,
            prefix=args.prefix,
        )
        if args.cmd == "status":
            res = sup.status(readiness_cmd=args.readiness_cmd)
        elif args.cmd == "select-offline":
            res = sup.select_offline(args.version, previous=args.previous)
        elif args.cmd == "admit-install":
            res = sup.admit_install(args.source)
        elif args.cmd == "retire-install":
            res = sup.retire_install(args.phase, args.packet, args.work, args.installer)
        elif args.cmd == "recover-ext-selection":
            res = sup.recover_ext_selection()
        elif args.cmd == "enroll":
            env_map = {}
            for item in args.env:
                if "=" not in item:
                    raise SupervisionError(f"--env must be KEY=VALUE: {item!r}")
                k, v = item.split("=", 1)
                env_map[k] = v
            res = sup.enroll(exec_args=args.arg, extra_env=env_map,
                             selected_version=args.selected_version)
        else:
            operation = sup.activate if args.cmd == "activate" else sup.rollback
            versions = [args.version] if args.cmd == "activate" else []
            res = operation(
                *versions, busy_check_cmd=args.busy_check_cmd,
                readiness_cmd=args.readiness_cmd, restart_timeout=args.timeout,
            )
        print(json.dumps(res, indent=2, sort_keys=True))
        return 0
    except (SupervisionError, OSError, ValueError, KeyError, TypeError, tarfile.TarError, subprocess.TimeoutExpired) as err:
        print(f"runit_service: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
