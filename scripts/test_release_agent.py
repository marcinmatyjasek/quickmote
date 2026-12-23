"""Offline checks for the per-user macOS release agent."""

import contextlib
import hashlib
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import call, patch

from scripts import release_agent as agent

SHA = "a" * 40
MANIFEST = '[workspace.package]\nversion = "1.2.3"\n'


class ReleaseAgent(unittest.TestCase):
    def setUp(self):
        self.enterContext(
            contextlib.chdir(self.enterContext(tempfile.TemporaryDirectory()))
        )
        self.enterContext(patch.object(agent, "log"))
        self.output = self.enterContext(
            patch.object(agent, "output", return_value=MANIFEST)
        )
        self.api = self.enterContext(patch.object(agent, "api"))
        self.build = self.enterContext(patch.object(agent.subprocess, "run"))

    def packages(self):
        path = Path("dist/local") / SHA
        path.mkdir(parents=True)
        checksums = []
        for name in agent.FILES[:2]:
            (path / name).write_bytes(name.encode())
            checksums.append(f"{hashlib.sha256(name.encode()).hexdigest()}  {name}\n")
        (path / "SHA256SUMS").write_text("".join(checksums))
        return {
            "draft": True,
            "tag_name": "v1.2.3",
            "target_commitish": SHA,
            "body": agent.NOTES.format(sha=SHA),
            "assets": [
                {"state": "uploaded", "name": name, "digest": "sha256:" + digest}
                for name, digest in agent.digests(path).items()
            ],
        }

    def test_only_verified_main_pushes_qualify_even_while_mac_is_queued(self):
        run = {
            "event": "push",
            "head_sha": SHA,
            "head_branch": "main",
            "id": 42,
            "repository": {"full_name": agent.REPO},
            "head_repository": {"full_name": agent.REPO},
            "path": ".github/workflows/release.yml",
        }
        jobs = {
            "jobs": [
                {"name": "macOS", "status": "queued"},
                {"name": "verify / ci-check", "conclusion": "success"},
            ]
        }
        for change in (
            {"event": "pull_request"},
            {"head_sha": "b" * 40},
            {"head_repository": {"full_name": "fork/app"}},
            {"head_branch": "work"},
        ):
            self.api.side_effect = [{"workflow_runs": [run | change]}]
            self.assertIsNone(agent.verified_run(SHA))
        self.api.side_effect = [{"workflow_runs": [run]}, jobs]
        self.assertEqual(agent.verified_run(SHA), "42")
        jobs["jobs"][1]["conclusion"] = "failure"
        self.api.side_effect = [{"workflow_runs": [run]}, jobs]
        self.assertIsNone(agent.verified_run(SHA))

    def test_waits_for_linux_and_skips_processed_head(self):
        self.api.return_value = {"object": {"sha": SHA}}
        self.output.side_effect = ["", SHA]
        with patch.object(agent, "prepare", side_effect=[False, True]) as prepare:
            agent.tick()
            self.assertEqual(
                json.loads(Path("state.json").read_text())["pending"], [SHA]
            )
            agent.tick()
            agent.tick()
            self.assertEqual(prepare.call_args_list, [call(SHA), call(SHA)])
            self.assertEqual(json.loads(Path("state.json").read_text())["pending"], [])

    def test_wake_processes_intervening_merges_in_order(self):
        agent.save({"head": SHA, "pending": []})
        second, third = "b" * 40, "c" * 40
        self.api.return_value = {"object": {"sha": third}}
        self.output.side_effect = ["", third, "", f"{second}\n{third}"]
        with patch.object(agent, "prepare", return_value=True) as prepare:
            agent.tick()
            self.assertEqual(prepare.call_args_list, [call(second), call(third)])
        self.assertIn("--first-parent", self.output.call_args.args)

    @patch.object(agent, "verified_run", return_value="42")
    @patch.object(agent, "existing_release", return_value=None)
    def test_failed_mac_tests_leave_commit_pending_without_upload(self, _release, _run):
        agent.save({"head": SHA, "pending": [SHA]})
        self.api.return_value = {"object": {"sha": SHA}}
        self.build.side_effect = subprocess.CalledProcessError(
            1, "build-local-release.sh"
        )
        agent.tick()
        self.assertEqual(json.loads(Path("state.json").read_text())["pending"], [SHA])
        self.output.assert_called_once_with("git", "show", f"{SHA}:Cargo.toml")

    @patch.object(agent, "verified_run", return_value="42")
    @patch.object(agent, "existing_release")
    def test_only_creates_a_draft_for_the_verified_sha(self, release, _run):
        def build(*args, **kwargs):
            release.side_effect = [None, self.packages()]

        self.build.side_effect = build
        release.return_value = None
        self.assertTrue(agent.prepare(SHA))
        self.assertEqual(
            self.build.call_args.args[0], ["scripts/build-local-release.sh", SHA, "42"]
        )
        args = self.output.call_args.args
        self.assertEqual(args[:4], ("gh", "release", "create", "v1.2.3"))
        self.assertIn("--draft", args)
        self.assertEqual(args[args.index("--target") + 1], SHA)
        self.assertEqual(tuple(p.name for p in args[-3:]), agent.FILES)

    @patch.object(agent, "verified_run", return_value="42")
    @patch.object(agent, "existing_release")
    def test_reuses_cache_and_never_replaces_assets(self, release, _run):
        complete = self.packages()
        partial = dict(complete, assets=complete["assets"][:2])
        release.side_effect = [partial, partial, complete]
        self.assertTrue(agent.prepare(SHA))
        self.build.assert_not_called()
        self.output.assert_called_with(
            "gh",
            "release",
            "upload",
            "v1.2.3",
            "--repo",
            agent.REPO,
            Path("dist/local") / SHA / "SHA256SUMS",
        )
        self.output.reset_mock()
        partial["assets"][0]["digest"] = "sha256:wrong"
        release.side_effect = [partial, partial]
        with self.assertRaises(ValueError):
            agent.prepare(SHA)
        self.output.assert_called_once_with("git", "show", f"{SHA}:Cargo.toml")

    @patch.object(agent, "verified_run", return_value="42")
    @patch.object(agent, "existing_release")
    def test_preserves_hosted_drafts_and_rejects_modified_cache(self, release, _run):
        complete = self.packages()
        release.side_effect = [None, complete]
        self.assertTrue(agent.prepare(SHA))
        (Path("dist/local") / SHA / "Quickmote.dmg").write_bytes(b"changed")
        release.side_effect = [None]
        with self.assertRaisesRegex(ValueError, "SHA256SUMS"):
            agent.prepare(SHA)
        self.build.assert_not_called()
        self.assertEqual(
            self.output.call_args_list, [call("git", "show", f"{SHA}:Cargo.toml")] * 2
        )

    def test_refuses_conflicting_tags_and_drafts(self):
        self.output.return_value = "[]"
        self.api.return_value = [
            {"ref": "refs/tags/v1.2.3", "object": {"sha": "b" * 40}}
        ]
        with self.assertRaises(ValueError):
            agent.existing_release("v1.2.3", SHA)
        self.api.return_value = []
        self.output.return_value = json.dumps(
            [[dict(self.packages(), target_commitish="b" * 40)]]
        )
        with self.assertRaises(ValueError):
            agent.existing_release("v1.2.3", SHA)


if __name__ == "__main__":
    unittest.main()
