#!/usr/bin/env python3
"""Synthetic scoped-read product tests; no model, auth, tunnel, or live config.

Usage: scoped_read_root.py CODEX_MCP SHELL_MCP PRIVATE_SCRATCH
The binary inputs must be non-test builds. The shell binary is baseline only.
"""
import base64
import ctypes
import errno
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time

from pinned_read_route import start, start_private_unix

REFERENCE = "/__termux_codex_read_root__"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def run(codex, shell, owner):
    scratch = Path(tempfile.mkdtemp(prefix="s.", dir=owner))
    for child in ("home", "ch", "t", "p", "p/bin", "root", "outside", "root/data"):
        (scratch / child).mkdir(mode=0o700)
    root = scratch / "root"
    outside = scratch / "outside" / "outside.txt"
    outside.write_text("only a synthetic out-of-scope marker")
    a = root / "a.txt"
    b = root / "data/b.txt"
    a.write_bytes("첫 번째 scoped test\n".encode())
    b.write_bytes(b"second scoped test\n")
    canary = root / "unmodified"
    canary.write_text("no forbidden side effects")
    (root / "link").symlink_to(outside)
    (root / "dirlink").symlink_to(outside.parent)
    # Some Android Python builds omit link/mkfifo; use the same libc actions
    # on these synthetic fixture paths, never an operating file.
    libc = ctypes.CDLL(None, use_errno=True)
    special = []
    for name, call in (
        ("hardlink", lambda: libc.link(os.fsencode(outside), os.fsencode(root / "hardlink"))),
        ("pipe", lambda: libc.mkfifo(os.fsencode(root / "pipe"), ctypes.c_uint(0o600))),
    ):
        if call() == 0:
            special.append(name)
        else:
            code = ctypes.get_errno()
            assert code in (errno.EACCES, errno.EPERM), (name, code)
            print(f"kernel refused to create fixture {name}: errno={code}; app case not exercised")
    (root / ".hidden").write_text("synthetic hidden content")
    (root / ".hidden-dir").mkdir()
    (root / ".hidden-dir" / "nested.txt").write_text("synthetic hidden nested content")
    (root / ("invalid" + chr(1))).write_text("synthetic control-character name")
    byte_name = os.fsencode(root) + b"/invalid-utf8-" + bytes([255])
    fd = os.open(byte_name, os.O_CREAT | os.O_WRONLY | os.O_EXCL, 0o600)
    os.close(fd)
    (root / "oversized").write_bytes(b"z" * 65_537)
    (root / "unreadable").write_text("synthetic unreadable file")
    (root / "unreadable").chmod(0o000)
    for name, mode in (("file0400", 0o400), ("file0600", 0o600)):
        path = root / name
        path.write_bytes(name.encode())
        path.chmod(mode)
    for name, mode in (("dir000", 0), ("dir0100", 0o100), ("dir0500", 0o500), ("dir0700", 0o700)):
        path = root / name
        path.mkdir(mode=0o700)
        (path / "known.txt").write_bytes(name.encode())
        path.chmod(mode)
    for attempt in (lambda: (root / "unreadable").read_bytes(),
                    lambda: os.listdir(root / "dir000"), lambda: os.listdir(root / "dir0100")):
        try:
            attempt()
        except PermissionError as error:
            assert error.errno == errno.EACCES
        else:
            raise AssertionError("the OS must deny reading this fixture")
    (root / "binary").write_bytes(b"\xff\x01")
    (root / "escaped").write_bytes(b"\x00" * 65_536)
    over = root / "too-many"
    over.mkdir()
    for i in range(129):
        (over / str(i)).touch()
    wide = root / "too-wide"
    wide.mkdir()
    for i in range(127):
        # Visible valid names whose listed JSON would exceed the 64 KiB budget.
        (wide / (chr(92) * 248 + str(i))).touch()
    env = dict(PATH=os.environ["PATH"], HOME=str(scratch / "home"),
               CODEX_HOME=str(scratch / "ch"), TMPDIR=str(scratch / "t"),
               PREFIX=str(scratch / "p"),
               TERMUX_CODEX_RECEIPT_DIR=str(scratch / "receipts"))
    shutil.copy2(shutil.which("sh"), scratch / "p/bin/sh")
    shell_env = dict(env, TERMUX_SHELL_RECEIPT_DIR=str(scratch / "shell-receipts"))
    scopes = dict(env, TERMUX_CODEX_SCOPED_READ_ROOT=str(root))
    pins = dict(env, TERMUX_CODEX_PINNED_READ_ROOT=str(root),
                TERMUX_CODEX_PINNED_READ_NAME=a.name)
    socket_path = scratch / "t/d"
    ctl = scratch / "ch/app-server-control"
    ctl.mkdir()
    (ctl / "app-server-control.sock").symlink_to("/proc/self/fd/35/d")
    daemon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    daemon.bind(str(socket_path))
    daemon.listen(4)
    daemon.settimeout(.1)
    calls = []
    stop = threading.Event()

    def monitor():
        while not stop.is_set():
            try:
                conn, _ = daemon.accept()
            except TimeoutError:
                continue
            calls.append(1)
            conn.close()

    watcher = threading.Thread(target=monitor, daemon=True)
    watcher.start()

    def read(c, suffix="", kind="fs/readFile", sha=None, fmt=None):
        path = REFERENCE + ("/" + suffix if suffix else "")
        req = {"action": kind, "arguments": {"path": path}}
        if sha is not None:
            req["arguments"]["expected_sha256"] = sha
        if fmt is not None:
            req["format"] = fmt
        return c.tool("codex_call", req)

    def good(res):
        body, err = res
        assert not err, body
        return body["data"]

    def bad(res, allowed, detail=""):
        body, err = res
        assert err and body["error"] in allowed and "data" not in body, body
        assert detail in body.get("detail", ""), body
        return body

    def catalog(c, count):
        res, err = c.tool("codex_catalog")
        assert not err and res["count"] == count, res
        return [a for a in res["actions"] if a.get("kind") == "native"]

    def reject_start(settings):
        p = subprocess.run([codex], env=settings, cwd=scratch, stdin=subprocess.DEVNULL,
                           capture_output=True, timeout=5)
        assert p.returncode != 0 and not p.stdout, (p.returncode, p.stdout)

    try:
        with start(codex, env, scratch) as c:
            static = c.send("tools/list")["tools"]
            assert len(static) == 5 and catalog(c, 10) == []
            bad(read(c, "a.txt"), {"codex_native_not_qualified"})
        with start(codex, pins, scratch) as c:
            assert c.send("tools/list")["tools"] == static
            assert [i["action"] for i in catalog(c, 11)] == ["fs/readFile"]
            data = good(c.tool("codex_call", {"action": "fs/readFile",
                                             "arguments": {"path": str(a)}}))
            assert base64.b64decode(data["dataBase64"], validate=True) == a.read_bytes()
            bad(c.tool("codex_call", {"action": "fs/readFile", "arguments": {"path": str(b)}}),
                {"codex_native_authority_denied"})
        for settings in (dict(scopes, **{k: v for k, v in pins.items() if k not in env}),
                         dict(scopes, TERMUX_CODEX_NATIVE_MODE="candidate-full"),
                         dict(scopes, TERMUX_CODEX_SCOPED_READ_ROOT=str(root / "dirlink")),
                         dict(scopes, TERMUX_CODEX_SCOPED_READ_ROOT=str(a))):
            reject_start(settings)
        # Named profile is structurally valid but does not own the startup root.
        (scratch / "home/.local/share/codex/manager/profiles/other/home").mkdir(parents=True)
        for transport in (start, start_private_unix):
            with transport(codex, scopes, scratch) as c:
                assert c.send("tools/list")["tools"] == static
                native = catalog(c, 13)
                assert {i["action"] for i in native} == {"fs/readFile", "fs/readDirectory", "fs/getMetadata"}
                assert all(i["reference"]["path"] == REFERENCE for i in native)
                read_entry = next(i for i in native if i["action"] == "fs/readFile")
                assert "expected_sha256" in read_entry["inputSchema"]["properties"]
                root_names = {e["fileName"] for e in good(read(c, kind="fs/readDirectory"))["entries"]}
                assert {"a.txt", "data", "binary", "escaped"} <= root_names
                assert not {"link", "dirlink", "hardlink", "pipe", "oversized", ".hidden",
                            ".hidden-dir", "invalid" + chr(1)} & root_names
                assert not any(name.startswith("invalid-utf8") for name in root_names)
                for p in (".hidden", ".hidden-dir/nested.txt", "invalid" + chr(1)):
                    for kind in ("fs/readFile", "fs/getMetadata", "fs/readDirectory"):
                        bad(read(c, p, kind), {"codex_native_authority_denied"})
                assert good(read(c, "data", "fs/readDirectory"))["entries"] == [
                    {"fileName": "b.txt", "isDirectory": False, "isFile": True}]
                file_meta = good(read(c, "a.txt", "fs/getMetadata"))
                dir_meta = good(read(c, "data", "fs/getMetadata"))
                assert file_meta["isFile"] and not file_meta["isDirectory"]
                assert file_meta["sizeBytes"] == a.stat().st_size
                assert dir_meta["isDirectory"] and not dir_meta["isFile"]
                assert dir_meta["sizeBytes"] is None
                for meta in (file_meta, dir_meta):
                    assert set(meta) == {"sizeBytes", "isFile", "isDirectory", "isSymlink",
                                         "createdAtMs", "modifiedAtMs"}
                    assert meta["isSymlink"] is False
                    assert type(meta["createdAtMs"]) is int and type(meta["modifiedAtMs"]) is int
                for p in ("a.txt", "data/b.txt"):
                    raw = (root / p).read_bytes()
                    assert good(read(c, p, sha=digest(raw), fmt="text")) == {"text":raw.decode()}
                    assert good(read(c, p, sha=digest(raw))) == {"dataBase64":base64.b64encode(raw).decode()}
                unavailable = bad(read(c, "missing"), {"codex_native_read_failed"})
                assert unavailable["detail"] == "scoped object unavailable"
                for p in ("unreadable", "dir000", "dir0100"):
                    for kind in ("fs/readFile", "fs/getMetadata", "fs/readDirectory"):
                        assert bad(read(c, p, kind), {"codex_native_read_failed"}) == unavailable
                    assert p not in root_names
                for p in ("file0400", "file0600"):
                    assert p in root_names
                    assert good(read(c, p, sha=digest(p.encode()), fmt="text")) == {"text": p}
                    assert good(read(c, p, "fs/getMetadata"))["sizeBytes"] == len(p)
                for p in ("dir0500", "dir0700"):
                    assert p in root_names
                    assert good(read(c, p, "fs/getMetadata"))["sizeBytes"] is None
                    assert good(read(c, p, "fs/readDirectory"))["entries"] == [
                        {"fileName": "known.txt", "isDirectory": False, "isFile": True}]
                # Listing/stat of the unreadable directory is denied. Traversal
                # to an already known readable child still uses the OS search
                # permission; this is not a new ancestor-read policy.
                assert bad(read(c, "dir000/known.txt"), {"codex_native_read_failed"}) == unavailable
                assert good(read(c, "dir0100/known.txt", fmt="text")) == {"text": "dir0100"}
                print(f"{transport.__name__}: mode/read-authorization matrix and separate search PASS",
                      flush=True)
                for p in ["link", "dirlink/outside.txt", "oversized", "missing", *special]:
                    for kind in ("fs/readFile", "fs/getMetadata", "fs/readDirectory"):
                        assert bad(read(c, p, kind), {"codex_native_read_failed"}) == unavailable
                for p in ("../outside/outside.txt", "data/../a.txt", "data//b.txt", "data/./b.txt"):
                    bad(read(c, p), {"codex_native_authority_denied", "codex_native_arguments_invalid"})
                for p in (str(a), str(outside), REFERENCE + "-other/a.txt"):
                    bad(c.tool("codex_call", {"action":"fs/readFile","arguments":{"path":p}}),
                        {"codex_native_authority_denied"})
                bad(c.tool("codex_call", {"action":"fs/readFile","profile":"other",
                                        "arguments":{"path":REFERENCE+"/a.txt"}}),
                    {"codex_native_authority_denied"})
                bad(read(c, "too-many", "fs/readDirectory"), {"codex_native_read_failed"}, "entry budget")
                bad(read(c, "too-wide", "fs/readDirectory"), {"codex_native_read_failed"}, "response budget")
                bad(read(c, "binary", fmt="text"), {"codex_native_read_failed"}, "not UTF-8")
                extreme = (root / "escaped").read_bytes()
                payload, err = read(c, "escaped", fmt="text", sha=digest(extreme))
                assert not err and digest(payload["data"]["text"].encode()) == digest(extreme)
                assert c.last_wire_bytes <= 512 * 1024
                print(f"{transport.__name__}: escape-heavy 65536 bytes, exact hash, wire={c.last_wire_bytes}", flush=True)
                bad(read(c, "a.txt", sha="0"*64), {"codex_native_read_failed"}, "does not match")
                bad(read(c, "a.txt", sha="BAD"), {"codex_native_arguments_invalid"})
                prior = a.read_bytes()
                a.write_bytes(prior + b"fixture operator changed content\n")
                bad(read(c, "a.txt", sha=digest(prior)), {"codex_native_read_failed"}, "does not match")
                assert good(read(c, "a.txt", fmt="text"))["text"].encode() == a.read_bytes()
                a.write_bytes(prior)
                for i, (action, args) in enumerate((
                    ("command/exec", {"command":["/system/bin/true"],"cwd":str(root),"processId":"x","timeoutMs":100,"outputBytesCap":64}),
                    ("command/exec/terminate", {"processId":"x"}),
                    ("fs/writeFile", {"path":REFERENCE+"/unmodified","dataBase64":"eA=="}),
                    ("fs/createDirectory", {"path":REFERENCE+"/never-created"}),
                    ("fs/copy", {"sourcePath":REFERENCE+"/a.txt","destinationPath":REFERENCE+"/never-created"}),
                    ("fs/remove", {"path":REFERENCE+"/unmodified"}),
                )):
                    req = {"action":action,"arguments":args,"call_id":f"negative-{i}","intent":"fresh"}
                    if action.endswith("/terminate"):
                        req["original_call_id"] = "no-origin"
                    bad(c.tool("codex_call",req), {"codex_native_route_denied"})
                    bad(c.tool("codex_mutate",req), {"codex_native_not_qualified"})
                root.chmod(0o755)
                bad(read(c, "a.txt"), {"codex_native_authority_denied"})
                root.chmod(0o700)
                print(f"{transport.__name__}: scoped 3; exact sha, boundaries, output, profile, no mutation PASS", flush=True)
        assert not calls and not (scratch / "receipts").exists()
        assert not (root / "never-created").exists() and canary.read_text() == "no forbidden side effects"
        print(f"negative controls: daemon_connections=0 receipts=0 file_effects=0 actual_special_nodes={special}", flush=True)

        # Paired local stdio only. Count request+response JSON payload bytes of
        # the same two known files, excluding one-time connect/catalog work.
        def benchmark_call(c, name, args):
            before = c.sent
            raw = json.dumps({"jsonrpc":"2.0","method":"tools/call",
                              "params":{"name":name,"arguments":args},"id":before+1}).encode()
            body, err = c.tool(name,args)
            assert not err, body
            return body, len(raw) + c.last_wire_bytes

        metrics = {"scoped_two_direct": [], "existing_shell_batch": [], "scoped_discover_meta_two_reads": []}
        expected = a.read_bytes() + b.read_bytes()
        with start(codex, scopes, scratch) as scoped, start(shell, shell_env, scratch) as legacy:
            def new():
                data, wire = b"", 0
                for filename in ("a.txt","data/b.txt"):
                    result, width = benchmark_call(scoped,"codex_call",
                        {"action":"fs/readFile","format":"text","arguments":{"path":REFERENCE+"/"+filename}})
                    data += result["data"]["text"].encode();wire += width
                return data, wire
            def scoped_complete():
                total = 0
                def query(action, path):
                    nonlocal total
                    res, width = benchmark_call(scoped, "codex_call",
                        {"action":action,"arguments":{"path":path}})
                    total += width
                    return res["data"]
                initial = query("fs/readDirectory", REFERENCE)["entries"]
                assert {"a.txt", "data"} <= {entry["fileName"] for entry in initial}
                child = query("fs/readDirectory", REFERENCE+"/data")["entries"]
                assert {entry["fileName"] for entry in child} == {"b.txt"}
                data = []
                for p in ("a.txt", "data/b.txt"):
                    meta = query("fs/getMetadata", REFERENCE+"/"+p)
                    result = base64.b64decode(query("fs/readFile", REFERENCE+"/"+p)["dataBase64"], validate=True)
                    assert meta["sizeBytes"] == len(result)
                    data.append(result)
                return b"".join(data), total
            def old(i):
                command = "cat -- " + " ".join(shlex.quote(str(p)) for p in (a,b))
                result, wire = benchmark_call(legacy,"termux_shell",
                    {"command":command,"cwd":str(root),"timeout_ms":5000,"intent":"fresh","call_id":f"read-fixture-{i}"})
                assert result["exit_code"] == 0, result
                return result["stdout"].encode(), wire
            for i in range(12):
                work = [("scoped_two_direct",new),("existing_shell_batch",lambda:old(i))]
                if i % 2:
                    work.reverse()
                work.append(("scoped_discover_meta_two_reads", scoped_complete))
                if i % 3 == 0:
                    work.insert(0, work.pop())
                for key, f in work:
                    start_ns = time.monotonic_ns()
                    data, wire = f()
                    elapsed = (time.monotonic_ns() - start_ns) / 1e6
                    assert data == expected
                    metrics[key].append((wire,elapsed))
        for key, rows in metrics.items():
            ms = sorted(t for _,t in rows)
            print(json.dumps({"route":key,"samples":len(rows),
                "mcp_calls":{"scoped_two_direct":2,"existing_shell_batch":1,"scoped_discover_meta_two_reads":6}[key],
                "shell_calls":int(key=="existing_shell_batch"),
                "wire_bytes_median":statistics.median(x for x,_ in rows),
                "wall_ms_median":round(statistics.median(ms),3),"wall_ms_max":round(max(ms),3),
                "sha256":digest(expected)},sort_keys=True))
        assert not calls and not (scratch / "receipts").exists()
    finally:
        stop.set()
        watcher.join(1)
        daemon.close()


if __name__ == "__main__":
    os.umask(0o077)
    run(*(Path(p).resolve() for p in sys.argv[1:]))
