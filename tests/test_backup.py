"""Run the backup script on a made-up home, with stand-ins for ezharness and systemctl."""

import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import pty
import re
import shutil
import subprocess
import tempfile
import unittest


BACKUP = Path(__file__).resolve().parents[1] / "backup"
PASSWORD = "a password for the test"
EZHARNESS = """#!/bin/sh
# ezharness -C FOLDER memory backup|restore FILE
case "$4" in
  backup) cp "$EZHARNESS_HOME/memory.sqlite3" "$5" ;;
  restore) test ! -e "$EZHARNESS_HOME/memory.sqlite3" && cp "$5" "$EZHARNESS_HOME/memory.sqlite3" ;;
esac
"""


def module():
    loader = importlib.machinery.SourceFileLoader("ezharness_backup", str(BACKUP))
    spec = importlib.util.spec_from_loader("ezharness_backup", loader)
    found = importlib.util.module_from_spec(spec)
    loader.exec_module(found)
    return found


@unittest.skipUnless(shutil.which("gpg"), "needs gpg")
class BackupTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="ezh-backup-test-")
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)
        self.home, self.drive = self.work / "home", self.work / "drive/backups"
        self.drive.parent.mkdir()
        self.state = self.home / ".ezharness"
        tools = self.work / "tools"
        tools.mkdir()
        self.program(tools / "systemctl", f"#!/bin/sh\necho \"$@\" >> '{self.work}/systemctl'\n")
        self.program(self.home / ".local/bin/ezharness", EZHARNESS)
        self.env = {**os.environ, "HOME": str(self.home), "PATH": f"{tools}:{os.environ['PATH']}"}
        self.env.pop("EZHARNESS_HOME", None)
        for name, text in {
            ".env": "EZHARNESS_API_KEY=secret-in-the-backup\n",
            "SOUL.md": "who it is",
            "USER.md": "who you are",
            "allowed-sites": "example.com",
            "before-cleanup.tgz": "an old archive",
            "skills/cook/SKILL.md": "a skill",
            "plugins/time/plugin.json": "{}",
            "plugins/time/.ezharness-mcp/time/.lock": "",
            "plugin-store/0a1b/time/plugin.json": "copied again from plugins",
            "plugin-data/browser/profile/Cookies": "logins to websites",
            "plugin-data/phone/phone/key": "the phone's connection",
            "plugin-data/notes/server/notes.json": "what a plugin saved",
            "cache/big": "can be made again",
            "projects/-w/MEMORY.md": "about the project",
            "projects/-w/jobs.json": "[]",
            "projects/-w/sessions/chats.json": "{}",
            "projects/-w/skills/scratch/SKILL.md": "a skill with that name",
            "memory.sqlite3": "what it remembers " * 100_000,
            "reminders-1.json": "[]",
            "reminders-1.lock": "",
            "memory-models/model.onnx": "can be downloaded",
            "connectors/matrix/pins.json": "{}",
            "connectors/matrix/session.json": "the Matrix login",
            "connectors/matrix/store/crypto.sqlite3": "old keys",
            "workspace/notes/note.txt": "a note",
            "projects/-w/scratch/inbox/photo.jpg": "a file from chat",
        }.items():
            path = self.state / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        (self.state / ".env").chmod(0o600)
        (self.state / "skills/cook/link").symlink_to("/usr/bin/python3")
        os.link(self.state / "skills/cook/SKILL.md", self.state / "skills/cook/twin.md")
        self.service = self.home / ".config/systemd/user/ezharness-gateway.service"
        self.service.parent.mkdir(parents=True)
        self.service.write_text("[Service]\n")

    def program(self, path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)

    def run_it(self, *args, typed=()):
        """In a terminal, with these answers. Its exit code and what it says."""
        pid, terminal = pty.fork()
        if pid == 0:
            os.execve(BACKUP, [str(BACKUP), *map(str, args)], self.env)
        said, answers = b"", list(typed)
        while True:
            try:
                more = os.read(terminal, 4096)
            except OSError:
                break
            if not more:
                break
            said += more
            if answers and re.search(rb"(: |\] )$", more):
                os.write(terminal, answers.pop(0).encode() + b"\n")
        os.close(terminal)
        return os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]), said.decode()

    def set_up(self):
        code, said = self.run_it("setup", self.drive, typed=[PASSWORD, PASSWORD])
        self.assertEqual(code, 0, said)
        return said

    def files(self):
        return sorted(p.name for p in self.drive.iterdir())

    def test_back_up_and_restore(self):
        said = self.set_up()
        self.assertIn("same disk", said)
        self.assertNotIn(PASSWORD, said)
        self.assertEqual(len(self.files()), 1, self.files())
        sealed = (self.drive / self.files()[0]).read_bytes()
        self.assertNotIn(b"secret-in-the-backup", sealed)
        self.assertLess(len(sealed), 100_000, "the memory isn't packed")
        own = self.state / "backup"
        self.assertEqual((own.stat().st_mode & 0o777, (own / "password").stat().st_mode & 0o777), (0o700, 0o600))
        self.assertEqual(sorted(p.name for p in own.iterdir()), ["backup", "last.json", "lock", "password", "settings.json"])
        units = self.service.parent
        self.assertIn(f"{own}/backup run", (units / "ezharness-backup.service").read_text())
        self.assertIn("03:30", (units / "ezharness-backup.timer").read_text())
        self.assertIn("--user enable --now ezharness-backup.timer", (self.work / "systemctl").read_text())

        backup = self.drive / self.files()[0]
        code, said = self.run_it("restore", backup, typed=[PASSWORD])
        self.assertEqual(code, 1)
        self.assertIn("would be lost", said)

        # A new computer.
        self.state.rename(self.work / "before")
        self.service.unlink()
        code, said = self.run_it("restore", backup, typed=["not the password"])
        self.assertEqual(code, 1)
        self.assertIn("the password is wrong", said)
        self.assertFalse(self.state.exists())
        code, said = self.run_it("restore", backup, typed=[PASSWORD])
        self.assertEqual(code, 0, said)
        self.assertIn("ezharness-matrix login", said)
        found = sorted(str(p.relative_to(self.state)) for p in self.state.rglob("*") if not p.is_dir() or p.is_symlink())
        self.assertEqual(found, sorted([
            ".env", "SOUL.md", "USER.md", "allowed-sites", "connectors/matrix/pins.json", "memory.sqlite3",
            "plugin-data/notes/server/notes.json", "plugins/time/.ezharness-mcp/time/.lock", "plugins/time/plugin.json",
            "projects/-w/MEMORY.md", "projects/-w/jobs.json", "projects/-w/sessions/chats.json", "projects/-w/skills/scratch/SKILL.md",
            "reminders-1.json", "skills/cook/SKILL.md", "skills/cook/link", "skills/cook/twin.md"]))
        # The gateway doesn't start without it.
        self.assertTrue((self.state / "workspace").is_dir())
        self.assertEqual((self.state / "memory.sqlite3").read_text(), "what it remembers " * 100_000)
        self.assertEqual((self.state / "skills/cook/twin.md").read_text(), "a skill")
        self.assertEqual(os.readlink(self.state / "skills/cook/link"), "/usr/bin/python3")
        self.assertEqual((self.state / ".env").stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.state.stat().st_mode & 0o777, 0o700)
        self.assertEqual(self.service.read_text(), "[Service]\n")
        self.assertEqual([p.name for p in self.home.iterdir() if "restore" in p.name], [])

    def test_a_drive_that_is_away(self):
        self.set_up()
        before, last = self.files(), (self.state / "backup/last.json").read_text()
        settings = self.state / "backup/settings.json"
        kept = settings.read_text()
        settings.write_text(json.dumps({**json.loads(kept), "drive": "//elsewhere/share"}))
        code, said = self.run_it("run")
        self.assertEqual(code, 1)
        self.assertIn("Is the drive on and connected?", said)
        self.assertEqual(self.files(), before)
        settings.write_text(kept)
        self.drive.rename(self.work / "away")
        code, said = self.run_it("run")
        self.assertEqual(code, 1)
        self.assertIn("can't reach", said)
        self.assertFalse(self.drive.exists())
        self.assertEqual((self.state / "backup/last.json").read_text(), last)

    def test_a_damaged_backup(self):
        self.set_up()
        backup = self.drive / self.files()[0]
        data = bytearray(backup.read_bytes())
        data[len(data) // 2] ^= 1
        backup.write_bytes(data)
        self.state.rename(self.work / "before")
        code, said = self.run_it("restore", backup, typed=[PASSWORD])
        self.assertEqual(code, 1)
        self.assertIn("can't be opened", said)
        self.assertFalse(self.state.exists())

    def test_a_backup_that_fails_leaves_the_others(self):
        self.set_up()
        before = self.files()
        self.program(self.home / ".local/bin/ezharness", "#!/bin/sh\necho broken >&2\nexit 1\n")
        code, said = self.run_it("run")
        self.assertEqual(code, 1)
        self.assertIn("broken", said)
        self.assertEqual(self.files(), before)
        self.assertEqual([p.name for p in (self.state / "backup").iterdir() if p.name.startswith("work-")], [])

    def test_passwords(self):
        code, said = self.run_it("setup", self.drive, typed=["short", PASSWORD, "another password", PASSWORD, PASSWORD])
        self.assertEqual(code, 0, said)
        self.assertIn("too short", said)
        self.assertIn("weren't the same", said)
        result = subprocess.run([BACKUP, "setup", self.drive], env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 1)
        self.assertIn("in a terminal", result.stderr)

    def test_which_are_kept(self):
        names = [f"ezharness-202612{d:02}-033000.tar.gz.gpg" for d in range(1, 32)] + ["ezharness-20261231-120000.tar.gz.gpg"]
        others = ["photo.jpg", ".ezharness-20261201-033000.tar.gz.gpg.part", "ezharness-20261201-033000.tar.gz.gpg.txt"]
        gone = module().old(names + others)
        kept = sorted(set(names) - set(gone))
        self.assertFalse(set(gone) & set(others))
        self.assertIn("ezharness-20261231-120000.tar.gz.gpg", kept)
        self.assertNotIn("ezharness-20261231-033000.tar.gz.gpg", kept)
        days = [n[16:18] for n in kept]
        # The last seven days, and Sundays before that.
        self.assertEqual(days, ["13", "20", "25", "26", "27", "28", "29", "30", "31"])


if __name__ == "__main__":
    unittest.main()
