"""Desktop setup smoke tests against a local build and isolated profiles."""

import fcntl
import json
import os
from pathlib import Path
import re
import select
import subprocess
import tempfile
import unittest

CLI = os.environ.get("QUICKMOTE_BIN", "target/debug/quickmote-cli")


class PortableConnection(unittest.TestCase):
    def test_pair_and_stream_without_saving_credentials(self):
        self.check_stream(CLI, CLI, portable=True)

    def test_paired_device_can_reconnect_without_another_code(self):
        self.check_stream(CLI, CLI)
        previous = os.environ.get("QUICKMOTE_PREVIOUS_BIN")
        require_previous = os.environ.get("QUICKMOTE_REQUIRE_PREVIOUS_BIN") == "1"
        if require_previous:
            self.assertTrue(
                previous and os.path.isfile(previous) and os.access(previous, os.X_OK),
                f"QUICKMOTE_REQUIRE_PREVIOUS_BIN=1 requires executable QUICKMOTE_PREVIOUS_BIN (got {previous!r})",
            )
        if previous:
            with self.subTest("upgrade client"):
                self.check_stream(previous, CLI)
            with self.subTest("upgrade host"):
                self.check_stream(CLI, previous)

    def check_stream(self, server, viewer, portable=False):
        with tempfile.TemporaryDirectory() as tmp:
            host = Path(tmp) / "host"
            client = Path(tmp) / "client"
            client.mkdir()
            with subprocess.Popen(
                [server, "host", "--serve", "--config-dir", host, "--bind", "127.0.0.1:0",
                 "--allow-loopback", "--source", "synthetic", "--encoder", "fake",
                 "--input", "none", "--width", "64", "--height", "64", "--pace-realtime"],
                stderr=subprocess.PIPE, text=True,
            ) as process:
                try:
                    self.assertTrue(select.select([process.stderr], [], [], 10)[0])
                    ready = next((line for line in process.stderr if "ready port=" in line), "")
                    self.assertIn("ready port=", ready)
                    address = "127.0.0.1:" + re.search(r"port=(\d+)", ready)[1]
                    options = [server, "pair", "--config-dir", host, "--json"]
                    generate = options + ["--addr", address]
                    if server == CLI:
                        generate.append("--require-approval")
                    invite = json.loads(subprocess.check_output(generate))
                    if server == CLI:
                        subprocess.run(options + ["--approve-stdin"], input=invite["code"] + "\n",
                                       text=True, capture_output=True, check=True, timeout=5)
                    flags = ["--config-dir", client, "--allow-loopback", "--json"]
                    stream = flags + ["--max-frames", "2", "--decoder", "fake"]
                    if portable:
                        result = subprocess.run(
                            [viewer, "connect", address, "--portable", "--pair-code-stdin", *stream],
                            input=invite["code"] + "\n", text=True, capture_output=True, timeout=15)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(json.loads(result.stdout)["metrics"]["frames_rendered"], 2)
                        self.assertEqual(list(client.iterdir()), [])
                    else:
                        pair = subprocess.run(
                            [viewer, "pair", "--remote", address, "--code", invite["code"],
                             "--fingerprint", invite["host_fingerprint"], *flags],
                            text=True, capture_output=True, timeout=15)
                        self.assertEqual(pair.returncode, 0, pair.stderr)
                        target = json.loads(pair.stdout)["host_device_id"]
                        for _ in range(2):
                            result = subprocess.run([viewer, "connect", target, *stream],
                                                    text=True, capture_output=True, timeout=15)
                            self.assertEqual(result.returncode, 0, result.stderr)
                            self.assertEqual(json.loads(result.stdout)["metrics"]["frames_rendered"], 2)
                finally:
                    process.terminate()

    def test_replacement_waits_for_an_in_flight_redemption(self):
        with tempfile.TemporaryDirectory() as tmp:
            with (Path(tmp) / "pending-pairings.lock").open("w") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                with subprocess.Popen([CLI, "pair", "--config-dir", tmp, "--json"],
                                      stdout=subprocess.DEVNULL) as proc:
                    try:
                        with self.assertRaises(subprocess.TimeoutExpired):
                            proc.wait(timeout=0.3)
                    finally:
                        fcntl.flock(lock, fcntl.LOCK_UN)
                    self.assertEqual(proc.wait(timeout=5), 0)

    def test_rejected_and_cancelled_portable_sessions_leave_no_credentials(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = [CLI, "connect", "127.0.0.1:1", "--portable", "--allow-loopback",
                    "--pair-code-stdin", "--config-dir", tmp]
            self.assertNotEqual(subprocess.run(args, input=b"bad\n", capture_output=True).returncode, 0)
            with subprocess.Popen(args, stdin=subprocess.PIPE, stderr=subprocess.DEVNULL) as proc:
                with self.assertRaises(subprocess.TimeoutExpired):
                    proc.wait(timeout=0.3)
                proc.terminate()
            self.assertEqual(list(Path(tmp).iterdir()), [])

    def test_draft_needs_host_approval_and_cannot_be_reactivated(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = [CLI, "pair", "--config-dir", tmp, "--json"]
            code = json.loads(subprocess.check_output(args + ["--require-approval"]))["code"]
            accept = args + ["--accept-code", code, "--peer-name", "Guest", "--peer-fingerprint", "cc" * 32]
            approve = args + ["--approve-stdin"]
            for command, expected in [(accept, False), (approve, True), (accept, True), (approve, False)]:
                result = subprocess.run(command, input=code + "\n", text=True, capture_output=True)
                self.assertEqual(result.returncode == 0, expected)

    def test_replacing_invitation_invalidates_the_previous_code(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = [CLI, "pair", "--config-dir", tmp, "--json"]
            first, second = [json.loads(subprocess.check_output(
                args + ["--addr", f"127.0.0.1:{port}"]))["code"] for port in (4433, 4434)]
            for code, expected in [(first, False), (second, True)]:
                result = subprocess.run(
                    args + ["--accept-code", code, "--peer-name", "Guest",
                            "--peer-fingerprint", "cc" * 32], capture_output=True,
                )
                self.assertEqual(result.returncode == 0, expected)


    def test_apps_only_and_selected_apps_rollback_never_expose_desktop_to_previous_host(self):
        previous = os.environ.get("QUICKMOTE_PREVIOUS_BIN")
        require_previous = os.environ.get("QUICKMOTE_REQUIRE_PREVIOUS_BIN") == "1"
        if require_previous:
            self.assertTrue(
                previous and os.path.isfile(previous) and os.access(previous, os.X_OK),
                f"QUICKMOTE_REQUIRE_PREVIOUS_BIN=1 requires executable QUICKMOTE_PREVIOUS_BIN (got {previous!r})",
            )
        if not previous:
            return
        with tempfile.TemporaryDirectory() as tmp:
            host = Path(tmp) / "host"
            client = Path(tmp) / "client"
            client.mkdir()
            # 1) Pair client against candidate host
            with subprocess.Popen(
                [CLI, "host", "--serve", "--config-dir", host, "--bind", "127.0.0.1:0",
                 "--allow-loopback", "--source", "synthetic", "--encoder", "fake",
                 "--input", "none", "--width", "64", "--height", "64", "--pace-realtime"],
                stderr=subprocess.PIPE, text=True,
            ) as proc:
                try:
                    self.assertTrue(select.select([proc.stderr], [], [], 10)[0])
                    ready = next((line for line in proc.stderr if "ready port=" in line), "")
                    address = "127.0.0.1:" + re.search(r"port=(\d+)", ready)[1]
                    invite = json.loads(subprocess.check_output(
                        [CLI, "pair", "--config-dir", host, "--addr", address, "--require-approval", "--json"]
                    ))
                    subprocess.run(
                        [CLI, "pair", "--config-dir", host, "--approve-stdin"],
                        input=invite["code"] + "\n", text=True, capture_output=True, check=True, timeout=5,
                    )
                    pair = subprocess.run(
                        [CLI, "pair", "--remote", address, "--code", invite["code"],
                         "--fingerprint", invite["host_fingerprint"], "--config-dir", client,
                         "--allow-loopback", "--json"],
                        text=True, capture_output=True, timeout=15, check=True,
                    )
                    host_id = json.loads(pair.stdout)["host_device_id"]
                finally:
                    proc.terminate()
                    proc.wait(timeout=5)

            # 2) Restrict paired client to apps-only on candidate host
            devices = json.loads(subprocess.check_output(
                [CLI, "devices", "--config-dir", host, "--json"], text=True
            ))["devices"]
            paired_client_id = next(d["device_id"] for d in devices if d.get("paired"))
            for preset in ("apps-only", "selected-apps"):
                cmd = [CLI, "access", "set-preset", "--device", paired_client_id, "--preset", preset, "--config-dir", host, "--json"]
                if preset == "selected-apps":
                    cmd.extend(["--app", "app.editor"])
                res = subprocess.run(cmd, text=True, capture_output=True, timeout=10)
                self.assertEqual(res.returncode, 0, res.stderr)
                trust = json.loads((host / "trust-store.json").read_text(encoding="utf-8"))
                rec = next(d for d in trust["devices"] if d["device_id"] == paired_client_id)
                self.assertEqual(rec["permissions_bits"], 0, f"{preset} must never set legacy VIEW bit")

                # 3) Roll back host to previous v0.1.5 binary reading candidate-written storage -> Desktop MUST be denied
                with subprocess.Popen(
                    [previous, "host", "--serve", "--require-trust", "--config-dir", host, "--bind", "127.0.0.1:0",
                     "--allow-loopback", "--source", "synthetic", "--encoder", "fake",
                     "--input", "none", "--width", "64", "--height", "64", "--pace-realtime"],
                    stderr=subprocess.PIPE, text=True,
                ) as old_host:
                    try:
                        self.assertTrue(select.select([old_host.stderr], [], [], 10)[0])
                        ready = next((line for line in old_host.stderr if "ready port=" in line), "")
                        old_addr = "127.0.0.1:" + re.search(r"port=(\d+)", ready)[1]
                        denied = subprocess.run(
                            [previous, "connect", old_addr, "--config-dir", client, "--allow-loopback",
                             "--max-frames", "1", "--decoder", "fake", "--reconnect-window-secs", "0"],
                            text=True, capture_output=True, timeout=15,
                        )
                        self.assertNotEqual(denied.returncode, 0, f"previous host must deny Desktop after {preset} rollback")
                    finally:
                        old_host.terminate()
                        old_host.wait(timeout=5)
            self.assertTrue(host_id)


class NetworkSetup(unittest.TestCase):
    def test_idle_tailscale_is_not_ready_even_when_it_lists_peers(self):
        with tempfile.TemporaryDirectory() as tmp:
            tool = Path(tmp) / "tailscale"
            for backend, expected in (("NeedsLogin", "needs_login"), ("Stopped", "stopped"),
                                      ("NeedsMachineAuth", "needs_approval"),
                                      ("Running", "available")):
                tool.write_text("#!/bin/sh\necho '" + json.dumps({"BackendState": backend, "Peer": {}}) + "'\n")
                tool.chmod(0o700)
                raw = subprocess.check_output(
                    [CLI, "status", "--json", "--config-dir", tmp], env=dict(os.environ, PATH=tmp)
                )
                status = json.loads(raw)["tailscale"]
                self.assertEqual(status["status"], expected)
                self.assertEqual(status["available"], backend == "Running")
