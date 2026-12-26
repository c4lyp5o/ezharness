"""Run installer tests without building or starting the gateway."""

from pathlib import Path
import fcntl
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import importlib.machinery
import importlib.util
import io
import json
import os
import platform
import shutil
import subprocess
import tarfile
import tempfile
from threading import Thread
import unittest


INSTALL = Path(__file__).resolve().parents[1] / "install"
PROGRAMS = ("ezharness", "ezharness-matrix")


class InstallTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="ezh-install-test-")
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)
        self.bin = self.work / "local bin"
        self.home = self.work / "home"
        self.home.mkdir()
        self.store = self.bin / ".ezharness-install"
        self.env = {**os.environ, "HOME": str(self.home)}
        self.first = self.release("first build", "1.0.0", "0.4.0")
        self.second = self.release("second build", "1.1.0", "0.5.0")

    def release(self, folder, core, matrix):
        directory = self.work / folder
        directory.mkdir()
        for name, number in zip(PROGRAMS, (core, matrix)):
            program = directory / name
            program.write_text(f"#!/bin/sh\nprintf '%s\\n' '{name} {number}'\n")
            program.chmod(0o755)
        return directory

    def run_install(self, *args, ok=True):
        result = subprocess.run([INSTALL, "--bin-dir", self.bin, *args], env=self.env,
                                capture_output=True, text=True, timeout=10)
        if ok:
            self.assertEqual(result.returncode, 0, result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout)
        return result

    def assert_pair(self, directory, expected):
        paths = [directory / name for name in PROGRAMS]
        self.assertEqual(paths[0].resolve().parent, paths[1].resolve().parent)
        for path, number in zip(paths, expected):
            self.assertEqual(subprocess.check_output([path, "--version"], text=True).strip(), f"{path.name} {number}")

    def test_install_upgrade_and_rollback_keep_state(self):
        workspace = self.work / "workspace"
        state = [
            self.home / ".ezharness/.env",
            self.home / ".ezharness/projects/-fixture/jobs.json",
            self.home / ".ezharness/connectors/matrix/session.json",
            self.home / ".ezharness/projects/-fixture/sessions/example.jsonl",
            workspace / "notes.txt",
        ]
        for path in state:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(f"fixture for {path.name}\n")
        expected = {path: path.read_bytes() for path in state}
        self.run_install("--from-dir", self.first)
        self.assert_pair(self.bin, ("1.0.0", "0.4.0"))
        original = (self.bin / "ezharness").resolve().parent
        self.assertIn("No previous release", self.run_install("rollback", ok=False).stderr)

        self.run_install("--from-dir", self.second)
        self.assert_pair(self.bin, ("1.1.0", "0.5.0"))
        self.assert_pair(original, ("1.0.0", "0.4.0"))
        self.assertIn("Already installed", self.run_install("--from-dir", self.second).stdout)
        self.run_install("rollback")
        self.assert_pair(self.bin, ("1.0.0", "0.4.0"))
        self.assertEqual({path: path.read_bytes() for path in state}, expected)

    def test_adopts_existing_files_and_resumes_a_partial_conversion(self):
        self.bin.mkdir()
        for name in PROGRAMS:
            shutil.copy2(self.first / name, self.bin / name)
        self.run_install("--from-dir", self.second)
        self.assert_pair(self.bin, ("1.1.0", "0.5.0"))
        self.run_install("rollback")
        self.assert_pair(self.bin, ("1.0.0", "0.4.0"))
        # Simulate a restart after activation of the legacy snapshot but before
        # the old ezharness entry has been replaced by its managed link.
        (self.bin / "ezharness").unlink()
        shutil.copy2(self.first / "ezharness", self.bin / "ezharness")
        self.run_install("--from-dir", self.second)
        self.assert_pair(self.bin, ("1.1.0", "0.5.0"))
        self.run_install("rollback")
        self.assert_pair(self.bin, ("1.0.0", "0.4.0"))

    def test_invalid_input_and_concurrent_changes_preserve_active_pair(self):
        self.run_install("--from-dir", self.first)
        (self.second / "ezharness-matrix").chmod(0o644)
        self.assertIn("Missing executable", self.run_install("--from-dir", self.second, ok=False).stderr)
        (self.second / "ezharness-matrix").chmod(0o755)
        (self.second / "ezharness-matrix").write_text("#!/bin/sh\nprintf 'unknown binary\\n'\n")
        self.assertIn("recognized version", self.run_install("--from-dir", self.second, ok=False).stderr)
        self.assert_pair(self.bin, ("1.0.0", "0.4.0"))
        with (self.store / "lock").open("r+b") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertIn("Another install or rollback", self.run_install("rollback", ok=False).stderr)
        self.assert_pair(self.bin, ("1.0.0", "0.4.0"))

    def test_a_replaced_entry_is_left_in_place(self):
        self.run_install("--from-dir", self.first)
        self.run_install("--from-dir", self.second)
        path = self.bin / "ezharness"
        path.unlink()
        shutil.copy2(self.first / path.name, path)
        self.assertIn("differs from the active release", self.run_install("rollback", ok=False).stderr)
        self.assertFalse(path.is_symlink())
        self.assertEqual(path.read_bytes(), (self.first / path.name).read_bytes())
        self.assertEqual(subprocess.check_output([self.bin / "ezharness-matrix", "--version"], text=True),
                         "ezharness-matrix 0.5.0\n")

    def test_says_what_it_needs(self):
        tools = self.work / "tools"
        tools.mkdir()
        (tools / "python3").symlink_to(shutil.which("python3"))
        self.env["PATH"] = str(tools)
        said = self.run_install(ok=False).stderr
        for needed in ("missing  Rust 1.96 or newer", "curl -sSf https://sh.rustup.rs | sh", "missing  C compiler", "missing  git"):
            self.assertIn(needed, said)
        self.assertNotIn("missing  Python", said)
        for tool in ("cc", "git"):
            (tools / tool).symlink_to(shutil.which(tool))
        cargo = tools / "cargo"
        for found, fine in (("1.75.0", False), ("1.95.2", False), ("1.96.0", True), ("2.0.0", True)):
            # One that's new enough gets as far as building, which fails here.
            cargo.write_text(f"#!/bin/sh\n[ \"$1\" = --version ] && echo 'cargo {found} (abc 2026-01-01)' && exit 0\necho building >&2\nexit 9\n")
            cargo.chmod(0o755)
            said = self.run_install(ok=False).stderr
            self.assertEqual("building" in said, fine, said)
            self.assertEqual(f"(this is {found})" in said, not fine, said)

    def test_rollback_to_a_terminal_only_install(self):
        self.bin.mkdir()
        shutil.copy2(self.first / "ezharness", self.bin / "ezharness")
        self.run_install("--from-dir", self.second)
        self.assert_pair(self.bin, ("1.1.0", "0.5.0"))
        self.run_install("rollback")
        self.assertEqual(subprocess.check_output([self.bin / "ezharness", "--version"], text=True),
                         "ezharness 1.0.0\n")
        self.assertFalse((self.bin / "ezharness-matrix").exists())

    def test_an_unpacked_release_installs_the_programs_that_came_with_it(self):
        shutil.copy2(INSTALL, self.second / "install")
        result = subprocess.run([self.second / "install", "--bin-dir", self.bin], env=self.env,
                                capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_pair(self.bin, ("1.1.0", "0.5.0"))

    @unittest.skipUnless(platform.system() == "Linux" and platform.machine() in ("x86_64", "aarch64"), "published builds are for Linux")
    def test_a_download_is_checked_before_it_is_installed(self):
        loader = importlib.machinery.SourceFileLoader("ezharness_install", str(INSTALL))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        install = importlib.util.module_from_spec(spec)
        loader.exec_module(install)
        name = f"ezharness_v1.1.0_linux_{platform.machine()}.tar.gz"
        packed = io.BytesIO()
        with tarfile.open(fileobj=packed, mode="w:gz") as archive:
            for program in PROGRAMS:
                archive.add(self.second / program, f"ezharness_v1.1.0_linux_{platform.machine()}/{program}")
        files = {name: packed.getvalue(), "SHA256SUMS": f"{hashlib.sha256(packed.getvalue()).hexdigest()}  {name}\n".encode()}

        class Releases(BaseHTTPRequestHandler):
            def do_GET(self):
                port = self.server.server_address[1]
                if self.path in ("/releases/latest", "/releases/tags/v1.1.0"):
                    body = json.dumps({"tag_name": "v1.1.0", "assets": [
                        {"name": n, "browser_download_url": f"http://127.0.0.1:{port}/files/{n}"} for n in files]}).encode()
                else:
                    body = files.get(self.path.removeprefix("/files/"))
                self.send_response(200 if body is not None else 404)
                self.end_headers()
                self.wfile.write(body or b"")

            def log_message(self, *args):
                pass

        server = HTTPServer(("127.0.0.1", 0), Releases)
        Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        releases = f"http://127.0.0.1:{server.server_address[1]}/releases"
        for wanted in ("latest", "1.1.0"):
            into = self.work / f"download {wanted}"
            into.mkdir()
            sources = install.download(wanted, into, releases)
            self.assertEqual(subprocess.check_output([sources["ezharness"], "--version"], text=True), "ezharness 1.1.0\n")
        files["SHA256SUMS"] = f"{'0' * 64}  {name}\n".encode()
        with self.assertRaisesRegex(ValueError, "does not match"):
            install.download("latest", self.work, releases)


if __name__ == "__main__":
    unittest.main()
