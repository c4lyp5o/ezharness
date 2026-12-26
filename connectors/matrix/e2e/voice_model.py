"""Give the voice trial of a real app a local chat model to check the transcript."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time

from jobs_model import approve_fixture


def run(work, command):
    binary = Path(os.environ["E2E_VOICE_BIN"]).resolve(strict=True)
    model = Path(os.environ["E2E_VOICE_MODEL"]).resolve(strict=True)
    repo = Path(__file__).resolve().parents[3]
    app = os.environ.get("E2E_VOICE_APP", "whisper")
    plugin = work / "home/plugins" / app
    shutil.copytree(repo / "plugins" / app, plugin)
    approve_fixture(plugin)
    needs = {app: {"model": str(model), "program": str(binary)}}
    # What speaks: one that comes with ezharness, or else a program of one's own.
    speaker = os.environ.get("E2E_SPEECH_APP", "own-voice")
    plugin = work / "home/plugins" / speaker
    if speaker == "own-voice":
        plugin.mkdir()
        (plugin / "plugin.json").write_text(json.dumps({"name": speaker, "description": "FFmpeg's own voice", "speaker": "run.sh"}))
        (plugin / "run.sh").write_text("#!/bin/sh\ncat >/tmp/text\nexec ffmpeg -nostdin -loglevel error -f lavfi -i flite=textfile=/tmp/text -f wav -\n")
        (plugin / "run.sh").chmod(0o755)
    else:
        shutil.copytree(repo / "plugins" / speaker, plugin)
        needs[speaker] = {"model": os.environ["E2E_SPEECH_MODEL"], "program": os.environ["E2E_SPEECH_BIN"]}
    approve_fixture(plugin)
    (work / "home/voice.json").write_text(json.dumps({"app": app, "speaker": speaker, "apps": needs}))
    subprocess.run([
        "ffmpeg", "-hide_banner", "-loglevel", "error", "-f", "lavfi",
        "-i", "flite=text=Please count the red balloons.", "-c:a", "libopus",
        str(work / "speech.ogg"),
    ], check=True)

    class Model(BaseHTTPRequestHandler):
        def do_POST(self):
            payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            users = [m["content"] for m in payload["messages"] if m["role"] == "user"]
            last = users[-1].lower()
            if "remember the voice trial fixture" in last:
                text = "VOICE-SETUP-FIXTURE"
            elif "red balloons" in last and any("voice trial fixture" in s.lower() for s in users[:-1]):
                if ("read aloud" in last) == (work / "voice-off").exists():
                    self.send_error(422, "The model should know whether its answer is spoken")
                    return
                text = "VOICE-REPLY-FIXTURE: seven balloons."
                if (work / "hold-voice").exists():
                    (work / "voice-held").touch()
                    deadline = time.monotonic() + 60
                    while not (work / "release-voice").exists() and time.monotonic() < deadline:
                        time.sleep(0.1)
                    text = "VOICE-PRIVATE-FIXTURE: seven balloons."
            elif "plain-audio.ogg" in last and "audio/ogg" in last:
                text = "ORDINARY-AUDIO-FIXTURE"
            else:
                self.send_error(422, "Voice trial did not receive its expected conversation input")
                return
            chunk = {"choices": [{"index": 0, "delta": {"content": text}, "finish_reason": "stop"}]}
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
                   EZHARNESS_BASE_URL=f"http://127.0.0.1:{server.server_port}/v1")
        result = subprocess.run(command, env=env)
        server.shutdown()
        return result.returncode


if __name__ == "__main__":
    sys.exit(run(Path(sys.argv[1]), sys.argv[2:]))
