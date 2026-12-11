"""Isolated positive attach probe; pass native Codex 0.174 and candidate codex-ext.

No account or model call. The real app-server uses a loopback Control/Responses
fixture. A recorder stands in for the interactive TUI. Ordinary CI also runs
the Rust route/readback and refreshed-pending tests without a native binary.
"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def exercise(native, ext, root, overlay_shape):
    home, tmp, cwd = (root / name for name in ("home", "tmp", "work"))
    canonical = home / ".codex"
    state = home / ".local/state/codex/providers/chatgpt"
    control = canonical / "app-server-control"
    for directory in (tmp, cwd, state, control):
        directory.mkdir(parents=True)
    fixture = state / "control.token"
    fixture.write_text("disposable-loopback-fixture-with-no-real-authority")
    fixture.chmod(0o600)
    core = None
    posts = []
    binds = []
    pending = False

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data, content_type="application/json"):
            if not isinstance(data, bytes):
                data = json.dumps(data).encode()
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def binding(self):
            return {"state": "ok", "chat_id": "fixture-chat", "binding": {
                "account": "fixture", "project": None, "current_node": "head",
                "pending_lane": "fixture-pending" if pending else None, "core": core}}

        def do_GET(self):
            if self.path not in ("/control/chats/fixture-chat?limit=5",
                                 "/control/chats/fixture-chat?limit=1"):
                self.send_error(404)
                return
            self.reply(self.binding())

        def do_PUT(self):
            nonlocal core
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            if (self.path != "/control/chats/fixture-chat/binding" or core is not None
                    or body["expected"] != {"account": "fixture", "project": None,
                                             "head": "head", "core": None}):
                self.send_error(409)
                return
            core = body["core"]
            binds.append(core)
            self.reply(self.binding())

        def do_POST(self):
            self.rfile.read(int(self.headers.get("Content-Length", 0)))
            if self.path != "/v1/responses":
                self.send_error(404)
                return
            posts.append(self.path)
            events = [
                {"type": "response.created", "response": {"id": "resp_fixture"}},
                {"type": "response.completed", "response": {"id": "resp_fixture",
                 "status": "completed", "output": [], "usage": {
                     "input_tokens": 0, "output_tokens": 0, "total_tokens": 0}}},
            ]
            self.reply("".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n"
                               for e in events).encode(), "text/event-stream")

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as http:
        thread = threading.Thread(target=http.serve_forever, daemon=True)
        thread.start()
        origin = f"http://127.0.0.1:{http.server_port}"
        config = f"""model_provider = "chatgpt_desktop"
model = "fixture-local"
[model_providers.chatgpt_desktop]
name = "Loopback fixture"
base_url = "{origin}/v1"
wire_api = "responses"
requires_openai_auth = false
supports_websockets = false
request_max_retries = 0
stream_max_retries = 0
"""
        profile = canonical / "chatgpt.config.toml"
        overlay = {
            "complete": config,
            "inherit_provider_and_table": 'model = "fixture-local"\n',
            "inherit_endpoint": ('model_provider = "chatgpt_desktop"\n'
                                 'model = "fixture-local"\n'),
        }[overlay_shape]
        profile.write_text(overlay)
        base_config = canonical / "config.toml"
        base_config.write_text(config)
        argv = root / "argv"
        recorder = root / "recorder"
        recorder.write_text(f"#!{shutil.which('sh')}\n" +
                            "printf '%s|%s\\n' \"${CODEX_HOME:-DEFAULT}\" \"$*\" >>\"$FIXTURE_ARGV\"\n")
        recorder.chmod(0o700)
        env = {"HOME": str(home), "CODEX_HOME": str(canonical), "TMPDIR": str(tmp),
               "PATH": os.environ["PATH"], "XDG_CACHE_HOME": str(root/"cache"),
               "XDG_CONFIG_HOME": str(root/"config"), "LANG": "C",
               "CHATGPT_PROVIDER_URL": origin, "FIXTURE_ARGV": str(argv),
               "CODEX_EXT_CODEX_BIN": str(recorder),
               "HTTPS_PROXY": "http://127.0.0.1:1", "HTTP_PROXY": "http://127.0.0.1:1",
               "ALL_PROXY": "http://127.0.0.1:1", "NO_PROXY": "127.0.0.1,localhost"}
        # The Termux native distribution expects the Wrapper's two directory FDs.
        # Supply only the private fixture directories, never the actual system config.
        prefix = os.environ.get("PREFIX", "")
        fds = ()
        if "/com.termux/" in prefix:
            env["PREFIX"] = prefix
            system = root / "system"
            system.mkdir()
            for fd, directory in ((34, system), (35, tmp)):
                opened = os.open(directory, os.O_RDONLY)
                os.dup2(opened, fd)
                if opened != fd:
                    os.close(opened)
            fds = (34, 35)
        sock = control / "app-server-control.sock"
        with (root / "app-server.log").open("w") as log:
            child = subprocess.Popen([native, "app-server", "--listen", "unix://" + str(sock)],
                                     cwd=cwd, env=env, pass_fds=fds, stdin=subprocess.DEVNULL,
                                     stdout=log, stderr=log)
            def call(*args, code=0):
                out = subprocess.run([ext, *args], env=env, cwd=cwd, capture_output=True,
                                     text=True, timeout=35)
                assert out.returncode == code, (args, out.returncode, out.stderr)
                return out
            try:
                for _ in range(150):
                    if sock.is_socket() or child.poll() is not None:
                        break
                    time.sleep(.05)
                assert sock.is_socket(), "private daemon did not become ready"
                call("profile", "create", "other")
                call("profile", "default", "other")
                p = call("chat", "fixture-chat", "--prompt", "Reply locally.", "--no-launch")
                assert json.loads(p.stdout)["core_thread_id"] == core
                for _ in range(150):
                    if posts:
                        break
                    time.sleep(.05)
                profile.write_text(config.replace(origin + "/v1", "http://127.0.0.1:1/v1"))
                assert "does not match" in call("chat", "fixture-chat", code=2).stderr
                assert not argv.exists()
                assert json.loads(call("chat", "fixture-chat", "--no-launch").stdout)["core_thread_id"] == core
                profile.write_text(overlay)
                if overlay_shape != "complete":
                    base_config.write_text(config.replace(origin + "/v1", "http://127.0.0.1:1/v1"))
                    assert "does not match" in call("chat", "fixture-chat", code=2).stderr
                    assert not argv.exists()
                    base_config.write_text(config)
                pending = True
                assert "unresolved pending lane" in call("chat", "fixture-chat", code=2).stderr
                assert not argv.exists()
                pending = False
                call("chat", "fixture-chat")
                assert json.loads(call("chat", "fixture-chat", "--no-launch").stdout)["core_thread_id"] == core
                assert argv.read_text().splitlines() == ["DEFAULT|-p chatgpt resume " + core]
                assert binds == [core] and posts == ["/v1/responses"]
                print(f"PASS {overlay_shape}: native turn, one binding and one Responses POST; "
                      "canonical resume after profile repair and pending settlement, no replay.")
            finally:
                child.terminate()
                try:
                    child.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                http.shutdown()
                thread.join(timeout=3)


if __name__ == "__main__":
    native, ext = (str(Path(p).resolve(strict=True)) for p in sys.argv[1:3])
    for shape in ("complete", "inherit_provider_and_table", "inherit_endpoint"):
        with tempfile.TemporaryDirectory(prefix="w1-") as directory:
            exercise(native, ext, Path(directory), shape)
