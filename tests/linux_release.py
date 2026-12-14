"""Exercise both Linux pushes against a disposable bare repo with a local release fixture."""

from pathlib import Path
import runpy
import shutil
import tempfile
import unittest
from unittest.mock import patch

publish = runpy.run_path(str(Path(__file__).resolve().parents[1] / "tools/release-linux.py"))["publish"]
TAG = "linux-v0.0.1-1"
BRANCH = "refs/heads/linux-support"


class LinuxRelease(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.bare = self.root / "local.git"
        repo = self.root / "source"
        repo.mkdir()
        context = publish.__globals__
        run, read = context["run"], context["read"]
        local = patch.dict(context, ROOT=repo)
        local.start()
        self.addCleanup(local.stop)
        self.git = lambda *args: read("git", *args)
        self.git("init", "-q", "-b", "linux-support")
        self.git("init", "-q", "--bare", self.bare)
        self.git("config", "user.name", "Bowser test")
        self.git("config", "user.email", "local@localhost")
        self.git("remote", "add", "origin", str(self.bare))
        self.git("commit", "-q", "--allow-empty", "-m", "source")
        self.source = self.git("rev-parse", "HEAD")
        self.git("tag", "-a", TAG, "-m", "test")
        self.record = self.root / "linux-x86_64.json"
        self.record.write_text("release record")
        (repo / "stable").mkdir()
        shutil.copy(self.record, repo / "stable")
        self.git("add", "stable")
        self.git("commit", "-q", "-m", "pin")
        self.pin = self.git("rev-parse", "HEAD")
        self.asset = self.root / "bowser-linux-x86_64"
        self.asset.write_bytes(b"verified")
        self.url = "https://github.com/grantcharlie1000-tech/Bowser.git"
        self.push_permission = "true"
        self.corrupt = False
        self.created = False

        def query(*args):
            if args[:3] == ("git", "remote", "get-url"):
                return self.url
            if args[:2] == ("gh", "api"):
                return self.push_permission if args[-1] == ".permissions.push" else TAG
            return read(*args)

        def command(*args):
            if args[0] == "git" and "push" in args:
                self.assertEqual("credential.https://github.com.helper=!gh auth git-credential" in args,
                                 self.url.startswith("https://"))
                self.assertIn("--no-follow-tags", args)
                return run(*args)
            self.assertEqual(args[:2], ("gh", "release"))
            self.assertEqual(args[3], TAG)
            self.assertEqual(self.remote(BRANCH), self.source)
            if args[2] == "create":
                self.assertIn("--latest=false", args)
                self.assertIn("--verify-tag", args)
                self.created = True
            else:
                self.assertEqual(args[2], "download")
                self.assertTrue(self.created)
                if self.corrupt:
                    self.asset.write_bytes(b"different")
                for asset in [self.asset, self.record]:
                    shutil.copy(asset, args[-1])

        context.update(run=command, read=query)

    def remote(self, ref):
        return self.git("--git-dir", self.bare, "rev-parse", ref)

    def release(self):
        publish(TAG, self.record, [self.asset, self.record])

    def test_pin_follows_verified_release(self):
        self.release()
        self.assertTrue(self.created)
        self.assertEqual(self.remote(BRANCH), self.pin)
        self.assertEqual(self.remote(f"refs/tags/{TAG}^{{commit}}"), self.source)
        self.assertEqual(self.git("--git-dir", self.bare, "for-each-ref", "--format=%(refname)", "refs/heads"), BRANCH)

    def test_corrupt_download_keeps_preceding_pin(self):
        self.url = "git@github.com:grantcharlie1000-tech/Bowser.git"
        self.corrupt = True
        with self.assertRaisesRegex(SystemExit, "Published file differs"):
            self.release()
        self.assertEqual(self.remote(BRANCH), self.source)

    def test_read_only_access_stops_before_any_push(self):
        self.push_permission = "false"
        with self.assertRaisesRegex(SystemExit, "GitHub write access required"):
            self.release()
        self.assertFalse(self.created)
        self.assertEqual(self.git("--git-dir", self.bare, "for-each-ref"), "")

    def test_wrong_repository_and_changed_pin_stop_before_push(self):
        self.url = "https://github.com/example/Bowser"
        with self.assertRaisesRegex(SystemExit, "origin push URL"):
            self.release()
        self.url = "git@github.com:grantcharlie1000-tech/Bowser.git"
        self.record.write_text("different")
        with self.assertRaisesRegex(SystemExit, "committed pin differs"):
            self.release()
        self.assertEqual(self.git("--git-dir", self.bare, "for-each-ref"), "")


if __name__ == "__main__":
    unittest.main()
