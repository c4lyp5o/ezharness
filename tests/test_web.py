"""Exercise the opt-in browser server against a local model and temporary profile."""
import json
import os
import re
import secrets
import select
import signal
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

BINARY = Path(os.environ.get("EZHARNESS_TEST_BIN", "target/debug/ezharness")).resolve()

MARKDOWN_REPLY = """# Fixture report

| File | State |
| --- | --- |
| sample.txt | Ready |

```sh
printf '<file>'
```

A <b>literal</b> tag, ![picture](https://example.invalid/picture.png), and [a local file](file:///tmp/example).
"""


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if any(msg["role"] == "tool" for msg in req["messages"]):
            reply = {"role": "assistant", "content": MARKDOWN_REPLY}
        else:
            reply = {"role": "assistant", "tool_calls": [{
                "id": "fixture-write",
                "type": "function",
                "function": {
                    "name": "write_file",
                    "arguments": json.dumps({"path": "sample.txt", "content": "fixture text\n"}),
                },
            }]}
        response = json.dumps({"choices": [{"message": reply}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


class BrowserServer(unittest.TestCase):
    def test_invalid_fixed_access_key_is_rejected_without_echoing_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "workspace").mkdir()
            invalid = secrets.token_hex(31)
            env = {"PATH": os.environ["PATH"], "EZHARNESS_HOME": str(root / "home"),
                   "EZHARNESS_MODEL": "fixture-model", "EZHARNESS_WEB_ACCESS_KEY": invalid}
            result = subprocess.run([BINARY, "web", "-C", root / "workspace"], env=env,
                                    text=True, capture_output=True, timeout=5)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("EZHARNESS_WEB_ACCESS_KEY must be a 64-character hexadecimal key", result.stderr)
            self.assertFalse(invalid in result.stdout or invalid in result.stderr, "the invalid key appeared in startup output")

    def test_fixed_access_key_survives_restart_and_ignores_workspace(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            workspace, home = root / "workspace", root / "home"
            workspace.mkdir()
            home.mkdir()
            fixed_key = secrets.token_hex(32)
            workspace_key = secrets.token_hex(32)
            (workspace / ".env").write_text(f"EZHARNESS_WEB_ACCESS_KEY={workspace_key}\n")
            env = {"PATH": os.environ["PATH"], "EZHARNESS_HOME": str(home),
                   "EZHARNESS_MODEL": "fixture-model", "NO_PROXY": "127.0.0.1"}
            for configured in (fixed_key, fixed_key, secrets.token_hex(32), None):
                (home / ".env").write_text(f"EZHARNESS_WEB_ACCESS_KEY={configured or ''}\n")
                with subprocess.Popen(
                    [BINARY, "web", "-C", workspace, "--listen", "0.0.0.0:0"],
                    env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                ) as web:
                    try:
                        ready, _, _ = select.select([web.stdout], [], [], 5)
                        self.assertTrue(ready, "the server did not announce the launcher")
                        self.assertEqual(web.stdout.readline().strip(), "Open this file in your browser:")
                        launcher = Path(web.stdout.readline().strip())
                        match = re.search(r"url=(http://127\.0\.0\.1:\d+)/#([a-f0-9]{64})", launcher.read_text())
                        self.assertIsNotNone(match)
                        base, launcher_key = match.groups()
                        if configured:
                            self.assertTrue(secrets.compare_digest(configured, launcher_key), "the launcher used a different key")

                        def status(key):
                            req = Request(base + "/api/state", headers={"Authorization": f"Bearer {key}"})
                            try:
                                with urlopen(req, timeout=3) as response:
                                    return response.status
                            except HTTPError as error:
                                return error.code

                        self.assertEqual(status(launcher_key), 200)
                        self.assertEqual(status(workspace_key), 401)
                        if configured != fixed_key:
                            self.assertEqual(status(fixed_key), 401)
                    finally:
                        web.send_signal(signal.SIGINT)
                        output, errors = web.communicate(timeout=5)
                        if configured:
                            self.assertFalse(configured in output or configured in errors, "the fixed key appeared in startup output")

    def test_loopback_chat_approval_and_artifacts(self):
        with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
            threading.Thread(target=model.serve_forever, daemon=True).start()
            root = Path(tmp)
            workspace = root / "workspace"
            workspace.mkdir()
            env = {
                "PATH": os.environ["PATH"],
                "EZHARNESS_HOME": str(root / "home"),
                "EZHARNESS_MODEL": "fixture-model",
                "EZHARNESS_BASE_URL": f"http://127.0.0.1:{model.server_port}/v1",
                "NO_PROXY": "127.0.0.1",
            }
            with subprocess.Popen(
                [BINARY, "web", "-C", workspace], env=env, text=True,
                stdout=subprocess.PIPE, stdin=subprocess.DEVNULL,
            ) as web:
                try:
                    launcher = self.exercise(web, workspace, root)
                finally:
                    web.send_signal(signal.SIGINT)
                    try:
                        web.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        web.kill()
                        web.wait()
                    model.shutdown()
            self.assertFalse(launcher.exists())

    def test_listen_takes_any_name_but_needs_the_key(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "workspace").mkdir()
            env = {"PATH": os.environ["PATH"], "EZHARNESS_HOME": str(root / "home"),
                   "EZHARNESS_MODEL": "fixture-model", "EZHARNESS_BASE_URL": "http://127.0.0.1:9/v1"}
            with subprocess.Popen(
                [BINARY, "web", "-C", root / "workspace", "--listen", "0.0.0.0:0"], env=env, text=True,
                stdout=subprocess.PIPE, stdin=subprocess.DEVNULL,
            ) as web:
                try:
                    ready, _, _ = select.select([web.stdout], [], [], 5)
                    self.assertTrue(ready, "the server did not start")
                    self.assertEqual(web.stdout.readline().strip(), "Open this file in your browser:")
                    launcher = Path(web.stdout.readline().strip())
                    self.assertIn("Ctrl+C", web.stdout.readline())
                    port, credential = re.search(r"url=http://127\.0\.0\.1:(\d+)/#([a-f0-9]{64})", launcher.read_text()).groups()
                    self.assertEqual(web.stdout.readline().strip(), "")
                    self.assertIn("without encryption", web.stdout.readline())

                    def status(headers):
                        try:
                            with urlopen(Request(f"http://127.0.0.1:{port}/api/state", headers=headers), timeout=3) as response:
                                return response.status
                        except HTTPError as error:
                            return error.code

                    host = f"box.example:{port}"
                    key = {"Authorization": f"Bearer {credential}"}
                    self.assertEqual(status({"Host": host, **key}), 200)
                    self.assertEqual(status({"Host": host, "Origin": f"http://{host}", **key}), 200)
                    self.assertEqual(status({"Host": host}), 401)
                    self.assertEqual(status({"Host": host, "Authorization": "Bearer " + "0" * 64}), 401)
                    self.assertEqual(status({"Host": host, "Origin": "http://elsewhere.example", **key}), 403)
                finally:
                    web.send_signal(signal.SIGINT)
                    try:
                        web.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        web.kill()
                        web.wait()

    def test_https_public_origin_through_a_proxy(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            workspace = root / "workspace"
            workspace.mkdir()
            env = {"PATH": os.environ["PATH"], "EZHARNESS_HOME": str(root / "home"),
                   "EZHARNESS_MODEL": "fixture-model", "NO_PROXY": "127.0.0.1"}
            with socket.socket() as probe:
                probe.bind(("127.0.0.1", 0))
                port = probe.getsockname()[1]
            host = "harness.example.test"
            origin = f"https://{host}"
            with subprocess.Popen(
                [BINARY, "web", "-C", workspace, "--listen", f"127.0.0.1:{port}",
                 "--public-origin", "https://HARNESS.example.test:443/"], env=env, text=True,
                stdout=subprocess.PIPE, stdin=subprocess.DEVNULL,
            ) as web:
                try:
                    ready, _, _ = select.select([web.stdout], [], [], 5)
                    self.assertTrue(ready, "the server did not announce the launcher")
                    self.assertEqual(web.stdout.readline().strip(), "Open this file in your browser:")
                    launcher = Path(web.stdout.readline().strip())
                    self.assertIn("Ctrl+C", web.stdout.readline())
                    self.assertEqual(web.stdout.readline().strip(), f"Public URL: {origin}/")
                    credential = re.search(rf"url={re.escape(origin)}/#([a-f0-9]{{64}})", launcher.read_text()).group(1)

                    def status(route, headers, data=None):
                        request = Request(f"http://127.0.0.1:{port}{route}", headers=headers, data=data)
                        try:
                            with urlopen(request, timeout=3) as response:
                                return response.status
                        except HTTPError as error:
                            return error.code

                    key = {"Authorization": f"Bearer {credential}"}
                    public = {"Host": host, "Origin": origin}
                    action = b'{"action":"new"}'
                    self.assertEqual(status("/", {"Host": host}), 200)
                    self.assertEqual(status("/api/state", public), 401)
                    self.assertEqual(status("/api/action", {**public, **key}, action), 200)
                    self.assertEqual(status("/api/action", {**public, **key, "Origin": f"http://{host}"}, action), 403)
                    self.assertEqual(status("/api/action", {**public, **key, "Origin": "https://other.example"}, action), 403)
                    # Proxy headers do not supply the authority or scheme.
                    self.assertEqual(status("/api/action", {**public, **key, "Host": f"127.0.0.1:{port}",
                                                            "X-Forwarded-Host": host, "X-Forwarded-Proto": "https"}, action), 403)
                finally:
                    web.send_signal(signal.SIGINT)
                    web.wait(timeout=5)

    def exercise(self, web, workspace, root):
        ready, _, _ = select.select([web.stdout], [], [], 5)
        self.assertTrue(ready, "the server did not announce the launcher")
        self.assertEqual(web.stdout.readline().strip(), "Open this file in your browser:")
        launcher = Path(web.stdout.readline().strip())
        self.assertIn("Ctrl+C", web.stdout.readline())
        self.assertEqual(launcher.stat().st_mode & 0o777, 0o600)
        match = re.search(r"url=(http://127\.0\.0\.1:\d+)/#([a-f0-9]{64})", launcher.read_text())
        self.assertIsNotNone(match)
        base, credential = match.groups()
        self.assertNotIn(credential, str(launcher))

        def api(path, data=None, authenticated=True):
            headers = {"Authorization": f"Bearer {credential}"} if authenticated else {}
            if data is not None:
                headers["Content-Type"] = "application/json"
            req = Request(base + path, json.dumps(data).encode() if data is not None else None, headers)
            with urlopen(req, timeout=3) as response:
                return json.load(response)

        def wait_for(predicate):
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                state = api("/api/state")
                if predicate(state):
                    return state
                time.sleep(0.05)
            self.fail("the expected browser state did not appear")

        with urlopen(base, timeout=3) as response:
            self.assertIn("font-src 'self'", response.headers["Content-Security-Policy"])
            page = response.read()
            self.assertIn(b'id="connect-form"', page)
            self.assertIn(b'id="access-key" type="password"', page)
            self.assertRegex(page, rb'<div id="workspace-app"[^>]*\bhidden>')
            self.assertIn(b'id="composer"', page)
        for subset in ("latin", "latin-ext"):
            with urlopen(f"{base}/font/public-sans-{subset}.woff2", timeout=3) as response:
                self.assertEqual(response.headers["Content-Type"], "font/woff2")
                self.assertEqual(response.read(4), b"wOF2")
        with urlopen(f"{base}/font/OFL.txt", timeout=3) as response:
            self.assertIn(b"SIL OPEN FONT LICENSE", response.read())
        with self.assertRaises(HTTPError) as unauthenticated:
            api("/api/state", authenticated=False)
        self.assertEqual(unauthenticated.exception.code, 401)
        state = api("/api/state")
        self.assertEqual(state["mode"], "ask")
        self.assertRegex(state["server_id"], r"^[a-f0-9]{32}$")
        self.assertIn("release_id", state)
        with self.assertRaises(HTTPError) as stale_server:
            api("/api/action", {"action": "new", "server_id": "previous-server"})
        self.assertEqual(stale_server.exception.code, 409)
        self.assertEqual(api("/api/state")["id"], state["id"])
        with self.assertRaises(HTTPError):
            urlopen(f"{base}/motion.js", timeout=3)
        self.assertIsNone(state["effort"])
        self.assertEqual(api("/api/action", {"action": "effort", "value": "high"})["effort"], "high")
        with self.assertRaises(HTTPError) as unknown:
            api("/api/action", {"action": "effort", "value": "extreme"})
        self.assertEqual(unknown.exception.code, 400)
        self.assertIsNone(api("/api/action", {"action": "effort", "value": ""})["effort"])
        self.assertFalse(state["full"])
        self.assertTrue(api("/api/action", {"action": "full", "value": "on"})["full"])
        with self.assertRaises(HTTPError) as unknown_access:
            api("/api/action", {"action": "full", "value": "maybe"})
        self.assertEqual(unknown_access.exception.code, 400)
        self.assertFalse(api("/api/action", {"action": "full", "value": "off"})["full"])

        # The terminal's commands, and typos of them, don't go to the model.
        said = api("/api/action", {"action": "send", "value": "/jobs"})
        self.assertIn("No jobs or reminders", said["status"])
        for text, error in (("/compact", "works in the terminal"), ("/jbos", "Did you mean /jobs?")):
            with self.assertRaises(HTTPError) as not_here:
                api("/api/action", {"action": "send", "value": text})
            self.assertIn(error, json.load(not_here.exception)["error"])
            # The page shows the status with each poll: the error has to stay there.
            self.assertIn(error, api("/api/state")["status"])
        self.assertEqual((api("/api/state")["busy"], api("/api/state")["messages"]), (False, []))

        state = api("/api/action", {"action": "send", "value": "Write sample.txt",
                                    "server_id": state["server_id"]})
        self.assertTrue(state["busy"])
        pending = wait_for(lambda state: state["approval"] is not None)["approval"]
        # It can be switched mid-turn, to turn it off at once.
        self.assertFalse(api("/api/action", {"action": "full", "value": "off"})["full"])
        self.assertFalse((workspace / "sample.txt").exists())
        api("/api/action", {"action": "approve", "id": pending["id"]})
        state = wait_for(lambda state: not state["busy"])
        self.assertEqual(state["messages"][-1]["text"], MARKDOWN_REPLY)
        self.assertNotIn("html", state["messages"][0])
        html = state["messages"][-1]["html"]
        self.assertIn("<h2>Fixture report</h2>", html)
        self.assertIn("<table>", html)
        self.assertIn("<pre><code", html)
        self.assertIn("&lt;b&gt;literal&lt;/b&gt;", html)
        self.assertNotIn("<img", html)
        self.assertNotIn('href="file:', html)
        self.assertEqual((workspace / "sample.txt").read_text(), "fixture text\n")
        lines = [row for tool in state["activity"] for row in tool.get("diff", [])]
        self.assertIn({"kind": "add", "new": 1, "text": "fixture text"}, lines)

        project = re.sub(r"[^A-Za-z0-9]", "-", str(workspace.resolve()))
        results = root / "home" / "projects" / project / "scratch" / "results" / state["id"]
        results.mkdir(parents=True, exist_ok=True)
        name = "12345-abcd-1.txt"
        (results / name).write_text("<b>Artifact fixture</b>")
        outside = root / "outside.txt"
        outside.write_text("outside file")
        (results / "12345-abcd-2.txt").symlink_to(outside)
        self.assertEqual(api("/api/state")["artifacts"], [name])
        preview = api(f"/api/artifacts/{name}")
        self.assertEqual(preview["body"], "<b>Artifact fixture</b>")
        self.assertFalse(preview["truncated"])
        session = preview["session"]
        download = f"/api/artifacts/{session}/{name}/download"
        with self.assertRaises(HTTPError) as forbidden:
            api(download, authenticated=False)
        self.assertEqual(forbidden.exception.code, 401)
        # Download serves original bytes even when the text preview is clipped.
        original = b"a" * (3 * 1024 * 1024) + b"\xff"
        (results / name).write_bytes(original)
        self.assertTrue(api(f"/api/artifacts/{name}")["truncated"])
        with urlopen(Request(base + download, headers={"Authorization": f"Bearer {credential}"}), timeout=3) as response:
            self.assertEqual(response.headers["Content-Type"], "application/octet-stream")
            self.assertEqual(response.read(), original)
        with self.assertRaises(HTTPError) as rejected_download:
            api(f"/api/artifacts/{session}/12345-abcd-2.txt/download")
        self.assertEqual(rejected_download.exception.code, 400)
        with self.assertRaises(HTTPError) as rejected:
            api("/api/artifacts/12345-abcd-2.txt")
        self.assertEqual(rejected.exception.code, 400)

        saved = state["id"]
        api("/api/action", {"action": "new"})
        self.assertEqual(api("/api/state")["artifacts"], [])
        with self.assertRaises(HTTPError) as stale:
            api(download)
        self.assertEqual(stale.exception.code, 400)
        restored = api("/api/action", {"action": "load", "value": saved})
        self.assertEqual(restored["messages"][-1]["text"], MARKDOWN_REPLY)
        self.assertEqual(restored["messages"][-1]["html"], html)

        (workspace / "sample.txt").unlink()
        api("/api/action", {"action": "new"})
        api("/api/action", {"action": "send", "value": "Write sample.txt"})
        pending = wait_for(lambda state: state["approval"] is not None)["approval"]
        api("/api/action", {"action": "deny", "id": pending["id"]})
        state = wait_for(lambda state: not state["busy"])
        self.assertFalse((workspace / "sample.txt").exists())

        api("/api/action", {"action": "new"})
        api("/api/action", {"action": "send", "value": "Write sample.txt"})
        wait_for(lambda state: state["approval"] is not None)
        api("/api/action", {"action": "stop"})
        state = wait_for(lambda state: not state["busy"])
        self.assertIsNone(state["approval"])
        self.assertFalse((workspace / "sample.txt").exists())
        self.assertEqual(state["status"], "Stopped. Send a message to continue or change direction.")
        return launcher


if __name__ == "__main__":
    unittest.main()
