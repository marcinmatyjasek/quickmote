"""Native desktop checks. Run under xvfb-run on Ubuntu with the GTK4 bindings installed."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

from app_core import StatusSnapshot, TailscaleSummary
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

    def test_network_setup(self):
        with tempfile.TemporaryDirectory() as profile:
            ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(profile)))
            ui._app.set_application_id("dev.quickmote.NetworkTest")
            ui._refresh_all = lambda: None
            ui._app.register()
            ui._app.activate()
            self.addCleanup(ui._window.destroy)
            for status, expected in (("needs_approval", ["Check again"]),
                                     ("needs_login", ["Sign in to Tailscale", "Check again"]),
                                     ("not_installed", ["Install Tailscale", "Check again"])):
                network = TailscaleSummary(False, status, 0, 0, 0, 0)
                ui._status = StatusSnapshot(1, None, None, "standard", 0, 0, network)
                ui._apply_language("en")
                buttons = [w for w in ui._setup.get_last_child() if isinstance(w, self.Gtk.Button)]
                self.assertEqual([b.get_label() for b in buttons], expected)
            with patch("urllib.request.urlopen", side_effect=TimeoutError), patch.object(
                self.Gtk, "show_uri"
            ) as show:
                buttons[0].emit("clicked")
                for _ in range(20):
                    self.layout()
                    if show.called:
                        break
                show.assert_called_once_with(ui._window, "https://tailscale.com/download/linux", 0)
            online = TailscaleSummary(True, "available", 0, 0, 0, 0)
            ui._status = StatusSnapshot(1, None, None, "standard", 0, 0, online)
            ui._apply_language("en")
            self.assertFalse(ui._banner_box.get_visible())
            self.assertEqual(ui._setup.get_last_child().get_first_child().get_label(),
                             "Connect to another computer")

    def test_dashboard_navigation_filters_and_pairing(self):
        profile = tempfile.TemporaryDirectory()
        self.addCleanup(profile.cleanup)
        with patch.object(desktop, "resolve_quickmote_binary", return_value=Path("/bin/true")), \
                patch("app_core.locale.getlocale", return_value=("en_US", "UTF-8")):
            ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(profile.name)))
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

    def test_stop_while_resolving_prevents_a_late_host_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            marker = Path(tmp) / "started"
            cli = Path(tmp) / "host"
            cli.write_text(f'#!/bin/sh\ntouch "{marker}"\n')
            cli.chmod(0o700)
            with patch.object(desktop, "resolve_quickmote_binary", return_value=cli):
                ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(tmp)))
            ui._app.set_application_id("dev.quickmote.HostTest")
            ui._refresh_all = lambda: None
            ui._app.register()
            ui._app.activate()
            self.addCleanup(ui._window.destroy)
            waiting = threading.Event()
            resume = threading.Event()

            def resolve():
                waiting.set()
                resume.wait(2)
                return "127.0.0.1:4433"

            ui._resolve_host_bind_address = resolve
            ui._host_switch.set_active(True)
            self.assertTrue(waiting.wait(2))
            ui._host_switch.set_active(False)
            self.layout()
            resume.set()
            self.layout()
            self.assertFalse(marker.exists())

    def test_connection_waits_for_a_frame_before_showing_disconnect(self):
        with tempfile.TemporaryDirectory() as tmp:
            cli = Path(tmp) / "viewer"
            # Keep the paired session alive until the user disconnects, even on a slow first GTK frame.
            cli.write_text("""#!/bin/sh
if [ "$1" = disconnect ]; then exit 0; fi
if read -r code; then exit 0; fi
echo QUICKMOTE_CLIENT_EVENT presented >&2
exec sleep 30
""")
            cli.chmod(0o700)
            with patch.object(desktop, "resolve_quickmote_binary", return_value=cli):
                ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(tmp)))
            ui._app.set_application_id("dev.quickmote.SessionTest")
            ui._refresh_all = lambda: None
            ui._app.register()
            ui._app.activate()
            self.addCleanup(ui._window.destroy)
            peer = desktop.DeviceEntry("peer", "Office", "192.0.2.1:4433", True,
                                       True, True, "direct", "view", True, False)
            ui._devices = [peer]
            ui._connect_device(peer)
            def action():
                _, _, rows = ui._sections["section_favorites"]
                return next(widget for widget in rows.get_first_child()
                            if widget.has_css_class("qm-disconnect"))
            self.assertEqual(action().get_label(), ui._t("btn_cancel"))
            for _ in range(8):
                self.layout()
                if action().get_label() == ui._t("btn_disconnect"):
                    break
            self.assertEqual(action().get_label(), ui._t("btn_disconnect"))
            action().emit("clicked")
            ui._active_sessions["peer"].wait(timeout=3)
            self.layout()
            ui._devices = []
            ui._settings.portable = True
            ui._connect_device(desktop.DeviceEntry("guest", "Guest", "192.0.2.1:4433", False,
                                                  False, True, "manual", None, False, False), "ABCD-EFGH")
            self.assertTrue(any(section.get_visible() for section, _, _ in ui._sections.values()))
            ui._active_sessions["guest"].wait(timeout=3)
            self.layout()
            self.assertTrue(ui._empty.get_visible())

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

    def test_gesture_preference_applies_to_new_and_active_sessions(self):
        profile = tempfile.TemporaryDirectory()
        self.addCleanup(profile.cleanup)
        ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(profile.name)))
        ui._app.set_application_id("dev.quickmote.GestureTest")
        ui._refresh_all = lambda: None
        ui._app.register()
        ui._app.activate()
        self.addCleanup(ui._window.destroy)
        ui._nav["settings"][0].emit("clicked")

        def capture_switch():
            return next(
                row.get_first_child().get_mnemonic_widget()
                for panel in ui._settings_container for row in panel
                if isinstance(row, self.Gtk.Box) and isinstance(row.get_first_child(), self.Gtk.Label)
                and row.get_first_child().get_label() == ui._t("settings_capture_gestures")
            )

        def save_capture(enabled):
            capture_switch().set_active(enabled)
            ui._settings_container.get_last_child().get_last_child().emit("clicked")
            self.layout()

        self.assertTrue(capture_switch().get_active())
        launch_env = ui._viewer_environment()
        self.assertEqual(launch_env["QUICKMOTE_CAPTURE_GESTURES"], "1")
        save_capture(False)
        self.assertFalse(capture_switch().get_active())
        env = ui._viewer_environment()
        self.assertEqual(env["QUICKMOTE_CAPTURE_GESTURES"], "0")
        if ui._app.get_dbus_connection() is not None:
            # A reconnect inherits the original environment even after a settings change.
            env = launch_env
        with patch.dict(os.environ, env), patch.object(viewer, "EvdevTouchpadReader") as reader, \
                patch.object(viewer, "InputPipeWriter") as writer:
            reader.return_value.status = viewer.TouchpadCaptureStatus(mode="uinput-proxy")
            writer.return_value.events_sent = 0
            session = viewer._create_gtk_viewer(viewer.ViewerConfig(lang="pl", enable_input=True))
            session._app.set_application_id("dev.quickmote.GestureViewerTest")
            session._reader_started = True
            session._app.register()
            session._app.activate()
            self.addCleanup(session._window.destroy)
            session._hud_btn.emit("clicked")
            self.layout()
            reader.assert_not_called()
            self.assertIn("Wyłączone w preferencjach", session._hud_label.get_label())
            session._enqueue_decoded_frame(viewer.VideoFrame(1, 320, 200, 0, bytes(320 * 200 * 4)))
            for _ in range(20):
                self.layout()
                if session._video_width and session._picture.get_width() and session._picture.get_height():
                    break
            self.assertEqual(session._video_width, 320)
            with patch.object(session._window, "is_active", return_value=True):
                session._on_pointer_enter(
                    None, session._picture.get_width() / 2, session._picture.get_height() / 2
                )
                self.assertTrue(session._on_scroll(None, 0, 1))
            self.assertFalse(session._emit_touchpad_contacts([(0, 100, 100)]))
            if ui._app.get_dbus_connection() is None:
                self.skipTest("Live preference updates require a session bus")
            # D-Bus delivery can take more than one layout cycle on a busy runner.
            def wait_for_capture(enabled):
                for _ in range(20):
                    if session._capture_gestures == enabled:
                        return
                    self.layout()
                self.assertEqual(session._capture_gestures, enabled)

            save_capture(True)
            wait_for_capture(True)
            reader.return_value.start.assert_called_once()
            self.assertEqual(len(session._gesture_controllers), 2)
            self.assertTrue(session._emit_touchpad_contacts([(0, 100, 100)]))
            save_capture(False)
            wait_for_capture(False)
            reader.return_value.stop.assert_called_once()
            self.assertEqual(session._gesture_controllers, [])
            release = writer.return_value.write_packet.call_args.args[0]
            self.assertEqual(release[:4], b"QM3T")
            self.assertEqual(release[-1], 0)
            self.assertFalse(session._emit_touchpad_contacts([(0, 100, 100)]))
            with patch.object(session._window, "is_active", return_value=True):
                session._on_pointer_enter(None, 320, 320)
                self.assertTrue(session._on_scroll(None, 0, 1))

    def test_seamless_fits_video_once_and_discards_superseded_pointer_positions(self):
        with patch.object(viewer, "InputPipeWriter") as writer, \
                patch.dict(os.environ, {"QUICKMOTE_CAPTURE_GESTURES": "0"}):
            ui = viewer._create_gtk_viewer(viewer.ViewerConfig(lang="pl", app_window=True, enable_input=True))
            ui._reader_started = True
            ui._app.set_application_id("dev.quickmote.SeamlessTest")
            ui._app.register()
            ui._app.activate()
            self.addCleanup(ui._window.destroy)
            self.layout()
            frame = viewer.VideoFrame(1, 960, 600, 0, bytes(960 * 600 * 4))
            ui._enqueue_decoded_frame(frame)
            self.layout()
            picture = ui._picture
            self.assertAlmostEqual(picture.get_width(), picture.get_height() * 1.6, delta=1)
            self.assertEqual(ui._viewport.mode, viewer.VIEW_MODE_FIT)
            ui._window.set_default_size(850, 520)
            self.layout()
            manual_size = ui._window.get_default_size()
            ui._enqueue_decoded_frame(frame)
            self.layout()
            self.assertEqual(ui._window.get_default_size(), manual_size)
            with patch.object(viewer, "monotonic_us", return_value=viewer.monotonic_us() + 100000):
                ui._send_pointer_norm((1, 1))
                ui._send_pointer_norm((2, 2))
                ui._send_pointer_norm((1, 1))
                self.assertIsNone(ui._pending_pointer_norm)
                ui._send_pointer_norm((3, 3))
                gesture = self.Gtk.GestureClick()
                with patch.object(viewer, "gdk_button_to_mouse_button", return_value="left"), \
                        patch.object(ui._window, "is_active", return_value=True):
                    ui._emit_mouse_button(gesture, "pressed", 50, 50)
                self.assertIsNone(ui._pending_pointer_norm)
                self.assertIsNone(ui._pointer_flush_source_id)
                self.assertEqual(writer.return_value.write_packet.call_args.args[0][:4], b"QM3I")
            ui._enter_dimmed_reconnect("test")
            self.assertTrue(ui._reconnect_box.get_visible())

    def pointer_session(self, *, embedded=True):
        with patch.object(viewer, "InputPipeWriter") as writer:
            session = viewer._create_gtk_viewer(
                viewer.ViewerConfig(enable_input=True, hide_local_cursor=embedded)
            )
        # Simulate focus explicitly because Xvfb has no window manager.
        session._window = Mock()
        session._window.is_active.return_value = True
        session._picture = self.Gtk.Picture()
        session._picture.get_width = lambda: 1280
        session._picture.get_height = lambda: 720
        session._video_width, session._video_height = 1920, 1200
        self.addCleanup(session._stop_pointer_timers)
        return session, writer.return_value.write_packet

    def test_clipboard_updates_leave_pointer_captured_until_real_focus_loss(self):
        peer, sock = socket.socketpair()
        self.addCleanup(peer.close)
        self.addCleanup(sock.close)
        # Keep the user's clipboard untouched even outside Xvfb.
        clipboard = Mock()
        clipboard.read_text_finish.side_effect = lambda result: result
        clipboard.read_text_async.side_effect = lambda _, cb, gen: cb(clipboard, "local", gen)
        session, send = self.pointer_session()
        session._on_pointer_enter(None, 640, 360)
        send.reset_mock()
        with patch.dict(os.environ, QUICKMOTE_CLIPBOARD_FD=str(sock.detach())):
            bridge = viewer.ViewerClipboard.from_environment(clipboard, self.GLib)
        self.addCleanup(bridge.close)
        session._clipboard = bridge
        self.layout()
        peer.settimeout(1)
        self.assertEqual(peer.recv(9), b"\0\0\0\x05local")
        peer.sendall(b"\0\0\0\x06remote")
        self.layout()
        clipboard.set.assert_called_once_with("remote")
        self.assertTrue(session._local_cursor_hidden)
        send.assert_not_called()
        session._window.is_active.return_value = False
        session._on_window_active_changed(session._window, None)
        self.assertFalse(session._local_cursor_hidden)
        self.assertEqual(json.loads(send.call_args.args[0][8:])["kind"], "release_all")
        session._handle_terminal_state("revoked")
        self.assertEqual(peer.recv(1), b"")

    def test_wayland_clipboard_observes_only_real_presses_and_never_consumes(self):
        from gi.repository import Gdk
        session, _ = self.pointer_session()
        session._clipboard = Mock(input_seen=False)
        event = Mock()
        event.get_event_type.return_value = Gdk.EventType.MOTION_NOTIFY
        self.assertFalse(session._on_clipboard_event(None, event))
        session._clipboard.input_serial_available.assert_not_called()
        for kind in (Gdk.EventType.BUTTON_PRESS, Gdk.EventType.KEY_PRESS, Gdk.EventType.TOUCH_BEGIN):
            event.get_event_type.return_value = kind
            self.assertFalse(session._on_clipboard_event(None, event))
        self.assertEqual(session._clipboard.input_serial_available.call_count, 3)

    def test_embedded_cursor_tracks_mouse_independently_of_keyboard(self):
        for embedded in (False, True):
            session, send = self.pointer_session(embedded=embedded)
            session._on_pointer_enter(None, 640, 360)
            self.assertEqual(session._picture.get_cursor() is not None, embedded)
            self.assertEqual(send.call_args.args[0][:4], b"QM3P")
            session._toggle_keyboard_capture()
            self.assertFalse(session._keyboard_captured)
            self.assertEqual(session._picture.get_cursor() is not None, embedded)
            send.reset_mock()
            session._last_pointer_ts_us = 0
            session._on_pointer_motion(None, 660, 360)
            self.assertEqual(send.call_args.args[0][:4], b"QM3P")
            session._on_pointer_leave(None)
            self.assertIsNone(session._picture.get_cursor())

    def test_focus_reconnect_and_enter_resync_once_without_motion(self):
        session, send = self.pointer_session()
        session._video_width = 0
        session._on_pointer_enter(None, 640, 360)
        send.assert_not_called()
        self.assertIsNone(session._picture.get_cursor())
        frame = viewer.VideoFrame(1, 320, 200, 0, bytes(320 * 200 * 4))
        session._enqueue_decoded_frame(frame)
        self.layout()
        send.assert_called_once()
        self.assertIsNotNone(session._picture.get_cursor())
        session._window.is_active.return_value = False
        session._on_window_active_changed(session._window, None)
        send.reset_mock()
        session._on_pointer_motion(None, 832, 360)
        self.assertIsNone(session._picture.get_cursor())
        send.assert_not_called()
        session._window.is_active.return_value = True
        session._on_window_active_changed(session._window, None)
        send.assert_called_once()
        self.assertEqual(send.call_args.args[0][8:12], bytes.fromhex("aaaa8000"))
        session._enter_dimmed_reconnect("test")
        send.reset_mock()
        self.assertIsNone(session._picture.get_cursor())
        session._on_pointer_motion(None, 832, 360)
        send.assert_not_called()
        for _ in range(2):
            session._enqueue_decoded_frame(frame)
            self.layout()
        send.assert_called_once()
        self.assertIsNotNone(session._picture.get_cursor())
        session._handle_terminal_state("revoked")
        self.assertIsNone(session._picture.get_cursor())

    def test_black_bars_and_release_outside_image(self):
        session, send = self.pointer_session()
        click = Mock()
        click.get_current_button.return_value = 1
        session._on_pointer_enter(None, 10, 360)
        session._on_mouse_pressed(click, 1, 10, 360)
        session._on_mouse_released(click, 1, 80, 360)
        self.assertIsNone(session._picture.get_cursor())
        self.assertFalse(session._on_scroll(None, 0, 1))
        send.assert_not_called()

        session._on_mouse_pressed(click, 1, 640, 360)
        session._on_pointer_motion(None, 1220, 360)
        self.assertIsNone(session._picture.get_cursor())
        session._on_pointer_leave(None)
        session._on_mouse_released(click, 1, 1300, 360)
        self.assertIsNone(session._picture.get_cursor())
        down, up = [json.loads(c.args[0][8:]) for c in send.call_args_list]
        self.assertEqual((down["state"], up["state"]), ("pressed", "released"))
        self.assertEqual(up["x_norm"], 65535)
        self.assertFalse(session._pressed_mouse_buttons)
        session._on_mouse_pressed(click, 1, 640, 360)
        session._on_mouse_cancelled(click, None)
        self.assertFalse(session._pressed_mouse_buttons)
        self.assertEqual(json.loads(send.call_args.args[0][8:])["kind"], "release_all")

    def test_edge_pan_and_queued_motion_stop_on_focus_loss_and_reconnect(self):
        session, send = self.pointer_session()
        session._viewport.set_zone("center")
        session._video_width = 3840
        with patch.object(viewer, "monotonic_us", return_value=100_000):
            session._on_pointer_enter(None, 10, 360)
            session._on_pointer_motion(None, 11, 360)
        self.assertIsNotNone(session._edge_pan_source_id)
        self.assertIsNotNone(session._pointer_flush_source_id)
        session._window.is_active.return_value = False
        session._on_window_active_changed(session._window, None)
        self.assertIsNone(session._edge_pan_source_id)
        self.assertIsNone(session._pointer_flush_source_id)
        send.reset_mock()
        session._on_pointer_motion(None, 12, 360)
        self.assertIsNone(session._edge_pan_source_id)
        self.assertFalse(session._on_edge_pan_tick())
        self.assertFalse(session._flush_pending_pointer())
        send.assert_not_called()
        session._window.is_active.return_value = True
        session._enter_dimmed_reconnect()
        send.reset_mock()
        session._on_pointer_motion(None, 13, 360)
        self.assertIsNone(session._edge_pan_source_id)
        self.assertFalse(session._on_edge_pan_tick())
        send.assert_not_called()

    def test_wayland_sample_uses_latest_position_until_idle_or_leave(self):
        session, send = self.pointer_session()
        from gi.repository import Gdk
        display = session._window.get_display.return_value
        display.__gtype__ = Mock()
        display.__gtype__.name = "GdkWaylandDisplay"
        session._window.get_surface_transform.return_value = (5, 5)
        session._window.pick.return_value = session._picture
        session._window.translate_coordinates.side_effect = lambda _p, x, y: (x, y - 45)
        ctrl = Mock()
        device = ctrl.get_current_event_device.return_value
        device.get_source.return_value = Gdk.InputSource.MOUSE
        surface = session._window.get_surface()
        device.get_surface_at_position.return_value = (surface, 645, 410)
        session._on_pointer_motion(ctrl, 620, 360)
        self.assertEqual(session._pointer_widget_pos, (640, 360))
        self.assertIsNotNone(session._pointer_sample_source_id)
        send.assert_called_once()
        device.get_surface_at_position.return_value = (surface, 665, 410)
        self.layout()
        self.assertEqual(session._pointer_widget_pos, (660, 360))
        self.assertIsNone(session._pointer_sample_source_id)
        self.assertEqual(send.call_count, 2)
        session._on_pointer_motion(ctrl, 625, 360)
        self.assertEqual(session._pointer_widget_pos, (660, 360))
        self.assertEqual(send.call_count, 2)
        device.get_surface_at_position.return_value = (None, 0, 0)
        session._on_pointer_motion(ctrl, 625, 360)
        self.assertIsNone(session._pointer_sample_source_id)
        self.assertIsNone(session._picture.get_cursor())
        self.assertEqual(send.call_count, 2)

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

    def test_setup_shows_roles_then_opens_the_selected_peer_without_manual_address(self):
        profile = tempfile.TemporaryDirectory()
        self.addCleanup(profile.cleanup)
        with patch.object(desktop, "resolve_quickmote_binary", return_value=Path("/bin/true")), \
                patch("app_core.locale.getlocale", return_value=("en_US", "UTF-8")):
            ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(profile.name)))
        ui._app.set_application_id("dev.quickmote.SetupTest")
        ui._refresh_all = lambda: None
        ui._app.register()
        ui._app.activate()
        self.addCleanup(ui._window.destroy)
        self.layout()

        def descendants(widget):
            yield widget
            child = widget.get_first_child()
            while child is not None:
                yield from descendants(child)
                child = child.get_next_sibling()

        labels = [v.get_label() for v in descendants(ui._window) if isinstance(v, self.Gtk.Button)]
        self.assertIn("Share this computer", labels)
        self.assertIn("Connect to another computer", labels)
        ui._devices = [desktop.DeviceEntry("peer", "Office", "192.0.2.1", False,
                                           False, True, "direct", None, False, False)]
        ui._add_device_btn.emit("clicked")
        dialog = next(w for w in self.Gtk.Window.list_toplevels() if w.get_transient_for() == ui._window)
        self.addCleanup(dialog.destroy)
        widgets = list(descendants(dialog))
        picker = next(v for v in widgets if isinstance(v, self.Gtk.DropDown))
        picker.set_selected(1)
        next(v for v in widgets if isinstance(v, self.Gtk.Expander)).set_expanded(True)
        widgets = list(descendants(dialog))
        entries = [v for v in widgets if isinstance(v, self.Gtk.Entry)]
        self.assertIn("192.0.2.1:4433", [v.get_text() for v in entries])
        next(w for w in entries if w.get_placeholder_text() == ui._t("paste")).set_text("ABCD-EFGH")
        with patch.object(ui, "_run_cli_async") as run, patch.object(ui, "_connect_device") as connect:
            submit = dialog.get_child().get_last_child().get_last_child()
            submit.emit("clicked")
            submit.get_prev_sibling().emit("clicked")
            run.call_args.args[1]('{"paired":true,"host_name":"Office","host_device_id":"peer","address":"192.0.2.1:4433",'
                                  '"host_fingerprint":"test","permissions":"view","confirmation_code":"123456"}')
            connect.assert_not_called()
        share = next(v for v in descendants(ui._window) if isinstance(v, self.Gtk.Button)
                     and v.get_label() == "Share this computer")
        share.emit("clicked")
        prompt = next(w for w in self.Gtk.Window.list_toplevels()
                      if w.get_transient_for() == ui._window and w.get_visible())
        self.addCleanup(prompt.destroy)
        self.assertIn("Allow access and show code",
                      [v.get_label() for v in descendants(prompt) if isinstance(v, self.Gtk.Button)])
        self.assertFalse(ui._host_switch.get_active())
        prompt.destroy()
        ui._on_host_event(desktop.HostEvent(kind="paired", detail="Office"), "192.0.2.1:4433")
        self.assertTrue(any(isinstance(w, self.Gtk.Entry) and w.get_placeholder_text() == "Type here to test remote control"
                            for w in descendants(ui._window)))

    def test_create_gtk_app_applies_default_gsk_renderer_before_loading_gtk(self):
        events: list[str] = []

        def fake_apply() -> None:
            events.append("apply_gsk")

        def fake_load() -> int:
            events.append("load_gtk")
            return 2

        with patch.object(desktop, "apply_default_gsk_renderer", side_effect=fake_apply), \
                patch.object(desktop, "load_gtk_or_report", side_effect=fake_load):
            rc = desktop._create_gtk_app(desktop.AppCliConfig())

        self.assertEqual(rc, 2)
        self.assertEqual(events, ["apply_gsk", "load_gtk"])

    def test_workspaces_layout_compact_cards_and_wrapping_chips(self):
        from app_core import CatalogAppEntry, SavedWorkspace, WorkspaceTarget

        profile = tempfile.TemporaryDirectory()
        self.addCleanup(profile.cleanup)
        with patch.object(desktop, "resolve_quickmote_binary", return_value=Path("/bin/true")):
            ui = desktop._create_gtk_app(desktop.AppCliConfig(config_dir=Path(profile.name), lang="pl"))
        ui._app.set_application_id("dev.quickmote.WorkspacesLayoutTest")
        ui._refresh_all = lambda: None
        ui._refresh_apps_catalog = lambda target=None: None
        ui._app.register()
        ui._app.activate()
        self.addCleanup(ui._window.destroy)
        ui._window.set_default_size(960, 620)

        mac_dev = desktop.DeviceEntry(
            "mac-1", "MacBook Pro (Studio)", "192.0.2.10:4433",
            True, True, True, "direct", "control", True, False,
        )
        lin_dev = desktop.DeviceEntry(
            "lin-1", "linux-box", "192.0.2.20:4433",
            True, False, True, "direct", "control", True, False,
        )
        ui._devices = [mac_dev, lin_dev]
        ui._catalog_apps = [
            CatalogAppEntry("com.mitchellh.ghostty", "Ghostty", "lin-1", "linux-box", "linux", running=True),
            CatalogAppEntry("dev.zed.Zed", "Zed", "lin-1", "linux-box", "linux", running=True),
            CatalogAppEntry("app.zen_browser.zen", "Zen Browser", "lin-1", "linux-box", "linux", running=False),
            CatalogAppEntry("com.google.antigravity", "Antigravity", "mac-1", "MacBook Pro (Studio)", "macos", running=True),
            CatalogAppEntry("com.nvidia.geforcenow", "GeForceNOW", "mac-1", "MacBook Pro (Studio)", "macos", running=False),
            CatalogAppEntry("com.mitchellh.ghostty", "Ghostty", "mac-1", "MacBook Pro (Studio)", "macos", running=True),
        ]

        # 1. Single workspace with 3 compact apps (matches macOS reference layout)
        ws_prog = SavedWorkspace(
            workspace_id="ws-prog",
            name="Programowanie",
            targets=(
                WorkspaceTarget("lin-1", "com.mitchellh.ghostty", "Ghostty", "linux-box", "linux"),
                WorkspaceTarget("lin-1", "dev.zed.Zed", "Zed", "linux-box", "linux"),
                WorkspaceTarget("lin-1", "app.zen_browser.zen", "Zen Browser", "linux-box", "linux"),
            ),
        )
        ui._settings.workspaces = (ws_prog,)
        ui._stack.set_visible_child_name("workspaces")
        for lang in ("pl", "en"):
            ui._apply_language(lang)
            self.layout()
            self.assertEqual(ui._workspaces_content.get_valign(), self.Gtk.Align.START)
            self.assertFalse(ui._workspaces_content.compute_expand(self.Gtk.Orientation.VERTICAL))

            card = ui._workspaces_content.get_first_child()
            self.assertIsNotNone(card)
            self.assertEqual(card.get_valign(), self.Gtk.Align.START)
            self.assertFalse(card.get_vexpand())
            self.assertFalse(card.compute_expand(self.Gtk.Orientation.VERTICAL))
            # Card stays compact at natural height instead of stretching to fill the viewport.
            self.assertLess(card.get_height(), 180)

            header = card.get_first_child()
            icon_box = header.get_first_child()
            self.assertFalse(icon_box.compute_expand(self.Gtk.Orientation.HORIZONTAL))
            self.assertFalse(icon_box.compute_expand(self.Gtk.Orientation.VERTICAL))
            actions = header.get_last_child()
            btn_heights = [w.get_height() for w in actions if isinstance(w, self.Gtk.Button)]
            self.assertEqual(len(btn_heights), 3)
            self.assertLessEqual(max(btn_heights) - min(btn_heights), 2)

            chips = card.get_last_child()
            self.assertEqual(chips.get_valign(), self.Gtk.Align.START)
            self.assertFalse(chips.compute_expand(self.Gtk.Orientation.VERTICAL))
            chip_widgets = []
            ch = chips.get_first_child()
            while ch is not None:
                chip_widgets.append(ch)
                ch = ch.get_next_sibling()
            self.assertEqual(len(chip_widgets), 3)
            chip_bounds = []
            for chip in chip_widgets:
                self.assertEqual(chip.get_halign(), self.Gtk.Align.START)
                self.assertFalse(chip.get_hexpand())
                self.assertFalse(chip.compute_expand(self.Gtk.Orientation.HORIZONTAL))
                self.assertFalse(chip.compute_expand(self.Gtk.Orientation.VERTICAL))
                badge = chip.get_first_child()
                self.assertFalse(badge.compute_expand(self.Gtk.Orientation.HORIZONTAL))
                self.assertFalse(badge.compute_expand(self.Gtk.Orientation.VERTICAL))
                ok, rect = chip.compute_bounds(chips)
                self.assertTrue(ok)
                chip_bounds.append(rect)
            # All 3 short chips fit on a single row with tight 8px gaps and natural content widths.
            self.assertEqual(len({round(r.origin.y) for r in chip_bounds}), 1)
            self.assertLess(chip_bounds[1].origin.x - (chip_bounds[0].origin.x + chip_bounds[0].size.width), 12)
            self.assertLess(chip_bounds[2].origin.x - (chip_bounds[1].origin.x + chip_bounds[1].size.width), 12)
            self.assertLess(chip_bounds[0].size.width, card.get_width() * 0.45)

        # 2. Multi-row wrapping with wider host names stays compact and wraps cleanly
        ws_wrap = SavedWorkspace(
            workspace_id="ws-wrap",
            name="test",
            targets=(
                WorkspaceTarget("mac-1", "com.google.antigravity", "Antigravity", "MacBook Pro (Studio)", "macos"),
                WorkspaceTarget("mac-1", "com.nvidia.geforcenow", "GeForceNOW", "MacBook Pro (Studio)", "macos"),
                WorkspaceTarget("mac-1", "com.mitchellh.ghostty", "Ghostty", "MacBook Pro (Studio)", "macos"),
                WorkspaceTarget("lin-1", "com.mitchellh.ghostty", "Ghostty", "linux-box", "linux"),
            ),
        )
        ui._settings.workspaces = (ws_wrap,)
        ui._render_workspaces_page()
        self.layout()
        card = ui._workspaces_content.get_first_child()
        self.assertLess(card.get_height(), 220)
        chips = card.get_last_child()
        ys = []
        ch = chips.get_first_child()
        while ch is not None:
            ok, rect = ch.compute_bounds(chips)
            self.assertTrue(ok)
            self.assertLessEqual(rect.origin.x + rect.size.width, chips.get_width() + 1)
            ys.append(round(rect.origin.y))
            ch = ch.get_next_sibling()
        self.assertGreaterEqual(len(set(ys)), 2)

        # 3. Empty state restores FILL vertical alignment so empty prompt stays centered
        ui._settings.workspaces = ()
        ui._render_workspaces_page()
        self.layout()
        self.assertEqual(ui._workspaces_content.get_valign(), self.Gtk.Align.FILL)

    def test_system_shortcuts_inhibit_skips_windowed_focus_and_survives_focus_loss(self):
        session, _send = self.pointer_session()
        surface = Mock()
        session._window.get_surface.return_value = surface

        # Windowed activation must NOT invoke GNOME's system-shortcut-inhibit prompt.
        session._window.is_active.return_value = True
        session._on_window_active_changed(session._window, None)
        surface.inhibit_system_shortcuts.assert_not_called()
        surface.restore_system_shortcuts.assert_not_called()

        # Entering Game Mode or Fullscreen requests inhibition once.
        session._toggle_game_mode()
        surface.inhibit_system_shortcuts.assert_called_once_with(None)
        self.assertTrue(session._shortcuts_inhibited)

        # Transient focus loss (e.g. GNOME's permission dialog) must NOT cancel inhibition.
        session._window.is_active.return_value = False
        session._on_window_active_changed(session._window, None)
        surface.restore_system_shortcuts.assert_not_called()
        self.assertTrue(session._shortcuts_inhibited)

        # Exiting Game Mode cleanly restores system shortcuts.
        session._toggle_game_mode()
        surface.restore_system_shortcuts.assert_called_once_with()
        self.assertFalse(session._shortcuts_inhibited)

    def test_viewer_window_close_exits_cleanly_in_desktop_and_seamless_modes(self):
        viewer_dir = str(Path(__file__).resolve().parent)
        for app_window in (False, True):
            with self.subTest(app_window=app_window):
                script = (
                    "import os, sys\n"
                    f"sys.path.insert(0, {viewer_dir!r})\n"
                    "import quickmote_linux_viewer as v\n"
                    "from gi.repository import GLib\n"
                    "stream = v.EarlyPipeReader(sys.stdin.fileno())\n"
                    "try:\n"
                    "    cfg = v.ViewerConfig(\n"
                    "        lang='pl',\n"
                    f"        app_window={app_window!r},\n"
                    "        app_resize=True,\n"
                    "        enable_input=True,\n"
                    "    )\n"
                    "    app = v._create_gtk_viewer(cfg, stream)\n"
                    "    assert not isinstance(app, int), f'GTK load failed: {app}'\n"
                    "    def close_when_ready():\n"
                    "        if app._window is None:\n"
                    "            return True\n"
                    "        app._window.close()\n"
                    "        return False\n"
                    "    GLib.timeout_add(60, close_when_ready)\n"
                    "    rc = app.run()\n"
                    "    assert app._reader_thread is None or not app._reader_thread.is_alive()\n"
                    "finally:\n"
                    "    stream.close()\n"
                    "raise SystemExit(rc)\n"
                )
                env = dict(os.environ)
                env["QUICKMOTE_CAPTURE_GESTURES"] = "0"
                proc = subprocess.Popen(
                    [sys.executable, "-c", script],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    env=env,
                )
                try:
                    # Keep stdin open (simulating an idle stream) until the viewer exits.
                    proc.wait(timeout=10.0)
                    stdout = proc.stdout.read()
                    stderr = proc.stderr.read().decode("utf-8", errors="replace")
                finally:
                    for pipe in (proc.stdin, proc.stdout, proc.stderr):
                        if pipe is not None:
                            pipe.close()
                self.assertEqual(
                    proc.returncode,
                    0,
                    f"viewer exited with {proc.returncode} (app_window={app_window}): {stderr}",
                )
                self.assertNotIn("_enter_buffered_busy", stderr)
                self.assertIn(b"QM3I", stdout)
                if app_window:
                    self.assertIn(b'"kind":"app_close"', stdout)
                else:
                    self.assertNotIn(b'"kind":"app_close"', stdout)

        # Explicit Disconnect in seamless mode detaches without emitting app_close.
        detach_script = (
            "import sys\n"
            f"sys.path.insert(0, {viewer_dir!r})\n"
            "import quickmote_linux_viewer as v\n"
            "from gi.repository import GLib\n"
            "stream = v.EarlyPipeReader(sys.stdin.fileno())\n"
            "try:\n"
            "    cfg = v.ViewerConfig(lang='pl', app_window=True, app_resize=True, enable_input=True)\n"
            "    app = v._create_gtk_viewer(cfg, stream)\n"
            "    def detach_when_ready():\n"
            "        if app._window is None:\n"
            "            return True\n"
            "        app._disconnect()\n"
            "        return False\n"
            "    GLib.timeout_add(60, detach_when_ready)\n"
            "    rc = app.run()\n"
            "finally:\n"
            "    stream.close()\n"
            "raise SystemExit(rc)\n"
        )
        env = dict(os.environ)
        env["QUICKMOTE_CAPTURE_GESTURES"] = "0"
        proc = subprocess.Popen(
            [sys.executable, "-c", detach_script],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=env,
        )
        try:
            proc.wait(timeout=10.0)
            stdout = proc.stdout.read()
            stderr = proc.stderr.read().decode("utf-8", errors="replace")
        finally:
            for pipe in (proc.stdin, proc.stdout, proc.stderr):
                if pipe is not None:
                    pipe.close()
        self.assertEqual(proc.returncode, 0, f"detach exited {proc.returncode}: {stderr}")
        self.assertIn(b'"kind":"release_all"', stdout)
        self.assertNotIn(b'"kind":"app_close"', stdout)
