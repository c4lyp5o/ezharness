#!/usr/bin/env python3
"""Hindsight (https://hindsight.ai/oss) as a memory plugin for ezharness. What
you and your agent say goes to a memory bank of your Hindsight server, which
learns facts from it with its own model, and finds them again. Requests come on
stdin, one a run (docs/plugins-runbook.md, "Memory from a plugin").

Each turn is one document, named after its messages, so that ezharness can
check what comes from it, and forgetting a message deletes its turn's document
and the facts learned from it. Only facts come up: Hindsight's observations mix
many conversations, and might keep something forgotten."""
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

SETTING = "EZHARNESS_PLUGIN_HINDSIGHT__"
URL = os.environ.get(SETTING + "URL", "").strip().rstrip("/") or "http://localhost:8888"
KEY = os.environ.get(SETTING + "API_KEY", "").strip()
BANK = os.environ.get(SETTING + "BANK", "").strip() or "ezharness"
DATA = os.environ.get(SETTING + "DATA", "").strip() or "/data"
# Messages forgotten: a document Hindsight hadn't made yet goes when it turns up.
FORGOTTEN = os.path.join(DATA, "forgotten.txt")
PREFIX = "ezharness-"
REFERENCES = "ezharness_references"
CONTEXT = "A conversation between a person and their AI agent, ezharness"
# Messages in one document, so that its name stays short.
MOST = 16


def fail(why):
    sys.exit(why)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """The key is for this address, and for no other."""
    def redirect_request(self, *_):
        return None


def bank(path=""):
    return f"/v1/default/banks/{urllib.parse.quote(BANK, safe='')}{path}"


def call(method, path, body=None, query=None, missing=None):
    """`missing`: what a 404 means, when it's not a failure."""
    url = URL + path + ("?" + urllib.parse.urlencode(query) if query else "")
    headers = {"Accept": "application/json"}
    if KEY:
        headers["Authorization"] = f"Bearer {KEY}"
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    try:
        with urllib.request.build_opener(NoRedirect).open(urllib.request.Request(url, data, headers, method=method), timeout=60) as reply:
            text = reply.read()
            return json.loads(text) if text.strip() else {}
    except urllib.error.HTTPError as e:
        if e.code == 404 and missing is not None:
            return missing
        if e.code in (401, 403):
            fail(f"Hindsight refused the key in {SETTING}API_KEY")
        fail(f"Hindsight answered {method} {path} with error {e.code}: {e.read(300).decode(errors='replace')}")
    except (OSError, ValueError) as e:
        fail(f"Hindsight can't be reached at {URL}: {e}")


def document(references):
    return PREFIX + "_".join(r.replace("#", "-") for r in references)


def named(document_id):
    """The messages a document is named after."""
    if not str(document_id or "").startswith(PREFIX):
        return []
    parts = document_id[len(PREFIX):].split("_")
    return [p.replace("-", "#") for p in parts if re.fullmatch(r"\d+-\d+", p)]


def cited(memory):
    refs = [r for r in str((memory.get("metadata") or {}).get(REFERENCES) or "").split(",") if r]
    return refs or named(memory.get("document_id"))


def lines(path):
    try:
        with open(path, encoding="utf-8") as f:
            return {line.strip() for line in f if line.strip()}
    except FileNotFoundError:
        return set()


def retain(turns):
    items = []
    for turn in turns:
        for start in range(0, len(turn["messages"]), MOST):
            part = turn["messages"][start:start + MOST]
            refs = [m["reference"] for m in part]
            metadata = {REFERENCES: ",".join(refs)}
            if turn.get("project"):
                metadata["ezharness_project"] = turn["project"]
            # Named after its messages: given again, it replaces itself.
            item = {"content": "\n".join(f"{m['role']}: {m['text']}" for m in part), "context": CONTEXT,
                    "document_id": document(refs), "metadata": metadata}
            dated = [m["at"] for m in part if m.get("at")]
            if dated:
                item["timestamp"] = dated[0]
            items.append(item)
    if items:
        call("POST", bank("/memories"), {"items": items, "async": True})


def drop(document_id):
    call("DELETE", bank(f"/documents/{urllib.parse.quote(document_id, safe='')}"), missing={})


def documents():
    offset = 0
    while True:
        page = call("GET", bank("/documents"), query={"limit": 1000, "offset": offset}, missing={})
        items = page.get("items") or []
        yield from items
        if len(items) < 1000:
            return
        offset += len(items)


def recall(request):
    body = {"query": request["query"], "types": ["world", "experience"], "max_tokens": 2048}
    when = request.get("before") or (f"{request['today']}T23:59:59Z" if request.get("today") else None)
    if when:
        body["query_timestamp"] = when
    forgotten, memories = lines(FORGOTTEN), []
    for r in call("POST", bank("/memories/recall"), body, missing={}).get("results") or []:
        refs = cited(r)
        if forgotten & set(refs):
            drop(r.get("document_id") or document(refs))
        elif refs and r.get("text"):
            memories.append({"text": r["text"], "references": refs})
    return {"memories": memories[: int(request.get("limit") or 8)]}


def forget(request):
    if request.get("all"):
        # The bank, with its settings: it's made again when it's next given something.
        call("DELETE", bank(), missing={})
        if os.path.exists(FORGOTTEN):
            os.remove(FORGOTTEN)
        return
    gone = set(request["references"])
    with open(FORGOTTEN, "a", encoding="utf-8") as f:
        f.writelines(f"{r}\n" for r in sorted(gone))
    for d in list(documents()):
        name = d.get("id") or d.get("document_id")
        if gone & set(named(name)):
            drop(name)


def export():
    memories, offset = [], 0
    while True:
        page = call("GET", bank("/memories/list"), query={"limit": 1000, "offset": offset}, missing={})
        items = page.get("items") or []
        memories += [{"text": m["text"], "references": cited(m)} for m in items if m.get("text")]
        if len(items) < 1000:
            return {"memories": memories}
        offset += len(items)


def main():
    request = json.load(sys.stdin)
    if request.get("version") != 1:
        fail(f"this Hindsight plugin doesn't know version {request.get('version')} of the requests")
    op = request.get("op")
    if op == "retain":
        retain(request["turns"])
    elif op == "recall":
        print(json.dumps(recall(request)))
    elif op == "forget":
        forget(request)
    elif op == "export":
        print(json.dumps(export()))
    else:
        fail(f"this Hindsight plugin doesn't know {op!r}")


main()
