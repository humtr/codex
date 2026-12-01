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
import ipaddress
import json
import os
from pathlib import Path
import platform
import re
import shlex
import signal
import stat
import subprocess
import sys
import time
import uuid

NAME_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
VER_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$")
PROVIDER_ACTIVATION_PROTOCOL = 3
MCP_RETIREMENT_PROTOCOL = 1
PROVIDER_INITIAL_DOWN = "provider-initial-enrollment-v2\n"

# Match install.sh component_specs: installation directories are not release tags.
RELEASE_COMPONENTS = {
    "providers/chatgpt": "chatgpt-provider",
    "transport/tunnel-client": "tunnel-client",
    "mcp/termux-shell": "termux-shell-mcp",
    "mcp/termux-codex": "termux-codex-mcp",
    "mcp/termux-chatgpt": "termux-chatgpt-mcp",
    "mcp/termux-orch": "termux-orch",
}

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
        "--busy-check-cmd",
        "--allow-provider-state-upgrade",
        "--provider-rollback-generation",
        "--provider-producer-route",
        "--start-provider",
        "--retire-idle-mcp",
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


def _proc_record(pid: int) -> tuple[str, int, int] | None:
    """Read one incarnation; an unreadable live process is not an exited one."""
    try:
        raw = Path(f"/proc/{pid}/stat").read_text()
    except (FileNotFoundError, ProcessLookupError):
        return None
    except OSError as error:
        raise SupervisionError(f"cannot inspect process {pid}: {error}") from error
    parts = raw.rsplit(") ", 1)
    if len(parts) != 2:
        raise SupervisionError(f"invalid process status for {pid}")
    fields = parts[1].split()
    try:
        return fields[0], int(fields[1]), int(fields[19])
    except (ValueError, IndexError) as error:
        raise SupervisionError(f"invalid process status for {pid}") from error


def proc_start_ticks(pid: int) -> int | None:
    try:
        record = _proc_record(pid)
    except SupervisionError:
        return None
    return record[2] if record is not None and record[0] not in ("Z", "X") else None


def proc_exe_path(pid: int) -> str | None:
    try:
        return os.readlink(f"/proc/{pid}/exe")
    except OSError:
        return None


def proc_children(pid: int, start_ticks: int, *, strict: bool = False) -> list[tuple[int, int, str]] | None:
    children: list[tuple[int, int, str]] = []
    try:
        entries = list(Path("/proc").iterdir())
    except OSError as error:
        if strict:
            raise SupervisionError(f"cannot inspect process children: {error}") from error
        return None
    for entry in entries:
        if not entry.name.isdigit():
            continue
        try:
            child_pid = int(entry.name)
            record = _proc_record(child_pid)
            if record is not None and record[1] == pid and record[0] not in ("Z", "X"):
                try:
                    exe = os.readlink(entry / "exe")
                except OSError:
                    exe = ""
                child_ticks = record[2]
                if proc_start_ticks(child_pid) == child_ticks:
                    children.append((child_pid, child_ticks, exe))
        except (SupervisionError, ValueError) as error:
            if strict:
                raise SupervisionError(f"cannot inspect process children: {error}") from error
            continue
    return children if proc_start_ticks(pid) == start_ticks else None


def proc_child_exes(pid: int, start_ticks: int) -> list[str]:
    return [exe for _, _, exe in proc_children(pid, start_ticks) or ()]


def _pidfd_open(pid: int) -> int:
    """Use the named Linux interface, including Termux's libc-only binding."""
    if hasattr(os, "pidfd_open"):
        return os.pidfd_open(pid, 0)
    libc = ctypes.CDLL(None, use_errno=True)
    try:
        operation = libc.pidfd_open
    except AttributeError as error:
        raise SupervisionError("idle MCP retirement requires pidfd_open") from error
    operation.argtypes = (ctypes.c_int, ctypes.c_uint)
    operation.restype = ctypes.c_int
    fd = operation(pid, 0)
    if fd < 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    return fd


def _pidfd_signal(fd: int, number: int) -> None:
    if hasattr(signal, "pidfd_send_signal"):
        signal.pidfd_send_signal(fd, number, None, 0)
        return
    libc = ctypes.CDLL(None, use_errno=True)
    try:
        operation = libc.pidfd_send_signal
    except AttributeError as error:
        raise SupervisionError("idle MCP retirement requires pidfd_send_signal") from error
    operation.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_void_p, ctypes.c_uint)
    operation.restype = ctypes.c_int
    if operation(fd, number, None, 0) < 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


@contextmanager
def _process_handle(pid: int, ticks: int, exe: str, digest: str):
    fd = _pidfd_open(pid)
    try:
        if (proc_start_ticks(pid) != ticks or proc_exe_path(pid) != exe
                or sha256_file(Path(f"/proc/{pid}/exe")) != digest):
            raise SupervisionError(f"process {pid} changed before idle retirement")
        _pidfd_signal(fd, 0)  # Prove the signal capability before any STOP.
        yield fd
    finally:
        os.close(fd)


def _all_tasks_stopped(pid: int, ticks: int) -> bool:
    if proc_start_ticks(pid) != ticks:
        raise SupervisionError(f"process {pid} changed while stopping")
    directory = Path(f"/proc/{pid}/task")
    tasks = sorted(item.name for item in directory.iterdir())
    for tid in tasks:
        record = _proc_record(int(tid))
        if record is None or record[0] != "T":
            return False
    return bool(tasks) and tasks == sorted(item.name for item in directory.iterdir())


@contextmanager
def _retirement_interrupts(enabled: bool):
    """Let the same activation owner finish cleanup after a normal interrupt."""
    if not enabled:
        yield
        return
    interrupted = False
    previous = {}

    def interrupt(number, _frame):
        nonlocal interrupted
        if not interrupted:
            interrupted = True
            raise SupervisionError(f"activation interrupted by signal {number}")

    try:
        for number in (signal.SIGTERM, signal.SIGINT):
            previous[number] = signal.signal(number, interrupt)
        yield
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)


def _observe_owned_processes(known: set[tuple[int, int]]) -> set[tuple[int, int]]:
    """Retain observed descendants after reparenting; never follow a reused PID.

    This is an observation, not a kernel fork fence. A service's own cleanup
    authority must still cover children that fork and reparent between scans.
    """
    def live(pid, ticks):
        record = _proc_record(pid)
        return (record is not None and record[0] not in ("Z", "X")
                and record[2] == ticks)

    owned = {pid: ticks for pid, ticks in known if live(pid, ticks)}
    if not owned:
        return set()
    try:
        entries = list(Path("/proc").iterdir())
    except OSError as error:
        raise SupervisionError(f"cannot inspect service descendants: {error}") from error
    records = {}
    for entry in entries:
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            record = _proc_record(pid)
        except SupervisionError:
            if pid in owned:
                raise
            continue
        if record is not None and record[0] not in ("Z", "X"):
            records[pid] = record
    pending = True
    while pending:
        pending = False
        for pid, (_, parent, ticks) in records.items():
            if pid in owned or parent not in owned:
                continue
            # Both sides of the observed edge must still have the captured
            # identities. A new child of a reused parent PID is unrelated.
            child = _proc_record(pid)
            if (child is not None and child[0] not in ("Z", "X")
                    and child[1:] == (parent, ticks) and live(parent, owned[parent])):
                owned[pid] = ticks
                # Preserve newly proved ownership even if a later process
                # observation fails and this stop attempt must be retried.
                known.add((pid, ticks))
                pending = True
    return {(pid, ticks) for pid, ticks in owned.items() if live(pid, ticks)}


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
        # The same stop/recovery owner retains its observed cleanup obligation
        # after a timeout, even when runit already reports the parent down.
        self._stopping_processes: set[tuple[int, int]] = set()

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
        generation_dir = generations_dir / version if version is not None else None
        bin_path = generation_dir / binary_name if generation_dir is not None else None
        info = {
            "version": version, "previous_version": previous,
            "binary_path": str(bin_path) if bin_path is not None else None,
            "binary_sha256": None, "valid": False,
            "release_sequence": None, "release_commit": None,
        }
        release_component = RELEASE_COMPONENTS.get(component, binary_name)
        if (bin_path is None or binary_name != release_component or generations_dir.is_symlink()
                or generation_dir.is_symlink() or not regular_file(bin_path)
                or not os.access(bin_path, os.X_OK)):
            return info
        # Release signatures cover archive digests; older/direct manifests may
        # instead cover the binary itself. install.sh admits the signed archive
        # before extraction and keeps its release manifest, not the archive.
        signed_dir = generation_dir / "signed"
        sums_path = signed_dir / "SHA256SUMS"
        sig_path = signed_dir / "SHA256SUMS.sig"
        key_path = signed_dir / "release-public-key.pem"
        try:
            if (generation_dir.is_symlink() or signed_dir.is_symlink() or
                    not regular_file(sums_path) or not regular_file(sig_path) or
                    sig_path.stat().st_size != 64):
                raise ValueError("missing or invalid release signature")
            trusted_key = self.home / ".local/lib/codex/wrapper/release-public-key.pem"
            if not regular_file(trusted_key):
                raise ValueError("missing installed trusted key")
            # Retired verifiers are retained by the installer before rotation.
            # A generation's own key is never a trust root. Legacy generations
            # without a key copy may verify against any installed verifier.
            retired_dir = trusted_key.parent / "retired-keys"
            candidates = [trusted_key]
            if retired_dir.is_dir() and not retired_dir.is_symlink():
                candidates.extend(
                    key for key in sorted(retired_dir.glob("*.pem"))
                    if re.fullmatch(r"[0-9a-f]{64}", key.stem)
                    and regular_file(key)
                    and sha256_file(key) == key.stem
                )
            if key_path.exists() or key_path.is_symlink():
                if not regular_file(key_path):
                    raise ValueError("invalid generation public key")
                supplied_key = key_path.read_bytes()
                candidates = [key for key in candidates if key.read_bytes() == supplied_key]
            for key in candidates:
                verified = subprocess.run(
                    ["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", str(key),
                     "-rawin", "-in", str(sums_path), "-sigfile", str(sig_path)],
                    capture_output=True, timeout=10,
                )
                if verified.returncode == 0:
                    break
            else:
                raise ValueError("generation signature verification failed")

            entry = f"bin/{binary_name}"
            release_checksums = read_checksums(sums_path)
            expected = release_checksums.get(entry)
            headers = sums_path.read_text(encoding="ascii").splitlines()[:4]
            if expected is None or (headers and headers[0].startswith("# format=")):
                if (len(headers) != 4 or headers[:2] != [
                        "# format=codex-release-sums-v1", f"# component={release_component}"] or
                        not re.fullmatch(r"# sequence=[1-9][0-9]{0,9}", headers[2]) or
                        int(headers[2].removeprefix("# sequence=")) > 2147483647 or
                        not re.fullmatch(r"# commit=[0-9a-f]{40}", headers[3])):
                    raise ValueError("invalid release manifest headers")
                info["release_sequence"] = int(headers[2].removeprefix("# sequence="))
                info["release_commit"] = headers[3].removeprefix("# commit=")
            if expected is None:
                archive = f"{release_component}-aarch64-linux-android.tar.gz"
                archive_digest = release_checksums.get(archive)
                if archive_digest is None:
                    raise ValueError("missing signed archive checksum")
                # The archive sidecar is optional in install.sh; if retained,
                # it must agree with the authenticated release manifest.
                sidecar = signed_dir / f"{archive}.sha256"
                if sidecar.exists() or sidecar.is_symlink():
                    if read_checksums(sidecar).get(archive) != archive_digest:
                        raise ValueError("archive checksum sidecar mismatch")
                # This is a local integrity check of the installer-admitted
                # extraction, not a new cryptographic verification of its origin.
                expected = read_checksums(generation_dir / "SHA256SUMS").get(entry)
                packaged_bin = generation_dir / entry
                if (expected is None or packaged_bin.parent.is_symlink() or
                        not regular_file(packaged_bin) or
                        sha256_file(packaged_bin) != expected):
                    raise ValueError("extracted bundle checksum mismatch")
            actual = sha256_file(bin_path)
            if actual != expected:
                raise ValueError("binary checksum mismatch")
        except (OSError, UnicodeError, ValueError, subprocess.TimeoutExpired):
            return info
        info.update(binary_path=str(bin_path.resolve()), binary_sha256=actual, valid=True)
        return info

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
        retirement: dict | None = None,
    ) -> None:
        pending = self._read_retirement()
        if pending is not None:
            if pending != retirement or pending["stage"] != "retired":
                raise SupervisionError("cannot replace an unresolved MCP retirement")
            if (self._image_ref(selected) != pending["target"]
                    or self._image_ref(runner_selected) != pending["runner_selection"]):
                raise SupervisionError("cannot commit a different activation image")
            if (self._retirement_alive(pending, pending["owner"])
                    or self._retirement_alive(pending, pending["leaf"])):
                raise SupervisionError("cannot commit while old owned processes remain")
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
        try:
            self._write_activation_marker(payload)
        except OSError:
            if self._read_activation_marker() != payload:
                raise
            fsync_dir(self.state_dir)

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
        except subprocess.TimeoutExpired:
            return dict(info, state="error", raw="sv status timed out")
        line = (res.stdout or res.stderr).strip()
        # The logger has its own PID even when the service has stopped.
        match = re.match(r"^(run|finish):\s+.*?\(pid\s+(\d+)\)", line.split("; ", 1)[0])
        if not match:
            return dict(info, state="stopped" if line.startswith("down:") else "error", raw=line)
        state, pid = match[1], int(match[2])
        return dict(info, state="running" if state == "run" else state, pid=pid,
                    exe=proc_exe_path(pid), start_ticks=proc_start_ticks(pid), raw=line)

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
        norm_readiness = normalize_command(readiness_cmd)
        return self._status(self.selected_generation(), norm_readiness)

    def _status(self, selected: dict, norm_readiness: list[str] | None) -> dict:
        runner_selected = self.selected_runner_generation()
        running = self._inspect_running()
        running_deleted = bool(running.get("exe") and str(running["exe"]).endswith(" (deleted)"))

        if self.has_runner:
            assert self.runner_generations_dir is not None
            assert self.runner_binary is not None
            running_runner_ver = self._version_from_exe(
                running.get("exe"),
                self.runner_generations_dir,
                self.runner_binary,
            )
            child_exes = self._child_exes_for(running)
            if any(
                exe.endswith(" (deleted)") and self._version_from_exe(exe) is not None
                for exe in child_exes
            ):
                running_deleted = True
            runner_comp_matches, running_ver = self._runner_matches_selected_component(
                running=running,
                selected=selected,
                child_exes=child_exes,
            )
        else:
            running_runner_ver = None
            running_ver = self._version_from_exe(running.get("exe"))
            runner_comp_matches = True

        readiness_error = None
        if norm_readiness and running.get("state") == "running":
            readiness_error = command_failure(norm_readiness, "readiness command")
        readiness_ok = readiness_error is None
        if readiness_error is not None:
            readiness_error = readiness_error[:200]

        expected_exe = (
            runner_selected["binary_path"]
            if self.has_runner and runner_selected is not None
            else selected["binary_path"]
        )
        all_selected_valid = selected["valid"] and (
            not self.has_runner or (runner_selected is not None and runner_selected["valid"])
        )

        if not running.get("enrolled"):
            activation_state = "not_enrolled"
        elif not all_selected_valid:
            activation_state = "error"
        elif running.get("state") != "running":
            activation_state = "stopped" if running.get("state") == "stopped" else "error"
        elif not readiness_ok:
            activation_state = "error"
        elif running_deleted or running.get("exe") != expected_exe or not runner_comp_matches:
            activation_state = "pending_activation"
        else:
            activation_state = "active"
        if activation_state == "active" and self.component == "providers/chatgpt":
            try:
                probe = self._provider_probe(selected)
                if probe is not None and self._provider_health(probe).get("activation_committed") is not True:
                    activation_state = "pending_activation"
                    readiness_error = "Provider activation receipt uncommitted"
            except SupervisionError as err:
                activation_state = "error"
                readiness_error = str(err)
                readiness_ok = False

        provider_transition = None
        if self.component == "providers/chatgpt":
            try:
                marker = self._provider_read_marker()
                if marker and marker.get("phase") == "pending":
                    provider_transition = {key: marker.get(key) for key in (
                        "activation_id", "phase", "stage", "target", "rollback")}
                    activation_state = "pending_activation"
            except (SupervisionError, OSError) as err:
                activation_state = "error"
                readiness_error = str(err)
                readiness_ok = False
        out = {
            "component": self.component,
            "service": self.service_name,
            "selected_generation": selected,
            "running_generation": {
                "version": running_ver,
                "state": running.get("state"),
                "pid": running.get("pid"),
                "start_ticks": running.get("start_ticks"),
                "exe": running.get("exe"),
                "deleted_image": running_deleted,
                "readiness_ok": readiness_ok,
                "readiness_error": readiness_error,
            },
            "activation_state": activation_state,
        }
        if provider_transition is not None:
            out["provider_transition"] = provider_transition
        if self.has_runner:
            try:
                retirement = self._read_retirement()
                if retirement is not None:
                    out["activation_state"] = "pending_activation"
                    out["retirement"] = {key: retirement[key] for key in ("id", "stage", "target", "prior")}
            except (OSError, ValueError, SupervisionError) as error:
                out["activation_state"] = "error"
                out["running_generation"]["readiness_error"] = str(error)
            out["runner_component"] = self.runner_component
            out["selected_runner_generation"] = runner_selected
            out["running_generation"]["runner_version"] = running_runner_ver
        if self.companion_services:
            # All companions share this component selection, not its process state.
            comp_statuses = [c._status(selected.copy(), None) for c in self._companions()]
            out["companions"] = comp_statuses
            if out["activation_state"] == "active":
                out["activation_state"] = next(
                    (c["activation_state"] for c in comp_statuses
                     if c["activation_state"] in ("pending_activation", "stopped", "error")),
                    activation_state,
                )
        return out

    def enroll(self, *, exec_args: list[str], extra_env: dict[str, str] | None = None) -> dict:
        if self.component == "providers/chatgpt":
            with self._activation_lock():
                if self.has_runner or self.companion_services or self.service_name != "chatgpt-provider":
                    raise SupervisionError("Provider requires its single canonical service owner")
                if not exec_args or exec_args[0] != "serve":
                    raise SupervisionError("Provider enrollment requires its serve command")
                if self.is_enrolled():
                    raise SupervisionError("Provider already enrolled; preserve its existing serve configuration")
                env = dict(extra_env or {})
                for key, value in (("HOME", str(self.home)), ("PREFIX", str(self.prefix))):
                    if key in env and env[key] != value:
                        raise SupervisionError("Provider enrollment identity mismatch")
                    env[key] = value
                return self._enroll(exec_args=exec_args, extra_env=env, initially_down=True)
        return self._enroll(exec_args=exec_args, extra_env=extra_env)

    def _mcp_enrollment_args(self, exec_args, extra_env):
        args = list(exec_args)
        if not (self.component in RELEASE_COMPONENTS and self.component.startswith("mcp/")
                and self.runner_component == "transport/tunnel-client"
                and self.runner_binary == "tunnel-client"):
            return args
        flag = "--admin-ui.codex-enabled"
        disabled = {"false", "False", "FALSE", "f", "F", "0"}
        # These services own only their MCP child. A separate explicit Codex
        # bridge belongs to another transport owner, never this service tree.
        if not args or args[0] != "run" or "--" in args:
            raise SupervisionError("MCP tunnel enrollment requires an unambiguous run command")
        for arg in args[1:]:
            if arg == flag or (arg.startswith(flag + "=") and arg.split("=", 1)[1] not in disabled):
                raise SupervisionError("MCP tunnel enrollment conflicts with an enabled Codex bridge")
        env_value = (extra_env or {}).get("ADMIN_UI_CODEX_ENABLED", os.environ.get("ADMIN_UI_CODEX_ENABLED", ""))
        if env_value and env_value not in disabled:
            raise SupervisionError("MCP tunnel enrollment conflicts with ADMIN_UI_CODEX_ENABLED")
        # CLI precedence is owned by tunnel-client's config loader. Do not add
        # a second YAML parser here or mutate an existing user profile.
        return ["run", flag + "=false", *(
            arg for arg in args[1:] if not arg.startswith(flag + "="))]

    def _enroll(self, *, exec_args, extra_env=None, initially_down=False) -> dict:
        exec_args = self._mcp_enrollment_args(exec_args, extra_env)
        selected = self.selected_generation()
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

        ensure_private_dir(self.service_dir)
        if initially_down:
            down = self.service_dir / "down"
            if down.exists() or down.is_symlink():
                if not (regular_file(down) and down.stat().st_size == len(PROVIDER_INITIAL_DOWN)
                        and down.read_text() == PROVIDER_INITIAL_DOWN):
                    raise SupervisionError("existing Provider down marker requires explicit reconciliation")
            else:
                atomic_write_private(down, PROVIDER_INITIAL_DOWN)
        log_dir = self.service_dir / "log"
        ensure_private_dir(log_dir)
        log_out = self.state_dir / "log"
        ensure_private_dir(log_out)

        env_lines = []
        effective_env = dict(extra_env or {})
        if self.component == "mcp/termux-orch":
            effective_env.setdefault("ORCH_STATE_DIR", str(
                self.home / ".local/state/codex/orchestration"))
        for k, v in sorted(effective_env.items()):
            if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", k):
                raise SupervisionError(f"invalid env key: {k!r}")
            env_lines.append(f"export {k}={shlex.quote(v)}")
        exec_line = "exec " + shlex.join([str(stable_bin), *exec_args])
        run_script = "\n".join(["#!/bin/sh", "set -eu", "exec 2>&1", *env_lines, exec_line, ""])
        log_script = f"#!/bin/sh\nexec svlogd -tt {shlex.quote(str(log_out))}\n"

        atomic_write_private(self.service_dir / "run", run_script, mode=0o700)
        atomic_write_private(log_dir / "run", log_script, mode=0o700)
        return {"enrolled": True, "service_dir": str(self.service_dir), "stable_bin": str(stable_bin)}

    @contextmanager
    def _activation_lock(self):
        ensure_private_dir(self.comp_root)
        path = self.comp_root / ".activation.lock"
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_NOFOLLOW, 0o600)
        try:
            meta = os.fstat(fd)
            if not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
                raise SupervisionError("unsafe component activation lock")
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError as err:
                raise SupervisionError(f"another activation is running for '{self.component}'") from err
            yield fd
        finally:
            os.close(fd)

    def _provider_command(self, generation: dict, operation: str, extra=()):
        """Use the enrollment owner's exact serve contract for offline commands."""
        if not generation.get("valid"):
            raise SupervisionError("Provider compatibility check requires a verified generation")
        env = dict(os.environ, HOME=str(self.home), PREFIX=str(self.prefix))
        args = []
        cwd = self.home
        if self.is_enrolled():
            # Only the enrollment owner's generated run contract is admissible.
            # Do not execute arbitrary run-script shell code to discover settings.
            lines = (self.service_dir / "run").read_text().splitlines()
            if lines[:3] != ["#!/bin/sh", "set -eu", "exec 2>&1"] or len(lines) < 4:
                raise SupervisionError("cannot establish Provider serve configuration")
            for line in lines[3:-1]:
                parts = shlex.split(line)
                if len(parts) != 2 or parts[0] != "export" or "=" not in parts[1]:
                    raise SupervisionError("unsupported Provider run environment")
                name, value = parts[1].split("=", 1)
                if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name):
                    raise SupervisionError("invalid Provider run environment")
                env[name] = value
            command = shlex.split(lines[-1])
            if command[:3] != ["exec", str(self.current_link / self.binary_name), "serve"]:
                raise SupervisionError("cannot establish exact Provider serve command")
            if env["HOME"] != str(self.home) or env["PREFIX"] != str(self.prefix):
                raise SupervisionError("Provider run identity differs from supervisor")
            args = command[3:]
            cwd = self.service_dir
        return [generation["binary_path"], operation, *extra, *args], env, cwd

    @staticmethod
    def _provider_validate_probe(data):
        try:
            if not isinstance(data, dict):
                raise ValueError("not an object")
            if (data.get("activation_fence_version") != PROVIDER_ACTIVATION_PROTOCOL
                    or type(data.get("writer_schema")) is not int or data["writer_schema"] < 1
                    or type(data.get("disk_schema")) is not int or data["disk_schema"] < 0
                    or type(data.get("native_pending")) is not int or data["native_pending"] < 0
                    or not re.fullmatch(r"[0-9a-f]{64}", data.get("state_identity") or "")
                    or (data["disk_schema"] == 0) != (data.get("state_digest") is None)
                    or (data["disk_schema"] != 0
                        and not re.fullmatch(r"[0-9a-f]{64}", data.get("state_digest") or ""))
                    or "profile_lock" not in data
                    or (data["profile_lock"] is not None and not (
                        isinstance(data["profile_lock"], list) and len(data["profile_lock"]) == 2
                        and all(type(part) is int and part > 0 for part in data["profile_lock"])))):
                raise ValueError("invalid compatibility receipt")
            host, port = data["bind"].rsplit(":", 1)
            if not ipaddress.ip_address(host.strip("[]")).is_loopback or not 0 < int(port) <= 65535:
                raise ValueError("invalid Provider bind")
        except (KeyError, TypeError, AttributeError, ValueError) as err:
            raise SupervisionError("invalid Provider compatibility receipt") from err
        return data

    def _provider_probe(self, generation: dict) -> dict | None:
        """Ask the verified image's own state decoder, never parse its ledger here."""
        command, env, cwd = self._provider_command(generation, "activation-check")
        try:
            result = subprocess.run(command, env=env, cwd=cwd, capture_output=True, text=True, timeout=10)
        except (OSError, subprocess.TimeoutExpired) as err:
            raise SupervisionError("Provider compatibility check unavailable") from err
        if result.returncode == 2 and "unknown subcommand 'activation-check'" in result.stderr:
            return None
        if result.returncode != 0 or len(result.stdout) > 8192:
            raise SupervisionError("Provider rejected current persistent state or compatibility check failed")
        try:
            return self._provider_validate_probe(json.loads(result.stdout))
        except (ValueError, UnicodeError) as err:
            raise SupervisionError("invalid Provider compatibility receipt") from err

    def _provider_cutoff(self, generation, tx, mode, activation_fd):
        """Only the persistent owner may inspect or change a cohort boundary."""
        if activation_fd is None or tx["snapshot"] is None:
            raise SupervisionError("Provider cutoff requires the original activation lock and snapshot")
        cutover = tx["cutover"]
        expected = tx["snapshot"]["state_digest"]
        command, env, cwd = self._provider_command(generation, "activation-cutoff", (
            "--mode", mode, "--activation-fd", str(activation_fd),
            "--activation-id", tx["activation_id"], "--producer-route", cutover["producer_route"],
            "--expected-state-digest", expected,
        ))
        try:
            result = subprocess.run(command, env=env, cwd=cwd, capture_output=True, text=True,
                                    timeout=15, pass_fds=(activation_fd,))
        except (OSError, subprocess.TimeoutExpired) as err:
            raise SupervisionError("Provider cutoff outcome unavailable; retain original transaction") from err
        if result.returncode != 0 or len(result.stdout) > 8192:
            raise SupervisionError("Provider cutoff owner rejected the transaction or exact metadata delta")
        try:
            data = json.loads(result.stdout)
            if not isinstance(data, dict) or set(data) != {
                    "activation_fence_version", "activation_id", "producer_route", "expected_state_digest",
                    "state", "cutoff_digest", "prior_thread_count", "metadata_only", "probe"}:
                raise ValueError("invalid cutoff receipt shape")
            probe = self._provider_validate_probe(data["probe"])
            if (data["activation_fence_version"] != PROVIDER_ACTIVATION_PROTOCOL
                    or data["activation_id"] != tx["activation_id"]
                    or data["producer_route"] != cutover["producer_route"]
                    or data["expected_state_digest"] != expected
                    or type(data["metadata_only"]) is not bool
                    or type(data["prior_thread_count"]) is not int
                    or not 0 <= data["prior_thread_count"] <= 65536
                    or any(probe[key] != tx["snapshot"][key] for key in (
                        "activation_fence_version", "writer_schema", "state_identity", "bind"))
                    or probe["profile_lock"] != cutover["profile_lock"]):
                raise ValueError("cutoff receipt identity differs")
            if data["state"] == "legacy":
                if (not data["metadata_only"] or data["cutoff_digest"] is not None
                        or data["prior_thread_count"] != 0
                        or not self._provider_same_state(tx["snapshot"], probe)):
                    raise ValueError("legacy metadata restoration is unconfirmed")
            elif data["state"] == "prepared":
                if (not re.fullmatch(r"[0-9a-f]{64}", data["cutoff_digest"] or "")
                        or probe["disk_schema"] <= 3
                        or (data["metadata_only"] and probe["native_pending"] != 0)
                        or (cutover["cutoff_digest"] is not None
                            and data["cutoff_digest"] != cutover["cutoff_digest"])):
                    raise ValueError("cutoff boundary differs")
            else:
                raise ValueError("unknown cutoff disposition")
            if ((mode == "prepare" and (data["state"] != "prepared" or not data["metadata_only"]))
                    or (mode == "restore" and data["state"] != "legacy")):
                raise ValueError("cutoff operation was not confirmed")
        except (KeyError, TypeError, ValueError, AttributeError) as err:
            raise SupervisionError("invalid Provider cutoff receipt") from err
        return data

    @staticmethod
    def _provider_same_state(before: dict, after: dict | None) -> bool:
        return after is not None and all(before[key] == after[key] for key in (
            "activation_fence_version", "writer_schema", "state_identity", "disk_schema",
            "state_digest", "bind",
        ))

    def _provider_health(self, probe: dict) -> dict:
        host, port = probe["bind"].rsplit(":", 1)
        conn = http.client.HTTPConnection(host.strip("[]"), int(port), timeout=2)
        try:
            conn.request("GET", "/healthz")
            response = conn.getresponse()
            body = response.read(8193)
            if response.status != 200 or len(body) > 8192:
                raise SupervisionError("Provider activation health unavailable")
            data = json.loads(body)
            if (not isinstance(data, dict) or data.get("ok") is not True
                    or data.get("service") != "chatgpt-provider"
                    or data.get("activation_fence_version") != probe["activation_fence_version"]
                    or data.get("activation_supervised") is not True
                    or data.get("state_identity") != probe["state_identity"]):
                raise SupervisionError("Provider activation health identity unconfirmed")
            return data
        except (OSError, ValueError, http.client.HTTPException) as err:
            raise SupervisionError("Provider activation health unavailable") from err
        finally:
            conn.close()

    def _read_activation_marker(self) -> dict | None:
        try:
            fd = os.open(self.active_marker_path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except FileNotFoundError:
            return None
        with os.fdopen(fd, "rb") as file:
            meta = os.fstat(file.fileno())
            if not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
                raise SupervisionError("unsafe service activation receipt")
            raw = file.read(8193)
        try:
            value = json.loads(raw)
        except (ValueError, UnicodeError) as err:
            raise SupervisionError("invalid service activation receipt") from err
        if len(raw) > 8192 or not isinstance(value, dict):
            raise SupervisionError("invalid service activation receipt")
        return value

    def _provider_read_marker(self) -> dict | None:
        value = self._read_activation_marker()
        if value is None:
            return None
        if value.get("activation_fence_version") == PROVIDER_ACTIVATION_PROTOCOL:
            if (value.get("component") != self.component
                    or value.get("phase") not in ("pending", "committed", "rolled_back")
                    or not isinstance(value.get("activation_id"), str)
                    or not re.fullmatch(r"[0-9a-f]{32}", value["activation_id"])):
                raise SupervisionError("invalid Provider activation transaction identity")
        return value

    def _write_activation_marker(self, value: dict | None) -> None:
        if self.active_marker_path.is_symlink():
            raise SupervisionError("unsafe service activation receipt")
        if value is None:
            if self.active_marker_path.exists():
                self.active_marker_path.unlink()
                fsync_dir(self.state_dir)
            return
        raw = json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n"
        if len(raw.encode()) > 8192:
            raise SupervisionError("service activation receipt exceeds bound")
        atomic_write_private(self.active_marker_path, raw)

    @staticmethod
    def _provider_ref(image: dict | None) -> dict | None:
        if image is None:
            return None
        if not image.get("valid"):
            raise SupervisionError("Provider generation is not verified")
        return {"version": image["version"], "sha256": image["binary_sha256"],
                "sequence": image["release_sequence"], "commit": image["release_commit"]}

    def _provider_image(self, ref: dict | None) -> dict | None:
        if ref is None:
            return None
        if not isinstance(ref, dict) or set(ref) != {"version", "sha256", "sequence", "commit"}:
            raise SupervisionError("invalid Provider generation reference")
        image = self._component_generation(ref["version"])
        if self._provider_ref(image) != ref:
            raise SupervisionError("Provider transaction generation identity changed")
        return image

    def _provider_probe_pair(self, candidate: dict, rollback: dict | None, *, quiescent=False) -> dict:
        if candidate["release_sequence"] is None or candidate["release_commit"] is None:
            raise SupervisionError("Provider target requires signed release provenance")
        if rollback is not None:
            if (rollback["release_sequence"] is None or rollback["release_commit"] is None
                    or rollback["release_sequence"] == candidate["release_sequence"]
                    or rollback["release_commit"] == candidate["release_commit"]
                    or rollback["binary_sha256"] == candidate["binary_sha256"]):
                raise SupervisionError("Provider rollback requires a distinct verified signed release")
        probe = self._provider_probe(candidate)
        if probe is None:
            raise SupervisionError("Provider target lacks a compatible state/admission owner")
        if rollback is not None:
            rollback_probe = self._provider_probe(rollback)
            if not self._provider_same_state(probe, rollback_probe):
                raise SupervisionError("Provider rollback owner is not state-compatible")
            if probe["native_pending"] != rollback_probe["native_pending"]:
                raise SupervisionError("Provider pair disagrees on unresolved native effects")
        if quiescent and probe["native_pending"]:
            raise SupervisionError("Provider native admissions remain")
        return probe

    def _provider_links(self) -> tuple[str | None, str | None]:
        def selected(link):
            version = self._read_link_version(link)
            if version is None and (link.exists() or link.is_symlink()):
                raise SupervisionError("invalid Provider selection link")
            if version is not None and link.readlink() != Path("generations") / version:
                raise SupervisionError("invalid Provider selection link")
            return version
        return selected(self.current_link), selected(self.previous_link)

    def _provider_committed_matches(self, marker, image, rollback, probe) -> bool:
        return (marker is not None and marker.get("phase") == "committed"
                and marker.get("activation_fence_version") == PROVIDER_ACTIVATION_PROTOCOL
                and marker.get("component_version") == image["version"]
                and marker.get("component_sha256") == image["binary_sha256"]
                and marker.get("component_sequence") == image["release_sequence"]
                and marker.get("component_commit") == image["release_commit"]
                and marker.get("rollback_sequence") == (rollback["release_sequence"] if rollback else None)
                and marker.get("rollback_commit") == (rollback["release_commit"] if rollback else None)
                and marker.get("rollback_version") == (rollback["version"] if rollback else None)
                and marker.get("rollback_sha256") == (rollback["binary_sha256"] if rollback else None)
                and marker.get("state_identity") == probe["state_identity"]
                and marker.get("writer_schema") == probe["writer_schema"]
                and self._provider_links() == (image["version"], rollback["version"] if rollback else None))

    def _provider_running(self, images, timeout):
        info = self._wait_past_finish(timeout)
        if info["state"] == "stopped":
            return info, None
        if info["state"] != "running" or not info.get("start_ticks"):
            raise SupervisionError("Provider process identity unconfirmed")
        for image in images:
            if image is not None and info["exe"] == image["binary_path"]:
                return info, image
        raise SupervisionError("Provider running an image outside this activation transaction")

    def _provider_ready(self, image, probe, readiness, timeout, *, committed=False):
        deadline = time.monotonic() + timeout
        last = "Provider activation health unavailable"
        while time.monotonic() < deadline:
            info, running = self._provider_running([image], max(0.05, deadline - time.monotonic()))
            if running is not None:
                try:
                    health = self._provider_health(probe)
                    if (health.get("activation_fenced") is not True
                            or health.get("activation_committed") is not committed
                            or (not probe["native_pending"] and health.get("activation_idle") is not True)):
                        raise SupervisionError("Provider did not honor the activation fence or commitment")
                    if readiness:
                        reason = command_failure(readiness, "readiness command",
                                                 timeout=max(0.05, min(5, deadline - time.monotonic())))
                        if reason is not None:
                            raise SupervisionError(reason)
                    after, _ = self._provider_running([image], timeout)
                    if all(info[k] == after[k] for k in ("state", "pid", "start_ticks", "exe")):
                        return info
                    last = "Provider running identity changed"
                except SupervisionError as err:
                    last = str(err)
            time.sleep(0.05)
        raise SupervisionError(last)

    def _provider_start_fenced(self, image, probe, readiness, timeout, *, committed=False):
        info, running = self._provider_running([image], timeout)
        if running is None:
            self._restart_and_verify(expected_bin=image["binary_path"], old_pid=info.get("pid"),
                                     old_ticks=info.get("start_ticks"), readiness_cmd=None,
                                     timeout=timeout, sv_action="start")
        return self._provider_ready(image, probe, readiness, timeout, committed=committed)

    def _provider_finish_enrollment(self):
        # Only remove the initial down marker created by this enrollment
        # owner, never a user's ordinary runit down file.
        path = self.service_dir / "down"
        if regular_file(path) and path.stat().st_size == len(PROVIDER_INITIAL_DOWN):
            if path.read_text() == PROVIDER_INITIAL_DOWN:
                path.unlink()
                fsync_dir(self.service_dir)

    def _provider_finish_legacy_restore(self, marker, inspector, readiness, timeout):
        """A terminal rollback never permits reuse of the old census."""
        try:
            restored = marker["restored"]
            if (marker.get("phase") != "rolled_back"
                    or marker.get("component") != self.component
                    or marker.get("activation_fence_version") != PROVIDER_ACTIVATION_PROTOCOL
                    or set(restored) != {"current", "previous", "running"}
                    or type(restored["running"]) is not bool
                    or not re.fullmatch(r"[0-9a-f]{64}", marker["state_identity"])
                    or not re.fullmatch(r"[0-9a-f]{64}", marker["restored_state_digest"])
                    or not isinstance(marker["profile_lock"], list) or len(marker["profile_lock"]) != 2
                    or not all(type(part) is int and part > 0 for part in marker["profile_lock"])):
                raise ValueError("invalid rollback completion")
            prior = self._provider_image(restored["current"])
            previous = self._provider_image(restored["previous"])
            if prior is None:
                raise ValueError("missing restored owner")
        except (KeyError, TypeError, ValueError) as err:
            raise SupervisionError("invalid terminal Provider rollback receipt") from err
        if self._provider_links() != (prior["version"], previous["version"] if previous else None):
            raise SupervisionError("terminal Provider rollback selection differs")
        probe = self._provider_probe(inspector)
        if probe is None or probe["state_identity"] != marker["state_identity"] or probe["disk_schema"] != 3:
            raise SupervisionError("terminal Provider rollback state identity or legacy format differs")
        if probe["profile_lock"] != marker["profile_lock"]:
            raise SupervisionError("terminal Provider rollback profile lease identity differs")
        _, running = self._provider_running([prior], timeout)
        if restored["running"] and running is None:
            self._restart_and_verify(expected_bin=prior["binary_path"], old_pid=None, old_ticks=None,
                                     readiness_cmd=readiness, timeout=timeout, sv_action="start")
            return True
        if not restored["running"] and running is not None:
            self._stop_service(timeout=timeout)
            return True
        return False

    def _provider_restore(self, tx, candidate, rollback, prior, previous, readiness, timeout,
                          activation_fd=None):
        before = tx["before"]
        snapshot = tx["snapshot"]
        _, running = self._provider_running([candidate, rollback, prior], timeout)
        if tx.get("cutover") is not None and snapshot is not None:
            # Even after a controller crash, an exact existing profile lease
            # is the cleanup proof. Force is not normal producer quiescence.
            self._stop_service(timeout=timeout)
            inspected = self._provider_cutoff(candidate, tx, "inspect", activation_fd)
            if inspected["state"] == "prepared":
                if not inspected["metadata_only"]:
                    raise SupervisionError("Provider execution facts prevent legacy metadata rollback")
                cutover = tx["cutover"]
                if cutover["cutoff_digest"] is None:
                    cutover.update(cutoff_digest=inspected["cutoff_digest"], after=inspected["probe"])
                    self._write_activation_marker(tx)
                self._provider_cutoff(candidate, tx, "restore", activation_fd)
            if not self._provider_same_state(snapshot, self._provider_probe_pair(candidate, rollback)):
                raise SupervisionError("Provider exact legacy state restoration is unconfirmed")
            self._select(prior["version"], previous["version"] if previous else None)
            terminal = {
                "component": self.component, "activation_fence_version": PROVIDER_ACTIVATION_PROTOCOL,
                "phase": "rolled_back", "activation_id": tx["activation_id"],
                "restored": {key: before[key] for key in ("current", "previous", "running")},
                "state_identity": snapshot["state_identity"],
                "restored_state_digest": snapshot["state_digest"],
                "profile_lock": tx["cutover"]["profile_lock"],
            }
            # Close the transaction durably BEFORE the old owner can admit
            # anything after this cutoff. Future attempts must get a new ID.
            self._write_activation_marker(terminal)
            self._provider_finish_legacy_restore(terminal, candidate, readiness, timeout)
            return
        if snapshot is None:
            # No link or new execution can have been admitted before the
            # drained snapshot was recorded. Restore only the original owner.
            if self._provider_links() != (prior["version"], previous["version"] if previous else None):
                raise SupervisionError("Provider selection changed before drained snapshot")
            if running is not None and running != prior:
                raise SupervisionError("unexpected Provider owner before drained snapshot")
            if tx.get("cutover") is not None:
                if self._provider_probe(candidate)["profile_lock"] != tx["cutover"]["profile_lock"]:
                    raise SupervisionError("original Provider profile lease identity is unconfirmed")
                if running is None:
                    # Retain any observed descendant obligation from a failed
                    # drain; a stopped parent alone does not permit restart.
                    self._stop_service(timeout=timeout)
        else:
            if running is not None and (running != prior or not before["running"]):
                self._stop_service(timeout=timeout, force=True)
                running = None
            if not self._provider_same_state(snapshot, self._provider_probe_pair(candidate, rollback)):
                raise SupervisionError("Provider state changed or is unconfirmed; preserve original state and pending transaction")
            self._select(prior["version"], previous["version"] if previous else None)
        if before["running"]:
            if running is None:
                self._restart_and_verify(expected_bin=prior["binary_path"], old_pid=None,
                                         old_ticks=None, readiness_cmd=readiness, timeout=timeout, sv_action="start")
            original_probe = self._provider_probe(prior)
            if original_probe is not None:
                self._provider_ready(prior, original_probe, readiness, timeout)
                if not self._provider_committed_matches(before["receipt"], prior, previous, original_probe):
                    raise SupervisionError("original Provider commitment unavailable")
        elif running is not None:
            self._stop_service(timeout=timeout)
        # This is the final restoration commit. Do not remove the pending
        # receipt while the links or original running disposition are uncertain.
        self._write_activation_marker(before["receipt"])
        if before["running"] and original_probe is not None:
            if self._provider_health(original_probe).get("activation_committed") is not True:
                raise SupervisionError("restored Provider commitment not confirmed by running image")

    def _provider_activate(self, version, busy, readiness, timeout, allow_upgrade,
                           rollback_version=None, start_provider=False, producer_route=None,
                           activation_fd=None):
        if self.has_runner or self.companion_services or self.service_name != "chatgpt-provider":
            raise SupervisionError("Provider requires its single canonical service owner")
        candidate = self._component_generation(version)
        self._provider_ref(candidate)
        current_version, previous_version = self._provider_links()
        marker = self._provider_read_marker()
        pending = marker is not None and marker.get("phase") == "pending"
        if not self.is_enrolled():
            if pending or (marker is not None and marker.get("phase") == "rolled_back"):
                raise SupervisionError("pending Provider transaction requires its original enrollment")
            if start_provider:
                raise SupervisionError("enroll Provider before authorizing its first start")
            if current_version is None:
                self._provider_probe_pair(candidate, None)
                self._select(version, None)
            # Never replace an existing unenrolled persistent owner.
            return self.status(readiness_cmd=readiness)
        if marker is not None and marker.get("phase") == "rolled_back":
            if self._provider_finish_legacy_restore(marker, candidate, readiness, timeout):
                raise SupervisionError("interrupted Provider activation restored; no candidate committed")

        if pending:
            tx = marker
            if tx.get("activation_fence_version") != PROVIDER_ACTIVATION_PROTOCOL:
                raise SupervisionError("unsupported pending Provider activation protocol")
            try:
                before = tx["before"]
                prior = self._provider_image(before["current"])
                previous = self._provider_image(before["previous"])
                rollback = self._provider_image(tx["rollback"])
                if (prior is None or tx["stage"] not in ("draining", "cohort_preparing", "prepared", "rollback_verified", "restoring")
                        or type(before["running"]) is not bool or type(tx["legacy"]) is not bool
                        or type(tx["qualify_rollback"]) is not bool
                        or ("receipt" not in before)
                        or (before["receipt"] is not None and not isinstance(before["receipt"], dict))
                        or (tx["qualify_rollback"] and rollback is None)):
                    raise ValueError("invalid transaction")
                if tx["snapshot"] is not None:
                    self._provider_validate_probe(tx["snapshot"])
                elif tx["stage"] not in ("draining", "restoring"):
                    raise ValueError("missing drained snapshot")
                cutover = tx.get("cutover")
                if tx["legacy"]:
                    if (not isinstance(cutover, dict) or set(cutover) != {
                            "producer_route", "profile_lock", "cutoff_digest", "after"}
                            or not re.fullmatch(r"[A-Za-z0-9._:-]{1,256}", cutover["producer_route"])
                            or not isinstance(cutover["profile_lock"], list)
                            or len(cutover["profile_lock"]) != 2
                            or not all(type(part) is int and part > 0 for part in cutover["profile_lock"])
                            or not tx["qualify_rollback"]
                            or (tx["snapshot"] is not None and tx["snapshot"]["disk_schema"] != 3)):
                        raise ValueError("invalid legacy cutoff intent")
                    if (cutover["cutoff_digest"] is None) != (cutover["after"] is None):
                        raise ValueError("incomplete cutoff receipt")
                    if cutover["after"] is not None:
                        after = self._provider_validate_probe(cutover["after"])
                        if (not re.fullmatch(r"[0-9a-f]{64}", cutover["cutoff_digest"])
                                or after["state_identity"] != tx["snapshot"]["state_identity"]
                                or after["profile_lock"] != cutover["profile_lock"]
                                or after["disk_schema"] <= 3):
                            raise ValueError("invalid prepared cutoff snapshot")
                    elif tx["stage"] in ("prepared", "rollback_verified"):
                        raise ValueError("missing prepared cutoff")
                elif cutover is not None or tx["stage"] == "cohort_preparing":
                    raise ValueError("unexpected legacy cutoff")
            except (KeyError, TypeError, ValueError) as err:
                raise SupervisionError("invalid pending Provider activation transaction") from err
            if (tx.get("target") != self._provider_ref(candidate)
                    or (tx["legacy"] and (not allow_upgrade or producer_route != cutover["producer_route"]))
                    or (not tx["legacy"] and producer_route is not None)
                    or (tx["qualify_rollback"] and rollback_version != rollback["version"])
                    or (rollback_version is not None and rollback_version != (rollback or {}).get("version"))):
                raise SupervisionError("resume the exact pending Provider activation pair")
            allowed = {None, prior["version"], candidate["version"],
                       previous["version"] if previous else None, rollback["version"] if rollback else None}
            if any(link not in allowed for link in self._provider_links()):
                raise SupervisionError("Provider transaction selection conflict")
            if tx["stage"] == "restoring":
                self._provider_restore(tx, candidate, rollback, prior, previous, readiness, timeout, activation_fd)
                raise SupervisionError("interrupted Provider activation restored; no candidate committed")
        else:
            if current_version is None:
                raise SupervisionError("enrolled Provider has no selected generation")
            prior = self._component_generation(current_version)
            self._provider_ref(prior)
            previous = self._component_generation(previous_version) if previous_version else None
            self._provider_ref(previous)
            _, running = self._provider_running([prior], timeout)
            if running is None and not start_provider:
                status = self.status(readiness_cmd=readiness)
                if version != current_version:
                    status.update(activation_state="pending_activation",
                                  deferred_reason="Provider stopped; explicit --start-provider required")
                return status
            # A committed same-image restart retains selection authority,
            # even if an original admission needs reconciliation.
            prior_probe = self._provider_probe(prior)
            prior_committed = prior_probe is not None and self._provider_committed_matches(
                marker, prior, previous, prior_probe)
            if (version == current_version and prior_committed
                    and (rollback_version is None or rollback_version == previous_version)):
                self._provider_probe_pair(prior, previous)
                if running is None:
                    try:
                        self._provider_start_fenced(prior, prior_probe, readiness, timeout, committed=True)
                    except (SupervisionError, OSError):
                        self._stop_service(timeout=timeout, force=True)
                        raise
                status = self.status(readiness_cmd=readiness)
                if status["activation_state"] == "active":
                    self._provider_finish_enrollment()
                return status
            # A true first installation has no existing persistent response
            # state, no prior commitment and no other selected image.
            initial = prior_probe is not None and not prior_committed and marker is None and (
                version == current_version and previous is None and prior_probe["disk_schema"] == 0)
            legacy = prior_probe is None
            if legacy and (not allow_upgrade or not rollback_version or not producer_route):
                raise SupervisionError("legacy Provider state upgrade requires explicit authorization, a compatible rollback generation and an enrolled producer route")
            if not legacy and not prior_committed and not initial:
                raise SupervisionError("Provider prior selection commitment is unconfirmed")
            if not legacy and allow_upgrade:
                raise SupervisionError("legacy upgrade authorization cannot replace a compatible prior commitment")
            if not legacy and producer_route is not None:
                raise SupervisionError("a producer cutoff is only available for the legacy state transition")
            rollback = (self._component_generation(rollback_version) if rollback_version else
                        (prior if version != current_version else previous))
            if rollback is not None:
                if self._provider_ref(rollback) == self._provider_ref(candidate) or rollback["binary_sha256"] == candidate["binary_sha256"]:
                    raise SupervisionError("Provider rollback must be a distinct verified image")
            probe = self._provider_probe_pair(candidate, rollback)
            if legacy and rollback["release_sequence"] >= candidate["release_sequence"]:
                raise SupervisionError("admit the compatible Provider rollback release before its candidate")
            if legacy and (probe["disk_schema"] != 3 or probe["profile_lock"] is None):
                raise SupervisionError("legacy Provider cutoff requires exact schema 3 and an existing profile lease identity")
            if not legacy and not self._provider_same_state(probe, prior_probe):
                raise SupervisionError("Provider prior and target state differ")
            if probe["native_pending"]:
                status = self.status(readiness_cmd=readiness)
                status.update(activation_state="pending_activation", deferred_reason="Provider native admissions remain")
                return status
            if running is not None and prior_probe is not None:
                # The exclusive activation permit excludes current HTTP and
                # detached Responses owners. The qualified pair classifies
                # durable native effects; an older aggregate idle flag may
                # also count a reservation that never reached native admission.
                health = self._provider_health(prior_probe)
                if (health.get("activation_fenced") is not True
                        or (prior_committed and health.get("activation_committed") is not True)):
                    status = self.status(readiness_cmd=readiness)
                    status.update(activation_state="pending_activation", deferred_reason="Provider admission fence or commitment unconfirmed")
                    return status
            if busy is not None and (reason := command_failure(busy, "busy check", "busy")) is not None:
                status = self.status(readiness_cmd=readiness)
                status.update(activation_state="pending_activation", deferred_reason=reason)
                return status
            tx = {"component": self.component, "activation_fence_version": PROVIDER_ACTIVATION_PROTOCOL,
                  "activation_id": uuid.uuid4().hex, "phase": "pending", "stage": "draining",
                  "legacy": legacy, "qualify_rollback": rollback_version is not None,
                  "target": self._provider_ref(candidate), "rollback": self._provider_ref(rollback),
                  "before": {"current": self._provider_ref(prior), "previous": self._provider_ref(previous),
                             "running": running is not None, "receipt": marker}, "snapshot": None,
                  "cutover": ({"producer_route": producer_route, "profile_lock": probe["profile_lock"],
                               "cutoff_digest": None, "after": None} if legacy else None)}
            self._write_activation_marker(tx)

        # Every effect below is under the exclusive lock with a durable
        # pending receipt. No new Provider model operation can be admitted.
        committed = False
        try:
            if tx["stage"] == "draining":
                if self._provider_links() != (prior["version"], previous["version"] if previous else None):
                    raise SupervisionError("Provider selection changed before drain")
                _, running = self._provider_running([prior], timeout)
                if busy is not None and command_failure(busy, "busy check", "busy") is not None:
                    raise SupervisionError("Provider busy guard rejected drain")
                self._provider_probe_pair(candidate, rollback, quiescent=True)
                if running is not None or tx["legacy"]:
                    self._stop_service(timeout=timeout)
                probe = self._provider_probe_pair(candidate, rollback, quiescent=True)
                if tx["legacy"] and (probe["disk_schema"] != 3
                        or probe["profile_lock"] != tx["cutover"]["profile_lock"]):
                    raise SupervisionError("Provider legacy state or original profile lease changed before cutoff")
                tx.update(stage="cohort_preparing" if tx["legacy"] else "prepared", snapshot=probe)
                self._write_activation_marker(tx)
            if tx["stage"] == "cohort_preparing":
                _, running = self._provider_running([prior], timeout)
                if running is not None:
                    raise SupervisionError("legacy Provider admission reopened before cutoff completion")
                result = self._provider_cutoff(candidate, tx, "inspect", activation_fd)
                if result["state"] == "legacy":
                    result = self._provider_cutoff(candidate, tx, "prepare", activation_fd)
                if not result["metadata_only"]:
                    raise SupervisionError("Provider cutoff contains execution facts before qualification")
                tx["cutover"].update(cutoff_digest=result["cutoff_digest"], after=result["probe"])
                tx["stage"] = "prepared"
                self._write_activation_marker(tx)
            probe = self._provider_probe_pair(candidate, rollback, quiescent=True)
            qualified = tx["cutover"]["after"] if tx.get("cutover") else tx["snapshot"]
            if not self._provider_same_state(qualified, probe):
                raise SupervisionError("Provider drained state changed during activation")
            if tx["qualify_rollback"] and tx["stage"] == "prepared":
                self._provider_running([rollback], timeout)
                # Qualify R without opening an intermediate legacy-only
                # rollback window. A crash before C can recover this intent.
                self._select(rollback["version"], prior["version"])
                self._provider_start_fenced(rollback, probe, readiness, timeout)
                if not self._provider_same_state(probe, self._provider_probe_pair(candidate, rollback, quiescent=True)):
                    raise SupervisionError("Provider rollback image changed drained state")
                tx["stage"] = "rollback_verified"
                self._write_activation_marker(tx)
            _, running = self._provider_running([candidate, rollback], timeout)
            if running is not None and running != candidate:
                self._stop_service(timeout=timeout)
            if not self._provider_same_state(probe, self._provider_probe_pair(candidate, rollback, quiescent=True)):
                raise SupervisionError("Provider drained state changed before candidate start")
            self._select(version, rollback["version"] if rollback else None)
            info = self._provider_start_fenced(candidate, probe, readiness, timeout)
            if (not self._provider_same_state(probe, self._provider_probe_pair(candidate, rollback, quiescent=True))
                    or self._provider_links() != (version, rollback["version"] if rollback else None)):
                raise SupervisionError("Provider state or selected pair changed before commitment")
            receipt = {"component": self.component, "activation_fence_version": PROVIDER_ACTIVATION_PROTOCOL,
                       "phase": "committed", "activation_id": tx["activation_id"],
                       "component_version": version, "component_sha256": candidate["binary_sha256"],
                       "component_sequence": candidate["release_sequence"], "component_commit": candidate["release_commit"],
                       "rollback_sequence": rollback["release_sequence"] if rollback else None,
                       "rollback_commit": rollback["release_commit"] if rollback else None,
                       "rollback_version": rollback["version"] if rollback else None,
                       "rollback_sha256": rollback["binary_sha256"] if rollback else None,
                       "state_identity": probe["state_identity"], "writer_schema": probe["writer_schema"],
                       "pid": info["pid"], "start_ticks": info["start_ticks"], "recorded_at_ns": time.time_ns()}
            # Atomic publication is the commit. If fsync reports an error
            # after rename, observe the receipt before choosing recovery.
            self._write_activation_marker(receipt)
            committed = True
            if self._provider_health(probe).get("activation_committed") is not True:
                raise SupervisionError("Provider committed receipt not confirmed by running image")
            status = self.status(readiness_cmd=readiness)
            if status["activation_state"] != "active":
                raise SupervisionError("Provider committed activation status unconfirmed")
            self._provider_finish_enrollment()
            return status
        except (SupervisionError, OSError) as err:
            try:
                observed = self._provider_read_marker()
                if committed or (observed is not None and observed.get("phase") == "committed"
                                 and observed.get("activation_id") == tx["activation_id"]):
                    raise SupervisionError(f"Provider pair committed; postcommit verification unconfirmed: {err}") from err
                tx["stage"] = "restoring"
                self._write_activation_marker(tx)
                self._provider_restore(tx, candidate, rollback, prior, previous, readiness, timeout, activation_fd)
            except (SupervisionError, OSError) as recovery:
                raise SupervisionError(f"Provider activation failed: {err}; recovery incomplete: {recovery}") from err
            raise SupervisionError(f"Provider activation failed (rolled back): {err}") from err

    def _orch_state_root(self, enrolled, running, timeout: float) -> Path | None:
        if self.component != "mcp/termux-orch":
            return None
        roots = set()
        default_root = self.home / ".local/state/codex/orchestration"
        for service in enrolled:
            # These are our generated run scripts. Interpret only the two
            # state-root declarations, never execute or source a script.
            exports = {}
            for line in (service.service_dir / "run").read_text().splitlines():
                if line.startswith(("export ORCH_STATE_DIR=", "export HOME=")):
                    tokens = shlex.split(line)
                    if len(tokens) != 2:
                        raise SupervisionError("invalid Orch state-root declaration")
                    key, value = tokens[1].split("=", 1)
                    if key in exports or not Path(value).is_absolute():
                        raise SupervisionError("ambiguous Orch state-root declaration")
                    exports[key] = value
            root = Path(exports.get("ORCH_STATE_DIR",
                        str(Path(exports.get("HOME", str(self.home))) /
                            ".local/state/codex/orchestration")))
            roots.add(root)
        if len(roots) > 1:
            raise SupervisionError("Orch services disagree on their shared state root")
        root = next(iter(roots), default_root)
        # Inherited environment cannot silently redirect a live legacy
        # relay. Its published readback corroborates the enrolled root.
        for service, _ in running:
            if service.service_name != "termux-orch-relay":
                continue
            health_path = service.state_dir / "health.url"
            try:
                if not regular_file(health_path) or health_path.stat().st_size > 256:
                    raise ValueError("invalid relay health file")
                url = health_path.read_text().strip()
                match = re.fullmatch(r"http://127\.0\.0\.1:(\d{1,5})", url)
                if not match or not 0 < int(match[1]) <= 65535:
                    raise ValueError("invalid relay health URL")
                conn = http.client.HTTPConnection("127.0.0.1", int(match[1]),
                                                  timeout=max(0.2,min(5.0,timeout)))
                try:
                    conn.request("GET", "/healthz")
                    response = conn.getresponse()
                    if response.status != 200:
                        raise ValueError("relay health unavailable")
                    body = json.loads(response.read(65536))
                finally:
                    conn.close()
                if (not isinstance(body, dict) or body.get("service") != "termux-orch-relay"
                        or body.get("state_root") != str(root)):
                    raise ValueError("live relay state root mismatch")
            except (OSError, ValueError, http.client.HTTPException) as err:
                raise SupervisionError(f"cannot confirm live Orch state root: {err}") from err
        return root

    def _require_compatible_reader(self, binary: str, root: Path | None, timeout: float) -> None:
        if root is None:
            return
        # No retained ledger yet: no migration or rollback compatibility to
        # check. Never create a state root just to probe an unenrolled install.
        try:
            root.lstat()
        except FileNotFoundError:
            return
        if root.is_symlink() or not root.is_dir():
            raise SupervisionError("invalid Orch state root")
        env = dict(os.environ, HOME=str(self.home), ORCH_STATE_DIR=str(root))
        try:
            result = subprocess.run([binary, "status"], env=env, capture_output=True,
                                    text=True, timeout=max(0.2,min(10.0,timeout)))
            if result.returncode != 0:
                raise ValueError((result.stderr or result.stdout).strip()[:200] or
                                 f"reader exit {result.returncode}")
            value = json.loads(result.stdout)
            if (not isinstance(value, dict) or value.get("state_root") != str(root)
                    or type(value.get("total_works")) is not int
                    or type(value.get("active_works")) is not int
                    or not 0 <= value["active_works"] <= value["total_works"]):
                raise ValueError("unconfirmed reader state root or inventory")
        except (OSError, ValueError, subprocess.TimeoutExpired) as err:
            raise SupervisionError(f"Orch ledger compatibility check failed for {binary}: {err}") from err

    def _require_idle_retirement_scope(self) -> None:
        if (self.component not in {"mcp/termux-shell", "mcp/termux-codex", "mcp/termux-chatgpt", "mcp/termux-orch"}
                or self.binary_name != RELEASE_COMPONENTS[self.component]
                or self.runner_component != "transport/tunnel-client" or self.runner_binary != "tunnel-client"
                or self._proc_reader is not None
                or (self.companion_services and not (self.component == "mcp/termux-orch"
                    and self.companion_services == ("termux-orch-relay",)))):
            raise SupervisionError("idle retirement requires a known runner-backed MCP and its enrolled companions")

    @staticmethod
    def _boot_id() -> str:
        value = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
        if str(uuid.UUID(value)) != value:
            raise SupervisionError("invalid kernel boot identity")
        return value

    def _service_identity(self) -> dict:
        path = self.service_dir.resolve(strict=True)
        metadata = path.stat()
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
            raise SupervisionError("invalid enrolled service identity")
        return {"path": str(path), "device": metadata.st_dev, "inode": metadata.st_ino}

    def _runit_status(self) -> dict:
        fd = os.open(self.service_dir / "supervise/status", os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as stream:
            metadata = os.fstat(stream.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
                raise SupervisionError("invalid runit status owner")
            data = stream.read(21)
        if len(data) != 20 or data[17] not in (ord("u"), ord("d")) or data[19] not in (0, 1, 2):
            raise SupervisionError("unsupported runit status")
        return {"pid": int.from_bytes(data[12:16], "little"), "state": data[19],
                "want": chr(data[17]), "paused": data[16], "term": data[18]}

    @staticmethod
    def _wait_observed(predicate, timeout, message):
        deadline = time.monotonic() + timeout
        while True:
            value = predicate()
            if value:
                return value
            if time.monotonic() >= deadline:
                raise SupervisionError(message)
            time.sleep(0.01)

    @staticmethod
    def _image_ref(image):
        if image is None or not image.get("valid"):
            raise SupervisionError("idle retirement requires verified images")
        return {"version": image["version"], "sha256": image["binary_sha256"]}

    def _process_pin(self, pid, ticks, exe, *, runner=False):
        version = self._version_from_exe(exe, self.runner_generations_dir if runner else None,
                                         self.runner_binary if runner else None)
        image = (self._generation_info(version=version, previous=None,
                 generations_dir=self.runner_generations_dir, binary_name=self.runner_binary,
                 component=self.runner_component) if runner else self._component_generation(version)) if version else None
        if (image is None or not image["valid"] or exe != image["binary_path"]
                or proc_start_ticks(pid) != ticks or proc_exe_path(pid) != exe
                or sha256_file(Path(f"/proc/{pid}/exe")) != image["binary_sha256"]):
            raise SupervisionError("cannot bind the exact verified running image")
        return {"pid": pid, "start_ticks": ticks, "exe": exe, "sha256": image["binary_sha256"]}

    def _read_retirement(self):
        marker = self._read_activation_marker()
        if marker is None or "retirement" not in marker:
            return None
        self._require_idle_retirement_scope()
        tx = marker["retirement"]
        try:
            if (marker.get("component") != self.component or not isinstance(tx, dict)
                    or set(tx) != {"protocol", "id", "stage", "boot_id", "service", "target", "prior", "previous",
                                  "selection", "runner_selection", "running", "owner", "leaf", "want"}
                    or type(tx["protocol"]) is not int or tx["protocol"] != MCP_RETIREMENT_PROTOCOL
                    or not re.fullmatch(r"[0-9a-f]{32}", tx["id"])
                    or tx["stage"] not in ("holding", "holding_attempted", "retiring", "retired")
                    or str(uuid.UUID(tx["boot_id"])) != tx["boot_id"]
                    or tx["service"] != self._service_identity() or tx["want"] not in ("u", "d")):
                raise ValueError("identity")
            for name in ("target", "prior", "runner_selection"):
                ref = tx[name]
                if set(ref) != {"version", "sha256"} or not VER_RE.fullmatch(ref["version"]) or not re.fullmatch(r"[0-9a-f]{64}", ref["sha256"]):
                    raise ValueError("image")
            for name in ("selection", "previous"):
                if tx[name] is not None and not VER_RE.fullmatch(tx[name]):
                    raise ValueError("selection")
            allowed = {self.service_name, *self.companion_services}
            names = [item["service"] for item in tx["running"]]
            if (not names or len(names) != len(set(names)) or self.service_name not in names
                    or not set(names) <= allowed):
                raise ValueError("service disposition")
            for item in tx["running"]:
                if (set(item) != {"service", "pid", "start_ticks", "exe", "publishes_health_url", "component_children"}
                        or type(item["pid"]) is not int or item["pid"] <= 0
                        or type(item["start_ticks"]) is not int or item["start_ticks"] <= 0
                        or not isinstance(item["exe"], str) or not Path(item["exe"]).is_absolute()
                        or type(item["publishes_health_url"]) is not bool
                        or not isinstance(item["component_children"], list)
                        or any(not isinstance(value, str) for value in item["component_children"])):
                    raise ValueError("original running identity")
            for name in ("owner", "leaf"):
                pin = tx[name]
                if pin is None:
                    if name == "owner" or tx["stage"] == "retiring":
                        raise ValueError("missing process pin")
                    continue
                fields = {"pid", "start_ticks", "exe", "sha256"}
                if name == "leaf":
                    fields |= {"stdin", "syscall"}
                if (set(pin) != fields or type(pin["pid"]) is not int or pin["pid"] <= 0
                        or type(pin["start_ticks"]) is not int or pin["start_ticks"] <= 0
                        or not isinstance(pin["exe"], str) or not Path(pin["exe"]).is_absolute()
                        or not re.fullmatch(r"[0-9a-f]{64}", pin["sha256"])):
                    raise ValueError("process pin")
                if name == "leaf" and (not re.fullmatch(r"pipe:\[[0-9]+\]", pin["stdin"])
                        or not isinstance(pin["syscall"], list) or len(pin["syscall"]) != 9
                        or any(not isinstance(value, str) for value in pin["syscall"])):
                    raise ValueError("idle boundary")
        except (ValueError, KeyError, TypeError, AttributeError) as error:
            raise SupervisionError("invalid MCP retirement receipt") from error
        return tx

    def _replace_retirement(self, expected, replacement):
        """One existing receipt owns both the stop obligation and activation intent."""
        marker = self._read_activation_marker() or {"component": self.component}
        if marker.get("retirement") != expected:
            raise SupervisionError("MCP retirement changed before update")
        next_marker = dict(marker)
        if replacement is None:
            next_marker.pop("retirement", None)
        else:
            next_marker["retirement"] = replacement
        try:
            self._write_activation_marker(next_marker)
        except OSError:
            # Rename may already have happened. Never recover from an assumed
            # earlier phase; confirm and persist the observed exact receipt.
            if self._read_activation_marker() != next_marker:
                raise
            fsync_dir(self.state_dir)
        if self._read_activation_marker() != next_marker:
            raise SupervisionError("MCP retirement update was not observed")
        return replacement

    def _retirement_alive(self, tx, pin):
        if pin is None or tx["boot_id"] != self._boot_id():
            return False
        record = _proc_record(pin["pid"])
        if record is None or record[0] in ("Z", "X") or record[2] != pin["start_ticks"]:
            return False
        # This is only an outstanding-obligation observation. Image authority
        # belongs to the opened pidfd, immediately before a signal. During
        # normal exit /proc/PID/exe can disappear before stat reaches Z.
        return True

    def _idle_boundary(self, pin, *, stopped=False):
        pid, ticks = pin["pid"], pin["start_ticks"]
        if proc_start_ticks(pid) != ticks or proc_children(pid, ticks, strict=True) != []:
            raise SupervisionError("MCP has active or unknown children")
        if sorted(item.name for item in Path(f"/proc/{pid}/task").iterdir()) != [str(pid)]:
            raise SupervisionError("MCP is not at its single-threaded idle boundary")
        fields = dict(line.split(":", 1) for line in Path(f"/proc/{pid}/status").read_text().splitlines())
        if int(fields["TracerPid"].strip()) != 0:
            raise SupervisionError("MCP has a debugger changing its execution boundary")
        term = 1 << (signal.SIGTERM - 1)
        if any(int(fields[name].strip(), 16) & term for name in ("SigBlk", "SigIgn", "SigCgt")):
            raise SupervisionError("MCP TERM disposition is not default and unblocked")
        syscall = Path(f"/proc/{pid}/syscall").read_text().split()
        machine = platform.machine()
        read_number = {"x86_64": "0", "aarch64": "63"}.get(machine)
        pipe = os.readlink(f"/proc/{pid}/fd/0")
        wchan = Path(f"/proc/{pid}/wchan").read_text().strip()
        if read_number is None or not re.fullmatch(r"pipe:\[[0-9]+\]", pipe):
            raise SupervisionError("MCP is not blocked in read on its stdin pipe")
        if stopped:
            if not _all_tasks_stopped(pid, ticks):
                raise SupervisionError("MCP did not remain stopped")
            saved = pin["syscall"]
            if (machine == "aarch64" and len(saved) == 9 and saved[0] == read_number
                    and int(saved[1], 0) == 0 and len(syscall) == 3 and syscall[0] == "-1"
                    and wchan == "do_signal_stop" and int(syscall[1], 0) == int(saved[7], 0)
                    and int(syscall[2], 0) + 4 == int(saved[8], 0)):
                # arm64 do_signal forgets the syscall and rewinds the SVC PC
                # before get_signal enters the group stop. This is the exact
                # saved empty-read restart frame, not a generic no-syscall state.
                syscall = saved
        elif (wchan not in ("pipe_read", "anon_pipe_read")
                or _proc_record(pid)[0] != "S"):
            raise SupervisionError("MCP is not waiting for new pipe input")
        if len(syscall) != 9 or syscall[0] != read_number or int(syscall[1], 0) != 0:
            raise SupervisionError("MCP is not blocked in read on its stdin pipe")
        return {"stdin": pipe, "syscall": syscall}

    @staticmethod
    def _pipe_writers(pipe):
        """Observe each visible live task's FD table, including an exited leader."""
        deadline = time.monotonic() + 2.0
        remaining = 262144
        writers = set()

        def bounded():
            nonlocal remaining
            remaining -= 1
            if remaining < 0 or time.monotonic() > deadline:
                raise SupervisionError("pipe writer observation exceeded its bound")

        for process in Path("/proc").iterdir():
            if not process.name.isdecimal():
                continue
            bounded()
            pid = int(process.name)
            before = _proc_record(pid)
            if before is None:
                continue
            matched = False
            try:
                # A Z leader can have live workers. Threads may also unshare
                # their FD tables, so /proc/TGID/fd alone is not an inventory.
                for task in (process / "task").iterdir():
                    bounded()
                    tid = int(task.name)
                    task_before = _proc_record(tid)
                    if task_before is None or task_before[0] in ("Z", "X"):
                        continue
                    task_matched = False
                    try:
                        for entry in (task / "fd").iterdir():
                            bounded()
                            try:
                                link = os.readlink(entry)
                            except FileNotFoundError:
                                continue  # This descriptor is already closed.
                            if link != pipe:
                                continue
                            matched = task_matched = True
                            info = (task / "fdinfo" / entry.name).read_text()
                            flags = int(next(line.split()[1] for line in info.splitlines() if line.startswith("flags:")), 8)
                            if os.readlink(entry) != pipe:
                                raise SupervisionError("pipe descriptor changed during observation")
                            if flags & os.O_ACCMODE in (os.O_WRONLY, os.O_RDWR):
                                writers.add((pid, before[2]))
                    except OSError as error:
                        task_after = _proc_record(tid)
                        if task_matched or (task_after is not None and
                                (task_after[2] != task_before[2] or task_after[0] not in ("Z", "X"))):
                            raise SupervisionError(f"pipe task {tid} changed or became unreadable during observation") from error
                        continue
                    task_after = _proc_record(tid)
                    if task_after is not None and task_after[2] != task_before[2]:
                        raise SupervisionError("pipe task identity changed during observation")
                    if task_after is None or task_after[0] in ("Z", "X"):
                        if task_matched:
                            raise SupervisionError("pipe task exited during observation")
            except OSError as error:
                after = _proc_record(pid)
                if matched or after is not None:
                    raise SupervisionError(f"pipe process {pid} changed or became unreadable during observation") from error
                continue
            after = _proc_record(pid)
            if after is None:
                if matched:
                    raise SupervisionError("pipe process exited during observation")
            elif after[2] != before[2]:
                raise SupervisionError("pipe process identity changed during observation")
        if time.monotonic() > deadline:
            raise SupervisionError("pipe writer observation exceeded its bound")
        return writers

    def _require_pipe_writers(self, pipe, expected):
        if self._pipe_writers(pipe) != expected:
            raise SupervisionError("MCP stdin does not have the exact frozen runner as its sole writer")

    def _restore_holding(self, tx):
        if self._read_retirement() != tx or tx["stage"] not in ("holding", "holding_attempted"):
            raise SupervisionError("holding cleanup requires the exact current receipt")
        owner, leaf = tx["owner"], tx["leaf"]
        if tx["boot_id"] != self._boot_id():
            return self._replace_retirement(tx, dict(tx, stage="retired"))
        if not self._retirement_alive(tx, owner):
            if tx["stage"] == "holding" and leaf is None:
                # No leaf STOP was authorized and no activation change began.
                # Abandon only this precommit; a replacement gets no signal or
                # quiescence authority and must pass a fresh activation proof.
                return self._replace_retirement(tx, None)
            raise SupervisionError("holding owner exited before its cleanup was established")
        observed = self._runit_status()
        if observed["pid"] != owner["pid"] or observed["state"] != 1 or observed["want"] != tx["want"]:
            raise SupervisionError("holding service disposition changed")
        with ExitStack() as handles:
            owner_fd = handles.enter_context(_process_handle(owner["pid"], owner["start_ticks"], owner["exe"], owner["sha256"]))
            if self._retirement_alive(tx, leaf):
                leaf_fd = handles.enter_context(_process_handle(leaf["pid"], leaf["start_ticks"], leaf["exe"], leaf["sha256"]))
                # CONT also cancels a STOP still pending when the previous
                # helper died; checking only the current T state is insufficient.
                _pidfd_signal(leaf_fd, signal.SIGCONT)
            _pidfd_signal(owner_fd, signal.SIGCONT)
        # The initial hold precedes every irreversible change. A hold of an
        # attempted generation follows an earlier retirement/selection; its
        # cancellation releases only this hold and retains the group intent.
        return self._replace_retirement(tx, None if tx["stage"] == "holding" else dict(tx, leaf=None))

    def _complete_retirement(self, tx, timeout):
        if self._read_retirement() != tx or tx["stage"] != "retiring":
            raise SupervisionError("retirement requires the exact durable phase")
        # Readback chooses the authoritative phase; it does not itself prove
        # that a preceding rename survived an fsync error or helper crash.
        fsync_dir(self.state_dir)
        if tx["boot_id"] != self._boot_id():
            return self._replace_retirement(tx, dict(tx, stage="retired"))
        owner, leaf = tx["owner"], tx["leaf"]
        with ExitStack() as handles:
            owner_alive = self._retirement_alive(tx, owner)
            leaf_alive = self._retirement_alive(tx, leaf)
            owner_fd = handles.enter_context(_process_handle(owner["pid"], owner["start_ticks"], owner["exe"], owner["sha256"])) if owner_alive else None
            leaf_fd = handles.enter_context(_process_handle(leaf["pid"], leaf["start_ticks"], leaf["exe"], leaf["sha256"])) if leaf_alive else None
            if leaf_alive and self._idle_boundary(leaf, stopped=True) != {key: leaf[key] for key in ("stdin", "syscall")}:
                raise SupervisionError("retired MCP crossed its saved idle boundary")
            if leaf_alive:
                self._require_pipe_writers(leaf["stdin"], {(owner["pid"], owner["start_ticks"])} if owner_alive else set())
            observed = self._runit_status()
            if owner_alive:
                if (observed["pid"] != owner["pid"] or observed["state"] != 1
                        or not _all_tasks_stopped(owner["pid"], owner["start_ticks"])):
                    raise SupervisionError("retirement runner is no longer the frozen runit owner")
                actual_children = proc_children(owner["pid"], owner["start_ticks"], strict=True)
                expected_children = [(leaf["pid"], leaf["start_ticks"], leaf["exe"])] if leaf_alive else []
                if actual_children != expected_children:
                    raise SupervisionError("retirement runner child ownership changed")
                self._run_sv("once", timeout)

                def acknowledged():
                    state = self._runit_status()
                    if state["pid"] != owner["pid"] or state["state"] != 1:
                        raise SupervisionError("runit owner changed before once acknowledgement")
                    return state["want"] == "d"

                self._wait_observed(acknowledged, timeout, "runit once was not acknowledged")
                if not _all_tasks_stopped(owner["pid"], owner["start_ticks"]):
                    raise SupervisionError("runner resumed before retirement")
                _pidfd_signal(owner_fd, signal.SIGKILL)
                self._wait_observed(lambda: not self._retirement_alive(tx, owner), timeout,
                                    "cannot confirm exact runner retirement")
            elif observed["pid"] or observed["want"] != "d":
                # once on an already-down service would start a new process.
                raise SupervisionError("retired runit owner or want-down acknowledgement is missing")
            self._wait_observed(lambda: (state := self._runit_status())["pid"] == 0 and state["state"] == 0 and state["want"] == "d",
                                timeout, "runit did not retain the retired service down")
            if leaf_alive:
                _pidfd_signal(leaf_fd, signal.SIGTERM)
                _pidfd_signal(leaf_fd, signal.SIGCONT)
                self._wait_observed(lambda: not self._retirement_alive(tx, leaf), timeout,
                                    "cannot confirm exact MCP termination")
        return self._replace_retirement(tx, dict(tx, stage="retired"))

    def _hold_idle_mcp(self, tx, timeout):
        owner = tx["owner"]
        if self._read_retirement() != tx or tx["stage"] not in ("holding", "holding_attempted"):
            raise SupervisionError("MCP hold requires its durable ownership receipt")
        for path in (self.service_dir / "finish", *(self.service_dir / "control" / name for name in ("k", "o", "u"))):
            if path.exists() or path.is_symlink():
                raise SupervisionError("idle retirement does not authorize service control hooks")
        with _process_handle(owner["pid"], owner["start_ticks"], owner["exe"], owner["sha256"]) as owner_fd:
            _pidfd_signal(owner_fd, signal.SIGSTOP)
            self._wait_observed(lambda: _all_tasks_stopped(owner["pid"], owner["start_ticks"]), timeout,
                                "runner did not reach a complete group stop")
            children = proc_children(owner["pid"], owner["start_ticks"], strict=True)
            if children is None or len(children) != 1:
                raise SupervisionError("runner does not own exactly one MCP")
            leaf = self._process_pin(*children[0])
            with _process_handle(leaf["pid"], leaf["start_ticks"], leaf["exe"], leaf["sha256"]) as leaf_fd:
                pipe = os.readlink(f'/proc/{leaf["pid"]}/fd/0')
                self._require_pipe_writers(pipe, {(owner["pid"], owner["start_ticks"])})
                boundary = self._idle_boundary(leaf)
                if boundary["stdin"] != pipe:
                    raise SupervisionError("MCP stdin changed before its idle observation")
                leaf.update(boundary)
                tx = self._replace_retirement(tx, dict(tx, leaf=leaf))
                _pidfd_signal(leaf_fd, signal.SIGSTOP)
                self._wait_observed(lambda: _all_tasks_stopped(leaf["pid"], leaf["start_ticks"]), timeout,
                                    "MCP did not stop at its idle boundary")
                if self._idle_boundary(leaf, stopped=True) != boundary:
                    raise SupervisionError("MCP crossed the idle boundary before its stop")
                self._require_pipe_writers(pipe, {(owner["pid"], owner["start_ticks"])})
                tx = self._replace_retirement(tx, dict(tx, stage="retiring"))
        return self._complete_retirement(tx, timeout)

    def _begin_retirement(self, candidate, prior, previous, selection, runner, running):
        self._require_idle_retirement_scope()
        original = next((info for service, info in running if service is self), None)
        if original is None:
            raise SupervisionError("idle retirement cannot start an originally stopped service")
        observed = self._runit_status()
        if (observed["state"] != 1 or observed["pid"] != original["pid"] or observed["paused"]
                or _proc_record(original["pid"])[0] == "T"):
            raise SupervisionError("idle retirement requires the exact unpaused running service")
        owner = self._process_pin(original["pid"], original["start_ticks"], original["exe"], runner=True)
        tx = {"protocol": MCP_RETIREMENT_PROTOCOL, "id": uuid.uuid4().hex, "stage": "holding", "boot_id": self._boot_id(),
              "service": self._service_identity(), "target": self._image_ref(candidate),
              "prior": self._image_ref(prior), "previous": previous, "selection": selection,
              "runner_selection": self._image_ref(runner), "running": [],
              "owner": owner, "leaf": None, "want": observed["want"]}
        for service, info in running:
            tx["running"].append({"service": service.service_name,
                "pid": info["pid"], "start_ticks": info["start_ticks"], "exe": info["exe"],
                "publishes_health_url": bool(info.get("publishes_health_url")),
                "component_children": info.get("component_children", [])})
        return self._replace_retirement(None, tx)

    def _resume_retirement(self, enabled, timeout):
        tx = self._read_retirement()
        if tx is None:
            return None
        if not enabled:
            raise SupervisionError("resume the pending activation with --retire-idle-mcp")
        if tx["stage"] in ("holding", "holding_attempted"):
            return self._restore_holding(tx)
        if tx["stage"] == "retiring":
            return self._complete_retirement(tx, timeout)
        fsync_dir(self.state_dir)
        return tx

    def _retire_idle_mcp(self, timeout):
        try:
            tx = self._read_retirement()
            if tx is None:
                raise SupervisionError("idle retirement has no activation intent")
            current = self._inspect_running()
            if tx["stage"] == "retired" and current.get("state") == "running":
                # A helper can die after the attempted generation started but
                # before the group commit. The previous obligation is complete;
                # establish fresh ownership instead of reusing its old PID proof.
                if (current.get("pid") == tx["owner"]["pid"]
                        and current.get("start_ticks") == tx["owner"]["start_ticks"]
                        and tx["boot_id"] == self._boot_id()):
                    raise SupervisionError("retired runner is still alive")
                observed = self._runit_status()
                if (observed["state"] != 1 or observed["paused"] or observed["want"] != tx["want"]
                        or _proc_record(current["pid"])[0] == "T"):
                    raise SupervisionError("attempted generation is not independently running")
                owner = self._process_pin(current["pid"], current["start_ticks"], current["exe"], runner=True)
                tx = self._replace_retirement(tx, dict(tx, stage="holding_attempted", boot_id=self._boot_id(), owner=owner, leaf=None))
            if tx["stage"] in ("holding", "holding_attempted"):
                return self._hold_idle_mcp(tx, timeout)
            if tx["stage"] == "retiring":
                return self._complete_retirement(tx, timeout)
            if current.get("state") != "stopped":
                raise SupervisionError("retired service has an unknown running disposition")
            return tx
        except BaseException as error:
            # This stop owner also owns exceptional release. In particular,
            # rollback may call it after the first activation try has failed.
            # Re-read the phase after every uncertain write before any signal.
            try:
                observed = self._read_retirement()
                if observed is not None:
                    if observed["stage"] in ("holding", "holding_attempted"):
                        self._restore_holding(observed)
                    elif observed["stage"] == "retiring":
                        self._complete_retirement(observed, timeout)
            except BaseException as cleanup:
                raise SupervisionError(f"idle retirement failed: {error}; cleanup pending: {cleanup}") from error
            raise

    def activate(
        self,
        version: str,
        *,
        busy_check_cmd: list[str] | str | None = None,
        readiness_cmd: list[str] | str | None = None,
        restart_timeout: float = 15.0,
        allow_provider_state_upgrade: bool = False,
        provider_rollback_generation: str | None = None,
        provider_producer_route: str | None = None,
        start_provider: bool = False,
        retire_idle_mcp: bool = False,
    ) -> dict:
        provider = self.component == "providers/chatgpt"
        if retire_idle_mcp:
            self._require_idle_retirement_scope()
        if (allow_provider_state_upgrade or provider_rollback_generation or provider_producer_route or start_provider) and not provider:
            raise SupervisionError("Provider activation options require the Provider component")
        if provider_producer_route is not None and (not isinstance(provider_producer_route, str)
                or not re.fullmatch(r"[A-Za-z0-9._:-]{1,256}", provider_producer_route)):
            raise SupervisionError("invalid Provider producer route")
        with self._activation_lock() as activation_fd, _retirement_interrupts(retire_idle_mcp):
            return self._activate(version, normalize_command(busy_check_cmd),
                                  normalize_command(readiness_cmd), restart_timeout,
                                  allow_provider_state_upgrade, provider_rollback_generation, start_provider,
                                  provider_producer_route, activation_fd, retire_idle_mcp)

    def _activate(self, version: str, busy: list[str] | None,
                  readiness: list[str] | None, timeout: float,
                  allow_provider_state_upgrade: bool = False,
                  provider_rollback_generation=None, start_provider=False,
                  provider_producer_route=None, activation_fd=None, retire_idle_mcp=False) -> dict:
        if self.component == "providers/chatgpt":
            return self._provider_activate(version, busy, readiness, timeout,
                                           allow_provider_state_upgrade, provider_rollback_generation, start_provider,
                                           provider_producer_route, activation_fd)
        # Cleanup authority survives damage to a target generation. Resolve
        # an existing stop obligation before validating any new selection.
        tx = self._resume_retirement(retire_idle_mcp, timeout) if self.has_runner else None
        candidate = self._component_generation(version)
        if not candidate["valid"]:
            raise SupervisionError(f"generation missing or invalid: {candidate['binary_path']}")
        target_exe = candidate["binary_path"]
        runner = self.selected_runner_generation()
        if self.has_runner and (runner is None or not runner["valid"]):
            raise SupervisionError(f"runner generation missing or invalid under {self.runner_current_link}")
        if tx is not None:
            if self._image_ref(runner) != tx["runner_selection"]:
                raise SupervisionError("pending activation runner selection changed")
            if self._image_ref(candidate) != tx["target"]:
                if self._image_ref(candidate) != tx["prior"]:
                    raise SupervisionError("resume the pending target or its exact prior generation")
                tx = self._replace_retirement(tx, dict(tx, target=tx["prior"]))

        if self.component == "mcp/termux-orch":
            orch_relay = self.prefix / "var/service/termux-orch-relay/run"
            orch_tunnel = self.prefix / "var/service/termux-orch-tunnel/run"
            if orch_relay.is_file() and orch_tunnel.is_file():
                if self.service_name != "termux-orch-tunnel" or not self.has_runner:
                    raise SupervisionError("activate the shared Orch generation from its runner-backed tunnel")
                if "termux-orch-relay" not in self.companion_services:
                    raise SupervisionError("use --companion-service termux-orch-relay for the shared Orch generation")

        enrolled = [s for s in [self, *self._companions()] if s.is_enrolled()]
        running = []
        for service in enrolled:
            observation = service._wait_past_finish(timeout)
            if observation.get("state") == "stopped":
                continue
            if observation.get("state") != "running" or not observation.get("start_ticks"):
                raise SupervisionError(f"cannot verify state of '{service.service_name}'")
            if service._version_from_exe(observation.get("exe"), service.runner_generations_dir, service.runner_binary) is None:
                family = "runner" if service.has_runner else "component"
                raise SupervisionError(f"'{service.service_name}' is not running this {family}")
            if service.has_runner:
                observation["publishes_health_url"] = service._health_file_stamp() is not None
                observation["component_children"] = service._child_exes_for(observation)
            elif (self.component == "mcp/termux-orch"
                  and service.service_name == "termux-orch-relay"):
                observation["publishes_health_url"] = True
            running.append((service, observation))

        current = self._read_link_version(self.current_link)
        previous = self._read_link_version(self.previous_link)
        selection_changed = current != version
        expected_primary = runner["binary_path"] if runner else target_exe
        if tx is None and not selection_changed and all(
            info["exe"] == (expected_primary if svc is self else target_exe)
            and (not svc.has_runner or svc._runner_matches_selected_component(
                running=info, selected=candidate, child_exes=info.get("component_children"),
            )[0])
            for svc, info in running
        ):
            root = self._orch_state_root(enrolled, running, timeout)
            self._require_compatible_reader(target_exe, root, timeout)
            return self.status(readiness_cmd=readiness)

        runner_changed = any(
            service.has_runner and info["exe"] != expected_primary
            for service, info in running
        )
        reason = None
        if running or tx is not None:
            if busy is not None:
                reason = command_failure(busy, "busy check", "busy")
            elif selection_changed or runner_changed or retire_idle_mcp:
                reason = "busy check required for a running service"
        if reason is not None:
            # A rejected/unknown busy check never publishes the candidate.
            status = self.status(readiness_cmd=readiness)
            status.update(activation_state="pending_activation", deferred_reason=reason)
            return status

        orch_root = self._orch_state_root(enrolled, running, timeout)
        self._require_compatible_reader(target_exe, orch_root, timeout)
        if tx is not None:
            by_name = {service.service_name: service for service in enrolled}
            if any(item["service"] not in by_name for item in tx["running"]):
                raise SupervisionError("pending activation service enrollment changed")
            running = [(by_name[item["service"]], dict(item)) for item in tx["running"]]
        if not running:
            if selection_changed:
                self._select(version, current)
            return self.status(readiness_cmd=readiness)

        # A runner-only reload must not roll back an unrelated MCP generation.
        # On a pending component activation, use the observed old component,
        # not just the historical previous link, as the rollback target.
        observed_versions = set()
        for service, info in running:
            if service.has_runner:
                _, observed = service._runner_matches_selected_component(
                    running=info, selected=candidate, child_exes=info.get("component_children"),
                )
            else:
                observed = service._version_from_exe(info.get("exe"))
            if observed is not None:
                observed_versions.add(observed)
        if len(observed_versions) > 1:
            raise SupervisionError("cannot restart with mixed running component generations")
        prior = tx["prior"]["version"] if tx is not None else (current if selection_changed else next(iter(observed_versions), current))
        prior_previous = tx["previous"] if tx is not None else (previous if prior == current and previous != prior else None)
        if prior is None or not self._component_generation(prior)["valid"]:
            raise SupervisionError("cannot restart without a verified rollback generation")
        self._require_compatible_reader(self._component_generation(prior)["binary_path"],
                                        orch_root, timeout)
        if tx is not None and self._image_ref(self._component_generation(prior)) != tx["prior"]:
            raise SupervisionError("pending rollback image changed")

        # Stop before publishing. A stop failure must not change either link.
        stopping = []
        quiesced = False
        try:
            if retire_idle_mcp and tx is None:
                tx = self._begin_retirement(candidate, self._component_generation(prior), prior_previous,
                                            current, runner, running)
            for service, _ in running:
                stopping.append(service)
                service._stop_service(timeout=timeout, retire_idle_mcp=retire_idle_mcp and service is self)
            quiesced = True
            self._require_compatible_reader(target_exe, orch_root, timeout)
            if selection_changed:
                self._select(version, (tx["previous"] if version == tx["prior"]["version"] else tx["selection"])
                             if tx is not None else current)
            self._start_group(running, target_exe, runner, readiness, timeout, retirement=retire_idle_mcp)
        except BaseException as err:
            try:
                pending = self._read_retirement() if retire_idle_mcp else None
                if quiesced or (pending is not None and pending["stage"] == "retired"):
                    self._restore_group(running, prior, prior_previous, runner, readiness, timeout,
                                        orch_root, retirement=retire_idle_mcp)
                    if runner_changed:
                        raise SupervisionError("shared runner selection changed; original runner not restored")
                elif not retire_idle_mcp:
                    for service in reversed(stopping):
                        if service._inspect_running().get("state") == "stopped":
                            service._stopping_processes = _observe_owned_processes(service._stopping_processes)
                            if service._stopping_processes:
                                raise SupervisionError("owned children remain after failed stop")
                        service._run_sv("up", timeout)
            except BaseException as recovery:
                raise SupervisionError(f"activation failed: {err}; recovery incomplete: {recovery}") from err
            if pending is not None:
                raise SupervisionError(f"activation remains pending: {err}") from err
            if not quiesced:
                raise SupervisionError(f"activation stopped before changing selection: {err}") from err
            outcome = "rolled back" if prior != version else "original component restored"
            raise SupervisionError(f"activation of '{version}' failed ({outcome}): {err}") from err

        return self.status(readiness_cmd=readiness)

    def _restore_group(self, running, prior, previous, runner, readiness, timeout,
                       orch_root, retirement=False) -> None:
        tx = self._read_retirement() if retirement else None
        if tx is not None:
            if (tx["stage"] != "retired" or self._retirement_alive(tx, tx["owner"])
                    or self._retirement_alive(tx, tx["leaf"])):
                raise SupervisionError("cannot start while retirement remains incomplete")
            fsync_dir(self.state_dir)
        if retirement and tx is None:
            raise SupervisionError("failed activation lost its retirement obligation")
        if tx is not None:
            tx = self._replace_retirement(tx, dict(tx, target=tx["prior"]))
        failures = []
        for service, _ in running:
            try:
                service._stop_service(timeout=timeout, force=not retirement,
                                      retire_idle_mcp=retirement and service is self)
            except (SupervisionError, OSError) as err:
                failures.append(f"{service.service_name}: {err}")
        if failures:
            raise SupervisionError("could not drain attempted generation: " + ", ".join(failures))
        restored = self._component_generation(prior)
        if not restored["valid"]:
            raise SupervisionError("rollback generation is no longer valid")
        # The attempted relay may already have written a new schema even
        # though the tunnel/readiness failed. Probe the actual old reader
        # only after draining the attempted group, before moving either link.
        self._require_compatible_reader(restored["binary_path"], orch_root, timeout)
        self._select(prior, previous)
        self._start_group(running, restored["binary_path"], runner, readiness, timeout, retirement=retirement)

    def _select(self, current: str, previous: str | None) -> None:
        if previous is not None and previous != current:
            atomic_symlink(self.previous_link, f"generations/{previous}")
        elif self.previous_link.is_symlink():
            self.previous_link.unlink()
            fsync_dir(self.comp_root)
        atomic_symlink(self.current_link, f"generations/{current}")

    def _start_group(self, running, component_exe, runner, readiness, timeout, retirement=False) -> None:
        # Start the relay before reopening the tunnel to incoming work.
        started = []
        tx = self._read_retirement() if retirement else None
        if tx is not None:
            if (tx["stage"] != "retired" or self._retirement_alive(tx, tx["owner"])
                    or self._retirement_alive(tx, tx["leaf"])):
                raise SupervisionError("cannot start while retirement remains incomplete")
            fsync_dir(self.state_dir)
        for service, before in reversed(running):
            expected = runner["binary_path"] if service.has_runner else component_exe
            info = service._restart_and_verify(
                expected_bin=expected, old_pid=before.get("pid"), old_ticks=before.get("start_ticks"),
                readiness_cmd=readiness if service is self else None, timeout=timeout,
                sv_action="once" if tx is not None and service is self and tx["want"] == "d" else "start",
                require_health_url=before.get("publishes_health_url", False),
            )
            started.append((service, info))
        # A companion failing to start must not erase the group's pending
        # retirement intent. Commit only after every originally-running member.
        for service, info in started:
            if service.has_runner:
                service._write_active_marker(running=info, selected=self.selected_generation(),
                                             runner_selected=runner, retirement=tx if service is self else None)

    def rollback(
        self,
        *,
        busy_check_cmd: list[str] | str | None = None,
        readiness_cmd: list[str] | str | None = None,
        restart_timeout: float = 15.0,
        retire_idle_mcp: bool = False,
    ) -> dict:
        if retire_idle_mcp:
            self._require_idle_retirement_scope()
        with self._activation_lock() as activation_fd, _retirement_interrupts(retire_idle_mcp):
            if self.component == "providers/chatgpt":
                receipt = self._provider_read_marker()
                if receipt and receipt.get("phase") == "pending":
                    raise SupervisionError("resume the exact pending Provider activation pair before rollback")
            pending = self._read_retirement() if self.has_runner else None
            previous = pending["prior"]["version"] if pending is not None else self._read_link_version(self.previous_link)
            if not previous:
                raise SupervisionError(f"no previous generation recorded at {self.previous_link}")
            return self._activate(previous, normalize_command(busy_check_cmd),
                                  normalize_command(readiness_cmd), restart_timeout, activation_fd=activation_fd,
                                  retire_idle_mcp=retire_idle_mcp)

    def _wait_past_finish(self, timeout: float) -> dict:
        deadline = time.monotonic() + timeout
        while True:
            observation = self._inspect_running()
            if observation.get("state") != "finish" or time.monotonic() >= deadline:
                return observation
            time.sleep(0.05)

    def _stop_service(self, *, timeout: float, force: bool = False, retire_idle_mcp: bool = False) -> None:
        before = self._inspect_running()
        if self._proc_reader is None and before.get("state") == "running":
            pid, ticks = before.get("pid"), before.get("start_ticks")
            if not isinstance(pid, int) or not isinstance(ticks, int):
                raise SupervisionError(f"cannot inspect process identity of '{self.service_name}'")
            self._stopping_processes.add((pid, ticks))
            self._stopping_processes = _observe_owned_processes(self._stopping_processes)

        def wait_stopped() -> bool:
            deadline = time.monotonic() + timeout
            while True:
                if self._proc_reader is None:
                    self._stopping_processes = _observe_owned_processes(self._stopping_processes)
                if self._inspect_running().get("state") == "stopped" and not self._stopping_processes:
                    return True
                if time.monotonic() >= deadline:
                    return False
                time.sleep(0.05)

        if retire_idle_mcp:
            self._retire_idle_mcp(timeout)
        self._run_sv("down", timeout)
        if wait_stopped():
            return
        current = self._inspect_running()
        if force and current.get("state") == "running":
            if before.get("state") != "running" or any(
                before.get(key) != current.get(key) for key in ("pid", "start_ticks")
            ):
                raise SupervisionError(f"service incarnation changed while stopping '{self.service_name}'")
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
        old_health = self._health_file_stamp() if self.has_runner or require_health_url else None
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
                if (self.has_runner or require_health_url) and not self._tunnel_ready(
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
    if raw_argv == ["--provider-activation-protocol"]:
        print(PROVIDER_ACTIVATION_PROTOCOL)
        return 0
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
        help="Additional service name sharing the same component generation (e.g. termux-orch-relay)",
    )
    parser.add_argument("--home", type=Path, default=None)
    parser.add_argument("--prefix", type=Path, default=None)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_status = sub.add_parser("status", help="report selected, running, and activation state")
    p_status.add_argument("--readiness-cmd", default=None)

    p_enroll = sub.add_parser("enroll", help="explicitly opt-in and create runit service scripts")
    p_enroll.add_argument("--arg", action="append", default=[])
    p_enroll.add_argument("--env", action="append", default=[], help="KEY=VALUE")

    p_act = sub.add_parser("activate", help="select generation and safely rebind enrolled service")
    p_act.add_argument("version")
    p_act.add_argument("--allow-provider-state-upgrade", action="store_true",
                       help="explicitly authorize the first incompatible Provider state-format transition")
    p_act.add_argument("--provider-rollback-generation", default=None,
                       help="distinct signed compatible rollback image to qualify before the candidate")
    p_act.add_argument("--provider-producer-route", default=None,
                       help="enrolled persistent Core route for the first schema-3 cutoff")
    p_act.add_argument("--start-provider", action="store_true",
                       help="explicitly authorize first start of an enrolled stopped Provider")
    p_rb = sub.add_parser("rollback", help="roll back to previous generation")
    for command in (p_act, p_rb):
        command.add_argument("--busy-check-cmd", default=None)
        command.add_argument("--readiness-cmd", default=None)
        command.add_argument("--timeout", type=float, default=15.0)
        command.add_argument("--retire-idle-mcp", action="store_true",
                             help="close an exact idle MCP runner before generation replacement")

    args = parser.parse_args(norm_argv)
    try:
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
        elif args.cmd == "enroll":
            env_map = {}
            for item in args.env:
                if "=" not in item:
                    raise SupervisionError(f"--env must be KEY=VALUE: {item!r}")
                k, v = item.split("=", 1)
                env_map[k] = v
            res = sup.enroll(exec_args=args.arg, extra_env=env_map)
        else:
            operation = sup.activate if args.cmd == "activate" else sup.rollback
            versions = [args.version] if args.cmd == "activate" else []
            kwargs = ({"allow_provider_state_upgrade": args.allow_provider_state_upgrade,
                       "provider_rollback_generation": args.provider_rollback_generation,
                       "provider_producer_route": args.provider_producer_route,
                       "start_provider": args.start_provider} if args.cmd == "activate" else {})
            res = operation(
                *versions, busy_check_cmd=args.busy_check_cmd,
                readiness_cmd=args.readiness_cmd, restart_timeout=args.timeout,
                retire_idle_mcp=args.retire_idle_mcp, **kwargs,
            )
        print(json.dumps(res, indent=2, sort_keys=True))
        return 0
    except (SupervisionError, OSError, ValueError) as err:
        print(f"runit_service: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
