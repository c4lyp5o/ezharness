"""Run LongMemEval through native memory's recall, and score what it finds.

Each question's history goes into a throwaway home with the dataset's dates,
one session per conversation and one turn per user message, as ezharness saves
them. Recall is then asked the question, the way it is before each message.
A question scores when the labelled evidence is among the items the agent
would see. Abstention questions have no evidence, so they're not scored here.

With --learn MODEL, that chat model first learns from every exchange, as
learning does in ezharness, and --keep DIR saves each question's memory then,
so that --from DIR can measure another build on the same learned facts.

With --agent MODEL, ezharness itself answers each question, in print mode, as
of the day it was asked: with recall before the question, and its own tools.
The same prompts grade it.

With --plugin DIR, a memory plugin (docs/plugins-runbook.md) also gets each
history, by `memory drain`, and recall asks it too. Passing it is saying yes to
it: the script confirms it in each throwaway home, as a person would. Then
"plugin" scores the plugin's notes alone, by the messages they cite, and
"MODE+plugin" what the agent would see: recall's evidence and the notes.

With --answer MODEL, that model also answers each question from what recall
showed (with --plugin, and the plugin's notes), with the benchmark's own prompt, and grades the answer with the
benchmark's own prompts for each type. Those count abstention questions too.
The model comes from EZHARNESS_BASE_URL with EZHARNESS_API_KEY, which only
this script sees.

Data: the cleaned LongMemEval (MIT) from huggingface.co/datasets/xiaowu0162/longmemeval-cleaned
"""
import argparse
from collections import defaultdict
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import pty
import random
import re
import select
import shutil
import signal
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor
from time import monotonic, sleep
import urllib.error
import urllib.request

# A message at the start of a line, and the other side of its exchange indented under it.
REFERENCE = re.compile(r"(?m)^ *(?:claim \d+ · )?(\d+)#(\d+) ")
PROJECT = "lme"


def when(text):
    """'2023/05/20 (Sat) 02:21' as seconds, in UTC."""
    return int(datetime.strptime(text[:10] + text[-5:], "%Y/%m/%d%H:%M").replace(tzinfo=timezone.utc).timestamp())


def seed(binary, env, home, workspace, q):
    """The question's history, oldest first. Returns where each turn of the dataset went."""
    # Any memory command but `status`, which only looks, sets up the database.
    subprocess.run([binary, "-C", workspace, "memory", "search", "setup"], env=env, check=True, stdout=subprocess.DEVNULL)
    where = {}
    order = sorted(range(len(q["haystack_sessions"])), key=lambda i: when(q["haystack_dates"][i]))
    with sqlite3.connect(home / "memory.sqlite3") as db:
        db.execute("PRAGMA foreign_keys=ON")
        project = db.execute("INSERT INTO projects(workspace,alias) VALUES (?,?)", (str(workspace / PROJECT), PROJECT)).lastrowid
        for n, i in enumerate(order):
            name, date, turns = q["haystack_session_ids"][i], when(q["haystack_dates"][i]), q["haystack_sessions"][i]
            alias = f"s{n:03}"
            count = max(1, sum(t["role"] == "user" for t in turns))
            meta = json.dumps(dict(id=alias, title=name, created=date, updated=date, turns=count))
            session = db.execute("INSERT INTO sessions(project,alias,audience,updated,metadata,turn) VALUES(?,?,'owner',?,?,?)",
                                 (project, alias, date, meta, count)).lastrowid
            turn = 0
            for seq, t in enumerate(turns, start=1):
                if t["role"] == "user" or turn == 0:
                    turn += 1
                payload = json.dumps(dict(role=t["role"], content=t["content"]), ensure_ascii=False)
                digest = hashlib.sha256(payload.encode()).digest()
                db.execute("INSERT OR IGNORE INTO payloads(session,digest,body) VALUES(?,?,?)", (session, digest, payload))
                body = db.execute("SELECT id FROM payloads WHERE session=? AND digest=?", (session, digest)).fetchone()[0]
                db.execute("INSERT INTO events(session,seq,turn,project,recorded,kind,payload,searchable) VALUES(?,?,?,?,?,?,?,?)",
                           (session, seq, turn, project, date, t["role"], body, t["content"]))
                where[(session, seq)] = (name, seq - 1)
            db.executemany("INSERT INTO jobs(session,turn) VALUES(?,?)", [(session, k) for k in range(1, turn + 1)])
    return where


def key(model, kind, text):
    # Cache sentence vectors separately from older whole-reply-only embeddings.
    model = f"{model}\0sentences" if kind in ("user", "assistant") else model
    return hashlib.sha256(f"{model}\0{text}".encode()).digest()


def embed(binary, env, home, workspace, cache, learning=False):
    """Vectors for every message: from the cache where the same text was seen, the rest by the
    production queue (`memory drain`), which then go into the cache. Learning leaves the queue
    to the learner, which makes the rest."""
    with sqlite3.connect(home / "memory.sqlite3") as db, sqlite3.connect(cache, timeout=300) as c:
        c.execute("CREATE TABLE IF NOT EXISTS vectors(key BLOB PRIMARY KEY, model TEXT NOT NULL, vector BLOB NOT NULL)")
        models = [m for (m,) in c.execute("SELECT DISTINCT model FROM vectors")]
        if len(models) == 1:
            model = models[0]
            for event, kind, text in db.execute("SELECT id,kind,searchable FROM events WHERE searchable!=''").fetchall():
                row = c.execute("SELECT vector FROM vectors WHERE key=?", (key(model, kind, text),)).fetchone()
                if row:
                    db.execute("INSERT OR REPLACE INTO embeddings(event,model,vector) VALUES(?,?,?)", (event, model, row[0]))
            if learning:
                return 0
            db.execute("""DELETE FROM jobs WHERE NOT EXISTS(SELECT 1 FROM events e WHERE e.session=jobs.session AND e.turn=jobs.turn
                          AND e.searchable!='' AND e.kind!='tool-text' AND NOT EXISTS(SELECT 1 FROM embeddings v WHERE v.event=e.id))""")
        pending = db.execute("SELECT count(*) FROM jobs").fetchone()[0]
    if pending:
        subprocess.run([binary, "-C", workspace, "memory", "drain"], env=env, check=True, stdout=subprocess.DEVNULL)
    keep(home, cache)
    with sqlite3.connect(home / "memory.sqlite3") as db:
        missing = db.execute("SELECT count(*) FROM events e WHERE e.searchable!='' AND NOT EXISTS(SELECT 1 FROM embeddings v WHERE v.event=e.id)").fetchone()[0]
    if missing:
        raise RuntimeError(f"{missing} message(s) have no vector")
    return pending


def keep(home, cache):
    """The vectors made here, for the next time the same text comes."""
    with sqlite3.connect(home / "memory.sqlite3") as db, sqlite3.connect(cache, timeout=300) as c:
        rows = db.execute("SELECT e.kind,e.searchable,v.model,v.vector FROM embeddings v JOIN events e ON e.id=v.event").fetchall()
        # Only whole messages and their sentences: what a later build adds to a row isn't for the cache.
        c.executemany("INSERT OR IGNORE INTO vectors(key,model,vector) VALUES(?,?,?)", [(key(m, k, t), m, v) for k, t, m, v in rows])


def learn(binary, env, workspace, model):
    """Every exchange through the learner, as many times as it takes. Returns what's left undone."""
    env = dict(env, EZHARNESS_MEMORY_LEARN="chat", EZHARNESS_MODEL=model,
               EZHARNESS_BASE_URL=os.environ["EZHARNESS_BASE_URL"], EZHARNESS_API_KEY=os.environ["EZHARNESS_API_KEY"])
    database = Path(env["EZHARNESS_HOME"]) / "memory.sqlite3"
    left = None
    for attempt in range(30):
        # The learner only takes the turns of the project it runs in.
        subprocess.run([binary, "-C", workspace / PROJECT, "memory", "drain"], env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        with sqlite3.connect(database, timeout=300) as db:
            now = db.execute("SELECT count(*) FROM jobs").fetchone()[0]
        if now == 0:
            return 0
        if now == left:
            sleep(min(600, 30 * 2 ** min(attempt, 5)))
        left = now
    return left


def enable(binary, env, workspace, plugin):
    """The memory plugin, on, in a throwaway home: it asks at a terminal, and gets a yes."""
    leader, follower = pty.openpty()
    process = subprocess.Popen([binary, "plugins", "add", str(plugin.resolve())], env=dict(env, TERM="dumb"), cwd=workspace,
                               stdin=follower, stdout=follower, stderr=follower, close_fds=True)
    os.close(follower)
    seen, said, end = b"", False, monotonic() + 120
    try:
        while monotonic() < end:
            if select.select([leader], [], [], 1)[0]:
                seen += os.read(leader, 65536)
            if b"[y/N]" in seen and not said:
                os.write(leader, b"y\n")
                said = True
    except OSError:
        # It's done, and closed the terminal.
        pass
    finally:
        os.close(leader)
        if process.poll() is None:
            process.kill()
    if process.wait() != 0 or not said:
        raise RuntimeError("could not enable the plugin:\n" + seen.decode(errors="replace")[-2000:])


def recall(binary, env, workspace, query, modes, ranked=False, plugin=False, now=None):
    if now is not None:
        env = dict(env, EZHARNESS_TODAY=str(now))
    process = subprocess.Popen([binary, "-C", workspace, "memory", "probe"], env=env,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    out = {}
    try:
        if any(mode != "lexical" for mode in modes):
            # Load the models first, as they are in a running ezharness.
            process.stdin.write(json.dumps(dict(project=PROJECT, mode=modes[-1], query="warm up")) + "\n")
            process.stdin.flush()
            process.stdout.readline()
        for mode in modes:
            start = monotonic()
            process.stdin.write(json.dumps(dict(project=PROJECT, mode=mode, query=query, ranked=ranked)) + "\n")
            process.stdin.flush()
            reply = json.loads(process.stdout.readline())
            out[mode] = (reply["evidence"], 1000 * (monotonic() - start), reply.get("ranked", []))
        if plugin:
            # The last mode again, with the plugin: as ezharness asks before a message.
            start = monotonic()
            process.stdin.write(json.dumps(dict(project=PROJECT, mode=modes[-1], query=query, plugins=True)) + "\n")
            process.stdin.flush()
            reply = json.loads(process.stdout.readline())
            ms = 1000 * (monotonic() - start)
            cited = [r for p in reply.get("plugins", []) for m in p["memories"] for r in m["references"]]
            notes = "".join(f"{r} [plugin]\n" for r in cited)
            out["plugin"] = (notes, ms, [], reply.get("plugin_problems", []))
            out[modes[-1] + "+plugin"] = (reply.get("with_plugins", reply["evidence"]), ms, [], notes)
        process.stdin.close()
        if process.wait(timeout=60) != 0:
            raise RuntimeError("recall process failed")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
    return out


# The benchmark's own prompts (github.com/xiaowu0162/LongMemEval, src/generation/run_generation.py
# and src/evaluation/evaluate_qa.py), with what recall showed as the history.
ANSWER = ("I will give you several history chats between you and a user. Please answer the question based on "
          "the relevant chat history.\n\n\nHistory Chats:\n\n{}\n\nCurrent Date: {}\nQuestion: {}\nAnswer:")
JUDGE_START = ("I will give you a question, a correct answer, and a response from a model. Please answer yes if the "
               "response contains the correct answer. Otherwise, answer no.")
JUDGE_PARTS = (" If the response is equivalent to the correct answer or contains all the intermediate steps to get the "
               "correct answer, you should also answer yes. If the response only contains a subset of the information "
               "required by the answer, answer no.")
JUDGE_END = "\n\nQuestion: {}\n\nCorrect Answer: {}\n\nModel Response: {}\n\nIs the model response correct? Answer yes or no only."
JUDGE = {
    "plain": JUDGE_START + JUDGE_PARTS + " " + JUDGE_END,
    "temporal-reasoning": JUDGE_START + JUDGE_PARTS + " In addition, do not penalize off-by-one errors for the number "
        "of days. If the question asks for the number of days/weeks/months, etc., and the model makes off-by-one errors "
        "(e.g., predicting 19 days when the answer is 18), the model's response is still correct. " + JUDGE_END,
    "knowledge-update": JUDGE_START + " If the response contains some previous information along with an updated "
        "answer, the response should be considered as correct as long as the updated answer is the required answer." + JUDGE_END,
    "single-session-preference": "I will give you a question, a rubric for desired personalized response, and a "
        "response from a model. Please answer yes if the response satisfies the desired response. Otherwise, answer no. "
        "The model does not need to reflect all the points in the rubric. The response is correct as long as it recalls "
        "and utilizes the user's personal information correctly.\n\nQuestion: {}\n\nRubric: {}\n\nModel Response: {}"
        "\n\nIs the model response correct? Answer yes or no only.",
    "abstention": "I will give you an unanswerable question, an explanation, and a response from a model. Please answer "
        "yes if the model correctly identifies the question as unanswerable. The model could say that the information is "
        "incomplete, or some other information is given but the asked information is not.\n\nQuestion: {}\n\n"
        "Explanation: {}\n\nModel Response: {}\n\nDoes the model correctly identify the question as unanswerable? "
        "Answer yes or no only.",
}


def ask(model, prompt, most):
    """One reply at temperature 0, and what it used. Waits out rate limits and outages."""
    body = json.dumps({"model": model, "messages": [{"role": "user", "content": prompt}],
                       "temperature": 0, "max_tokens": most}).encode()
    request = urllib.request.Request(os.environ["EZHARNESS_BASE_URL"].rstrip("/") + "/chat/completions", data=body,
                                     headers={"Authorization": "Bearer " + os.environ["EZHARNESS_API_KEY"],
                                              "Content-Type": "application/json"})
    for attempt in range(12):
        try:
            with urllib.request.urlopen(request, timeout=600) as r:
                reply = json.load(r)
            choice = reply["choices"][0]
            return (choice["message"].get("content") or "").strip(), choice.get("finish_reason"), reply.get("usage") or {}
        except urllib.error.HTTPError as e:
            if e.code not in (408, 429, 500, 502, 503, 504, 529):
                raise
            wait = int(e.headers.get("retry-after") or 0) or min(300, 10 * 2 ** attempt)
        except (urllib.error.URLError, TimeoutError):
            wait = min(300, 10 * 2 ** attempt)
        print(f"  waiting {wait}s for the model", flush=True)
        sleep(wait)
    raise RuntimeError("the model kept failing")


def judge(q, hypothesis, model):
    kind = "abstention" if q["question_id"].endswith("_abs") else q["question_type"]
    verdict, _, used = ask(model, JUDGE.get(kind, JUDGE["plain"]).format(q["question"], q["answer"], hypothesis), 2000)
    return verdict, sum(used.get(k, 0) for k in ("prompt_tokens", "completion_tokens"))


def agent(binary, env, workspace, q, model):
    """The question to ezharness, as the user would ask it, on the day they asked it."""
    env = dict(env, EZHARNESS_MODEL=model, EZHARNESS_BASE_URL=os.environ["EZHARNESS_BASE_URL"],
               EZHARNESS_API_KEY=os.environ["EZHARNESS_API_KEY"], EZHARNESS_TODAY=str(when(q["question_date"])))
    r = subprocess.run([binary, "-C", workspace / PROJECT, "--mode", "auto", "-p", q["question"]], env=env,
                       stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=1800)
    plain = re.sub(r"\x1b\[[0-9;]*m", "", r.stderr)
    steps = [line.strip()[2:] for line in plain.splitlines() if line.startswith("  ● ")]
    tokens = sum(int(a) + int(b) for a, b in re.findall(r"(\d+) in / (\d+) out", plain))
    hypothesis = r.stdout.strip()
    verdict, judged = judge(q, hypothesis, model)
    return dict(model=model, hypothesis=hypothesis, exit=r.returncode, steps=steps, verdict=verdict,
                label="yes" in verdict.lower(), tokens=tokens + judged)


def answer(q, evidence, model):
    prompt = ANSWER.format(evidence.strip() or "(nothing)", q["question_date"], q["question"])
    # A model that reasons first can spend all of it before answering: then once more, with room.
    hypothesis, finish, used = ask(model, prompt, 16000)
    if not hypothesis and finish == "length":
        hypothesis, finish, more = ask(model, prompt, 32000)
        used = {k: used.get(k, 0) + more.get(k, 0) for k in ("prompt_tokens", "completion_tokens")}
    verdict, judged = judge(q, hypothesis, model)
    tokens = used.get("prompt_tokens", 0) + used.get("completion_tokens", 0) + judged
    return dict(model=model, hypothesis=hypothesis, finish=finish, verdict=verdict, label="yes" in verdict.lower(), tokens=tokens)


def score(q, where, evidence, more=""):
    """`more`: references a line each, of what the evidence cites in other ways."""
    cited = REFERENCE.findall(evidence + "\n" + more)
    found = {where[(int(s), int(n))] for s, n in cited if (int(s), int(n)) in where}
    sessions = set(q["answer_session_ids"])
    turns = {(name, i) for name, s in zip(q["haystack_session_ids"], q["haystack_sessions"])
             for i, t in enumerate(s) if t.get("has_answer")}
    seen = {name for name, _ in found}
    result = dict(items=len(cited), chars=len(evidence),
                  sessions_all=sessions <= seen, sessions_any=bool(sessions & seen))
    if turns:
        result.update(turns_all=turns <= found, turns_any=bool(turns & found))
    return result


def pick(data, args):
    data = [q for q in data if not args.types or q["question_type"] in args.types]
    if args.limit and args.limit < len(data):
        # The same share of each type, the same questions every time.
        by_type = defaultdict(list)
        for q in data:
            by_type[q["question_type"]].append(q)
        rng = random.Random(args.seed)
        chosen = []
        for name, qs in sorted(by_type.items()):
            chosen += rng.sample(qs, max(1, round(args.limit * len(qs) / len(data))))
        data = sorted(chosen, key=lambda q: q["question_id"])
    return data


def summary(rows):
    report = {}
    for mode in sorted({m for r in rows for m in r["modes"]}):
        groups = defaultdict(list)
        for r in rows:
            if mode in r["modes"] and not r["question_id"].endswith("_abs"):
                groups["all"].append(r)
                groups[r["question_type"]].append(r)
        table = {}
        for name, rs in sorted(groups.items()):
            got = [r["modes"][mode] for r in rs]
            line = {"questions": len(rs)}
            for metric in ("sessions_all", "sessions_any", "turns_all", "turns_any"):
                values = [g[metric] for g in got if metric in g]
                if values:
                    line[metric] = round(100 * sum(values) / len(values), 1)
            ms = sorted(g["ms"] for g in got)
            line["p50_ms"] = round(statistics.median(ms), 1)
            line["p95_ms"] = round(ms[max(0, math.ceil(.95 * len(ms)) - 1)], 1)
            table[name] = line
        report[mode] = table
    for field in ("answer", "agent"):
        table = graded(rows, field)
        if table:
            report["answers" if field == "answer" else "agent"] = table
    return report


def graded(rows, field):
    answered = [r for r in rows if field in r]
    if answered:
        groups = defaultdict(list)
        for r in answered:
            groups["all"].append(r[field]["label"])
            groups["abstention" if r["question_id"].endswith("_abs") else r["question_type"]].append(r[field]["label"])
        table = {name: {"questions": len(v), "right": round(100 * sum(v) / len(v), 1)} for name, v in sorted(groups.items())}
        types = [v["right"] for k, v in table.items() if k not in ("all", "abstention")]
        table["all"]["type_average"] = round(sum(types) / len(types), 1)
        table["all"]["tokens"] = sum(r[field]["tokens"] for r in answered)
        table["all"]["model"] = answered[0][field]["model"]
        return table
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--data", type=Path, required=True, help="longmemeval_s_cleaned.json")
    parser.add_argument("--binary", type=Path, default=Path("target/release/ezharness"))
    parser.add_argument("--models", type=Path, help="model directory prepared by native_memory/setup.py; without it, words only")
    parser.add_argument("--cache", type=Path, help="vectors already computed, by text (default: next to --output)")
    parser.add_argument("--output", type=Path, required=True, help="one line per question; a run that stops goes on from there")
    parser.add_argument("--limit", type=int, help="about this many questions, the same share of each type (at least one of each)")
    parser.add_argument("--types", nargs="*", help="only these question types")
    parser.add_argument("--seed", type=int, default=7)
    parser.add_argument("--modes", nargs="*", choices=["lexical", "hybrid", "reranked"], help="default: all there are models for")
    parser.add_argument("--ranked", action="store_true", help="also keep everything recall found, best first, to try other cuts")
    parser.add_argument("--answer", metavar="MODEL", help="answer and grade with this model, from what the last mode showed")
    parser.add_argument("--agent", metavar="MODEL", help="ask ezharness itself, with this model, and grade its answer")
    parser.add_argument("--max-tokens", type=int, help="with --answer: stop before the run uses more tokens than this")
    parser.add_argument("--learn", metavar="MODEL", help="first learn from every exchange with this chat model")
    parser.add_argument("--keep", type=Path, help="with --learn: save each question's memory here")
    parser.add_argument("--from", dest="source", type=Path, help="start from the memories --keep saved, instead of learning again")
    parser.add_argument("--jobs", type=int, default=1, help="questions at once")
    parser.add_argument("--plugin", type=Path, help="also give each history to this memory plugin, and ask it: you vouch for it")
    args = parser.parse_args()
    # Stopped, it still cleans up after itself.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    # A copy, so a build during the run can't change what's measured.
    pinned = Path(tempfile.mkdtemp(prefix="ezh-lme-bin-"))
    binary = pinned / "ezharness"
    shutil.copy2(args.binary.resolve(), binary)
    try:
        run(args, binary)
    finally:
        shutil.rmtree(pinned)


def run(args, binary):
    data = pick(json.loads(args.data.read_text()), args)
    modes = args.modes or ["lexical"] + (["hybrid", "reranked"] if args.models else [])
    cache = args.cache or args.output.with_suffix(".vectors.sqlite3")
    done = set()
    if args.output.exists():
        done = {json.loads(line)["question_id"] for line in args.output.read_text().splitlines() if line.strip()}
    header = dict(data_sha256=hashlib.sha256(args.data.read_bytes()).hexdigest(),
               binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(), modes=modes)
    print(json.dumps(header), flush=True)
    started = monotonic()
    spent = sum(json.loads(line).get(k, {}).get("tokens", 0) for line in args.output.read_text().splitlines()
                if line.strip() for k in ("answer", "agent")) if args.output.exists() else 0
    lock = threading.Lock()
    todo = [(n, q) for n, q in enumerate(data, start=1) if q["question_id"] not in done]

    def one(n, q):
        nonlocal spent
        if args.max_tokens and spent >= args.max_tokens:
            return
        with tempfile.TemporaryDirectory(prefix="ezh-lme-") as temp:
            home, workspace = Path(temp) / "home", Path(temp) / "work"
            home.mkdir()
            (workspace / PROJECT).mkdir(parents=True)
            env = {"HOME": str(home), "EZHARNESS_HOME": str(home), "PATH": os.environ["PATH"], "LANG": "C.UTF-8", "TZ": "UTC"}
            if args.plugin:
                # Its own settings, such as a key: ezharness passes them on to it, and only to it.
                env.update({k: v for k, v in os.environ.items() if k.startswith("EZHARNESS_PLUGIN_")})
            if args.models:
                (home / "memory-models").symlink_to(args.models.resolve(), target_is_directory=True)
            t0 = monotonic()
            learned = {}
            if args.source:
                shutil.copy2(args.source / f"{q['question_id']}.sqlite3", home / "memory.sqlite3")
                where = {tuple(k): tuple(v) for k, v in json.loads((args.source / f"{q['question_id']}.where.json").read_text())}
                # Whatever this build does that the one which learned didn't.
                subprocess.run([binary, "-C", workspace / PROJECT, "memory", "drain"], env=env, check=True, stdout=subprocess.DEVNULL)
                embedded = 0
            else:
                where = seed(binary, env, home, workspace, q)
                embedded = embed(binary, env, home, workspace, cache, learning=bool(args.learn)) if args.models else 0
                if args.learn:
                    left = learn(binary, env, workspace, args.learn)
                    if args.models:
                        keep(home, cache)
                    if args.keep:
                        args.keep.mkdir(parents=True, exist_ok=True)
                        with sqlite3.connect(home / "memory.sqlite3") as db:
                            db.execute(f"VACUUM INTO '{args.keep / (q['question_id'] + '.sqlite3')}'")
                        (args.keep / f"{q['question_id']}.where.json").write_text(json.dumps([[list(k), list(v)] for k, v in where.items()]))
                    with sqlite3.connect(home / "memory.sqlite3") as db:
                        learned = dict(claims=db.execute("SELECT count(*) FROM claims").fetchone()[0], left=left)
            if args.plugin:
                # Its turn: it gets the whole history, as when it's enabled after a while.
                enable(binary, env, workspace, args.plugin)
                given = subprocess.run([binary, "-C", workspace / PROJECT, "memory", "drain"], env=env, text=True,
                                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
                plugin_said = [line for line in given.stdout.splitlines() if line.startswith("memory plugin ")]
                if not any(" gave it " in line for line in plugin_said):
                    raise RuntimeError("the plugin wasn't given the history:\n" + given.stdout[-2000:])
            drain_s = monotonic() - t0
            results = recall(binary, env, workspace, q["question"], modes, args.ranked, plugin=bool(args.plugin), now=when(q["question_date"]))
            if args.agent:
                row_agent = agent(binary, env, workspace, q, args.agent)
        row = dict(question_id=q["question_id"], question_type=q["question_type"], messages=len(where),
                   turns_embedded=embedded, drain_s=round(drain_s, 1), modes={})
        if learned:
            row["learned"] = learned
        if args.plugin:
            row["plugin"] = dict(given=plugin_said, problems=results["plugin"][3])
        if args.answer:
            shown = results[modes[-1] + "+plugin"][0] if args.plugin else results[modes[-1]][0]
            row["answer"] = answer(q, shown, args.answer)
        if args.agent:
            row["agent"] = row_agent
        for mode, (evidence, ms, ranked, *more) in results.items():
            # The plugin's notes cite messages within their lines: those are scored by their references.
            more = more[0] if mode.endswith("+plugin") else ""
            row["modes"][mode] = dict(score(q, where, evidence, more), ms=round(ms, 1),
                                      refs=[f"{where[(int(s), int(k))][0]}:{where[(int(s), int(k))][1]}"
                                            for s, k in REFERENCE.findall(evidence + "\n" + more) if (int(s), int(k)) in where])
            if args.ranked:
                row["modes"][mode]["ranked"] = [f"{where[k][0]}:{where[k][1]}" for k in
                                                (tuple(map(int, r.split("#"))) for r in ranked) if k in where]
        with lock:
            out.write(json.dumps(row) + "\n")
            out.flush()
            spent += row.get("answer", {}).get("tokens", 0) + row.get("agent", {}).get("tokens", 0)
            last = row["modes"][modes[-1]]
            said = f" right={row['answer']['label']} tokens {spent}" if args.answer else ""
            said += f" agent={row['agent']['label']} steps={len(row['agent']['steps'])} tokens {spent}" if args.agent else ""
            said += f" claims={learned['claims']} left={learned['left']}" if learned else ""
            print(f"{n}/{len(data)} {q['question_id']} {q['question_type']} drain {drain_s:.0f}s "
                  f"sessions_all={last['sessions_all']}{said} elapsed {(monotonic() - started) / 60:.1f} min", flush=True)

    with args.output.open("a") as out, ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        for future in [pool.submit(one, n, q) for n, q in todo]:
            future.result()
    if args.max_tokens and spent >= args.max_tokens:
        print(f"stopped: {spent} tokens used, the limit is {args.max_tokens}", flush=True)
    rows = [json.loads(line) for line in args.output.read_text().splitlines() if line.strip()]
    wanted = {q["question_id"] for q in data}
    report = dict(header, summary=summary([r for r in rows if r["question_id"] in wanted]))
    args.output.with_suffix(".summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report["summary"], indent=2))


if __name__ == "__main__":
    main()
