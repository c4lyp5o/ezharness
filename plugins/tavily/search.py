#!/usr/bin/env python3
"""Search the web with Tavily (https://docs.tavily.com). JSON comes in on
stdin; what's printed goes to the agent. One search costs one credit."""
import json
import os
import sys
import urllib.error
import urllib.request

KEY = "EZHARNESS_PLUGIN_TAVILY__API_KEY"
URL = os.environ.get("EZHARNESS_PLUGIN_TAVILY__URL", "").strip().rstrip("/") or "https://api.tavily.com"


def fail(why):
    print(why)
    sys.exit(1)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """The key is for this address, and for no other."""
    def redirect_request(self, *_):
        return None


def post(path, body):
    key = os.environ.get(KEY, "").strip()
    if not key:
        fail(f"Tavily isn't set up. Tell the user to put {KEY}=… in ~/.ezharness/.env and restart ezharness.")
    request = urllib.request.Request(URL + path, json.dumps(body).encode(), {"Content-Type": "application/json", "Authorization": f"Bearer {key}"})
    try:
        with urllib.request.build_opener(NoRedirect).open(request, timeout=30) as reply:
            return json.load(reply)
    except urllib.error.HTTPError as e:
        why = {
            401: f"Tavily refused the key. Tell the user to check {KEY} in ~/.ezharness/.env, and to restart ezharness after changing it.",
            429: "That was too many searches at once for Tavily. Wait a minute.",
            432: "Tavily's credits are used up, or its limit is reached. Tell the user.",
            433: "Tavily's pay-as-you-go limit is reached. Tell the user.",
        }
        fail(why.get(e.code) or f"Tavily answered with error {e.code}: {e.read(500).decode(errors='replace')}")
    except (OSError, ValueError) as e:
        fail(f"Tavily can't be reached: {e}")


def main():
    args = json.load(sys.stdin)
    query = str(args.get("query") or "").strip()
    if not query:
        fail("`query` is empty")
    try:
        count = min(max(int(args.get("results") or 5), 1), 10)
    except (TypeError, ValueError):
        fail("`results` must be a number")
    body = {"query": query, "max_results": count, "search_depth": "basic"}
    if args.get("recent"):
        body["time_range"] = args["recent"]
    if args.get("sites"):
        body["include_domains"] = args["sites"]
    found = [r for r in post("/search", body).get("results") or [] if r.get("url")]
    if not found:
        fail("Nothing found.")
    for n, r in enumerate(found, 1):
        text = " ".join((r.get("content") or "").split())
        print(f"{n}. {r.get('title') or '(no title)'}\n   {r['url']}\n   {text[:600]}{'…' if len(text) > 600 else ''}\n")
    print("Open a page with web_fetch to read all of it.")


main()
