"""The live page: `browser.py live`. A small web server for the user, outside the sandbox.

It shows what the plugin sends through its socket, and sends back what the user does. It opens nothing
itself, and never writes down what they type.
"""
import argparse
import base64
import hashlib
import hmac
import http.cookies
import http.server
import json
import os
import re
import secrets
import socket
import sys
import threading
import time
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

PORT = 47822
# A page asks for news again and again. When it stops, nobody watches.
AWAY = 40
WAIT = 20
MOST = 1 << 20


def connect(folder, name):
    """Through the folder's number: a socket's own path may be too long for the system."""
    where = os.open(folder, os.O_PATH | os.O_DIRECTORY)
    sock = socket.socket(socket.AF_UNIX)
    try:
        sock.settimeout(60)
        sock.connect(f"/proc/self/fd/{where}/{name}")
        return sock
    except OSError:
        sock.close()
        raise
    finally:
        os.close(where)


class Source:
    """The browser that's in use now, of all the ezharnesses that run."""

    def __init__(self, folder):
        self.folder, self.news = folder, threading.Condition()
        self.name, self.state, self.states, self.picture, self.pictures = None, None, 0, b"", 0
        self.asked = 0
        threading.Thread(target=self.follow, daemon=True).start()

    def ask(self, what, name=None):
        name = name or self.name
        if not name:
            return {"ok": False, "text": "The browser isn't running. Send your agent a message first"}
        try:
            with connect(self.folder, name) as sock, sock.makefile("rwb") as f:
                f.write(json.dumps(what).encode() + b"\n")
                f.flush()
                return json.loads(f.readline())
        except (OSError, ValueError):
            return {"ok": False, "text": "The browser stopped. Try again"}

    def best(self):
        found = []
        for p in self.folder.glob("*.sock"):
            try:
                connect(self.folder, p.name).close()
            except ConnectionRefusedError:
                # Left by one that was cut off.
                p.unlink(missing_ok=True)
                continue
            except OSError:
                continue
            a = self.ask({"do": "hello"}, p.name)
            if a.get("ok"):
                found.append((not a["open"], a["used"], p.name))
        return min(found)[2] if found else None

    def change(self, **what):
        with self.news:
            for k, v in what.items():
                setattr(self, k, v)
            self.states += "state" in what
            self.pictures += "picture" in what
            self.news.notify_all()

    def follow(self):
        while True:
            with self.news:
                self.news.wait_for(lambda: time.monotonic() - self.asked < AWAY)
            name = self.best()
            if not name:
                if self.name or not self.states:
                    self.change(name=None, state=None, picture=b"")
                time.sleep(1.5)
                continue
            self.name = name
            try:
                with connect(self.folder, name) as sock, sock.makefile("rwb") as f:
                    f.write(b'{"watch": true}\n')
                    f.flush()
                    looked = time.monotonic()
                    while time.monotonic() - self.asked < AWAY and (line := f.readline()):
                        said = json.loads(line)
                        if "state" in said:
                            self.change(state=said["state"])
                        if "picture" in said:
                            self.change(picture=base64.b64decode(said["picture"]))
                        # Another one may be in use by now.
                        if not (self.state or {}).get("open") and time.monotonic() - looked > 4:
                            looked = time.monotonic()
                            if self.best() != name:
                                break
            except (OSError, ValueError):
                pass
            self.change(name=None, state=None, picture=b"")

    def wait(self, kind, seen):
        with self.news:
            self.asked = time.monotonic()
            self.news.notify_all()
            self.news.wait_for(lambda: getattr(self, kind) != seen, WAIT)
            self.asked = time.monotonic()
            return getattr(self, kind), self.state, self.picture


class Page(http.server.BaseHTTPRequestHandler):
    protocol_version, server_version, sys_version = "HTTP/1.1", "ezharness", ""
    timeout = 60
    # Set by `serve`.
    source, key, html, policy, hosts, origins, secure = None, "", b"", "", (), (), False

    @property
    def cookie(self):
        return "__Host-ez-live" if self.secure else "ez-live"

    def token(self):
        return hmac.new(self.key.encode(), b"cookie", "sha256").hexdigest()

    def known(self):
        try:
            jar = http.cookies.SimpleCookie(self.headers.get("Cookie", ""))
        except http.cookies.CookieError:
            return False
        return self.cookie in jar and hmac.compare_digest(jar[self.cookie].value.encode(), self.token().encode())

    def reply(self, code, body=b"", kind="application/json", **more):
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
        self.send_response(code)
        for k, v in {"Content-Type": kind, "Content-Length": str(len(body)), "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer",
                     "X-Frame-Options": "DENY", "Content-Security-Policy": self.policy, **more}.items():
            self.send_header(k.replace("_", "-"), v)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        # Another site can point its own name at this computer.
        if self.headers.get("Host", "").lower() not in self.hosts:
            return self.reply(421, b"Open it at the address that `browser.py live` printed.", "text/plain; charset=utf-8")
        u = urlsplit(self.path)
        if u.path == "/":
            return self.reply(200, self.html, "text/html; charset=utf-8")
        if u.path not in ("/state", "/picture"):
            return self.reply(404)
        if not self.known():
            return self.reply(401)
        try:
            seen = int(parse_qs(u.query).get("seen", ["-1"])[0])
        except ValueError:
            seen = -1
        if u.path == "/state":
            number, state, _ = self.source.wait("states", seen)
            return self.reply(200, {"number": number, "state": state})
        number, _, picture = self.source.wait("pictures", seen)
        self.reply(200, picture, "image/jpeg", X_Number=str(number))

    def do_POST(self):
        try:
            size = int(self.headers.get("Content-Length", ""))
        except ValueError:
            size = -1
        if not 0 <= size <= MOST:
            self.close_connection = True
            return self.reply(413)
        body = self.rfile.read(size)
        if self.headers.get("Host", "").lower() not in self.hosts or self.headers.get("Origin", "").lower() not in self.origins:
            return self.reply(403)
        try:
            what = json.loads(body)
            assert isinstance(what, dict)
        except (ValueError, AssertionError):
            return self.reply(400)
        if self.path == "/enter":
            if not hmac.compare_digest(str(what.get("key", "")).strip().encode(), self.key.encode()):
                time.sleep(1)
                return self.reply(401)
            return self.reply(200, {}, Set_Cookie=f"{self.cookie}={self.token()}; Path=/; HttpOnly; SameSite=Strict; Max-Age=7776000" + ("; Secure" if self.secure else ""))
        if not self.known():
            return self.reply(401)
        if self.path == "/do":
            return self.reply(200, self.source.ask(what))
        self.reply(404)

    def log_message(self, *_):
        """Nothing about what they do is written down."""


def serve(data, listen=("127.0.0.1", PORT), public=None, new_key=False):
    file = data / "live-key"
    if new_key or not file.is_file():
        new = data / f".live-key.{secrets.token_hex(4)}"
        with open(os.open(new, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as f:
            f.write(secrets.token_urlsafe(24))
        new.replace(file)
    folder = data / "live"
    folder.mkdir(mode=0o700, exist_ok=True)
    html = (Path(__file__).resolve().parent / "live.html").read_text()

    def own(tag):
        return " ".join(f"'sha256-{base64.b64encode(hashlib.sha256(t.encode()).digest()).decode()}'" for t in re.findall(rf"<{tag}>(.*?)</{tag}>", html, re.S))

    class Here(Page):
        pass

    server = http.server.ThreadingHTTPServer(listen, Here)
    port = server.server_address[1]
    if public:
        hosts, origins = (urlsplit(public).netloc.lower(),), (public.lower(),)
    else:
        hosts = tuple(f"{h}:{port}" for h in ("127.0.0.1", "localhost"))
        origins = tuple(f"http://{h}" for h in hosts)
    Here.source, Here.key, Here.html, Here.hosts, Here.origins, Here.secure = Source(folder), file.read_text().strip(), html.encode(), hosts, origins, bool(public)
    Here.policy = f"default-src 'none'; script-src {own('script')}; style-src {own('style')}; img-src blob:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    return server, f"{public or f'http://127.0.0.1:{port}'}/#{Here.key}"


def main(data, args):
    p = argparse.ArgumentParser(prog="browser.py live", description="A page where you watch your agent's browser, stop it, or take over.")
    p.add_argument("--public", metavar="URL", help="the https:// address at which your reverse proxy shows this page")
    p.add_argument("--listen", metavar="ADDRESS:PORT", default=f"127.0.0.1:{PORT}", help="where to listen (default: only this computer). Another address needs --public")
    p.add_argument("--new-key", action="store_true", help="make a new link. The old one stops working")
    a = p.parse_args(args)
    host, _, port = a.listen.rpartition(":")
    host = host.strip("[]")
    if not host or not port.isdigit():
        sys.exit("browser: --listen needs an address and a port, like 127.0.0.1:47822")
    public = a.public and a.public.rstrip("/")
    if public and (urlsplit(public).scheme != "https" or not urlsplit(public).hostname or urlsplit(public).path):
        sys.exit("browser: --public needs an address like https://browser.example.com")
    # What they type here can be a password.
    if not public and host not in ("127.0.0.1", "localhost"):
        sys.exit("browser: passwords would travel unencrypted. Put an HTTPS proxy in front of it and add --public, or use an SSH tunnel")
    try:
        server, link = serve(data, (host, int(port)), public, a.new_key)
    except OSError as e:
        sys.exit(f"browser: can't listen on {a.listen}: {e.strerror}. If it runs already, use that one")
    print(f"Open this in your own browser. Whoever has the link can use your agent's browser:\n\n    {link}\n\nKeep this running. Ctrl+C ends it.", flush=True)
    server.serve_forever()
