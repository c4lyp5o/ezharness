"""Serve a local scripted model for the jobs trial, with a test-owned search tool and
the plugins that come with ezharness."""

from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time


def install_fixture(home):
    plugin = home / "plugins/tavily"
    plugin.mkdir(parents=True)
    (plugin / "plugin.json").write_text(json.dumps({
        "name": "tavily",
        "description": "Synthetic search used only by the jobs trial",
        "tools": [{
            "name": "search", "description": "Return one fixture source", "run": "search",
            "input": {"type": "object"}, "access": "network",
        }],
    }))
    script = plugin / "search"
    script.write_text("#!/bin/sh\nprintf '%s\\n' 'Fixture source https://example.test/jobs'\n")
    script.chmod(0o755)
    approve_fixture(plugin)
    for name in ("documents", "feeds", "weather"):
        shutil.copytree(Path(__file__).resolve().parents[3] / "plugins" / name, home / "plugins" / name)
        approve_fixture(home / "plugins" / name)


# What the scripted model calls, one after the other, and what it must get back.
STEPS = [
    ("tavily/search", {"query": "synthetic test news"}, "Fixture source https://example.test/jobs"),
    ("feeds/read", {}, "1. Fixture article"),
    ("weather/forecast", {"place": "Fixtureville"}, "Now, 2026-01-01 08:00: clear, 25°C"),
]
PAGES = {
    "/feed": '<rss><channel><title>Fixture</title><item><title>Fixture article</title><link>https://example.test/article</link></item></channel></rss>',
    "/v1/search": json.dumps({"results": [{"name": "Fixtureville", "latitude": 1, "longitude": 2}]}),
    "/v1/forecast": json.dumps({
        "timezone": "UTC",
        "current": {"time": "2026-01-01T08:00", "temperature_2m": 25, "apparent_temperature": 25, "relative_humidity_2m": 50, "weather_code": 0, "wind_speed_10m": 1},
        "hourly": {"time": [], "temperature_2m": [], "precipitation_probability": [], "weather_code": []},
        "daily": {"time": []},
    }),
}


def approve_fixture(plugin):
    """Approve a plugin created by this disposable test."""
    digest = sha256()
    for file in sorted(plugin.iterdir()):
        name = os.fsencode(file.name)
        data = file.read_bytes()
        digest.update(len(name).to_bytes(8, "little") + name)
        digest.update(bytes([bool(file.stat().st_mode & 0o111)]))
        digest.update(len(data).to_bytes(8, "little") + data)
    approvals = plugin.parent.parent / "plugins.json"
    enabled = json.loads(approvals.read_text())["enabled"] if approvals.exists() else {}
    approvals.write_text(json.dumps({"enabled": {**enabled, plugin.name: digest.hexdigest()}}))


def run(work, command):
    install_fixture(work / "home")

    class Model(BaseHTTPRequestHandler):
        def do_GET(self):
            page = PAGES.get(self.path.partition("?")[0])
            if page is None:
                self.send_error(404)
                return
            self.send_response(200)
            self.end_headers()
            self.wfile.write(page.encode())

        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            messages = payload["messages"]
            prompts = [m["content"] for m in messages if m["role"] == "user"]
            if len(prompts) != 1 or prompts[0] not in {"jobs-success", "jobs-private"}:
                self.send_error(422, "Expected one fresh scheduled research prompt")
                return
            tool_names = [t["function"]["name"] for t in payload.get("tools", [])]
            if tool_names != ["plugin"]:
                self.send_error(422, "Expected only the research plugin")
                return
            # A run that nobody watches doesn't get to read files.
            offered = json.dumps(payload["tools"])
            if "documents/read" in offered or not all(tool in offered for tool, _, _ in STEPS):
                self.send_error(422, "Expected the research plugins, and no others")
                return

            results = [m["content"] for m in messages if m["role"] == "tool"]
            for (tool, _, want), got in zip(STEPS, results):
                if want not in got:
                    print(f"{tool} gave back: {got[:500]}", file=sys.stderr)
                    self.send_error(422, "A plugin did not give the expected result")
                    return
            if len(results) == len(STEPS):
                if prompts[0] == "jobs-private":
                    (work / "digest-held").touch()
                    deadline = time.monotonic() + 45
                    while not (work / "deliver-digest").exists():
                        if time.monotonic() >= deadline:
                            self.send_error(422, "Timed out waiting for the room change")
                            return
                        time.sleep(0.1)
                    text = "PRIVATE-DIGEST-FIXTURE"
                else:
                    text = "SCHEDULED-DIGEST-FIXTURE https://example.test/jobs"
                delta = {"content": text}
                finish = "stop"
            else:
                tool, args, _ = STEPS[len(results)]
                delta = {"tool_calls": [{
                    "index": 0, "id": f"fixture-{len(results)}", "type": "function",
                    "function": {"name": "plugin", "arguments": json.dumps({"tool": tool, "input": args})},
                }]}
                finish = "tool_calls"

            chunk = {"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
            body = f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n".encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def send_error(self, code, message=None, explain=None):
            print(f"model fixture: {code} {message}", file=sys.stderr)
            super().send_error(code, message, explain)

        def log_message(self, _format, *_args):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = {k: v for k, v in os.environ.items() if not k.startswith("EZHARNESS_")}
        env.update(EZHARNESS_HOME=str(work / "home"), EZHARNESS_MODEL="fixture",
                   EZHARNESS_API_KEY="fixture", EZHARNESS_SANDBOX="bwrap",
                   EZHARNESS_PLUGIN_FEEDS__URLS=f"http://127.0.0.1:{server.server_port}/feed",
                   EZHARNESS_PLUGIN_FEEDS__LOCAL="1",
                   EZHARNESS_PLUGIN_WEATHER__URL=f"http://127.0.0.1:{server.server_port}",
                   EZHARNESS_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1")
        result = subprocess.run(command, env=env)
        server.shutdown()
        return result.returncode


if __name__ == "__main__":
    sys.exit(run(Path(sys.argv[1]), sys.argv[2:]))
