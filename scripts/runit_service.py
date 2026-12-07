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


def ensure_private_dir(path: Path) -> None:
    if path.is_symlink():
        raise SupervisionError(f"refusing symlink directory: {path}")
    path.mkdir(parents=True, exist_ok=True)
    os.chmod(path, 0o700)


def atomic_write_private(path: Path, body: str, mode: int = 0o600) -> None:
    parent = path.parent
    ensure_private_dir(parent)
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
    ensure_private_dir(parent)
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
def stable_lock(path: Path, *, create=False):
    flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK
    if create:
        flags |= os.O_CREAT
    else:
        owned(path, stat.S_ISREG, single=True)
    fd = os.open(path, flags, 0o600)
    try:
        def verify():
            named = owned(path, stat.S_ISREG, single=True)
            held = os.fstat(fd)
            if identity(named) != identity(held) or not stat.S_ISREG(held.st_mode):
                raise SupervisionError(f"lock identity changed: {path}")
        verify()
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as err:
            raise SupervisionError(f"another activation or native receiver owns {path}") from err
        verify()
        if create:
            os.fsync(fd)
            fsync_dir(path.parent)
        yield verify
        verify()
    finally:
        os.close(fd)


def artifact_identity(home: Path, root: Path, component: str, binary: str,
                      *, archive_source: Path | None = None) -> dict:
    """Authenticate actual archive bytes and every extracted file, not local sums alone.
    archive_source is only an exact reauthentication of legacy bytes supplied by
    the current signed installer; it does not imply prior admission.
    """
    release = RELEASE_COMPONENTS.get(component)
    if release != binary:
        raise SupervisionError("unsupported component artifact")
    real_dirs(root)
    owned(root, stat.S_ISDIR)
    signed = root / "signed"
    owned(signed, stat.S_ISDIR)
    sums, sig = signed / "SHA256SUMS", signed / "SHA256SUMS.sig"
    key = signed / "release-public-key.pem"
    for path in (sums, sig):
        owned(path, stat.S_ISREG, single=True)
    if sig.stat().st_size != 64 or sums.stat().st_size > 65536:
        raise SupervisionError("invalid signature/manifest size")
    trust = home / ".local/lib/codex/wrapper/release-public-key.pem"
    owned(trust, stat.S_ISREG, single=True)
    keys = [trust]
    retired = trust.parent / "retired-keys"
    if exists(retired):
        owned(retired, stat.S_ISDIR)
        keys += [k for k in sorted(retired.glob("*.pem"))
                 if re.fullmatch(r"[0-9a-f]{64}", k.stem)
                 and regular_file(k) and sha256_file(k) == k.stem]
    if exists(key):
        owned(key, stat.S_ISREG, single=True)
        keys = [k for k in keys if k.read_bytes() == key.read_bytes()]
    for k in keys:
        if subprocess.run(
                ["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", str(k),
                 "-rawin", "-in", str(sums), "-sigfile", str(sig)],
                capture_output=True, timeout=10).returncode == 0:
            verified_key = sha256_file(k)
            break
    else:
        raise SupervisionError("untrusted artifact signature")
    headers = sums.read_text(encoding="ascii").splitlines()[:4]
    tag = "termux-mcp" if release in MCP_BUNDLE_COMPONENTS else release
    if (len(headers) != 4 or headers[:2] != [
            "# format=codex-release-sums-v1", f"# component={tag}"]
            or not re.fullmatch(r"# sequence=[1-9][0-9]{0,9}", headers[2])
            or not re.fullmatch(r"# commit=[0-9a-f]{40}", headers[3])):
        raise SupervisionError("invalid authenticated manifest headers")
    seq = int(headers[2].removeprefix("# sequence="))
    commit = headers[3].removeprefix("# commit=")
    if seq > 2147483647:
        raise SupervisionError("invalid release sequence")
    archive_name = f"{release}-aarch64-linux-android.tar.gz"
    archive = signed / archive_name
    if not exists(archive) and archive_source is not None:
        archive = archive_source
    owned(archive, stat.S_ISREG, single=True)
    digest = sha256_file(archive)
    if archive.stat().st_size > 67108864 or read_checksums(sums).get(archive_name) != digest:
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
            name = member.name.removeprefix("./").rstrip("/")
            if not name and member.isdir():
                continue
            rel = Path(name)
            if (rel.is_absolute() or not name or ".." in rel.parts or str(rel) != name
                    or rel.parts[0] == "signed" or name == binary or name in seen):
                raise SupervisionError("unsafe or duplicate archive member")
            seen.add(name)
            path = root / rel
            if member.isdir():
                owned(path, stat.S_ISDIR)
                continue
            if not member.isfile():
                raise SupervisionError("nonregular archive member")
            total += member.size
            if total > 268435456 or len(seen) > 4096:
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
            "manifest": sha256_file(sums), "signature": sha256_file(sig),
            "key": verified_key, "archive": digest, "binary": extracted[entry]}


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
        companions = (
            validate_token(name, NAME_RE, "companion_service")
            for name in companion_services or ()
        )
        self.companion_services = tuple(dict.fromkeys(
            name for name in companions if name != self.service_name
        ))
        self.home = home or Path.home()
        self.prefix = prefix or Path(os.environ.get("PREFIX", "/data/data/com.termux/files/usr"))
        self.sv_bin = sv_bin
        self._proc_reader = proc_reader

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
            exact = artifact_identity(self.home, directory, component, binary_name)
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
        info = artifact_identity(self.home, self.generation_dir(version),
                                 self.component, self.binary_name,
                                 archive_source=archive_source)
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

    def _registration_plan(self, name, args, environment):
        # The supported generated domain is finite. Do not infer arbitrary
        # shell, alternative executable, arbitrary YAML or an extra runner
        # from a canonical-looking service name.
        if name == "chatgpt-provider":
            if args != ["serve"]:
                raise SupervisionError("unknown Provider service arguments")
            return "provider", None
        if name.endswith("-mcp"):
            socket = self.home / ".local/state/codex/services" / name / "mcp.sock"
            if args != ["--unix-socket", str(socket)]:
                raise SupervisionError("unknown direct MCP worker arguments")
            return "worker", None
        short = name.removesuffix("-tunnel")
        config = self.home / ".config/codex/tunnels" / (short + ".yaml")
        flag = "--admin-ui.codex-enabled=false"
        legacy = "--mcp.stdio-send-initialized-notification"
        expected = ["run", flag, "--config", str(config)]
        if args not in (expected, [*expected, legacy]):
            raise SupervisionError("unknown tunnel service arguments or config")
        if environment.get("ADMIN_UI_CODEX_ENABLED", "") not in ("","false","False","FALSE","f","F","0"):
            raise SupervisionError("enabled Codex bridge in registration")
        owned(config, stat.S_ISREG, single=True)
        if config.stat().st_size > 65536:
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
        for raw in config.read_text().splitlines():
            if not raw.strip() or raw.lstrip().startswith("#"):
                continue
            if "\t" in raw:
                raise SupervisionError("unsupported tunnel config indentation")
            indent = len(raw) - len(raw.lstrip(" "))
            line = raw.strip()
            if indent == 0:
                section = line[:-1] if line.endswith(":") else None
                if section == "mcp":
                    if "mcp" in seen:
                        raise SupervisionError("duplicate MCP config section")
                    seen.add("mcp")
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
        if args == expected and mode == "server_urls" and sockets == [str(socket)] and not commands:
            return "uds", sha256_file(config)
        if args == [*expected,legacy] and mode == "commands" and commands == [str(worker_path)] and not sockets:
            return "legacy", sha256_file(config)
        raise SupervisionError("unrecognized or contradictory tunnel MCP domain")

    def _check_group(self, registry, *, allow_missing_worker=False):
        for name, registration in registry.items():
            mode = registration[5]
            if mode == "uds":
                worker = name.removesuffix("-tunnel") + "-mcp"
                if worker not in registry or registry[worker][5] != "worker":
                    if not allow_missing_worker:
                        raise SupervisionError("required direct MCP companion absent")
            elif mode == "legacy":
                worker = name.removesuffix("-tunnel") + "-mcp"
                if worker in registry:
                    raise SupervisionError("mixed legacy and direct MCP consumers")
        if self.has_runner:
            entry = registry.get(self.service_name)
            if entry is not None and entry[5] != "legacy":
                raise SupervisionError("runner declaration differs from actual registration")
        if self.component.startswith("mcp/") and self.service_name.endswith("-tunnel") and not self.has_runner:
            raise SupervisionError("missing legacy runner declaration")

    def _registry(self):
        """Snapshot exact standard visible/hidden registrations, including invalid aliases.
        Custom/alternate registration proof remains an external transition prerequisite.
        """
        parent = self.prefix / "var/service"
        names = self._service_names()
        if self.service_name not in names and self.component != "ext":
            raise SupervisionError("unsupported service name")
        if any(name not in names for name in self.companion_services):
            raise SupervisionError("unknown required companion")
        if not exists(parent):
            # No directory creation while merely checking registration.
            for ancestor in parent.parents:
                if exists(ancestor) and not stat.S_ISDIR(ancestor.lstat().st_mode):
                    raise SupervisionError("non-real registration ancestor")
            return {}
        real_dirs(parent)
        parent_meta = owned(parent, stat.S_ISDIR)
        result = {}
        for name in names:
            visible, hidden = parent / name, parent / (".codex-offline-" + name)
            paths = [x for x in (visible, hidden) if exists(x)]
            if len(paths) > 1:
                raise SupervisionError("both hidden and visible registration")
            if not paths:
                continue
            path = paths[0]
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
            comp = ("providers/chatgpt" if name == "chatgpt-provider" else
                    "transport/tunnel-client" if name.endswith("-tunnel") else
                    "mcp/" + name.removesuffix("-mcp"))
            expected = base / comp / "current" / RELEASE_COMPONENTS[comp]
            if argv[1] != str(expected):
                raise SupervisionError("unexpected service executable domain")
            mode, config_digest = self._registration_plan(name, argv[2:], environment)
            log_out = self.home / ".local/state/codex/services" / name / "log"
            if (log / "run").read_text() != f"#!/bin/sh\nexec svlogd -tt {shlex.quote(str(log_out))}\n":
                raise SupervisionError("unknown generated logger")
            if not os.access(run, os.X_OK) or not os.access(log / "run", os.X_OK):
                raise SupervisionError("non-executable registration")
            result[name] = (path, identity(meta), sha256_file(run),
                            sha256_file(log / "run"), identity(parent_meta), mode, config_digest)
        # An alternate visible alias to a known hidden/visible inode is not a
        # distinct valid native registration. Refuse rather than follow it.
        identities = {v[1] for v in result.values()}
        for path in parent.iterdir():
            if path.name.startswith(".") or path.name in names:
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
                if regular_file(run) and any(
                        str(root / "current") in run.read_text()
                        for root in self._component_roots()):
                    raise SupervisionError("custom managed consumer")
        return result

    @contextmanager
    def _activation_lock(self, *, installer=False):
        # Existing roots are never silently created by selection.
        roots = self._component_roots()
        with ExitStack() as stack:
            checks = []
            root_ids = {}
            present = [root for root in roots if exists(root)]
            if self.comp_root not in present:
                raise SupervisionError("component root is not published by its creator")
            for root in present:
                real_dirs(root)
                root_ids[root] = identity(owned(root, stat.S_ISDIR))
                checks.append(stack.enter_context(stable_lock(root / ".activation.lock", create=installer)))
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

    @contextmanager
    def _offline_domain(self, verify_roots):
        original = self._registry()
        self._check_group(original)
        if original and self.service_name not in original:
            raise SupervisionError("required primary registration absent")
        if self.companion_services and any(n not in original for n in self.companion_services):
            raise SupervisionError("required companion absent")
        if any(path.name != ".codex-offline-" + name
               for name, (path, *_) in original.items()):
            raise SupervisionError("watched registration is not offline")
        # An unregistered domain is only a supported positive with an
        # already authenticated completed selection (and separate actual
        # external no-consumer/old-writer admission).
        if not original and not exists(self.current_link):
            raise SupervisionError("unknown unregistered namespace")
        with ExitStack() as stack:
            checks = []
            for name, (path, *_rest) in sorted(original.items()):
                native = path / "supervise"
                real_dirs(native)
                owned(native, stat.S_ISDIR)
                control = native / "control"
                ctl = identity(owned(control, stat.S_ISFIFO))
                marker = path / "down"
                marker_meta = owned(marker, stat.S_ISREG, single=True)
                mark = identity(marker_meta)
                marker_bytes = sha256_file(marker)
                marker_mode = marker_meta.st_mode
                native_id = identity(native.lstat())
                lock_check = stack.enter_context(stable_lock(native / "lock"))
                logger_native = path / "log/supervise"
                logger_id = None
                logger_check = None
                if not exists(logger_native):
                    raise SupervisionError("missing native logger layout")
                if exists(logger_native):
                    real_dirs(logger_native)
                    logger_id = identity(owned(logger_native, stat.S_ISDIR))
                    logger_ctl = identity(owned(logger_native / "control", stat.S_ISFIFO))
                    logger_lock = logger_native / "lock"
                    # runsv owns the logger within its main receiver; some
                    # versions have a separate logger lock, some do not.
                    if exists(logger_lock):
                        logger_check = stack.enter_context(stable_lock(logger_lock))
                    fsync_dir(logger_native)
                fd = os.open(marker, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                stack.callback(os.close, fd)
                if identity(os.fstat(fd)) != mark:
                    raise SupervisionError("down marker identity changed")
                os.fsync(fd)
                fsync_dir(native)
                fsync_dir(path)
                fsync_dir(path.parent)
                def check(path=path, native=native, control=control, ctl=ctl,
                          marker=marker, mark=mark, fd=fd, lock_check=lock_check,
                          marker_bytes=marker_bytes, marker_mode=marker_mode,
                          native_id=native_id, logger_native=logger_native,
                          logger_id=logger_id, logger_ctl=logger_ctl, logger_check=logger_check):
                    lock_check()
                    if logger_id is not None:
                        if (identity(owned(logger_native, stat.S_ISDIR)) != logger_id
                                or identity(owned(logger_native / "control", stat.S_ISFIFO)) != logger_ctl):
                            raise SupervisionError("logger native identity changed")
                        if logger_check:
                            logger_check()
                    if (identity(owned(native, stat.S_ISDIR)) != native_id
                            or identity(owned(control, stat.S_ISFIFO)) != ctl
                            or identity(owned(marker, stat.S_ISREG, single=True)) != mark
                            or marker.lstat().st_mode != marker_mode
                            or sha256_file(marker) != marker_bytes
                            or identity(os.fstat(fd)) != mark):
                        raise SupervisionError("offline native domain changed")
                checks.append(check)
            def verify():
                verify_roots()
                if self._registry() != original:
                    raise SupervisionError("registration scope changed")
                for check in checks:
                    check()
            verify()
            yield verify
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

    def _recover_selection(self, verify):
        intent = self.comp_root / ".selection-intent.json"
        verify()
        if not exists(intent):
            fsync_dir(self.comp_root)
            self._pair()
            return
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
        if (not isinstance(record, dict) or set(record) != {"root","operation","before","after"}
                or record["root"] != str(self.comp_root)
                or record["operation"] not in ("select", "rollback")):
            raise SupervisionError("foreign or invalid selection intent")
        before = self._verify_record_pair(record["before"])
        after = self._verify_record_pair(record["after"])
        if (before["current"] == after["current"] or before["previous"] == after["previous"]
                or after["previous"] != before["current"] or after["current"] is None):
            raise SupervisionError("invalid selection transition")
        actual = self._pair()
        intermediate = {**before, "previous": after["previous"]}
        if actual == after:
            expected = after
        elif actual == before or actual == intermediate:
            expected = before
            if actual != before:
                self._write_pointer("previous", before["previous"], verify)
        else:
            raise SupervisionError("unexpected interrupted selection pair")
        if self._pair() != expected:
            raise SupervisionError("selection recovery readback failed")
        verify()
        fsync_dir(self.comp_root)
        intent.unlink()
        fsync_dir(self.comp_root)
        verify()

    def _select(self, current: str, previous: str | None, *, verify, operation="select"):
        self._intent_free()
        before = self._pair()
        def entry(version):
            return None if version is None else {"version": version, "artifact": self._artifact(version)}
        after = self._verify_record_pair({"current": entry(current), "previous": entry(previous)})
        changes = [name for name in ("previous", "current") if before[name] != after[name]]
        if not changes:
            return
        verify()
        intent = self.comp_root / ".selection-intent.json"
        if len(changes) == 2:
            if before["current"] == after["current"] or after["previous"] != before["current"]:
                raise SupervisionError("unsupported two-link transition")
            record = {"root": str(self.comp_root), "operation": operation,
                      "before": before, "after": after}
            atomic_write_private(intent, json.dumps(record, sort_keys=True) + "\n")
            verify()
        for name in changes:
            self._write_pointer(name, after[name], verify)
        if self._pair() != after:
            raise SupervisionError("selection commit readback failed")
        verify()
        if len(changes) == 2:
            intent.unlink()
            fsync_dir(self.comp_root)
        verify()

    def select_offline(self, version: str | None = None, *, previous=False):
        if (version is None) != previous:
            raise SupervisionError("select-offline requires VERSION or --previous")
        if self.component == "ext":
            raise SupervisionError("codex-ext public entry is installer-owned")
        with self._activation_lock() as roots:
            with self._offline_domain(roots) as verify:
                self._check_related_pairs()
                self._recover_selection(verify)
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
                    verify=verify, operation="rollback" if previous else "select")
                return {"activation_state": "stopped" if self._registry() else "not_enrolled",
                        "service": self.service_name, "selected_generation": self.selected_generation(),
                        "offline": bool(self._registry())}

    def _admission_stage(self):
        return self.home / ".local/share/codex/components" / ("." + self.binary_name + ".admission")

    def _verify_install_owner(self):
        # The current installer holds its existing Stage1 global transaction
        # directory through component admission. No extra lock namespace.
        lock = self.prefix / "bin/.codex-install.lock"
        owned(lock, stat.S_ISDIR)
        owner = lock / "owner"
        owned(owner, stat.S_ISREG, single=True)
        fields = dict(line.split("=", 1) for line in owner.read_text().splitlines())
        pid = int(fields["pid"])
        if (pid != os.getppid() or proc_start_ticks(pid) != int(fields["start"])
                or fields.get("boot") != Path("/proc/sys/kernel/random/boot_id").read_text().strip()):
            raise SupervisionError("component admission requires existing live installer owner")
        receipt = lock / "transaction"
        owned(receipt, stat.S_ISREG, single=True)
        if "phase=committed" not in receipt.read_text().splitlines():
            raise SupervisionError("installer transaction not committed")

    def admit_install(self, source: Path):
        self._verify_install_owner()
        exact = artifact_identity(self.home, source, self.component, self.binary_name)
        seq, version = exact["sequence"], exact["generation"]
        sync_tree(source)
        fsync_dir(source.parent)
        floor_path, _ = read_floor(self.home, self.binary_name)
        real_dirs(floor_path.parent, create=True)
        real_dirs(self.comp_root.parent, create=True)
        creator = False
        try:
            self.comp_root.mkdir(mode=0o700)
            fsync_dir(self.comp_root.parent)
            creator = True
        except FileExistsError:
            pass
        with self._activation_lock(installer=True) as roots:
            self._verify_install_owner()
            registry = self._registry()
            self._check_group(registry)
            def verify():
                roots()
                self._verify_install_owner()
                if self._registry() != registry:
                    raise SupervisionError("admission registration scope changed")
            verify()
            stage = self._admission_stage()
            floor_path, floor = read_floor(self.home, self.binary_name)
            if seq < floor:
                raise SupervisionError(f"sequence rollback rejected (got {seq}, installed {floor})")
            if exists(stage) and artifact_identity(self.home, stage, self.component, self.binary_name) != exact:
                raise SupervisionError("unsettled private admission; exact retry required")
            # Reconcile actual referenced/public legacy bytes before any
            # candidate publication or floor reservation. Never trust a
            # generation name or arbitrary directory maximum.
            real_dirs(self.generations_dir, create=True)
            final = self.generation_dir(version)
            proven = {}
            def authenticate_existing(selected):
                if selected in proven:
                    return proven[selected]
                selected_dir = self.generation_dir(selected)
                try:
                    old = self._artifact(selected)
                except (SupervisionError, FileNotFoundError):
                    old = self._artifact(selected, archive_source=source / "signed" /
                                         f"{self.binary_name}-aarch64-linux-android.tar.gz")
                    if old != exact:
                        raise SupervisionError("ambiguous legacy artifact provenance")
                    self._retain_archive(selected_dir, source, old)
                    if self._artifact(selected) != old:
                        raise SupervisionError("legacy artifact readback mismatch")
                proven[selected] = old
                return old
            for name in ("current", "previous"):
                selected = self._strict_link(self.comp_root / name)
                if selected is not None:
                    authenticate_existing(selected)
            ext_observation = None
            if self.component == "ext":
                ext_observation = self._ext_entry_observation()
                public_digest = ext_observation[0] and ext_observation[0][1]
                if public_digest and not any(v["binary"] == public_digest for v in proven.values()):
                    # A legacy prefix write may have completed before current
                    # was selected. Match actual bytes, then require exact
                    # authenticated archive/extraction provenance.
                    matching = []
                    for directory in self.generations_dir.iterdir():
                        if directory.name.startswith("."):
                            continue
                        owned(directory, stat.S_ISDIR)
                        binary = directory / self.binary_name
                        if regular_file(binary) and sha256_file(binary) == public_digest:
                            matching.append(directory.name)
                    if len(matching) != 1:
                        raise SupervisionError("ambiguous codex-ext public entry provenance")
                    authenticate_existing(matching[0])
            for old in proven.values():
                if old["sequence"] > floor:
                    verify()
                    atomic_write_private(floor_path, str(old["sequence"]) + "\n")
                    floor = read_floor(self.home, self.binary_name)[1]
                    if floor != old["sequence"]:
                        raise SupervisionError("legacy floor readback mismatch")
            if seq < floor:
                raise SupervisionError(f"sequence rollback rejected (got {seq}, installed {floor})")
            if exists(final) and not self._matching_final(exact, source):
                raise SupervisionError("immutable generation identity conflict")
            # Same-sequence conflicting public artifacts are never accepted.
            for directory in self.generations_dir.iterdir():
                if directory.name.startswith(".") or directory == final:
                    continue
                owned(directory, stat.S_ISDIR)
                manifest = directory / "signed/SHA256SUMS"
                if not regular_file(manifest):
                    raise SupervisionError("ambiguous public generation provenance")
                headers = manifest.read_text().splitlines()[:4]
                if len(headers) < 3 or not headers[2].startswith("# sequence="):
                    raise SupervisionError("ambiguous public generation sequence")
                claimed = headers[2].removeprefix("# sequence=")
                if claimed == str(seq):
                    raise SupervisionError("conflicting equal-sequence public identity")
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
            verify()
            # The stage is already durable and outside generations. Any
            # uncertain floor write leaves stage intact and cannot publish.
            atomic_write_private(floor_path, str(seq) + "\n")
            if read_floor(self.home, self.binary_name)[1] != seq:
                raise SupervisionError("component floor readback mismatch")
            verify()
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
            if not exists(self.comp_root / ".selection-intent.json"):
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
                    self._select(version, current if current != version else (
                        pair["previous"] and pair["previous"]["version"]), verify=verify)
                    if self.component == "ext":
                        self._publish_ext_entry(final, verify, ext_observation)
                    selected = True
            verify()
            return {"admitted": True, "selected": selected,
                    "activation_state": "not_enrolled" if selected else "pending_activation",
                    "service": self.service_name, "generation": version,
                    "sequence": seq}

    def _retain_archive(self, final, source, exact):
        name = f"{self.binary_name}-aarch64-linux-android.tar.gz"
        archive = final / "signed" / name
        if exists(archive):
            return
        supplied = source / "signed" / name
        if artifact_identity(self.home, final, self.component, self.binary_name,
                             archive_source=supplied) != exact:
            raise SupervisionError("legacy reauthentication mismatch")
        tmp = archive.with_name(f".{name}.tmp.{os.getpid()}.{time.time_ns()}")
        with tmp.open("xb") as out, supplied.open("rb") as src:
            shutil.copyfileobj(src, out)
            out.flush()
            os.fsync(out.fileno())
        rename_noreplace(tmp, archive)
        fsync_dir(archive.parent)

    def _matching_final(self, exact, source):
        final = self.generation_dir(exact["generation"])
        if not exists(final):
            return False
        try:
            return self._artifact(exact["generation"], archive_source=source / "signed" /
                                  f"{self.binary_name}-aarch64-linux-android.tar.gz") == exact
        except (OSError, ValueError, SupervisionError, tarfile.TarError):
            return False

    def _ext_entry_observation(self):
        public = self.prefix / "bin/codex-ext"
        alias = self.prefix / "bin/cdx"
        entry = None
        if exists(public):
            meta = owned(public, stat.S_ISREG, single=True)
            entry = (identity(meta), sha256_file(public))
        alias_id = None
        if exists(alias):
            meta = alias.lstat()
            if (not stat.S_ISLNK(meta.st_mode) or meta.st_uid != os.getuid()
                    or os.readlink(alias) != "codex-ext"):
                raise SupervisionError("unverified cdx public entry")
            alias_id = identity(meta)
        return entry, alias_id

    def _publish_ext_entry(self, final, verify, observation):
        verify()
        public = self.prefix / "bin/codex-ext"
        temp = public.with_name(f".codex-ext.tmp.{os.getpid()}.{time.time_ns()}")
        with temp.open("xb") as out, (final / self.binary_name).open("rb") as src:
            shutil.copyfileobj(src, out)
            os.fchmod(out.fileno(), 0o755)
            out.flush()
            os.fsync(out.fileno())
        verify()
        if self._ext_entry_observation() != observation:
            raise SupervisionError("codex-ext public entry changed before publication")
        os.replace(temp, public)
        fsync_dir(public.parent)
        if sha256_file(public) != sha256_file(final / self.binary_name):
            raise SupervisionError("codex-ext public entry readback mismatch")
        alias = public.with_name("cdx")
        if not exists(alias):
            os.symlink("codex-ext", alias)
            fsync_dir(alias.parent)
        if not alias.is_symlink() or os.readlink(alias) != "codex-ext":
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

    def _write_active_marker(
        self,
        *,
        running: dict,
        selected: dict,
        runner_selected: dict | None,
    ) -> None:
        payload = {
            "component": self.component,
            "component_version": selected.get("version"),
            "component_sha256": selected.get("binary_sha256"),
            "runner_component": self.runner_component,
            "runner_version": runner_selected.get("version") if runner_selected else None,
            "runner_exe": runner_selected.get("binary_path") if runner_selected else None,
            "pid": running.get("pid"),
            "start_ticks": running.get("start_ticks"),
            "recorded_at_ns": time.time_ns(),
        }
        atomic_write_private(
            self.active_marker_path,
            json.dumps(payload, indent=2, sort_keys=True) + "\n",
            mode=0o600,
        )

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

    def _companions(self) -> list["ServiceSupervisor"]:
        return [
            ServiceSupervisor(
                component=self.component,
                binary_name=self.binary_name,
                service_name=cname,
                home=self.home,
                prefix=self.prefix,
                sv_bin=self.sv_bin,
                proc_reader=self._proc_reader,
            )
            for cname in self.companion_services
        ]

    def _child_exes_for(self, running: dict) -> list[str]:
        pid = running.get("pid")
        ticks = running.get("start_ticks")
        if not isinstance(pid, int) or not isinstance(ticks, int):
            return []
        if self._proc_reader is not None:
            return list(running.get("child_exes", []))
        return proc_child_exes(pid, ticks)

    def _runner_matches_selected_component(
        self,
        *,
        running: dict,
        selected: dict,
        child_exes: list[str] | None = None,
    ) -> tuple[bool, str | None]:
        """Confirm that the runner's live MCP child uses the selected image."""
        exes = child_exes if child_exes is not None else self._child_exes_for(running)
        if "" in exes:
            return False, None
        components = [(exe, ver) for exe in exes if (ver := self._version_from_exe(exe)) is not None]
        versions = {ver for _, ver in components}
        version = next(iter(versions)) if len(versions) == 1 else None
        return (
            bool(selected.get("valid")) and len(components) == 1
            and components[0][0] == selected.get("binary_path")
        ), version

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
        component = ("providers/chatgpt" if mode == "provider" else
                     "mcp/" + short if mode == "worker" else "transport/tunnel-client")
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
            self._check_group(registry)
            if any(name not in registry for name in self.companion_services):
                raise SupervisionError("required companion registration absent")
            selections = self._readback_selections()
            members = {name: self._readback_member(name, reg, selections)
                       for name, reg in sorted(registry.items())}
            verify()
            return registry, selections, members

        before = snapshot()
        registry, selections, members = before
        primary = members.get(self.service_name)
        selected = self._readback_image(selections, self.component)
        runner_selected = self._readback_image(selections, self.runner_component) if self.has_runner else None
        primary_role = bool(primary and (
            (primary["mode"] == "legacy" and primary["child_selected"] is not None
             and self.has_runner and primary["child_selected"] == selected)
            or (not self.has_runner and primary["component"] == self.component)))
        complete = bool(primary_role and selected["valid"] and all(m["matched"] for m in members.values()))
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
        elif primary["state"] == "stopped" and all(m["state"] == "stopped" for m in members.values()):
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
               "group": list(after[2].values())}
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
            out["deferred_reason"] = "complete contemporaneous group identity not verified"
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
        self._intent_free()
        self._pair()
        self._check_related_pairs()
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
        if self.service_name.endswith("-tunnel"):
            if self.has_runner != (mode == "legacy") and self.component != "transport/tunnel-client":
                raise SupervisionError("legacy runner plan differs from enrollment")
            if mode == "legacy" and not self.has_runner:
                raise SupervisionError("legacy enrollment requires explicit runner/component plan")
            if mode == "uds" and self.service_name.removesuffix("-tunnel") + "-mcp" not in registry:
                raise SupervisionError("required direct MCP companion absent")
        selected = self.selected_generation()
        if selected_version is not None and selected["version"] != selected_version:
            raise SupervisionError("selected generation changed before enrollment")
        if not selected["valid"]:
            raise SupervisionError(
                f"cannot enroll '{self.service_name}': no valid selected generation under {self.current_link}"
            )
        if self.has_runner:
            runner_selected = self.selected_runner_generation()
            if runner_selected is None or not runner_selected["valid"]:
                raise SupervisionError(
                    f"cannot enroll '{self.service_name}': no valid runner generation under {self.runner_current_link}"
                )
            assert self.runner_current_link is not None
            assert self.runner_binary is not None
            stable_bin = self.runner_current_link / self.runner_binary
        else:
            stable_bin = self.current_link / self.binary_name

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
        if self.service_name in registry:
            if ((self.service_dir / "run").read_text() != run_script
                    or (self.service_dir / "log/run").read_text() != log_script):
                raise SupervisionError("existing enrollment differs; refusing rewrite")
            verify()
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
        verify()
        if self._registry() != registry:
            raise SupervisionError("registration changed during enrollment")
        if self._registration_plan(self.service_name, exec_args, extra_env or {}) != (mode, config_digest):
            raise SupervisionError("enrollment config changed")
        rename_noreplace(stage, self.service_dir)
        fsync_dir(parent)
        if ((self.service_dir / "run").read_text() != run_script
                or (self.service_dir / "log/run").read_text() != log_script):
            raise SupervisionError("enrollment readback mismatch")
        published = self._registry()
        self._check_group(published)
        if published[self.service_name][5:] != (mode, config_digest):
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

    def _wait_past_finish(self, timeout: float) -> dict:
        deadline = time.monotonic() + timeout
        while True:
            observation = self._inspect_running()
            if observation.get("state") != "finish" or time.monotonic() >= deadline:
                return observation
            time.sleep(0.05)

    def _stop_service(self, *, timeout: float, force: bool = False) -> None:
        before = self._inspect_running()
        children = []
        if self.has_runner and self._proc_reader is None and before.get("state") == "running":
            children = proc_children(before["pid"], before["start_ticks"])
            if children is None:
                raise SupervisionError(f"cannot inspect children of '{self.service_name}'")
        def wait_stopped() -> bool:
            deadline = time.monotonic() + timeout
            while True:
                if self._inspect_running().get("state") == "stopped" and not any(
                    proc_start_ticks(pid) == ticks for pid, ticks, _ in children
                ):
                    return True
                if time.monotonic() >= deadline:
                    return False
                time.sleep(0.05)

        self._run_sv("down", timeout)
        if wait_stopped():
            return
        if force and self._inspect_running().get("state") == "running":
            self._run_sv("kill", timeout)
            if wait_stopped():
                return
        raise SupervisionError(f"cannot confirm '{self.service_name}' and its children stopped")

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

    def _run_sv(self, action: str, timeout: float) -> None:
        try:
            result = subprocess.run(
                [self.sv_bin, action, str(self.service_dir)],
                capture_output=True, text=True, timeout=timeout,
            )
        except (subprocess.TimeoutExpired, OSError) as err:
            raise SupervisionError(f"sv {action} failed for '{self.service_name}': {err}") from err
        if result.returncode != 0:
            reason = (result.stderr or result.stdout).strip()[:200]
            raise SupervisionError(f"sv {action} failed ({result.returncode}): {reason}")

    def _restart_and_verify(
        self,
        *,
        expected_bin: str,
        old_pid: int | None,
        old_ticks: int | None,
        readiness_cmd: list[str] | None,
        timeout: float,
        sv_action: str = "restart",
        require_health_url: bool = False,
    ) -> dict:
        old_health = self._health_file_stamp() if self.has_runner else None
        self._run_sv(sv_action, timeout)
        deadline = time.monotonic() + timeout
        selected_component = self.selected_generation() if self.has_runner else None
        while time.monotonic() < deadline:
            cur = self._inspect_running()
            changed = (
                cur.get("pid") is not None
                and (cur.get("pid") != old_pid or cur.get("start_ticks") != old_ticks)
            )
            if cur.get("state") == "running" and changed and cur.get("start_ticks") and cur.get("exe") == expected_bin:
                if selected_component is not None and not self._runner_matches_selected_component(
                    running=cur, selected=selected_component
                )[0]:
                    time.sleep(0.1)
                    continue
                remaining = deadline - time.monotonic()
                if self.has_runner and not self._tunnel_ready(
                    old_health, max(0.05, min(1.0, remaining)), required=require_health_url
                ):
                    time.sleep(0.1)
                    continue
                remaining = max(0.2, min(5.0, deadline - time.monotonic()))
                if readiness_cmd is None or command_failure(readiness_cmd, "readiness command", timeout=remaining) is None:
                    try:
                        current = self._inspect_running()
                        if (all(cur[key] == current[key] for key in ("state", "pid", "start_ticks", "exe"))
                                and (selected_component is None or self._runner_matches_selected_component(
                                    running=current, selected=selected_component,
                                )[0])):
                            return cur
                    except (subprocess.TimeoutExpired, OSError):
                        pass
            time.sleep(0.1)
        raise SupervisionError(
            f"timed out waiting for '{self.service_name}' to run verified image {expected_bin}"
        )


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

    p_act = sub.add_parser("activate", help="select generation and safely rebind enrolled service")
    p_act.add_argument("version")
    p_act.add_argument("--require-provider-reader-guard", action="store_true",
                       help="require the Provider binding-transition contract")
    p_rb = sub.add_parser("rollback", help="read-only ordinary rollback fence")
    p_offline = sub.add_parser("select-offline", help="select only in a physically offline domain")
    p_offline.add_argument("version", nargs="?")
    p_offline.add_argument("--previous", action="store_true")
    p_admit = sub.add_parser("admit-install", help="finalize authenticated installer component admission")
    p_admit.add_argument("source", type=Path)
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
