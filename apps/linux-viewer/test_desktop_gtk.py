"""Native desktop checks. Run under xvfb-run on Ubuntu with the GTK4 bindings installed."""

from pathlib import Path
import sys
import unittest
from unittest.mock import patch

import quickmote_linux_app as desktop
import quickmote_linux_viewer as viewer


class DesktopGtkTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        try:
            import gi

            gi.require_version("Gtk", "4.0")
            gi.require_version("Gdk", "4.0")
            from gi.repository import Gdk, GLib, Gtk
        except (ImportError, ValueError) as exc:
            raise unittest.SkipTest(f"GTK4 unavailable: {exc}") from exc
        if Gdk.Display.get_default() is None:
            raise unittest.SkipTest("A GTK display or Xvfb is required")
        cls.Gtk = Gtk
        cls.GLib = GLib

    def layout(self):
        # Wait for the next GTK frame, including style and size negotiation.
        loop = self.GLib.MainLoop()
        self.GLib.timeout_add(100, loop.quit)
        loop.run()

    def test_dashboard_navigation_filters_and_pairing(self):
        with patch.object(desktop, "resolve_quickmote_binary", return_value=Path("/bin/true")):
            ui = desktop._create_gtk_app(desktop.AppCliConfig(portable=True))
        ui._refresh_all = lambda: None
        ui._app.register()
        ui._app.activate()
        self.addCleanup(ui._window.destroy)
        self.layout()
        self.assertTrue(ui._empty.get_visible())
        self.assertEqual(ui._empty.get_first_child().get_size_request(), (264, 120))
        ui._devices = [
            desktop.DeviceEntry(
                "test",
                "Remote " * 60,
                "192.0.2.1:4433",
                True,
                True,
                True,
                "relayed",
                "view",
                True,
                False,
            ),
            desktop.DeviceEntry(
                "other", "Desktop", None, False, False, False, "manual", None, False, False
            ),
        ]
        ui._window.set_default_size(860, 600)
        for lang in ("en", "pl"):
            ui._apply_language(lang)
            self.layout()
            self.assertLessEqual(ui._window.get_width(), 860)
            self.assertEqual(ui._stack.get_visible_child_name(), "devices")
            favorites, others = ui._sections.values()
            self.assertTrue(favorites[0].get_visible())
            self.assertTrue(others[0].get_visible())
            self.assertFalse(ui._empty.get_visible())
            row = favorites[2].get_first_child()
            self.assertEqual(
                row.get_last_child().get_prev_sibling().get_label(), ui._t("btn_connect")
            )
            self.assertGreaterEqual(row.get_height(), 76)
            ui._online.set_active(True)
            self.assertFalse(others[0].get_visible())
            ui._search_entry.set_text("missing")
            ui._on_search_changed(ui._search_entry)
            self.assertTrue(ui._empty.get_visible())
            self.assertEqual(ui._empty.get_last_child().get_label(), ui._t("reset_filter"))
            ui._empty.get_last_child().emit("clicked")
            ui._on_search_changed(ui._search_entry)
            self.assertTrue(others[0].get_visible())
            for name in ("diagnostics", "settings", "devices"):
                ui._nav[name][0].emit("clicked")
                self.assertEqual(ui._heading.get_label(), ui._t("tab_" + name))
                self.assertEqual(ui._add_device_btn.get_visible(), name == "devices")
            ui._add_device_btn.emit("clicked")
            dialog = next(
                w for w in self.Gtk.Window.list_toplevels() if w.get_transient_for() == ui._window
            )
            try:
                content = dialog.get_child()
                submit = content.get_last_child().get_last_child()
                self.assertEqual(submit.get_label(), ui._t("dialog_pair_remote_submit"))
                # Exercise the QR link path without submitting a network request.
                qr = content.get_first_child().get_next_sibling().get_next_sibling()
                fields = qr.get_next_sibling()
                uri = (
                    "quickmote://pair?host=sample&fp="
                    + "ab" * 32
                    + "&code=ABCD-EFGH&addr=192.0.2.1:4433"
                )
                qr.get_first_child().set_text(uri)
                with patch.object(ui, "_run_cli_async") as run:
                    submit.emit("clicked")
                    command = run.call_args.args[0]
                    self.assertIn("ABCD-EFGH", command)
                    self.assertIn("192.0.2.1:4433", command)
                    self.assertIn("ab" * 32, command)
                    run.call_args.kwargs["on_error"]("test")
                content.get_first_child().get_last_child().set_active(True)
                self.assertFalse(fields.get_first_child().get_visible())
                self.assertEqual(submit.get_label(), ui._t("dialog_add_submit"))
            finally:
                dialog.destroy()

    def test_local_qr_and_optional_dependency_fallback(self):
        ui = desktop._create_gtk_app(desktop.AppCliConfig(portable=True))
        with patch.dict(sys.modules, {"qrcode": None}):
            self.assertIsNone(ui._qr_texture("sample"))
        try:
            __import__("qrcode")
        except ImportError:
            self.skipTest("Install python3-qrcode to check local QR generation")
        texture = ui._qr_texture("sample")
        self.assertEqual(texture.get_width(), texture.get_height())
        self.assertGreater(texture.get_width(), 100)

    def test_session_titlebar_leaves_picture_clickable(self):
        ui = viewer._create_gtk_viewer(viewer.ViewerConfig(lang="pl"))
        ui._reader_started = True  # Never read from the test process's stdin.
        ui._app.register()
        ui._app.activate()
        self.addCleanup(ui._window.destroy)
        self.layout()
        header = ui._window.get_titlebar()
        self.assertTrue(ui._hud_btn.is_ancestor(header))
        self.assertTrue(ui._fullscreen_btn.is_ancestor(header))
        overlay = ui._picture.get_parent()
        for show_hud in (False, True):
            if show_hud:
                ui._hud_btn.emit("clicked")
                self.layout()
            self.assertEqual(ui._hud_revealer.get_reveal_child(), show_hud)
            for x, y in ((1, 0), (overlay.get_width() // 2, 1), (20, 20)):
                self.assertIs(overlay.pick(x, y, self.Gtk.PickFlags.DEFAULT), ui._picture)
