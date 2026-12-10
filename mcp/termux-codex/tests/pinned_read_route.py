#!/usr/bin/env python3
"""Paired real stdio workload; no daemon, auth, tunnel or hosted model."""
import base64
import contextlib
import http.client
import json
import os
import select
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

EXACT = ["codex_status", "codex_threads", "codex_turn", "codex_catalog", "codex_call"]
MAX = 65536
PAYLOAD = b"artifact: isolated_codex_0175\nmethod: exact_file\nresult: ok\n"


class Client:
    def __init__(self, child):
        self.child = child
        self.sent = 0
        self.tool_calls = 0

    def send(self, method, params=None, notification=False):
        obj = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            obj["params"] = params
        if not notification:
            self.sent += 1
            obj["id"] = self.sent
        self.child.stdin.write((json.dumps(obj) + "\n").encode())
        self.child.stdin.flush()
        if notification:
            return None
        assert select.select([self.child.stdout], [], [], 5)[0], obj
        line = self.child.stdout.readline()
        assert line, ("empty reply", obj, self.child.poll())
        self.last_wire_bytes = len(line.rstrip(b'\n'))
        reply = json.loads(line)
        assert reply.get("id") == obj["id"] and not reply.get("error"), reply
        return reply["result"]

    def tool(self, name, args=None):
        self.tool_calls += 1
        msg = self.send("tools/call", {"name": name, "arguments": args or {}})
        body = msg.get("structuredContent")
        if body is None:
            body = json.loads(msg["content"][0]["text"])
        return body, msg["isError"]


@contextlib.contextmanager
def start(binary, env, root):
    p = subprocess.Popen([binary], env=env, cwd=root, stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0)
    c = Client(p)
    try:
        c.init = c.send("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                              "clientInfo": {"name": "isolated-pinned", "version": "0.1"}})
        c.send("notifications/initialized", notification=True)
        yield c
    finally:
        p.stdin.close()
        try:
            rc = p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
            raise
        err = p.stderr.read().decode()
        p.stderr.close()
        p.stdout.close()
        assert not rc, (binary, rc, err)


def call_read(c, path, profile=None):
    req = {"action": "fs/readFile", "arguments": {"path": str(path)}}
    if profile:
        req["profile"] = profile
    return c.tool("codex_call", req)


def inspect_fd(pid, target):
    """Corroborate the serving worker's own descriptor, not just output bytes."""
    proc = Path(f"/proc/{pid}/fd")
    obj = target.stat()
    try:
        candidates = []
        for item in proc.iterdir():
            try:
                if Path(os.readlink(item)) == target:
                    st = item.stat()
                    candidates.append((item.name, st.st_dev == obj.st_dev and st.st_ino == obj.st_ino))
            except FileNotFoundError:
                pass
    except PermissionError:
        return None
    assert len(candidates) == 1 and candidates[0][1], candidates
    return candidates[0][0]



@contextlib.contextmanager
def start_private_unix(binary, env, root):
    """The real local HTTP receiver, without registering a connector."""
    listen = root / "read.sock"
    child = subprocess.Popen([binary, "--unix-socket", str(listen)], env=env, cwd=root,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.PIPE)

    class UnixHttp(http.client.HTTPConnection):
        def connect(self):
            self.sock = socket.socket(socket.AF_UNIX)
            self.sock.settimeout(3)
            self.sock.connect(str(listen))

    class UnixClient(Client):
        def send(self, method, params=None, notification=False):
            req = {"jsonrpc": "2.0", "method": method}
            if params is not None:
                req["params"] = params
            if not notification:
                self.sent += 1
                req["id"] = self.sent
            c = UnixHttp("localhost", timeout=3)
            try:
                c.request("POST", "/mcp", json.dumps(req), {"Content-Type": "application/json"})
                response = c.getresponse()
                if notification:
                    assert response.status in (202, 204), response.status
                    return None
                assert response.status == 200, response.status
                wire = response.read()
                self.last_wire_bytes = len(wire)
                result = json.loads(wire)
                assert result["id"] == req["id"] and "error" not in result, result
                return result["result"]
            finally:
                c.close()

    try:
        until = time.monotonic() + 3
        while not listen.is_socket():
            assert child.poll() is None and time.monotonic() < until
            time.sleep(0.01)
        c = UnixClient(child)
        c.init = c.send("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                       "clientInfo": {"name": "private-unix", "version": "0.1"}})
        yield c
    finally:
        if child.poll() is None:
            child.terminate()
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)
        child.stderr.close()
        listen.unlink(missing_ok=True)


def check_static_change(old, new):
    assert [t["name"] for t in new] == EXACT
    assert old[:-1] == new[:-1]
    previous, current = old[-1], new[-1]
    assert previous["annotations"] == current["annotations"]
    schema = json.loads(json.dumps(current["inputSchema"]))
    assert schema["properties"].pop("format")["enum"] == ["base64", "text"]
    assert schema == previous["inputSchema"]
    for cue in ['fs/readFile', '<approved reference>', 'codex_catalog', 'No Shell',
                'model turn', 'read receipt', 'format="text"']:
        assert cue in current["description"], current
    assert all(t["annotations"]["readOnlyHint"] is True for t in new)


def check_private_unix(binary, env, root, sample, tools):
    with start_private_unix(binary, env, root) as c:
        assert c.send("tools/list")["tools"] == tools
        started = time.monotonic()
        body, err = call_read(c, sample)
        assert not err, body
        assert base64.b64decode(body["data"]["dataBase64"], validate=True) == PAYLOAD
        print("private_unix_http_read", json.dumps({"http_status": 200, "bytes": len(PAYLOAD),
              "mcp_tools_calls": 1, "model_turns": 0, "termuxshell_fallbacks": 0,
              "local_ms": round((time.monotonic() - started) * 1000, 1)}, separators=(",", ":")))


def exercise_presentation(label, start_worker, binary, env, armed, root, sample, tools):
    alias = "/__termux_codex_pinned__/fixture-proof"
    synthetic = "증거 파일: 한글 본문입니다.\n"
    raw = synthetic.encode()

    def read(c, path, fmt=None, **inner):
        request = {"action": "fs/readFile", "arguments": {"path": str(path), **inner}}
        if fmt is not None:
            request["format"] = fmt
        return c.tool("codex_call", request)

    def native_entry(c):
        catalog, err = c.tool("codex_catalog")
        assert not err, catalog
        assert str(sample) not in json.dumps(catalog) and sample.name not in json.dumps(catalog)
        items = [item for item in catalog["actions"] if item.get("kind") == "native"]
        assert len(items) <= 1
        return items[0] if items else None

    def error(result, code, reason=""):
        body, bad = result
        assert bad and body["error"] == code and reason in body.get("detail", ""), body
        assert "data" not in body

    def descriptor(c):
        listed = c.send("tools/list")["tools"]
        assert listed == tools
        assert c.init["capabilities"]["tools"] == {"listChanged": False}
        assert alias not in json.dumps(listed) and str(sample) not in json.dumps(listed)

    sample.write_bytes(raw)
    with start_worker(binary, env, root) as c:
        descriptor(c)
        assert native_entry(c) is None
        error(read(c, alias, "text"), "codex_native_not_qualified")
    with start_worker(binary, armed, root) as c:
        descriptor(c)
        assert "reference" not in native_entry(c)
        error(read(c, alias, "text"), "codex_native_authority_denied")
        result, err = read(c, sample)
        assert not err and result["data"] == {"dataBase64": base64.b64encode(raw).decode()}

    disclosed = dict(armed, TERMUX_CODEX_PINNED_READ_REFERENCE="fixture-proof")
    with start_worker(binary, disclosed, root) as c:
        descriptor(c)
        item = native_entry(c)
        assert item["reference"] == {"path": alias}
        assert item["inputSchema"]["properties"] == {"path": {"pattern": "^/", "type": "string"}}
        assert item["requires_inference"] is False
        data, err = read(c, item["reference"]["path"], "text")
        assert not err and data["data"] == {"text": synthetic}, data
        default, err = read(c, alias)
        assert not err and default["data"] == {"dataBase64": base64.b64encode(raw).decode()}
        explicit, err = read(c, alias, "base64")
        assert not err and explicit == default
        error(read(c, alias, None, format="text"), "codex_native_arguments_invalid")
        error(read(c, alias, "json"), "codex_native_arguments_invalid")
        error(c.tool("codex_call", {"action": "account_usage", "format": "text"}),
              "codex_call_arguments_invalid")
        error(read(c, sample.parent / "unapproved.txt", "text"), "codex_native_authority_denied")
        error(read(c, "/__termux_codex_pinned__/unapproved", "text"), "codex_native_authority_denied")

        # Controlled file changes retain the SAME inode until the final rename.
        original = sample.stat().st_ino
        sample.write_bytes(b"\xff\x80\x00")
        error(read(c, alias, "text"), "codex_native_read_failed", "use format=base64")
        binary, err = read(c, alias)
        assert not err and binary["data"] == {"dataBase64": "/4AA"}
        sample.write_bytes(b"\\" * MAX)
        maximum, err = read(c, alias, "text")
        quoted_bytes = c.last_wire_bytes
        assert not err and len(maximum["data"]["text"]) == MAX
        assert MAX < quoted_bytes < 512 * 1024
        sample.write_bytes(b"X" * (MAX + 1))
        assert sample.stat().st_ino == original
        error(read(c, alias, "text"), "codex_native_read_failed", "65536-byte read limit")
        error(read(c, alias), "codex_native_read_failed", "65536-byte read limit")
        assert "reference" not in native_entry(c)

        sample.write_bytes(raw)
        replace = sample.with_name("replacement.tmp")
        replace.write_bytes(b"ordinary new version\n")
        os.replace(replace, sample)
        assert sample.stat().st_ino != original
        error(read(c, alias, "text"), "codex_native_read_failed", "single-link regular file")
        error(read(c, sample), "codex_native_read_failed", "single-link regular file")
        assert "reference" not in native_entry(c)

    print("presentation_verified", json.dumps({"transport": label, "static_tools": 5,
          "readOnlyHints_preserved": True, "listChanged": False, "reference_only_in_catalog": True,
          "korean_text_only": True, "base64_default_unchanged": True, "non_utf8_denied": True,
          "canonical_arguments_unchanged": True, "quoted_exact_65536_wire_bytes": quoted_bytes,
          "65537_pre_read_denied": True, "unapproved_denied": True, "atomic_replace_denied": True},
          separators=(",", ":")))


def main(old, new, shell, scratch):
    prefix = os.environ.get("PREFIX", "/usr")
    cat = shutil.which("cat", path=os.path.join(prefix, "bin"))
    assert cat and Path(cat).is_absolute()
    with tempfile.TemporaryDirectory(prefix="pinned-route-", dir=scratch) as tmp:
        root = Path(tmp).resolve()
        for sub in ("home", "selected", "tmp", "workspace"):
            (root / sub).mkdir(mode=0o700)
        workspace = root / "workspace"
        sample = workspace / "evidence.txt"
        other = workspace / "unapproved.txt"
        large = workspace / "large.txt"
        sample.write_bytes(PAYLOAD)
        other.write_bytes(b"synthetic comparison only\n")
        large.write_bytes(b"L" * (MAX + 1))
        daemon = root / "selected" / "app-server-control" / "app-server-control.sock"
        env = {"HOME": str(root / "home"), "CODEX_HOME": str(root / "selected"),
               "TMPDIR": str(root / "tmp"), "PREFIX": prefix, "PATH": prefix + "/bin:/system/bin",
               "TERMUX_CODEX_RECEIPT_DIR": str(root / "codex-receipts"),
               "TERMUX_SHELL_RECEIPT_DIR": str(root / "shell-receipts")}
        armed = dict(env, TERMUX_CODEX_PINNED_READ_ROOT=str(workspace),
                     TERMUX_CODEX_PINNED_READ_NAME=sample.name)
        counters = {}

        with start(old, env, root) as before, start(shell, env, root) as legacy:
            tools = before.send("tools/list")["tools"]
            assert [t["name"] for t in tools] == EXACT
            old_start = time.monotonic()
            rejected, is_error = call_read(before, sample)
            assert is_error and rejected["error"] == "codex_native_not_qualified", rejected
            fallback, is_error = legacy.tool("termux_shell", {
                "call_id": "isolated-single-evidence-read", "intent": "fresh", "cwd": str(workspace),
                "timeout_ms": 2000, "command": f"{shlex.quote(cat)} -- {shlex.quote(str(sample))}",
            })
            assert not is_error and fallback["exit_code"] == 0 and fallback["executed"], fallback
            assert fallback["stdout"].encode() == PAYLOAD
            counters["old_probe_then_fallback"] = {
                "mcp_tools_calls": before.tool_calls + legacy.tool_calls, "model_turns": 0,
                "termuxshell_fallbacks": legacy.tool_calls,
                "local_ms": round((time.monotonic() - old_start) * 1000, 1),
            }

        with start(new, env, root) as default:
            catalog, err = default.tool("codex_catalog")
            assert not err and catalog["count"] == 10
            denied, err = call_read(default, sample)
            assert err and denied["error"] == "codex_native_not_qualified"

        with start(new, armed, root) as after:
            updated_tools = after.send("tools/list")["tools"]
            check_static_change(tools, updated_tools)
            catalog, err = after.tool("codex_catalog")
            actions = [action for action in catalog["actions"] if action.get("kind") == "native"]
            assert not err and catalog["count"] == 11 and len(actions) == 1, catalog
            action = actions[0]
            assert (action["action"], action["tool"], action["backend"], action["maxBytes"],
                    action["requires_inference"]) == ("fs/readFile", "codex_call",
                    "local_pinned_file", MAX, False), action
            fd = inspect_fd(after.child.pid, sample)
            mark = after.tool_calls
            local_start = time.monotonic()
            item, err = call_read(after, sample)
            counters["new_direct"] = {"mcp_tools_calls": after.tool_calls - mark,
                 "model_turns": 0, "termuxshell_fallbacks": 0,
                 "local_ms": round((time.monotonic() - local_start) * 1000, 1)}
            assert not err and item["action"] == "fs/readFile"
            assert base64.b64decode(item["data"]["dataBase64"], validate=True) == PAYLOAD
            repeated, err = call_read(after, sample)
            assert not err and repeated == item and inspect_fd(after.child.pid, sample) == fd
            neither, err = call_read(after, other)
            assert err and neither["error"] == "codex_native_authority_denied"
            wrong_profile, err = call_read(after, sample, "home")
            assert err and wrong_profile["error"] == "codex_native_authority_denied"
            other_action, err = after.tool("codex_call",
                {"action": "fs/getMetadata", "arguments": {"path": str(sample)}})
            assert err and other_action["error"] == "codex_native_not_qualified"
            mutable, err = after.tool("codex_mutate", {"action": "fs/remove",
                "arguments": {"path": str(sample)}, "call_id": "blocked", "intent": "fresh"})
            assert err and mutable["error"] == "codex_native_not_qualified"
            assert sample.read_bytes() == PAYLOAD
            # Exercise the same approved object's normal size limit after startup.
            sample.write_bytes(b"x" * MAX)
            exact_cap, err = call_read(after, sample)
            assert not err and len(base64.b64decode(exact_cap["data"]["dataBase64"])) == MAX
            sample.write_bytes(b"x" * (MAX + 1))
            oversized, err = call_read(after, sample)
            assert err and oversized["error"] == "codex_native_read_failed"
            assert "65536-byte read limit" in oversized["detail"]
            print("approved_read_response", json.dumps(item, separators=(",", ":")))
            print("stdio_approved_fd_pinned", fd is not None, "profile_and_path_denials=2",
                  "other_actions_unavailable=2", "approved_max_bytes=65536", "next_byte_refused=true")

        for label, bad_env in [
            ("configured_oversize", dict(armed, TERMUX_CODEX_PINNED_READ_NAME=large.name)),
            ("partial_configuration", dict(env, TERMUX_CODEX_PINNED_READ_ROOT=str(workspace))),
        ]:
            bad = subprocess.run([new], env=bad_env, cwd=root, input=b"",
                                 capture_output=True, timeout=5)
            assert bad.returncode == 1 and b"startup error" in bad.stderr and not bad.stdout, bad
            print(label, bad.stderr.decode().strip())

        sample.write_bytes(PAYLOAD)
        check_private_unix(new, armed, root, sample, updated_tools)
        for label, launch in [("stdio", start), ("unix_http", start_private_unix)]:
            exercise_presentation(label, launch, new, env, armed, root, sample, updated_tools)

        for broken in (
            dict(env, TERMUX_CODEX_PINNED_READ_REFERENCE="reference-only"),
            dict(armed, TERMUX_CODEX_PINNED_READ_REFERENCE="contains/slash"),
        ):
            refused = subprocess.run([new], env=broken, cwd=root,
                    input=b"", capture_output=True, timeout=5)
            assert refused.returncode == 1 and not refused.stdout and b"reference" in refused.stderr
        print("reference_without_approval_and_non_label_denied=true")
        assert not daemon.exists() and not (root / "codex-receipts").exists()
        print("workflow_results", json.dumps(counters, separators=(",", ":")))
        print("daemon_rpc=0 codex_read_receipts=0 static_tools_unchanged=5 hosted_calls=0")
    print("isolated_workload_removed", not root.exists())


if __name__ == "__main__":
    if len(sys.argv) != 5:
        raise SystemExit("usage: pinned_read_route.py FROZEN_CODEX CANDIDATE_CODEX FROZEN_SHELL PRIVATE_SCRATCH")
    main(*sys.argv[1:])

