#!/usr/bin/env python3
"""Your conversations with Hermes Agent, for `ezharness memory import-chats`.

Reads Hermes's state.db without changing it, and writes one conversation per
line: your direct chats and terminal sessions, no cron jobs, sub-agents, other
agents or group chats. A conversation that Hermes went on with after compacting
it is one conversation. Of each turn, what you said and the answer it ended
with; not its notices, tool calls or what it said on the way.

    python3 migrate/hermes.py --out hermes-chats.jsonl
    ezharness -C WORKSPACE memory import-chats hermes-chats.jsonl

It prints how many it found, never what was said.
"""
import argparse
import collections
import json
import re
import sqlite3
import sys
from pathlib import Path

# Direct chats, and Hermes's own terminal, web and one-off sessions.
PICK = """SELECT id FROM sessions WHERE
    (chat_type='dm' AND source IN ('matrix','telegram','discord','slack','whatsapp','signal','local','oneshot','tui'))
    OR (chat_type IS NULL AND source IN ('cli','tui','webui'))"""

# Hermes puts these in your place: they aren't yours.
NOTICES = re.compile(r"^\[\s*(context compaction|out of band|important:? background process|system\b|still in progress)", re.I)
# And puts these before what you said.
PREFIX = re.compile(r"^\[(workspace::[^\]]*|triggering message id:[^\]]*)\]\s*", re.I)


def yours(text, dropped):
    text = text.strip()
    if NOTICES.match(text):
        dropped["Hermes's notices"] += 1
        return None
    return PREFIX.sub("", text, count=1).strip() or None


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--db", type=Path, default=Path.home() / ".hermes" / "state.db")
    parser.add_argument("--out", type=Path, required=True, help="where to write the conversations (JSON lines)")
    args = parser.parse_args()
    db = sqlite3.connect(f"file:{args.db}?mode=ro", uri=True)

    parent = dict(db.execute(f"SELECT id, parent_session_id FROM sessions WHERE id IN ({PICK})"))
    titles = dict(db.execute(f"SELECT id, coalesce(title,'') FROM sessions WHERE id IN ({PICK})"))

    def root(s):
        seen = set()
        while parent.get(s) in parent and s not in seen:
            seen.add(s)
            s = parent[s]
        return s

    dropped = collections.Counter()
    seen = set()
    chats = collections.defaultdict(list)
    rows = db.execute(f"""SELECT session_id, id, role, content, timestamp, display_kind FROM messages
        WHERE session_id IN ({PICK}) AND role IN ('user','assistant') AND trim(coalesce(content,''))!=''
        ORDER BY timestamp, id""")
    for session, _, role, content, at, kind in rows:
        if kind not in (None, "steer"):
            dropped[f"marked {kind}"] += 1
            continue
        text = yours(content, dropped) if role == "user" else content.strip()
        if not text:
            continue
        # Hermes keeps copies when it compacts or goes on in a new session.
        key = (role, content, int(at))
        if key in seen:
            dropped["copies"] += 1
            continue
        seen.add(key)
        chats[root(session)].append((at, role, text))

    out = []
    for chat, said in chats.items():
        turns = []
        for at, role, text in sorted(said, key=lambda m: m[0]):
            if role == "user":
                turns.append([{"role": "user", "text": text, "at": int(at)}, None])
            elif turns:
                # The answer it ended the turn with.
                turns[-1][1] = {"role": "assistant", "text": text, "at": int(at)}
            else:
                dropped["replies before you said anything"] += 1
        messages = [m for turn in turns for m in turn if m]
        if messages:
            out.append({"id": f"hermes:{chat}", "title": titles.get(chat, ""), "messages": messages})
    out.sort(key=lambda c: c["messages"][0]["at"])
    with open(args.out, "w", encoding="utf-8") as f:
        for chat in out:
            f.write(json.dumps(chat, ensure_ascii=False) + "\n")

    mine = sum(m["role"] == "user" for c in out for m in c["messages"])
    answers = sum(m["role"] == "assistant" for c in out for m in c["messages"])
    print(f"{len(out)} conversations: {mine} of your messages, {answers} answers", file=sys.stderr)
    if out:
        import datetime
        day = lambda t: datetime.datetime.fromtimestamp(t).strftime("%Y-%m-%d")
        print(f"from {day(out[0]['messages'][0]['at'])} to {day(max(m['at'] for c in out for m in c['messages']))}", file=sys.stderr)
    for why, n in dropped.most_common():
        print(f"left out: {n} {why}", file=sys.stderr)


if __name__ == "__main__":
    main()
