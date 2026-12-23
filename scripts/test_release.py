"""Exercise release scripts without GitHub credentials or network calls."""

import hashlib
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
            GITHUB_SHA="a" * 40,
            VERSION="0.1.1",
        )
        self.calls = self.root / "calls"
        self.fake("gh", 'echo "$*" >> "$RUNNER_TEMP/calls"\nexit 2')

    def fake(self, name, body):
        path = self.root / name
        path.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
        path.chmod(0o755)

    def invoke(self, script, *args, success=True, error=None):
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
        if error:
            self.assertIn(error, result.stderr)
        return self.calls.read_text()

    def local_script(self):
        scripts = self.root / "scripts"
        scripts.mkdir()
        script = scripts / "build-local-release.sh"
        script.write_bytes((ROOT / "scripts/build-local-release.sh").read_bytes())
        self.fake(
            "git",
            """
case "$1" in
    rev-parse) echo "$GITHUB_SHA" ;;
    archive) test "$2" = "$GITHUB_SHA" && tar -cf - scripts ;;
    *) exit 2 ;;
esac
""",
        )
        (scripts / "version.py").write_text('print("0.1.1")')
        self.fake("cargo", """echo '{"packages":[{"version":"0.1.1"}]}'""")
        self.fake("scripts/verify-macos.sh", 'test "$PWD" != "$RUNNER_TEMP"')
        self.fake(
            "scripts/build-dmg.sh",
            """
test "$QUICKMOTE_CODESIGN_IDENTITY" = -
test -z "${QUICKMOTE_NOTARY_PROFILE:-}"
printf mac > "$QUICKMOTE_DIST_DIR/Quickmote.dmg"
""",
        )
        self.fake(
            "scripts/test-package.sh",
            """
test "$QUICKMOTE_EXPECTED_VERSION" = "$VERSION"
test -s "$1"
exit "${PACKAGE_RESULT:-0}"
""",
        )
        return script

    def test_local_image_needs_no_github_and_preserves_a_verified_build(self):
        script = self.local_script()
        self.env.update(
            QUICKMOTE_NOTARY_PROFILE="unused", QUICKMOTE_CODESIGN_IDENTITY="unused"
        )
        self.assertEqual(self.invoke(script, "main"), "")
        (dest,) = (self.root / "dist/local").iterdir()
        self.assertEqual((dest / "Quickmote.dmg").read_bytes(), b"mac")
        self.assertEqual(
            (dest / "SHA256SUMS").read_text(),
            hashlib.sha256(b"mac").hexdigest() + "  Quickmote.dmg\n",
        )
        self.env["PACKAGE_RESULT"] = "1"
        self.invoke(script, "main", success=False)
        self.assertEqual(list((self.root / "dist/local").iterdir()), [dest])
        self.assertEqual((dest / "Quickmote.dmg").read_bytes(), b"mac")

    def test_local_release_rejects_mismatched_or_unverified_linux_downloads(self):
        script = self.local_script()
        self.fake(
            "gh",
            """
case "$2" in
    */runs/42) echo "$RUN" ;;
    */jobs) echo "$JOBS" ;;
    */artifacts) echo '{"artifacts":[{"id":7,"name":"linux-amd64","expired":false,"digest":"sha256:bad"}]}' ;;
    */7/zip) echo corrupted ;;
    *) exit 2 ;;
esac
""",
        )
        run = {
            "path": ".github/workflows/release.yml",
            "event": "push",
            "head_branch": "main",
            "head_sha": "b" * 40,
            "run_number": 3,
            "repository": {"id": 1},
            "head_repository": {"id": 1},
        }
        self.env["RUN"] = json.dumps(run)
        self.invoke(script, "main", "42", success=False, error="Expected a Release run")
        run["head_sha"] = self.env["GITHUB_SHA"]
        self.env["RUN"] = json.dumps(run)
        self.env["JOBS"] = (
            '{"jobs":[{"name":"verify / ci-check","conclusion":"failure"}]}'
        )
        self.invoke(script, "main", "42", success=False, error="Ubuntu verification")
        self.env["JOBS"] = (
            '{"jobs":[{"name":"verify / ci-check","conclusion":"success"}]}'
        )
        self.invoke(script, "main", "42", success=False, error="artifact digest")
        self.assertFalse((self.root / "dist").exists())
