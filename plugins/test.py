#!/usr/bin/env python3
"""Test the plugins here against pretend services: python3 plugins/test.py"""
import http.client
import http.server
import base64
import datetime
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.parse
import warnings
import zipfile
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread

HERE = Path(__file__).parent


class Service(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.got = (self.path, self.headers.get("Authorization"), body)
        status, answer = self.server.answer
        data = answer if isinstance(answer, bytes) else json.dumps(answer).encode()
        self.send_response(status)
        if status in (302, 307):
            self.send_header("Location", "http://127.0.0.1:9/elsewhere")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.server.asked.append(self.path)
        status, kind, body = self.server.pages.get(self.path.partition("?")[0], (404, "text/plain", "no such page"))
        data = body.encode()
        self.send_response(status)
        self.send_header("Location" if status == 302 else "Content-Type", kind)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_):
        pass


def office(path, parts):
    with zipfile.ZipFile(path, "w") as z:
        for name, text in parts.items():
            z.writestr(name, text)


class Plugins(unittest.TestCase):
    def setUp(self):
        self.service = HTTPServer(("127.0.0.1", 0), Service)
        Thread(target=self.service.serve_forever, daemon=True).start()
        self.addCleanup(self.service.server_close)
        self.addCleanup(self.service.shutdown)

    def run_tool(self, plugin, args, answer=(200, {}), key="k-123", url=True):
        name = f"EZHARNESS_PLUGIN_{plugin.upper()}__"
        env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8"}
        if key:
            env[name + "API_KEY"] = key
        if url:
            env[name + "URL"] = f"http://127.0.0.1:{self.service.server_port}/"
        self.service.answer, self.service.got = answer, None
        script = HERE / plugin / {"tavily": "search.py", "firecrawl": "firecrawl.py"}[plugin]
        done = subprocess.run([sys.executable, "-B", script], input=json.dumps(args), env=env, capture_output=True, text=True, timeout=20)
        self.assertEqual(done.stderr, "", "it must not crash")
        self.assertNotIn("k-123", done.stdout)
        return done.returncode, done.stdout

    def test_searches(self):
        page = {"title": "A page", "url": "https://a.example/x"}
        long = "word " * 300
        for plugin, path, answer in [
            ("tavily", "/search", {"results": [{**page, "content": long}, {"title": "no address"}]}),
            ("firecrawl", "/v2/search", {"success": True, "data": {"web": [{**page, "description": long}, {"title": "no address"}]}}),
        ]:
            code, out = self.run_tool(plugin, {"query": "cats", "results": 99, "recent": "week", "sites": ["a.example"]}, (200, answer))
            self.assertEqual(code, 0, out)
            self.assertTrue(out.startswith("1. A page\n   https://a.example/x\n   word word"), out)
            self.assertLess(len(out), 900)
            self.assertNotIn("2. ", out)
            got_path, auth, body = self.service.got
            self.assertEqual((got_path, auth, body["query"]), (path, "Bearer k-123", "cats"))
            if plugin == "tavily":
                self.assertEqual((body["max_results"], body["time_range"], body["include_domains"]), (10, "week", ["a.example"]))
            else:
                self.assertEqual((body["limit"], body["tbs"], body["includeDomains"]), (10, "qdr:w", ["a.example"]))
            empty = {"results": []} if plugin == "tavily" else {"success": True, "data": {}}
            self.assertEqual(self.run_tool(plugin, {"query": "cats"}, (200, empty)), (1, "Nothing found.\n"))
            for bad in [{"query": " "}, {"query": "x", "results": "many"}]:
                code, out = self.run_tool(plugin, bad)
                self.assertTrue(code == 1 and out.startswith("`") and self.service.got is None, out)

    def test_reads_a_page(self):
        answer = {"success": True, "data": {"markdown": "# Hi\n\nthere", "metadata": {"title": "T", "sourceURL": "https://a.example/", "statusCode": 200}}}
        code, out = self.run_tool("firecrawl", {"url": "https://a.example"}, (200, answer))
        self.assertEqual((code, out), (0, "T\nhttps://a.example/ (HTTP 200)\n\n# Hi\n\nthere\n"))
        path, _, body = self.service.got
        self.assertEqual((path, body["url"], body["parsers"][0]["maxPages"]), ("/v2/scrape", "https://a.example", 10))
        answer["data"]["metadata"].update(numPages=10, totalPages=40)
        self.assertIn("first 10 of 40 pages", self.run_tool("firecrawl", {"url": "https://a.example"}, (200, answer))[1])
        self.assertEqual(self.run_tool("firecrawl", {"url": "file:///etc/passwd"})[0], 1)
        self.assertIn("couldn't do this: no", self.run_tool("firecrawl", {"url": "https://a.example"}, (200, {"success": False, "error": "no"}))[1])

    def test_says_what_is_wrong(self):
        for plugin, codes in [("tavily", {401: "refused the key", 429: "too many", 432: "used up", 500: "error 500: oops"}), ("firecrawl", {401: "refused the key", 402: "used up", 429: "too many", 500: "error 500: oops"})]:
            for status, says in codes.items():
                code, out = self.run_tool(plugin, {"query": "x"}, (status, b"oops"))
                self.assertTrue(code == 1 and says in out, out)
            # The key isn't sent on to another address.
            code, out = self.run_tool(plugin, {"query": "x"}, (302, b""))
            self.assertTrue(code == 1 and "error 302" in out, out)
            self.assertIn("can't be reached", self.run_tool(plugin, {"query": "x"}, (200, b"not json"))[1])
            code, out = self.run_tool(plugin, {"query": "x"}, key=None, url=False)
            self.assertTrue(code == 1 and f"EZHARNESS_PLUGIN_{plugin.upper()}__API_KEY=" in out, out)
        # Your own Firecrawl may not need a key.
        self.assertEqual(self.run_tool("firecrawl", {"query": "x"}, (200, {"success": True}), key=None), (1, "Nothing found.\n"))
        self.assertIsNone(self.service.got[1])

    def run_plain(self, script, args, cwd=None, pages=None, **env):
        """Run a tool that needs no key."""
        self.service.pages, self.service.asked = pages or {}, []
        base = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8"}
        done = subprocess.run([sys.executable, "-B", HERE / script], input=json.dumps(args), env={**base, **env}, cwd=cwd, capture_output=True, text=True, timeout=60)
        self.assertEqual(done.stderr, "", "it must not crash")
        return done.returncode, done.stdout

    def test_feeds(self):
        here = f"http://127.0.0.1:{self.service.server_port}"
        item = lambda title, link, date: f"<item><title>{title}</title><link>{link}</link><pubDate>{date}</pubDate><description>&lt;p&gt;Some &amp;amp; more&lt;/p&gt;</description></item>"
        rss = '<rss xmlns:media="http://search.yahoo.com/mrss/"><channel><title>News</title>' + "".join([
            item("Old", "http://n/1", "Mon, 01 Jan 2024 10:00:00 +0800"),
            "<item><media:title>A picture</media:title><title>New</title><link>http://n/2</link><pubDate>Tue, 02 Jan 2024 10:00:00 GMT</pubDate></item>",
        ]) + "</channel></rss>"
        atom = '<feed xmlns="http://www.w3.org/2005/Atom"><title>Blog</title><entry><title>Post</title><link rel="self" href="/no"/><link href="/post"/><updated>2024-01-01T23:00:00Z</updated></entry></feed>'
        pages = {
            "/rss": (200, "text/xml", rss), "/atom": (200, "text/xml", atom), "/bad": (200, "text/xml", "<rss><channel>"),
            "/site": (200, "text/html", '<!doctype html><br><link rel="alternate" type="application/rss+xml" href="/rss">'),
            "/away": (302, "file:///etc/passwd", ""),
            "/bomb": (200, "text/xml", '<!DOCTYPE r [<!ENTITY a "' + "x" * 9000 + '">' + "".join(f'<!ENTITY {b} "{f"&{a};" * 99}">' for a, b in zip("abcd", "bcde")) + "]><rss>&e;</rss>"),
        }
        read = lambda args, **env: self.run_plain("feeds/feeds.py", args, pages=pages, **{"EZHARNESS_PLUGIN_FEEDS__LOCAL": "1", **env})
        code, out = read({"urls": [f"{here}/atom", f"{here}/site"]})
        self.assertEqual((code, out), (0, f"1. New\n   News · 2024-01-02 10:00 UTC\n   http://n/2\n"
            f"2. Post\n   Blog · 2024-01-01 23:00 UTC\n   {here}/post\n3. Old\n   News · 2024-01-01 02:00 UTC\n   http://n/1\n   Some & more\n"))
        # A busy site leaves room for the others.
        code, out = read({"urls": [f"{here}/rss", f"{here}/atom"], "count": 2})
        self.assertTrue("New" in out and "Post" in out and "Old" not in out, out)
        self.assertEqual(read({"urls": [f"{here}/rss"], "days": 2}), (0, "Nothing new.\n"))
        # The user's own.
        self.assertIn("Post", read({}, EZHARNESS_PLUGIN_FEEDS__URLS=f"{here}/rss, {here}/atom")[1])
        self.assertIn("EZHARNESS_PLUGIN_FEEDS__URLS=", read({})[1])
        for bad in ("/bad", "/gone", "/away", "/bomb"):
            code, out = read({"urls": [here + bad]})
            self.assertTrue(code == 1 and "couldn't be read" in out and "root:" not in out and len(out) < 500, out)
        for url in ("file:///etc/passwd", "ftp://x/"):
            self.assertIn("must start with https://", read({"urls": [url]})[1])
        self.assertEqual(read({"urls": [f"{here}/rss"], "count": "many"}), (1, "`count` must be a number\n"))
        # Nothing on this computer or its network, unless the user says so.
        for url in (here, "http://localhost:1", "http://[::1]:1", "http://[::ffff:127.0.0.1]:1", "http://192.168.1.1", "http://169.254.169.254/x", "http://0.0.0.0:1"):
            code, out = read({"urls": [url]}, EZHARNESS_PLUGIN_FEEDS__LOCAL="")
            self.assertTrue(code == 1 and "is on your own network" in out, out)
            self.assertEqual(self.service.asked, [])

    def test_weather(self):
        hours = [f"2026-01-0{d}T{h:02}:00" for d in (1, 2) for h in range(24)]
        towns = [{"name": "Springfield", "admin1": "Ohio", "country": "United States", "country_code": "US", "latitude": 1, "longitude": 2},
                 {"name": "Springfield", "admin1": "Illinois", "country": "United States", "country_code": "US", "latitude": 3, "longitude": 4}]
        forecast = {
            "timezone": "America/Chicago",
            "current": {"time": "2026-01-01T22:45", "temperature_2m": -0.4, "apparent_temperature": None, "relative_humidity_2m": 80, "weather_code": 3, "wind_speed_10m": 5},
            "hourly": {"time": hours, "temperature_2m": list(range(48)), "precipitation_probability": [0] * 24 + [70] + [0] * 23, "weather_code": [1] * 48},
            "daily": {"time": ["2026-01-01", "2026-01-02"], "weather_code": [95, 0], "temperature_2m_max": [9, 9], "temperature_2m_min": [1, 1],
                      "precipitation_sum": [1.25, 0], "precipitation_probability_max": [None, 0], "wind_speed_10m_max": [12, 1]},
        }
        pages = {"/v1/search": (200, "", json.dumps({"results": towns})), "/v1/forecast": (200, "", json.dumps(forecast))}
        ask = lambda args, pages=pages, **env: self.run_plain("weather/weather.py", args, pages=pages, EZHARNESS_PLUGIN_WEATHER__URL=f"http://127.0.0.1:{self.service.server_port}", **env)
        code, out = ask({"place": "springfield, illinois", "days": 1})
        self.assertEqual(code, 0, out)
        self.assertIn("latitude=3&longitude=4", self.service.asked[1])
        for says in ("Springfield, Illinois, United States (America/Chicago)\nNow, 2026-01-01 22:45: cloudy, 0°C, feels like ?, humidity 80%, wind 5 km/h\n",
                     "  2026-01-01 22:00: mostly clear, 22°C, 70% chance\n", "  2026-01-01: thunderstorms, 1 to 9°C, rain or snow 1.2 mm (? chance), wind up to 12 km/h\n"):
            self.assertIn(says, out)
        self.assertNotIn("2026-01-02:", out)
        self.assertEqual(ask({}, EZHARNESS_PLUGIN_WEATHER__PLACE="Springfield, US")[0], 0)
        for args, pages_now, says in [
            ({}, pages, "EZHARNESS_PLUGIN_WEATHER__PLACE="), ({"place": ","}, {"/v1/search": (200, "", "{}")}, "doesn't know"),
            ({"place": "Springfield, Mars"}, pages, "It knows: Springfield, Ohio, United States; Springfield, Illinois"),
            ({"place": "x", "days": "many"}, pages, "must be a number"), ({"place": "x"}, {}, "error 404"),
            ({"place": "x"}, {**pages, "/v1/forecast": (200, "", "{}")}, "makes no sense"), ({"place": "x"}, {"/v1/search": (200, "", "?")}, "can't be reached"),
            ({"place": "x"}, {"/v1/search": (429, "", "")}, "too many requests"),
        ]:
            code, out = ask(args, pages_now)
            self.assertTrue(code == 1 and says in out, out)

    def test_documents(self):
        dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, dir)
        read = lambda file, **args: self.run_plain("documents/read.py", {"path": file, **args}, cwd=dir)
        shutil.copy(HERE.parent / "tests/note.docx", dir / "inbox")  # whatever it's called
        self.assertEqual(read("inbox"), (0, "Word document\n\n# Plan\n\nCafé for 4\n- tea\nA | B\n"))

        rel = lambda **to: '<Relationships xmlns="r">' + "".join(f'<Relationship Id="{k}" Type="x/{kind}" Target="{t}"/>' for k, (kind, t) in to.items()) + "</Relationships>"
        S = 'xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://r"'
        office(dir / "a.xlsx", {
            "xl/workbook.xml": f'<workbook {S}><sheets><sheet name="Costs" r:id="a"/><sheet name="Other" r:id="b"/></sheets></workbook>',
            "xl/_rels/workbook.xml.rels": rel(a=("worksheet", "/xl/worksheets/sheet9.xml"), b=("worksheet", "worksheets/sheet2.xml")),
            "xl/sharedStrings.xml": f"<sst {S}><si><t>Item</t></si><si><r><t>Tea, </t></r><r><t>green</t></r><rPh><t>no</t></rPh></si></sst>",
            "xl/styles.xml": f'<styleSheet {S}><numFmts><numFmt numFmtId="170" formatCode="[Red]0.00&quot;days&quot;"/><numFmt numFmtId="171" formatCode="dd/mm/yyyy"/></numFmts>'
                             f'<cellXfs><xf numFmtId="0"/><xf numFmtId="14"/><xf numFmtId="170"/><xf numFmtId="171"/><xf numFmtId="22"/></cellXfs></styleSheet>',
            "xl/worksheets/sheet9.xml": f'<worksheet {S}><sheetData><row><c r="A1" t="s"><v>0</v></c><c r="C1" t="inlineStr"><is><t>When</t></is></c></row><row/>'
                                        f'<row><c r="A3" t="s"><v>1</v></c><c r="B3" s="2"><v>2.5</v></c><c r="C3" s="1"><v>45292</v></c><c r="D3" s="3"><v>45293</v></c><c r="E3" s="4"><v>45292.75</v></c><c r="F3" t="b"><v>1</v></c></row></sheetData></worksheet>',
            "xl/worksheets/sheet2.xml": f'<worksheet {S}><sheetData><row><c><v>7</v></c><c><f>A1*2</f></c></row></sheetData></worksheet>',
        })
        costs = '\n--- sheet Costs ---\nItem,,When\n"Tea, green",2.5,2024-01-01,2024-01-02,2024-01-01 18:00,TRUE\n'
        self.assertEqual(read("a.xlsx"), (0, f"Excel workbook. Sheets: Costs, Other\n{costs}\n--- sheet Other ---\n7,=A1*2\n\n"))
        self.assertEqual(read("a.xlsx", sheet="Costs"), (0, f"Excel workbook. Sheets: Costs, Other\n{costs}\n"))
        self.assertEqual(read("a.xlsx", sheet="Nope"), (1, "It has no sheet called 'Nope'. Its sheets: Costs, Other\n"))

        slide = lambda *lines: '<p:sld xmlns:p="p" xmlns:a="a">' + "".join(f"<a:p><a:r><a:t>{t}</a:t></a:r></a:p>" for t in lines) + "</p:sld>"
        office(dir / "a.pptx", {
            "ppt/presentation.xml": '<p:presentation xmlns:p="p" xmlns:r="r"><p:sldIdLst><p:sldId id="1" r:id="two"/><p:sldId id="2" r:id="one"/></p:sldIdLst></p:presentation>',
            "ppt/_rels/presentation.xml.rels": rel(one=("slide", "slides/slide1.xml"), two=("slide", "slides/slide2.xml")),
            "ppt/slides/slide1.xml": slide("Last"), "ppt/slides/slide2.xml": slide("First", "words"),
            "ppt/slides/_rels/slide2.xml.rels": rel(n=("notesSlide", "../notesSlides/n.xml")), "ppt/notesSlides/n.xml": slide("Say hi", "1"),
        })
        self.assertEqual(read("a.pptx"), (0, "PowerPoint, 2 slides\n\n--- slide 1 ---\nFirst\nwords\nNotes:\nSay hi\n\n--- slide 2 ---\nLast\n"))

        (dir / "old.doc").write_bytes(b"\xd0\xcf\x11\xe0" + b"x" * 2000)
        (dir / "text.txt").write_text("hello")
        (dir / "cut.xlsx").write_bytes((dir / "a.xlsx").read_bytes()[:900])
        office(dir / "bad.docx", {"word/document.xml": "<oops"})
        office(dir / "other.zip", {"a": "b"})
        for file, says in {"old.doc": "an old Office file", "text.txt": "isn't a PDF", "cut.xlsx": "isn't a PDF", "bad.docx": "damaged", "other.zip": "isn't a PDF", "gone.pdf": "No such file", ".": "Is a directory"}.items():
            code, out = read(file)
            self.assertTrue(code == 1 and says in out, out)

        if not shutil.which("gs"):
            self.skipTest("no Ghostscript, so no PDFs")
        page = lambda t: f"/Helvetica findfont 20 scalefont setfont 72 700 moveto ({t}) show showpage\n"
        (dir / "a.ps").write_text("%!PS\n" + page("The first page of the letter is here") + page("The second page of the letter is here"))
        gs = lambda out, *args: subprocess.run(["gs", "-q", "-dNOPAUSE", "-dBATCH", *args, f"-sOutputFile={dir / out}", dir / "a.ps"], check=True, capture_output=True)
        gs("a.pdf", "-sDEVICE=pdfwrite")
        code, out = read("a.pdf")
        self.assertEqual((code, " ".join(out.split())), (0, "PDF, 2 pages --- page 1 --- The first page of the letter is here --- page 2 --- The second page of the letter is here"))
        code, out = read("a.pdf", pages="2-9")
        self.assertEqual((code, " ".join(out.split())), (0, "PDF, 2 pages --- page 2 --- The second page of the letter is here"))
        self.assertEqual(read("a.pdf", pages="3"), (1, "It has pages 1 to 2.\n"))
        self.assertEqual(read("a.pdf", pages="all"), (1, "`pages` must be like 3 or 2-5\n"))
        gs("locked.pdf", "-sDEVICE=pdfwrite", "-sOwnerPassword=a", "-sUserPassword=b", "-dEncryptionR=3", "-dKeyLength=128")
        (dir / "bad.pdf").write_bytes(b"%PDF-1.4 and then nothing")
        for file in ("locked.pdf", "bad.pdf"):
            code, out = read(file)
            self.assertTrue(code == 1 and "can't be opened" in out, out)
        if shutil.which("tesseract"):
            gs("scan.pdf", "-sDEVICE=pdfimage8", "-r150")
            code, out = read("scan.pdf", pages="2")
            self.assertTrue(code == 0 and "read from a picture" in out and "The second page of the letter is here" in out, out)


class Fake(BaseHTTPRequestHandler):
    """A service that keeps what it's given: `server.route` answers each request."""
    def answer(self, method):
        url = urllib.parse.urlsplit(self.path)
        length = int(self.headers.get("Content-Length") or 0)
        body = json.loads(self.rfile.read(length)) if length else None
        query = dict(urllib.parse.parse_qsl(url.query))
        self.server.log.append((method, url.path, query, body))
        status, answer = self.server.route(method, url.path, query, self.headers.get("Authorization"), body)
        data = json.dumps(answer).encode()
        self.send_response(status)
        if status == 307:
            self.send_header("Location", "http://127.0.0.1:9/elsewhere")
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        self.answer("GET")

    def do_POST(self):
        self.answer("POST")

    def do_DELETE(self):
        self.answer("DELETE")

    def log_message(self, *_):
        pass


def words(text):
    return set(re.findall(r"[a-z0-9]+", text.lower()))


class Mem0:
    """Mem0's API as docs.mem0.ai describes it: one memory for each thing the user says."""
    def __init__(self):
        self.memories, self.made, self.fail = [], 0, None

    def __call__(self, method, path, query, auth, body):
        if self.fail:
            return self.fail, {"error": "pretend"}
        if auth != "Token k-123":
            return 401, {"detail": "Invalid API key"}
        if (method, path) == ("POST", "/v3/memories/add/"):
            for m in body["messages"]:
                if m["role"] == "user":
                    self.made += 1
                    self.memories.append({"id": f"m{self.made}", "memory": "User says: " + m["content"], "user_id": body["user_id"],
                                          "metadata": body.get("metadata"), "created_at": body.get("timestamp")})
            return 200, {"event_id": "evt-1", "status": "PENDING"}
        if (method, path) == ("POST", "/v3/memories/search/"):
            if "user_id" in body:
                return 400, {"error": "user_id belongs in filters"}
            asked = words(body["query"])
            found = [m for m in self.memories if m["user_id"] == body["filters"]["user_id"] and asked & words(m["memory"])]
            return 200, {"results": sorted(found, key=lambda m: -len(asked & words(m["memory"])))[:body["top_k"]]}
        if (method, path) == ("POST", "/v3/memories/"):
            mine = [m for m in self.memories if m["user_id"] == body["filters"]["user_id"]]
            page, size = int(query["page"]), int(query["page_size"])
            more = page * size < len(mine)
            return 200, {"count": len(mine), "next": "https://next" if more else None, "previous": None, "results": mine[(page - 1) * size:page * size]}
        if (method, path) == ("DELETE", "/v1/batch/"):
            gone = {m["memory_id"] for m in body["memories"]}
            self.memories = [m for m in self.memories if m["id"] not in gone]
            return 200, {"message": f"Successfully deleted {len(gone)} memories"}
        if (method, path) == ("DELETE", "/v1/memories/"):
            self.memories = [m for m in self.memories if m["user_id"] != query["user_id"]]
            return 200, {"message": "Delete in progress. This may take some time.", "event_id": "evt-2"}
        return 404, {"error": "no such endpoint"}


class Hindsight:
    """Hindsight's API (1.3.2) as hindsight.ai/oss describes it: a fact for each line it's given."""
    def __init__(self, key=None):
        self.banks, self.made, self.key = {}, 0, key

    def __call__(self, method, path, query, auth, body):
        if self.key and auth != f"Bearer {self.key}":
            return 401, {"detail": "Unauthorized"}
        found = re.fullmatch(r"/v1/default/banks/([^/]+)(/.*)?", path)
        if not found:
            return 404, {"detail": "Not Found"}
        bank, rest = urllib.parse.unquote(found[1]), found[2] or ""
        if (method, rest) == ("POST", "/memories"):
            units = self.banks.setdefault(bank, [])
            for item in body["items"]:
                units[:] = [u for u in units if u["document_id"] != item["document_id"]]
                for line in item["content"].splitlines():
                    role, _, text = line.partition(": ")
                    self.made += 1
                    units.append({"id": f"u{self.made}", "text": text, "type": "world" if role == "user" else "experience",
                                  "metadata": item.get("metadata"), "document_id": item["document_id"], "mentioned_at": item.get("timestamp")})
            units.append({"id": "o1", "text": "An observation about the dog and everything", "type": "observation", "metadata": None, "document_id": None})
            return 200, {"success": True, "bank_id": bank, "items_count": len(body["items"]), "async": body.get("async", False), "operation_id": "op-1"}
        units = self.banks.get(bank)
        if units is None:
            return 404, {"detail": f"Bank {bank} not found"}
        offset, limit = int(query.get("offset", 0)), int(query.get("limit", 100))
        if (method, rest) == ("POST", "/memories/recall"):
            asked, kinds = words(body["query"]), body.get("types") or ["world", "experience", "observation"]
            return 200, {"results": [{k: u[k] for k in ("id", "text", "type", "metadata", "document_id")} for u in units if u["type"] in kinds and asked & words(u["text"])]}
        if (method, rest) == ("GET", "/documents"):
            names = sorted({u["document_id"] for u in units if u["document_id"]})
            return 200, {"items": [{"id": n} for n in names[offset:offset + limit]], "total": len(names), "limit": limit, "offset": offset}
        if method == "DELETE" and rest.startswith("/documents/"):
            name = urllib.parse.unquote(rest[len("/documents/"):])
            gone = [u for u in units if u["document_id"] == name]
            if not gone:
                return 404, {"detail": "Document not found"}
            units[:] = [u for u in units if u["document_id"] != name]
            return 200, {"success": True, "message": "Deleted", "document_id": name, "memory_units_deleted": len(gone)}
        if (method, rest) == ("DELETE", ""):
            del self.banks[bank]
            return 200, {"success": True, "message": "Deleted", "deleted_count": len(units)}
        if (method, rest) == ("GET", "/memories/list"):
            items = [{"id": u["id"], "text": u["text"], "fact_type": u["type"], "metadata": u["metadata"], "document_id": u["document_id"]} for u in units]
            return 200, {"items": items[offset:offset + limit], "total": len(items), "limit": limit, "offset": offset}
        return 404, {"detail": "Not Found"}


TURNS = [
    {"id": "1:1", "project": "home", "messages": [
        {"reference": "1#1", "role": "user", "text": "My dog is called Rex.", "at": "2026-12-01T10:00:00Z"},
        {"reference": "1#3", "role": "assistant", "text": "Rex, noted.", "at": "2026-12-01T10:00:05Z"}]},
    {"id": "1:2", "project": None, "messages": [
        {"reference": "1#4", "role": "user", "text": "My cat is called Tom.", "at": None}]},
]


class Memories(unittest.TestCase):
    def start(self, route):
        self.service = HTTPServer(("127.0.0.1", 0), Fake)
        self.service.route, self.service.log = route, []
        Thread(target=self.service.serve_forever, daemon=True).start()
        self.addCleanup(self.service.server_close)
        self.addCleanup(self.service.shutdown)
        self.data = tempfile.mkdtemp(prefix="ezh-memory-plugin-")
        self.addCleanup(shutil.rmtree, self.data)

    def ask(self, plugin, request, key="k-123", url=None):
        name = f"EZHARNESS_PLUGIN_{plugin.upper()}__"
        env = {"PATH": os.environ["PATH"], "LANG": "C.UTF-8", name + "DATA": self.data,
               name + "URL": url or f"http://127.0.0.1:{self.service.server_port}/"}
        if key:
            env[name + "API_KEY"] = key
        done = subprocess.run([sys.executable, "-B", HERE / plugin / "memory.py"], input=json.dumps(dict(request, version=request.get("version", 1))),
                              env=env, capture_output=True, text=True, timeout=30)
        self.assertNotIn("k-123", done.stdout + done.stderr)
        return done.returncode, json.loads(done.stdout) if done.stdout.strip() else None, done.stderr.strip()

    def sent(self, method, path):
        return [entry for entry in self.service.log if entry[:2] == (method, path)]

    def test_mem0(self):
        mem0 = Mem0()
        self.start(mem0)
        self.assertEqual(self.ask("mem0", {"op": "retain", "turns": TURNS}), (0, None, ""))
        added = self.sent("POST", "/v3/memories/add/")
        self.assertEqual([a[3]["metadata"] for a in added], [{"ezharness_references": "1#1,1#3", "ezharness_project": "home"}, {"ezharness_references": "1#4"}])
        self.assertEqual(added[0][3]["messages"], [{"role": "user", "content": "My dog is called Rex."}, {"role": "assistant", "content": "Rex, noted."}])
        self.assertEqual((added[0][3]["user_id"], added[0][3]["timestamp"], "timestamp" in added[1][3]), ("ezharness", 1796119200, False))
        # Given again, after ezharness stopped before it heard back: kept once.
        self.ask("mem0", {"op": "retain", "turns": TURNS})
        self.assertEqual(len(self.sent("POST", "/v3/memories/add/")), 2)

        code, found, _ = self.ask("mem0", {"op": "recall", "query": "What is my dog called?", "limit": 8, "project": None, "today": "2026-12-13", "before": None})
        self.assertEqual((code, found["memories"][0]), (0, {"text": "User says: My dog is called Rex.", "references": ["1#1", "1#3"]}))
        self.assertEqual(self.sent("POST", "/v3/memories/search/")[0][3], {"query": "What is my dog called?", "filters": {"user_id": "ezharness"}, "top_k": 16})

        # Forgetting a message forgets what rests on it, also what Mem0 only learns later.
        self.assertEqual(self.ask("mem0", {"op": "forget", "references": ["1#3"]})[0], 0)
        self.assertEqual([m["memory"] for m in mem0.memories], ["User says: My cat is called Tom."])
        mem0.memories.append({"id": "late", "memory": "User has a dog, Rex", "user_id": "ezharness", "metadata": {"ezharness_references": "1#1,1#3"}})
        self.assertEqual(self.ask("mem0", {"op": "recall", "query": "dog", "limit": 8})[1], {"memories": []})
        self.assertNotIn("late", [m["id"] for m in mem0.memories])
        mem0.memories.append({"id": "other", "memory": "Added elsewhere, about the cat", "user_id": "ezharness", "metadata": None})
        self.assertEqual(self.ask("mem0", {"op": "export"})[1], {"memories": [{"text": "User says: My cat is called Tom.", "references": ["1#4"]}]})

        # Everything: and then it's given all of it again.
        self.assertEqual(self.ask("mem0", {"op": "forget", "all": True})[0], 0)
        self.assertEqual((self.sent("DELETE", "/v1/memories/")[0][2], mem0.memories), ({"user_id": "ezharness"}, []))
        self.ask("mem0", {"op": "retain", "turns": TURNS})
        self.assertEqual(len(mem0.memories), 2)

        # What goes wrong, it says.
        self.assertEqual(self.ask("mem0", {"op": "export"}, key=None)[:2], (1, None))
        self.assertIn("put EZHARNESS_PLUGIN_MEM0__API_KEY", self.ask("mem0", {"op": "export"}, key=None)[2])
        self.assertIn("refused the key", self.ask("mem0", {"op": "export"}, key="wrong")[2])
        for status, says in ((429, "too many requests"), (307, "error 307"), (500, "error 500")):
            mem0.fail = status
            code, _, why = self.ask("mem0", {"op": "recall", "query": "dog", "limit": 8})
            self.assertTrue(code == 1 and says in why, why)
        mem0.fail = None
        self.assertIn("doesn't know 'remember'", self.ask("mem0", {"op": "remember"})[2])
        self.assertIn("doesn't know version 2", self.ask("mem0", {"op": "export", "version": 2})[2])

    def test_hindsight(self):
        hindsight = Hindsight()
        self.start(hindsight)
        # Nothing yet: its bank isn't there.
        self.assertEqual(self.ask("hindsight", {"op": "recall", "query": "dog", "limit": 8, "today": "2026-12-13", "before": None}, key=None), (0, {"memories": []}, ""))
        self.assertEqual(self.ask("hindsight", {"op": "retain", "turns": TURNS}, key=None), (0, None, ""))
        given = self.sent("POST", "/v1/default/banks/ezharness/memories")[0][3]
        self.assertTrue(given["async"])
        self.assertEqual([(i["document_id"], i["metadata"], i.get("timestamp")) for i in given["items"]],
                         [("ezharness-1-1_1-3", {"ezharness_references": "1#1,1#3", "ezharness_project": "home"}, "2026-12-01T10:00:00Z"),
                          ("ezharness-1-4", {"ezharness_references": "1#4"}, None)])
        self.assertEqual(given["items"][0]["content"], "user: My dog is called Rex.\nassistant: Rex, noted.")
        # Given again, it replaces itself.
        self.ask("hindsight", {"op": "retain", "turns": TURNS}, key=None)
        self.assertEqual(len([u for u in hindsight.banks["ezharness"] if u["document_id"]]), 3)

        code, found, _ = self.ask("hindsight", {"op": "recall", "query": "What is my dog called?", "limit": 8, "today": "2026-12-13", "before": None}, key=None)
        self.assertEqual((code, found["memories"][0]), (0, {"text": "My dog is called Rex.", "references": ["1#1", "1#3"]}))
        self.assertNotIn("An observation", json.dumps(found))
        asked = self.sent("POST", "/v1/default/banks/ezharness/memories/recall")[-1][3]
        self.assertEqual((asked["types"], asked["query_timestamp"]), (["world", "experience"], "2026-12-13T23:59:59Z"))
        self.ask("hindsight", {"op": "recall", "query": "dog", "limit": 8, "today": "2026-12-13", "before": "2026-12-05T15:59:59Z"}, key=None)
        self.assertEqual(self.sent("POST", "/v1/default/banks/ezharness/memories/recall")[-1][3]["query_timestamp"], "2026-12-05T15:59:59Z")

        # Forgetting a message deletes its turn's document, and what was learned from it.
        self.assertEqual(self.ask("hindsight", {"op": "forget", "references": ["1#3"]}, key=None)[0], 0)
        self.assertEqual(sorted({u["document_id"] for u in hindsight.banks["ezharness"]} - {None}), ["ezharness-1-4"])
        hindsight.banks["ezharness"].append({"id": "late", "text": "The dog is Rex", "type": "world", "metadata": {}, "document_id": "ezharness-1-1_1-3"})
        self.assertEqual(self.ask("hindsight", {"op": "recall", "query": "dog", "limit": 8}, key=None)[1], {"memories": []})
        self.assertNotIn("late", [u["id"] for u in hindsight.banks["ezharness"]])
        _, all_of_it, _ = self.ask("hindsight", {"op": "export"}, key=None)
        self.assertIn({"text": "My cat is called Tom.", "references": ["1#4"]}, all_of_it["memories"])
        self.assertIn({"text": "An observation about the dog and everything", "references": []}, all_of_it["memories"])

        # Everything: the bank goes.
        self.assertEqual(self.ask("hindsight", {"op": "forget", "all": True}, key=None)[0], 0)
        self.assertEqual((hindsight.banks, self.ask("hindsight", {"op": "export"}, key=None)[1]), ({}, {"memories": []}))

        # With a key, and without the server.
        hindsight.key = "k-123"
        self.assertIn("refused the key", self.ask("hindsight", {"op": "retain", "turns": TURNS}, key="wrong")[2])
        self.assertEqual(self.ask("hindsight", {"op": "retain", "turns": TURNS})[0], 0)
        self.assertIn("can't be reached", self.ask("hindsight", {"op": "export"}, url="http://127.0.0.1:9/")[2])


class Pocket:
    """A pretend phone. It talks to the plugin as the Android app does."""

    def __init__(self, port):
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.check_hostname, context.verify_mode = False, ssl.CERT_NONE
        self.sock = context.wrap_socket(socket.create_connection(("127.0.0.1", port), 10))
        self.finger = hashlib.sha256(self.sock.getpeercert(True)).hexdigest()
        self.file = self.sock.makefile("rwb")

    def say(self, **msg):
        self.file.write(json.dumps(msg).encode() + b"\n")
        self.file.flush()

    def hear(self):
        return json.loads(self.file.readline() or "null")

    def pair(self, proof, code, finger=None):
        nonce = "cd" * 16
        self.say(pair="Pixel", nonce=nonce, proof=proof(code, "phone", finger or self.finger, nonce))
        answer = self.hear()
        if answer["ok"]:
            assert answer["proof"] == proof(code, "computer", self.finger, nonce)
        return answer

    def obey(self, times=1):
        for _ in range(times):
            ask = self.hear()
            if ask is None:
                return self.sock.close()
            picture = {"picture": "/9j/2Q=="} if ask["op"] == "look" else {}
            self.say(id=ask["id"], ok=True, text=f"did {ask['op']} {json.dumps(ask['args'])}{' freely' if ask['full'] else ''}", **picture)


class PhonePlugin(unittest.TestCase):
    def setUp(self):
        # The pretend phones hang up when they're forgotten, which is fine here.
        warnings.simplefilter("ignore", ResourceWarning)
        self.home = tempfile.TemporaryDirectory()
        self.addCleanup(self.home.cleanup)
        spec = importlib.util.spec_from_file_location("phone", HERE / "phone" / "phone.py")
        self.phone = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.phone)
        with socket.create_server(("127.0.0.1", 0)) as s:
            self.port = s.getsockname()[1]
        self.phone.DATA, self.phone.PORT, self.phone.ARRIVE = Path(self.home.name), self.port, 1

    def code(self, code="ABCDEFGHJKMN", left=60):
        self.phone.store("pairing.json", {"code": code, "until": time.time() + left})
        return code

    def server(self):
        """The plugin as ezharness runs it, in a process of its own."""
        run = f"import importlib.util as u,pathlib;s=u.spec_from_file_location('phone',{str(HERE / 'phone' / 'phone.py')!r});m=u.module_from_spec(s);s.loader.exec_module(m);m.DATA=pathlib.Path({self.home.name!r});m.PORT={self.port};m.ARRIVE=8;m.mcp()"
        p = subprocess.Popen([sys.executable, "-B", "-c", run], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.addCleanup(lambda: (p.kill(), p.wait(), p.stdin.close(), p.stdout.close()))
        return p

    def call(self, p, method, **params):
        p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n")
        p.stdin.flush()
        return json.loads(p.stdout.readline())["result"]

    def wait_port(self):
        for _ in range(100):
            try:
                return Pocket(self.port)
            except OSError:
                time.sleep(0.05)
        self.fail("it doesn't listen")

    def test_pairing(self):
        phone = self.phone
        hub = phone.become_hub()
        self.assertIsNone(phone.become_hub(), "only one at a time")
        # The same numbers as in the app's GuardTest.
        self.assertEqual(phone.proof("ABCDEFGHJKMN", "phone", "ab" * 32, "cd" * 16), "564d7f88d822952862e202834b116b799d5e8726579af1b8136044b3dd171255")

        self.assertIn("isn't pairing", Pocket(self.port).pair(phone.proof, "ABCDEFGHJKMN")["text"])
        self.code(left=-1)
        self.assertIn("isn't pairing", Pocket(self.port).pair(phone.proof, "ABCDEFGHJKMN")["text"])
        code = self.code()
        # Anyone on the network can send anything. The connection just ends.
        for odd in ({"pair": ["x"], "nonce": 5, "proof": "é"}, {"token": {"a": 1}}, {"pair": None}):
            rude = Pocket(self.port)
            rude.say(**odd)
            self.assertFalse(rude.hear()["ok"])
            self.assertIsNone(rude.hear())
        code = self.code()
        # The right code, but the phone saw the certificate of someone in between.
        self.assertIn("isn't right", Pocket(self.port).pair(phone.proof, code, finger="0" * 64)["text"])
        got = Pocket(self.port).pair(phone.proof, code)
        self.assertTrue(got["ok"])
        self.assertNotIn(got["token"], (phone.DATA / "phones.json").read_text())
        self.assertEqual({(phone.DATA / f).stat().st_mode & 0o777 for f in ("key.pem", "phones.json", "hub.sock")}, {0o600})
        self.assertIn("isn't pairing", Pocket(self.port).pair(phone.proof, code)["text"], "a code works once")

        code = self.code()
        for i in range(phone.TRIES):
            said = Pocket(self.port).pair(phone.proof, "WRONGWRONGWR")["text"]
        self.assertIn("Too many", said)
        self.assertFalse(Pocket(self.port).pair(phone.proof, code)["ok"], "the right code comes too late")

        with self.assertRaisesRegex(phone.Trouble, "isn't connected"):
            hub.ask("screen", {})
        stranger = Pocket(self.port)
        stranger.say(token="0" * 64)
        self.assertTrue(stranger.hear()["forgotten"])

        pocket = Pocket(self.port)
        pocket.say(token=got["token"])
        self.assertTrue(pocket.hear()["ok"])
        pocket.say(ping=1)
        self.assertEqual(pocket.hear(), {"pong": 1})
        Thread(target=pocket.obey, daemon=True).start()
        ok, text, _ = hub.ask("tap", {"element": 3, "phone": "pixel"})
        self.assertTrue(ok and text.startswith('did tap {"element": 3}') and phone.NOTE in text, text)
        with self.assertRaisesRegex(phone.Trouble, "no phone called"):
            hub.ask("tap", {"phone": "Other"})

        # It goes away in the middle of something.
        def leave():
            pocket.hear()
            pocket.sock.shutdown(socket.SHUT_RDWR)
        Thread(target=leave, daemon=True).start()
        with self.assertRaisesRegex(phone.Trouble, "may or may not have happened"):
            hub.ask("tap", {"element": 1})

    def test_two_ezharnesses_share_the_phone(self):
        first = self.server()
        self.wait_port()
        code = self.code()
        token = Pocket(self.port).pair(self.phone.proof, code)["token"]

        def join():
            pocket = self.wait_port()
            pocket.say(token=token)
            self.assertTrue(pocket.hear()["ok"])
            Thread(target=pocket.obey, args=(9,), daemon=True).start()

        join()
        second = self.server()
        for p in (first, second):
            self.assertEqual(self.call(p, "initialize", protocolVersion="2025-11-25")["protocolVersion"], "2025-11-25")
            self.assertEqual(len(self.call(p, "tools/list")["tools"]), 11)
            answer = self.call(p, "tools/call", name="press", arguments={"button": "home"})
            self.assertFalse(answer["isError"], answer)
            self.assertIn("did press", answer["content"][0]["text"])
            self.assertNotIn("freely", answer["content"][0]["text"])
            # Pictures get through, also by way of the other one.
            look = self.call(p, "tools/call", name="look", arguments={})["content"]
            self.assertEqual(look[1], {"type": "image", "data": "/9j/2Q==", "mimeType": "image/jpeg"})
            # Only ezharness says that full access is on. The agent can't.
            for extra, freely in (({"_meta": {"ezharness/full-access": True}}, True), ({"_meta": {"ezharness/full-access": "yes"}}, False), ({}, False)):
                said = self.call(p, "tools/call", name="press", arguments={"button": "home", "full": True}, **extra)["content"][0]["text"]
                self.assertEqual("freely" in said, freely, said)
        # The first one ends. The other takes over, and the phone comes back to it.
        first.stdin.close()
        self.assertEqual(first.wait(5), 0)
        taken = {}
        asking = Thread(target=lambda: taken.update(self.call(second, "tools/call", name="screen", arguments={})))
        asking.start()
        time.sleep(0.5)
        join()
        asking.join(15)
        self.assertFalse(taken.get("isError", True), taken)


SHOP = {
    "/": """<title>Shop</title><h1>Fresh fruit</h1><p>Today <b>only</b>: 20% off.</p><a href=/cart>Cart</a> <a href=/news>Shops order more fruit than ever this year</a>
        <a href=/new target=_blank>Offers</a> <a href=/file.zip>Price list</a><form action=/search><input name=q placeholder="Search fruit"></form>
        <select aria-label=Size><option>Small<option>Large</select><label><input type=checkbox id=gift>Gift</label>
        <div style="display:none">not this</div><div style="height:3000px"></div><button onclick="document.title='Low'">Down here</button>""",
    "/cart": """<title>Cart</title><p>2 kg of apples, RM 12</p><textarea aria-label=Note></textarea>
        <button onclick="if(confirm('Really pay?'))document.body.append('PAID '+note())">Pay now</button><button onclick="alert('Hello')">Hi</button>
        <a href=# onclick="document.body.append('GONE')" role=button>Delete</a><input type=password aria-label=PIN>
        <input type=date aria-label=Day><div contenteditable aria-label=Card>old</div><button disabled>Later</button>
        <script>const note=()=>document.querySelector('textarea').value</script>""",
    "/over": """<title>Over</title><button onclick="document.title='Under'">Behind</button><div style="position:fixed;inset:0;background:#fff">Cookies? <button onclick="this.parentElement.remove()">Fine</button></div>""",
    "/draw": """<title>Draw</title><body style="margin:0"><canvas width=1280 height=800></canvas><script>const c=document.querySelector('canvas');let d;
        c.onmousedown=e=>d=[e.x,e.y];c.onmouseup=e=>document.title=d+'-'+[e.x,e.y]</script>""",
    "/frame": """<title>Frame</title><p>Before</p><iframe src=/inner style="margin:40px"></iframe><div id=h></div><iframe src="http://other.example/"></iframe>
        <script>h.attachShadow({mode:'open'}).innerHTML='<button onclick="document.title=\\'Shadow\\'">In the shadow</button>'</script>""",
    "/ads": """<title>Ads</title><p>Open 9 to 5</p><a href=/slow>Tickets</a><img src=/never>""",
    "/login": """<title>Login</title><form action=/in><input name=who aria-label=Name><input name=p1 type=password aria-label="Your word">
        <button type=button onclick="document.querySelector('[name=p1]').type='text'">Eye</button></form><button onclick="document.title=confirm('Sure?')?'YES':'NO'">Ask</button>
        <button onclick="document.cookie='sid=1';document.cookie='old=1;max-age=9999'">Remember</button>""",
    "/inner": """<button onclick="parent.document.title='Inner'">In the frame</button>""",
}


class Shop(http.server.BaseHTTPRequestHandler):
    """The proxy and every site behind it."""

    asked = []

    def do_GET(self):
        path = self.path.removeprefix("http://shop.example")
        type(self).asked.append(self.path)
        if path in ("/never", "/slow"):
            time.sleep(20 if path == "/never" else 6)
        if path == "/never":
            return
        page = SHOP.get(path.split("?")[0], f"<title>{path}</title>You asked for {path}")
        self.send_response(200)
        self.send_header("Content-Type", "application/zip" if path == "/file.zip" else "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(page.encode())

    def do_CONNECT(self):
        type(self).asked.append(self.path)
        self.send_error(403)

    def log_message(self, *_):
        pass


def browser_files():
    """Where `browser.py setup` put the browser, if it did."""
    home = Path(os.environ.get("EZHARNESS_TEST_BROWSER") or Path.home() / ".ezharness") / "plugin-data" / "browser" / "browser"
    return home if (home / "browser" / "chrome-headless-shell").exists() else None


def browser_module():
    spec = importlib.util.spec_from_file_location("browser", HERE / "browser" / "browser.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class BrowserRules(unittest.TestCase):
    def test_what_needs_a_yes(self):
        final = browser_module().is_final
        for label in ("Pay now", "Place order", "SEND", "Delete", "Confirm booking", "Bayar sekarang", "Submit"):
            self.assertTrue(final(label), label)
        for label in ("Payment methods", "Next", "Sender", "Add to cart", "Search", ""):
            self.assertFalse(final(label), label)
        self.assertFalse(final("Shops order more fruit than ever", link=True), "a headline")
        self.assertTrue(final("Cancel subscription", link=True))


class LiveCommand(unittest.TestCase):
    def test_it_leaves_the_plugin_as_it_was(self):
        # ezharness turns a plugin off when its files change.
        with tempfile.TemporaryDirectory() as home:
            plugin = Path(home) / "browser"
            shutil.copytree(HERE / "browser", plugin, ignore=shutil.ignore_patterns("__pycache__"))
            before = sorted(p.name for p in plugin.iterdir())
            env = {k: v for k, v in os.environ.items() if k != "PYTHONDONTWRITEBYTECODE"}
            run = subprocess.Popen([sys.executable, str(plugin / "browser.py"), "live", "--listen", "127.0.0.1:0"], stdout=subprocess.PIPE, text=True, env={**env, "EZHARNESS_HOME": home})
            try:
                self.assertIn("Open this", run.stdout.readline())
            finally:
                run.kill()
                run.communicate()
            self.assertEqual(sorted(p.name for p in plugin.iterdir()), before)


class LivePage(unittest.TestCase):
    """Its web server, with a pretend browser behind it."""

    def setUp(self):
        sys.path.insert(0, str(HERE / "browser"))
        self.addCleanup(sys.path.remove, str(HERE / "browser"))
        import live
        self.module, folder = live, tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.data, self.got = Path(folder.name), []
        (self.data / "live").mkdir()
        door = socket.socket(socket.AF_UNIX)
        door.bind(str(self.data / "live" / "a.sock"))
        door.listen()
        self.addCleanup(door.close)

        def serve():
            while True:
                try:
                    s, _ = door.accept()
                except OSError:
                    return
                Thread(target=answer, args=(s,), daemon=True).start()

        def answer(s):
            with s, s.makefile("rwb") as f:
                line = f.readline()
                if not line:
                    return
                self.got.append(json.loads(line))
                if self.got[-1].get("watch"):
                    f.write(b'{"state": {"open": true, "url": "https://a.example"}}\n{"picture": "' + base64.b64encode(b"JPEG") + b'"}\n')
                    f.flush()
                    return f.readline()
                f.write(b'{"ok": true, "open": true, "used": 1}\n')

        Thread(target=serve, daemon=True).start()

    def start(self, **how):
        server, link = self.module.serve(self.data, ("127.0.0.1", 0), **how)
        Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.port, self.cookie = server.server_address[1], ""
        return link

    def ask(self, method, path, body=None, **headers):
        c = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        self.addCleanup(c.close)
        headers = {"Origin": f"http://127.0.0.1:{self.port}", **({"Cookie": self.cookie} if self.cookie else {}), **headers}
        c.request(method, path, json.dumps(body) if body is not None else None, headers)
        r = c.getresponse()
        return r.status, r.read(), r.headers

    def test_only_with_the_key(self):
        link = self.start()
        key = link.split("#")[1]
        self.assertEqual((self.data / "live-key").stat().st_mode & 0o77, 0)
        page = self.ask("GET", "/")
        self.assertEqual(page[0], 200)
        self.assertNotIn(key.encode(), page[1])
        for part in ("default-src 'none'", "frame-ancestors 'none'", "script-src 'sha256-"):
            self.assertIn(part, page[2]["Content-Security-Policy"])
        for path in ("/state", "/picture"):
            self.assertEqual(self.ask("GET", path)[0], 401)
        self.assertEqual(self.ask("POST", "/do", {"do": "take"})[0], 401)
        self.assertEqual(self.ask("POST", "/enter", {"key": "wrong"})[0], 401)
        self.assertFalse(self.got)
        code, _, headers = self.ask("POST", "/enter", {"key": key})
        self.assertEqual(code, 200)
        for part in ("HttpOnly", "SameSite=Strict"):
            self.assertIn(part, headers["Set-Cookie"])
        self.assertNotIn(key, headers["Set-Cookie"])
        self.cookie = headers["Set-Cookie"].split(";")[0]
        number = -1
        while True:
            _, body, _ = self.ask("GET", f"/state?seen={number}")
            body = json.loads(body)
            if body["state"]:
                break
            number = body["number"]
        self.assertEqual(body["state"]["url"], "https://a.example")
        self.assertEqual(self.ask("GET", "/picture?seen=0")[1], b"JPEG")
        self.assertTrue(json.loads(self.ask("POST", "/do", {"do": "stop"})[1])["ok"])
        self.assertIn({"do": "stop"}, self.got)
        # Other sites can't use the cookie, nor a name of theirs that leads here.
        self.assertEqual(self.ask("POST", "/do", {"do": "take"}, Origin="https://evil.example")[0], 403)
        self.assertEqual(self.ask("POST", "/do", {"do": "take"}, Host="evil.example")[0], 403)
        self.assertEqual(self.ask("GET", "/state", Host="evil.example")[0], 421)
        self.assertNotIn({"do": "take"}, self.got)
        # The link stays the same, until there's a new one.
        self.assertEqual(self.start().split("#")[1], key)
        self.assertNotEqual(self.start(new_key=True).split("#")[1], key)

    def test_behind_https(self):
        link = self.start(public="https://live.example.com")
        self.assertTrue(link.startswith("https://live.example.com/#"))
        me = {"Host": "live.example.com", "Origin": "https://live.example.com"}
        code, _, headers = self.ask("POST", "/enter", {"key": link.split("#")[1]}, **me)
        self.assertEqual(code, 200)
        self.assertIn("; Secure", headers["Set-Cookie"])
        self.assertTrue(headers["Set-Cookie"].startswith("__Host-"))
        self.assertEqual(self.ask("GET", "/")[0], 421, "only by its own name")
        for args in (["--listen", "0.0.0.0:0"], ["--public", "http://live.example.com"], ["--listen", "x"]):
            with self.assertRaises(SystemExit):
                self.module.main(self.data, args)


@unittest.skipUnless(browser_files(), "needs `browser.py setup`")
class BrowserPlugin(unittest.TestCase):
    def setUp(self):
        warnings.simplefilter("ignore", ResourceWarning)
        self.module = browser_module()
        # A folder of its own: the real one may hold someone's logins.
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.data = self.module.DATA = Path(folder.name)
        (self.data / "browser").symlink_to(browser_files() / "browser")
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Shop)
        Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        os.environ["http_proxy"] = f"http://127.0.0.1:{server.server_port}"
        self.browser = self.module.Browser()
        self.addCleanup(self.browser.close)

    def do(self, name, **args):
        self.text, self.picture = self.browser.do(name, args)
        return self.text

    def number(self, what):
        """The element's number in the last answer."""
        found = re.search(rf"\[(\d+)\] [^\n]*{re.escape(what)}", self.text)
        self.assertTrue(found, f"{what!r} isn't in:\n{self.text}")
        return int(found[1])

    def refused(self, why, name, **args):
        with self.assertRaisesRegex(self.module.Trouble, why):
            self.do(name, **args)

    def test_reads_and_clicks(self):
        self.refused("no page is open", "screen")
        text = self.do("open", url="http://shop.example/")
        for part in ("Shop · http://shop.example/", "# Fresh fruit", "Today only: 20% off.", 'link "Cart"', 'field "Search fruit"', 'choice "Size" = "Small" of Small | Large', 'checkbox "Gift", off', "px below", self.module.NOTE):
            self.assertIn(part, text)
        self.assertNotIn("not this", text)
        self.assertEqual(text.count("Gift"), 1, "a label is said once")
        self.assertNotIn("Down here", text, "only what shows")
        self.do("click", element=self.number("Gift"))
        self.assertIn('"Gift", on', self.text)
        self.do("type", element=self.number("Size"), text="large")
        self.assertIn('= "Large"', self.text)
        self.refused("no such choice", "type", element=self.number("Size"), text="huge")
        self.do("scroll", to="bottom")
        self.do("click", element=self.number("Down here"))
        self.assertTrue(self.text.startswith("Clicked “Down here”.") and "Low ·" in self.text, self.text)
        self.assertIn("Nothing moved", self.do("scroll", to="down"))
        self.do("scroll", to="top")
        self.do("type", element=self.number("Search fruit"), text="kiwi & fig", enter=True)
        self.assertIn("You asked for /search?q=kiwi+%26+fig", self.text)
        self.do("press", key="back")
        self.assertIn("Fresh fruit", self.text)
        self.do("click", element=self.number("Price list"))
        self.assertIn("wanted to download", self.text)
        self.do("click", element=self.number("Shops order more"))
        self.assertIn("You asked for /news", self.text)

    def test_what_cant_be_taken_back(self):
        self.do("open", url="http://shop.example/cart")
        self.do("type", element=self.number("Note"), text="ring\nthe bell")
        self.refused("Enter could send", "type", element=1, text="x", enter=True)
        pay = self.number("Pay now")
        self.refused("final_click", "click", element=pay)
        self.refused("may not be possible to undo", "click", element=self.number("Delete"))
        self.refused("you're on shop.example, not evil.example", "final_click", site="evil.example", what="Pay now RM 12", element=pay)
        self.refused("it says “Pay now” there", "final_click", site="shop.example", what="Go to the next step", element=pay)
        self.assertNotIn("PAID", self.do("screen"))
        self.do("final_click", site="shop.example", what="Pay now: RM 12 for apples", element=self.number("Pay now"))
        self.assertIn("PAID ring the bell", self.text)
        self.assertIn("The page said: “Really pay?”. It was answered with OK", self.text)
        self.assertIn("The page said: “Hello”.", self.do("click", element=self.number('"Hi"')))
        self.refused("fill in passwords", "type", element=self.number("PIN"), text="1234")
        self.refused("disabled", "click", element=self.number("Later"))
        self.do("type", element=self.number("Day"), text="2026-12-31")
        self.assertIn('"Day" = "2026-12-31"', self.text)
        self.do("type", element=self.number("Card"), text=" and new", add=True)
        self.assertIn("old and new", self.text)

    def test_sees_and_drags(self):
        self.do("open", url="http://shop.example/draw", picture=True)
        self.assertTrue(base64.b64decode(self.picture).startswith(b"\xff\xd8"))
        self.refused("say in `what`", "click", x=100, y=100)
        self.refused("isn't in the picture", "click", x=5000, y=1, what="a tree")
        self.refused("final_click", "click", x=100, y=100, what="Buy")
        self.do("drag", x=100, y=200, to_x=300, to_y=250, what="the ball")
        self.assertIn("100,200-300,250 ·", self.text)

    def test_covers_frames_and_tabs(self):
        self.do("open", url="http://shop.example/over")
        self.assertRegex(self.text, r"Behind\", covered")
        self.refused("covers element", "click", element=self.number("Behind"))
        self.do("click", element=self.number("Fine"))
        self.do("click", element=self.number("Behind"))
        self.assertIn("Under ·", self.text)
        self.do("open", url="http://shop.example/frame")
        self.assertIn("(a frame from other.example", self.text)
        self.do("click", element=self.number("In the frame"))
        self.assertIn("Inner ·", self.text)
        self.do("click", element=self.number("In the shadow"))
        self.assertIn("Shadow ·", self.text)
        self.do("open", url="http://shop.example/")
        self.do("click", element=self.number("Offers"))
        self.assertIn("tab 2 of 2", self.text)
        self.assertIn("→ 1. Shop", self.do("tabs", to=1))
        self.assertNotIn("2.", self.do("tabs", close=2).split("(")[0])

    def test_waits_for_the_page_not_its_ads(self):
        start = time.monotonic()
        self.assertIn("Open 9 to 5", self.do("open", url="http://shop.example/ads"))
        self.assertLess(time.monotonic() - start, 8)
        # A slow site isn't the same: the old page is still there, but it isn't the answer.
        self.do("click", element=self.number("Tickets"))
        self.assertIn("You asked for /slow", self.text)

    # The user's own hands, on the live page.

    def live(self):
        self.end = self.module.Live(self.browser)
        self.addCleanup(self.end.close)
        self.module.GIVE_BACK = 0.2

    def user(self, *steps, **what):
        """What the live page sends, through the plugin's socket."""
        with socket.socket(socket.AF_UNIX) as s, s.makefile("rwb") as f:
            s.connect(str(self.end.path))
            f.write(json.dumps({"do": "hand", "steps": steps} if steps else what).encode() + b"\n")
            f.flush()
            return json.loads(f.readline())

    def click_as_user(self, name):
        x, y = self.browser.js(f"(()=>{{const b=[...document.querySelectorAll('input,textarea,button')].find(e=>(e.ariaLabel||e.innerText)==={json.dumps(name)}).getBoundingClientRect();return [b.x+5,b.y+5]}})()")
        self.user({"k": "move", "x": x, "y": y})
        return self.user(*({"k": k, "x": x, "y": y, "button": "left", "buttons": 1, "count": 1} for k in ("down", "up")))

    def test_the_user_takes_over_and_signs_in(self):
        self.live()
        self.do("open", url="http://shop.example/login")
        self.assertFalse(self.user({"k": "text", "text": "x"})["ok"], "only after taking over")
        self.assertTrue(self.user(do="take")["ok"])
        for name in ("screen", "look", "tabs", "open"):
            self.refused("the user is using the browser", name, **({"url": "http://shop.example/"} if name == "open" else {}))
        self.click_as_user("Name")
        self.user({"k": "text", "text": "kim"})
        self.assertEqual(self.click_as_user("Your word")["using"], {"kind": "secret"})
        self.user({"k": "text", "text": "Zebra-77"})
        # Shown, it's an ordinary field. For the agent it stays a password.
        self.click_as_user("Eye")
        self.assertEqual(self.browser.js("document.querySelector('[name=p1]').type+document.querySelector('[name=p1]').value"), "textZebra-77")
        self.click_as_user("Ask")
        self.assertEqual(self.browser.state()["dialog"]["text"], "Sure?")
        self.user({"k": "dialog", "yes": True})
        self.user(do="give")
        self.refused("read the page|Read the page", "click", element=1)
        text = self.do("screen")
        self.assertIn('= "kim"', text)
        self.assertIn("YES · ", text)
        self.assertNotIn("Zebra", text + json.dumps(self.browser.state()))
        self.refused("password on the page", "look")
        self.refused("password field", "type", element=self.number("Your word"), text="x")
        self.assertFalse([p for p in self.data.rglob("*") if p.is_file() and not p.is_relative_to(self.data / "browser") and b"Zebra" in p.read_bytes()])

    def test_final_steps_need_the_users_own_yes(self):
        self.live()
        pay = lambda full=False: self.browser.do("final_click", {"site": "shop.example", "what": "Pay now", "element": self.number("Pay now")}, full)[0]
        self.do("open", url="http://shop.example/cart")
        self.assertIn("PAID", pay(), "it isn't signed in anywhere")
        self.do("open", url="http://shop.example/cart")
        self.user(do="take")
        self.click_as_user("Note")
        self.user(do="give")
        self.do("screen")
        with self.assertRaisesRegex(self.module.Trouble, "live page, and they don't have it open"):
            pay(full=True)
        watcher = socket.socket(socket.AF_UNIX)
        self.addCleanup(watcher.close)
        watcher.connect(str(self.end.path))
        watcher.sendall(b'{"watch": true}\n')
        for answer, why in ((False, "said no"), ("stop", "stopped the browser"), (True, None)):
            said = {}

            def ask():
                try:
                    said["text"] = pay(full=True)
                except self.module.Trouble as e:
                    said["no"] = str(e)

            asking = Thread(target=ask)
            asking.start()
            end = time.monotonic() + 10
            while not self.browser.question and time.monotonic() < end:
                time.sleep(0.05)
            q = self.browser.question
            self.assertEqual((q["what"], q["site"]), ("Pay now", "shop.example"))
            self.user(do="yes", id=q["id"] - 1, yes=True)
            time.sleep(0.5)
            self.assertTrue(asking.is_alive(), "that yes was for another question")
            self.user(do="stop") if answer == "stop" else self.user(do="yes", id=q["id"], yes=answer)
            asking.join(10)
            if why:
                self.assertIn(why, said["no"])
                self.user(do="allow")
                self.assertNotIn("PAID", self.do("screen"))
            else:
                self.assertIn("PAID", said["text"])
        # Only both together stop it asking: the user's switch, and full access.
        self.user(do="follow", on=True)
        watcher.close()
        self.do("open", url="http://shop.example/cart")
        with self.assertRaises(self.module.Trouble):
            pay()
        self.assertIn("PAID", pay(full=True))

    def test_stop_holds_and_logins_stay_only_if_asked(self):
        self.live()
        self.do("open", url="http://shop.example/login")
        self.user(do="stop")
        self.refused("the user stopped", "screen")
        again = self.module.Browser()
        self.addCleanup(again.close)
        with self.assertRaisesRegex(self.module.Trouble, "the user stopped"):
            again.do("open", {"url": "http://shop.example/"})
        self.user(do="allow")
        cookies = lambda: "; ".join(sorted(self.browser.js("document.cookie").split("; ")))

        def remember():
            self.do("open", url="http://shop.example/login")
            self.user(do="take")
            self.click_as_user("Remember")
            self.user(do="give")
            self.assertEqual(cookies(), "old=1; sid=1")

        def restart():
            with self.browser.lock:
                self.browser.close()
            self.do("open", url="http://shop.example/login")

        remember()
        restart()
        self.assertEqual(cookies(), "", "off by default")
        self.assertFalse((self.data / "profile").exists())
        remember()
        self.user(do="keep", on=True)
        self.do("open", url="http://shop.example/login")
        self.assertEqual(cookies(), "old=1; sid=1", "it starts again with them")
        restart()
        self.assertEqual(cookies(), "old=1; sid=1")
        self.assertTrue(self.browser.yours, "and still asks before final steps")
        self.assertEqual([(self.data / n).stat().st_mode & 0o77 for n in ("profile", "session.json", "live")], [0, 0, 0])
        self.user(do="forget")
        self.assertFalse((self.data / "profile").exists() or (self.data / "session.json").exists())
        self.do("open", url="http://shop.example/login")
        self.assertEqual(cookies(), "")

    def test_stays_on_the_web(self):
        for url in ("file:///etc/passwd", "chrome://version", "ftp://shop.example/"):
            self.refused("only web addresses", "open", url=url)
        for url in ("javascript:document.title=1", "data:text/html,x"):
            self.refused("", "open", url=url)
        self.refused("can't be reached", "open", url="https://shop.example/")
        # Whatever it opens goes through the proxy, this computer's own addresses too.
        self.do("open", url="http://localhost:8123/x")
        self.assertIn("http://localhost:8123/x", Shop.asked)


unittest.main()
