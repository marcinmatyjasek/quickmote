"""Exercise release scripts without GitHub credentials or network calls."""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class Release(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.env = dict(
            os.environ,
            PATH=f"{self.root}:{os.environ['PATH']}",
            RUNNER_TEMP=tmp.name,
            GITHUB_EVENT_NAME="push",
            GITHUB_REF="refs/heads/main",
            GITHUB_SHA="a" * 40,
            VERSION="0.1.1",
        )
        self.calls = self.root / "calls"
        self.fake(
            "gh",
            """
echo "$*" >> "$RUNNER_TEMP/calls"
case "$*" in
  *matching-refs*) echo "$REFS" ;;
  *releases?per_page=100*) echo "$RELEASES" ;;
  'release create '*) ;;
  *) exit 2 ;;
esac
""",
        )
        self.fake("git", 'echo "$GITHUB_SHA"')
        self.env["REFS"] = "[]"
        self.env["RELEASES"] = "[[]]"

    def fake(self, name, body):
        path = self.root / name
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
        path.chmod(0o755)

    def invoke(self, script, *args, success=True):
        self.calls.write_text("")
        result = subprocess.run(
            ["bash", script, *args],
            cwd=self.root,
            env=self.env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return self.calls.read_text()

    def test_draft_requires_both_packages_and_preserves_existing_tags(self):
        script = ROOT / "scripts/ci/draft.sh"
        packages = self.root / "packages"
        packages.mkdir()
        (packages / "Quickmote.dmg").write_text("mac")
        self.assertEqual(self.invoke(script, success=False), "")
        (packages / "quickmote-amd64.deb").write_text("linux")
        calls = self.invoke(script)
        self.assertNotIn("--method POST", calls)
        self.assertIn(
            "release create v0.1.1 --draft --generate-notes --target "
            + self.env["GITHUB_SHA"],
            calls,
        )
        self.assertIn("Quickmote.dmg quickmote-amd64.deb SHA256SUMS", calls)
        self.assertEqual(len((packages / "SHA256SUMS").read_text().splitlines()), 2)
        ref = {"ref": "refs/tags/v0.1.1", "object": {"sha": "b" * 40}}
        self.env["REFS"] = json.dumps([ref])
        self.assertNotIn("release create", self.invoke(script, success=False))
        self.env["REFS"] = "[]"
        draft = {
            "tag_name": "v0.1.1",
            "target_commitish": self.env["GITHUB_SHA"],
            "draft": True,
            "assets": [],
        }
        self.env["RELEASES"] = json.dumps([[draft]])
        self.assertNotIn("release create", self.invoke(script, success=False))
        draft["assets"] = [
            {"name": p.name, "state": "uploaded"} for p in packages.iterdir()
        ]
        self.env["RELEASES"] = json.dumps([[], [draft]])
        self.assertNotIn("release create", self.invoke(script))
        draft["target_commitish"] = "b" * 40
        self.env["RELEASES"] = json.dumps([[draft]])
        self.assertNotIn("release create", self.invoke(script, success=False))
        draft["draft"] = False
        self.env["RELEASES"] = json.dumps([[draft]])
        ref["object"]["sha"] = self.env["GITHUB_SHA"]
        self.env["REFS"] = json.dumps([ref])
        self.assertNotIn("release create", self.invoke(script))
        self.env["GITHUB_REF"] = "refs/heads/feature"
        self.assertEqual(self.invoke(script, success=False), "")
