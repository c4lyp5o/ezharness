"""Evaluate local recall in a disposable profile using the frozen memory corpus."""
import argparse
from collections import defaultdict
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import statistics
import subprocess
import tempfile
from time import monotonic

from memory_fixtures import crowded, scenarios


def seed(binary, env, home, workspace, fixtures):
    # Any memory command but `status`, which only looks, sets up the database.
    subprocess.run([binary, "-C", workspace, "memory", "search", "setup"], env=env, check=True,
                   stdout=subprocess.DEVNULL)
    known = {}
    # The fixture specifies dates and speakers. Load it directly into the test
    # archive so the production queue sees the same records as completed turns.
    with sqlite3.connect(home / "memory.sqlite3") as db:
        db.execute("PRAGMA foreign_keys=ON")
        for case in fixtures:
            name = case["id"]
            project = db.execute("INSERT INTO projects(workspace,alias) VALUES (?,?)",
                                 (str(workspace / name), name)).lastrowid
            known[name] = {}
            turn = 1
            aliases = {}
            for seq, (label, date, speaker, text) in enumerate(case["events"], start=1):
                if date not in aliases:
                    now = int(datetime.fromisoformat(date).replace(tzinfo=timezone.utc).timestamp())
                    alias = f"{name}-{date}"
                    meta = json.dumps(dict(id=alias, title=name, created=now, updated=now, turns=1))
                    aliases[date] = db.execute(
                        "INSERT INTO sessions(project,alias,audience,updated,metadata,turn) VALUES(?,?,'owner',?,?,1)",
                        (project, alias, now, meta)).lastrowid
                session = aliases[date]
                payload = json.dumps(dict(role=speaker, content=text), ensure_ascii=False)
                digest = hashlib.sha256(payload.encode()).digest()
                db.execute("INSERT OR IGNORE INTO payloads(session,digest,body) VALUES(?,?,?)", (session, digest, payload))
                body = db.execute("SELECT id FROM payloads WHERE session=? AND digest=?", (session, digest)).fetchone()[0]
                db.execute("""INSERT INTO events(session,seq,turn,project,recorded,kind,payload,searchable)
                              VALUES(?,?,?,?,?,?,?,?)""",
                           (session, seq, turn, project, now, speaker, body, text))
                known[name][label] = f"{session}#{seq}"
            db.executemany("INSERT INTO jobs(session,turn) VALUES(?,1)", [(s,) for s in aliases.values()])
    return known


def plain(text):
    """Without the hyphens and quotes that answers differ in."""
    return " ".join(re.findall(r"\w+", text.casefold()))


def evaluate(binary, env, workspace, fixtures, known, mode, answers):
    scores = defaultdict(lambda: defaultdict(int))
    misses = []
    times = []
    process = subprocess.Popen([binary, "-C", workspace, "memory", "probe"], env=env,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        for case in fixtures:
            for q in case["questions"]:
                required = {known[case["id"]][event] for event in q["evidence"]}
                start = monotonic()
                process.stdin.write(json.dumps(dict(project=case["id"], mode=mode,
                                                    query=q["query"], answer=answers)) + "\n")
                process.stdin.flush()
                reply = json.loads(process.stdout.readline())
                times.append(1000 * (monotonic() - start))
                received = set(re.findall(r"(?m)^ *(?:claim \d+ · )?(\d+#\d+) ", reply["evidence"]))
                bucket = scores[q["bucket"]]
                bucket["questions"] += 1
                bad = sorted(received - set(known[case["id"]].values()))
                if bad:
                    bucket["wrong_scope_or_invalid"] += len(bad)
                if required:
                    bucket["retrieval_questions"] += 1
                    bucket["all_evidence_in_top_six"] += int(required <= received)
                miss = {"case": case["id"], "bucket": q["bucket"], "missing_evidence": sorted(required-received),
                        "wrong_scope_or_invalid": bad}
                if answers:
                    answer = {"text": "", "citations": [], "abstain": False, **reply["answer"]}
                    text = plain(answer["text"])
                    cites = set(answer["citations"])
                    abstain = answer["abstain"] is True
                    allowed_abstention = q["bucket"] in {"abstention", "conflict"}
                    correct = (abstain == allowed_abstention
                               and all(plain(f) in text for f in q["expected"])
                               and not any(plain(f) in text for f in q["forbidden"])
                               and required <= cites and cites <= received)
                    bucket["correct_with_required_citations"] += int(correct)
                    bucket["valid_citation_ids"] += len(cites & received)
                    bucket["citation_ids"] += len(cites)
                    if allowed_abstention:
                        bucket["abstained"] += int(abstain)
                    if not correct:
                        miss["answer"] = answer
                if any(miss[k] for k in ("missing_evidence", "wrong_scope_or_invalid")) or "answer" in miss:
                    misses.append(miss)
        process.stdin.close()
        if process.wait(timeout=15) != 0:
            raise RuntimeError("recall process failed")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
    times.sort()
    return {"scores": scores, "misses": misses,
            "p50_ms": statistics.median(times), "p95_ms": times[int(.95 * (len(times) - 1))]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/ezharness"))
    parser.add_argument("--models", type=Path, help="model directory prepared by native_memory/setup.py")
    parser.add_argument("--split", choices=["dev", "held-out"], default="held-out")
    parser.add_argument("--answers", action="store_true", help="use the pinned local answer model and grade report")
    parser.add_argument("--chat", action="store_true",
                        help="learn and answer with the chat model of EZHARNESS_MODEL, _BASE_URL and _API_KEY")
    parser.add_argument("--profile", choices=["lexical", "hybrid", "reranked"], help="only this one")
    parser.add_argument("--crowded", action="store_true", help="the held-out cases in one project, among hundreds of other messages")
    parser.add_argument("--limit-cases", type=int)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.answers and not (args.models or args.chat):
        parser.error("--answers requires --models or --chat")
    binary = args.binary.resolve()
    fixtures = [crowded()] if args.crowded else list(scenarios(args.split))[:args.limit_cases]
    if not fixtures:
        parser.error("no cases selected")
    with tempfile.TemporaryDirectory(prefix="ezh-memory-eval-") as temp:
        home, workspace = Path(temp) / "home", Path(temp) / "work"
        workspace.mkdir()
        home.mkdir()
        env = {"HOME": str(home), "EZHARNESS_HOME": str(home), "PATH": os.environ["PATH"],
               "LANG": "C.UTF-8", "TZ": "UTC"}
        if args.chat:
            for name in ("EZHARNESS_MODEL", "EZHARNESS_BASE_URL", "EZHARNESS_API_KEY"):
                env[name] = os.environ[name]
            env["EZHARNESS_MEMORY_LEARN"] = "chat"
        if args.models:
            (home / "memory-models").symlink_to(args.models.resolve(), target_is_directory=True)
        known = seed(binary, env, home, workspace, fixtures)
        profiles = ["lexical"]
        if args.models or args.chat:
            start = monotonic()
            # The chat model only gets the turns of the workspace it runs in.
            for case in fixtures if args.chat else [None]:
                folder = workspace / case["id"] if case else workspace
                folder.mkdir(exist_ok=True)
                subprocess.run([binary,"-C",folder,"memory","drain"], env=env, check=True)
            print(f"Enrichment took {monotonic()-start:.1f}s", flush=True)
            profiles += ["hybrid", "reranked"] if args.models else ["reranked"]
            with sqlite3.connect(home / "memory.sqlite3") as db:
                report_claims = [dict(zip(("id", "alias", "kind", "subject", "assertion", "status", "replaced"), row)) for row in db.execute(
                    """SELECT c.id,p.alias,c.kind,c.subject,c.assertion,c.status,
                       EXISTS(SELECT 1 FROM relations WHERE older=c.id) FROM claims c
                       JOIN sessions s ON s.id=c.session JOIN projects p ON p.id=s.project ORDER BY c.id""")]
        else:
            report_claims = []
        if args.profile:
            profiles = [args.profile]
        report = {"split": args.split, "cases": len(fixtures), "answer_model": args.answers,
                  "learned": report_claims, "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(), "profiles": {}}
        for profile in profiles:
            report["profiles"][profile] = evaluate(binary, env, workspace, fixtures, known, profile, args.answers)
            args.output.write_text(json.dumps(report, indent=2) + "\n")
            print(profile, report["profiles"][profile]["scores"], flush=True)


if __name__ == "__main__":
    main()
