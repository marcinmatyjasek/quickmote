"""Unit tests for Quickmote's Linux desktop application core (zero-GTK stdlib)."""

from __future__ import annotations

import io
import json
from unittest.mock import patch
import os
from pathlib import Path
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest

import app_core


from app_core import (
    AppCliConfig,
    AppCoreError,
    AppLocalization,
    AppSettings,
    CliCommandBuilder,
    DeviceEntry,
    DiagnosticsSnapshot,
    HostEvent,
    ManagedProcessTracker,
    PairAcceptResult,
    PairChallengeView,
    PairRemoteResult,
    QrPairingInfo,
    StatusSnapshot,
    TailscaleSummary,
    build_child_env,
    is_loopback_address,
    load_settings,
    normalize_remote_address,
    parse_app_cli_args,
    parse_devices_json,
    parse_diagnostics_json,
    parse_host_event_line,
    parse_pair_accept_json,
    parse_pair_challenge_json,
    parse_pair_remote_json,
    parse_qr_pairing_uri,
    parse_status_json,
    resolve_quickmote_binary,
    run_self_test,
    save_settings,
    split_and_filter_devices,
    terminate_process_gracefully,
)


def _sample_tailnet_addr(host_octet: int = 20, port: int = 4433) -> str:
    """Dynamically constructs a synthetic CGNAT address for offline tests."""
    return f"{100}.{64}.10.{host_octet}:{port}"


SAMPLE_FP_PLAIN = "0123456789abcdef" * 4
SAMPLE_FP_COLON = ":".join(
    SAMPLE_FP_PLAIN[i : i + 2].upper() for i in range(0, len(SAMPLE_FP_PLAIN), 2)
)


class TestDeviceParsers(unittest.TestCase):
    """Tests for DeviceEntry, devices JSON parsing, and Favorites/Other filtering."""

    def test_parse_devices_json_full_payload(self) -> None:
        addr_mac = _sample_tailnet_addr(12, 4433)
        addr_linux = _sample_tailnet_addr(34, 4433)
        payload = {
            "schema_version": 1,
            "command": "devices",
            "action": "list",
            "count": 2,
            "devices": [
                {
                    "device_id": "qm-mac-01",
                    "name": "Mac Studio",
                    "address": addr_mac,
                    "paired": True,
                    "favorite": True,
                    "online": True,
                    "connection_type": "direct",
                    "permissions": "view,control,clipboard",
                    "can_connect": True,
                    "can_wake": False,
                },
                {
                    "device_id": "qm-ubu-02",
                    "name": "Ubuntu Lab",
                    "address": addr_linux,
                    "paired": False,
                    "favorite": False,
                    "online": False,
                    "connection_type": "relayed",
                    "permissions": None,
                    "can_connect": False,
                    "can_wake": False,
                },
            ],
        }

        devices = parse_devices_json(json.dumps(payload))
        self.assertEqual(len(devices), 2)

        mac = devices[0]
        self.assertIsInstance(mac, DeviceEntry)
        self.assertEqual(mac.device_id, "qm-mac-01")
        self.assertEqual(mac.name, "Mac Studio")
        self.assertEqual(mac.address, addr_mac)
        self.assertTrue(mac.paired)
        self.assertTrue(mac.favorite)
        self.assertTrue(mac.online)
        self.assertEqual(mac.connection_type, "direct")
        self.assertEqual(mac.permissions, "view,control,clipboard")
        self.assertEqual(mac.permission_set(), frozenset({"view", "control", "clipboard"}))
        self.assertTrue(mac.has_permission("control"))
        self.assertTrue(mac.can_connect)
        self.assertFalse(mac.can_wake)

        ubu = devices[1]
        self.assertIsNone(ubu.permissions)
        self.assertEqual(ubu.permission_set(), frozenset())
        self.assertFalse(ubu.has_permission("view"))

    def test_parse_devices_json_rejects_malformed_input(self) -> None:
        with self.assertRaises(AppCoreError):
            parse_devices_json("{not valid json")
        with self.assertRaises(AppCoreError):
            parse_devices_json(json.dumps({"devices": "not-a-list"}))
        with self.assertRaises(AppCoreError):
            parse_devices_json(json.dumps({"devices": [{"device_id": 123}]}))

    def test_split_and_filter_devices(self) -> None:
        addr_a = _sample_tailnet_addr(1, 4433)
        addr_b = _sample_tailnet_addr(2, 4433)
        addr_c = _sample_tailnet_addr(3, 4433)
        entries = [
            DeviceEntry("id-1", "MacBook Pro", addr_a, True, True, True, "direct", "view,control", True, False),
            DeviceEntry("id-2", "Workstation", addr_b, True, False, True, "relayed", "view", True, False),
            DeviceEntry("id-3", "Media Mac", addr_c, False, False, False, "manual", None, False, False),
        ]

        favs, others = split_and_filter_devices(entries, "")
        self.assertEqual([d.device_id for d in favs], ["id-1"])
        self.assertEqual([d.device_id for d in others], ["id-2", "id-3"])

        favs_mac, others_mac = split_and_filter_devices(entries, "mac")
        self.assertEqual([d.device_id for d in favs_mac], ["id-1"])
        self.assertEqual([d.device_id for d in others_mac], ["id-3"])

        favs_rel, others_rel = split_and_filter_devices(entries, "RELAYED")
        self.assertEqual(favs_rel, [])
        self.assertEqual([d.device_id for d in others_rel], ["id-2"])

    def test_device_filters_preserve_live_sessions_and_search_fields(self) -> None:
        live = DeviceEntry(
            "test", "Łódź", "192.0.2.1:4433", True, True, False, "relayed", "view", True, False
        )
        online = DeviceEntry(
            "online", "Laptop", None, False, False, True, "direct", None, False, False
        )
        entries = [online, live]
        self.assertEqual(split_and_filter_devices(entries, online_only=True), ([], [online]))
        self.assertEqual(
            split_and_filter_devices(entries, online_only=True, active_ids={"test"}),
            ([live], [online]),
        )
        for needle in (" łÓDŹ ", "TEST", "192.0.2.", "RELAYED", "VIEW"):
            self.assertEqual(split_and_filter_devices(entries, needle), ([live], []))
        self.assertEqual(split_and_filter_devices(entries, "missing"), ([], []))
        self.assertEqual(split_and_filter_devices(entries, "  "), ([live], [online]))


class TestStatusPairAndDiagnosticsParsers(unittest.TestCase):
    """Tests for StatusSnapshot, PairChallengeView, PairAcceptResult, and DiagnosticsSnapshot."""

    def test_parse_status_json_initialized_and_uninitialized(self) -> None:
        raw_init = json.dumps(
            {
                "schema_version": 1,
                "command": "status",
                "device_id": "qm-dev-abc",
                "fingerprint": SAMPLE_FP_COLON,
                "storage_mode": "persistent",
                "paired_devices_active": 3,
                "active_sessions": 1,
                "tailscale": {
                    "available": True,
                    "status": "available",
                    "peer_count": 4,
                    "online_peers": 2,
                    "direct_peers": 2,
                    "relayed_peers": 0,
                },
            }
        )
        status = parse_status_json(raw_init)
        self.assertIsInstance(status, StatusSnapshot)
        self.assertEqual(status.device_id, "qm-dev-abc")
        self.assertEqual(status.fingerprint, SAMPLE_FP_COLON)
        self.assertEqual(status.storage_mode, "persistent")
        self.assertEqual(status.paired_devices_active, 3)
        self.assertEqual(status.active_sessions, 1)
        self.assertIsInstance(status.tailscale, TailscaleSummary)
        self.assertTrue(status.tailscale.available)
        self.assertEqual(status.tailscale.online_peers, 2)

        raw_uninit = json.dumps(
            {
                "schema_version": 1,
                "command": "status",
                "device_id": None,
                "fingerprint": None,
                "storage_mode": "portable",
                "paired_devices_active": 0,
                "active_sessions": 0,
                "tailscale": {
                    "available": False,
                    "status": "unavailable",
                    "peer_count": 0,
                    "online_peers": 0,
                    "direct_peers": 0,
                    "relayed_peers": 0,
                },
            }
        )
        status_uninit = parse_status_json(raw_uninit)
        self.assertIsNone(status_uninit.device_id)
        self.assertIsNone(status_uninit.fingerprint)
        self.assertEqual(status_uninit.storage_mode, "portable")
        self.assertFalse(status_uninit.tailscale.available)

    def test_parse_pair_challenge_and_accept_json(self) -> None:
        addr = _sample_tailnet_addr(44, 4433)
        qr_uri = f"quickmote://pair?host=qm-host-1&fp={SAMPLE_FP_PLAIN}&code=ABCD-EFGH&addr={addr}&name=Ubuntu%20Desk"
        challenge = parse_pair_challenge_json(
            json.dumps(
                {
                    "schema_version": 1,
                    "command": "pair",
                    "action": "generate",
                    "portable": False,
                    "host_device_id": "qm-host-1",
                    "host_name": "Ubuntu Desk",
                    "host_fingerprint": SAMPLE_FP_COLON,
                    "code": "ABCD-EFGH",
                    "qr_uri": qr_uri,
                    "ttl_secs": 300,
                    "expires_at_secs": 1700000300,
                }
            )
        )
        self.assertIsInstance(challenge, PairChallengeView)
        self.assertEqual(challenge.code, "ABCD-EFGH")
        self.assertEqual(challenge.ttl_secs, 300)
        self.assertEqual(challenge.remaining_secs(now_secs=1700000100), 200)
        self.assertEqual(challenge.remaining_secs(now_secs=1700000999), 0)

        accepted = parse_pair_accept_json(
            json.dumps(
                {
                    "schema_version": 1,
                    "command": "pair",
                    "action": "accept",
                    "paired": True,
                    "confirmation_code": "482910",
                    "peer_device_id": "qm-peer-9",
                    "peer_name": "Mac Client",
                    "peer_fingerprint": SAMPLE_FP_COLON,
                    "permissions": "view,control,clipboard",
                }
            )
        )
        self.assertIsInstance(accepted, PairAcceptResult)
        self.assertTrue(accepted.paired)
        self.assertEqual(accepted.confirmation_code, "482910")
        self.assertEqual(accepted.peer_name, "Mac Client")

    def test_parse_pair_remote_json(self) -> None:
        addr = _sample_tailnet_addr(55, 4433)
        res = parse_pair_remote_json(
            json.dumps(
                {
                    "schema_version": 1,
                    "command": "pair",
                    "action": "remote",
                    "paired": True,
                    "host_device_id": "qm-host-55",
                    "host_name": "Mac Studio",
                    "host_fingerprint": SAMPLE_FP_COLON,
                    "address": addr,
                    "permissions": "view,control,clipboard",
                }
            )
        )
        self.assertIsInstance(res, PairRemoteResult)
        self.assertTrue(res.paired)
        self.assertEqual(res.host_device_id, "qm-host-55")
        self.assertEqual(res.host_name, "Mac Studio")
        self.assertEqual(res.host_fingerprint, SAMPLE_FP_COLON)
        self.assertEqual(res.address, addr)
        self.assertEqual(res.permissions, "view,control,clipboard")

        with self.assertRaises(AppCoreError):
            parse_pair_remote_json("{bad json")

    def test_parse_diagnostics_json(self) -> None:
        diag = parse_diagnostics_json(
            json.dumps(
                {
                    "schema_version": 1,
                    "command": "diagnostics",
                    "platform": "linux-x86_64",
                    "encoder_capabilities": ["h264_vaapi", "libx264"],
                    "decoder_capabilities": ["h264_vaapi", "software"],
                    "tailscale": {
                        "available": True,
                        "status": "available",
                        "peer_count": 3,
                        "online_peers": 2,
                        "direct_peers": 1,
                        "relayed_peers": 1,
                    },
                    "process_rss_mb": 24.5,
                    "binary_size_mb": 12.75,
                    "paired_devices_active": 2,
                }
            )
        )
        self.assertIsInstance(diag, DiagnosticsSnapshot)
        self.assertEqual(diag.platform, "linux-x86_64")
        self.assertEqual(diag.encoder_capabilities, ("h264_vaapi", "libx264"))
        self.assertEqual(diag.decoder_capabilities, ("h264_vaapi", "software"))
        self.assertAlmostEqual(diag.process_rss_mb or 0.0, 24.5)
        self.assertAlmostEqual(diag.binary_size_mb, 12.75)
        self.assertEqual(diag.paired_devices_active, 2)


class TestQrPairingUriParser(unittest.TestCase):
    """Tests for quickmote://pair?... QR URI parsing."""

    def test_parse_valid_qr_pairing_uri_with_encoded_name(self) -> None:
        addr = _sample_tailnet_addr(55, 4433)
        uri = (
            f"quickmote://pair?host=qm-mac-host&fp={SAMPLE_FP_PLAIN}"
            f"&code=WXYZ-2345&addr={addr.replace(':', '%3A')}&name=Marcin%20MacBook%20Pro"
        )
        parsed = parse_qr_pairing_uri(uri)
        self.assertIsInstance(parsed, QrPairingInfo)
        self.assertEqual(parsed.host_device_id, "qm-mac-host")
        self.assertEqual(parsed.host_fingerprint, SAMPLE_FP_PLAIN)
        self.assertEqual(parsed.code, "WXYZ-2345")
        self.assertEqual(parsed.host_addr, addr)
        self.assertEqual(parsed.host_name, "Marcin MacBook Pro")

    def test_parse_valid_qr_pairing_uri_without_name_and_with_colon_fp(self) -> None:
        uri = (
            f"  quickmote://pair?host=dev-1&fp={SAMPLE_FP_COLON}"
            "&code=2345-6789&addr=127.0.0.1%3A4433  "
        )
        parsed = parse_qr_pairing_uri(uri)
        self.assertIsNone(parsed.host_name)
        self.assertEqual(parsed.host_addr, "127.0.0.1:4433")
        self.assertEqual(parsed.host_fingerprint, SAMPLE_FP_COLON)

    def test_parse_qr_pairing_uri_rejects_invalid_inputs(self) -> None:
        for bad in (
            "",
            "https://example.com/pair?host=a&fp=b&code=c&addr=d",
            "quickmote://pair?host=a&code=2345-6789&addr=127.0.0.1:4433",  # missing fp
            f"quickmote://pair?host=a&fp=deadbeef&code=2345-6789&addr=127.0.0.1:4433",  # bad fp len
            f"quickmote://pair?host=a&fp={SAMPLE_FP_PLAIN}&addr=127.0.0.1:4433",  # missing code
            f"quickmote://pair?host=a&fp={SAMPLE_FP_PLAIN}&code=2345-6789",  # missing addr
            "quickmote://pair?malformed_pair_without_equals",
        ):
            with self.subTest(bad=bad):
                with self.assertRaises(AppCoreError):
                    parse_qr_pairing_uri(bad)


class TestHostEventParser(unittest.TestCase):
    """Tests for QUICKMOTE_HOST_EVENT stderr line parsing."""

    def test_parse_all_host_events(self) -> None:
        ev_ready = parse_host_event_line(
            f"QUICKMOTE_HOST_EVENT ready port=4433 fingerprint={SAMPLE_FP_COLON}\n"
        )
        self.assertEqual(
            ev_ready,
            HostEvent(kind="ready", port=4433, fingerprint=SAMPLE_FP_COLON),
        )

        self.assertEqual(
            parse_host_event_line("QUICKMOTE_HOST_EVENT connected"),
            HostEvent(kind="connected"),
        )
        self.assertEqual(
            parse_host_event_line(
                "QUICKMOTE_HOST_EVENT connected pipeline=direct-gst:nvenc-cuda codec=hevc resolution=5120x1440 hw=true"
            ),
            HostEvent(kind="connected"),
        )
        self.assertEqual(
            parse_host_event_line("QUICKMOTE_HOST_EVENT disconnected"),
            HostEvent(kind="disconnected"),
        )
        self.assertEqual(
            parse_host_event_line(
                "QUICKMOTE_HOST_EVENT rejected reason=access denied: revoked peer"
            ),
            HostEvent(kind="rejected", reason="access denied: revoked peer"),
        )
        self.assertEqual(
            parse_host_event_line("QUICKMOTE_HOST_EVENT paired peer=MacBook Pro\n"),
            HostEvent(kind="paired", detail="MacBook Pro"),
        )
        self.assertEqual(
            parse_host_event_line("QUICKMOTE_HOST_EVENT paired peer=ubuntu-client"),
            HostEvent(kind="paired", detail="ubuntu-client"),
        )
        self.assertEqual(
            parse_host_event_line("QUICKMOTE_HOST_EVENT paired peer="),
            HostEvent(kind="paired", detail=None),
        )
        self.assertEqual(
            parse_host_event_line("QUICKMOTE_HOST_EVENT paired"),
            HostEvent(kind="paired", detail=None),
        )

    def test_ignores_non_event_stderr_lines(self) -> None:
        self.assertIsNone(parse_host_event_line("Listening on port 4433"))
        self.assertIsNone(parse_host_event_line(""))
        self.assertIsNone(parse_host_event_line("QUICKMOTE_HOST_EVENT unknown_event"))


class TestAppSettingsPersistence(unittest.TestCase):
    """Tests for AppSettings serialization, 0600 file permissions, and portable mode."""

    def test_gesture_capture_defaults_on_and_respects_saved_choice(self) -> None:
        self.assertTrue(AppSettings().capture_gestures)
        self.assertTrue(AppSettings.from_dict({}).capture_gestures)
        self.assertTrue(AppSettings.from_dict({"capture_gestures": "invalid"}).capture_gestures)
        with tempfile.TemporaryDirectory() as tmp:
            for enabled in (False, True):
                save_settings(AppSettings(capture_gestures=enabled), config_dir=Path(tmp))
                self.assertIs(load_settings(config_dir=Path(tmp)).capture_gestures, enabled)

    def test_save_and_load_settings_with_0600_permissions(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg_dir = Path(tmp) / "quickmote-cfg"
            settings = AppSettings(
                lang="pl",
                host_port=4444,
                cursor_mode="embedded",
                input_mode="physical",
                portable=False,
                allow_loopback=True,
                host_fps=60,
                reconnect_window_secs=120,
            )
            saved_path = save_settings(settings, config_dir=cfg_dir)
            self.assertIsNotNone(saved_path)
            assert saved_path is not None
            self.assertEqual(saved_path, cfg_dir / "gui-settings.json")
            self.assertTrue(saved_path.is_file())

            mode = stat.S_IMODE(os.stat(saved_path).st_mode)
            self.assertEqual(mode, 0o600)

            loaded = load_settings(config_dir=cfg_dir)
            self.assertEqual(loaded, settings)

    def test_portable_mode_writes_zero_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg_dir = Path(tmp) / "should-not-exist"
            settings = AppSettings(lang="pl", portable=True)
            saved_path = save_settings(settings, config_dir=cfg_dir)
            self.assertIsNone(saved_path)
            self.assertFalse(cfg_dir.exists())

            # Also when explicit portable=True override is passed even if settings.portable is False
            saved_override = save_settings(
                AppSettings(lang="en", portable=False),
                config_dir=cfg_dir,
                portable=True,
            )
            self.assertIsNone(saved_override)
            self.assertFalse(cfg_dir.exists())

    def test_load_settings_returns_defaults_on_missing_or_corrupt_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg_dir = Path(tmp)
            self.assertEqual(load_settings(config_dir=cfg_dir), AppSettings())

            (cfg_dir / "gui-settings.json").write_text("{corrupt", encoding="utf-8")
            self.assertEqual(load_settings(config_dir=cfg_dir), AppSettings())

    def test_settings_quality_profile_resolution_scale_and_bitrate_persistence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg_dir = Path(tmp) / "qm-m7-cfg"

            # Legacy JSON without quality_profile / resolution_scale / max_bitrate_kbps loads cleanly
            cfg_dir.mkdir(parents=True, exist_ok=True)
            legacy_json = {
                "lang": "pl",
                "host_port": 4433,
                "cursor_mode": "local",
                "input_mode": "auto-translate",
                "portable": False,
                "allow_loopback": False,
                "host_fps": 60,
                "reconnect_window_secs": 120,
            }
            (cfg_dir / "gui-settings.json").write_text(
                json.dumps(legacy_json), encoding="utf-8"
            )
            loaded_legacy = load_settings(config_dir=cfg_dir)
            self.assertEqual(loaded_legacy.lang, "pl")
            self.assertEqual(loaded_legacy.quality_profile, "auto")
            self.assertEqual(loaded_legacy.resolution_scale, "auto")
            self.assertIsNone(loaded_legacy.max_bitrate_kbps)

            # Invalid values fall back to safe defaults
            invalid_settings = AppSettings.from_dict(
                {
                    "quality_profile": "turbo-invalid",
                    "resolution_scale": "200",
                    "max_bitrate_kbps": -500,
                }
            )
            self.assertEqual(invalid_settings.quality_profile, "auto")
            self.assertEqual(invalid_settings.resolution_scale, "auto")
            self.assertIsNone(invalid_settings.max_bitrate_kbps)

            bool_bitrate = AppSettings.from_dict({"max_bitrate_kbps": True})
            self.assertIsNone(bool_bitrate.max_bitrate_kbps)

            # Round-trip save & load with valid M7 settings
            custom = AppSettings(
                lang="en",
                host_port=4455,
                cursor_mode="embedded",
                input_mode="physical",
                portable=False,
                allow_loopback=True,
                host_fps=60,
                reconnect_window_secs=120,
                quality_profile="coding",
                resolution_scale="75",
                max_bitrate_kbps=25000,
            )
            save_settings(custom, config_dir=cfg_dir)
            reloaded = load_settings(config_dir=cfg_dir)
            self.assertEqual(reloaded, custom)


class TestAppLocalization(unittest.TestCase):
    """Tests for complete English and Polish UI string dictionaries."""

    def test_login_settings_failure_explains_retry(self):
        for lang, action in (("en", "try again"), ("pl", "spróbuj ponownie")):
            self.assertIn(action, AppLocalization.for_language(lang).t("loginFailed"))

    def test_missing_engine_offers_package_repair(self):
        for lang, action in (("en", "Reinstall Quickmote"), ("pl", "Zainstaluj Quickmote ponownie")):
            message = AppLocalization.for_language(lang).t("status_bar_binary_missing")
            self.assertIn(action, message)
            self.assertNotIn("cargo", message)

    def test_en_and_pl_have_identical_non_empty_keys(self) -> None:
        en = AppLocalization.for_language("en")
        pl = AppLocalization.for_language("pl")

        self.assertEqual(en.lang, "en")
        self.assertEqual(pl.lang, "pl")
        self.assertEqual(set(en.strings.keys()), set(pl.strings.keys()))
        self.assertGreaterEqual(len(en.strings), 60)

        for key in en.strings:
            self.assertTrue(en.strings[key].strip(), f"Empty EN string for {key}")
            self.assertTrue(pl.strings[key].strip(), f"Empty PL string for {key}")

        # Verify distinct Polish localization for key labels
        self.assertNotEqual(en.t("tab_devices"), pl.t("tab_devices"))
        self.assertNotEqual(en.t("tab_settings"), pl.t("tab_settings"))
        self.assertNotEqual(en.t("btn_connect"), pl.t("btn_connect"))
        self.assertNotEqual(en.t("wake_planned_tooltip"), pl.t("wake_planned_tooltip"))

        # Verify 1-step pairing and paired host event EN/PL strings
        self.assertEqual(en.t("btn_pair_device"), "Pair")
        self.assertEqual(pl.t("btn_pair_device"), "Paruj")
        self.assertEqual(en.t("host_event_paired_generic"), "Paired new client")
        self.assertEqual(pl.t("host_event_paired_generic"), "Sparowano nowego klienta")
        self.assertIn("Paired new client", en.t("host_event_paired", peer="Mac"))
        self.assertIn("Mac", en.t("host_event_paired", peer="Mac"))
        self.assertIn("Sparowano nowego klienta", pl.t("host_event_paired", peer="Mac"))
        self.assertIn("Mac", pl.t("host_event_paired", peer="Mac"))
        self.assertIn("Mac", en.t("dialog_pair_remote_instructions", name="Mac"))
        self.assertIn("Mac", pl.t("dialog_pair_remote_instructions", name="Mac"))
        self.assertTrue(en.t("dialog_pair_remote_code_placeholder").strip())
        self.assertTrue(pl.t("dialog_pair_remote_code_placeholder").strip())

    def test_unknown_language_falls_back_to_english(self) -> None:
        loc = AppLocalization.for_language("de")
        self.assertEqual(loc.lang, "en")


class TestCliCommandBuilderAndBinaryResolver(unittest.TestCase):
    """Tests for quickmote-cli binary resolution and exact CLI command construction."""

    def test_resolve_quickmote_binary_precedence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            rel_bin = repo / "target" / "release" / "quickmote-cli"
            dbg_bin = repo / "target" / "debug" / "quickmote-cli"
            env_bin = Path(tmp) / "custom-quickmote-cli"
            path_bin = Path(tmp) / "path-quickmote-cli"

            for p in (rel_bin, dbg_bin, env_bin, path_bin):
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("#!/bin/sh\n", encoding="utf-8")
                os.chmod(p, 0o755)

            # 1. QUICKMOTE_BIN wins
            self.assertEqual(
                resolve_quickmote_binary(
                    env={"QUICKMOTE_BIN": str(env_bin)},
                    repo_root=repo,
                    which_fn=lambda _: str(path_bin),
                ),
                env_bin,
            )

            # 2. release wins over debug & PATH
            self.assertEqual(
                resolve_quickmote_binary(
                    env={},
                    repo_root=repo,
                    which_fn=lambda _: str(path_bin),
                ),
                rel_bin,
            )

            # 3. debug wins over PATH when release missing
            rel_bin.unlink()
            self.assertEqual(
                resolve_quickmote_binary(
                    env={},
                    repo_root=repo,
                    which_fn=lambda _: str(path_bin),
                ),
                dbg_bin,
            )

            # 4. PATH fallback
            dbg_bin.unlink()
            self.assertEqual(
                resolve_quickmote_binary(
                    env={},
                    repo_root=repo,
                    which_fn=lambda _: str(path_bin),
                ),
                path_bin,
            )

            # 5. None if unavailable everywhere
            self.assertIsNone(
                resolve_quickmote_binary(env={}, repo_root=repo, which_fn=lambda _: None)
            )

    def test_is_loopback_address(self) -> None:
        self.assertTrue(is_loopback_address("127.0.0.1:4433"))
        self.assertTrue(is_loopback_address("[::1]:4433"))
        self.assertTrue(is_loopback_address("::1"))
        self.assertTrue(is_loopback_address("localhost:4433"))
        self.assertFalse(is_loopback_address(_sample_tailnet_addr(10, 4433)))
        self.assertFalse(is_loopback_address("192.0.2.10:4433"))

    def test_normalize_remote_address(self) -> None:
        bare_tailnet = f"{100}.{64}.10.22"
        self.assertEqual(normalize_remote_address(bare_tailnet), f"{bare_tailnet}:4433")
        self.assertEqual(normalize_remote_address(f"{bare_tailnet}:5555"), f"{bare_tailnet}:5555")
        self.assertEqual(normalize_remote_address("127.0.0.1"), "127.0.0.1:4433")
        self.assertEqual(normalize_remote_address("::1"), "[::1]:4433")
        self.assertEqual(normalize_remote_address("[::1]"), "[::1]:4433")
        self.assertEqual(normalize_remote_address("[::1]:5432"), "[::1]:5432")
        self.assertEqual(normalize_remote_address("localhost"), "localhost:4433")
        self.assertEqual(normalize_remote_address(""), "")

    def test_command_builder_pair_remote(self) -> None:
        bare_tailnet = f"{100}.{64}.10.88"
        addr_with_port = _sample_tailnet_addr(88, 5443)
        builder = CliCommandBuilder(
            binary="/opt/quickmote-cli",
            config_dir="/tmp/qm-cfg",
            viewer_bin="/opt/quickmote_linux_viewer.py",
        )

        # Bare Tailscale IP auto-appends :4433 and does not include --allow-loopback
        self.assertEqual(
            builder.pair_remote(remote_address=bare_tailnet, code="ABCD-EFGH"),
            [
                "/opt/quickmote-cli",
                "pair",
                "--remote",
                f"{bare_tailnet}:4433",
                "--code",
                "ABCD-EFGH",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )

        # Full options with custom port and explicit allow_loopback=True
        self.assertEqual(
            builder.pair_remote(
                remote_address=addr_with_port,
                code=" WXYZ-2345 ",
                client_name="Ubuntu Laptop",
                peer_name="Mac Studio",
                expected_fingerprint=SAMPLE_FP_PLAIN,
                favorite=True,
                allow_loopback=True,
            ),
            [
                "/opt/quickmote-cli",
                "pair",
                "--remote",
                addr_with_port,
                "--code",
                "WXYZ-2345",
                "--name",
                "Ubuntu Laptop",
                "--peer-name",
                "Mac Studio",
                "--fingerprint",
                SAMPLE_FP_PLAIN,
                "--favorite",
                "--allow-loopback",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )

        # Loopback IPv4 without port auto-appends :4433 and --allow-loopback
        loop_v4 = builder.pair_remote(remote_address="127.0.0.1", code="1234-5678")
        self.assertIn("127.0.0.1:4433", loop_v4)
        self.assertIn("--allow-loopback", loop_v4)

        # Loopback IPv6 without port auto-brackets and appends :4433 and --allow-loopback
        loop_v6 = builder.pair_remote(remote_address="::1", code="1234-5678")
        self.assertIn("[::1]:4433", loop_v6)
        self.assertIn("--allow-loopback", loop_v6)

    def test_command_builder_all_subcommands(self) -> None:
        addr = _sample_tailnet_addr(77, 4433)
        builder = CliCommandBuilder(
            binary="/opt/quickmote-cli",
            config_dir="/tmp/qm-cfg",
            viewer_bin="/opt/quickmote_linux_viewer.py",
        )

        self.assertEqual(
            builder.devices_list_cmd(),
            ["/opt/quickmote-cli", "devices", "--config-dir", "/tmp/qm-cfg", "--json"],
        )
        self.assertEqual(
            builder.devices_add_cmd(
                name="Mac Host",
                addr=addr,
                fingerprint=SAMPLE_FP_PLAIN,
                permissions=["view", "control", "clipboard"],
                favorite=True,
            ),
            [
                "/opt/quickmote-cli",
                "devices",
                "--add",
                "Mac Host",
                "--addr",
                addr,
                "--fingerprint",
                SAMPLE_FP_PLAIN,
                "--permissions",
                "view,control,clipboard",
                "--favorite",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.devices_set_permissions_cmd("dev-1", ["view", "clipboard"]),
            [
                "/opt/quickmote-cli",
                "devices",
                "--set-permissions",
                "dev-1",
                "view,clipboard",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.devices_set_favorite_cmd("dev-1", True),
            [
                "/opt/quickmote-cli",
                "devices",
                "--favorite-set",
                "dev-1",
                "true",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.devices_revoke_cmd("dev-1"),
            [
                "/opt/quickmote-cli",
                "devices",
                "--revoke",
                "dev-1",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.pair_generate_cmd(
                host_name="Ubuntu Desk",
                addr=addr,
                ttl_secs=300,
                portable=True,
            ),
            [
                "/opt/quickmote-cli",
                "pair",
                "--name",
                "Ubuntu Desk",
                "--addr",
                addr,
                "--ttl-secs",
                "300",
                "--portable",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.pair_accept_cmd(
                code="ABCD-EFGH",
                peer_name="Mac Client",
                peer_fingerprint=SAMPLE_FP_COLON,
                permissions="view,control,clipboard",
            ),
            [
                "/opt/quickmote-cli",
                "pair",
                "--accept-code",
                "ABCD-EFGH",
                "--peer-name",
                "Mac Client",
                "--peer-fingerprint",
                SAMPLE_FP_COLON,
                "--permissions",
                "view,control,clipboard",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.status_cmd(portable=True),
            [
                "/opt/quickmote-cli",
                "status",
                "--portable",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )
        self.assertEqual(
            builder.diagnostics_cmd(),
            ["/opt/quickmote-cli", "diagnostics", "--config-dir", "/tmp/qm-cfg", "--json"],
        )

        # Host command on tailnet address (no --allow-loopback)
        self.assertEqual(
            builder.host_cmd(bind_addr=addr, cursor_mode="local", fps=60),
            [
                "/opt/quickmote-cli",
                "host",
                "--bind",
                addr,
                "--require-trust",
                "--serve",
                "--source",
                "wayland",
                "--unattended",
                "--input",
                "auto",
                "--encoder",
                "auto",
                "--cursor",
                "local",
                "--fps",
                "60",
                "--config-dir",
                "/tmp/qm-cfg",
            ],
        )

        # Host command on loopback automatically adds --allow-loopback and omits
        # hardcoded --width/--height/--bitrate-kbps so the host uses native display resolution.
        host_loop = builder.host_cmd(
            bind_addr="127.0.0.1:4433", cursor_mode="embedded", fps=60
        )
        self.assertIn("--allow-loopback", host_loop)
        self.assertIn("embedded", host_loop)
        self.assertNotIn("--width", host_loop)
        self.assertNotIn("--height", host_loop)
        self.assertNotIn("--bitrate-kbps", host_loop)

        # Explicit resolution and bitrate overrides are forwarded cleanly when provided.
        host_custom = builder.host_cmd(
            bind_addr="127.0.0.1:4433",
            cursor_mode="local",
            fps=60,
            width=3840,
            height=1080,
            bitrate_kbps=36000,
        )
        self.assertIn("--width", host_custom)
        self.assertIn("3840", host_custom)
        self.assertIn("--height", host_custom)
        self.assertIn("1080", host_custom)
        self.assertIn("--bitrate-kbps", host_custom)
        self.assertIn("36000", host_custom)
        self.assertNotIn("--quality-profile", host_custom)
        self.assertNotIn("--resolution-scale", host_custom)

        # Non-default quality_profile and resolution_scale are forwarded; defaults are omitted.
        host_m7 = builder.host_cmd(
            bind_addr=addr,
            cursor_mode="local",
            fps=60,
            bitrate_kbps=18000,
            quality_profile="ultra-low-latency",
            resolution_scale="75",
        )
        self.assertIn("--bitrate-kbps", host_m7)
        self.assertIn("18000", host_m7)
        self.assertIn("--quality-profile", host_m7)
        self.assertEqual(host_m7[host_m7.index("--quality-profile") + 1], "ultra-low-latency")
        self.assertIn("--resolution-scale", host_m7)
        self.assertEqual(host_m7[host_m7.index("--resolution-scale") + 1], "75")

        host_defaults = builder.host_cmd(
            bind_addr=addr,
            quality_profile="auto",
            resolution_scale="auto",
            bitrate_kbps=None,
        )
        self.assertNotIn("--quality-profile", host_defaults)
        self.assertNotIn("--resolution-scale", host_defaults)
        self.assertNotIn("--bitrate-kbps", host_defaults)

        # Connect command
        self.assertEqual(
            builder.connect_cmd(
                target="Mac Studio",
                lang="pl",
                input_mode="auto-translate",
                reconnect_window_secs=120,
                portable=True,
                remember_pairing=True,
                allow_loopback=True,
            ),
            [
                "/opt/quickmote-cli",
                "connect",
                "Mac Studio",
                "--render",
                "linux-window",
                "--viewer-bin",
                "/opt/quickmote_linux_viewer.py",
                "--lang",
                "pl",
                "--input-mode",
                "auto-translate",
                "--reconnect-window-secs",
                "120",
                "--portable",
                "--remember-pairing",
                "--allow-loopback",
                "--config-dir",
                "/tmp/qm-cfg",
            ],
        )

        # Disconnect command
        self.assertEqual(
            builder.disconnect_cmd("Mac Studio"),
            [
                "/opt/quickmote-cli",
                "disconnect",
                "Mac Studio",
                "--config-dir",
                "/tmp/qm-cfg",
                "--json",
            ],
        )

    def test_connect_cmd_preferred_display_size(self) -> None:
        builder = CliCommandBuilder(
            binary="/opt/quickmote-cli",
            config_dir="/tmp/qm-cfg",
            viewer_bin="/opt/quickmote_linux_viewer.py",
        )

        # Both positive dimensions are forwarded as --preferred-width and --preferred-height
        with_size = builder.connect_cmd(
            target="Mac Studio",
            preferred_width=1920,
            preferred_height=1200,
        )
        self.assertIn("--preferred-width", with_size)
        self.assertEqual(with_size[with_size.index("--preferred-width") + 1], "1920")
        self.assertIn("--preferred-height", with_size)
        self.assertEqual(with_size[with_size.index("--preferred-height") + 1], "1200")

        # Omitted when None, zero, negative, or only one dimension is provided
        for width, height in (
            (None, None),
            (0, 0),
            (0, 1080),
            (1920, 0),
            (-1920, 1080),
            (1920, -1080),
            (1920, None),
            (None, 1080),
            (True, 1080),
        ):
            with self.subTest(width=width, height=height):
                cmd = builder.connect_cmd(
                    target="Mac Studio",
                    preferred_width=width,
                    preferred_height=height,
                )
                self.assertNotIn("--preferred-width", cmd)
                self.assertNotIn("--preferred-height", cmd)


class TestAppCliAndSelfTest(unittest.TestCase):
    """Tests for CLI option parsing, core self-test, and zero-GTK app --self-test."""

    def test_parse_app_cli_args(self) -> None:
        cfg = parse_app_cli_args(
            ["--lang", "pl", "--self-test", "--config-dir", "/tmp/qm", "--portable"]
        )
        self.assertEqual(
            cfg,
            AppCliConfig(
                lang="pl",
                self_test=True,
                config_dir="/tmp/qm",
                portable=True,
            ),
        )

        default_cfg = parse_app_cli_args([])
        self.assertEqual(default_cfg, AppCliConfig())

    def test_run_self_test_returns_pass_summary(self) -> None:
        summary = run_self_test()
        self.assertIn("SELF_TEST_OK", summary)

    def test_app_core_has_zero_gtk_imports(self) -> None:
        self.assertNotIn("gi", sys.modules)
        self.assertIsNotNone(app_core)

    def test_linux_app_script_self_test_runs_without_gtk(self) -> None:
        app_script = Path(__file__).resolve().parent / "quickmote_linux_app.py"
        if not app_script.exists():
            self.fail(f"Expected GUI script at {app_script}")
        proc = subprocess.run(
            [sys.executable, str(app_script), "--self-test"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, f"stderr: {proc.stderr}")
        self.assertIn("SELF_TEST_OK", proc.stdout)

    def test_extract_error_message_preserves_full_multiline_stderr(self) -> None:
        import quickmote_linux_app

        proc = subprocess.CompletedProcess(
            args=["quickmote-cli", "host"],
            returncode=1,
            stdout="",
            stderr="Error: Wayland portal capture failed\nHint: grant ScreenCast permission\n",
        )
        msg = quickmote_linux_app._extract_error_message(proc)
        self.assertIn("Error: Wayland portal capture failed", msg)
        self.assertIn("Hint: grant ScreenCast permission", msg)

    def test_touchpad_diagnostics_strings_and_formatter_en_pl(self) -> None:
        import evdev_touchpad as ev

        disabled = ev.TouchpadCaptureStatus(mode="disabled")
        self.assertEqual(app_core.format_app_touchpad_status("en", disabled), "Off in preferences")
        self.assertEqual(app_core.format_app_touchpad_status("pl", disabled), "Wyłączone w preferencjach")
        self.assertEqual(
            app_core.AppLocalization.for_language("en").t("diag_touchpad_gestures"),
            "Trackpad Gestures",
        )
        self.assertEqual(
            app_core.AppLocalization.for_language("pl").t("diag_touchpad_gestures"),
            "Gesty gładzika",
        )

        perm = ev.TouchpadCaptureStatus(
            mode="permission-denied",
            needs_input_group=True,
            needs_uinput_access=True,
        )
        en_text = app_core.format_app_touchpad_status("en", perm)
        pl_text = app_core.format_app_touchpad_status("pl", perm)
        self.assertIn("usermod -aG input", en_text)
        self.assertIn("usermod -aG input", pl_text)
        self.assertIn("setup-linux-touchpad-udev.sh", en_text)
        self.assertIn("setup-linux-touchpad-udev.sh", pl_text)

        relogin = ev.TouchpadCaptureStatus(
            mode="permission-denied",
            needs_input_group=True,
            needs_uinput_access=False,
            in_input_group_pending_relogin=True,
        )
        self.assertIn("setup-linux-touchpad-udev.sh", app_core.format_app_touchpad_status("en", relogin))
        self.assertIn("setup-linux-touchpad-udev.sh", app_core.format_app_touchpad_status("pl", relogin))

        proxy = ev.TouchpadCaptureStatus(mode="uinput-proxy", device_name="ELAN Touchpad")
        self.assertIn("uinput-proxy", app_core.format_app_touchpad_status("en", proxy))
        self.assertIn("uinput-proxy", app_core.format_app_touchpad_status("pl", proxy))


class SessionProgressTests(unittest.TestCase):
    def test_setup_actions_for_login_and_stopped_are_distinct(self):
        loc = AppLocalization.for_language("en")
        self.assertIn("sign in", loc.t("loginHelp").lower())
        self.assertIn("connect", loc.t("connectHelp").lower())

    def test_invitation_starts_locked(self):
        args = CliCommandBuilder("quickmote-cli").pair_generate_cmd("Office", "192.0.2.1:4433", require_approval=True)
        self.assertIn("--require-approval", args)

    def test_wait_for_presentation_and_show_retry_window(self):
        parse = app_core.session_progress
        self.assertIsNone(parse("QUICKMOTE_CLIENT_EVENT negotiated input=true"))
        self.assertEqual(parse("QUICKMOTE_CLIENT_EVENT ready input=false"), ("viewOnly", None))
        self.assertEqual(parse("QUICKMOTE_CLIENT_EVENT ready input=true"), ("desktopReady", None))
        self.assertEqual(parse("QUICKMOTE_CLIENT_EVENT presented"), ("status_active", None))
        self.assertEqual(parse("QUICKMOTE_CLIENT_EVENT retry remaining_secs=17"), ("reconnecting", 17))
        self.assertIsNone(parse("QUICKMOTE_CLIENT_EVENT retry remaining_secs=-1"))


class NetworkSetupTests(unittest.TestCase):
    def test_connect_opens_only_the_official_login_and_handles_cancellation(self):
        login = "https://login.tailscale.com/a/example"
        opened = []
        with patch("subprocess.Popen") as start:
            process = start.return_value.__enter__.return_value
            process.stderr = io.StringIO(
                "https://login.tailscale.com.invalid/a/test\nhttps://example.org\n"
                f"\t{login}\n"
            )
            process.wait.return_value = 0
            self.assertTrue(app_core.connect_tailscale(opened.append))
            self.assertEqual(opened, [login])
            self.assertEqual(start.call_args.args[0],
                             ["/usr/bin/pkexec", "/usr/bin/tailscale", "up", "--timeout=2m"])
            process.stderr = io.StringIO("")
            process.wait.return_value = 126
            self.assertFalse(app_core.connect_tailscale(opened.append))
            self.assertEqual(opened, [login])

    def test_download_latest_stable_package_for_the_local_desktop(self):
        for distro, release, arch in (("ubuntu", "noble", "amd64"), ("debian", "bookworm", "arm64")):
            index = (
                f"Filename: pool/tailscale_1.100.2_{arch}.deb\n"
                f"Filename: pool/tailscale_1.99.1_{arch}.deb\n"
                "Filename: pool/tailscale_2.0.0_386.deb\n"
                "Filename: https://example.invalid/another.deb\n"
            )
            with patch("urllib.request.urlopen", return_value=io.BytesIO(index.encode())) as request:
                url = app_core.tailscale_download(distro, release, arch)
            root = f"https://pkgs.tailscale.com/stable/{distro}"
            self.assertEqual(request.call_args.args[0], f"{root}/dists/{release}/main/binary-{arch}/Packages")
            self.assertEqual(url, f"{root}/pool/tailscale_1.100.2_{arch}.deb")
        with patch("urllib.request.urlopen", side_effect=TimeoutError):
            self.assertEqual(app_core.tailscale_download("ubuntu", "noble", "amd64"),
                             "https://tailscale.com/download/linux")


class LoginSetupTests(unittest.TestCase):
    def test_explicit_login_sharing_can_be_removed(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            self.assertFalse(app_core.login_sharing(directory))
            app_core.set_login_sharing(directory, True)
            self.assertTrue(app_core.login_sharing(directory))
            entry = (directory / "quickmote.desktop").read_text()
            self.assertIn("Exec=/usr/bin/quickmote --share-at-login", entry)
            app_core.set_login_sharing(directory, False)
            self.assertFalse(app_core.login_sharing(directory))
            self.assertEqual(list(directory.iterdir()), [])


class PortableSessionTests(unittest.TestCase):
    def test_guest_pairing_keeps_the_pin_for_one_in_memory_session(self):
        from app_core import CliCommandBuilder
        cmd = CliCommandBuilder("quickmote-cli").connect_cmd(
            "192.0.2.1:4433", portable=True, pair_on_connect=True, fingerprint="expected"
        )
        self.assertIn("--portable", cmd)
        self.assertIn("--pair-code-stdin", cmd)
        self.assertNotIn("--remember-pairing", cmd)
        self.assertEqual(cmd[cmd.index("--fingerprint") + 1], "expected")


class TestProcessSupervision(unittest.TestCase):
    """Tests for build_child_env, terminate_process_gracefully, and ManagedProcessTracker."""

    def test_build_child_env_injects_parent_pid_without_mutating_base(self) -> None:
        default_env = build_child_env()
        self.assertEqual(default_env["QUICKMOTE_PARENT_PID"], str(os.getpid()))
        self.assertNotIn("QUICKMOTE_PARENT_PID", os.environ)

        base = {"PATH": "/usr/bin", "DROP_ME": "old"}
        env = build_child_env(
            base_env=base,
            extra={"CUSTOM_FLAG": "1", "DROP_ME": None},
            parent_pid=54321,
        )
        self.assertEqual(
            env,
            {
                "PATH": "/usr/bin",
                "CUSTOM_FLAG": "1",
                "QUICKMOTE_PARENT_PID": "54321",
            },
        )
        # Base mapping is never mutated
        self.assertEqual(base, {"PATH": "/usr/bin", "DROP_ME": "old"})

    def test_managed_process_tracker_runs_command_and_injects_parent_pid(self) -> None:
        tracker = ManagedProcessTracker()
        proc = tracker.run_with_timeout(
            [
                sys.executable,
                "-c",
                "import os, sys; print(os.environ['QUICKMOTE_PARENT_PID'] + ':' + sys.stdin.read().strip())",
            ],
            timeout_seconds=5.0,
            input_text="ping\n",
        )
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(proc.stdout.strip(), f"{os.getpid()}:ping")
        self.assertEqual(tracker.active_count, 0)

    def test_managed_process_tracker_run_with_timeout_kills_and_reaps_hanging_child(self) -> None:
        tracker = ManagedProcessTracker()
        spawned: list[subprocess.Popen[str]] = []
        real_popen = subprocess.Popen

        def tracking_popen(*args, **kwargs):
            p = real_popen(*args, **kwargs)
            spawned.append(p)
            return p

        start = time.monotonic()
        with patch.object(app_core.subprocess, "Popen", side_effect=tracking_popen):
            with self.assertRaises(subprocess.TimeoutExpired):
                tracker.run_with_timeout(["sleep", "30"], timeout_seconds=0.2)
        elapsed = time.monotonic() - start

        self.assertLess(elapsed, 2.5)
        self.assertEqual(len(spawned), 1)
        child = spawned[0]
        self.assertIsNotNone(child.poll())
        self.assertEqual(tracker.active_count, 0)
        with self.assertRaises(ProcessLookupError):
            os.kill(child.pid, 0)

    def test_managed_process_tracker_terminate_all_cleans_up_inflight_children(self) -> None:
        tracker = ManagedProcessTracker()
        spawned: list[subprocess.Popen[str]] = []
        real_popen = subprocess.Popen

        def tracking_popen(*args, **kwargs):
            p = real_popen(*args, **kwargs)
            spawned.append(p)
            return p

        errors: list[BaseException] = []

        def worker() -> None:
            try:
                tracker.run_with_timeout(["sleep", "30"], timeout_seconds=15.0)
            except BaseException as exc:  # noqa: BLE001
                errors.append(exc)

        with patch.object(app_core.subprocess, "Popen", side_effect=tracking_popen):
            threads = [threading.Thread(target=worker, daemon=True) for _ in range(2)]
            for t in threads:
                t.start()

            deadline = time.monotonic() + 3.0
            while tracker.active_count < 2 and time.monotonic() < deadline:
                time.sleep(0.02)
            self.assertEqual(tracker.active_count, 2)

            tracker.terminate_all(grace_seconds=0.3)

            for t in threads:
                t.join(timeout=3.0)
                self.assertFalse(t.is_alive())

        self.assertEqual(errors, [])
        self.assertEqual(tracker.active_count, 0)
        self.assertEqual(len(spawned), 2)
        for child in spawned:
            self.assertIsNotNone(child.poll())
            with self.assertRaises(ProcessLookupError):
                os.kill(child.pid, 0)

    def test_terminate_process_gracefully_escalates_past_sigint_ignoring_child(self) -> None:
        # 1. Child ignores SIGINT -> must escalate to SIGTERM and reap cleanly
        proc = subprocess.Popen(
            ["sh", "-c", 'trap "" INT; echo READY; exec sleep 30'],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        try:
            assert proc.stdout is not None
            self.assertEqual(proc.stdout.readline().strip(), "READY")
            proc.stdout.close()

            start = time.monotonic()
            terminate_process_gracefully(proc, initial_signal=signal.SIGINT, grace_seconds=0.15)
            elapsed = time.monotonic() - start

            self.assertIsNotNone(proc.poll())
            self.assertNotEqual(proc.returncode, -signal.SIGINT)
            self.assertLess(elapsed, 2.5)
            with self.assertRaises(ProcessLookupError):
                os.kill(proc.pid, 0)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=2.0)

        # 2. Child ignores both SIGINT and SIGTERM -> must escalate to SIGKILL and reap cleanly
        stubborn = subprocess.Popen(
            ["sh", "-c", 'trap "" INT TERM; echo READY; exec sleep 30'],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        try:
            assert stubborn.stdout is not None
            self.assertEqual(stubborn.stdout.readline().strip(), "READY")
            stubborn.stdout.close()

            start = time.monotonic()
            terminate_process_gracefully(stubborn, initial_signal=signal.SIGINT, grace_seconds=0.1)
            elapsed = time.monotonic() - start

            self.assertEqual(stubborn.poll(), -signal.SIGKILL)
            self.assertLess(elapsed, 2.5)
            with self.assertRaises(ProcessLookupError):
                os.kill(stubborn.pid, 0)
        finally:
            if stubborn.poll() is None:
                stubborn.kill()
                stubborn.wait(timeout=2.0)

        # 3. None and already-reaped procs are safe no-ops
        terminate_process_gracefully(None)
        terminate_process_gracefully(stubborn)


if __name__ == "__main__":
    unittest.main()
