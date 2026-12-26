"""Measure a fresh gateway and provider-reported first-request input."""

from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import tempfile
from time import monotonic, sleep


CONNECTOR = """#!/usr/bin/python3
import json
import sys
for line in sys.stdin:
    message = json.loads(line)
    if message["type"] == "hello":
        print(json.dumps({"type": "ready", "protocol": 1, "network": "fixture",
                          "account": "fixture", "max_len": 6000}), flush=True)
    if message["type"] == "shutdown":
        break
"""


SAMPLE_TOOL = """#!/bin/sh
cat
"""


def sample_plugins(home, kind):
    enabled = {}
    for index in range(10):
        name = f"sample-{index}"
        folder = home / "plugins" / name
        manifest = {"name": name, "description": "Benchmark sample"}
        if kind == "skills":
            skill = folder / "skills" / name / "SKILL.md"
            skill.parent.mkdir(parents=True)
            skill.write_text(f"---\nname: {name}\ndescription: Read a sample policy for project {index}.\n---\n"
                             f"# Sample policy\nReview the fixture requirement for project {index}.\n")
            manifest["skills"] = "skills"
        else:
            folder.mkdir(parents=True)
            (folder / "run").write_text(SAMPLE_TOOL)
            (folder / "run").chmod(0o755)
            manifest["tools"] = [{
                "name": "lookup", "description": f"Read a sample policy for project {index}", "run": "run",
                "input": {"type": "object", "properties": {"section": {"type": "string", "description": "Policy section"}},
                          "required": ["section"]}}]
        (folder / "plugin.json").write_text(json.dumps(manifest))
        digest = sha256()
        for path in sorted(p for p in folder.rglob("*") if p.is_file()):
            rel = os.fsencode(path.relative_to(folder))
            data = path.read_bytes()
            digest.update(len(rel).to_bytes(8, "little"))
            digest.update(rel)
            digest.update(bytes([int(bool(path.stat().st_mode & 0o111))]))
            digest.update(len(data).to_bytes(8, "little"))
            digest.update(data)
        enabled[name] = digest.hexdigest()
    (home / "plugins.json").write_text(json.dumps({"enabled": enabled}))


def gateway_rss(binary):
    with tempfile.TemporaryDirectory(prefix="ezharness-gateway-", dir="/tmp") as tmp:
        root = Path(tmp)
        home, work = root / "home", root / "work"
        work.mkdir()
        state = home / "connectors/matrix"
        state.mkdir(parents=True)
        (state / "session.json").write_text("{}")
        connector = root / "connector"
        connector.write_text(CONNECTOR)
        connector.chmod(0o700)
        env = {"HOME": str(home), "PATH": os.environ["PATH"], "EZHARNESS_HOME": str(home),
               "EZHARNESS_MODEL": "fixture", "EZHARNESS_BASE_URL": "http://127.0.0.1:9/v1",
               "EZHARNESS_GATEWAY_ALLOW": "@fixture:example.org"}
        with tempfile.TemporaryFile() as log, subprocess.Popen(
            [str(binary), "gateway", "--connector", str(connector)], cwd=work, env=env,
            stdout=subprocess.DEVNULL, stderr=log,
        ) as proc:
            try:
                deadline = monotonic() + 5
                offset = 0
                lines = b""
                while proc.poll() is None and monotonic() < deadline:
                    chunk = os.pread(log.fileno(), 16384, offset)
                    offset += len(chunk)
                    lines += chunk
                    if b"connected to fixture as fixture" in lines:
                        sleep(0.25)
                        for line in Path(f"/proc/{proc.pid}/status").read_text().splitlines():
                            if line.startswith("VmRSS:"):
                                return int(line.split()[1]) * 1024
                    sleep(0.05)
                return None
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()


def fixed_input(binary, args, run, snapshot, plugin_count, kind="skills"):
    with tempfile.TemporaryDirectory(prefix="ezharness-prompt-", dir="/tmp") as tmp:
        home, work = Path(tmp) / "home", Path(tmp) / "work"
        home.mkdir()
        work.mkdir()
        if plugin_count:
            sample_plugins(home, kind)
        env = {"HOME": str(home), "PATH": os.environ["PATH"], "EZHARNESS_HOME": str(home),
               "EZHARNESS_MODEL": args.ez_model, "EZHARNESS_BASE_URL": args.ez_url,
               "EZHARNESS_API_KEY": os.environ["EZHARNESS_API_KEY"],
               "EZHARNESS_REASONING_EFFORT": args.effort, "EZHARNESS_MAX_OUTPUT_TOKENS": "1024"}
        if plugin_count:
            code, listed, _ = run([str(binary), "plugins", "list"], work, env, 10)
            if code or sum("on" in line.split() for line in listed.splitlines() if "sample-" in line) != plugin_count:
                return None
        code, _, _ = run([str(binary), "-p", "Reply OK."], work, env, args.timeout)
        meta, tools, _ = snapshot(work)
        usage = meta.get("usage_by_model", {}).get(args.ez_model, {}).get("chat", {})
        if code or tools or usage.get("attempts") != 1 or usage.get("reported") != 1:
            return None
        return usage["input"]


def research_replay(path, fixed_tokens):
    """Calibrate local byte counts to historical usage without sending the transcript."""
    with path.open() as stream:
        meta = json.loads(next(stream))
        messages = [json.loads(line) for line in stream if line.strip()]

    def total_bytes(limit=None):
        prefix = total = requests = 0
        for message in messages:
            if message["role"] == "assistant":
                total += prefix
                requests += 1
            if limit is not None and message["role"] == "tool" and isinstance(message["content"], str):
                message = {**message, "content": message["content"][:limit]}
            prefix += len(json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode())
        return total, requests

    original, requests = total_bytes()
    measured = meta["tokens_in"]
    fixed = fixed_tokens * requests
    if not original or fixed >= measured:
        raise ValueError("historical trace has no calibratable input usage")
    estimates = {}
    for limit in (4000, 6000):
        clipped, _ = total_bytes(limit)
        estimates[str(limit)] = round(fixed + (measured - fixed) * clipped / original)
    return {"rounds": requests, "recorded_input_tokens": measured,
            "fixed_input_tokens_per_round": fixed_tokens,
            "estimated_input_tokens_by_max_tool_chars": estimates,
            "method": "cumulative message JSON bytes calibrated to recorded session input",
            "recorded_cache_tokens": None}
