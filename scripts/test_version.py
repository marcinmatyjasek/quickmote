"""Offline regression tests for version checks and the trusted PR updater."""

import base64
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import version

ROOT = Path(__file__).resolve().parents[1]


def workspace():
    return {name: (ROOT / name).read_text() for name in version.FILES}


class Versions(unittest.TestCase):
    def test_numeric_versions_and_labels(self):
        for labels, expected in [
            ([], "2.9.11"),
            (["docs", "patch"], "2.9.11"),
            (["minor"], "2.10.0"),
            (["major"], "3.0.0"),
        ]:
            self.assertEqual(
                version.next_version("2.9.10", version.level_for(labels)), expected
            )
        with self.assertRaises(ValueError):
            version.level_for(["major", "minor"])
        for invalid in ("1.2", "1.02.3", "1.2.3-beta", "1.2.3+build"):
            with self.assertRaises(ValueError):
                version.version(f'[workspace.package]\nversion = "{invalid}"')

    def test_round_trip_preserves_dependency_pins(self):
        files = workspace()
        current = version.version(files["Cargo.toml"])
        changed = version.updated(files, "22.3.4")
        self.assertEqual(version.updated(changed, "22.3.4"), changed)
        self.assertEqual(version.updated(changed, current), files)
        with self.assertRaises(ValueError):
            version.updated(
                dict(files, **{"Cargo.toml": changed["Cargo.toml"]}), current
            )

    def test_two_prs_cannot_reuse_one_version(self):
        with tempfile.TemporaryDirectory() as tmp:

            def run(*cmd, success=True):
                env = dict(os.environ)
                env.pop("GITHUB_EVENT_NAME", None)
                result = subprocess.run(
                    cmd, cwd=tmp, capture_output=True, text=True, env=env, check=False
                )
                self.assertEqual(result.returncode == 0, success, result.stderr)
                return result.stdout.strip()

            def cli(*args, **kwargs):
                return run(
                    sys.executable,
                    str(ROOT / "scripts/version.py"),
                    *args,
                    "--base",
                    "HEAD",
                    **kwargs,
                )

            def commit():
                run("git", "add", *version.FILES)
                run(
                    "git",
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "--no-gpg-sign",
                    "-m",
                    "fixture",
                )

            run("git", "init", "-q")
            for name, text in version.updated(workspace(), "0.1.0").items():
                (Path(tmp) / name).write_text(text)
            commit()
            cli("check", success=False)
            self.assertEqual(cli("bump"), "0.1.1")
            self.assertEqual(cli("check"), "0.1.1")
            self.assertEqual(cli("release"), "0.1.1")
            commit()
            cli("check", success=False)
            cli("release", success=False)
            self.assertEqual(cli("bump"), "0.1.2")
            self.assertEqual(cli("bump", "minor"), "0.2.0")
            cli("check", success=False)
            self.assertEqual(cli("check", "minor"), "0.2.0")
            self.assertEqual(cli("release"), "0.2.0")

    def test_automation_only_writes_two_files_on_expected_branch_tip(self):
        repo = "example/app"
        pr = {
            "base": {"repo": {"full_name": repo}, "ref": "main", "sha": "base"},
            "head": {"repo": {"full_name": repo}, "ref": "work", "sha": "tip"},
            "labels": [{"name": "minor"}],
        }
        files = workspace()
        event = {"pull_request": pr}
        with (
            patch.object(version, "read_at", side_effect=lambda ref, name: files[name]),
            patch.object(version.subprocess, "run") as api,
        ):
            version.prepare_pr(event, repo)
            api.assert_called_once()
            data = json.loads(api.call_args.kwargs["input"])["variables"]["input"]
            self.assertEqual(data["expectedHeadOid"], "tip")
            self.assertEqual(data["branch"]["branchName"], "work")
            additions = {
                item["path"]: base64.b64decode(item["contents"]).decode()
                for item in data["fileChanges"]["additions"]
            }
            target = version.next_version(version.version(files["Cargo.toml"]), "minor")
            self.assertEqual(additions, version.updated(files, target))
            api.reset_mock()
            with patch.object(
                version,
                "read_at",
                side_effect=lambda ref, name: (files if ref == "base" else additions)[
                    name
                ],
            ):
                version.prepare_pr(event, repo)
            for branch, source in [("main", repo), ("work", "fork/app")]:
                pr["head"].update(ref=branch, repo={"full_name": source})
                with self.assertRaises(ValueError):
                    version.prepare_pr(event, repo)
            api.assert_not_called()
