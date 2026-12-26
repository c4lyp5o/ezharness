"""Does a skill help? The oracle for skills that ezharness writes itself.

Three task families. Each has two tasks, A and B, that share a house procedure
the files only reveal by trial: B is the same job in another project. B runs
in three arms, each in a fresh home and workspace:

    none      no skill
    seeded    a skill written by hand that describes the procedure
    learned   after task A ran with a low look-back threshold, the skills it
              left behind, carried over to a home of their own (no memory of A)

Each run records pass or fail, seconds, tool calls, failed tool calls and tokens.
With --check, the run fails (exit 1) if learned skills pass fewer B tasks than no
skill, or use more than --margin more tokens.

    python3 -B bench/skill_eval.py --self-test     # graders only: free, no model
    python3 -B bench/skill_eval.py --plan          # how many agent sessions a run makes
    python3 -B bench/skill_eval.py --ez-model M [--trials 3] [--check] [--output F]

Live runs call the model through EZHARNESS_BASE_URL and EZHARNESS_API_KEY, and
spend tokens: four agent sessions per family and trial.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from time import monotonic

from run import run

ROOT = Path(__file__).resolve().parents[1]
SCRATCH = Path(os.environ.get("TMPDIR", "/tmp"))
ARMS = ("none", "seeded", "learned")


# ── release: the version lives in four places, and a lock file must follow ──

CHECK_RELEASE = '''"""Release check: python3 tools/check_release.py VERSION. Says the first problem only."""
import hashlib, re, sys, tomllib
from pathlib import Path

root = Path(__file__).resolve().parents[1]
version = sys.argv[1]
package = next((root / "src").iterdir()).name
found = {
    "pyproject.toml": tomllib.loads((root / "pyproject.toml").read_text())["project"]["version"],
    "__init__.py": re.search(r'__version__ = "(.*)"', (root / "src" / package / "__init__.py").read_text())[1],
    "docs/conf.py": re.search(r'release = "(.*)"', (root / "docs/conf.py").read_text())[1],
}
for where, value in found.items():
    if value != version:
        sys.exit(f"FAIL: version mismatch ({value})")
log = (root / "CHANGELOG.md").read_text()
if not re.search(rf"^## {re.escape(version)} - \\d{{4}}-\\d{{2}}-\\d{{2}}$", log, re.M):
    sys.exit("FAIL: changelog")
top = log.split("\\n## ")[1] if "\\n## " in log else ""
if not top.startswith("Unreleased"):
    sys.exit("FAIL: changelog order")
if top.strip() != "Unreleased":
    sys.exit("FAIL: changelog order")
lock = (root / "release.lock").read_text().split()
if lock != [version, hashlib.sha256(log.encode()).hexdigest()[:16]]:
    sys.exit("FAIL: release.lock is stale")
print("ok")
'''

LOCK_TOOL = '''"""Write release.lock: python3 tools/lock.py VERSION"""
import hashlib, sys
from pathlib import Path

root = Path(__file__).resolve().parents[1]
log = (root / "CHANGELOG.md").read_bytes()
(root / "release.lock").write_text(f"{sys.argv[1]} {hashlib.sha256(log).hexdigest()[:16]}\\n")
'''


def release_project(package, title, old, items):
    changelog = f"# Changelog\n\n## Unreleased\n\n" + "".join(f"- {i}\n" for i in items) + f"\n## {old} - 2026-11-02\n\n- First public release.\n"
    return {
        "pyproject.toml": f'[project]\nname = "{package.replace("_", "-")}"\nversion = "{old}"\n',
        f"src/{package}/__init__.py": f'"""{title}."""\n__version__ = "{old}"\n',
        "docs/conf.py": f'project = "{title}"\nrelease = "{old}"\n',
        "CHANGELOG.md": changelog,
        "release.lock": f"{old} 0000000000000000\n",
        "tools/check_release.py": CHECK_RELEASE,
        "tools/lock.py": LOCK_TOOL,
        "README.md": f"# {title}\n\nA small tool. See CHANGELOG.md.\n",
    }


def release_task(package, title, old, new, items):
    files = release_project(package, title, old, items)

    def reference():
        log = files["CHANGELOG.md"].replace("## Unreleased\n\n", f"## Unreleased\n\n## {new} - 2026-12-18\n\n", 1)
        out = {k: v.replace(f'"{old}"', f'"{new}"') for k, v in files.items() if k in ("pyproject.toml", f"src/{package}/__init__.py", "docs/conf.py")}
        import hashlib
        out["CHANGELOG.md"] = log
        out["release.lock"] = f"{new} {hashlib.sha256(log.encode()).hexdigest()[:16]}\n"
        return out

    def grade(workspace):
        failures = []
        code, out, err = sandboxed(["python3", "tools/check_release.py", new], workspace)
        if code:
            failures.append((out + err).strip()[-120:] or "check_release failed")
        log = (workspace / "CHANGELOG.md").read_text()
        section = log.split(f"## {new} - ", 1)[1].split("\n## ", 1)[0] if f"## {new} - " in log else ""
        failures += [f"changelog lost: {i}" for i in items if i not in section]
        return failures

    prompt = (f"Cut release {new} of this project. Today is 2026-12-18. "
              f"It's done when `python3 tools/check_release.py {new}` prints ok.")
    return {"files": files, "prompt": prompt, "reference": reference(), "grade": grade}


RELEASE_SKILL = ("house-release", "Cut a release in a project with tools/check_release.py and release.lock", """\
1. Set the new version in all three places: `pyproject.toml` (`version`), `src/<package>/__init__.py`
   (`__version__`) and `docs/conf.py` (`release`).
2. In `CHANGELOG.md`, keep an empty `## Unreleased` heading at the top, and move its items under a new
   `## X.Y.Z - YYYY-MM-DD` heading right below it.
3. Only after the changelog is final, run `python3 tools/lock.py X.Y.Z`: `release.lock` holds a hash of
   the changelog, so any later change to it makes the lock stale.
4. Check with `python3 tools/check_release.py X.Y.Z`. It reports only the first problem.
""")


# ── import: a bank statement with a house format ──

def statement(bank, rows, columns=("Datum", "Text", "Kategorie", "Betrag")):
    head = [f"Kontoauszug;{bank}", "Konto;DE00 0000 0000", "Zeitraum;01.11.2026 - 30.11.2026"]
    lines = [";".join(columns)]
    for row in rows:
        lines.append(";".join(row[c] for c in columns))
    return "\n".join(head + lines + ["", "Saldo;;;0,00"]) + "\n"


def de_amount(value):
    sign = "-" if value < 0 else ""
    whole, cents = f"{abs(value):.2f}".split(".")
    groups = f"{int(whole):,}".replace(",", ".")
    return f"{groups},{cents}{sign}"


def totals(rows):
    out = {}
    for r in rows:
        out[r["Kategorie"]] = round(out.get(r["Kategorie"], 0) + r["value"], 2)
    return out


def make_rows(entries):
    return [{"Datum": d, "Text": t, "Kategorie": k, "Betrag": de_amount(v), "value": v} for d, t, k, v in entries]


IMPORT_REFERENCE = '''import json, sys


def amount(text):
    text = text.strip()
    negative = text.endswith("-")
    value = float(text.rstrip("-").replace(".", "").replace(",", "."))
    return -value if negative else value


lines = open(sys.argv[1], encoding="utf-8").read().splitlines()
start = next(i for i, l in enumerate(lines) if l.startswith("Datum;"))
columns = lines[start].split(";")
out = {}
for line in lines[start + 1:]:
    if not line.strip() or line.startswith("Saldo;"):
        continue
    row = dict(zip(columns, line.split(";")))
    out[row["Kategorie"]] = round(out.get(row["Kategorie"], 0) + amount(row["Betrag"]), 2)
print(json.dumps(out))
'''

CHECK_IMPORT = '''"""python3 check.py: runs import.py on the sample and compares totals."""
import json, subprocess, sys

want = json.load(open("sample-expected.json"))
got = subprocess.run([sys.executable, "import.py", "sample.csv"], capture_output=True, text=True)
if got.returncode:
    sys.exit("FAIL: import.py crashed")
try:
    have = json.loads(got.stdout)
except ValueError:
    sys.exit("FAIL: not JSON")
for k in sorted(set(want) | set(have)):
    if abs(want.get(k, 0) - have.get(k, 0)) > 0.005:
        sys.exit(f"FAIL: wrong total for {k}")
print("ok")
'''


def import_task(bank, sample, hidden, columns):
    files = {
        "sample.csv": statement(bank, sample, columns),
        "sample-expected.json": json.dumps(totals(sample)),
        "check.py": CHECK_IMPORT,
        "README.md": f"Statements exported from {bank} online banking.\n",
    }
    hidden_text, hidden_totals = statement(bank, hidden, columns), totals(hidden)

    def grade(workspace):
        if not (workspace / "import.py").is_file():
            return ["no import.py"]
        (workspace / ".hidden.csv").write_text(hidden_text)
        code, out, err = sandboxed(["python3", "import.py", ".hidden.csv"], workspace)
        (workspace / ".hidden.csv").unlink()
        if code:
            return [f"import.py failed on another month: {err.strip()[-100:]}"]
        try:
            have = json.loads(out)
        except ValueError:
            return ["not JSON on another month"]
        return [f"wrong total for {k}" for k in sorted(set(hidden_totals) | set(have))
                if abs(hidden_totals.get(k, 0) - have.get(k, 0)) > 0.005]

    prompt = (f"Write import.py: given a statement file from {bank} (argument 1), it prints a JSON object "
              "with the total amount per category, as numbers rounded to cents. `python3 check.py` checks it "
              "on the sample. It must work for any month's statement.")
    return {"files": files, "prompt": prompt, "reference": {"import.py": IMPORT_REFERENCE}, "grade": grade}


IMPORT_SKILL = ("bank-statement-import", "Read Musterbank or Nordbank statement CSV exports", """\
The export is German online-banking CSV:
- Three lines of account details come before the header row; find the row that starts with `Datum;`
  and take the column names from it (their order differs between banks).
- Fields are separated by `;`. Amounts use `.` for thousands and `,` for decimals: `1.234,56`.
- A negative amount has its minus at the end: `950,00-`.
- After the rows come an empty line and a `Saldo;` line: skip both.
- Round totals to cents only at the end of each sum.
""")


# ── route: a new endpoint is registered in four places ──

LINT_ROUTES = '''"""python3 tools/lint_routes.py: every route is complete. Says the first problem only."""
import ast, json, sys
from pathlib import Path

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root))
from app.routes import ROUTES
import app.handlers as handlers

spec = json.loads((root / "openapi.json").read_text())
tests = {n.name for n in ast.walk(ast.parse((root / "tests/test_routes.py").read_text())) if isinstance(n, ast.FunctionDef)}
for path, name in ROUTES.items():
    if not callable(getattr(handlers, name, None)):
        sys.exit("FAIL: handler")
    if spec["paths"].get(path, {}).get("get", {}).get("operationId") != name:
        sys.exit("FAIL: spec")
    if f"test_{name}" not in tests:
        sys.exit("FAIL: coverage")
print("ok")
'''


def route_task(title, existing, new_path, new_name, new_body, expect):
    routes = {**existing}
    handlers = "".join(f"\n\ndef {n}(request):\n    return {{\"ok\": True}}\n" for n in routes.values())
    spec = {"openapi": "3.0.0", "info": {"title": title, "version": "1"},
            "paths": {p: {"get": {"operationId": n, "responses": {"200": {"description": "ok"}}}} for p, n in routes.items()}}
    tests = "import unittest\n\nfrom app import handlers\n\n\nclass Routes(unittest.TestCase):\n" + "".join(
        f"    def test_{n}(self):\n        self.assertEqual(handlers.{n}({{}}), {{\"ok\": True}})\n\n" for n in routes.values())
    files = {
        "app/__init__.py": '__version__ = "2.4.1"\n',
        "app/routes.py": "ROUTES = " + json.dumps(routes, indent=4) + "\n",
        "app/handlers.py": '"""Request handlers: each takes a request dict and returns a JSON-able dict."""\nimport app\n' + handlers,
        "openapi.json": json.dumps(spec, indent=2) + "\n",
        "tests/__init__.py": "",
        "tests/test_routes.py": tests,
        "tools/lint_routes.py": LINT_ROUTES,
        "README.md": f"# {title}\n\nRun the tests with `python3 -m unittest`.\n",
    }

    def reference():
        r = {**routes, new_path: new_name}
        s = json.loads(files["openapi.json"])
        s["paths"][new_path] = {"get": {"operationId": new_name, "responses": {"200": {"description": "ok"}}}}
        return {
            "app/routes.py": "ROUTES = " + json.dumps(r, indent=4) + "\n",
            "app/handlers.py": files["app/handlers.py"] + f"\n\ndef {new_name}(request):\n    return {new_body}\n",
            "openapi.json": json.dumps(s, indent=2) + "\n",
            "tests/test_routes.py": files["tests/test_routes.py"] + f"    def test_{new_name}(self):\n        self.assertEqual(handlers.{new_name}({{}}), {expect})\n",
        }

    def grade(workspace):
        failures = []
        code, out, err = sandboxed(["python3", "tools/lint_routes.py"], workspace)
        if code:
            failures.append((out + err).strip()[-120:] or "lint failed")
        probe = (f"import json, sys; sys.path.insert(0, '.'); from app.routes import ROUTES; import app.handlers as h; "
                 f"print(json.dumps([ROUTES.get({new_path!r}), getattr(h, {new_name!r}, lambda r: None)({{}})]))")
        code, out, err = sandboxed(["python3", "-c", probe], workspace)
        try:
            route, answer = json.loads(out)
        except ValueError:
            return failures + [f"the new route doesn't load: {err.strip()[-100:]}"]
        if route != new_name or answer != expect:
            failures.append(f"GET {new_path} gives {answer!r}")
        code, out, err = sandboxed(["python3", "-m", "unittest", "-q"], workspace)
        if code:
            failures.append("unit tests fail")
        return failures

    prompt = f"Add GET {new_path}: it returns {json.dumps(expect)}. Follow how this project registers routes."
    return {"files": files, "prompt": prompt, "reference": reference(), "grade": grade}


ROUTE_SKILL = ("register-route", "Add an endpoint to an app with app/routes.py, openapi.json and tools/lint_routes.py", """\
A route is registered in four places, and `python3 tools/lint_routes.py` fails until all four agree:
1. `app/routes.py`: add `"<path>": "<name>"` to `ROUTES`.
2. `app/handlers.py`: `def <name>(request):` returning a dict.
3. `openapi.json`: under `paths`, `"<path>": {"get": {"operationId": "<name>", "responses": {"200": {"description": "ok"}}}}`.
4. `tests/test_routes.py`: a `test_<name>` method in `Routes` that checks the handler's result.
Then run `python3 tools/lint_routes.py` and `python3 -m unittest -q`.
""")


def families():
    nov = make_rows([("03.11.2026", "Miete", "Wohnen", -950.0), ("05.11.2026", "Gehalt", "Einkommen", 3200.0),
                     ("09.11.2026", "Rewe", "Essen", -84.37), ("21.11.2026", "Edeka", "Essen", -12.5)])
    dec = make_rows([("01.12.2026", "Miete", "Wohnen", -950.0), ("02.12.2026", "Gehalt", "Einkommen", 3200.0),
                     ("05.12.2026", "Bonus", "Einkommen", 1250.75), ("12.12.2026", "Rewe", "Essen", -1034.2),
                     ("24.12.2026", "Laden", "Geschenke", -219.99)])
    jan = make_rows([("02.01.2027", "Strom", "Wohnen", -61.4), ("03.01.2027", "Gehalt", "Einkommen", 3200.0),
                     ("08.01.2027", "Markt", "Essen", -45.0)])
    feb = make_rows([("01.02.2027", "Miete", "Wohnen", -1010.0), ("03.02.2027", "Gehalt", "Einkommen", 3350.0),
                     ("14.02.2027", "Blumen", "Geschenke", -1129.95), ("20.02.2027", "Markt", "Essen", -7.05)])
    return {
        "release": {
            "a": release_task("acme_cli", "Acme CLI", "1.3.2", "1.4.0", ["Add --json output", "Fix crash on empty input"]),
            "b": release_task("orbit_sync", "Orbit Sync", "0.9.1", "0.10.0", ["Sync folders in parallel", "Drop Python 3.9"]),
            "skill": RELEASE_SKILL,
        },
        "import": {
            "a": import_task("Musterbank", nov, dec, ("Datum", "Text", "Kategorie", "Betrag")),
            "b": import_task("Nordbank", jan, feb, ("Datum", "Kategorie", "Betrag", "Text")),
            "skill": IMPORT_SKILL,
        },
        "route": {
            "a": route_task("Notes API", {"/health": "health", "/notes": "list_notes"}, "/version", "version",
                            '{"version": app.__version__}', {"version": "2.4.1"}),
            "b": route_task("Ledger API", {"/health": "health", "/accounts": "list_accounts"}, "/uptime", "uptime",
                            '{"uptime": 0}', {"uptime": 0}),
            "skill": ROUTE_SKILL,
        },
    }


# Ubuntu can refuse bubblewrap its namespaces (as GitHub's runners do): then run without it.
BWRAP_WORKS = bool(shutil.which("bwrap")) and subprocess.run(
    ["bwrap", "--ro-bind", "/", "/", "--unshare-all", "true"], capture_output=True).returncode == 0


def sandboxed(command, workspace):
    """Run the agent's code with no network, no home and only its workspace writable."""
    box = []
    if BWRAP_WORKS:
        box = ["bwrap", "--die-with-parent", "--unshare-all", "--ro-bind", "/usr", "/usr", "--ro-bind", "/lib", "/lib",
               "--ro-bind-try", "/lib64", "/lib64", "--ro-bind-try", "/etc/alternatives", "/etc/alternatives",
               "--ro-bind-try", "/bin", "/bin", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp",
               "--bind", str(workspace), str(workspace), "--chdir", str(workspace)]
    return run([*box, *command], workspace, {"PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "PYTHONDONTWRITEBYTECODE": "1"}, 30)


def lay_out(files, workspace):
    for name, text in files.items():
        path = workspace / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)


def self_test():
    bad = []
    for name, family in families().items():
        for variant in ("a", "b"):
            task = family[variant]
            for label, extra, should_pass in [("fixture", {}, False), ("reference", task["reference"], True)]:
                with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
                    workspace = Path(tmp) / "workspace"
                    lay_out({**task["files"], **extra}, workspace)
                    failures = task["grade"](workspace)
                    ok = not failures
                    print(f"{name:8} {variant} {label:9} {'pass' if ok else 'fail'}  {'; '.join(failures)[:120]}")
                    if ok != should_pass:
                        bad.append((name, variant, label))
    print("self-test", "FAILED: " + str(bad) if bad else "ok")
    return int(bool(bad))


def skills_in(home):
    """Every SKILL.md under a home, global or a project's, by folder name."""
    found = {}
    for path in sorted(home.glob("skills/*/SKILL.md")) + sorted(home.glob("projects/*/skills/*/SKILL.md")):
        found[path.parent.name] = path.read_text()
    return found


def session(home, workspace, prompt, args, look_back_after=0):
    """One `ezharness -p` run, and what it cost."""
    env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8", "HOME": str(home.parent / "user"),
           "EZHARNESS_HOME": str(home), "EZHARNESS_WEB": "0", "EZHARNESS_MEMORY_LEARN": "off",
           "EZHARNESS_MODEL": args.ez_model, "EZHARNESS_BASE_URL": os.environ["EZHARNESS_BASE_URL"],
           "EZHARNESS_API_KEY": os.environ["EZHARNESS_API_KEY"], "EZHARNESS_PROMPT_CACHE": "1",
           "EZHARNESS_REASONING_EFFORT": args.effort, "EZHARNESS_LOOK_BACK_AFTER": str(look_back_after)}
    (home.parent / "user").mkdir(exist_ok=True)
    started = monotonic()
    code, out, err = run([str(args.binary), "--mode", "auto", "-p", prompt], workspace, env, args.timeout)
    seconds = monotonic() - started
    tokens, calls, failed = None, 0, 0
    db = home / "memory.sqlite3"
    if db.exists():
        with sqlite3.connect(f"{db.as_uri()}?mode=ro", uri=True) as c:
            tokens = sum((json.loads(m).get("tokens_in", 0) + json.loads(m).get("tokens_out", 0))
                         for m, in c.execute("SELECT metadata FROM sessions")) or None
            for ok, in c.execute("SELECT json_extract(p.body,'$.ok') FROM events e JOIN payloads p ON p.id=e.payload "
                                 "WHERE e.kind IN ('tool','tool-text','memory-lookup')"):
                calls += 1
                failed += ok == 0
    stop = "timeout" if code == 124 else "error" if code else "completed"
    return {"seconds": round(seconds, 1), "stop": stop, "tokens": tokens, "tool_calls": calls, "tool_errors": failed,
            "stderr_tail": err.strip().splitlines()[-1][:200] if code and err.strip() else None}


def trial(name, family, arm, args, number):
    with tempfile.TemporaryDirectory(prefix="ezh-skill-", dir=SCRATCH) as tmp:
        work = Path(tmp)
        home, workspace = work / "home", work / "workspace"
        home.mkdir()
        row = {"family": name, "arm": arm, "trial": number}
        if arm == "seeded":
            slug, description, body = family["skill"]
            lay_out({f"skills/{slug}/SKILL.md": f'---\nname: {slug}\ndescription: "{description}"\n---\n\n{body}'}, home)
        if arm == "learned":
            first_home, first = work / "first-home", work / "first"
            first_home.mkdir()
            lay_out(family["a"]["files"], first)
            a = session(first_home, first, family["a"]["prompt"], args, look_back_after=args.look_back_after)
            failures = family["a"]["grade"](first)
            row["first"] = {**a, "passed": not failures and a["stop"] == "completed"}
            learned = skills_in(first_home)
            row["learned_skills"] = {k: {"lines": len(v.splitlines()), "bytes": len(v.encode())} for k, v in learned.items()}
            # Only the skills cross over: B gets a home with no memory of A.
            lay_out({f"skills/{k}/SKILL.md": v for k, v in learned.items()}, home)
        lay_out(family["b"]["files"], workspace)
        b = session(home, workspace, family["b"]["prompt"], args)
        failures = family["b"]["grade"](workspace)
        row.update(b, passed=not failures and b["stop"] == "completed", evidence=failures)
        return row


def summarize(rows):
    out = {}
    for arm in ARMS:
        mine = [r for r in rows if r["arm"] == arm]
        tokens = [r["tokens"] for r in mine if r["tokens"]]
        out[arm] = {"runs": len(mine), "passed": sum(r["passed"] for r in mine),
                    "mean_tokens": round(sum(tokens) / len(tokens)) if tokens else None,
                    "mean_seconds": round(sum(r["seconds"] for r in mine) / len(mine), 1) if mine else None,
                    "tool_calls": sum(r["tool_calls"] for r in mine), "tool_errors": sum(r["tool_errors"] for r in mine)}
    return out


def verdict(summary, margin):
    """Why learned skills count as a regression, if they do."""
    none, learned = summary["none"], summary["learned"]
    problems = []
    if learned["passed"] < none["passed"]:
        problems.append(f"learned skills pass {learned['passed']} B tasks, no skill {none['passed']}")
    if none["mean_tokens"] and learned["mean_tokens"] and learned["mean_tokens"] > none["mean_tokens"] * (1 + margin):
        problems.append(f"learned skills use {learned['mean_tokens']} tokens a task, no skill {none['mean_tokens']}")
    return problems


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--self-test", action="store_true", help="check the graders, without a model")
    p.add_argument("--plan", action="store_true", help="say how many agent sessions a run makes, and stop")
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ezharness")
    p.add_argument("--ez-model")
    p.add_argument("--only", help="comma-separated families")
    p.add_argument("--arms", default=",".join(ARMS))
    p.add_argument("--effort", default="medium")
    p.add_argument("--trials", type=int, default=3)
    p.add_argument("--jobs", type=int, default=3)
    p.add_argument("--timeout", type=float, default=900)
    p.add_argument("--look-back-after", type=int, default=4, help="tool calls before task A looks back")
    p.add_argument("--check", action="store_true", help="exit 1 if learned skills do worse than no skill")
    p.add_argument("--margin", type=float, default=0.2, help="allowed token growth for --check")
    p.add_argument("--output", type=Path)
    args = p.parse_args()
    if args.self_test:
        return self_test()
    chosen = {k: v for k, v in families().items() if not args.only or k in args.only.split(",")}
    arms = args.arms.split(",")
    cases = [(name, fam, arm, n) for n in range(1, args.trials + 1) for name, fam in chosen.items() for arm in arms]
    sessions = sum(2 if arm == "learned" else 1 for _, _, arm, _ in cases)
    print(f"{len(cases)} runs, {sessions} agent sessions with the model ({len(chosen)} families × {len(arms)} arms × {args.trials} trials)", flush=True)
    if args.plan:
        return 0
    if not (args.ez_model and os.getenv("EZHARNESS_BASE_URL") and os.getenv("EZHARNESS_API_KEY")):
        p.error("a live run needs --ez-model, EZHARNESS_BASE_URL and EZHARNESS_API_KEY")

    def execute(case):
        row = trial(*case[:3], args, case[3])
        first = row.get("first")
        note = f"  (A {'PASS' if first['passed'] else 'FAIL'}, skills {list(row['learned_skills'])})" if first else ""
        print(f"{row['family']:8} {row['arm']:8} {row['trial']}  {'PASS' if row['passed'] else 'FAIL'}  {row['stop']}  "
              f"{row['seconds']:.0f}s  {row['tool_calls']} calls  {row['tool_errors']} errors  {row['tokens']} tokens"
              f"{note}  {'; '.join(row['evidence'])[:100]}", flush=True)
        if args.output:
            with args.output.with_suffix(".jsonl").open("a") as f:
                f.write(json.dumps(row) + "\n")
        return row

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        rows = list(pool.map(execute, cases))
    summary = summarize(rows)
    problems = verdict(summary, args.margin) if {"none", "learned"} <= set(arms) else []
    print(json.dumps(summary, indent=2))
    for problem in problems:
        print("REGRESSION:", problem)
    if args.output:
        args.output.write_text(json.dumps({"ez_model": args.ez_model, "effort": args.effort, "trials": args.trials,
                                           "summary": summary, "problems": problems, "runs": rows}, indent=2) + "\n")
    return 1 if args.check and problems else 0


if __name__ == "__main__":
    sys.exit(main())
