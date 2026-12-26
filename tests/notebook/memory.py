#!/usr/bin/env python3
"""A memory plugin for ezharness: it keeps what the user said, one memory a
message, and finds them by their words. The smallest whole example of the
contract (docs/plugins-runbook.md, "Memory from a plugin"); ezharness's tests
run it. Its memories are in /data, the plugin's own folder."""
import json
import os
import re
import sys

STORE = "/data/memories.jsonl"


def words(text):
    return set(re.findall(r"[a-z0-9]+", text.lower()))


def load():
    try:
        with open(STORE, encoding="utf-8") as f:
            return [json.loads(line) for line in f if line.strip()]
    except FileNotFoundError:
        return []


def save(memories):
    with open(STORE + ".new", "w", encoding="utf-8") as f:
        for m in memories:
            f.write(json.dumps(m) + "\n")
    os.replace(STORE + ".new", STORE)


def shown(m):
    return {"text": m["text"], "references": m["references"]}


def main():
    request = json.load(sys.stdin)
    if request.get("version") != 1:
        sys.exit(f"this plugin doesn't know version {request.get('version')} of the requests")
    memories = load()
    op = request["op"]
    if op == "retain":
        # A message can come again, if ezharness stopped before this answered. A
        # turn can come again with a message it didn't have: a correction.
        have = {r for m in memories for r in m["references"]}
        for turn in request["turns"]:
            for message in turn["messages"]:
                if message["role"] == "user" and message["reference"] not in have:
                    memories.append({"text": message["text"], "references": [message["reference"]],
                                     "project": turn["project"], "at": message["at"]})
        save(memories)
    elif op == "recall":
        asked = words(request["query"])
        found = [(len(asked & words(m["text"])), n) for n, m in enumerate(memories)]
        best = sorted((f for f in found if f[0]), reverse=True)[: request["limit"]]
        print(json.dumps({"memories": [shown(memories[n]) for _, n in best]}))
    elif op == "forget":
        if request.get("all"):
            memories = []
        else:
            gone = set(request["references"])
            memories = [m for m in memories if not gone & set(m["references"])]
        save(memories)
    elif op == "export":
        print(json.dumps({"memories": [shown(m) for m in memories]}))
    else:
        sys.exit(f"this plugin doesn't know {op!r}")


main()
