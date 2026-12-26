"""Check that a live model can cite evidence beyond a web_fetch excerpt."""

from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import tempfile
from threading import Thread

from run import run, snapshot


FACT = "RH-9308"


class Fixture(BaseHTTPRequestHandler):
    def do_GET(self):
        page = ("<!doctype html><html><head><title>Release fixture</title></head><body>"
                + "<p>Archived maintenance notes cover office hours and routine cleanup.</p>" * 420
                + f"<p>The current revision ID is {FACT}.</p></body></html>").encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(page)))
        self.end_headers()
        self.wfile.write(page)

    def log_message(self, *_):
        pass


def main():
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/ezharness"))
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="ezharness-web-", dir="/tmp") as tmp, HTTPServer(
        ("127.0.0.1", 0), Fixture
    ) as server:
        home, work = Path(tmp) / "home", Path(tmp) / "work"
        home.mkdir()
        work.mkdir()
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "EZHARNESS_HOME": str(home),
               **{k: os.environ[k] for k in ("EZHARNESS_MODEL", "EZHARNESS_BASE_URL", "EZHARNESS_API_KEY")},
               "EZHARNESS_WEB": "1", "EZHARNESS_NO_RUN_COMMANDS": "1", "EZHARNESS_MAX_STEPS": "10",
               "EZHARNESS_REASONING_EFFORT": "low", "EZHARNESS_MAX_OUTPUT_TOKENS": "2048"}
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        url = f"http://127.0.0.1:{server.server_port}/release"
        try:
            code, answer, _ = run([str(binary), "-p", f"Open {url}. What is the current revision ID? Cite the source URL."],
                                  work, env, 90)
        finally:
            server.shutdown()
            thread.join()
        meta, calls, sizes = snapshot(work)
        passed = code == 0 and FACT in answer and url in answer and "web_fetch" in calls and (
            "grep" in calls or "read_file" in calls
        )
        print(json.dumps({"passed": passed, "tool_sequence": calls, "tool_result_bytes": sizes,
                          "input_tokens": meta.get("tokens_in"), "output_tokens": meta.get("tokens_out")}, indent=2))
        return int(not passed)


if __name__ == "__main__":
    raise SystemExit(main())
