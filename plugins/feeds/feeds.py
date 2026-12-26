#!/usr/bin/env python3
"""List the newest articles of news feeds (RSS and Atom). JSON comes in on
stdin; what's printed goes to the agent."""
import datetime
import email.utils
import html
import html.parser
import ipaddress
import json
import os
import re
import socket
import sys
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor
from http.client import HTTPException

URLS = "EZHARNESS_PLUGIN_FEEDS__URLS"
LOCAL = os.environ.get("EZHARNESS_PLUGIN_FEEDS__LOCAL", "").strip() == "1"
MOST_BYTES = 5 << 20
MOST_FEEDS = 20
UTC = datetime.timezone.utc


def fail(why):
    print(why)
    sys.exit(1)


connect = socket.create_connection


def connect_outside(address, *args, **kwargs):
    """Not to this computer or its network: an article could talk the agent into
    asking for something there. The address checked is the one connected to."""
    host, port = address
    for *_, where in socket.getaddrinfo(host, port, type=socket.SOCK_STREAM):
        ip = ipaddress.ip_address(where[0].partition("%")[0])
        ip = getattr(ip, "ipv4_mapped", None) or ip
        if not LOCAL and (not ip.is_global or ip.is_multicast):
            raise OSError(f"{host} is on your own network. To allow that, put EZHARNESS_PLUGIN_FEEDS__LOCAL=1 in ~/.ezharness/.env")
        try:
            return connect((where[0], port), *args, **kwargs)
        except OSError as e:
            problem = e
    raise problem


socket.create_connection = connect_outside


def get(url):
    if not url.startswith(("https://", "http://")):
        raise ValueError("its address must start with https:// or http://")
    request = urllib.request.Request(url, headers={"User-Agent": "ezharness-feeds/1.0", "Accept": "application/rss+xml, application/atom+xml, application/xml;q=0.9, */*;q=0.5"})
    # No files or FTP, also not after a redirect.
    opener = urllib.request.OpenerDirector()
    for handler in (urllib.request.HTTPHandler, urllib.request.HTTPSHandler, urllib.request.HTTPRedirectHandler, urllib.request.HTTPDefaultErrorHandler, urllib.request.HTTPErrorProcessor):
        opener.add_handler(handler())
    with opener.open(request, timeout=15) as reply:
        data = reply.read(MOST_BYTES + 1)
        if len(data) > MOST_BYTES:
            raise ValueError("it is too big")
        return reply.url, data


class Links(html.parser.HTMLParser):
    """The feeds a web page says it has."""
    found = ()

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if tag == "link" and (a.get("type") or "").lower() in ("application/rss+xml", "application/atom+xml") and a.get("href"):
            self.found += (a["href"],)


def plain(text):
    return " ".join(html.unescape(re.sub(r"<[^>]*>", " ", html.unescape(text or ""))).split())


def clip(text, most):
    return text if len(text) <= most else text[:most].rsplit(" ", 1)[0] + "…"


def when(text):
    text = (text or "").strip()
    for parse in (datetime.datetime.fromisoformat, email.utils.parsedate_to_datetime):
        try:
            at = parse(text)
            return at.astimezone(UTC) if at.tzinfo else at.replace(tzinfo=UTC)
        except (ValueError, TypeError, OverflowError):
            pass
    return None


def articles(root, url):
    site = ""
    for e in root.iter():
        kind = e.tag.rpartition("}")[2] if isinstance(e.tag, str) else ""
        if kind == "title" and not site:
            site = plain(e.text)
        if kind not in ("item", "entry"):
            continue
        has, link = {}, ""
        for c in e:
            space, _, name = c.tag.rpartition("}") if isinstance(c.tag, str) else ("", "", "")
            if "/mrss" in space:
                continue  # about its pictures
            if name == "link" and c.get("rel", "alternate") == "alternate":
                link = link or (c.get("href") or c.text or "").strip()
            elif name not in has and (c.text or "").strip():
                has[name] = c.text
        first = lambda *names: next((has[n] for n in names if n in has), "")
        link = link or (has.get("guid") or "")
        yield {
            "site": site or urllib.parse.urlsplit(url).hostname,
            "title": plain(first("title")) or "(no title)",
            "link": urllib.parse.urljoin(url, link.strip()) if link else "",
            "at": when(first("pubDate", "published", "date", "updated")),
            "text": plain(first("description", "summary", "encoded", "content")),
        }


def read(url):
    """The articles of one feed, or why there are none."""
    try:
        where, data = get(url)
        try:
            root = ET.fromstring(data)
        except ET.ParseError:
            root = None
        if root is None or root.tag.rpartition("}")[2] == "html":
            page = Links()
            page.feed(data.decode(errors="replace"))
            if not page.found:
                raise ValueError("it's not a feed, and doesn't name one")
            where, data = get(urllib.parse.urljoin(where, page.found[0]))
            root = ET.fromstring(data)
        return list(articles(root, where)), None
    except ET.ParseError as e:
        return [], f"{url}: its feed is damaged ({e})"
    except (OSError, ValueError, HTTPException) as e:
        return [], f"{url}: {e}"


def number(args, key, default, most):
    try:
        return min(max(int(args.get(key) or default), 1), most)
    except (TypeError, ValueError):
        fail(f"`{key}` must be a number")


def main():
    args = json.load(sys.stdin)
    urls = args.get("urls") or re.split(r"[\s,]+", os.environ.get(URLS, "").strip())
    urls = list(dict.fromkeys(u.strip() for u in ([urls] if isinstance(urls, str) else urls) if str(u).strip()))[:MOST_FEEDS]
    if not urls:
        fail(f"Which feeds? Give `urls`, or tell the user to put those they follow in ~/.ezharness/.env, as {URLS}=https://…,https://… and restart ezharness.")
    count = number(args, "count", 12, 50)
    oldest = datetime.datetime.now(UTC) - datetime.timedelta(days=number(args, "days", 1, 3650)) if args.get("days") else None
    with ThreadPoolExecutor(8) as pool:
        results = list(pool.map(read, urls))
    newest = lambda a: a["at"] or datetime.datetime.min.replace(tzinfo=UTC)
    found, seen = [], set()
    good = sum(1 for got, _ in results if got) or 1
    for got, _ in results:
        # The same from each, so that a busy site doesn't crowd out the others.
        got = [a for a in got if not oldest or not a["at"] or a["at"] >= oldest]
        for a in sorted(got, key=newest, reverse=True)[:-(-count // good)]:
            if (a["link"] or a["title"]) not in seen:
                seen.add(a["link"] or a["title"])
                found.append(a)
    for n, a in enumerate(sorted(found, key=newest, reverse=True)[:count], 1):
        at = f" · {a['at']:%Y-%m-%d %H:%M} UTC" if a["at"] else ""
        print(f"{n}. {clip(a['title'], 150)}\n   {clip(a['site'], 60)}{at}\n   {a['link']}")
        if a["text"] and a["text"] != a["title"]:
            print(f"   {clip(a['text'], 160)}")
    problems = [p for _, p in results if p]
    if problems:
        print("\nThese couldn't be read:\n" + "\n".join(problems))
    if not found:
        if not problems:
            print("Nothing new.")
        sys.exit(1 if problems else 0)


main()
