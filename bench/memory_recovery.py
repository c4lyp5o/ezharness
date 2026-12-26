"""Kill, starve and crowd ezharness in disposable homes, and check that its memory holds.

    python3 -B bench/memory_recovery.py --binary target/debug/ezharness [--old PATH]

--old is an ezharness from before native memory, to open what this one exports.
"""
import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import tempfile
from threading import Thread
from time import monotonic, sleep

REQUESTS = []


def call(name, number, **args):
    return {"role": "assistant", "content": None, "tool_calls": [
        {"id": f"call_{number}", "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}]}


class Model(BaseHTTPRequestHandler):
    """Runs a command, writes a file, and is done. Asked to continue, it's done at once."""

    def do_POST(self):
        messages = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["messages"]
        REQUESTS.append(messages)
        last = max(i for i, m in enumerate(messages) if m["role"] == "user")
        step = sum(m["role"] == "tool" for m in messages[last:])
        if messages[last]["content"].startswith("continue"):
            reply = {"role": "assistant", "content": "Resumed."}
        elif step == 0:
            reply = call("shell", 1, command="echo ran >> ran.log")
        elif step == 1:
            reply = call("write_file", 2, path="note.txt", content="first\n")
        else:
            reply = {"role": "assistant", "content": "All done."}
        data = json.dumps({"choices": [{"message": reply}], "usage": {"prompt_tokens": 10, "completion_tokens": 1}}).encode()
        try:
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        except OSError:
            pass  # it was killed

    def log_message(self, *_):
        pass


def rows(home, query, *args):
    """From a copy: after a kill, whoever opens it recovers it, and that's for ezharness to do."""
    with tempfile.TemporaryDirectory() as copy:
        for file in home.glob("memory.sqlite3*"):
            if not file.name.endswith("-shm"):
                shutil.copy(file, copy)
        db = sqlite3.connect(Path(copy) / "memory.sqlite3")
        try:
            return db.execute(query, args).fetchall()
        finally:
            db.close()


def session(home, workspace):
    """The only session of a workspace: its key, alias, header and events."""
    if not (home / "memory.sqlite3").exists() or rows(home, "PRAGMA user_version") == [(0,)]:
        return None  # not even set up
    found = rows(home, """SELECT s.id,s.alias,s.metadata FROM sessions s JOIN projects p ON p.id=s.project
                          WHERE p.workspace=? ORDER BY s.id""", str(workspace))
    if not found:
        return None
    assert len(found) == 1, found
    key, alias, meta = found[0]
    events = rows(home, "SELECT e.seq,e.kind,b.body FROM events e JOIN payloads b ON b.id=e.payload WHERE e.session=? ORDER BY e.seq", key)
    return key, alias, json.loads(meta), [(s, k, json.loads(b)) for s, k, b in events]


def check(home, workspace):
    """What has to hold at any moment. Returns whether the command's outcome is recorded or marked as uncertain."""
    if (home / "memory.sqlite3").exists():
        assert rows(home, "PRAGMA integrity_check") == [("ok",)]
        assert rows(home, "SELECT * FROM pragma_foreign_key_check") == []
    log = workspace / "ran.log"
    ran = len(log.read_text().splitlines()) if log.exists() else 0
    assert ran <= 1, "the command ran twice"
    found = session(home, workspace)
    if not found:
        assert ran == 0, "a command ran that nothing was saved about"
        return "nothing yet"
    _, _, meta, events = found
    assert [s for s, _, _ in events] == list(range(1, len(events) + 1)), events
    results = [b["tool_call_id"] for _, k, b in events if k == "tool"]
    assert len(results) == len(set(results)), f"recorded twice: {results}"
    if ran and "call_1" not in results:
        # Until the user went on. Then it's one that asks before it runs again.
        assert (meta.get("unfinished") or {}).get("call") == "call_1" or any(c["name"] == "shell" for c in meta.get("cut_off", [])), meta
        return "uncertain"
    return "done" if any(k == "completed" for _, k, _ in events) else "between steps"


class Bench:
    def __init__(self, binary, root, port):
        self.binary, self.root, self.count = binary, root, 0
        self.env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8", "EZHARNESS_MODEL": "fixture", "EZHARNESS_WEB": "0",
                    "EZHARNESS_BASE_URL": f"http://127.0.0.1:{port}/v1"}

    def folder(self, name):
        self.count += 1
        path = self.root / f"{name}-{self.count}"
        path.mkdir()
        return path

    def run(self, home, workspace, *args, binary=None, wait=True):
        env = {**self.env, "HOME": str(home), "EZHARNESS_HOME": str(home)}
        process = subprocess.Popen([binary or self.binary, "-C", workspace, "--sandbox", "off", "--yes", "-p", *args], env=env,
                                   stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                                   start_new_session=True)
        if not wait:
            return process
        out, _ = process.communicate(timeout=60)
        return process.returncode, out

    def killed(self, tries):
        home = self.folder("home")
        start = monotonic()
        assert self.run(home, self.folder("warm"), "go")[0] == 0
        whole = monotonic() - start
        seen = {}
        for i in range(tries):
            home, workspace = self.folder("home"), self.folder("work")
            process = self.run(home, workspace, "go", wait=False)
            sleep(whole * 1.1 * i / tries)
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.communicate()
            state = check(home, workspace)
            seen[state] = seen.get(state, 0) + 1
            existed = session(home, workspace)
            code, out = self.run(home, workspace, "--continue", "continue")
            assert code == 0, out
            history = REQUESTS[-1]
            if existed:
                said = [m["content"] for m in history if m["role"] == "user"]
                assert sum(s.startswith("go") for s in said) == 1, said
            if (workspace / "ran.log").exists():
                known = [m["content"] for m in history if m["role"] == "tool" and m["tool_call_id"] == "call_1"]
                assert len(known) == 1, (state, history)
                assert state != "uncertain" or "It may have done all, some or none" in known[0], known
            check(home, workspace)
        print(f"PASS: killed {tries} times, at: {seen}", flush=True)

    def starved(self):
        """A disk that's full at some point: nothing runs that isn't saved."""
        if not shutil.which("bwrap"):
            return print("SKIP: a full disk needs bwrap")
        seen = {}
        for spare in range(0, 600, 24):
            home, workspace = self.folder("home"), self.folder("work")
            script = f"""
                cd {home}; export HOME={home} EZHARNESS_HOME={home}
                run() {{ {self.binary} -C {workspace} "$@" < /dev/null; }}
                run memory project probe > /dev/null || exit 9
                head -c {spare}K /dev/zero > spare; cat /dev/zero > full 2> /dev/null; rm spare
                run --sandbox off --yes -p go > {workspace}/out 2>&1; echo $? > {workspace}/code
                rm full; cp memory.sqlite3* {workspace}/ """
            subprocess.run(["bwrap", "--dev-bind", "/", "/", "--size", str(3 << 20), "--tmpfs", home, "--", "sh", "-c", script],
                           env=self.env, check=True, timeout=60)
            copy = self.folder("copy")
            for file in workspace.glob("memory.sqlite3*"):
                file.rename(copy / file.name)
            state = check(copy, workspace)
            failed = (workspace / "code").read_text().strip() != "0"
            assert failed != (state == "done"), (state, (workspace / "out").read_text())
            key = "fails" if failed else "works"
            seen[key] = seen.get(key, 0) + 1
        assert set(seen) == {"fails", "works"}, seen
        print(f"PASS: a full disk, with a little more space each time: {seen}", flush=True)

    def crowded(self, many, rounds):
        """Conversations that start at the same moment, also the very first ones of a home."""
        for _ in range(rounds):
            home = self.folder("home")
            for _ in range(2):
                places = [self.folder("work") for _ in range(many)]
                running = [self.run(home, w, "go", wait=False) for w in places]
                said = [process.communicate(timeout=120)[0] for process in running]
                for workspace, process, out in zip(places, running, said):
                    assert process.returncode == 0 and "warning" not in out, out
                    assert check(home, workspace) == "done"
        print(f"PASS: {many} conversations at the same time, {2 * rounds} times", flush=True)

    def older(self, old):
        home, workspace = self.folder("home"), self.folder("work")
        assert self.run(home, workspace, "go")[0] == 0
        _, alias, _, _ = session(home, workspace)
        there, back = self.folder("home"), self.folder("work")
        (back / ".ezharness/sessions").mkdir(parents=True)
        env = {**self.env, "HOME": str(home), "EZHARNESS_HOME": str(home)}
        subprocess.run([self.binary, "-C", workspace, "memory", "export-legacy", alias, back / f".ezharness/sessions/{alias}.jsonl"],
                       env=env, check=True, stdout=subprocess.DEVNULL)

        def history(home, workspace, binary):
            code, out = self.run(home, workspace, "--resume", alias, "continue", binary=binary)
            assert code == 0, out
            return [(m["role"], (m["content"] or "").split("\n")[0]) for m in REQUESTS[-1] if m["role"] != "system"]
        want = [("user", "go"), ("assistant", ""), ("tool", None), ("assistant", ""), ("tool", None), ("assistant", "All done."), ("user", "continue")]
        for name, args in [("an older version opens an export", (there, back, old)),
                           ("and this one what that went on with", (self.folder("home"), back, None))]:
            got = history(*args)
            assert len(got) >= len(want) and all(r == w[0] and w[1] in (None, t) for (r, t), w in zip(got, want)), (name, got)
            print(f"PASS: {name}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/ezharness"))
    parser.add_argument("--old", type=Path)
    parser.add_argument("--kills", type=int, default=60)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ezh-recovery-") as root, ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        Thread(target=model.serve_forever, daemon=True).start()
        bench = Bench(args.binary.resolve(), Path(root).resolve(), model.server_port)
        bench.killed(args.kills)
        bench.starved()
        bench.crowded(16, 4)
        if args.old:
            bench.older(args.old.resolve())
        model.shutdown()


if __name__ == "__main__":
    main()
