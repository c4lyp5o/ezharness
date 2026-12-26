#!/usr/bin/env python3
"""Search and read the web with Firecrawl (https://docs.firecrawl.dev). JSON
comes in on stdin; what's printed goes to the agent. A search costs two
credits. A page costs one, and a PDF one more for each of its pages."""
import json
import os
import sys
import urllib.error
import urllib.request

KEY = "EZHARNESS_PLUGIN_FIRECRAWL__API_KEY"
URL = os.environ.get("EZHARNESS_PLUGIN_FIRECRAWL__URL", "").strip().rstrip("/")
PDF_PAGES = 10


def fail(why):
    print(why)
    sys.exit(1)


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """The key is for this address, and for no other."""
    def redirect_request(self, *_):
        return None


def post(path, body, timeout):
    key = os.environ.get(KEY, "").strip()
    headers = {"Content-Type": "application/json"}
    if key:
        headers["Authorization"] = f"Bearer {key}"
    elif not URL:
        # Your own Firecrawl may not need one.
        fail(f"Firecrawl isn't set up. Tell the user to put {KEY}=… in ~/.ezharness/.env and restart ezharness.")
    request = urllib.request.Request((URL or "https://api.firecrawl.dev") + path, json.dumps(body).encode(), headers)
    try:
        with urllib.request.build_opener(NoRedirect).open(request, timeout=timeout) as reply:
            answer = json.load(reply)
    except urllib.error.HTTPError as e:
        why = {
            401: f"Firecrawl refused the key. Tell the user to check {KEY} in ~/.ezharness/.env, and to restart ezharness after changing it.",
            402: "Firecrawl's credits are used up. Tell the user.",
            408: "Firecrawl took too long for this.",
            429: "That was too many requests at once for Firecrawl. Wait a minute.",
        }
        fail(why.get(e.code) or f"Firecrawl answered with error {e.code}: {e.read(500).decode(errors='replace')}")
    except (OSError, ValueError) as e:
        fail(f"Firecrawl can't be reached: {e}")
    if not answer.get("success"):
        fail(f"Firecrawl couldn't do this: {str(answer.get('error'))[:500]}")
    return answer.get("data") or {}


def search(args):
    query = str(args.get("query") or "").strip()
    if not query:
        fail("`query` is empty")
    try:
        count = min(max(int(args.get("results") or 5), 1), 10)
    except (TypeError, ValueError):
        fail("`results` must be a number")
    body = {"query": query[:500], "limit": count, "sources": [{"type": "web"}]}
    if args.get("recent"):
        when = {"day": "qdr:d", "week": "qdr:w", "month": "qdr:m", "year": "qdr:y"}
        body["tbs"] = when.get(args["recent"]) or fail("`recent` is day, week, month or year")
    if args.get("sites"):
        body["includeDomains"] = args["sites"]
    found = [r for r in post("/v2/search", body, 30).get("web") or [] if r.get("url")]
    if not found:
        fail("Nothing found.")
    for n, r in enumerate(found, 1):
        text = " ".join((r.get("description") or "").split())
        print(f"{n}. {r.get('title') or '(no title)'}\n   {r['url']}\n   {text[:600]}{'…' if len(text) > 600 else ''}\n")
    print("Open a page with web_fetch to read all of it.")


def read(args):
    url = str(args["url"]).strip()
    if not url.startswith(("https://", "http://")):
        fail("`url` must start with https:// or http://")
    body = {"url": url, "formats": [{"type": "markdown"}], "parsers": [{"type": "pdf", "maxPages": PDF_PAGES}], "timeout": 60000}
    page = post("/v2/scrape", body, 75)
    about = page.get("metadata") or {}
    print(f"{about.get('title') or '(no title)'}\n{about.get('sourceURL') or url} (HTTP {about.get('statusCode', '?')})\n")
    print(page.get("markdown") or "(the page has no text)")
    if (about.get("totalPages") or 0) > (about.get("numPages") or PDF_PAGES):
        print(f"\n(These are the first {about.get('numPages') or PDF_PAGES} of {about['totalPages']} pages. Each costs a credit.)")


def main():
    args = json.load(sys.stdin)
    read(args) if args.get("url") else search(args)


main()
