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
        self.assertFalse(gnome_cap.supports_virtual_app_windows)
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
                "--window-id",
                "win-7",
                "--device-badge",
                "Mac Studio",
                "--game-mode",
            ]
        )
        self.assertTrue(cfg.app_window)
        self.assertEqual(cfg.window_id, "win-7")
        self.assertEqual(cfg.device_badge, "Mac Studio")
        self.assertTrue(cfg.game_mode)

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


if __name__ == "__main__":
    unittest.main()
