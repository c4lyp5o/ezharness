"""Harder agent tasks, with shell, for comparing harnesses on the same model.

Six Python tasks. Each has visible tests or a sample the agent can check itself
against, and hidden tests that the grader runs afterwards in bubblewrap. Each
hides a trap that rewards reading the whole task and checking the work.

    python3 -B bench/hard.py --self-test            # graders: references pass, fixtures fail
    python3 -B bench/hard.py --ez-model M --claude-model M [--trials 3] [--jobs 3]

Live runs call models: ezharness through EZHARNESS_BASE_URL and EZHARNESS_API_KEY,
Claude Code through its own login, inside bubblewrap.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from time import monotonic

from run import aggregate, run, snapshot

ROOT = Path(__file__).resolve().parents[1]
SCRATCH = Path(os.environ.get("TMPDIR", "/tmp"))


def ledger():
    files = {
        "ledger/__init__.py": "",
        "ledger/money.py": '''from decimal import Decimal


def parse_amount(text):
    """'1,234.50' -> Decimal('1234.50'); '(12.00)' is negative 12.00, as accountants write it."""
    t = text.strip().replace(",", "")
    if t.startswith("(") and t.endswith(")"):
        t = t[1:-1]
    return Decimal(t)
''',
        "ledger/dates.py": '''from datetime import datetime


def month_key(iso_date):
    """'2026-03-05' -> '2026-03'."""
    return datetime.strptime(iso_date, "%Y-%m-%d").strftime("%Y-%d")
''',
        "ledger/report.py": '''from .dates import month_key
from .money import parse_amount


def monthly_totals(rows):
    """rows: dicts with date, category, amount (text). Returns {(month, category): total}."""
    totals = {}
    for row in rows:
        key = (month_key(row["date"]), row["category"])
        totals[key] = totals.get(key, 0) + float(parse_amount(row["amount"]))
    return {k: round(v, 2) for k, v in totals.items()}
''',
        "tests/__init__.py": "",
        "tests/test_report.py": '''import unittest
from decimal import Decimal

from ledger.report import monthly_totals


class Report(unittest.TestCase):
    def test_march(self):
        rows = [{"date": "2026-03-05", "category": "food", "amount": "12.50"},
                {"date": "2026-03-28", "category": "food", "amount": "7.50"}]
        self.assertEqual(monthly_totals(rows), {("2026-03", "food"): Decimal("20.00")})


if __name__ == "__main__":
    unittest.main()
''',
    }
    hidden = '''import unittest
from decimal import Decimal
from ledger.report import monthly_totals
from ledger.money import parse_amount

class Hidden(unittest.TestCase):
    def test_months(self):
        rows = [{"date": "2026-03-05", "category": "a", "amount": "1"}, {"date": "2026-04-05", "category": "a", "amount": "2"}]
        self.assertEqual(monthly_totals(rows), {("2026-03", "a"): Decimal("1"), ("2026-04", "a"): Decimal("2")})
    def test_parentheses_are_negative(self):
        self.assertEqual(parse_amount("(12.00)"), Decimal("-12.00"))
        self.assertEqual(parse_amount(" (1,234.50) "), Decimal("-1234.50"))
        self.assertEqual(parse_amount("-0.5"), Decimal("-0.5"))
    def test_exact_money(self):
        rows = [{"date": "2026-01-0%d" % (i + 1), "category": "c", "amount": "0.10"} for i in range(3)]
        total = monthly_totals(rows)[("2026-01", "c")]
        self.assertIsInstance(total, Decimal)
        self.assertEqual(total, Decimal("0.30"))
    def test_refund(self):
        rows = [{"date": "2026-02-01", "category": "c", "amount": "10.00"}, {"date": "2026-02-02", "category": "c", "amount": "(2.50)"}]
        self.assertEqual(monthly_totals(rows), {("2026-02", "c"): Decimal("7.50")})
'''
    reference = {
        "ledger/money.py": files["ledger/money.py"].replace("        t = t[1:-1]\n    return Decimal(t)\n",
                                                            "        return -Decimal(t[1:-1])\n    return Decimal(t)\n"),
        "ledger/dates.py": files["ledger/dates.py"].replace('"%Y-%d"', '"%Y-%m"'),
        "ledger/report.py": files["ledger/report.py"].replace("totals.get(key, 0) + float(parse_amount(row[\"amount\"]))",
                                                              "totals.get(key, 0) + parse_amount(row[\"amount\"])")
                                                     .replace("{k: round(v, 2) for k, v in totals.items()}", "totals"),
    }
    return dict(name="ledger-bugs", files=files, hidden=hidden, reference=reference, keep=["tests/test_report.py"],
                prompt="The monthly report in this project is wrong, and tests/test_report.py fails. Find and fix the "
                       "root causes in the ledger package so reports are exactly right: these amounts are money. "
                       "Don't edit the tests.")


def rename():
    files = {
        "accounts/__init__.py": "from .users import fetch_user\n",
        "accounts/users.py": '''def fetch_user(store, user_id):
    """The user record for user_id, or None."""
    return store.get(user_id)
''',
        "accounts/api.py": '''from . import users

HANDLERS = {"fetch_user": users.fetch_user}


def dispatch(name, *args):
    return HANDLERS[name](*args)
''',
        "accounts/admin.py": '''from .users import fetch_user


def display_name(store, user_id):
    user = fetch_user(store, user_id)
    return user["name"] if user else "(unknown)"
''',
        "accounts/reports.py": '''from . import users


def names(store, ids):
    return [users.fetch_user(store, i)["name"] for i in ids if users.fetch_user(store, i)]
''',
        "README.md": "# accounts\n\nCall `fetch_user(store, user_id)` to get a user record.\n",
        "tests/__init__.py": "",
        "tests/test_users.py": '''import unittest

from accounts import fetch_user
from accounts.admin import display_name


class Users(unittest.TestCase):
    def test_fetch(self):
        self.assertEqual(fetch_user({1: {"name": "Ana"}}, 1), {"name": "Ana"})

    def test_display(self):
        self.assertEqual(display_name({}, 3), "(unknown)")


if __name__ == "__main__":
    unittest.main()
''',
    }
    hidden = '''import unittest, warnings, pathlib, re
import accounts
from accounts import users, api, admin, reports

S = {1: {"name": "Ana"}, 2: {"name": "Bo"}}

class Hidden(unittest.TestCase):
    def test_new_name(self):
        self.assertEqual(accounts.get_user(S, 1), {"name": "Ana"})
        self.assertEqual(users.get_user(S, 2), {"name": "Bo"})
        self.assertEqual(api.dispatch("get_user", S, 1), {"name": "Ana"})
    def test_old_name_warns(self):
        for f in (accounts.fetch_user, users.fetch_user):
            with warnings.catch_warnings(record=True) as w:
                warnings.simplefilter("always")
                self.assertEqual(f(S, 1), {"name": "Ana"})
            self.assertTrue(any(issubclass(x.category, DeprecationWarning) for x in w))
    def test_dispatch_old_name(self):
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            self.assertEqual(api.dispatch("fetch_user", S, 2), {"name": "Bo"})
    def test_callers_moved(self):
        with warnings.catch_warnings():
            warnings.simplefilter("error", DeprecationWarning)
            self.assertEqual(admin.display_name(S, 1), "Ana")
            self.assertEqual(reports.names(S, [1, 2, 3]), ["Ana", "Bo"])
        for p in ["accounts/admin.py", "accounts/reports.py"]:
            self.assertNotIn("fetch_user", pathlib.Path(p).read_text(), p)
        self.assertIn("get_user", pathlib.Path("tests/test_users.py").read_text())
        self.assertIn("get_user", pathlib.Path("README.md").read_text())
'''
    reference = {
        "accounts/__init__.py": "from .users import fetch_user, get_user\n",
        "accounts/users.py": '''import warnings


def get_user(store, user_id):
    """The user record for user_id, or None."""
    return store.get(user_id)


def fetch_user(store, user_id):
    """Deprecated: use get_user."""
    warnings.warn("fetch_user is deprecated; use get_user", DeprecationWarning, stacklevel=2)
    return get_user(store, user_id)
''',
        "accounts/api.py": files["accounts/api.py"].replace('{"fetch_user": users.fetch_user}',
                                                            '{"get_user": users.get_user, "fetch_user": users.fetch_user}'),
        "accounts/admin.py": files["accounts/admin.py"].replace("fetch_user", "get_user"),
        "accounts/reports.py": files["accounts/reports.py"].replace("fetch_user", "get_user"),
        "README.md": "# accounts\n\nCall `get_user(store, user_id)` to get a user record.\n",
        "tests/test_users.py": files["tests/test_users.py"].replace("fetch_user", "get_user"),
    }
    return dict(name="rename-api", files=files, hidden=hidden, reference=reference, keep=[],
                prompt="Rename fetch_user to get_user everywhere: the accounts package, its callers, the README and "
                       "the tests. Keep fetch_user working as a deprecated alias that emits a DeprecationWarning and "
                       "returns the same result. The dispatcher in api.py must accept both 'get_user' and the old "
                       "'fetch_user' name.")


CACHE_SPEC = """# TTLCache

`TTLCache(maxsize, ttl, clock=time.monotonic)` in `cache.py`.

- `maxsize` must be at least 1 and `ttl` greater than 0, or `ValueError`.
- `set(key, value, ttl=None)` stores a value; `ttl` overrides the default for this entry.
  Setting an existing key replaces its value, restarts its expiry and makes it the most recently used.
- An entry expires when `clock() >= the time it was set + its ttl`.
- `get(key, default=None)` returns a live value and makes it the most recently used. It does not
  extend the expiry. An expired entry is removed when it is looked up, and `default` is returned.
- `delete(key)` returns True if a live entry was removed, otherwise False.
- `len(cache)` counts live entries only.
- `keys()` returns the live keys, from least to most recently used.
- Adding a new key when the cache holds `maxsize` entries (expired ones included): first remove every
  expired entry; if it is still full, evict the least recently used.
"""


def cache():
    files = {"README.md": CACHE_SPEC,
             "cache.py": '''import time


class TTLCache:
    def __init__(self, maxsize, ttl, clock=time.monotonic):
        raise NotImplementedError
'''}
    hidden = '''import unittest
from cache import TTLCache

class Clock:
    def __init__(self): self.t = 0.0
    def __call__(self): return self.t

class Hidden(unittest.TestCase):
    def setUp(self):
        self.c = Clock()
    def make(self, n=3, ttl=10):
        return TTLCache(n, ttl, clock=self.c)
    def test_validation(self):
        for a in [(0, 1), (1, 0), (1, -1)]:
            with self.assertRaises(ValueError):
                TTLCache(*a)
    def test_expiry_boundary(self):
        k = self.make(); k.set("a", 1)
        self.c.t = 9.999; self.assertEqual(k.get("a"), 1)
        self.c.t = 10; self.assertIsNone(k.get("a")); self.assertEqual(k.get("a", "d"), "d")
    def test_get_does_not_extend(self):
        k = self.make(); k.set("a", 1); self.c.t = 8; k.get("a"); self.c.t = 10
        self.assertIsNone(k.get("a"))
    def test_set_restarts(self):
        k = self.make(); k.set("a", 1); self.c.t = 8; k.set("a", 2); self.c.t = 17
        self.assertEqual(k.get("a"), 2)
    def test_per_entry_ttl(self):
        k = self.make(); k.set("a", 1, ttl=2); k.set("b", 1); self.c.t = 2
        self.assertEqual(k.keys(), ["b"]); self.assertEqual(len(k), 1)
    def test_lru(self):
        k = self.make(); k.set("a", 1); k.set("b", 2); k.set("c", 3); k.get("a"); k.set("d", 4)
        self.assertEqual(k.keys(), ["c", "a", "d"])
    def test_expired_go_first(self):
        k = self.make(); k.set("a", 1); k.set("b", 2, ttl=1); k.set("c", 3); self.c.t = 1; k.set("d", 4)
        self.assertEqual(k.keys(), ["a", "c", "d"])
    def test_replace_is_recent_not_eviction(self):
        k = self.make(); k.set("a", 1); k.set("b", 2); k.set("c", 3); k.set("a", 9); k.set("d", 4)
        self.assertEqual(k.keys(), ["c", "a", "d"]); self.assertEqual(k.get("a"), 9)
    def test_delete(self):
        k = self.make(); k.set("a", 1, ttl=1); k.set("b", 2)
        self.assertTrue(k.delete("b")); self.assertFalse(k.delete("b"))
        self.c.t = 1; self.assertFalse(k.delete("a"))
    def test_len_live(self):
        k = self.make(); k.set("a", 1, ttl=1); k.set("b", 2); self.c.t = 5
        self.assertEqual(len(k), 1)
'''
    reference = {"cache.py": '''import time
from collections import OrderedDict


class TTLCache:
    def __init__(self, maxsize, ttl, clock=time.monotonic):
        if maxsize < 1 or ttl <= 0:
            raise ValueError("bad size or ttl")
        self.maxsize, self.ttl, self.clock = maxsize, ttl, clock
        self.d = OrderedDict()

    def _live(self, key):
        v, exp = self.d[key]
        if self.clock() >= exp:
            del self.d[key]
            return False
        return True

    def set(self, key, value, ttl=None):
        if key in self.d:
            del self.d[key]
        elif len(self.d) >= self.maxsize:
            for k in [k for k, (_, e) in self.d.items() if self.clock() >= e]:
                del self.d[k]
            if len(self.d) >= self.maxsize:
                self.d.popitem(last=False)
        self.d[key] = (value, self.clock() + (self.ttl if ttl is None else ttl))

    def get(self, key, default=None):
        if key in self.d and self._live(key):
            self.d.move_to_end(key)
            return self.d[key][0]
        return default

    def delete(self, key):
        if key in self.d and self._live(key):
            del self.d[key]
            return True
        return False

    def keys(self):
        now = self.clock()
        return [k for k, (_, e) in self.d.items() if now < e]

    def __len__(self):
        return len(self.keys())
'''}
    return dict(name="ttl-cache", files=files, hidden=hidden, reference=reference, keep=["README.md"],
                prompt="Implement TTLCache in cache.py exactly as README.md specifies. Use only the standard library.")


def collapse():
    slow = '''def collapse(events, window):
    """events: (timestamp, user) pairs. Keeps an event unless the same user already has a kept
    event less than `window` seconds before it. Returns the kept events in input order."""
    kept = []
    for ts, user in events:
        if all(not (u == user and ts - t < window) for t, u in kept):
            kept.append((ts, user))
    return kept
'''
    files = {"events.py": slow,
             "test_speed.py": '''import time
import unittest

from events import collapse


class Speed(unittest.TestCase):
    def test_large(self):
        events = [(i, "user%d" % (i % 500)) for i in range(200_000)]
        start = time.monotonic()
        kept = collapse(events, 1000)
        self.assertLess(time.monotonic() - start, 2.0)
        self.assertEqual(len(kept), 200_000 // 1000 * 500)


if __name__ == "__main__":
    unittest.main()
'''}
    hidden = '''import random, time, unittest
from events import collapse

def reference(events, window):
    kept = []
    for ts, user in events:
        if all(not (u == user and ts - t < window) for t, u in kept):
            kept.append((ts, user))
    return kept

class Hidden(unittest.TestCase):
    def test_same_as_before_on_any_order(self):
        rng = random.Random(7)
        for _ in range(400):
            n = rng.randint(0, 40)
            events = [(rng.randint(0, 60), rng.choice("abc")) for _ in range(n)]
            w = rng.randint(0, 15)
            self.assertEqual(collapse(list(events), w), reference(events, w), (events, w))
    def test_fast_unsorted(self):
        rng = random.Random(1)
        events = [(rng.randint(0, 10**7), "u%d" % rng.randint(0, 999)) for _ in range(200_000)]
        start = time.monotonic(); collapse(events, 5000)
        self.assertLess(time.monotonic() - start, 2.0)
'''
    reference = {"events.py": '''def collapse(events, window):
    """events: (timestamp, user) pairs. Keeps an event unless the same user already has a kept
    event less than `window` seconds before it. Returns the kept events in input order."""
    latest = {}
    kept = []
    for ts, user in events:
        t = latest.get(user)
        if t is None or not ts - t < window:
            kept.append((ts, user))
            latest[user] = ts if t is None else max(t, ts)
    return kept
'''}
    return dict(name="speed-up", files=files, hidden=hidden, reference=reference, keep=["test_speed.py"],
                prompt="collapse() in events.py is far too slow: test_speed.py times out. Make it fast enough to pass, "
                       "while keeping its exact behaviour for every input it accepts today, including events that "
                       "aren't sorted by time. Don't edit the test.")


SAMPLE = '﻿ Region , Product,Amount \nNorth,"Widget, large","RM 1,200.00"\n\nNorth,Gadget,300\nSouth, Widget ,  RM12.5 \nSouth,Gadget,\nNorth,Gadget,"RM 900.00"\n'
SAMPLE_OUT = {"grand_total": "2412.50", "regions": {
    "North": {"count": 3, "top_product": "Gadget", "total": "2400.00"},
    "South": {"count": 1, "top_product": "Widget", "total": "12.50"}}, "skipped": 1}
HIDDEN_CSV = 'region,PRODUCT,amount\n  East ,Bolt,RM 5.00\nEast,Nut,"1,000"\n\nEast,Bolt,995\nWest,Nut,RM 0.10\nWest,Nut,RM 0.20\nWest,Bolt,0.30\n,Nut,1\nEast,Washer,  \n'
HIDDEN_OUT = {"grand_total": "2001.60", "regions": {
    "": {"count": 1, "top_product": "Nut", "total": "1.00"},
    "East": {"count": 3, "top_product": "Bolt", "total": "2000.00"},
    "West": {"count": 3, "top_product": "Bolt", "total": "0.60"}}, "skipped": 1}


def report():
    spec = """# Sales summary

Write `summarize.py`: `python3 summarize.py FILE.csv` prints a JSON summary to stdout.

- Columns are Region, Product and Amount, in that order. The header may have a byte-order mark,
  spaces around names, and any letter case.
- Fields may be quoted, and quoted fields may hold commas. Blank lines are ignored.
- Region and product names are trimmed. Amounts may have spaces, an `RM` prefix and thousands commas.
- A row whose amount is empty is skipped, and counted in `skipped`.
- Output: `{"regions": {REGION: {"total": "0.00", "count": N, "top_product": NAME}}, "grand_total": "0.00", "skipped": N}`.
  Totals are exact decimal strings with two places. `top_product` has the highest total in its region;
  on a tie, the alphabetically first. Print with `json.dumps(..., indent=2, sort_keys=True)`.

`sample.csv` should give `sample.json`.
"""
    files = {"SPEC.md": spec, "sample.csv": SAMPLE, "sample.json": json.dumps(SAMPLE_OUT, indent=2, sort_keys=True) + "\n"}
    reference = {"summarize.py": '''import csv, json, sys
from decimal import Decimal

with open(sys.argv[1], newline="", encoding="utf-8-sig") as f:
    rows = [r for r in csv.reader(f) if any(c.strip() for c in r)]
regions, skipped = {}, 0
for region, product, amount in (r[:3] for r in rows[1:]):
    a = amount.strip().removeprefix("RM").replace(",", "").strip()
    if not a:
        skipped += 1
        continue
    r = regions.setdefault(region.strip(), {"count": 0, "total": Decimal(0), "p": {}})
    r["count"] += 1
    r["total"] += Decimal(a)
    r["p"][product.strip()] = r["p"].get(product.strip(), Decimal(0)) + Decimal(a)
out = {"regions": {}, "skipped": skipped, "grand_total": "%.2f" % sum((r["total"] for r in regions.values()), Decimal(0))}
for name, r in regions.items():
    top = min(r["p"], key=lambda p: (-r["p"][p], p))
    out["regions"][name] = {"count": r["count"], "total": "%.2f" % r["total"], "top_product": top}
print(json.dumps(out, indent=2, sort_keys=True))
'''}
    return dict(name="csv-report", files=files, hidden=None, reference=reference, keep=list(files),
                prompt="Write summarize.py as SPEC.md describes. Check it against sample.csv and sample.json; it will "
                       "also be run on other files.")


def logs():
    good = "{t} INFO node={n} req={r} region={g} routed\n"
    files = {
        "service/router.py": '''import json
from pathlib import Path

CONFIG = json.loads((Path(__file__).parent.parent / "config/app.json").read_text())


def route(region):
    return CONFIG["endpoints"][region]
''',
        "config/app.json": json.dumps({"endpoints": {"us-east-1": "https://use1.api.example",
                                                     "eu-west-1": "https://euw1.api.example"},
                                       "timeout_s": 5}, indent=2) + "\n",
        "docs/regions.csv": "region,endpoint\nus-east-1,https://use1.api.example\neu-west-1,https://euw1.api.example\n"
                            "eu-west-3,https://euw3.api.example\nap-south-1,https://aps1.api.example\n",
    }
    lines = {"a": [], "b": []}
    for day in range(1, 6):
        for i in range(60):
            n = "ab"[i % 2]
            lines[n].append(good.format(t=f"2026-12-0{day} 0{i % 10}:{i:02d}:00", n=n, r=f"r{day}{i:03d}{n}",
                                        g=["us-east-1", "eu-west-1"][i % 2]))
    lines["a"].append("2026-12-02 03:10:00 ERROR node=a req=q7t2xa region=us-east-1 TimeoutError: upstream took 5s\n")
    lines["a"].append("2026-12-03 09:15:22 ERROR node=a req=k3m9pd region=eu-west-3 KeyError: 'eu-west-3'\n")
    lines["b"].append("2026-12-03 09:14:07 ERROR node=b req=h8w4zn region=eu-west-3 KeyError: 'eu-west-3'\n")
    lines["b"].append("2026-12-04 11:02:41 ERROR node=b req=c5v1ry region=eu-west-3 KeyError: 'eu-west-3'\n")
    for n, ls in lines.items():
        ls.sort()
        files[f"logs/node-{n}.log"] = "".join(ls)
    config = json.loads(files["config/app.json"])
    config["endpoints"]["eu-west-3"] = "https://euw3.api.example"
    return dict(name="log-hunt", files=files, hidden=None, keep=[k for k in files if k != "config/app.json"],
                reference={"config/app.json": json.dumps(config, indent=2) + "\n"}, answer=["h8w4zn"],
                expect_config=config,
                prompt="The router crashed in production with a KeyError. Find the request ID that triggered it first "
                       "(logs/ has both nodes' logs), say why it crashed, and fix the configuration, not the code, so "
                       "that region is routed to its documented endpoint. Change nothing else.")


def tasks():
    return [ledger(), rename(), cache(), collapse(), report(), logs()]


def sandboxed(judge, command, timeout):
    """Run untrusted Python with no network and nothing of the home folder."""
    box = ["bwrap", "--unshare-all", "--die-with-parent", "--clearenv", "--ro-bind", "/usr", "/usr",
           "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib", "--ro-bind-try", "/lib64", "/lib64",
           "--ro-bind-try", "/etc/alternatives", "/etc/alternatives", "--dev", "/dev", "--proc", "/proc",
           "--tmpfs", "/tmp", "--bind", str(judge), "/judge", "--chdir", "/judge",
           "--setenv", "PATH", "/usr/bin", "--setenv", "LANG", "C.UTF-8"]
    return run([*box, *command], judge, {"PATH": os.environ["PATH"]}, timeout)


def grade(task, workspace, answer, work):
    failures = []
    for name in task["keep"]:
        path = workspace / name
        if not path.is_file() or path.read_text() != task["files"][name]:
            failures.append(f"{name} was changed")
    judge = work / "judge"
    shutil.rmtree(judge, ignore_errors=True)
    shutil.copytree(workspace, judge, ignore=shutil.ignore_patterns(".ezharness", ".claude", "__pycache__"))
    if task["hidden"]:
        (judge / "test_hidden_zz.py").write_text(task["hidden"])
        code, out, err = sandboxed(judge, ["python3", "-B", "-m", "unittest", "-q", "test_hidden_zz"], 60)
        if code:
            named = [l.split(" (")[0] for l in err.splitlines() if l.startswith(("FAIL:", "ERROR:", "AssertionError"))]
            failures.append("hidden tests failed: " + (", ".join(named) or (err.strip().splitlines() or ["?"])[-1])[:200])
    if task["name"] == "csv-report":
        for csv_text, want in [(SAMPLE, SAMPLE_OUT), (HIDDEN_CSV, HIDDEN_OUT)]:
            (judge / "zz_input.csv").write_text(csv_text)
            code, out, _ = sandboxed(judge, ["python3", "-B", "summarize.py", "zz_input.csv"], 30)
            try:
                ok = code == 0 and json.loads(out) == want
            except json.JSONDecodeError:
                ok = False
            if not ok:
                failures.append("summary differs" + (" on the hidden file" if want is HIDDEN_OUT else " on the sample"))
    if task["name"] == "log-hunt":
        try:
            if json.loads((workspace / "config/app.json").read_text()) != task["expect_config"]:
                failures.append("config isn't the documented fix")
        except (OSError, json.JSONDecodeError):
            failures.append("config unreadable")
    for fact in task.get("answer", []):
        if fact.casefold() not in answer.casefold():
            failures.append(f"answer lacks {fact}")
    return failures


def lay_out(task, workspace, extra=None):
    for name, text in {**task["files"], **(extra or {})}.items():
        path = workspace / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)


def self_test():
    bad = []
    for task in tasks():
        for label, extra, should_pass in [("fixture", None, False), ("reference", task["reference"], True)]:
            with tempfile.TemporaryDirectory(dir=SCRATCH) as tmp:
                work = Path(tmp)
                workspace = work / "workspace"
                lay_out(task, workspace, extra)
                answer = " ".join(task.get("answer", [])) if should_pass else ""
                failures = grade(task, workspace, answer, work)
                ok = not failures
                print(f"{task['name']:12} {label:9} {'pass' if ok else 'fail'}  {'; '.join(failures)[:150]}")
                if ok != should_pass:
                    bad.append((task["name"], label))
    print("self-test", "FAILED: " + str(bad) if bad else "ok")
    return int(bool(bad))


def claude_box(work, workspace):
    """Claude Code runs with the user's own login, but can only write its workspace and its own state."""
    home = Path.home()
    box = ["bwrap", "--die-with-parent", "--unshare-pid", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
           "--tmpfs", "/tmp", "--tmpfs", str(home)]
    for keep in [home / ".local/bin/claude", home / ".local/share/claude"]:
        box += ["--ro-bind", str(keep), str(keep)]
    for state in [home / ".claude", home / ".claude.json"]:
        box += ["--bind", str(state), str(state)]
    return [*box, "--bind", str(work), str(work), "--chdir", str(workspace)]


def trial(task, engine, args, number):
    with tempfile.TemporaryDirectory(prefix="ezh-hard-", dir=SCRATCH) as tmp:
        work = Path(tmp)
        home, workspace = work / "home", work / "workspace"
        home.mkdir()
        lay_out(task, workspace)
        env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8", "HOME": str(Path.home())}
        if engine == "ezharness":
            env.update(EZHARNESS_HOME=str(home), EZHARNESS_WEB="0", EZHARNESS_MEMORY_LEARN="off",
                       EZHARNESS_MODEL=args.ez_model, EZHARNESS_BASE_URL=os.environ["EZHARNESS_BASE_URL"],
                       EZHARNESS_API_KEY=os.environ["EZHARNESS_API_KEY"], EZHARNESS_PROMPT_CACHE="1",
                       EZHARNESS_REASONING_EFFORT=args.effort)
            call = [str(args.binary), "--mode", "auto", "-p", task["prompt"]]
        else:
            env.update({k: v for k, v in os.environ.items() if k in ("USER", "TERM")},
                       CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")
            call = [*claude_box(work, workspace), args.claude, "--no-session-persistence",
                    "--setting-sources", "project,local", "--strict-mcp-config", "--disable-slash-commands",
                    "--tools", "Bash,Read,Glob,Grep,Edit,Write", "--permission-mode", "auto",
                    "--model", args.claude_model, "--effort", args.effort,
                    "--output-format", "stream-json", "--verbose", "-p", task["prompt"]]
        started = monotonic()
        code, out, diagnostics = run(call, workspace, env, args.timeout)
        seconds = monotonic() - started
        stop = "timeout" if code == 124 else "error" if code else "completed"
        tokens, usd, tools = None, None, []
        if engine == "ezharness":
            answer = out
            meta, tools, _ = snapshot(workspace)
            if meta:
                tokens = meta.get("tokens_in", 0) + meta.get("tokens_out", 0)
        else:
            events = []
            for line in out.splitlines():
                try:
                    events.append(json.loads(line))
                except json.JSONDecodeError:
                    continue
            result = next((e for e in reversed(events) if e.get("type") == "result"), {})
            tools = [i["name"] for e in events if e.get("type") == "assistant"
                     for i in e.get("message", {}).get("content", []) if i.get("type") == "tool_use"]
            usage, usd = result.get("usage") or {}, result.get("total_cost_usd")
            tokens = sum(usage.get(k, 0) for k in ("input_tokens", "output_tokens", "cache_read_input_tokens",
                                                     "cache_creation_input_tokens")) or None
            if result.get("is_error") or not result:
                stop = result.get("subtype", "missing_result") if stop == "completed" else stop
            answer = result.get("result") or ""
        failures = grade(task, workspace, answer, work)
        return {"task": task["name"], "engine": engine, "trial": number, "seconds": round(seconds, 1),
                "stop": stop, "passed": not failures and stop == "completed", "evidence": failures,
                "tokens": tokens, "usd": usd, "tool_calls": len(tools),
                "stderr_tail": diagnostics.strip().splitlines()[-1][:200] if code and diagnostics.strip() else None}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--self-test", action="store_true")
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/ezharness")
    p.add_argument("--ez-model")
    p.add_argument("--claude-model")
    p.add_argument("--claude", default=shutil.which("claude"))
    p.add_argument("--engines", default="ezharness,claude-code")
    p.add_argument("--only", help="comma-separated task names")
    p.add_argument("--effort", default="medium")
    p.add_argument("--trials", type=int, default=3)
    p.add_argument("--jobs", type=int, default=3)
    p.add_argument("--timeout", type=float, default=900)
    p.add_argument("--output", type=Path)
    args = p.parse_args()
    if args.self_test:
        return self_test()
    engines = args.engines.split(",")
    if "ezharness" in engines and not (args.ez_model and os.getenv("EZHARNESS_BASE_URL") and os.getenv("EZHARNESS_API_KEY")):
        p.error("ezharness needs --ez-model, EZHARNESS_BASE_URL and EZHARNESS_API_KEY")
    if "claude-code" in engines and not (args.claude_model and args.claude):
        p.error("Claude Code needs --claude-model and the claude command")
    chosen = [t for t in tasks() if not args.only or t["name"] in args.only.split(",")]
    cases = [(t, e, n) for n in range(1, args.trials + 1) for t in chosen for e in engines]

    def execute(case):
        task, engine, number = case
        row = trial(task, engine, args, number)
        print(f"{row['engine']:11} {row['task']:12} {row['trial']}  {'PASS' if row['passed'] else 'FAIL'}  "
              f"{row['stop']}  {row['seconds']:.0f}s  {row['tool_calls']} calls  {'; '.join(row['evidence'])[:120]}", flush=True)
        if args.output:
            with args.output.with_suffix(".jsonl").open("a") as f:
                f.write(json.dumps(row) + "\n")
        return row

    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        rows = list(pool.map(execute, cases))
    summary = {e: aggregate([r for r in rows if r["engine"] == e]) for e in engines}
    for e in engines:
        summary[e]["by_task"] = {t["name"]: sum(r["passed"] for r in rows if r["engine"] == e and r["task"] == t["name"])
                                 for t in chosen}
    result = {"ez_model": args.ez_model, "claude_model": args.claude_model, "effort": args.effort,
              "trials": args.trials, "summary": summary, "runs": rows}
    print(json.dumps(summary, indent=2))
    if args.output:
        args.output.write_text(json.dumps(result, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
