"""Run phone/terminal/room continuity against a disposable connector and model."""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from threading import Thread
from time import monotonic, sleep

CONNECTOR = """
import json, sys, threading, time
from pathlib import Path
root = Path({root!r})
def consume():
    for line in sys.stdin:
        message = json.loads(line)
        if message["type"] == "hello":
            print(json.dumps({{"type":"ready","protocol":1,"network":"Matrix","account":"@bot:test","jobs":True,"owner_only":True}}),flush=True)
        if message["type"] == "shutdown":
            return
        with (root/"outbox").open("a") as out:
            out.write(line)
        if "req" in message:
            print(json.dumps({{"type":"sent","req":message["req"],"id":"$receipt"}}),flush=True)
thread = threading.Thread(target=consume,daemon=True)
thread.start()
cursor = 0
while thread.is_alive():
    data = (root/"inbox").read_text().splitlines()
    for line in data[cursor:]:
        print(line,flush=True)
    cursor = len(data)
    time.sleep(.025)
"""


class Model(BaseHTTPRequestHandler):
    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        items = data["messages"]
        request = next(m["content"] for m in reversed(items) if m["role"] == "user")
        memory = "\n".join(str(m["content"]) for m in items if str(m.get("content", "")).startswith("Historical memory evidence"))
        if "Show the archive decision" in request:
            ref = re.search(r"\d+#\d+", memory)
            if "CORRECT-087" in memory and ref:
                content = f"Corrected CORRECT-087 ({ref[0]})"
            elif "ORIGINAL-731" in memory and ref:
                content = f"Original ORIGINAL-731 ({ref[0]})"
            else:
                content = "No archive decision found"
        else:
            content = "Recorded."
        result = json.dumps({"choices": [{"message": {"role": "assistant", "content": content}}]}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(result)))
        self.end_headers()
        self.wfile.write(result)

    def log_message(self, *_):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/ezharness"))
    binary = parser.parse_args().binary.resolve()
    with tempfile.TemporaryDirectory(prefix="ezh-continuity-") as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        thread = Thread(target=model.serve_forever, daemon=True)
        thread.start()
        tmp = Path(tmp)
        home, desk, phone = (tmp / v for v in ("home", "archive", "gateway"))
        desk.mkdir()
        phone.mkdir()
        state = home / "connectors/matrix"
        state.mkdir(parents=True)
        (state / "session.json").write_text("{}")
        inbox = tmp / "inbox"
        outbox = tmp / "outbox"
        inbox.touch()
        outbox.touch()
        connector = tmp / "connector"
        connector.write_text("#!/usr/bin/python3\n" + CONNECTOR.format(root=str(tmp)))
        connector.chmod(0o700)
        env = {"HOME": str(home), "EZHARNESS_HOME": str(home), "PATH": os.environ["PATH"],
               "EZHARNESS_MODEL": "fixture", "EZHARNESS_BASE_URL": f"http://127.0.0.1:{model.server_port}/v1",
               "EZHARNESS_GATEWAY_ALLOW": "@owner:test", "EZHARNESS_WEB": "0", "EZHARNESS_NO_RUN_COMMANDS": "1"}

        def cli(root, *args):
            return subprocess.check_output([binary, "-C", root, *args], env=env, text=True, stdin=subprocess.DEVNULL,
                                           timeout=15)

        cli(desk, "memory", "project", "archive")
        cli(desk, "memory", "link-matrix", "@bot:test", "@owner:test")
        with (tmp / "gateway.log").open("w") as log, subprocess.Popen(
            [binary,"gateway","-C",phone,"--sandbox","off","--connector",connector], env=env,
            stdout=log,stderr=log,
        ) as gateway:
            count = 0
            cursor = 0
            try:
                def send(text, private=True):
                    nonlocal count
                    count += 1
                    chat = "!owner:test" if private else "!shared:test"
                    with inbox.open("a") as f:
                        f.write(json.dumps(dict(type="message", chat=chat, id=f"$message{count}", from_="@owner:test",
                                                text=text, verified_dm=private, private=private)).replace('"from_"', '"from"') + "\n")

                def wait_for(fragment, private=True):
                    nonlocal cursor
                    deadline = monotonic() + 12
                    while monotonic() < deadline:
                        lines = outbox.read_text().splitlines()
                        for line in lines[cursor:]:
                            cursor += 1
                            op = json.loads(line)
                            if fragment in op.get("text", ""):
                                assert (op["type"] == "private_send" or op.get("owner") == "@owner:test") == private, op
                                return op["text"]
                        sleep(.025)
                    raise AssertionError((fragment, outbox.read_text(), (tmp/"gateway.log").read_text()))

                send("!project archive")
                wait_for("Memory project: archive")
                send("We chose archive policy ORIGINAL-731.")
                wait_for("Recorded.")
                result = cli(desk, "-p", "Show the archive decision.")
                assert re.search(r"Original ORIGINAL-731 \(\d+#\d+\)", result), result
                cli(desk, "-p", "Correction: we replaced the archive policy with CORRECT-087.")
                send("!new")
                wait_for("New session")
                send("Show the archive decision.")
                result = wait_for("Corrected CORRECT-087")
                assert re.search(r"\(\d+#\d+\)", result), result
                send("Show the archive decision.", False)
                wait_for("No archive decision found", False)
                print("PASS: phone → fresh terminal, terminal → fresh phone, citation and shared-room isolation")
            finally:
                gateway.terminate()
                gateway.wait(timeout=15)
                model.shutdown()


if __name__ == "__main__":
    main()
