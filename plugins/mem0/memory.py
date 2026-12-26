#!/usr/bin/env python3
"""Mem0 (https://docs.mem0.ai) as a memory plugin for ezharness. What you and
your agent say goes to your Mem0 account, which keeps what matters, with its
own model, and finds it again. Requests come on stdin, one a run
(docs/plugins-runbook.md, "Memory from a plugin").

Each memory carries the messages it came from, so that ezharness can check it,
and so that forgetting a message forgets what Mem0 made of it. Mem0 learns in
the background: what it hadn't finished when a message was forgotten goes when
it turns up."""
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime

SETTING = "EZHARNESS_PLUGIN_MEM0__"
KEY = SETTING + "API_KEY"
URL = os.environ.get(SETTING + "URL", "").strip().rstrip("/") or "https://api.mem0.ai"
USER = os.environ.get(SETTING + "USER", "").strip() or "ezharness"
DATA = os.environ.get(SETTING + "DATA", "").strip() or "/data"
# The messages it was given, and those forgotten since: one a line.
GIVEN = os.path.join(DATA, "given.txt")
FORGOTTEN = os.path.join(DATA, "forgotten.txt")
REFERENCES = "ezharness_references"


def fail(why):
    sys.exit(why)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """The key is for this address, and for no other."""
    def redirect_request(self, *_):
        return None


def call(method, path, body=None, query=None):
    key = os.environ.get(KEY, "").strip()
    if not key:
        fail(f"Mem0 isn't set up: put {KEY}=… in ~/.ezharness/.env")
    url = URL + path + ("?" + urllib.parse.urlencode(query) if query else "")
    headers = {"Authorization": f"Token {key}", "Accept": "application/json"}
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    try:
        with urllib.request.build_opener(NoRedirect).open(urllib.request.Request(url, data, headers, method=method), timeout=60) as reply:
            text = reply.read()
            return json.loads(text) if text.strip() else {}
    except urllib.error.HTTPError as e:
        why = {401: f"Mem0 refused the key in {KEY}", 429: "Mem0 says that was too many requests"}
        fail(why.get(e.code) or f"Mem0 answered {method} {path} with error {e.code}: {e.read(300).decode(errors='replace')}")
    except (OSError, ValueError) as e:
        fail(f"Mem0 can't be reached: {e}")


def lines(path):
    try:
        with open(path, encoding="utf-8") as f:
            return {line.strip() for line in f if line.strip()}
    except FileNotFoundError:
        return set()


def note(path, items):
    with open(path, "a", encoding="utf-8") as f:
        f.writelines(f"{item}\n" for item in items)


def cited(memory):
    return [r for r in str((memory.get("metadata") or {}).get(REFERENCES) or "").split(",") if r]


def retain(turns):
    given = lines(GIVEN)
    for turn in turns:
        # Again, after ezharness stopped before it heard back: once is enough.
        messages = [m for m in turn["messages"] if m["reference"] not in given]
        if not messages:
            continue
        metadata = {REFERENCES: ",".join(m["reference"] for m in messages)}
        if turn.get("project"):
            metadata["ezharness_project"] = turn["project"]
        body = {"messages": [{"role": m["role"], "content": m["text"]} for m in messages], "user_id": USER, "metadata": metadata}
        dated = [m["at"] for m in messages if m.get("at")]
        if dated:
            body["timestamp"] = int(datetime.fromisoformat(dated[0].replace("Z", "+00:00")).timestamp())
        call("POST", "/v3/memories/add/", body)
        note(GIVEN, [m["reference"] for m in messages])


def delete(ids):
    for start in range(0, len(ids), 1000):
        call("DELETE", "/v1/batch/", {"memories": [{"memory_id": i} for i in ids[start:start + 1000]]})


def usable(memories):
    """Those that cite messages. What rests on a forgotten one goes now."""
    forgotten = lines(FORGOTTEN)
    kept, gone = [], []
    for m in memories:
        refs = cited(m)
        if forgotten & set(refs):
            gone.append(m["id"])
        elif refs and m.get("memory"):
            kept.append({"text": m["memory"], "references": refs})
    delete(gone)
    return kept


def everything():
    page = 1
    while True:
        found = call("POST", "/v3/memories/", {"filters": {"user_id": USER}}, {"page": page, "page_size": 200})
        yield from found.get("results") or []
        if not found.get("next"):
            return
        page += 1


def forget(request):
    if request.get("all"):
        call("DELETE", "/v1/memories/", query={"user_id": USER})
        for path in (GIVEN, FORGOTTEN):
            if os.path.exists(path):
                os.remove(path)
        return
    gone = set(request["references"])
    note(FORGOTTEN, sorted(gone))
    delete([m["id"] for m in everything() if gone & set(cited(m))])


def main():
    request = json.load(sys.stdin)
    if request.get("version") != 1:
        fail(f"this Mem0 plugin doesn't know version {request.get('version')} of the requests")
    op = request.get("op")
    if op == "retain":
        retain(request["turns"])
    elif op == "recall":
        limit = int(request.get("limit") or 8)
        found = call("POST", "/v3/memories/search/", {"query": request["query"], "filters": {"user_id": USER}, "top_k": limit + 8})
        print(json.dumps({"memories": usable(found.get("results") or [])[:limit]}))
    elif op == "forget":
        forget(request)
    elif op == "export":
        print(json.dumps({"memories": usable(list(everything()))}))
    else:
        fail(f"this Mem0 plugin doesn't know {op!r}")


main()
