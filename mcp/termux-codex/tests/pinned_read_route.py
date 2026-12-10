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
        c.send("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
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



def check_private_unix(binary, env, root, sample, tools):
    """Exercise the real local HTTP receiver, without registering a connector."""
    listen = root / "read.sock"
    child = subprocess.Popen([binary, "--unix-socket", str(listen)], env=env, cwd=root,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=subprocess.PIPE)

    class UnixHttp(http.client.HTTPConnection):
        def connect(self):
            self.sock = socket.socket(socket.AF_UNIX)
            self.sock.settimeout(3)
            self.sock.connect(str(listen))

    def rpc(n, method, params=None):
        req = {"jsonrpc": "2.0", "id": n, "method": method}
        if params is not None:
            req["params"] = params
        c = UnixHttp("localhost", timeout=3)
        try:
            c.request("POST", "/mcp", json.dumps(req), {"Content-Type": "application/json"})
            response = c.getresponse()
            assert response.status == 200, response.status
            result = json.load(response)
            assert result["id"] == n and "error" not in result, result
            return result["result"]
        finally:
            c.close()

    try:
        until = time.monotonic() + 3
        while not listen.is_socket():
            assert child.poll() is None and time.monotonic() < until
            time.sleep(0.01)
        rpc(1, "initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                              "clientInfo": {"name": "private-unix", "version": "0.1"}})
        assert rpc(2, "tools/list")["tools"] == tools
        started = time.monotonic()
        r = rpc(3, "tools/call", {"name": "codex_call", "arguments":
                {"action": "fs/readFile", "arguments": {"path": str(sample)}}})
        assert not r["isError"], r
        body = r.get("structuredContent") or json.loads(r["content"][0]["text"])
        assert base64.b64decode(body["data"]["dataBase64"], validate=True) == PAYLOAD
        print("private_unix_http_read", json.dumps({"http_status": 200, "bytes": len(PAYLOAD),
              "mcp_tools_calls": 1, "model_turns": 0, "termuxshell_fallbacks": 0,
              "local_ms": round((time.monotonic() - started) * 1000, 1)}, separators=(",", ":")))
    finally:
        child.terminate()
        try:
            child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=5)
        child.stderr.close()
        listen.unlink(missing_ok=True)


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
            assert after.send("tools/list")["tools"] == tools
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
        check_private_unix(new, armed, root, sample, tools)
        assert not daemon.exists() and not (root / "codex-receipts").exists()
        print("workflow_results", json.dumps(counters, separators=(",", ":")))
        print("daemon_rpc=0 codex_read_receipts=0 static_tools_unchanged=5 hosted_calls=0")
    print("isolated_workload_removed", not root.exists())


if __name__ == "__main__":
    if len(sys.argv) != 5:
        raise SystemExit("usage: pinned_read_route.py FROZEN_CODEX CANDIDATE_CODEX FROZEN_SHELL PRIVATE_SCRATCH")
    main(*sys.argv[1:])

