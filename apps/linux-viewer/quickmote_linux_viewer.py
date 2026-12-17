#!/usr/bin/env python3
"""Native Linux GTK4 viewer for Quickmote (Milestone M5).

Reads decoded BGRA8 video frames (``QM2F``), telemetry snapshots (``QM2M``), and
end-of-stream markers (``QM2E``) from ``stdin``, renders them via GTK4
``Gdk.MemoryTexture`` + ``Gtk.Picture``, and optionally captures pointer, scroll,
and keyboard events to ``stdout`` using ``QM3P`` and ``QM3I`` framing.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path
import sys
import threading
import time
from typing import Any, BinaryIO, Callable, Optional, Sequence, TextIO

# Ensure sibling viewer_core.py is importable regardless of working directory.
_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from evdev_touchpad import EvdevTouchpadReader  # noqa: E402
from viewer_core import (  # noqa: E402
    EndOfStream,
    InputPipeEncoder,
    InputPipeError,
    LatestFrameMailbox,
    LocalShortcutMatcher,
    Localization,
    PipeProtocolDecoder,
    PipeProtocolError,
    TelemetrySnapshot,
    TouchpadGestureSynthesizer,
    VIEW_MODE_FIT,
    VIEW_MODE_FIT_HEIGHT,
    VideoFrame,
    ViewerConfig,
    ViewportState,
    bgra_viewport_slice_bounds,
    gdk_button_to_mouse_button,
    gdk_state_to_modifier_flags,
    map_view_to_normalized_viewport,
    parse_cli_args,
    run_self_test,
    scroll_deltas_to_120,
    should_auto_fit_height,
    xkb_hardware_keycode_to_evdev,
)


GTK_INSTALL_HINT = (
    "GTK4 Python bindings (PyGObject) are not available in this environment.\n"
    "On Ubuntu/Debian, install them with:\n"
    "  sudo apt install python3-gi gir1.2-gtk-4.0\n"
)

EVDEV_KEY_RIGHTALT = 100
POINTER_MIN_INTERVAL_US = 4_166  # ~240 Hz cap for pointer motion bursts
TOOLBAR_SHOW_Y_PX = 48.0
TOOLBAR_HIDE_Y_PX = 80.0


def monotonic_us() -> int:
    """Returns a monotonic client timestamp in microseconds."""
    return time.monotonic_ns() // 1_000


def unicode_codepoint_to_char(codepoint: int) -> Optional[str]:
    """Converts a GDK Unicode codepoint to a printable character or ``None``."""
    if not isinstance(codepoint, int) or codepoint <= 0x1F or codepoint == 0x7F:
        return None
    if codepoint > 0x10FFFF:
        return None
    ch = chr(codepoint)
    return ch if ch.isprintable() else None


def format_diagnostics_text(
    telemetry: Optional[TelemetrySnapshot],
    loc: Localization,
    rendered_frames: int,
    input_enabled: bool,
    keyboard_captured: bool,
    local_input_events: int,
) -> str:
    """Formats the toggleable Diagnostics HUD content in English or Polish."""
    if not input_enabled:
        input_state = loc.input_disabled
    elif keyboard_captured:
        input_state = loc.input_active
    else:
        input_state = loc.input_released

    if telemetry is None:
        lines = [
            f"{loc.diagnostics_title}",
            f"{loc.status}: {loc.waiting_for_video_stream}",
            f"{loc.rendered_frames}: {rendered_frames}",
            f"{loc.input_control}: {input_state}",
            f"{loc.input_events_sent}: {local_input_events}",
            loc.shortcut_hint,
        ]
        return "\n".join(lines)

    events_sent = (
        telemetry.input_events_sent
        if telemetry.input_events_sent is not None
        else local_input_events
    )
    lines = [
        f"{loc.diagnostics_title}",
        f"{loc.status}: {telemetry.status_text}",
        f"{loc.resolution}: {telemetry.width} x {telemetry.height}",
        f"{loc.frame_rate}: {telemetry.fps:.1f}",
        f"{loc.codec}: {telemetry.codec}",
        f"{loc.decoder_backend}: {telemetry.decoder_backend}",
        f"{loc.hardware_acceleration}: {loc.yes_no(telemetry.hardware_accelerated)}",
        f"{loc.bitrate}: {telemetry.bitrate_kbps:.0f} kbps",
        f"{loc.network_path}: {telemetry.network_path}",
        f"{loc.rtt}: {telemetry.rtt_ms:.2f} ms",
        f"{loc.dropped_frames}: {telemetry.dropped_frames}",
        f"{loc.capture_latency}: {telemetry.capture_p50_ms:.2f} ms",
        f"{loc.encode_latency}: {telemetry.encode_p50_ms:.2f} ms",
        f"{loc.decode_latency}: {telemetry.decode_p50_ms:.2f} ms",
        f"{loc.render_latency}: {telemetry.render_p50_ms:.2f} ms",
        f"{loc.rendered_frames}: {rendered_frames}",
        f"{loc.input_control}: {input_state}",
        f"{loc.input_events_sent}: {events_sent}",
    ]
    if telemetry.click_to_display_p50_ms is not None:
        lines.append(
            f"{loc.click_to_display_latency}: {telemetry.click_to_display_p50_ms:.2f} ms"
        )
    lines.append(loc.shortcut_hint)
    return "\n".join(lines)


class InputPipeWriter:
    """Thread-safe binary writer for stdout ``QM3P`` and ``QM3I`` packets."""

    def __init__(self, stream: BinaryIO) -> None:
        self._stream = stream
        self._lock = threading.Lock()
        self._closed = False
        self.events_sent = 0

    def write_packet(self, packet: bytes) -> bool:
        """Writes and flushes a framed packet; returns False if the pipe is closed."""
        with self._lock:
            if self._closed:
                return False
            try:
                self._stream.write(packet)
                self._stream.flush()
                self.events_sent += 1
                return True
            except (BrokenPipeError, OSError):
                self._closed = True
                return False


def load_gtk_or_report(
    importer: Callable[[str], Any] = importlib.import_module,
    err_stream: TextIO = sys.stderr,
) -> Any:
    """Imports GTK4/GDK4/GLib/Gio or prints installation guidance and returns exit code 2."""
    try:
        gi = importer("gi")
        gi.require_version("Gtk", "4.0")
        gi.require_version("Gdk", "4.0")
        # PyGObject exposes typelibs via DynamicImporter on `gi.repository.<Namespace>`;
        # importing `gi.repository` alone does not populate `repo.Gtk` attributes.
        gtk = importer("gi.repository.Gtk")
        gdk = importer("gi.repository.Gdk")
        glib = importer("gi.repository.GLib")
        gio = importer("gi.repository.Gio")
        return (gtk, gdk, glib, gio)
    except (ImportError, ValueError, AttributeError) as exc:
        err_stream.write(f"Error: {exc}\n{GTK_INSTALL_HINT}")
        err_stream.flush()
        return 2


def _run_gtk_viewer(config: ViewerConfig) -> int:
    loaded = load_gtk_or_report()
    if isinstance(loaded, int):
        return loaded
    Gtk, Gdk, GLib, Gio = loaded

    loc = Localization.for_language(config.lang)
    shortcuts = LocalShortcutMatcher()
    mailbox = LatestFrameMailbox()
    touchpad_synth = TouchpadGestureSynthesizer()
    input_writer = InputPipeWriter(sys.stdout.buffer) if config.enable_input else None

    class QuickmoteLinuxViewerApp:
        """Native GTK4 viewer window with overlay toolbar, HUD, and QM3 input capture."""

        def __init__(self) -> None:
            self._app = Gtk.Application(
                application_id="dev.quickmote.LinuxViewer",
                flags=Gio.ApplicationFlags.NON_UNIQUE,
            )
            self._app.connect("activate", self._on_activate)

            self._window: Any = None
            self._picture: Any = None
            self._status_label: Any = None
            self._toolbar_revealer: Any = None
            self._hud_revealer: Any = None
            self._hud_label: Any = None
            self._fullscreen_btn: Any = None
            self._view_mode_btn: Any = None
            self._zone_box: Any = None
            self._hud_btn: Any = None
            self._capture_btn: Any = None

            self._video_width = 0
            self._video_height = 0
            self._last_frame_gbytes: Any = None
            self._viewport = ViewportState(mode=VIEW_MODE_FIT, pan_x=0.5)
            self._user_chose_view_mode = False
            self._auto_view_mode_evaluated = False
            self._pointer_widget_pos: Optional[tuple[float, float]] = None
            self._edge_pan_source_id: Optional[int] = None
            self._edge_pan_last_ts = 0.0
            self._rendered_frames = 0
            self._latest_telemetry: Optional[TelemetrySnapshot] = None
            self._is_fullscreen = False
            self._hud_visible = False
            self._keyboard_captured = bool(config.enable_input)
            self._pressed_evdev_keys: set[int] = set()
            self._last_pointer_norm: Optional[tuple[int, int]] = None
            self._last_pointer_ts_us = 0
            self._pending_pointer_norm: Optional[tuple[int, int]] = None
            self._pointer_flush_source_id: Optional[int] = None
            self._local_cursor_hidden = False
            self._blank_cursor: Any = None
            self._shortcuts_inhibited = False
            self._evdev_touchpad: Optional[EvdevTouchpadReader] = None
            self._last_multi_gesture_ts = 0.0
            self._drain_scheduled = False
            self._drain_lock = threading.Lock()
            self._reader_started = False

        def run(self) -> int:
            try:
                return int(self._app.run([]))
            finally:
                if self._evdev_touchpad is not None:
                    self._evdev_touchpad.stop()
                    self._evdev_touchpad = None

        def _install_css(self) -> None:
            css = b"""
            window.quickmote-window {
                background-color: #0b0d12;
            }
            .quickmote-toolbar {
                background-color: rgba(18, 22, 30, 0.88);
                border-radius: 10px;
                padding: 6px 10px;
                margin-top: 10px;
            }
            .quickmote-hud {
                background-color: rgba(14, 18, 26, 0.88);
                color: #e9eef7;
                border-radius: 10px;
                padding: 12px 14px;
                margin: 14px;
                font-family: monospace;
                font-size: 12px;
            }
            .quickmote-status {
                color: #dbe3f0;
                background-color: rgba(14, 18, 26, 0.78);
                border-radius: 8px;
                padding: 10px 16px;
                font-size: 14px;
            }
            """
            provider = Gtk.CssProvider()
            provider.load_from_data(css)
            display = Gdk.Display.get_default()
            if display is not None:
                Gtk.StyleContext.add_provider_for_display(
                    display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
                )

        def _on_activate(self, _app: Any) -> None:
            self._install_css()

            window = Gtk.ApplicationWindow(application=self._app)
            window.set_title(config.resolved_title())
            window.set_default_size(1280, 720)
            window.add_css_class("quickmote-window")
            window.connect("notify::is-active", self._on_window_active_changed)
            window.connect("close-request", self._on_close_request)
            self._window = window

            overlay = Gtk.Overlay()
            window.set_child(overlay)

            picture = Gtk.Picture()
            picture.set_can_shrink(True)
            picture.set_hexpand(True)
            picture.set_vexpand(True)
            if hasattr(picture, "set_content_fit"):
                picture.set_content_fit(Gtk.ContentFit.CONTAIN)
            overlay.set_child(picture)
            self._picture = picture

            # Centered waiting/status banner
            status_label = Gtk.Label(label=loc.waiting_for_video_stream)
            status_label.set_halign(Gtk.Align.CENTER)
            status_label.set_valign(Gtk.Align.CENTER)
            status_label.add_css_class("quickmote-status")
            overlay.add_overlay(status_label)
            self._status_label = status_label

            # Auto-hiding top overlay toolbar
            toolbar_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            toolbar_box.add_css_class("quickmote-toolbar")

            fullscreen_btn = Gtk.Button(label=loc.fullscreen)
            fullscreen_btn.set_focusable(False)
            fullscreen_btn.connect("clicked", lambda _btn: self._toggle_fullscreen())
            toolbar_box.append(fullscreen_btn)
            self._fullscreen_btn = fullscreen_btn

            view_mode_btn = Gtk.Button(label=loc.fit_height)
            view_mode_btn.set_focusable(False)
            view_mode_btn.connect("clicked", lambda _btn: self._toggle_view_mode())
            toolbar_box.append(view_mode_btn)
            self._view_mode_btn = view_mode_btn

            zone_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=4)
            for zone_key, zone_label in (
                ("left", loc.zone_left),
                ("center", loc.zone_center),
                ("right", loc.zone_right),
            ):
                zbtn = Gtk.Button(label=zone_label)
                zbtn.set_focusable(False)
                zbtn.connect("clicked", lambda _btn, z=zone_key: self._set_pan_zone(z))
                zone_box.append(zbtn)
            zone_box.set_visible(False)
            toolbar_box.append(zone_box)
            self._zone_box = zone_box

            hud_btn = Gtk.Button(label=loc.show_diagnostics)
            hud_btn.set_focusable(False)
            hud_btn.connect("clicked", lambda _btn: self._toggle_diagnostics())
            toolbar_box.append(hud_btn)
            self._hud_btn = hud_btn

            if config.enable_input:
                capture_btn = Gtk.Button(label=loc.release_keyboard)
                capture_btn.set_focusable(False)
                capture_btn.connect(
                    "clicked", lambda _btn: self._toggle_keyboard_capture()
                )
                toolbar_box.append(capture_btn)
                self._capture_btn = capture_btn

            disconnect_btn = Gtk.Button(label=loc.disconnect)
            disconnect_btn.set_focusable(False)
            disconnect_btn.connect("clicked", lambda _btn: self._disconnect())
            toolbar_box.append(disconnect_btn)

            toolbar_revealer = Gtk.Revealer()
            toolbar_revealer.set_transition_type(
                Gtk.RevealerTransitionType.SLIDE_DOWN
            )
            toolbar_revealer.set_halign(Gtk.Align.CENTER)
            toolbar_revealer.set_valign(Gtk.Align.START)
            toolbar_revealer.set_reveal_child(False)
            toolbar_revealer.set_child(toolbar_box)
            overlay.add_overlay(toolbar_revealer)
            self._toolbar_revealer = toolbar_revealer

            # Toggleable Diagnostics HUD panel
            hud_label = Gtk.Label(label="")
            hud_label.set_xalign(0.0)
            hud_label.set_selectable(False)
            hud_label.add_css_class("quickmote-hud")
            self._hud_label = hud_label

            hud_revealer = Gtk.Revealer()
            hud_revealer.set_transition_type(Gtk.RevealerTransitionType.CROSSFADE)
            hud_revealer.set_halign(Gtk.Align.END)
            hud_revealer.set_valign(Gtk.Align.START)
            hud_revealer.set_reveal_child(False)
            hud_revealer.set_child(hud_label)
            overlay.add_overlay(hud_revealer)
            self._hud_revealer = hud_revealer

            self._refresh_hud()
            self._attach_controllers(picture, window)

            window.present()
            if config.enable_input and self._evdev_touchpad is None:
                evdev_reader = EvdevTouchpadReader(
                    on_contacts=self._emit_touchpad_contacts
                )
                if evdev_reader.start():
                    self._evdev_touchpad = evdev_reader
                    self._sync_evdev_touchpad()
            if not self._reader_started:
                self._reader_started = True
                reader = threading.Thread(
                    target=self._stdin_reader_loop,
                    name="quickmote-stdin-reader",
                    daemon=True,
                )
                reader.start()

        def _attach_controllers(self, picture: Any, window: Any) -> None:
            # Pointer motion controller (also controls top toolbar reveal and gesture routing)
            motion = Gtk.EventControllerMotion()
            motion.connect("enter", self._on_pointer_enter)
            motion.connect("motion", self._on_pointer_motion)
            motion.connect("leave", self._on_pointer_leave)
            picture.add_controller(motion)

            # Keyboard controller on the top-level window so shortcuts always work
            key_ctrl = Gtk.EventControllerKey()
            key_ctrl.connect("key-pressed", self._on_key_pressed)
            key_ctrl.connect("key-released", self._on_key_released)
            window.add_controller(key_ctrl)

            if config.enable_input:
                click = Gtk.GestureClick()
                click.set_button(0)  # Listen to all mouse buttons (1/2/3/8/9)
                click.connect("pressed", self._on_mouse_pressed)
                click.connect("released", self._on_mouse_released)
                picture.add_controller(click)

                scroll = Gtk.EventControllerScroll.new(
                    Gtk.EventControllerScrollFlags.BOTH_AXES
                )
                scroll.connect("scroll", self._on_scroll)
                picture.add_controller(scroll)

                # Native GTK4 2-finger pinch-to-zoom -> QM3T (CAPTURE phase prevents scroll controller from stealing pinch)
                zoom = Gtk.GestureZoom()
                zoom.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
                zoom.connect("begin", self._on_zoom_begin)
                zoom.connect("scale-changed", self._on_zoom_scale_changed)
                zoom.connect("end", self._on_zoom_end)
                zoom.connect("cancel", self._on_zoom_end)
                picture.add_controller(zoom)

                # Native Wayland/X11 3/4-finger touchpad swipe -> QM3T
                # Note: PyGObject marshals Gtk.EventControllerLegacy::event's GdkEvent arg as
                # None on some GTK4 builds, so _on_legacy_event reads ctrl.get_current_event().
                legacy = Gtk.EventControllerLegacy()
                legacy.connect("event", self._on_legacy_event)
                picture.add_controller(legacy)

        def _schedule_drain(self) -> None:
            with self._drain_lock:
                if self._drain_scheduled:
                    return
                self._drain_scheduled = True
            GLib.idle_add(self._drain_mailbox)

        def _stdin_reader_loop(self) -> None:
            stream = sys.stdin.buffer
            try:
                while True:
                    packet = PipeProtocolDecoder.read_next_packet(stream)
                    if packet is None or isinstance(packet, EndOfStream):
                        mailbox.mark_ended()
                        self._schedule_drain()
                        return
                    if isinstance(packet, VideoFrame):
                        mailbox.put_frame(packet)
                        self._schedule_drain()
                    elif isinstance(packet, TelemetrySnapshot):
                        mailbox.put_telemetry(packet)
                        self._schedule_drain()
            except (PipeProtocolError, OSError) as exc:
                mailbox.mark_error(str(exc))
                self._schedule_drain()

        def _render_current_frame(self) -> None:
            if (
                self._picture is None
                or self._last_frame_gbytes is None
                or self._video_width <= 0
                or self._video_height <= 0
            ):
                return
            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            src_x, src_y, src_w, src_h = self._viewport.compute_crop(
                view_w, view_h, self._video_width, self._video_height
            )
            if (
                src_x == 0
                and src_y == 0
                and src_w == self._video_width
                and src_h == self._video_height
            ):
                texture = Gdk.MemoryTexture.new(
                    self._video_width,
                    self._video_height,
                    Gdk.MemoryFormat.B8G8R8A8,
                    self._last_frame_gbytes,
                    self._video_width * 4,
                )
            else:
                start, length, stride = bgra_viewport_slice_bounds(
                    self._video_width, self._video_height, src_x, src_y, src_w, src_h
                )
                sub = GLib.Bytes.new_from_bytes(self._last_frame_gbytes, start, length)
                texture = Gdk.MemoryTexture.new(
                    src_w,
                    src_h,
                    Gdk.MemoryFormat.B8G8R8A8,
                    sub,
                    stride,
                )
            self._picture.set_paintable(texture)

        def _sync_view_mode_toolbar(self) -> None:
            is_fit_height = self._viewport.mode == VIEW_MODE_FIT_HEIGHT
            if self._view_mode_btn is not None:
                self._view_mode_btn.set_label(
                    loc.fit_screen if is_fit_height else loc.fit_height
                )
            if self._zone_box is not None:
                self._zone_box.set_visible(is_fit_height)

        def _drain_mailbox(self) -> bool:
            with self._drain_lock:
                self._drain_scheduled = False

            frame, telemetry, ended, error = mailbox.take_pending()

            if frame is not None and self._picture is not None:
                self._video_width = frame.width
                self._video_height = frame.height
                self._last_frame_gbytes = GLib.Bytes.new(frame.bgra)
                self._rendered_frames += 1

                if not self._auto_view_mode_evaluated and not self._user_chose_view_mode:
                    view_w = float(self._picture.get_width())
                    view_h = float(self._picture.get_height())
                    if view_w > 0.0 and view_h > 0.0:
                        self._auto_view_mode_evaluated = True
                        if should_auto_fit_height(
                            frame.width, frame.height, view_w, view_h
                        ):
                            self._viewport.mode = VIEW_MODE_FIT_HEIGHT
                            self._viewport.pan_x = 0.5
                            self._sync_view_mode_toolbar()

                self._render_current_frame()
                self._update_local_cursor()
                if self._status_label is not None and self._status_label.get_visible():
                    self._status_label.set_visible(False)

            if telemetry is not None:
                self._latest_telemetry = telemetry

            if self._hud_visible:
                self._refresh_hud()

            if error is not None:
                if self._status_label is not None:
                    self._status_label.set_label(f"{loc.stream_error}: {error}")
                    self._status_label.set_visible(True)
                self._emit_release_all()
                self._app.quit()
                return False

            if ended:
                if self._status_label is not None:
                    self._status_label.set_label(loc.stream_ended)
                    self._status_label.set_visible(True)
                self._emit_release_all()
                self._app.quit()
                return False

            return False

        def _refresh_hud(self) -> None:
            if self._hud_label is None:
                return
            local_events = input_writer.events_sent if input_writer is not None else 0
            text = format_diagnostics_text(
                self._latest_telemetry,
                loc,
                rendered_frames=self._rendered_frames,
                input_enabled=config.enable_input,
                keyboard_captured=self._keyboard_captured,
                local_input_events=local_events,
            )
            self._hud_label.set_label(text)

        def _map_picture_coords(self, x: float, y: float) -> Optional[tuple[int, int]]:
            if self._picture is None or self._video_width <= 0 or self._video_height <= 0:
                return None
            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            if view_w <= 0.0 or view_h <= 0.0:
                return None
            return map_view_to_normalized_viewport(
                x, y, view_w, view_h, self._video_width, self._video_height, self._viewport
            )

        def _stop_edge_pan_timer(self) -> None:
            if self._edge_pan_source_id is not None:
                GLib.source_remove(self._edge_pan_source_id)
                self._edge_pan_source_id = None

        def _ensure_edge_pan_timer(self) -> None:
            if self._edge_pan_source_id is None:
                self._edge_pan_last_ts = time.monotonic()
                self._edge_pan_source_id = GLib.timeout_add(16, self._on_edge_pan_tick)

        def _on_edge_pan_tick(self) -> bool:
            if self._picture is None or self._pointer_widget_pos is None:
                self._edge_pan_source_id = None
                return False
            view_w = float(self._picture.get_width())
            view_h = float(self._picture.get_height())
            if not self._viewport.can_pan_horizontal(
                view_w, view_h, self._video_width, self._video_height
            ):
                self._edge_pan_source_id = None
                return False

            now = time.monotonic()
            dt_s = min(0.05, max(0.001, now - self._edge_pan_last_ts))
            self._edge_pan_last_ts = now

            px, py = self._pointer_widget_pos
            if not self._viewport.edge_pan_step(px, view_w, dt_s):
                self._edge_pan_source_id = None
                return False

            self._render_current_frame()
            if input_writer is not None:
                mapped = self._map_picture_coords(px, py)
                if mapped is not None and mapped != self._last_pointer_norm:
                    now_us = monotonic_us()
                    self._last_pointer_norm = mapped
                    self._last_pointer_ts_us = now_us
                    input_writer.write_packet(
                        InputPipeEncoder.encode_pointer(mapped[0], mapped[1], now_us)
                    )
            return True

        def _get_blank_cursor(self) -> Any:
            if self._blank_cursor is None:
                # 1x1 transparent texture cursor is guaranteed invisible on every Wayland/X11
                # cursor theme (unlike theme-dependent "none" cursor names).
                tex = Gdk.MemoryTexture.new(
                    1,
                    1,
                    Gdk.MemoryFormat.B8G8R8A8,
                    GLib.Bytes.new(b"\x00\x00\x00\x00"),
                    4,
                )
                self._blank_cursor = Gdk.Cursor.new_from_texture(tex, 0, 0, None)
            return self._blank_cursor

        def _update_local_cursor(self) -> None:
            if self._picture is None:
                return
            toolbar_visible = bool(
                self._toolbar_revealer is not None
                and self._toolbar_revealer.get_reveal_child()
            )
            window_active = bool(self._window is not None and self._window.is_active())
            should_hide = (
                config.hide_local_cursor
                and config.enable_input
                and self._keyboard_captured
                and window_active
                and self._pointer_widget_pos is not None
                and not toolbar_visible
                and self._video_width > 0
            )
            if should_hide != self._local_cursor_hidden:
                self._local_cursor_hidden = should_hide
                if should_hide:
                    self._picture.set_cursor(self._get_blank_cursor())
                else:
                    self._picture.set_cursor(None)

        def _sync_system_shortcuts_inhibit(self) -> None:
            if self._window is None:
                return
            surface = self._window.get_surface()
            if surface is None:
                return
            want_inhibit = (
                config.enable_input
                and self._keyboard_captured
                and bool(self._window.is_active())
            )
            if want_inhibit == self._shortcuts_inhibited:
                return
            try:
                if want_inhibit:
                    inhibit = getattr(surface, "inhibit_system_shortcuts", None)
                    if callable(inhibit):
                        inhibit(None)
                        self._shortcuts_inhibited = True
                else:
                    restore = getattr(surface, "restore_system_shortcuts", None)
                    if callable(restore):
                        restore()
                    self._shortcuts_inhibited = False
            except Exception:
                self._shortcuts_inhibited = False

        def _stop_pointer_flush_timer(self) -> None:
            self._pending_pointer_norm = None
            if self._pointer_flush_source_id is not None:
                GLib.source_remove(self._pointer_flush_source_id)
                self._pointer_flush_source_id = None

        def _flush_pending_pointer(self) -> bool:
            self._pointer_flush_source_id = None
            pending = self._pending_pointer_norm
            self._pending_pointer_norm = None
            if input_writer is None or pending is None or pending == self._last_pointer_norm:
                return False
            now_us = monotonic_us()
            self._last_pointer_norm = pending
            self._last_pointer_ts_us = now_us
            input_writer.write_packet(
                InputPipeEncoder.encode_pointer(pending[0], pending[1], now_us)
            )
            return False

        def _send_pointer_norm(self, mapped: tuple[int, int]) -> None:
            if input_writer is None or mapped == self._last_pointer_norm:
                return
            now_us = monotonic_us()
            if (now_us - self._last_pointer_ts_us) < POINTER_MIN_INTERVAL_US:
                self._pending_pointer_norm = mapped
                if self._pointer_flush_source_id is None:
                    self._pointer_flush_source_id = GLib.timeout_add(
                        5, self._flush_pending_pointer
                    )
                return
            self._pending_pointer_norm = None
            self._last_pointer_norm = mapped
            self._last_pointer_ts_us = now_us
            input_writer.write_packet(
                InputPipeEncoder.encode_pointer(mapped[0], mapped[1], now_us)
            )

        def _sync_evdev_touchpad(self) -> None:
            if self._evdev_touchpad is None:
                return
            window_active = bool(self._window is not None and self._window.is_active())
            pointer_inside = self._pointer_widget_pos is not None
            self._evdev_touchpad.set_window_active(
                window_active and self._keyboard_captured and pointer_inside
            )

        def _on_pointer_enter(self, _ctrl: Any, x: float, y: float) -> None:
            self._pointer_widget_pos = (float(x), float(y))
            self._update_local_cursor()
            self._sync_evdev_touchpad()

        def _on_pointer_motion(self, _ctrl: Any, x: float, y: float) -> None:
            was_outside = self._pointer_widget_pos is None
            self._pointer_widget_pos = (float(x), float(y))
            if self._toolbar_revealer is not None:
                if y <= TOOLBAR_SHOW_Y_PX:
                    self._toolbar_revealer.set_reveal_child(True)
                elif y > TOOLBAR_HIDE_Y_PX:
                    self._toolbar_revealer.set_reveal_child(False)
            self._update_local_cursor()
            if was_outside:
                self._sync_evdev_touchpad()

            if self._picture is not None:
                view_w = float(self._picture.get_width())
                view_h = float(self._picture.get_height())
                if self._viewport.can_pan_horizontal(
                    view_w, view_h, self._video_width, self._video_height
                ):
                    margin = view_w * 0.08
                    if x < margin or x > view_w - margin:
                        self._ensure_edge_pan_timer()
                    else:
                        self._stop_edge_pan_timer()

            if input_writer is None:
                return
            mapped = self._map_picture_coords(x, y)
            if mapped is None:
                return
            self._send_pointer_norm(mapped)

        def _on_pointer_leave(self, _ctrl: Any) -> None:
            self._pointer_widget_pos = None
            self._stop_edge_pan_timer()
            if self._toolbar_revealer is not None:
                self._toolbar_revealer.set_reveal_child(False)
            self._update_local_cursor()
            self._sync_evdev_touchpad()

        def _emit_mouse_button(
            self, gesture: Any, state: str, x: float, y: float
        ) -> None:
            if input_writer is None:
                return
            button_name = gdk_button_to_mouse_button(int(gesture.get_current_button()))
            if button_name is None:
                return
            # Suppress spurious libinput tap-to-click (especially 2-finger right-click)
            # triggered during staggered 3/4-finger gesture landing.
            if (
                button_name in ("right", "left")
                and (time.monotonic() - self._last_multi_gesture_ts) < 0.12
            ):
                return
            mapped = self._map_picture_coords(x, y)
            if mapped is None:
                return
            now_us = monotonic_us()
            self._last_pointer_norm = mapped
            self._last_pointer_ts_us = now_us
            input_writer.write_packet(
                InputPipeEncoder.encode_mouse_button(
                    button_name, state, mapped[0], mapped[1], now_us
                )
            )

        def _on_mouse_pressed(
            self, gesture: Any, _n_press: int, x: float, y: float
        ) -> None:
            self._emit_mouse_button(gesture, "pressed", x, y)

        def _on_mouse_released(
            self, gesture: Any, _n_press: int, x: float, y: float
        ) -> None:
            self._emit_mouse_button(gesture, "released", x, y)

        def _on_scroll(self, ctrl: Any, dx: float, dy: float) -> bool:
            if input_writer is None:
                return False
            unit = "wheel"
            get_unit = getattr(ctrl, "get_unit", None)
            surface_unit = getattr(getattr(Gdk, "ScrollUnit", None), "SURFACE", None)
            if callable(get_unit) and surface_unit is not None:
                try:
                    if get_unit() == surface_unit:
                        unit = "surface"
                except Exception:
                    unit = "wheel"
            dx_120, dy_120 = scroll_deltas_to_120(float(dx), float(dy), unit=unit)
            if dx_120 == 0 and dy_120 == 0:
                return False
            input_writer.write_packet(
                InputPipeEncoder.encode_mouse_scroll(dx_120, dy_120, monotonic_us())
            )
            return True

        def _emit_touchpad_contacts(
            self, contacts: Optional[list[tuple[int, int, int]]]
        ) -> bool:
            if input_writer is None or contacts is None:
                return False
            if len(contacts) >= 3:
                self._last_multi_gesture_ts = time.monotonic()
            try:
                pkt = InputPipeEncoder.encode_touchpad_frame(contacts, monotonic_us())
            except InputPipeError:
                return False
            input_writer.write_packet(pkt)
            return True

        def _on_zoom_begin(self, _gesture: Any, _sequence: Any) -> None:
            self._emit_touchpad_contacts(touchpad_synth.on_pinch("begin", 1.0))

        def _on_zoom_scale_changed(self, _gesture: Any, scale: float) -> None:
            self._emit_touchpad_contacts(touchpad_synth.on_pinch("update", float(scale)))

        def _on_zoom_end(self, _gesture: Any, _sequence: Any) -> None:
            self._emit_touchpad_contacts(touchpad_synth.on_pinch("end", 1.0))

        def _touchpad_phase_name(self, phase: Any) -> str:
            if phase == Gdk.TouchpadGesturePhase.BEGIN:
                return "begin"
            if phase == Gdk.TouchpadGesturePhase.UPDATE:
                return "update"
            if phase == Gdk.TouchpadGesturePhase.END:
                return "end"
            if phase == Gdk.TouchpadGesturePhase.CANCEL:
                return "cancel"
            return ""

        def _on_legacy_event(self, ctrl: Any, event: Any) -> bool:
            if input_writer is None:
                return False
            ev = event if event is not None else ctrl.get_current_event()
            if ev is None:
                return False
            ev_type = ev.get_event_type()
            if ev_type != Gdk.EventType.TOUCHPAD_SWIPE:
                return False
            phase = self._touchpad_phase_name(ev.get_gesture_phase())
            n_fingers = int(ev.get_n_fingers())
            dx, dy = ev.get_deltas()
            contacts = touchpad_synth.on_swipe(phase, n_fingers, float(dx), float(dy))
            return self._emit_touchpad_contacts(contacts)

        def _gdk_modifiers(self, state: Any) -> int:
            mod5 = getattr(Gdk.ModifierType, "MOD5_MASK", 0)
            alt_gr = bool(state & mod5) or (
                EVDEV_KEY_RIGHTALT in self._pressed_evdev_keys
            )
            return gdk_state_to_modifier_flags(
                shift=bool(state & Gdk.ModifierType.SHIFT_MASK),
                ctrl=bool(state & Gdk.ModifierType.CONTROL_MASK),
                alt=bool(state & Gdk.ModifierType.ALT_MASK),
                super_key=bool(state & Gdk.ModifierType.SUPER_MASK),
                alt_gr=alt_gr,
                caps_lock=bool(state & Gdk.ModifierType.LOCK_MASK),
            )

        def _handle_local_action(self, action: str) -> None:
            if action == "disconnect":
                self._disconnect()
            elif action == "toggle_fullscreen":
                self._toggle_fullscreen()
            elif action == "toggle_diagnostics":
                self._toggle_diagnostics()
            elif action == "toggle_keyboard_capture":
                self._toggle_keyboard_capture()
            elif action == "toggle_view_mode":
                self._toggle_view_mode()
            elif action == "pan_zone_left":
                self._set_pan_zone("left")
            elif action == "pan_zone_center":
                self._set_pan_zone("center")
            elif action == "pan_zone_right":
                self._set_pan_zone("right")

        def _on_key_pressed(
            self, _ctrl: Any, keyval: int, keycode: int, state: Any
        ) -> bool:
            evdev_code = xkb_hardware_keycode_to_evdev(int(keycode))
            if evdev_code is None:
                return False

            modifiers = self._gdk_modifiers(state)
            local_action = shortcuts.match(modifiers, evdev_code)
            if local_action is not None:
                self._handle_local_action(local_action)
                return True

            if input_writer is None or not self._keyboard_captured:
                return False

            key_state = "repeat" if evdev_code in self._pressed_evdev_keys else "pressed"
            self._pressed_evdev_keys.add(evdev_code)
            characters = unicode_codepoint_to_char(int(Gdk.keyval_to_unicode(keyval)))
            try:
                packet = InputPipeEncoder.encode_linux_key(
                    evdev_code=evdev_code,
                    state=key_state,
                    modifiers=modifiers,
                    characters=characters,
                    client_ts_us=monotonic_us(),
                )
            except InputPipeError:
                return False
            input_writer.write_packet(packet)
            return True

        def _on_key_released(
            self, _ctrl: Any, keyval: int, keycode: int, state: Any
        ) -> None:
            evdev_code = xkb_hardware_keycode_to_evdev(int(keycode))
            if evdev_code is None:
                return
            was_pressed = evdev_code in self._pressed_evdev_keys
            self._pressed_evdev_keys.discard(evdev_code)

            if input_writer is None or (not self._keyboard_captured and not was_pressed):
                return

            modifiers = self._gdk_modifiers(state)
            characters = unicode_codepoint_to_char(int(Gdk.keyval_to_unicode(keyval)))
            try:
                packet = InputPipeEncoder.encode_linux_key(
                    evdev_code=evdev_code,
                    state="released",
                    modifiers=modifiers,
                    characters=characters,
                    client_ts_us=monotonic_us(),
                )
            except InputPipeError:
                return
            input_writer.write_packet(packet)

        def _emit_release_all(self) -> None:
            self._stop_edge_pan_timer()
            self._stop_pointer_flush_timer()
            touchpad_synth.reset()
            self._pressed_evdev_keys.clear()
            if input_writer is not None:
                now_us = monotonic_us()
                input_writer.write_packet(
                    InputPipeEncoder.encode_touchpad_frame([], now_us)
                )
                input_writer.write_packet(
                    InputPipeEncoder.encode_release_all(now_us)
                )

        def _on_window_active_changed(self, window: Any, _pspec: Any) -> None:
            is_active = bool(window.is_active())
            if not is_active:
                self._emit_release_all()
            self._sync_evdev_touchpad()
            self._update_local_cursor()
            self._sync_system_shortcuts_inhibit()

        def _on_close_request(self, _window: Any) -> bool:
            if self._evdev_touchpad is not None:
                self._evdev_touchpad.stop()
                self._evdev_touchpad = None
            self._emit_release_all()
            return False

        def _toggle_view_mode(self) -> None:
            self._user_chose_view_mode = True
            self._viewport.toggle_mode()
            self._stop_edge_pan_timer()
            self._sync_view_mode_toolbar()
            self._render_current_frame()

        def _set_pan_zone(self, zone: str) -> None:
            self._user_chose_view_mode = True
            self._viewport.set_zone(zone)
            self._stop_edge_pan_timer()
            self._sync_view_mode_toolbar()
            self._render_current_frame()

        def _toggle_fullscreen(self) -> None:
            if self._window is None:
                return
            if self._is_fullscreen:
                self._window.unfullscreen()
                self._is_fullscreen = False
                if self._fullscreen_btn is not None:
                    self._fullscreen_btn.set_label(loc.fullscreen)
            else:
                self._window.fullscreen()
                self._is_fullscreen = True
                if self._fullscreen_btn is not None:
                    self._fullscreen_btn.set_label(loc.exit_fullscreen)

        def _toggle_diagnostics(self) -> None:
            self._hud_visible = not self._hud_visible
            if self._hud_revealer is not None:
                self._hud_revealer.set_reveal_child(self._hud_visible)
            if self._hud_btn is not None:
                self._hud_btn.set_label(
                    loc.hide_diagnostics if self._hud_visible else loc.show_diagnostics
                )
            if self._hud_visible:
                self._refresh_hud()

        def _toggle_keyboard_capture(self) -> None:
            if not config.enable_input:
                return
            self._keyboard_captured = not self._keyboard_captured
            if not self._keyboard_captured:
                self._emit_release_all()
            self._sync_evdev_touchpad()
            self._update_local_cursor()
            self._sync_system_shortcuts_inhibit()
            if self._capture_btn is not None:
                self._capture_btn.set_label(
                    loc.release_keyboard
                    if self._keyboard_captured
                    else loc.capture_keyboard
                )
            if self._hud_visible:
                self._refresh_hud()

        def _disconnect(self) -> None:
            self._emit_release_all()
            self._app.quit()

    return QuickmoteLinuxViewerApp().run()


def main(argv: Optional[Sequence[str]] = None) -> int:
    """CLI entrypoint for Quickmote's native Linux GTK4 viewer."""
    config = parse_cli_args(argv)
    if config.self_test:
        summary = run_self_test()
        print("SELF_TEST_OK")
        print(json.dumps(summary, separators=(",", ":")))
        return 0
    return _run_gtk_viewer(config)


if __name__ == "__main__":
    raise SystemExit(main())
