"""Comprehensive TDD tests for Quickmote Seamless Apps Linux support (zero-GTK stdlib)."""

from __future__ import annotations

import ast
import json
import os
from pathlib import Path
import stat
import tempfile
import unittest
from unittest.mock import MagicMock

import app_core
import evdev_touchpad
import viewer_core


class TestCatalogAppEntryAndFiltering(unittest.TestCase):
    """CatalogAppEntry model, 500+ entry filtering, pinning, reordering, hiding, exclusions."""

    def _build_large_catalog(self, count: int = 520) -> list[app_core.CatalogAppEntry]:
        hosts = [
            ("host-linux-1", "Ubuntu Workstation", "linux"),
            ("host-mac-1", "Mac Studio", "macos"),
            ("host-win-1", "Windows Rig", "windows"),
        ]
        entries: list[app_core.CatalogAppEntry] = []
        for idx in range(count):
            host_id, host_name, os_kind = hosts[idx % len(hosts)]
            entries.append(
                app_core.CatalogAppEntry(
                    app_id=f"app-{idx:04d}",
                    name=f"App {idx:04d}",
                    host_device_id=host_id,
                    host_name=host_name,
                    os_kind=os_kind,
                    pinned=(idx in (3, 10, 42)),
                    running=(idx % 20 == 0),
                    recent=(idx < 15),
                    hidden=(idx in (5, 6)),
                    manual=(idx == 99),
                    group_ids=(("dev",) if idx % 2 == 0 else ("design",)),
                    launch_policy="allowed",
                )
            )
        return entries

    def test_filters_500_plus_entries_by_view_search_host_group_os(self) -> None:
        entries = self._build_large_catalog(520)
        # Prefer pinned automatically once pinned entries exist
        self.assertEqual(app_core.default_catalog_view(entries), "pinned")
        default_filtered = app_core.filter_catalog_entries(entries)
        self.assertEqual([e.app_id for e in default_filtered], ["app-0003", "app-0010", "app-0042"])

        # All view excludes hidden entries by default (520 - 2 hidden = 518)
        all_visible = app_core.filter_catalog_entries(entries, view="all")
        self.assertEqual(len(all_visible), 518)

        # Running view
        running = app_core.filter_catalog_entries(entries, view="running")
        self.assertTrue(all(e.running for e in running))
        self.assertEqual(len(running), 26)

        # Recent view (0..14 minus hidden 5 and 6 = 13)
        recent = app_core.filter_catalog_entries(entries, view="recent")
        self.assertEqual(len(recent), 13)
        self.assertTrue(all(e.recent for e in recent))

        # Search + host + group + os filters
        narrowed = app_core.filter_catalog_entries(
            entries,
            view="all",
            query="app 004",
            host_device_id="host-linux-1",
            group_id="dev",
            os_kind="linux",
        )
        self.assertEqual([e.app_id for e in narrowed], ["app-0042", "app-0048"])

    def test_prefers_all_when_no_pinned_and_pinned_once_populated(self) -> None:
        base = [
            app_core.CatalogAppEntry(
                app_id="org.mozilla.firefox",
                name="Firefox",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
            ),
            app_core.CatalogAppEntry(
                app_id="com.visualstudio.code",
                name="VS Code",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
            ),
        ]
        self.assertEqual(app_core.default_catalog_view(base), "all")
        self.assertEqual(len(app_core.filter_catalog_entries(base)), 2)

        pinned = app_core.set_catalog_entry_pinned(base, "com.visualstudio.code", "h1", True)
        self.assertEqual(app_core.default_catalog_view(pinned), "pinned")
        filtered = app_core.filter_catalog_entries(pinned)
        self.assertEqual([e.app_id for e in filtered], ["com.visualstudio.code"])

    def test_excludes_unauthorized_and_quickmote_self_entries(self) -> None:
        entries = [
            app_core.CatalogAppEntry(
                app_id="dev.quickmote.DesktopApp",
                name="Quickmote",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
                pinned=True,
            ),
            app_core.CatalogAppEntry(
                app_id="com.example.viewer",
                name="Quickmote Viewer",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
            ),
            app_core.CatalogAppEntry(
                app_id="com.secret.admin",
                name="Admin Tool",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
                pinned=True,
                launch_policy="unauthorized",
            ),
            app_core.CatalogAppEntry(
                app_id="com.denied.app",
                name="Denied App",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
                launch_policy="denied",
            ),
            app_core.CatalogAppEntry(
                app_id="org.gnome.Terminal",
                name="Terminal",
                host_device_id="h1",
                host_name="Ubuntu",
                os_kind="linux",
            ),
        ]
        self.assertEqual(app_core.default_catalog_view(entries), "all")
        visible = app_core.filter_catalog_entries(entries, view="all", include_hidden=True)
        self.assertEqual([e.app_id for e in visible], ["org.gnome.Terminal"])

    def test_pinning_reordering_and_hiding_helpers(self) -> None:
        entries = [
            app_core.CatalogAppEntry("a", "Alpha", "h1", "Host 1", "linux", pinned=True),
            app_core.CatalogAppEntry("b", "Beta", "h1", "Host 1", "linux", pinned=True),
            app_core.CatalogAppEntry("c", "Gamma", "h1", "Host 1", "linux", pinned=False),
        ]
        entries = app_core.set_catalog_entry_pinned(entries, "c", "h1", True)
        reordered = app_core.reorder_pinned_entries(entries, [("h1", "c"), ("h1", "a"), ("h1", "b")])
        pinned_list = app_core.filter_catalog_entries(reordered, view="pinned")
        self.assertEqual([e.app_id for e in pinned_list], ["c", "a", "b"])

        hidden = app_core.set_catalog_entry_hidden(reordered, "a", "h1", True)
        pinned_after_hide = app_core.filter_catalog_entries(hidden, view="pinned")
        self.assertEqual([e.app_id for e in pinned_after_hide], ["c", "b"])

    def test_parse_catalog_apps_json(self) -> None:
        payload = json.dumps(
            {
                "apps": [
                    {
                        "app_id": "org.kde.kate",
                        "name": "Kate",
                        "host_device_id": "qm-linux-1",
                        "host_name": "Linux Box",
                        "os_kind": "linux",
                        "pinned": True,
                        "running": True,
                        "recent": True,
                        "hidden": False,
                        "manual": False,
                        "group_ids": ["dev", "editors"],
                        "launch_policy": "allowed",
                    }
                ]
            }
        )
        parsed = app_core.parse_catalog_apps_json(payload)
        self.assertEqual(len(parsed), 1)
        self.assertEqual(parsed[0].app_id, "org.kde.kate")
        self.assertEqual(parsed[0].group_ids, ("dev", "editors"))


class TestPermissionPresetsAndCapabilities(unittest.TestCase):
    """6 guided permission presets (EN/PL), missing-grant derivation, workspaces & host capabilities."""

    def test_six_permission_presets_en_pl_and_missing_grants(self) -> None:
        expected_ids = (
            "my_devices",
            "desktop_only",
            "apps_only",
            "selected_apps",
            "view_only",
            "custom",
        )
        presets = app_core.list_permission_presets()
        self.assertEqual(tuple(p.preset_id for p in presets), expected_ids)

        for pid in expected_ids:
            en_label = app_core.preset_label(pid, "en")
            pl_label = app_core.preset_label(pid, "pl")
            en_desc = app_core.preset_description(pid, "en")
            pl_desc = app_core.preset_description(pid, "pl")
            self.assertTrue(en_label.strip())
            self.assertTrue(pl_label.strip())
            self.assertTrue(en_desc.strip())
            self.assertTrue(pl_desc.strip())
            self.assertNotEqual(en_label, pl_label)

        # Missing grant derivation
        missing_full = app_core.derive_missing_grants("my_devices", "view,control")
        self.assertIn("clipboard", missing_full)
        self.assertIn("apps_launch", missing_full)
        self.assertEqual(
            app_core.derive_missing_grants(
                "my_devices",
                "view,control,clipboard,desktop,apps_catalog,apps_launch",
            ),
            (),
        )
        self.assertEqual(app_core.derive_missing_grants("view_only", "view,desktop"), ())
        self.assertEqual(app_core.derive_missing_grants("apps_only", "view,control"), ("apps_catalog", "apps_launch", "clipboard"))
        self.assertEqual(
            app_core.derive_missing_grants("custom", "view", custom_required=["view", "control"]),
            ("control",),
        )

    def test_workspace_summary_and_host_capability_notices_en_pl(self) -> None:
        ws = app_core.WorkspaceSummary.from_dict(
            {
                "workspace_id": "ws-dev",
                "name": "Development",
                "app_count": 4,
                "host_device_ids": ["h1", "h2"],
                "active_windows": 2,
                "pinned": True,
            }
        )
        self.assertEqual(ws.workspace_id, "ws-dev")
        self.assertEqual(ws.host_device_ids, ("h1", "h2"))

        gnome_cap = app_core.build_host_capability_summary(
            host_device_id="h-linux",
            host_name="Ubuntu GNOME",
            os_kind="linux",
            desktop_environment="gnome-wayland",
        )
        self.assertTrue(gnome_cap.supports_virtual_app_windows)
        self.assertTrue(gnome_cap.supports_window_isolation)
        self.assertIn("gnome_wayland_physical_windows", gnome_cap.limitation_codes)
        gnome_en = " ".join(gnome_cap.localized_notices("en"))
        gnome_pl = " ".join(gnome_cap.localized_notices("pl"))
        self.assertIn("GNOME Wayland", gnome_en)
        self.assertIn("GNOME Wayland", gnome_pl)
        self.assertNotEqual(gnome_en, gnome_pl)

        mac13_cap = app_core.build_host_capability_summary(
            host_device_id="h-mac13",
            host_name="MacBook Ventura",
            os_kind="macos",
            os_version="13.6",
        )
        self.assertIn("macos_13_capture_limits", mac13_cap.limitation_codes)
        self.assertFalse(mac13_cap.supports_seamless_apps)
        self.assertEqual(app_core.get_permission_preset("apps_only").cli_permissions, ())
        self.assertEqual(app_core.get_permission_preset("selected_apps").cli_permissions, ())
        mac13_en = " ".join(mac13_cap.localized_notices("en"))
        mac13_pl = " ".join(mac13_cap.localized_notices("pl"))
        self.assertIn("13", mac13_en)
        self.assertNotEqual(mac13_en, mac13_pl)

        mac14_cap = app_core.build_host_capability_summary(
            host_device_id="h-mac14",
            host_name="Mac Studio Sonoma",
            os_kind="macos",
            os_version="14.5",
        )
        self.assertIn("macos_14_2_picker_grants", mac14_cap.limitation_codes)
        mac14_en = " ".join(mac14_cap.localized_notices("en"))
        mac14_pl = " ".join(mac14_cap.localized_notices("pl"))
        self.assertIn("14.2", mac14_en)
        self.assertNotEqual(mac14_en, mac14_pl)


class TestDesktopLauncherGeneratorAndRevocation(unittest.TestCase):
    """Sanitized XDG .desktop generator, zero secrets in Exec, indexing modes, revocation cleanup."""

    def test_generates_sanitized_desktop_entry_without_secrets(self) -> None:
        entry = app_core.DesktopLauncherEntry(
            app_id="org.mozilla.firefox;rm -rf /",
            name="Firefox\nInjected=1",
            host_device_id="qm-host-01",
            host_name="Mac Studio",
            project_id="proj/alpha..beta",
            quickmote_bin="/usr/bin/quickmote-cli",
        )
        content = entry.render_desktop_file()
        self.assertIn("[Desktop Entry]", content)
        self.assertIn("StartupWMClass=quickmote-app-", content)
        self.assertIn("X-Quickmote-Managed=true", content)
        self.assertIn("X-Quickmote-Host-Id=qm-host-01", content)
        self.assertNotIn("Injected=1", content)
        self.assertNotIn(";rm -rf", content)
        # Ensure zero secrets/tokens/pairing codes appear in Exec
        exec_lines = [line for line in content.splitlines() if line.startswith("Exec=")]
        self.assertEqual(len(exec_lines), 1)
        exec_val = exec_lines[0]
        self.assertIn("/usr/bin/quickmote-cli", exec_val)
        self.assertIn("apps launch qm-host-01 --app", exec_val)
        self.assertNotIn("--host", exec_val)
        self.assertIn("--project", exec_val)
        for forbidden in ("--token", "--secret", "--code", "--password", "--fingerprint", "100.64."):
            self.assertNotIn(forbidden, exec_val)
        self.assertFalse("/" in entry.desktop_filename or ".." in entry.desktop_filename)

    def test_indexing_modes_and_revocation_cleanup(self) -> None:
        apps = [
            app_core.CatalogAppEntry("code", "VS Code", "host-a", "Host A", "linux", pinned=True),
            app_core.CatalogAppEntry("gimp", "GIMP", "host-a", "Host A", "linux", pinned=False),
            app_core.CatalogAppEntry("xcode", "Xcode", "host-b", "Host B", "macos", pinned=True),
            app_core.CatalogAppEntry("hidden", "Hidden", "host-a", "Host A", "linux", pinned=True, hidden=True),
        ]
        self.assertTrue(app_core.should_index_launcher(apps[0], "favorites"))
        self.assertFalse(app_core.should_index_launcher(apps[1], "favorites"))
        self.assertTrue(app_core.should_index_launcher(apps[1], "all"))
        self.assertFalse(app_core.should_index_launcher(apps[0], "manual"))
        self.assertFalse(app_core.should_index_launcher(apps[3], "all"))

        with tempfile.TemporaryDirectory() as tmp:
            app_dir = Path(tmp)
            # Pre-existing unrelated user .desktop file must never be deleted
            custom_file = app_dir / "user-custom.desktop"
            custom_file.write_text("[Desktop Entry]\nName=Custom\n", encoding="utf-8")

            written, removed = app_core.sync_desktop_launchers(app_dir, apps, indexing_mode="favorites")
            self.assertEqual(len(written), 2)
            self.assertEqual(removed, [])
            self.assertTrue(custom_file.exists())

            # Revoke host-a -> removes ONLY host-a Quickmote launchers, keeps host-b and user-custom
            cleaned = app_core.cleanup_host_desktop_launchers(app_dir, "host-a")
            self.assertEqual(len(cleaned), 1)
            self.assertTrue(custom_file.exists())
            remaining = sorted(p.name for p in app_dir.glob("*.desktop"))
            self.assertEqual(len(remaining), 2)
            self.assertIn("user-custom.desktop", remaining)
            self.assertTrue(any("host-b" in name for name in remaining))


class TestAppSettingsSeamlessExtensionsAndCliBuilder(unittest.TestCase):
    """Backward-compatible AppSettings extensions, 0600 save, portable no-write, and CliCommandBuilder."""

    def test_backward_compatible_settings_loading_and_0600_saving(self) -> None:
        # Legacy settings JSON without new keys must load cleanly with defaults
        legacy_json = {"lang": "pl", "host_port": 4455, "cursor_mode": "embedded"}
        loaded = app_core.AppSettings.from_dict(legacy_json)
        self.assertEqual(loaded.lang, "pl")
        self.assertEqual(loaded.default_device_action, "desktop")
        self.assertEqual(loaded.startup_tab, "devices")
        self.assertFalse(loaded.enable_corner_dwell)
        self.assertFalse(loaded.game_mode_enabled)
        self.assertEqual(loaded.launcher_indexing, "favorites")

        # Invalid new values fall back to safe defaults
        bad = app_core.AppSettings.from_dict(
            {
                "default_device_action": "invalid",
                "startup_tab": "experimental",
                "launcher_indexing": "everything",
                "enable_corner_dwell": "yes",
                "game_mode_enabled": 123,
            }
        )
        self.assertEqual(bad.default_device_action, "desktop")
        self.assertEqual(bad.startup_tab, "devices")
        self.assertEqual(bad.launcher_indexing, "favorites")
        self.assertFalse(bad.enable_corner_dwell)
        self.assertFalse(bad.game_mode_enabled)

        # Round-trip save with 0600 permissions
        with tempfile.TemporaryDirectory() as tmp:
            cfg = app_core.AppSettings(
                lang="en",
                default_device_action="apps",
                startup_tab="apps",
                enable_corner_dwell=True,
                game_mode_enabled=True,
                launcher_indexing="all",
            )
            saved_path = app_core.save_settings(cfg, config_dir=tmp)
            self.assertIsNotNone(saved_path)
            assert saved_path is not None
            mode = stat.S_IMODE(os.stat(saved_path).st_mode)
            self.assertEqual(mode, 0o600)
            reloaded = app_core.load_settings(config_dir=tmp)
            self.assertEqual(reloaded.default_device_action, "apps")
            self.assertEqual(reloaded.startup_tab, "apps")
            self.assertTrue(reloaded.enable_corner_dwell)
            self.assertTrue(reloaded.game_mode_enabled)
            self.assertEqual(reloaded.launcher_indexing, "all")

            # Portable mode writes zero files
            with tempfile.TemporaryDirectory() as ptmp:
                self.assertIsNone(app_core.save_settings(cfg, config_dir=ptmp, portable=True))
                self.assertEqual(list(Path(ptmp).iterdir()), [])

    def test_cli_command_builder_seamless_apps_subcommands(self) -> None:
        builder = app_core.CliCommandBuilder(
            binary="/usr/bin/quickmote-cli",
            config_dir="/tmp/qm-cfg",
            viewer_bin="/usr/bin/quickmote_linux_viewer.py",
        )
        cat_cmd = builder.apps_catalog_cmd(target="qm-mac", search="code")
        self.assertEqual(cat_cmd[:3], ["/usr/bin/quickmote-cli", "apps", "catalog"])
        self.assertIn("qm-mac", cat_cmd)
        self.assertIn("--search", cat_cmd)
        self.assertIn("--json", cat_cmd)
        self.assertIn("--config-dir", cat_cmd)
        self.assertNotIn("--allow-loopback", cat_cmd)

        cat_lb_cmd = builder.apps_catalog_cmd(target="qm-mac", allow_loopback=True)
        self.assertIn("--allow-loopback", cat_lb_cmd)
        self.assertIn("--json", cat_lb_cmd)

        launch_cmd = builder.apps_launch_cmd(
            target="qm-mac",
            app_id="com.apple.Terminal",
            lang="pl",
            project_id="proj-1",
            allow_loopback=True,
        )
        self.assertEqual(launch_cmd[:4], ["/usr/bin/quickmote-cli", "apps", "launch", "qm-mac"])
        self.assertIn("--app", launch_cmd)
        self.assertIn("com.apple.Terminal", launch_cmd)
        self.assertIn("--project", launch_cmd)
        self.assertIn("proj-1", launch_cmd)
        self.assertIn("--render", launch_cmd)
        self.assertIn("linux-window", launch_cmd)
        self.assertIn("--allow-loopback", launch_cmd)

        win_cmd = builder.apps_windows_cmd(target="qm-mac")
        self.assertEqual(win_cmd[:3], ["/usr/bin/quickmote-cli", "apps", "windows"])
        self.assertIn("qm-mac", win_cmd)
        self.assertIn("--json", win_cmd)
        self.assertNotIn("--allow-loopback", win_cmd)

        win_lb_cmd = builder.apps_windows_cmd(target="qm-mac", allow_loopback=True)
        self.assertIn("--allow-loopback", win_lb_cmd)

    def test_merge_remote_catalog_entries_preserves_local_pins_and_combines_hosts(self) -> None:
        existing = [
            app_core.CatalogAppEntry(
                app_id="org.mozilla.firefox",
                name="Firefox",
                host_device_id="host-a",
                host_name="Host A",
                os_kind="linux",
                pinned=True,
                pin_order=3,
                hidden=False,
            ),
            app_core.CatalogAppEntry(
                app_id="org.gnome.Calculator",
                name="Calculator",
                host_device_id="host-a",
                host_name="Host A",
                os_kind="linux",
                pinned=False,
                hidden=True,
            ),
            app_core.CatalogAppEntry(
                app_id="removed-app",
                name="Old App",
                host_device_id="host-a",
                host_name="Host A",
                os_kind="linux",
                pinned=True,
            ),
            app_core.CatalogAppEntry(
                app_id="com.apple.Safari",
                name="Safari",
                host_device_id="host-b",
                host_name="Mac Studio",
                os_kind="macos",
                pinned=True,
                pin_order=1,
            ),
        ]
        incoming = [
            app_core.CatalogAppEntry(
                app_id="org.mozilla.firefox",
                name="Firefox Nightly",
                host_device_id="host-a",
                host_name="Host A",
                os_kind="linux",
                pinned=False,
                running=True,
            ),
            app_core.CatalogAppEntry(
                app_id="org.gnome.Calculator",
                name="Calculator",
                host_device_id="host-a",
                host_name="Host A",
                os_kind="linux",
                pinned=False,
                hidden=False,
            ),
            app_core.CatalogAppEntry(
                app_id="com.visualstudio.code",
                name="VS Code",
                host_device_id="host-a",
                host_name="Host A",
                os_kind="linux",
                pinned=False,
            ),
        ]

        merged = app_core.merge_remote_catalog_entries(existing, incoming, "host-a")
        by_key = {(e.host_device_id, e.app_id): e for e in merged}

        # Other host preserved
        self.assertIn(("host-b", "com.apple.Safari"), by_key)
        self.assertTrue(by_key[("host-b", "com.apple.Safari")].pinned)
        self.assertEqual(by_key[("host-b", "com.apple.Safari")].pin_order, 1)

        # Removed app dropped
        self.assertNotIn(("host-a", "removed-app"), by_key)

        # Local pin & pin_order preserved while fresh remote fields updated
        ff = by_key[("host-a", "org.mozilla.firefox")]
        self.assertEqual(ff.name, "Firefox Nightly")
        self.assertTrue(ff.running)
        self.assertTrue(ff.pinned)
        self.assertEqual(ff.pin_order, 3)

        # Local hidden preserved
        self.assertTrue(by_key[("host-a", "org.gnome.Calculator")].hidden)

        # New app added
        self.assertIn(("host-a", "com.visualstudio.code"), by_key)

    def test_merge_remote_catalog_entries_normalizes_default_quickmote_host_name(self) -> None:
        incoming = [
            app_core.CatalogAppEntry(
                app_id="com.anthropic.claude",
                name="Claude",
                host_device_id="host-a",
                host_name="quickmote-host",
                os_kind="linux",
            ),
            app_core.CatalogAppEntry(
                app_id="org.mozilla.firefox",
                name="Firefox",
                host_device_id="host-a",
                host_name="Quickmote-Host",
                os_kind="linux",
            ),
            app_core.CatalogAppEntry(
                app_id="org.gnome.Calculator",
                name="Calculator",
                host_device_id="host-a",
                host_name="",
                os_kind="linux",
            ),
            app_core.CatalogAppEntry(
                app_id="org.gnome.Terminal",
                name="Terminal",
                host_device_id="host-a",
                host_name="Custom Linux Name",
                os_kind="linux",
            ),
        ]

        merged = app_core.merge_remote_catalog_entries(
            [], incoming, "host-a", host_name="my-linux-host"
        )
        by_id = {e.app_id: e for e in merged}
        self.assertEqual(by_id["com.anthropic.claude"].host_name, "my-linux-host")
        self.assertEqual(by_id["org.mozilla.firefox"].host_name, "my-linux-host")
        self.assertEqual(by_id["org.gnome.Calculator"].host_name, "my-linux-host")
        self.assertEqual(by_id["org.gnome.Terminal"].host_name, "Custom Linux Name")

        # Existing callers omitting host_name retain original host_name unchanged
        merged_without_name = app_core.merge_remote_catalog_entries([], incoming, "host-a")
        by_id_no_name = {e.app_id: e for e in merged_without_name}
        self.assertEqual(by_id_no_name["com.anthropic.claude"].host_name, "quickmote-host")

    def test_format_catalog_error_notice_en_and_pl(self) -> None:
        for error in (
            "Could not start the isolated Linux app session.",
            "The Linux app exited during startup in the isolated session. The desktop was not shared.",
            "The Linux app executable could not be found on the host. The desktop was not shared.",
            "Could not locate the macOS app window.",
        ):
            self.assertIn("desktop was not shared", app_core.format_catalog_error_notice("Host", error, "en"))
            self.assertIn("Pulpit nie został udostępniony", app_core.format_catalog_error_notice("Host", error, "pl"))
        exited_en = app_core.format_catalog_error_notice(
            "Host",
            "The Linux app exited during startup in the isolated session. The desktop was not shared.",
            "en",
        )
        exited_pl = app_core.format_catalog_error_notice(
            "Host",
            "The Linux app exited during startup in the isolated session. The desktop was not shared.",
            "pl",
        )
        self.assertNotIn("Xvfb", exited_en)
        self.assertNotIn("Xvfb", exited_pl)
        self.assertIn("closed before opening a window", exited_en)
        self.assertIn("zamknęła się przed otwarciem okna", exited_pl)
        en_perm = app_core.format_catalog_error_notice(
            "Mac Studio", "unauthorized: missing apps capability", "en"
        )
        pl_perm = app_core.format_catalog_error_notice(
            "Mac Studio", "unauthorized: missing apps capability", "pl"
        )
        self.assertIn("Mac Studio", en_perm)
        self.assertIn("My Devices", en_perm)
        self.assertIn("Mac Studio", pl_perm)
        self.assertIn("Moje urządzenia", pl_perm)
        self.assertNotEqual(en_perm, pl_perm)


class TestReconnectOverlayGameModeAndPresentation(unittest.TestCase):
    """ReconnectOverlayState, GameModeState, WindowSurfaceIdentity, PresentationClockTracker, DmabufPresentationPolicy."""

    def test_reconnect_overlay_dimming_fresh_frame_clear_and_terminal_states(self) -> None:
        ident = viewer_core.WindowSurfaceIdentity(
            session_id="sess-1",
            window_id="win-42",
            generation=2,
            geometry_epoch=1,
            is_app_window=True,
            device_badge="Mac Studio",
        )
        state = viewer_core.ReconnectOverlayState(identity=ident)
        self.assertEqual(state.state, "active")
        self.assertEqual(state.brightness, 1.0)
        self.assertTrue(state.can_accept_input())

        # Transient pipe EOF / disconnect dims surface, blocks input, emits release_all
        t_disc = state.on_disconnect(reason="pipe eof")
        self.assertEqual(state.state, "dimmed_reconnecting")
        self.assertTrue(state.is_dimmed)
        self.assertLess(state.brightness, 1.0)
        self.assertTrue(t_disc.emit_release_all)
        self.assertFalse(t_disc.stop_retries)
        self.assertFalse(state.can_accept_input())

        # Expect restored generation 3
        state.expect_restored_identity(window_id="win-42", generation=3)

        # Stale frame (old generation or wrong window_id) MUST NOT clear dimming
        t_stale_gen = state.on_frame_received(window_id="win-42", generation=2)
        self.assertEqual(state.state, "dimmed_reconnecting")
        self.assertTrue(state.is_dimmed)
        self.assertFalse(t_stale_gen.cleared_dimming)

        t_wrong_win = state.on_frame_received(window_id="win-99", generation=3)
        self.assertEqual(state.state, "dimmed_reconnecting")
        self.assertFalse(t_wrong_win.cleared_dimming)

        # First fresh frame matching restored (window_id, generation) clears dimming to 1.0 immediately
        t_fresh = state.on_frame_received(window_id="win-42", generation=3)
        self.assertEqual(state.state, "active")
        self.assertEqual(state.brightness, 1.0)
        self.assertFalse(state.is_dimmed)
        self.assertTrue(state.can_accept_input())
        self.assertTrue(t_fresh.cleared_dimming)

        # Terminal states stop retries cleanly and cannot be restored by stray frames
        for terminal_state, trigger in (
            ("host_locked", lambda s: s.on_host_locked()),
            ("revoked", lambda s: s.on_revoked()),
            ("process_exited", lambda s: s.on_process_exited()),
            ("cancelled", lambda s: s.cancel()),
        ):
            s = viewer_core.ReconnectOverlayState(identity=ident)
            s.on_disconnect()
            tr = trigger(s)
            self.assertEqual(s.state, terminal_state)
            self.assertTrue(tr.stop_retries)
            self.assertTrue(tr.emit_release_all)
            self.assertFalse(s.retry_allowed)
            self.assertFalse(s.can_accept_input())
            # Stray frame does not revive terminal state
            s.on_frame_received(window_id="win-42", generation=99)
            self.assertEqual(s.state, terminal_state)

    def test_game_mode_hover_suppression_and_emergency_release(self) -> None:
        gm = viewer_core.GameModeState()
        self.assertFalse(gm.active)
        self.assertTrue(gm.allows_corner_dwell())
        self.assertTrue(gm.allows_hover_controls())

        gm.enable()
        self.assertTrue(gm.active)
        self.assertTrue(gm.relative_pointer)
        self.assertFalse(gm.allows_corner_dwell())
        self.assertFalse(gm.allows_hover_controls())

        # Unrelated key does not release
        self.assertFalse(gm.check_emergency_release(viewer_core.MODIFIER_CTRL, 30))
        self.assertTrue(gm.active)

        # Emergency release chord releases Game Mode cleanly
        self.assertTrue(
            gm.check_emergency_release(
                viewer_core.DEFAULT_SHORTCUT_MODIFIERS, viewer_core.EVDEV_KEY_ESC
            )
        )
        self.assertFalse(gm.active)
        self.assertFalse(gm.relative_pointer)
        self.assertTrue(gm.allows_corner_dwell())
        self.assertTrue(gm.allows_hover_controls())

    def test_presentation_clock_tracker_60hz_and_120hz(self) -> None:
        tracker_60 = viewer_core.PresentationClockTracker()
        ts = 1_000_000
        for _ in range(30):
            tracker_60.record_presentation(ts, refresh_interval_us=16_667)
            ts += 16_667
        snap60 = tracker_60.snapshot()
        self.assertAlmostEqual(snap60.measured_hz, 60.0, delta=0.5)
        self.assertEqual(snap60.missed_vsync_count, 0)
        self.assertTrue(tracker_60.matches_target_hz(60.0))

        tracker_120 = viewer_core.PresentationClockTracker()
        ts = 2_000_000
        for _ in range(40):
            tracker_120.record_presentation(ts, refresh_interval_us=8_333)
            ts += 8_333
        snap120 = tracker_120.snapshot()
        self.assertAlmostEqual(snap120.measured_hz, 120.0, delta=0.8)
        self.assertTrue(tracker_120.matches_target_hz(120.0))

        # Stutter spikes increment missed_vsync_count
        tracker_120.record_presentation(ts + 40_000, refresh_interval_us=8_333)
        self.assertGreaterEqual(tracker_120.snapshot().missed_vsync_count, 1)

    def test_dmabuf_presentation_policy_and_memory_fallback(self) -> None:
        # Prefers dmabuf + gtk4paintablesink when available
        pref = viewer_core.DmabufPresentationPolicy.prefer_dmabuf_when_available(
            has_dmabuf_builder=True,
            has_gtk4paintablesink=True,
            has_dmabuf_caps=True,
            in_container=False,
        )
        self.assertEqual(pref.backend, "dmabuf")
        self.assertTrue(pref.use_dmabuf_texture_builder)
        self.assertTrue(pref.use_gtk4paintablesink)
        self.assertIsNone(pref.fallback_reason)

        # Clean fallback to MemoryTextureBuilder NV12 in container / older GTK4 without dmabuf
        fb_nv12 = viewer_core.DmabufPresentationPolicy.prefer_dmabuf_when_available(
            has_dmabuf_builder=False,
            has_gtk4paintablesink=False,
            has_dmabuf_caps=False,
            in_container=True,
            supports_memory_nv12=True,
        )
        self.assertEqual(fb_nv12.backend, "memory-nv12")
        self.assertFalse(fb_nv12.use_dmabuf_texture_builder)
        self.assertIsNotNone(fb_nv12.fallback_reason)

        # Fallback to BGRA when NV12 is also unavailable
        fb_bgra = viewer_core.DmabufPresentationPolicy.prefer_dmabuf_when_available(
            has_dmabuf_builder=False,
            supports_memory_nv12=False,
        )
        self.assertEqual(fb_bgra.backend, "memory-bgra")

    def test_viewer_cli_app_window_flags_and_en_pl_strings(self) -> None:
        cfg = viewer_core.parse_cli_args(
            [
                "--lang",
                "pl",
                "--enable-input",
                "--app-window",
                "--app-resize",
                "--window-id",
                "win-7",
                "--device-badge",
                "Mac Studio",
                "--game-mode",
            ]
        )
        self.assertTrue(cfg.app_window)
        self.assertTrue(cfg.app_resize)
        self.assertEqual(cfg.window_id, "win-7")
        self.assertEqual(cfg.device_badge, "Mac Studio")
        self.assertTrue(cfg.game_mode)

        pkt = viewer_core.InputPipeEncoder.encode_app_resize(1440, 900, 123456)
        self.assertTrue(pkt.startswith(b"QM3I"))
        payload_len = int.from_bytes(pkt[4:8], "big")
        parsed_resize = json.loads(pkt[8 : 8 + payload_len].decode("utf-8"))
        self.assertEqual(
            parsed_resize,
            {"kind": "app_resize", "width": 1440, "height": 900, "client_ts_us": 123456},
        )

        close_pkt = viewer_core.InputPipeEncoder.encode_app_close(789012)
        self.assertTrue(close_pkt.startswith(b"QM3I"))
        close_len = int.from_bytes(close_pkt[4:8], "big")
        parsed_close = json.loads(close_pkt[8 : 8 + close_len].decode("utf-8"))
        self.assertEqual(
            parsed_close,
            {"kind": "app_close", "client_ts_us": 789012},
        )

        en = viewer_core.Localization.for_language("en")
        pl = viewer_core.Localization.for_language("pl")
        for attr in (
            "reconnecting_banner",
            "cancel_reconnect",
            "host_locked_notice",
            "access_revoked_notice",
            "process_exited_notice",
            "reconnect_cancelled_notice",
            "game_mode_label",
            "game_mode_escape_hint",
            "compact_controls_tooltip",
            "capability_gnome_wayland_notice",
            "capability_macos_notice",
            "mute_audio",
            "unmute_audio",
        ):
            en_val = getattr(en, attr)
            pl_val = getattr(pl, attr)
            self.assertTrue(en_val.strip(), f"Missing EN viewer string {attr}")
            self.assertTrue(pl_val.strip(), f"Missing PL viewer string {attr}")
            self.assertNotEqual(en_val, pl_val, f"PL viewer string {attr} should differ from EN")


class TestSharedTouchpadBroker(unittest.TestCase):
    """Single EvdevTouchpadReader shared across multiple windows with race-free focus switching."""

    def test_single_reader_focus_routing_and_lift_on_rapid_focus_switch(self) -> None:
        created_readers: list[MagicMock] = []
        captured_callbacks: list = []

        def fake_factory(on_contacts):
            captured_callbacks.append(on_contacts)
            reader = MagicMock()
            reader.start.return_value = True
            reader.active = True
            reader.status = evdev_touchpad.TouchpadCaptureStatus(
                mode="uinput-proxy", device_name="Test Pad"
            )
            created_readers.append(reader)
            return reader

        broker = evdev_touchpad.SharedTouchpadBroker(reader_factory=fake_factory)
        win_a_events: list[list[tuple[int, int, int]]] = []
        win_b_events: list[list[tuple[int, int, int]]] = []

        status_a = broker.register_window("win-a", win_a_events.append)
        status_b = broker.register_window("win-b", win_b_events.append)

        # Exactly ONE underlying EvdevTouchpadReader created and started
        self.assertEqual(len(created_readers), 1)
        self.assertEqual(status_a.mode, "uinput-proxy")
        self.assertEqual(status_b.mode, "uinput-proxy")
        reader = created_readers[0]
        reader.start.assert_called_once()

        # Focus win-a and emit 3-finger touch frame
        broker.set_window_focused("win-a", True)
        reader.set_window_active.assert_called_with(True)
        captured_callbacks[0]([(0, 1000, 1000), (1, 2000, 1000), (2, 3000, 1000)])
        self.assertEqual(len(win_a_events), 1)
        self.assertEqual(len(win_b_events), 0)

        # Rapid focus switch directly to win-b MUST emit contact lift ([]) to win-a
        # and NOT release/re-grab or recreate the reader!
        reader.set_window_active.reset_mock()
        broker.set_window_focused("win-b", True)
        self.assertEqual(win_a_events[-1], [])
        self.assertEqual(broker.focused_window_id, "win-b")
        # Reader stayed active without ungrabbing during A -> B transition
        for call in reader.set_window_active.call_args_list:
            self.assertNotEqual(call.args, (False,))

        # Subsequent contacts go strictly to win-b
        captured_callbacks[0]([(0, 5000, 5000), (1, 6000, 5000), (2, 7000, 5000)])
        self.assertEqual(len(win_a_events), 2)  # initial + lift only
        self.assertEqual(len(win_b_events), 1)

        # Unfocus win-b lifts win-b contacts and releases grab
        broker.set_window_focused("win-b", False)
        self.assertEqual(win_b_events[-1], [])
        reader.set_window_active.assert_called_with(False)

        # Unregistering win-a does NOT stop reader while win-b is still registered
        broker.unregister_window("win-a")
        reader.stop.assert_not_called()

        # Unregistering last window stops reader cleanly
        broker.unregister_window("win-b")
        reader.stop.assert_called_once()


class TestZeroGtkImportsPreserved(unittest.TestCase):
    """Verify app_core.py and viewer_core.py remain 100% pure stdlib with zero GI/GTK/Gst imports."""

    def test_pure_stdlib_cores(self) -> None:
        base = Path(__file__).resolve().parent
        for filename in ("app_core.py", "viewer_core.py"):
            tree = ast.parse((base / filename).read_text(encoding="utf-8"))
            roots: set[str] = set()
            for node in ast.walk(tree):
                if isinstance(node, ast.Import):
                    for alias in node.names:
                        roots.add(alias.name.split(".")[0])
                elif isinstance(node, ast.ImportFrom) and node.module:
                    roots.add(node.module.split(".")[0])
            for forbidden in ("gi", "Gtk", "Gdk", "Gst", "GLib", "Gio"):
                self.assertNotIn(forbidden, roots, f"{filename} must not import {forbidden}")

    def test_mailbox_clears_disconnect_on_fresh_frame_and_scripts_parse_cleanly(self) -> None:
        mailbox = viewer_core.LatestFrameMailbox()
        mailbox.mark_ended()
        _, _, ended, _ = mailbox.take_pending()
        self.assertTrue(ended)

        fresh = viewer_core.VideoFrame(1, 2, 2, 100, bytes(16))
        mailbox.put_frame(fresh)
        frame, _, ended_after, err_after = mailbox.take_pending()
        self.assertEqual(frame, fresh)
        self.assertFalse(ended_after)
        self.assertIsNone(err_after)

        base = Path(__file__).resolve().parent
        for filename in (
            "app_core.py",
            "viewer_core.py",
            "evdev_touchpad.py",
            "quickmote_linux_app.py",
            "quickmote_linux_viewer.py",
        ):
            src = (base / filename).read_text(encoding="utf-8")
            ast.parse(src, filename=filename)

    def test_viewer_eof_enters_dimmed_reconnect_instead_of_quitting(self) -> None:
        base = Path(__file__).resolve().parent
        viewer_src = (base / "quickmote_linux_viewer.py").read_text(encoding="utf-8")
        # Verify _drain_mailbox enters dimmed reconnect on transient errors/reconnect status while
        # exiting cleanly on permanent QM2E EOS so LinuxWindowSink::finish() never deadlocks.
        drain_start = viewer_src.index("def _drain_mailbox")
        drain_end = viewer_src.index("def _on_fresh_frame_received", drain_start)
        drain_body = viewer_src[drain_start:drain_end]
        self.assertIn("_enter_dimmed_reconnect", drain_body)
        self.assertIn("if config.app_window:", drain_body)
        self.assertIn('"reconnect" in status_lower', drain_body)
        self.assertIn("self._app.quit()", drain_body)


class TestPipeProtocolAudioFraming(unittest.TestCase):
    """Verify QM2A audio packets parse cleanly without desyncing video/telemetry/EOS streams."""

    @staticmethod
    def _make_qm2a(
        sequence: int,
        sample_rate_hz: int,
        channels: int,
        codec: int,
        payload: bytes,
    ) -> bytes:
        import struct

        return (
            viewer_core.PIPE_MAGIC_AUDIO
            + struct.pack("!IQIBBH", len(payload), sequence, sample_rate_hz, channels, codec, 0)
            + payload
        )

    @staticmethod
    def _make_qm2h(sequence: int, width: int, height: int, au: bytes) -> bytes:
        import struct

        payload_len = viewer_core.PIPE_H264_SUBHEADER_BYTES + len(au)
        return (
            viewer_core.PIPE_MAGIC_H264
            + struct.pack("!IQIIIQQ", payload_len, sequence, width, height, 1, 100, 200)
            + au
        )

    def test_qm2a_parses_incrementally_and_in_stream_without_desync(self) -> None:
        import io
        import struct

        opus_a = b"\xfc\x01\x02\x03\x04\x05"
        opus_b = b"\xfc\xaa\xbb\xcc"
        au = b"\x00\x00\x00\x01\x65\x88"

        wire = (
            self._make_qm2a(1, 48_000, 2, viewer_core.PIPE_AUDIO_CODEC_OPUS, opus_a)
            + self._make_qm2h(10, 1280, 720, au)
            + self._make_qm2a(2, 48_000, 2, viewer_core.PIPE_AUDIO_CODEC_OPUS, opus_b)
            + viewer_core.PIPE_MAGIC_END_OF_STREAM
            + struct.pack("!I", 0)
        )

        # 1. Incremental byte-by-byte decoding via push()
        dec = viewer_core.PipeProtocolDecoder()
        packets = []
        for idx in range(len(wire)):
            packets.extend(dec.push(wire[idx : idx + 1]))
        self.assertFalse(dec.has_pending_bytes())
        self.assertEqual(len(packets), 4)
        self.assertEqual(
            packets[0],
            viewer_core.AudioPacket(
                sequence=1,
                sample_rate_hz=48_000,
                channels=2,
                codec=viewer_core.PIPE_AUDIO_CODEC_OPUS,
                payload=opus_a,
            ),
        )
        self.assertEqual(packets[0].kind, "audio")
        self.assertIsInstance(packets[1], viewer_core.EncodedVideoFrame)
        self.assertEqual(packets[1].sequence, 10)
        self.assertEqual(packets[1].payload, au)
        self.assertEqual(
            packets[2],
            viewer_core.AudioPacket(
                sequence=2,
                sample_rate_hz=48_000,
                channels=2,
                codec=viewer_core.PIPE_AUDIO_CODEC_OPUS,
                payload=opus_b,
            ),
        )
        self.assertIsInstance(packets[3], viewer_core.EndOfStream)

        # 2. Stream decoding via read_next_packet()
        stream = io.BytesIO(wire)
        stream_packets = []
        while True:
            pkt = viewer_core.PipeProtocolDecoder.read_next_packet(stream)
            if pkt is None:
                break
            stream_packets.append(pkt)
        self.assertEqual(stream_packets, packets)

    def test_qm2a_rejects_empty_oversized_invalid_header_and_truncated(self) -> None:
        import io
        import struct

        with self.assertRaises(viewer_core.PipeProtocolError):
            viewer_core.PipeProtocolDecoder().push(
                viewer_core.PIPE_MAGIC_AUDIO + struct.pack("!I", 0)
            )
        with self.assertRaises(viewer_core.PipeProtocolError):
            viewer_core.PipeProtocolDecoder().push(
                viewer_core.PIPE_MAGIC_AUDIO
                + struct.pack("!I", viewer_core.PIPE_MAX_AUDIO_PAYLOAD_BYTES + 1)
            )
        with self.assertRaises(viewer_core.PipeProtocolError):
            viewer_core.PipeProtocolDecoder().push(
                self._make_qm2a(1, 0, 2, 1, b"\xfc\x01")
            )
        with self.assertRaises(viewer_core.PipeProtocolError):
            viewer_core.PipeProtocolDecoder().push(
                self._make_qm2a(1, 48_000, 0, 1, b"\xfc\x01")
            )
        truncated = self._make_qm2a(1, 48_000, 2, 1, b"\xfc\x01\x02\x03")[:-2]
        with self.assertRaises(viewer_core.PipeProtocolError):
            viewer_core.PipeProtocolDecoder.read_next_packet(io.BytesIO(truncated))

    def test_viewer_wires_audio_player_and_header_mute_toggle(self) -> None:
        base = Path(__file__).resolve().parent
        viewer_src = (base / "quickmote_linux_viewer.py").read_text(encoding="utf-8")

        # GstAudioPlayer class and reader loop integration
        self.assertIn("class GstAudioPlayer:", viewer_src)
        reader_start = viewer_src.index("def _stdin_reader_loop")
        reader_end = viewer_src.index("def _present", reader_start)
        reader_body = viewer_src[reader_start:reader_end]
        self.assertIn("isinstance(packet, AudioPacket)", reader_body)
        self.assertIn("self._audio_player.push(packet)", reader_body)
        self.assertIn("self._audio_player.stop()", reader_body)

        # Session header Mute/Unmute toggle button with symbolic icons, localized tooltip, and active CSS class
        header_start = viewer_src.index("def _session_header")
        header_end = viewer_src.index("def _attach_controllers", header_start)
        header_body = viewer_src[header_start:header_end]
        self.assertIn("self._mute_btn", header_body)
        self.assertIn("audio-volume-high-symbolic", header_body)
        self.assertIn("loc.mute_audio", header_body)
        self.assertIn("_toggle_audio_mute", header_body)

        toggle_start = viewer_src.index("def _toggle_audio_mute")
        toggle_end = viewer_src.index("def _toggle_diagnostics", toggle_start)
        toggle_body = viewer_src[toggle_start:toggle_end]
        self.assertIn("audio-volume-muted-symbolic", toggle_body)
        self.assertIn("audio-volume-high-symbolic", toggle_body)
        self.assertIn("loc.unmute_audio", toggle_body)
        self.assertIn("loc.mute_audio", toggle_body)
        self.assertIn('"active"', toggle_body)

        # Window close teardown stops audio player cleanly
        close_start = viewer_src.index("def _on_close_request")
        close_end = viewer_src.index("def _toggle_view_mode", close_start)
        self.assertIn("self._audio_player.stop()", viewer_src[close_start:close_end])


class TestSavedWorkspacesAndAppBadges(unittest.TestCase):
    """SavedWorkspace persistence, CRUD helpers, target partitioning, app badges, and EN/PL l10n."""

    def test_saved_workspace_persistence_round_trip_and_backward_compatibility(self) -> None:
        # 1. Legacy settings.json without "workspaces" loads cleanly with empty tuple
        legacy = app_core.AppSettings.from_dict(
            {"lang": "pl", "host_port": 4433, "pinned_apps": ["h1::code"]}
        )
        self.assertEqual(legacy.workspaces, ())

        # 2. Malformed "workspaces" field or invalid entries degrade gracefully without crashing
        corrupt_ws = app_core.AppSettings.from_dict(
            {
                "workspaces": [
                    {"workspace_id": "ws-ok", "name": "Coding", "targets": [
                        {
                            "host_device_id": "h1",
                            "app_id": "com.visualstudio.code",
                            "app_name": "VS Code",
                            "host_name": "Ubuntu",
                            "os_kind": "linux",
                        },
                        # Duplicate target key must be deduplicated
                        {
                            "host_device_id": "h1",
                            "app_id": "com.visualstudio.code",
                            "app_name": "VS Code",
                            "host_name": "Ubuntu",
                            "os_kind": "linux",
                        },
                    ]},
                    {"workspace_id": "", "name": "Broken"},
                    "not-an-object",
                ]
            }
        )
        self.assertEqual(len(corrupt_ws.workspaces), 1)
        self.assertEqual(corrupt_ws.workspaces[0].workspace_id, "ws-ok")
        self.assertEqual(len(corrupt_ws.workspaces[0].targets), 1)

        # 3. Also accepts legacy/macOS display_name fallback in WorkspaceTarget.from_dict
        legacy_target = app_core.WorkspaceTarget.from_dict(
            {
                "host_device_id": "h-mac",
                "app_id": "com.apple.Terminal",
                "display_name": "Terminal",
                "host_name": "Mac Studio",
                "os_kind": "MACOS",
            }
        )
        self.assertEqual(legacy_target.app_name, "Terminal")
        self.assertEqual(legacy_target.os_kind, "macos")

        # 4. Full AppSettings JSON save/load round-trip with 0600 permissions & portable no-write
        t_code = app_core.WorkspaceTarget(
            host_device_id="h-linux",
            app_id="com.visualstudio.code",
            app_name="VS Code",
            host_name="Ubuntu Box",
            os_kind="linux",
        )
        t_safari = app_core.WorkspaceTarget(
            host_device_id="h-mac",
            app_id="com.apple.Safari",
            app_name="Safari",
            host_name="Mac Studio",
            os_kind="macos",
        )
        ws_dev = app_core.SavedWorkspace(
            workspace_id="ws-dev",
            name="Daily Dev",
            targets=(t_code, t_safari),
        )
        self.assertEqual(app_core.SavedWorkspace.from_dict(ws_dev.to_dict()), ws_dev)
        self.assertEqual(ws_dev.host_device_ids(), ("h-linux", "h-mac"))

        with tempfile.TemporaryDirectory() as tmp:
            cfg = app_core.AppSettings(lang="pl", workspaces=(ws_dev,))
            saved = app_core.save_settings(cfg, config_dir=tmp)
            self.assertIsNotNone(saved)
            assert saved is not None
            self.assertEqual(stat.S_IMODE(os.stat(saved).st_mode), 0o600)
            reloaded = app_core.load_settings(config_dir=tmp)
            self.assertEqual(reloaded.workspaces, (ws_dev,))

    def test_workspace_crud_helpers_upsert_delete_toggle_and_partition(self) -> None:
        t1 = app_core.WorkspaceTarget("h1", "org.mozilla.firefox", "Firefox", "Ubuntu", "linux")
        t2 = app_core.WorkspaceTarget("h1", "org.gnome.Terminal", "Terminal", "Ubuntu", "linux")
        t3 = app_core.WorkspaceTarget("h2", "com.apple.Safari", "Safari", "Mac Studio", "macos")

        ws1 = app_core.SavedWorkspace("ws-1", "Web", (t1,))
        ws2 = app_core.SavedWorkspace("ws-2", "Ops", (t2,))

        # Upsert insert
        items = app_core.upsert_workspace((), ws1)
        items = app_core.upsert_workspace(items, ws2)
        self.assertEqual([w.workspace_id for w in items], ["ws-1", "ws-2"])

        # Upsert update preserves position and trims whitespace
        ws1_updated = app_core.SavedWorkspace("ws-1", "  Web & Research  ", (t1, t3, t1))
        items = app_core.upsert_workspace(items, ws1_updated)
        self.assertEqual([w.workspace_id for w in items], ["ws-1", "ws-2"])
        self.assertEqual(items[0].name, "Web & Research")
        self.assertEqual(items[0].targets, (t1, t3))

        # Reject empty workspace name
        with self.assertRaises(app_core.AppCoreError):
            app_core.upsert_workspace(items, app_core.SavedWorkspace("ws-bad", "   ", (t1,)))

        # workspaces_for_app lookup
        self.assertEqual(
            [w.workspace_id for w in app_core.workspaces_for_app(items, "h1", "org.mozilla.firefox")],
            ["ws-1"],
        )

        # Toggle adds target when absent and removes when present without touching siblings
        items = app_core.toggle_app_in_workspace(items, "ws-2", t1)
        self.assertTrue(items[1].contains_app("h1", "org.mozilla.firefox"))
        self.assertEqual(
            [w.workspace_id for w in app_core.workspaces_for_app(items, "h1", "org.mozilla.firefox")],
            ["ws-1", "ws-2"],
        )
        items = app_core.toggle_app_in_workspace(items, "ws-2", t1)
        self.assertFalse(items[1].contains_app("h1", "org.mozilla.firefox"))
        self.assertEqual(items[0].targets, (t1, t3))

        # Partition launchable vs unavailable targets (online host vs offline host vs unauthorized)
        devices = [
            app_core.DeviceEntry("h1", "Ubuntu", "100.64.0.1:4433", True, True, True, "direct", "view,control", True, False),
            app_core.DeviceEntry("h2", "Mac Studio", "100.64.0.2:4433", True, False, False, "offline", "view,control", False, False),
        ]
        catalog = [
            app_core.CatalogAppEntry("org.mozilla.firefox", "Firefox", "h1", "Ubuntu", "linux", running=True),
            app_core.CatalogAppEntry("org.gnome.Terminal", "Terminal", "h1", "Ubuntu", "linux", launch_policy="denied"),
        ]
        ws_mixed = app_core.SavedWorkspace("ws-mix", "Mixed", (t1, t2, t3))
        launchable, unavailable = app_core.partition_workspace_targets(ws_mixed, devices, catalog)
        self.assertEqual([e.app_id for e in launchable], ["org.mozilla.firefox"])
        self.assertEqual([t.app_id for t in unavailable], ["org.gnome.Terminal", "com.apple.Safari"])

        # Delete removes matching workspace cleanly
        remaining = app_core.delete_workspace(items, "ws-1")
        self.assertEqual([w.workspace_id for w in remaining], ["ws-2"])
        self.assertEqual(app_core.delete_workspace(remaining, "non-existent"), remaining)

    def test_app_badge_label_and_icon_categories_and_monogram_fallback(self) -> None:
        cases = (
            ("Firefox", "org.mozilla.firefox", "FI", "web-browser-symbolic", "qm-badge-browser"),
            ("Google Chrome", "com.google.Chrome", "GC", "web-browser-symbolic", "qm-badge-browser"),
            ("Terminal", "org.gnome.Terminal", "TE", "utilities-terminal-symbolic", "qm-badge-terminal"),
            ("VS Code", "com.visualstudio.code", "VC", "accessories-text-editor-symbolic", "qm-badge-editor"),
            ("App Center", "snap-store_ubuntu-software", "AC", "system-software-install-symbolic", "qm-badge-store"),
            ("Files", "org.gnome.Nautilus", "FI", "system-file-manager-symbolic", "qm-badge-files"),
            ("Calculator", "org.gnome.Calculator", "CA", "accessories-calculator-symbolic", "qm-badge-calc"),
            ("LibreOffice Calc", "libreoffice-calc", "LC", "x-office-document-symbolic", "qm-badge-docs"),
            ("Slack", "com.slack.Slack", "SL", "mail-unread-symbolic", "qm-badge-comms"),
            ("GIMP", "org.gimp.GIMP", "GI", "applications-graphics-symbolic", "qm-badge-graphics"),
            ("VLC Media Player", "org.videolan.VLC", "VM", "applications-multimedia-symbolic", "qm-badge-media"),
            ("Settings", "org.gnome.Settings", "SE", "preferences-system-symbolic", "qm-badge-system"),
            ("Steam", "com.valvesoftware.Steam", "ST", "applications-games-symbolic", "qm-badge-games"),
            ("Acme Studio", "com.acme.tool", "AS", "application-x-executable-symbolic", "qm-badge-neutral"),
            ("", "com.example.zeta", "ZE", "application-x-executable-symbolic", "qm-badge-neutral"),
            ("X", "", "X", "application-x-executable-symbolic", "qm-badge-neutral"),
        )
        for name, app_id, exp_label, exp_icon, exp_accent in cases:
            with self.subTest(name=name, app_id=app_id):
                spec = app_core.app_badge_label_and_icon(name, app_id)
                label, icon_name, accent_class = spec
                self.assertEqual(label, exp_label)
                self.assertEqual(icon_name, exp_icon)
                self.assertEqual(accent_class, exp_accent)
                self.assertTrue(icon_name.endswith("-symbolic"))

    def test_workspace_localization_en_and_pl_keys_complete(self) -> None:
        en = app_core.AppLocalization.for_language("en")
        pl = app_core.AppLocalization.for_language("pl")
        self.assertEqual(set(en.strings.keys()), set(pl.strings.keys()))

        required_distinct = (
            "tab_workspaces",
            "workspace_new",
            "workspace_edit",
            "workspace_delete",
            "workspace_open",
            "workspace_empty_title",
            "workspace_empty_subtitle",
            "workspace_name_label",
            "workspace_name_placeholder",
            "workspace_select_apps",
            "workspace_search_apps_placeholder",
            "workspace_add_to",
            "workspace_new_with_app",
            "workspace_incomplete_warning",
            "workspace_save",
            "workspace_cancel",
            "workspace_dialog_new_title",
            "workspace_dialog_edit_title",
            "workspace_offline_targets_header",
            "workspace_no_apps_available",
            "workspace_err_name_required",
            "workspace_err_no_apps",
            "workspace_confirm_delete_title",
            "workspace_confirm_delete_body",
            "workspace_opening",
            "workspace_nothing_launchable",
            "workspace_app_count_one",
            "workspace_app_count_many",
            "workspace_saved_status",
            "apps_more_actions",
            "apps_clear_filters",
        )
        for key in required_distinct:
            en_val = en.strings[key]
            pl_val = pl.strings[key]
            self.assertTrue(en_val.strip(), f"Empty EN workspace key {key}")
            self.assertTrue(pl_val.strip(), f"Empty PL workspace key {key}")
            self.assertNotEqual(en_val, pl_val, f"Expected localized PL copy for {key}")

    def test_gtk_app_wires_workspaces_and_no_duplicate_pin_in_secondary_menu(self) -> None:
        base = Path(__file__).resolve().parent
        app_src = (base / "quickmote_linux_app.py").read_text(encoding="utf-8")
        # Verify Workspaces tab & editor dialog are wired
        self.assertIn('self._stack.add_named(self._build_workspaces_page(), "workspaces")', app_src)
        self.assertIn('("workspaces", "view-dual-symbolic")', app_src)
        self.assertIn("def _open_workspace_editor_dialog(", app_src)

        # Verify secondary menu contains Add to Workspace + New Workspace + Hide/Unhide, NOT Pin
        menu_start = app_src.index("def _make_app_secondary_menu(")
        menu_end = app_src.index("def _make_catalog_app_card(", menu_start)
        menu_body = app_src[menu_start:menu_end]
        self.assertIn("workspace_add_to", menu_body)
        self.assertIn("workspace_new_with_app", menu_body)
        self.assertIn("_toggle_catalog_hidden", menu_body)
        self.assertNotIn("_toggle_catalog_pin", menu_body)
        self.assertNotIn("btn_pin_app", menu_body)
        self.assertNotIn("btn_unpin_app", menu_body)

    def test_gtk_app_wires_process_supervision_and_shutdown_cleanup(self) -> None:
        base = Path(__file__).resolve().parent
        app_src = (base / "quickmote_linux_app.py").read_text(encoding="utf-8")

        # Short CLI calls use ManagedProcessTracker.run_with_timeout + build_child_env
        run_cli_start = app_src.index("def _run_cli_async(")
        run_cli_end = app_src.index("def _handle_async_success(", run_cli_start)
        run_cli_body = app_src[run_cli_start:run_cli_end]
        self.assertIn("self._process_tracker.run_with_timeout(", run_cli_body)
        self.assertIn("env=build_child_env()", run_cli_body)
        self.assertNotIn("subprocess.run(", run_cli_body)

        # Viewer env & host spawn inject QUICKMOTE_PARENT_PID via build_child_env
        viewer_env_start = app_src.index("def _viewer_environment(")
        viewer_env_end = app_src.index("def _detect_preferred_display_size(", viewer_env_start)
        self.assertIn("build_child_env(", app_src[viewer_env_start:viewer_env_end])

        host_start = app_src.index("def _start_host_process(")
        host_end = app_src.index("def _on_host_start_failed(", host_start)
        self.assertIn("env=build_child_env()", app_src[host_start:host_end])

        # Seamless app launches are tracked for clean teardown on shutdown
        launch_start = app_src.index("def _launch_catalog_app(")
        launch_end = app_src.index("def _render_apps_catalog(", launch_start)
        self.assertIn("self._active_app_sessions.add(proc)", app_src[launch_start:launch_end])
        self.assertIn("self._active_app_sessions.discard(proc)", app_src[launch_start:launch_end])

        # Stop host, disconnect, shutdown, atexit, and SIGINT/SIGTERM use graceful termination
        self.assertIn("atexit.register(", app_src)
        self.assertIn("signal.SIGINT", app_src)
        self.assertIn("signal.SIGTERM", app_src)

        shutdown_start = app_src.index("def _shutdown_all_processes(")
        shutdown_end = app_src.index("def _on_shutdown(", shutdown_start)
        shutdown_body = app_src[shutdown_start:shutdown_end]
        self.assertIn("self._process_tracker.terminate_all(", shutdown_body)
        self.assertIn("terminate_process_gracefully", shutdown_body)
        self.assertIn("self._active_app_sessions", shutdown_body)
        self.assertIn("self._active_sessions", shutdown_body)
        self.assertIn("self._host_proc", shutdown_body)


if __name__ == "__main__":
    unittest.main()
