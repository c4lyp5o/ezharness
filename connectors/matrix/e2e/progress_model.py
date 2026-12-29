"""Run the stop and restart trial against a local model fixture."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import threading


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        last = next(m for m in reversed(payload["messages"]) if m["role"] != "system")
        text = last.get("content", "")
        lines = text.splitlines()
        action = next((action for action in ("stop", "restart", "crash", "alone") if f"hold-{action}" in lines), None)
        call = None
        if payload["messages"][0]["content"].startswith("You are the safety check"):
            return self.reply({"message": {"role": "assistant", "content": json.dumps(
                {"why": "The fixture says so.", "quote": "", "answer": "no" if "ALONE-NO" in text else "yes"})}})
        if last["role"] == "user" and action is not None:
            call = {"command": f"echo x >> ran-{action} && sleep 120"}
        elif last["role"] == "user" and "go on by yourself" in text:
            call = {"command": "echo ALONE-YES", "outside": True}
        elif last["role"] == "tool" and text.startswith("$ echo ALONE-YES"):
            call = {"command": "echo ALONE-NO", "outside": True}
        listed = any("leave something on the list" in str(m.get("content")) for m in payload["messages"])
        if last["role"] == "user" and "leave something on the list" in lines:
            todos = {"todos": [{"content": "Ask the owner", "status": "pending"}]}
            delta = {"tool_calls": [{"index": 0, "id": "fixture-list", "type": "function",
                                     "function": {"name": "todo", "arguments": json.dumps(todos)}}]}
            finish = "tool_calls"
        elif listed:
            delta = {"content": "REPORT-TWO" if "Your task list still has" in text else "REPORT-ONE"}
            finish = "stop"
        elif call:
            delta = {"tool_calls": [{
                "index": 0, "id": f"fixture-{action or len(payload['messages'])}", "type": "function",
                "function": {"name": "shell", "arguments": json.dumps(call)},
            }]}
            finish = "tool_calls"
        else:
            delta = {"content": "hello" if "Reply with hello." in lines else "CONTINUED"}
            finish = "stop"

        chunk = {"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}
        self.reply(f"data: {json.dumps(chunk)}\n\ndata: [DONE]\n\n")

    def reply(self, reply):
        stream = isinstance(reply, str)
        body = (reply if stream else json.dumps({"choices": [reply]})).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream" if stream else "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, _format, *_args):
        pass


def run(work, command):
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = {k: v for k, v in os.environ.items() if not k.startswith("EZHARNESS_")}
        env.update(EZHARNESS_HOME=str(work / "home"), EZHARNESS_MODEL="fixture",
                   EZHARNESS_API_KEY="fixture", EZHARNESS_SANDBOX="bwrap",
                   EZHARNESS_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1")
        result = subprocess.run(command, env=env)
        server.shutdown()
        return result.returncode


if __name__ == "__main__":
    sys.exit(run(Path(sys.argv[1]), sys.argv[2:]))
