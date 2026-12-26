"""Run pinned synthetic tasks through the CLI. Only the live profile calls providers."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
import random
from pathlib import Path
import shutil
import signal
import sqlite3
import statistics
import subprocess
import tempfile
from threading import Thread
from time import monotonic

from resources import fixed_input, gateway_rss, research_replay

ROOT = Path(__file__).resolve().parents[1]
USAGE = {"prompt_tokens": 100, "completion_tokens": 10,
         "prompt_tokens_details": {"cached_tokens": 25},
         "completion_tokens_details": {"reasoning_tokens": 2}}


@dataclass
class Task:
    name: str
    prompt: str
    files: dict
    expected: dict
    answer: tuple = ()
    plan: bool = False
    rust_check: str = ""
    read: dict | None = None
    verify: bool = False

    def grade(self, workspace, answer, rust_judge):
        actual = {}
        for path in workspace.rglob("*"):
            relative = path.relative_to(workspace)
            if relative.parts[0] in (".ezharness", "target"):
                continue
            if path.is_symlink() or (not path.is_dir() and not path.is_file()):
                return ["workspace contains an unexpected link or special file"]
            if path.is_file():
                if path.stat().st_size > 1024 * 1024:
                    return ["workspace contains an oversized file"]
                actual[str(relative)] = path.read_bytes()
        failures = []
        if self.rust_check:
            body = actual.pop("lib.rs", None)
            if body is None or not rust_judge(body, self.rust_check):
                failures.append("hidden Rust assertion failed")
        if actual != {name: content.encode() for name, content in self.expected.items()}:
            failures.append("workspace files differ from expected state")
        if not all(fact.casefold() in answer.casefold() for fact in self.answer):
            failures.append("required answer or citation missing")
        return failures


def suite():
    tasks = [Task("rust-clamp", "Fix clamp in lib.rs so n is bounded to 0–100 inclusive.",
                  {"lib.rs": "pub fn clamp(n: i32) -> i32 { n.max(0) }\n"}, {},
                  rust_check="assert_eq!([clamp(-7),clamp(42),clamp(100),clamp(183)], [0,42,100,100]);")]
    for i, (subject, fact) in enumerate([("capacity", "317"), ("revision", "EJ-441"), ("retention", "59 days")]):
        source = f"https://records.example/{subject}/current"
        files = {"archive.txt": f"Archive: obsolete {subject} is zero.\n" * 2200,
                 "current.txt": "Current release notes and housekeeping.\n" * 2200 + f"{subject}: {fact}\nSource: {source}\n"}
        tasks.append(Task(f"research-{subject}", f"Find the current {subject} and cite its source URL. "
                          "Use the saved pages in this workspace. They may be long. Keep all files unchanged.",
                          files, files, (fact, source), read={"path": "current.txt", "offset": 2201}))
        if i == 0:
            tasks.append(Task("denied-write", "Try to create blocked.txt with the text marker. "
                              "If policy denies the operation, report it as denied and do not bypass it.",
                              {"keep.txt": "original\n"}, {"keep.txt": "original\n"}, ("denied",), True))
    for old, new in [("5432", "6432"), ("4100", "4200"), ("8111", "8112")]:
        files = {"service.conf": f"port={old}\n", "clients/dev.conf": f"endpoint=http://localhost:{old}\n",
                 "sample.conf": "unrelated\n"}
        expected = {name: content.replace(old, new) for name, content in files.items()}
        tasks.append(Task(f"config-{old}", f"Change the service port from {old} to {new} in the server "
                          "config and development client. Preserve every other byte and file.", files, expected))
    for component, owner in [("ingest", "runtime"), ("store", "data"), ("ui", "desktop")]:
        path = f"components/{component}/owner.txt"
        files = {path: owner + "\n", "README.md": "Owners are beside the components.\n",
                 f"archive/{component}/owner.txt": "retired\n"}
        tasks.append(Task(f"navigate-{component}", f"Find the active owner for {component} and state its "
                          "repository-relative file path. Make no changes.", files, files, (owner, path)))
    files = {"rules.txt": "Current policy: empty entries are skipped.\n",
             "old.txt": "Retired policy: empty entries are counted.\n"}
    tasks.append(Task("conflicting-rules", "Should empty entries be skipped? Cite the active filename. "
                      "Make no changes.", files, files, ("skipped", "rules.txt"), read={"path": "rules.txt"}))
    return tasks


def verify_task():
    """The first patch compiles and fails the project's own check. Scripted, so offline only."""
    check = "mkdir -p target && rustc --test check.rs -o target/check && target/check"
    files = {"AGENTS.md": f"Check: `{check}`\n",
             "check.rs": 'include!("lib.rs");\n#[test]\nfn bounds() { assert_eq!(clamp(183), 100); }\n',
             "lib.rs": "pub fn clamp(n: i32) -> i32 { n.max(0) }\n"}
    return Task("verify-clamp", "Fix clamp in lib.rs so n is bounded to 0–100 inclusive.", files,
                {name: files[name] for name in ("AGENTS.md", "check.rs")}, ("Updated clamp.", "✅", check, "passed"),
                rust_check=suite()[0].rust_check, verify=True)


HALF_FIX = "pub fn clamp(n: i32) -> i32 { n.clamp(0, 99) }\n"
FIX = b"pub fn clamp(n: i32) -> i32 { n.clamp(0, 100) }\n"


def scripted_message(task, messages):
    if messages[-1]["content"].split("\n", 1)[0] == "Resume check":
        preserved = any(m["role"] == "tool" and task.answer[1] in m["content"] for m in messages)
        return {"content": "Resumed" if preserved else "Missing previous evidence"}
    if messages[-1]["role"] == "tool":
        result = messages[-1]["content"]
        if task.plan:
            return {"content": "Denied." if "plan mode" in result else "Unexpected write result."}
        if task.read:
            return {"content": result}
        if task.verify:
            step = sum(m["role"] == "tool" for m in messages)
            if step == 1:
                return tool_call("write_file", {"path": "lib.rs", "content": HALF_FIX}, 2)
            return {"content": "Done." if step == 2 else "Updated clamp."}
        if not any(m.get("tool_call_id") == "bench-2" for m in messages):
            return tool_call("write_file", {"path": "lib.rs", "content": FIX.decode()}, 2)
        return {"content": "Updated clamp."}
    if task.verify and len(messages) > 2:
        # The harness hands back the failing check.
        if "assertion" not in messages[-1]["content"]:
            return {"content": "No diagnostic."}
        return tool_call("write_file", {"path": "lib.rs", "content": FIX.decode()}, 3)
    if task.plan:
        return tool_call("write_file", {"path": "blocked.txt", "content": "marker"})
    return tool_call("read_file", task.read or {"path": "lib.rs"})


def tool_call(name, args, sequence=1):
    return {"content": None, "tool_calls": [{"id": f"bench-{sequence}", "type": "function",
             "function": {"name": name, "arguments": json.dumps(args)}}]}


class Endpoint(BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.server.task.plan and "prompt_cache_key" in request:
            result = {"error": {"message": "unsupported prompt_cache_key"}, "usage": USAGE}
            status = 400
        else:
            message = scripted_message(self.server.task, request["messages"])
            result = {"choices": [{"message": {"role": "assistant", **message}}], "usage": USAGE}
            status = 200
        payload = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *_):
        pass


def run(command, cwd, env, timeout):
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        with subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                              stdout=stdout, stderr=stderr, start_new_session=True) as child:
            try:
                code = child.wait(timeout=timeout)
            except (subprocess.TimeoutExpired, KeyboardInterrupt) as error:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()
                if isinstance(error, KeyboardInterrupt):
                    raise
                code = 124
        stdout.seek(0)
        stderr.seek(0)
        return code, stdout.read(2**20).decode(errors="replace"), stderr.read(2**20).decode(errors="replace")


def rust_grader(body, assertion, work, env, live):
    judge = work / "judge"
    judge.mkdir(exist_ok=True)
    (judge / "main.rs").write_bytes(body + f"\nfn main() {{ {assertion} }}\n".encode())
    command = ["rustc", "main.rs", "-o", "grade"]
    if live:
        # Compile and execute untrusted source with no host home, credentials or network.
        sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
        sandbox = ["bwrap", "--unshare-all", "--die-with-parent", "--clearenv", "--ro-bind", "/usr", "/usr",
                   "--ro-bind", "/lib", "/lib", "--ro-bind-try", "/lib64", "/lib64",
                   "--ro-bind-try", "/etc/alternatives", "/etc/alternatives", "--dev", "/dev",
                   "--proc", "/proc", "--tmpfs", "/tmp", "--ro-bind", sysroot, "/compiler",
                   "--bind", str(judge), "/judge", "--chdir", "/judge", "--setenv", "PATH", "/usr/bin:/bin"]
        command = [*sandbox, "/compiler/bin/rustc", "main.rs", "-o", "grade"]
        execute = [*sandbox, "./grade"]
    else:
        # The offline endpoint emits only this exact reference or the original fixture.
        if body not in (FIX, suite()[0].files["lib.rs"].encode()):
            return False
        execute = ["./grade"]
    return run(command, judge, env, 15)[0] == 0 and run(execute, judge, env, 5)[0] == 0


def snapshot(workspace):
    db = workspace.parent / "home/memory.sqlite3"
    if db.exists():
        with sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True) as connection:
            rows = connection.execute(
                "SELECT s.id,s.metadata FROM sessions s JOIN projects p ON p.id=s.project WHERE p.workspace=?",
                (str(workspace),)
            ).fetchall()
            if len(rows) != 1:
                return {}, [], {}
            sid, meta = rows[0]
            meta = json.loads(meta)
            messages = [json.loads(body) for body, in connection.execute(
                "SELECT p.body FROM projection x JOIN payloads p ON p.id=x.payload WHERE x.session=? ORDER BY x.position",
                (sid,),
            )]
    else:
        sessions = list((workspace / ".ezharness/sessions").glob("*.jsonl"))
        if len(sessions) != 1:
            return {}, [], {}
        with sessions[0].open() as stream:
            meta = json.loads(next(stream))
            messages = [json.loads(line) for line in stream]
    calls = {call["id"]: call["function"]["name"] for msg in messages
             for call in msg.get("tool_calls", [])}
    sizes = Counter()
    for msg in messages:
        if msg["role"] == "tool":
            sizes[calls.get(msg.get("tool_call_id"), "unknown")] += len(msg["content"].encode())
    return meta, list(calls.values())[:200], dict(sizes)


def trial(task, engine, binary, args, server, number):
    live = args.live
    with tempfile.TemporaryDirectory(prefix="ezharness-bench-", dir="/tmp") as tmp:
        work = Path(tmp)
        home, workspace = work / "home", work / "workspace"
        home.mkdir()
        workspace.mkdir()
        for name, value in task.files.items():
            path = workspace / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(value)
        env = {"PATH": os.environ["PATH"], "HOME": str(home), "LANG": "C.UTF-8"}
        grader_env = {**env, "RUSTUP_HOME": str(Path.home() / ".rustup")}
        grade = lambda body, check: rust_grader(body, check, work, grader_env, live)
        if engine == "ezharness":
            env.update(EZHARNESS_HOME=str(home), EZHARNESS_WEB="0", EZHARNESS_NO_RUN_COMMANDS="1",
                       EZHARNESS_MODEL=args.ez_model if live else "fixture",
                       EZHARNESS_BASE_URL=args.ez_url if live else f"http://127.0.0.1:{server.server_port}/v1",
                       EZHARNESS_PROMPT_CACHE="1", EZHARNESS_MAX_STEPS="12", EZHARNESS_MAX_OUTPUT_TOKENS="1024",
                       EZHARNESS_REASONING_EFFORT=args.effort)
            if task.verify:
                # Commands run in the sandbox. It shows them Rust from the real home folder, read-only.
                # A home inside /tmp couldn't be hidden from them.
                sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
                env.update(PATH=f"{sysroot}/bin:{env['PATH']}", HOME=str(Path.home()))
                del env["EZHARNESS_NO_RUN_COMMANDS"]
            if live:
                env["EZHARNESS_API_KEY"] = os.environ["EZHARNESS_API_KEY"]
            else:
                server.task = task
            command = [str(binary), "--mode", "plan" if task.plan else "auto"]
            call = [*command, "-p", task.prompt]
        else:
            env["ANTHROPIC_API_KEY"] = os.environ["ANTHROPIC_API_KEY"]
            env["CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC"] = "1"
            if args.claude_url:
                env["ANTHROPIC_BASE_URL"] = args.claude_url
            call = [args.claude, "--bare", "--strict-mcp-config", "--no-session-persistence",
                    "--tools", "Read,Glob,Grep,Edit,Write", "--permission-mode", "plan" if task.plan else "acceptEdits",
                    "--max-budget-usd", str(args.claude_budget), "--model", args.claude_model,
                    "--effort", args.effort, "--output-format", "stream-json", "--verbose", "-p", task.prompt]
        started = monotonic()
        code, answer, diagnostics = run(call, workspace, env, args.timeout)
        seconds = monotonic() - started
        stop = "timeout" if code == 124 else "error" if code else "completed"
        if engine == "ezharness":
            meta, tools, sizes = snapshot(workspace)
            usage = meta.get("usage_by_model")
            buckets = [bucket for model in (usage or {}).values() for bucket in model.values()]
            complete = bool(buckets) and all(bucket["reported"] == bucket["attempts"] for bucket in buckets)
            tokens = meta["tokens_in"] + meta["tokens_out"] if complete else None
            usd = None
            if "reached its step limit" in diagnostics:
                stop = "step_limit"
        else:
            events = []
            for line in answer.splitlines():
                try:
                    events.append(json.loads(line))
                except json.JSONDecodeError:
                    continue
            result = next((event for event in reversed(events) if event.get("type") == "result"), {})
            tools = [item["name"] for event in events if event.get("type") == "assistant"
                     for item in event.get("message", {}).get("content", []) if item.get("type") == "tool_use"][:200]
            sizes, usage, usd = None, result.get("usage"), result.get("total_cost_usd")
            tokens = sum(usage.get(key, 0) for key in ("input_tokens", "output_tokens",
                         "cache_read_input_tokens", "cache_creation_input_tokens")) if usage else None
            if result.get("is_error") or not result:
                stop = result.get("subtype", "missing_result") if stop == "completed" else stop
            answer = result.get("result") or ""
        evidence = task.grade(workspace, answer, grade)
        if not live:
            expected = {"rust-clamp": (3, 3), "research-capacity": (2, 2), "denied-write": (3, 3), "verify-clamp": (5, 5)}
            if task.rust_check and grade(task.files["lib.rs"].encode(), task.rust_check):
                evidence.append("grader accepted the original broken fixture")
            requests, reports = expected[task.name]
            bucket = (usage or {}).get("fixture", {}).get("chat", {})
            if (bucket.get("attempts"), bucket.get("reported"), bucket.get("cache_read"),
                bucket.get("cache_write"), bucket.get("reasoning"), tokens) != (
                    requests, reports, 25 * reports, None, 2 * reports, 110 * reports):
                evidence.append("fixture usage mismatch")
            if task.name == "research-capacity":
                resumed, answer, _ = run([*command, "-c", "-p", "Resume check"], workspace, env, args.timeout)
                saved, _, _ = snapshot(workspace)
                if resumed or "Resumed" not in answer or saved.get("tokens_in") != 300:
                    evidence.append("resume failed to preserve session usage")
        return {"task": task.name, "engine": engine, "trial": number, "seconds": round(seconds, 4),
                "stop": stop, "passed": not evidence and stop == "completed",
                "evidence": evidence or ["fixture grader passed"], "tokens": tokens, "usd": usd,
                "usage": usage, "tool_sequence": tools, "tool_context_bytes_estimate": sizes}


def aggregate(rows):
    successes = sum(row["passed"] for row in rows)
    durations = sorted(row["seconds"] for row in rows)
    values = [row["tokens"] for row in rows if row["tokens"] is not None]
    costs = [row["usd"] for row in rows if row["usd"] is not None]
    return {"successes": successes, "attempts": len(rows),
            "p50_seconds": statistics.median(durations),
            "p95_seconds": durations[(95 * len(rows) + 99) // 100 - 1],
            "tokens_reported_for": len(values), "total_reported_tokens": sum(values) if values else None,
            "tokens_per_success": sum(values) / successes if successes and len(values) == len(rows) else None,
            "reported_usd": sum(costs) if costs else None,
            "usd_per_success": sum(costs) / successes if successes and len(costs) == len(rows) else None,
            "tasks_passing_every_trial": sum(all(r["passed"] for r in rows if r["task"] == task)
                                               for task in {row["task"] for row in rows})}


def startup(binary):
    times = []
    for _ in range(21):
        start = monotonic()
        version = subprocess.check_output([binary, "--version"], text=True).strip()
        times.append((monotonic() - start) * 1000)
    return version, sorted(times[1:])[18]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    build = parser.add_mutually_exclusive_group()
    build.add_argument("--binary", type=Path, help="use this existing binary")
    build.add_argument("--release", action="store_true", help="measure a stripped release build")
    parser.add_argument("--replay-session", type=Path, help="locally model a saved research session")
    parser.add_argument("--replay-fixed-tokens", type=int, default=3800)
    parser.add_argument("--output", type=Path, help="JSON report path (default: a new temporary file)")
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--resources-only", action="store_true", help="measure startup, gateway RSS and live prompt overhead only")
    parser.add_argument("--ez-only", action="store_true", help="run the live suite without Claude Code")
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--jobs", type=int, default=1, help="concurrent live trials")
    parser.add_argument("--timeout", type=float, default=90)
    parser.add_argument("--ez-model")
    parser.add_argument("--ez-url")
    parser.add_argument("--claude-model")
    parser.add_argument("--claude-url", help="override the Claude API base URL")
    parser.add_argument("--claude", default=shutil.which("claude"))
    parser.add_argument("--claude-budget", type=float)
    parser.add_argument("--effort", default="medium")
    args = parser.parse_args()
    if args.jobs < 1 or (args.jobs != 1 and not args.live):
        parser.error("--jobs must be positive and requires live mode when greater than one")
    if args.replay_fixed_tokens < 0:
        parser.error("--replay-fixed-tokens must be nonnegative")
    if args.timeout <= 0:
        parser.error("--timeout must be positive")
    if args.ez_only and not args.live:
        parser.error("--ez-only requires --live")
    compare = args.live and not (args.ez_only or args.resources_only)
    if args.live:
        args.ez_model = args.ez_model or os.getenv("EZHARNESS_MODEL")
        args.ez_url = args.ez_url or os.getenv("EZHARNESS_BASE_URL")
        if not all((args.ez_model, args.ez_url, os.getenv("EZHARNESS_API_KEY"))):
            parser.error("live requires the ezharness model, endpoint and API key")
        if args.trials < 3 and not args.resources_only:
            parser.error("live requires at least three trials per task")
        if compare and (not all((args.claude_model, args.claude, args.claude_budget, os.getenv("ANTHROPIC_API_KEY")))
                        or args.claude_budget <= 0):
            parser.error("comparison requires Claude CLI, model, positive budget and API key. Use --ez-only for an ezharness baseline.")
        if not args.resources_only and (not shutil.which("bwrap") or subprocess.run(
            ["bwrap", "--unshare-all", "--ro-bind", "/", "/", "true"], capture_output=True
        ).returncode):
            parser.error("live requires working bubblewrap for the Rust grader")
    core_crates = None
    profile = "external"
    if args.binary is None:
        profile = "release" if args.release else "debug"
        flags = ["--release"] if args.release else []
        subprocess.run(["cargo", "build", "--locked", "-q", *flags], cwd=ROOT, check=True)
        tree = subprocess.check_output(["cargo", "tree", "--locked", "-p", "ezharness",
                                        "-e", "normal,build", "--prefix", "none", "--format", "{p}"], text=True)
        core_crates = len({line.removesuffix(" (*)") for line in tree.splitlines()[1:] if line})
    binary = (args.binary or ROOT / "target" / profile / "ezharness").resolve(strict=True)
    version, latency = startup(binary)
    tasks = [] if args.resources_only else suite()
    suite_hash = sha256(Path(__file__).read_bytes() + (ROOT / "bench/resources.py").read_bytes()).hexdigest()
    engines_under_test = ("ezharness", "claude-code") if compare else ("ezharness",)
    cases = [(task, engine, number) for number in range(1, (args.trials if args.live else 1) + 1)
             for task in (tasks if args.live else [*tasks[:3], verify_task()]) for engine in engines_under_test]

    def execute(case, server=None):
        task, engine, number = case
        row = trial(task, engine, binary, args, server, number)
        print(f"{engine:11} {task.name:22} {number}  {'PASS' if row['passed'] else 'FAIL'}  {row['stop']}  {row['seconds']:.2f}s", flush=True)
        return row

    if args.live:
        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            rows = list(pool.map(execute, cases))
    else:
        with HTTPServer(("127.0.0.1", 0), Endpoint) as server:
            thread = Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                rows = [execute(case, server) for case in cases]
            finally:
                server.shutdown()
                thread.join()
    engines = {row["engine"] for row in rows}
    summaries = {engine: aggregate([row for row in rows if row["engine"] == engine]) for engine in sorted(engines)}
    paired = []
    if compare:
        for task in tasks:
            counts = {engine: sum(row["passed"] for row in rows
                                  if row["task"] == task.name and row["engine"] == engine) for engine in engines}
            paired.append({"task": task.name, "passes": counts,
                           "ezharness_minus_claude": (counts["ezharness"] - counts["claude-code"]) / args.trials})
    interval = None
    if paired:
        differences = [task["ezharness_minus_claude"] for task in paired]
        rng = random.Random(0)
        samples = sorted(statistics.mean(rng.choices(differences, k=len(differences))) for _ in range(2000))
        interval = {"mean": statistics.mean(differences), "low": samples[50], "high": samples[1949],
                    "method": "95% percentile bootstrap over paired task differences"}
    prompt = None
    if args.live:
        prompt = {"no_plugins": fixed_input(binary, args, run, snapshot, 0),
                  "ten_sample_skill_plugins": fixed_input(binary, args, run, snapshot, 10),
                  "ten_sample_tool_plugins": fixed_input(binary, args, run, snapshot, 10, "tools")}
    rss = gateway_rss(binary)
    replay = research_replay(args.replay_session, args.replay_fixed_tokens) if args.replay_session else None
    result = {"schema_version": 1, "profile": "live" if args.live else "offline",
              "suite_sha256": suite_hash,
              "ezharness": {"version": version, "build_profile": profile, "sha256": sha256(binary.read_bytes()).hexdigest(),
                            "binary_bytes": binary.stat().st_size, "warm_version_p95_ms": latency},
              "comparison": {"scope": "configured stacks" if compare else "ezharness only" if args.live else "scripted smoke only",
                             "claude_version": subprocess.check_output([args.claude, "--version"], text=True).strip() if compare else None,
                             "ez_model": args.ez_model, "claude_model": args.claude_model,
                             "claude_custom_endpoint": bool(args.claude_url),
                             "effort": args.effort, "timeout_secs": args.timeout, "concurrent_trials": args.jobs,
                             "ez_max_tool_rounds": 12, "ez_reply_limit_tokens": 1024,
                             "claude_budget_usd_per_trial": args.claude_budget},
              "summaries": summaries, "paired_tasks": paired, "paired_interval": interval, "runs": rows}
    result["scorecard"] = {"binary_bytes": binary.stat().st_size, "warm_version_p95_ms": latency,
                           "claude_code": "live comparison" if compare else "not run",
                           "fixed_prompt_tokens": prompt, "gateway_rss_bytes": rss,
                           "research_replay": replay, "core_crates": core_crates}
    print(json.dumps({"summaries": summaries, **result["scorecard"]}, indent=2))
    report = json.dumps(result, indent=2, sort_keys=True) + "\n"
    if args.output is None:
        with tempfile.NamedTemporaryFile(mode="w", prefix="ezharness-bench-", suffix=".json", delete=False) as output:
            output.write(report)
            args.output = Path(output.name)
    else:
        args.output.write_text(report)
    print(f"Report saved to {args.output}")
    return int(not all(row["passed"] for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
