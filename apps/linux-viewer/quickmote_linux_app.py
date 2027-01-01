#!/usr/bin/env python3
"""Native Linux GTK4 desktop application for Quickmote.

Orchestrates the ``quickmote-cli`` Rust binary to manage paired & Tailscale
devices, generate/redeem single-use pairing codes and ``quickmote://pair`` QR
URIs, toggle incoming Wayland host connections, configure permissions and
settings, inspect sanitized diagnostics, and launch remote desktop sessions
in ``quickmote_linux_viewer.py`` without using the CLI.
"""

from __future__ import annotations

import atexit
import importlib
import json
import os
from pathlib import Path
import platform
import signal
import subprocess
import sys
import threading
import time
import uuid
import tempfile
import weakref
from typing import Any, Callable, Optional, Sequence, TextIO

# Ensure sibling app_core.py is importable regardless of working directory.
_SCRIPT_DIR = str(Path(__file__).resolve().parent)
if _SCRIPT_DIR not in sys.path:
    sys.path.insert(0, _SCRIPT_DIR)

from app_core import (  # noqa: E402
    AppCliConfig,
    AppCoreError,
    AppLocalization,
    AppSettings,
    CatalogAppEntry,
    CliCommandBuilder,
    DesktopLauncherEntry,
    DeviceEntry,
    DiagnosticsSnapshot,
    HostCapabilitySummary,
    HostEvent,
    ManagedProcessTracker,
    PERMISSION_PRESET_IDS,
    PairAcceptResult,
    PairChallengeView,
    SavedWorkspace,
    StatusSnapshot,
    VALID_DEFAULT_DEVICE_ACTIONS,
    VALID_LAUNCHER_INDEXING,
    VALID_QUALITY_PROFILES,
    VALID_RESOLUTION_SCALES,
    VALID_STARTUP_TABS,
    WorkspaceSummary,
    WorkspaceTarget,
    app_badge_label_and_icon,
    build_child_env,
    build_host_capability_summary,
    cleanup_host_desktop_launchers,
    default_catalog_view,
    default_host_name,
    delete_workspace,
    connect_tailscale,
    filter_catalog_entries,
    format_catalog_error_notice,
    get_permission_preset,
    is_loopback_address,
    list_permission_presets,
    merge_remote_catalog_entries,
    parse_catalog_apps_json,
    partition_workspace_targets,
    preset_description,
    preset_label,
    set_catalog_entry_hidden,
    set_catalog_entry_pinned,
    sync_desktop_launchers,
    tailscale_download,
    toggle_app_in_workspace,
    upsert_workspace,
    workspaces_for_app,
    detect_local_tailscale_ipv4,
    format_app_touchpad_status,
    load_settings,
    login_sharing,
    set_login_sharing,
    normalize_remote_address,
    parse_app_cli_args,
    parse_devices_json,
    parse_diagnostics_json,
    parse_host_event_line,
    SessionProgress,
    session_progress,
    parse_pair_accept_json,
    parse_pair_challenge_json,
    parse_pair_remote_json,
    parse_qr_pairing_uri,
    parse_status_json,
    resolve_quickmote_binary,
    resolve_viewer_script,
    run_self_test,
    save_settings,
    split_and_filter_devices,
    terminate_process_gracefully,
)


from evdev_touchpad import TouchpadCaptureStatus, probe_linux_touchpad_status  # noqa: E402
from viewer_core import apply_default_gsk_renderer  # noqa: E402


ARTWORK = Path(_SCRIPT_DIR).parent / "desktop" / "Artwork"

GTK_INSTALL_HINT = (
    "GTK4 Python bindings (PyGObject) are not available in this environment.\n"
    "On Ubuntu/Debian, install them with:\n"
    "  sudo apt install python3-gi gir1.2-gtk-4.0\n"
)


def load_gtk_or_report(
    importer: Callable[[str], Any] = importlib.import_module,
    err_stream: TextIO = sys.stderr,
) -> Any:
    """Imports GTK4/GDK4/GLib/Gio or prints install guidance and returns exit code 2."""
    try:
        gi = importer("gi")
        gi.require_version("Gtk", "4.0")
        gi.require_version("Gdk", "4.0")
        gtk = importer("gi.repository.Gtk")
        gdk = importer("gi.repository.Gdk")
        glib = importer("gi.repository.GLib")
        gio = importer("gi.repository.Gio")
        return (gtk, gdk, glib, gio)
    except (ImportError, ValueError, AttributeError) as exc:
        err_stream.write(f"Error: {exc}\n{GTK_INSTALL_HINT}")
        err_stream.flush()
        return 2


def _clear_box(container: Any) -> None:
    child = container.get_first_child()
    while child is not None:
        nxt = child.get_next_sibling()
        container.remove(child)
        child = nxt


def _extract_error_message(proc: subprocess.CompletedProcess[str]) -> str:
    stderr = (proc.stderr or "").strip()
    stdout = (proc.stdout or "").strip()
    if stderr:
        return stderr
    if stdout:
        return stdout
    return f"Command exited with status {proc.returncode}"


_WRAP_BOX_CLS: Any = None


def _get_wrap_box_class(Gtk: Any, Gdk: Any) -> Any:
    """Return a cached pure-GTK4 height-for-width wrapping container widget class."""
    global _WRAP_BOX_CLS
    if _WRAP_BOX_CLS is not None:
        return _WRAP_BOX_CLS

    class _WrapLayout(Gtk.LayoutManager):
        __gtype_name__ = "QuickmoteWrapLayout"

        def __init__(self, col_spacing: int = 8, row_spacing: int = 8) -> None:
            super().__init__()
            self._col_spacing = col_spacing
            self._row_spacing = row_spacing

        def do_get_request_mode(self, _widget: Any) -> Any:
            return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH

        @staticmethod
        def _visible_children(widget: Any) -> list[Any]:
            out: list[Any] = []
            child = widget.get_first_child()
            while child is not None:
                if child.should_layout():
                    out.append(child)
                child = child.get_next_sibling()
            return out

        @staticmethod
        def _measure_child_height(child: Any, width: int, min_width: int) -> tuple[int, int]:
            if child.get_request_mode() == Gtk.SizeRequestMode.CONSTANT_SIZE:
                c_min_h, c_nat_h, _, _ = child.measure(Gtk.Orientation.VERTICAL, -1)
            else:
                c_min_h, c_nat_h, _, _ = child.measure(
                    Gtk.Orientation.VERTICAL, max(width, min_width)
                )
            return c_min_h, max(c_min_h, c_nat_h)

        def do_measure(self, widget: Any, orientation: Any, for_size: int) -> tuple[int, int, int, int]:
            children = self._visible_children(widget)
            if not children:
                return (0, 0, -1, -1)

            if orientation == Gtk.Orientation.HORIZONTAL:
                min_w = 0
                nat_w = 0
                for idx, ch in enumerate(children):
                    c_min, c_nat, _, _ = ch.measure(Gtk.Orientation.HORIZONTAL, -1)
                    min_w = max(min_w, c_min)
                    nat_w += c_nat + (self._col_spacing if idx > 0 else 0)
                return (min_w, max(min_w, nat_w), -1, -1)

            if for_size < 0:
                row_min = 0
                row_nat = 0
                for ch in children:
                    c_min_w, c_nat_w, _, _ = ch.measure(Gtk.Orientation.HORIZONTAL, -1)
                    c_min_h, c_nat_h = self._measure_child_height(ch, c_nat_w, c_min_w)
                    row_min = max(row_min, c_min_h)
                    row_nat = max(row_nat, c_nat_h)
                return (row_min, max(row_min, row_nat), -1, -1)

            avail = max(1, for_size)
            x = 0
            row_h_min = 0
            row_h_nat = 0
            total_min = 0
            total_nat = 0
            first_in_row = True
            for ch in children:
                c_min_w, c_nat_w, _, _ = ch.measure(Gtk.Orientation.HORIZONTAL, -1)
                w = min(c_nat_w, avail) if avail >= c_min_w else c_min_w
                c_min_h, c_nat_h = self._measure_child_height(ch, w, c_min_w)
                step = w if first_in_row else (self._col_spacing + w)
                if not first_in_row and x + step > avail:
                    total_min += row_h_min + self._row_spacing
                    total_nat += row_h_nat + self._row_spacing
                    x = w
                    row_h_min = c_min_h
                    row_h_nat = c_nat_h
                else:
                    x += step
                    row_h_min = max(row_h_min, c_min_h)
                    row_h_nat = max(row_h_nat, c_nat_h)
                    first_in_row = False
            total_min += row_h_min
            total_nat += row_h_nat
            return (total_min, max(total_min, total_nat), -1, -1)

        def do_allocate(self, widget: Any, width: int, _height: int, _baseline: int) -> None:
            children = self._visible_children(widget)
            if not children:
                return
            avail = max(1, width)
            rows: list[tuple[list[tuple[Any, int, int, int]], int]] = []
            cur: list[tuple[Any, int, int, int]] = []
            x = 0
            row_h = 0
            for ch in children:
                c_min_w, c_nat_w, _, _ = ch.measure(Gtk.Orientation.HORIZONTAL, -1)
                cw = min(c_nat_w, avail)
                if cw < c_min_w:
                    cw = min(c_min_w, avail)
                _, ch_h = self._measure_child_height(ch, cw, c_min_w)
                step = cw if not cur else (self._col_spacing + cw)
                if cur and x + step > avail:
                    rows.append((cur, row_h))
                    cur = [(ch, 0, cw, ch_h)]
                    x = cw
                    row_h = ch_h
                else:
                    cx = 0 if not cur else (x + self._col_spacing)
                    cur.append((ch, cx, cw, ch_h))
                    x = cx + cw
                    row_h = max(row_h, ch_h)
            if cur:
                rows.append((cur, row_h))

            y = 0
            alloc = Gdk.Rectangle()
            for row_items, rh in rows:
                for ch, cx, cw, ch_h in row_items:
                    alloc.x = cx
                    alloc.y = y + max(0, (rh - ch_h) // 2)
                    alloc.width = cw
                    alloc.height = ch_h
                    ch.size_allocate(alloc, -1)
                y += rh + self._row_spacing

    class _WrapBox(Gtk.Widget):
        __gtype_name__ = "QuickmoteWrapBox"

        def __init__(self, col_spacing: int = 8, row_spacing: int = 8, **kwargs: Any) -> None:
            super().__init__(**kwargs)
            self.set_layout_manager(_WrapLayout(col_spacing, row_spacing))

        def append(self, child: Any) -> None:
            child.set_parent(self)

        def _unparent_children(self) -> None:
            child = self.get_first_child()
            while child is not None:
                nxt = child.get_next_sibling()
                child.unparent()
                child = nxt

        def do_unroot(self) -> None:
            Gtk.Widget.do_unroot(self)
            self._unparent_children()

        def do_dispose(self) -> None:
            self._unparent_children()
            super().do_dispose()

    _WRAP_BOX_CLS = _WrapBox
    return _WRAP_BOX_CLS


def _create_gtk_app(cli_cfg: AppCliConfig) -> Any:
    apply_default_gsk_renderer()
    loaded = load_gtk_or_report()
    if isinstance(loaded, int):
        return loaded
    Gtk, Gdk, GLib, Gio = loaded
    from gi.repository import Pango

    WrapBox = _get_wrap_box_class(Gtk, Gdk)

    settings = load_settings(config_dir=cli_cfg.config_dir, portable=cli_cfg.portable)
    if cli_cfg.portable:
        settings.portable = True
    if cli_cfg.lang in ("en", "pl") and ("--lang" in sys.argv):
        settings.lang = cli_cfg.lang

    binary_path = resolve_quickmote_binary()
    viewer_script = resolve_viewer_script()
    autostart = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "autostart"
    installed = Path("/usr/bin/quickmote").is_file() and not cli_cfg.config_dir

    class QuickmoteDesktopApp:
        """Native GTK4 main window and background subprocess orchestrator."""

        def __init__(self) -> None:
            self._app = Gtk.Application(
                application_id="dev.quickmote.DesktopApp",
                flags=(Gio.ApplicationFlags.NON_UNIQUE if cli_cfg.config_dir or cli_cfg.portable
                       else Gio.ApplicationFlags(0)),
            )
            self._app.connect("activate", self._on_activate)
            self._app.connect("shutdown", self._on_shutdown)

            self._settings: AppSettings = settings
            # Publish the preference read-only to this app's viewer processes, including
            # portable sessions where settings are never written to disk.
            self._gesture_action = Gio.SimpleAction.new_stateful(
                "capture-gestures", None, GLib.Variant("b", settings.capture_gestures)
            )
            self._gesture_action.set_enabled(False)
            self._app.add_action(self._gesture_action)
            self._loc: AppLocalization = AppLocalization.for_language(settings.lang)
            self._binary: Optional[Path] = binary_path
            self._builder: Optional[CliCommandBuilder] = (
                CliCommandBuilder(
                    binary=binary_path,
                    config_dir=cli_cfg.config_dir,
                    viewer_bin=viewer_script,
                )
                if binary_path is not None
                else None
            )

            self._devices: list[DeviceEntry] = []
            self._catalog_apps: list[CatalogAppEntry] = []
            self._apps_remote_notices: dict[str, str] = {}
            self._catalog_refresh_inflight: set[str] = set()
            self._refresh_in_flight: bool = False
            self._last_refresh_ts: float = 0.0
            self._active_tab_name: str = "devices"
            self._apps_search_query: str = ""
            self._apps_view_override: Optional[str] = None
            self._apps_host_filter_id: Optional[str] = None
            self._apps_os_filter_val: Optional[str] = None
            self._apps_show_hidden: bool = False
            self._apps_layout_mode: str = "list"
            self._updating_apps_filters: bool = False
            self._workspace_editor_refresh_cb: Optional[Callable[[], None]] = None
            self._status: Optional[StatusSnapshot] = None
            self._diagnostics: Optional[DiagnosticsSnapshot] = None
            self._search_query: str = ""

            # Active subprocess state
            self._network_busy = False
            self._network_failure = None
            self._resume_sharing = False
            self._invite_pending = False
            self._invite_window = None
            self._host_launch = None
            self._host_lock = threading.Lock()
            self._host_proc: Optional[subprocess.Popen[str]] = None
            self._host_state_key: str = "host_status_off"
            self._host_state_kwargs: dict[str, Any] = {}
            self._host_badge_css: str = "badge-muted"
            self._updating_host_switch: bool = False

            self._waiting: dict[str, SessionProgress] = {}
            self._session_devices: dict[str, DeviceEntry] = {}
            self._sessions_lock = threading.Lock()
            self._active_sessions: dict[str, subprocess.Popen[str]] = {}
            self._app_sessions_lock = threading.Lock()
            self._active_app_sessions: set[subprocess.Popen[str]] = set()
            self._process_tracker = ManagedProcessTracker()

            self_ref = weakref.ref(self)

            def _atexit_cleanup() -> None:
                instance = self_ref()
                if instance is not None:
                    instance._shutdown_all_processes()

            self._atexit_cb = _atexit_cleanup
            atexit.register(self._atexit_cb)

            self._local_address: Optional[str] = None
            self._listening_address: Optional[str] = None
            self._host_fp: Optional[str] = None

        def run(self) -> int:
            unix_signal_sources: list[int] = []
            prev_py_handlers: dict[int, Any] = {}
            is_main_thread = threading.current_thread() is threading.main_thread()

            if hasattr(GLib, "unix_signal_add"):
                def _on_unix_signal(*_args: Any) -> bool:
                    self._shutdown_all_processes()
                    self._app.quit()
                    return False

                for sig in (signal.SIGINT, signal.SIGTERM):
                    try:
                        source_id = GLib.unix_signal_add(
                            GLib.PRIORITY_HIGH, sig, _on_unix_signal
                        )
                        unix_signal_sources.append(source_id)
                    except Exception:
                        pass
            if not unix_signal_sources and is_main_thread:
                def _on_py_signal(_signum: int, _frame: Any) -> None:
                    self._shutdown_all_processes()
                    GLib.idle_add(self._app.quit)

                for sig in (signal.SIGINT, signal.SIGTERM):
                    try:
                        prev_py_handlers[sig] = signal.getsignal(sig)
                        signal.signal(sig, _on_py_signal)
                    except (OSError, ValueError):
                        pass

            try:
                return int(self._app.run([]))
            finally:
                for source_id in unix_signal_sources:
                    try:
                        GLib.source_remove(source_id)
                    except Exception:
                        pass
                for sig, handler in prev_py_handlers.items():
                    try:
                        signal.signal(sig, handler)
                    except (OSError, ValueError):
                        pass
                self._shutdown_all_processes()
                atexit.unregister(self._atexit_cb)

        # ------------------------------------------------------------------
        # Styling & localization helpers
        # ------------------------------------------------------------------

        def _t(self, key: str, **kwargs: Any) -> str:
            return self._loc.t(key, **kwargs)

        def _install_css(self) -> None:
            palette = json.loads((ARTWORK / "Palette.json").read_text(encoding="utf-8"))
            rules = Path(__file__).with_name("desktop.css").read_text(encoding="utf-8")
            provider = Gtk.CssProvider()
            settings = Gtk.Settings.get_default()

            def update(*_args: Any) -> None:
                # GTK 4.10 exposes the foreground directly. Older GTK uses StyleContext.
                if hasattr(self._window, "get_color"):
                    dark = self._window.get_color().green > 0.5
                else:
                    dark = self._window.get_style_context().get_color().green > 0.5
                colors = "".join(
                    f"@define-color qm_{name} {pair[int(dark)]};\n"
                    for name, pair in palette.items()
                )
                css = colors + rules
                if hasattr(provider, "load_from_string"):
                    provider.load_from_string(css)
                else:
                    provider.load_from_data(css.encode("utf-8"))

            update()
            settings.connect("notify::gtk-theme-name", update)
            settings.connect("notify::gtk-application-prefer-dark-theme", update)
            display = Gdk.Display.get_default()
            if display is not None:
                Gtk.StyleContext.add_provider_for_display(
                    display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
                )

        def _copy_to_clipboard(self, text: str) -> None:
            display = Gdk.Display.get_default()
            if display is None:
                return
            clipboard = display.get_clipboard()
            if clipboard is not None:
                clipboard.set(text)
                self._set_status_bar(self._t("dialog_pair_copied"))

        def _set_status_bar(self, message: str) -> None:
            self._status_bar_label.set_label(message)
            self._status_bar_label.set_tooltip_text(message)
            self._status_bar_label.set_visible(message != self._t("status_bar_ready"))

        def _show_banner(self, message: str, is_error: bool = False) -> None:
            if self._banner_box is None or self._banner_label is None:
                self._set_status_bar(message)
                return
            self._banner_box.remove_css_class("qm-banner-error")
            self._banner_box.remove_css_class("qm-banner-info")
            self._banner_box.add_css_class("qm-banner-error" if is_error else "qm-banner-info")
            self._banner_label.set_label(message)
            self._banner_box.set_visible(True)

        def _clear_banner(self) -> None:
            if self._banner_box is not None:
                self._banner_box.set_visible(False)
            if self._banner_label is not None:
                self._banner_label.set_label("")

        def _set_host_badge(self, key: str, css_class: str, **kwargs: Any) -> None:
            self._host_state_key = key
            self._host_state_kwargs = dict(kwargs)
            self._host_badge_css = css_class
            self._host_dot.set_css_classes(["qm-dot", css_class])
            text = self._t(key, **kwargs)
            self._host_badge_label.set_label(text)
            self._host_badge_label.set_tooltip_text(text)
            if key in ("host_status_off", "host_status_error"):
                self._listening_address = self._host_fp = None
                self._render_identity_bar()

        def _on_activate(self, _app: Any) -> None:
            if self._app.get_windows():
                self._window.present()
                return
            window = Gtk.ApplicationWindow(application=self._app)
            window.set_title(self._t("app_title"))
            window.set_default_size(980, 680)
            window.set_size_request(860, 600)
            window.connect("close-request", self._on_close_request)
            self._window = window
            self._install_css()

            root = Gtk.Box(css_classes=["qm-root"])
            window.set_child(root)
            self._stack = Gtk.Stack(hexpand=True, vexpand=True)
            self._stack.set_hhomogeneous(False)
            self._stack.set_vhomogeneous(False)
            root.append(self._build_sidebar())
            detail = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, hexpand=True)
            root.append(detail)

            self._banner_box = Gtk.Box(spacing=10, visible=False, css_classes=["qm-banner"])
            self._banner_label = Gtk.Label(xalign=0, hexpand=True, wrap=True, selectable=True)
            self._banner_label.set_wrap_mode(Pango.WrapMode.WORD_CHAR)
            self._banner_dismiss_btn = Gtk.Button(valign=Gtk.Align.START)
            self._banner_dismiss_btn.connect("clicked", lambda _: self._clear_banner())
            self._banner_box.append(self._banner_label)
            self._banner_box.append(self._banner_dismiss_btn)
            detail.append(self._banner_box)

            header = Gtk.Box(
                spacing=12, margin_start=28, margin_end=28, margin_top=26, margin_bottom=20
            )
            self._heading = Gtk.Label(xalign=0, hexpand=True, css_classes=["qm-heading"])
            header.append(self._heading)
            self._refresh_btn = Gtk.Button(
                icon_name="view-refresh-symbolic",
                valign=Gtk.Align.CENTER,
                width_request=32,
                css_classes=["qm-action", "qm-icon"],
            )
            self._refresh_btn.connect("clicked", lambda _: self._on_refresh_clicked())
            header.append(self._refresh_btn)
            self._add_device_btn = Gtk.Button(css_classes=["qm-action", "qm-primary"])
            self._add_label = self._button_content(self._add_device_btn, "list-add-symbolic")
            self._add_device_btn.connect("clicked", lambda _: self._open_add_device_dialog())
            header.append(self._add_device_btn)
            self._new_workspace_btn = Gtk.Button(
                css_classes=["qm-action", "qm-primary"], visible=False
            )
            self._new_workspace_label = self._button_content(
                self._new_workspace_btn, "list-add-symbolic"
            )
            self._new_workspace_btn.connect(
                "clicked", lambda _: self._open_workspace_editor_dialog()
            )
            header.append(self._new_workspace_btn)
            detail.append(header)

            self._stack.add_named(self._build_devices_page(), "devices")
            self._stack.add_named(self._build_apps_page(), "apps")
            self._stack.add_named(self._build_workspaces_page(), "workspaces")
            self._stack.add_named(self._build_info_page("diagnostics"), "diagnostics")
            self._stack.add_named(self._build_info_page("settings"), "settings")
            initial_tab = (
                self._settings.startup_tab
                if self._settings.startup_tab in ("devices", "apps", "workspaces")
                else "devices"
            )
            self._stack.set_visible_child_name(initial_tab)
            self._stack.connect("notify::visible-child-name", self._update_header)
            detail.append(self._stack)
            self._status_bar_label = Gtk.Label(
                xalign=0,
                visible=False,
                ellipsize=Pango.EllipsizeMode.END,
                css_classes=["qm-status-bar"],
            )
            detail.append(self._status_bar_label)
            self._apply_language(self._loc.lang)
            window.connect("notify::is-active", lambda win, _:
                           self._refresh_on_window_activate() if win.is_active() else None)
            if cli_cfg.share_at_login and installed and login_sharing(autostart) and not settings.portable:
                self._resume_sharing = True
                self._set_host_switch_programmatic(True)
                self._start_host_process()
            else:
                window.present()
            self._refresh_all()

        def _refresh_on_window_activate(self) -> None:
            # Coalesce rapid GNOME Wayland focus bounces (e.g. wl-paste polling during active
            # host streaming) so the status bar never flickers or floods subprocesses.
            if self._refresh_in_flight or (time.monotonic() - self._last_refresh_ts) < 10.0:
                return
            self._refresh_all()

        def _on_refresh_clicked(self) -> None:
            self._refresh_all()
            tab = self._stack.get_visible_child_name()
            if tab == "apps":
                self._refresh_apps_catalog(target=self._apps_host_filter_id)
            elif tab == "workspaces":
                self._refresh_apps_catalog()

        def _update_header(self, *_args: Any) -> None:
            tab = self._stack.get_visible_child_name()
            prev_tab = self._active_tab_name
            self._active_tab_name = tab
            self._heading.set_label(self._t("tab_" + tab))
            self._nav[tab][0].set_active(True)
            self._add_device_btn.set_visible(tab == "devices")
            self._new_workspace_btn.set_visible(tab == "workspaces")
            self._refresh_btn.set_visible(tab != "settings")
            if tab == "apps" and prev_tab != "apps":
                self._refresh_apps_catalog(target=self._apps_host_filter_id)
            elif tab == "workspaces":
                self._render_workspaces_page()
                if prev_tab != "workspaces" and not self._catalog_apps:
                    self._refresh_apps_catalog()

        def _button_content(self, button: Any, icon: str) -> Any:
            content = Gtk.Box(spacing=8, halign=Gtk.Align.CENTER)
            content.append(Gtk.Image(icon_name=icon))
            label = Gtk.Label()
            content.append(label)
            button.set_child(content)
            return label

        def _picture(self, name: str, width: int, height: int) -> Any:
            if name in ("Display", "Offline"):
                return Gtk.Image(file=str(ARTWORK / (name + ".svg")), pixel_size=width)
            picture = Gtk.Picture.new_for_filename(str(ARTWORK / (name + ".svg")))
            picture.set_size_request(width, height)
            picture.set_halign(Gtk.Align.CENTER)
            picture.set_valign(Gtk.Align.CENTER)
            return picture

        def _choice(self, labels: tuple[str, str], width: int, height: int) -> tuple[Any, Any, Any]:
            box = Gtk.Box(
                homogeneous=True,
                width_request=width,
                height_request=height,
                css_classes=["qm-choice"],
            )
            first, second = (Gtk.ToggleButton(label=text) for text in labels)
            second.set_group(first)
            first.set_active(True)
            box.append(first)
            box.append(second)
            return box, first, second

        def _build_sidebar(self) -> Any:
            side = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=4,
                hexpand=False,
                css_classes=["qm-sidebar"],
            )
            logo = Gtk.Box(spacing=10, css_classes=["qm-logo"])
            logo.append(self._picture("Quickmote", 34, 34))
            logo.append(Gtk.Label(label=self._t("app_title")))
            side.append(logo)

            self._nav = {}
            for name, icon in (
                ("devices", "video-display-symbolic"),
                ("apps", "view-app-grid-symbolic"),
                ("workspaces", "view-dual-symbolic"),
                ("diagnostics", "power-profile-performance-symbolic"),
                ("settings", "emblem-system-symbolic"),
            ):
                button = Gtk.ToggleButton(css_classes=["qm-nav"])
                if self._nav:
                    button.set_group(self._nav["devices"][0])
                content = Gtk.Box(spacing=11)
                content.append(Gtk.Image(icon_name=icon, width_request=20))
                title = Gtk.Label(xalign=0, hexpand=True)
                content.append(title)
                if name == "devices":
                    self._count = Gtk.Label(css_classes=["qm-small"])
                    content.append(self._count)
                elif name == "apps":
                    self._apps_count = Gtk.Label(css_classes=["qm-small"], visible=False)
                    content.append(self._apps_count)
                elif name == "workspaces":
                    self._ws_count = Gtk.Label(css_classes=["qm-small"], visible=False)
                    content.append(self._ws_count)
                button.set_child(content)
                button.connect(
                    "clicked", lambda _, tab=name: self._stack.set_visible_child_name(tab)
                )
                side.append(button)
                self._nav[name] = (button, title)

            side.append(Gtk.Box(vexpand=True))
            panel = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL, spacing=12, css_classes=["qm-card"]
            )
            self._local_title = Gtk.Label(xalign=0, css_classes=["qm-strong"])
            panel.append(self._local_title)
            access = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=5)
            row = Gtk.Box(spacing=6)
            self._host_switch_label = Gtk.Label(xalign=0, hexpand=True)
            row.append(self._host_switch_label)
            self._host_switch = Gtk.Switch(
                valign=Gtk.Align.CENTER, sensitive=self._builder is not None
            )
            self._host_switch_label.set_mnemonic_widget(self._host_switch)
            self._host_switch.connect("state-set", self._on_host_switch_toggled)
            row.append(self._host_switch)
            access.append(row)
            status = Gtk.Box(spacing=6)
            self._host_dot = Gtk.Box(valign=Gtk.Align.CENTER, css_classes=["qm-dot"])
            status.append(self._host_dot)
            self._host_badge_label = Gtk.Label(
                xalign=0, ellipsize=Pango.EllipsizeMode.END, css_classes=["qm-dim"]
            )
            status.append(self._host_badge_label)
            access.append(status)
            panel.append(access)
            panel.append(Gtk.Separator())
            self._identity_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            panel.append(self._identity_box)
            pair = Gtk.Button(css_classes=["qm-action", "qm-secondary"])
            self._pair_label = self._button_content(pair, "dialog-password-symbolic")
            pair.connect("clicked", lambda _: self._open_pairing_dialog())
            panel.append(pair)
            side.append(panel)

            footer = Gtk.Box(spacing=6, margin_start=6, margin_end=6, margin_top=16)
            network = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3, hexpand=True)
            row = Gtk.Box(spacing=6)
            self._network_dot = Gtk.Box(valign=Gtk.Align.CENTER, css_classes=["qm-dot"])
            row.append(self._network_dot)
            row.append(Gtk.Label(label="Tailscale"))
            network.append(row)
            self._network_status = Gtk.Label(xalign=0, css_classes=["qm-dim"])
            network.append(self._network_status)
            footer.append(network)
            choice, self._en, self._pl = self._choice(("EN", "PL"), 84, 30)
            choice.set_valign(Gtk.Align.CENTER)
            self._en.connect("clicked", lambda _: self._apply_language("en", persist=True))
            self._pl.connect("clicked", lambda _: self._apply_language("pl", persist=True))
            footer.append(choice)
            side.append(footer)
            return side

        def _build_devices_page(self) -> Any:
            page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
            bar = Gtk.Box(spacing=12, margin_start=28, margin_end=28)
            self._search_entry = Gtk.SearchEntry(hexpand=True, css_classes=["qm-search"])
            self._search_entry.connect("search-changed", self._on_search_changed)
            bar.append(self._search_entry)
            self._filters, self._all, self._online = self._choice(("", ""), 144, 38)
            self._online.connect("toggled", lambda _: self._render_device_lists())
            bar.append(self._filters)
            page.append(bar)

            scrolled = Gtk.ScrolledWindow(vexpand=True, hexpand=True)
            scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            content = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=24,
                margin_top=24,
                margin_bottom=24,
                margin_start=28,
                margin_end=28,
            )
            self._setup = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10,
                                  css_classes=["qm-card"])
            content.append(self._setup)
            self._test_input = Gtk.Entry(placeholder_text=self._t("testInput"), visible=False)
            content.append(self._test_input)
            self._sections = {}
            for key in ("section_favorites", "section_other_devices"):
                section = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
                heading = Gtk.Label(xalign=0, css_classes=["qm-title"])
                section.append(heading)
                rows = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, css_classes=["qm-panel"])
                section.append(rows)
                self._sections[key] = (section, heading, rows)
                content.append(section)
            self._empty = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=12,
                vexpand=True,
                valign=Gtk.Align.CENTER,
                halign=Gtk.Align.CENTER,
            )
            content.append(self._empty)
            scrolled.set_child(content)
            page.append(scrolled)
            return page

        def _build_apps_page(self) -> Any:
            page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=14)

            top_bar = Gtk.Box(spacing=10, margin_start=28, margin_end=28)
            self._apps_search_entry = Gtk.SearchEntry(hexpand=True, css_classes=["qm-search"])
            self._apps_search_entry.connect("search-changed", self._on_apps_search_changed)
            top_bar.append(self._apps_search_entry)

            self._apps_layout_box, self._apps_list_btn, self._apps_grid_btn = self._choice(
                ("", ""), 120, 36
            )
            self._apps_list_btn.connect(
                "toggled", lambda btn: self._set_apps_layout("list") if btn.get_active() else None
            )
            self._apps_grid_btn.connect(
                "toggled", lambda btn: self._set_apps_layout("grid") if btn.get_active() else None
            )
            top_bar.append(self._apps_layout_box)
            page.append(top_bar)

            filter_bar = Gtk.Box(spacing=10, margin_start=28, margin_end=28)
            views_box = Gtk.Box(spacing=4, css_classes=["qm-choice"])
            self._apps_view_buttons: dict[str, Any] = {}
            first_btn = None
            for view_name in ("pinned", "running", "recent", "all"):
                btn = Gtk.ToggleButton(label="")
                if first_btn is None:
                    first_btn = btn
                else:
                    btn.set_group(first_btn)
                btn.connect(
                    "toggled",
                    lambda b, v=view_name: self._on_apps_view_toggled(v) if b.get_active() else None,
                )
                views_box.append(btn)
                self._apps_view_buttons[view_name] = btn
            filter_bar.append(views_box)
            filter_bar.append(Gtk.Box(hexpand=True))

            self._apps_host_dropdown = Gtk.DropDown.new_from_strings([self._t("apps_filter_all_hosts")])
            self._apps_host_ids: list[Optional[str]] = [None]
            self._apps_host_dropdown.connect("notify::selected", self._on_apps_host_filter_changed)
            filter_bar.append(self._apps_host_dropdown)

            self._apps_os_dropdown = Gtk.DropDown.new_from_strings(
                [self._t("apps_filter_all_os"), "Linux", "macOS", "Windows"]
            )
            self._apps_os_values: list[Optional[str]] = [None, "linux", "macos", "windows"]
            self._apps_os_dropdown.connect("notify::selected", self._on_apps_os_filter_changed)
            filter_bar.append(self._apps_os_dropdown)

            self._apps_show_hidden_btn = Gtk.ToggleButton(
                label="", visible=False, css_classes=["qm-action"]
            )
            self._apps_show_hidden_btn.connect("toggled", self._on_apps_show_hidden_toggled)
            filter_bar.append(self._apps_show_hidden_btn)
            page.append(filter_bar)

            self._apps_cap_notice = Gtk.Label(
                xalign=0,
                wrap=True,
                visible=False,
                margin_start=28,
                margin_end=28,
                css_classes=["qm-cap-notice"],
            )
            page.append(self._apps_cap_notice)

            scrolled = Gtk.ScrolledWindow(vexpand=True, hexpand=True)
            scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            self._apps_content = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=12,
                margin_top=6,
                margin_bottom=24,
                margin_start=28,
                margin_end=28,
            )
            scrolled.set_child(self._apps_content)
            page.append(scrolled)
            return page

        def _on_apps_search_changed(self, entry: Any) -> None:
            self._apps_search_query = entry.get_text() or ""
            self._render_apps_catalog()

        def _on_apps_view_toggled(self, view_name: str) -> None:
            if self._updating_apps_filters:
                return
            self._apps_view_override = view_name
            self._render_apps_catalog()

        def _set_apps_layout(self, mode: str) -> None:
            if self._apps_layout_mode == mode:
                return
            self._apps_layout_mode = mode
            self._render_apps_catalog()

        def _on_apps_host_filter_changed(self, *_args: Any) -> None:
            if self._updating_apps_filters:
                return
            idx = int(self._apps_host_dropdown.get_selected())
            self._apps_host_filter_id = (
                self._apps_host_ids[idx] if 0 <= idx < len(self._apps_host_ids) else None
            )
            self._render_apps_catalog()

        def _on_apps_os_filter_changed(self, *_args: Any) -> None:
            if self._updating_apps_filters:
                return
            idx = int(self._apps_os_dropdown.get_selected())
            self._apps_os_filter_val = (
                self._apps_os_values[idx] if 0 <= idx < len(self._apps_os_values) else None
            )
            self._render_apps_catalog()

        def _on_apps_show_hidden_toggled(self, btn: Any) -> None:
            if self._updating_apps_filters:
                return
            self._apps_show_hidden = bool(btn.get_active())
            self._render_apps_catalog()

        def _open_apps_for_device(self, device: DeviceEntry) -> None:
            self._apps_host_filter_id = device.device_id
            self._apps_view_override = None
            was_apps = self._stack.get_visible_child_name() == "apps"
            self._stack.set_visible_child_name("apps")
            self._sync_apps_host_filter_dropdown()
            self._render_apps_catalog()
            if was_apps:
                self._refresh_apps_catalog(target=device.device_id)

        def _refresh_apps_catalog(self, target: Optional[str] = None) -> None:
            if self._builder is None or self._settings.portable:
                return

            targets: list[tuple[str, str, bool]] = []
            if target is not None:
                matched = next((d for d in self._devices if d.device_id == target), None)
                if matched is not None:
                    allow_lb = self._settings.allow_loopback or (
                        bool(matched.address) and is_loopback_address(matched.address)
                    )
                    targets.append((matched.device_id, matched.name, allow_lb))
                else:
                    targets.append((target, target, self._settings.allow_loopback))
            else:
                for dev in self._devices:
                    if dev.paired and dev.online:
                        allow_lb = self._settings.allow_loopback or (
                            bool(dev.address) and is_loopback_address(dev.address)
                        )
                        targets.append((dev.device_id, dev.name, allow_lb))

            if not targets:
                return

            for dev_id, dev_name, allow_lb in targets:
                if dev_id in self._catalog_refresh_inflight:
                    continue
                self._catalog_refresh_inflight.add(dev_id)
                cmd = self._builder.apps_catalog_cmd(
                    target=dev_id,
                    allow_loopback=allow_lb,
                )

                def on_ok(out: str, host_id: str = dev_id, host_name: str = dev_name) -> None:
                    self._catalog_refresh_inflight.discard(host_id)
                    try:
                        incoming = parse_catalog_apps_json(out)
                    except AppCoreError as exc:
                        self._apps_remote_notices[host_id] = format_catalog_error_notice(
                            host_name, str(exc), self._settings.lang
                        )
                        self._render_apps_catalog()
                        return
                    self._catalog_apps = merge_remote_catalog_entries(
                        self._catalog_apps, incoming, host_id, host_name=host_name
                    )
                    self._apply_persisted_catalog_prefs(host_id)
                    self._apps_remote_notices.pop(host_id, None)
                    self._sync_apps_host_filter_dropdown()
                    self._render_apps_catalog()
                    self._render_workspaces_page()
                    if self._workspace_editor_refresh_cb is not None:
                        self._workspace_editor_refresh_cb()

                def on_err(msg: str, host_id: str = dev_id, host_name: str = dev_name) -> None:
                    self._catalog_refresh_inflight.discard(host_id)
                    self._apps_remote_notices[host_id] = format_catalog_error_notice(
                        host_name, msg, self._settings.lang
                    )
                    self._render_apps_catalog()

                self._run_cli_async(cmd, on_ok, on_error=on_err, timeout=25.0)

        def _sync_apps_host_filter_dropdown(self) -> None:
            self._updating_apps_filters = True
            try:
                hosts: dict[str, str] = {}
                for dev in self._devices:
                    if dev.paired:
                        hosts[dev.device_id] = dev.name
                for app in self._catalog_apps:
                    hosts.setdefault(app.host_device_id, app.host_name)
                labels = [self._t("apps_filter_all_hosts")] + [
                    hosts[hid] for hid in sorted(hosts, key=lambda k: hosts[k].lower())
                ]
                self._apps_host_ids = [None] + sorted(hosts, key=lambda k: hosts[k].lower())
                self._apps_host_dropdown.set_model(Gtk.StringList.new(labels))
                selected_idx = (
                    self._apps_host_ids.index(self._apps_host_filter_id)
                    if self._apps_host_filter_id in self._apps_host_ids
                    else 0
                )
                self._apps_host_dropdown.set_selected(selected_idx)
                os_labels = [self._t("apps_filter_all_os"), "Linux", "macOS", "Windows"]
                self._apps_os_dropdown.set_model(Gtk.StringList.new(os_labels))
                os_idx = (
                    self._apps_os_values.index(self._apps_os_filter_val)
                    if self._apps_os_filter_val in self._apps_os_values
                    else 0
                )
                self._apps_os_dropdown.set_selected(os_idx)
            finally:
                self._updating_apps_filters = False

        @staticmethod
        def _catalog_pref_key(host_device_id: str, app_id: str) -> str:
            return f"{host_device_id}::{app_id}"

        def _apply_persisted_catalog_prefs(self, host_device_id: str) -> None:
            pinned = set(self._settings.pinned_apps)
            hidden = set(self._settings.hidden_apps)
            updated = list(self._catalog_apps)
            for entry in list(updated):
                if entry.host_device_id != host_device_id:
                    continue
                key = self._catalog_pref_key(entry.host_device_id, entry.app_id)
                if key in pinned and not entry.pinned:
                    updated = set_catalog_entry_pinned(
                        updated, entry.app_id, entry.host_device_id, True
                    )
                if key in hidden and not entry.hidden:
                    updated = set_catalog_entry_hidden(
                        updated, entry.app_id, entry.host_device_id, True
                    )
            self._catalog_apps = updated

        def _persist_catalog_prefs(self) -> None:
            pinned = set(self._settings.pinned_apps)
            hidden = set(self._settings.hidden_apps)
            for entry in self._catalog_apps:
                key = self._catalog_pref_key(entry.host_device_id, entry.app_id)
                if entry.pinned:
                    pinned.add(key)
                else:
                    pinned.discard(key)
                if entry.hidden:
                    hidden.add(key)
                else:
                    hidden.discard(key)
            self._settings.pinned_apps = tuple(sorted(pinned))
            self._settings.hidden_apps = tuple(sorted(hidden))
            try:
                save_settings(self._settings, config_dir=cli_cfg.config_dir)
            except OSError:
                pass

        def _toggle_catalog_pin(self, entry: CatalogAppEntry) -> None:
            self._catalog_apps = set_catalog_entry_pinned(
                self._catalog_apps, entry.app_id, entry.host_device_id, not entry.pinned
            )
            self._persist_catalog_prefs()
            self._render_apps_catalog()

        def _toggle_catalog_hidden(self, entry: CatalogAppEntry) -> None:
            self._catalog_apps = set_catalog_entry_hidden(
                self._catalog_apps, entry.app_id, entry.host_device_id, not entry.hidden
            )
            self._persist_catalog_prefs()
            self._render_apps_catalog()

        def _launch_catalog_app(self, entry: CatalogAppEntry) -> None:
            if self._builder is None:
                return
            dev = next((d for d in self._devices if d.device_id == entry.host_device_id), None)
            allow_lb = self._settings.allow_loopback or (
                bool(dev and dev.address) and is_loopback_address(dev.address)
            )
            cmd = self._builder.apps_launch_cmd(
                target=entry.host_device_id,
                app_id=entry.app_id,
                lang=self._settings.lang,
                input_mode=self._settings.input_mode,
                allow_loopback=allow_lb,
                portable=self._settings.portable,
            )
            self._set_status_bar(
                self._t("apps_launching", name=entry.name, host=entry.host_name)
            )
            try:
                proc = subprocess.Popen(
                    cmd,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.PIPE,
                    text=True,
                    errors="replace",
                    env=self._viewer_environment(),
                )
            except OSError as exc:
                self._show_banner(str(exc), is_error=True)
                return

            with self._app_sessions_lock:
                self._active_app_sessions.add(proc)

            def finished(error: str) -> None:
                if error:
                    message = format_catalog_error_notice(entry.host_name, error, self._settings.lang)
                    self._show_banner(message, is_error=True)
                else:
                    message = self._t("status_bar_disconnected", name=entry.name)
                self._set_status_bar(message)

            def watch_session() -> None:
                error = ""
                presented = False
                try:
                    assert proc.stderr is not None
                    with proc.stderr:
                        for line in proc.stderr:
                            if line.startswith("error: "):
                                error = line.removeprefix("error: ").strip()
                            elif line.strip() == "QUICKMOTE_CLIENT_EVENT presented":
                                presented = True
                                GLib.idle_add(self._set_status_bar, self._t("status_bar_connected", name=entry.name))
                    # The CLI may still be writing a frame when the viewer closes its pipe.
                    closed_viewer = presented and "broken pipe" in error.lower()
                    rc = proc.wait()
                finally:
                    with self._app_sessions_lock:
                        self._active_app_sessions.discard(proc)
                if rc not in (0, 130, -signal.SIGINT, -signal.SIGTERM) and not closed_viewer:
                    GLib.idle_add(finished, error or self._t("hostHelp"))
                else:
                    GLib.idle_add(finished, "")

            threading.Thread(target=watch_session, name="quickmote-app-session", daemon=True).start()

        def _render_apps_catalog(self) -> None:
            if not hasattr(self, "_apps_content"):
                return
            _clear_box(self._apps_content)

            active_view = self._apps_view_override or default_catalog_view(self._catalog_apps)
            hidden_count = sum(1 for e in self._catalog_apps if e.hidden)
            self._updating_apps_filters = True
            try:
                for view_name, btn in self._apps_view_buttons.items():
                    btn.set_label(self._t("apps_view_" + view_name))
                    if view_name == active_view and not btn.get_active():
                        btn.set_active(True)
                self._apps_list_btn.set_label(self._t("apps_layout_list"))
                self._apps_grid_btn.set_label(self._t("apps_layout_grid"))
                self._apps_search_entry.set_property(
                    "placeholder-text", self._t("apps_search_placeholder")
                )
                self._apps_show_hidden_btn.set_label(
                    self._t("apps_show_hidden", count=hidden_count)
                )
                self._apps_show_hidden_btn.set_visible(
                    hidden_count > 0 or self._apps_show_hidden
                )
                self._apps_show_hidden_btn.set_active(self._apps_show_hidden)
            finally:
                self._updating_apps_filters = False

            # Surface platform capability notices accurately when relevant
            desktop_env = os.environ.get("XDG_CURRENT_DESKTOP", "")
            session_type = os.environ.get("XDG_SESSION_TYPE", "")
            cap_de = f"{desktop_env}-{session_type}".lower() if desktop_env else session_type.lower()
            local_cap = build_host_capability_summary(
                host_device_id="local",
                host_name=default_host_name(),
                os_kind="linux" if sys.platform.startswith("linux") else "macos",
                desktop_environment=cap_de or None,
            )
            notices = list(local_cap.localized_notices(self._settings.lang))
            for host_id, notice_text in sorted(self._apps_remote_notices.items()):
                if self._apps_host_filter_id is None or host_id == self._apps_host_filter_id:
                    notices.append(notice_text)
            if notices:
                self._apps_cap_notice.set_label("\n".join(notices))
                self._apps_cap_notice.set_visible(True)
            else:
                self._apps_cap_notice.set_visible(False)

            filtered = filter_catalog_entries(
                self._catalog_apps,
                view=active_view,
                query=self._apps_search_query,
                host_device_id=self._apps_host_filter_id,
                os_kind=self._apps_os_filter_val,
                include_hidden=self._apps_show_hidden,
            )
            all_visible_count = len(filter_catalog_entries(self._catalog_apps, view="all"))
            if hasattr(self, "_apps_count"):
                self._apps_count.set_label(str(all_visible_count))
                self._apps_count.set_visible(all_visible_count > 0)

            if not filtered:
                empty = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL,
                    spacing=10,
                    vexpand=True,
                    valign=Gtk.Align.CENTER,
                    halign=Gtk.Align.CENTER,
                    margin_top=36,
                )
                empty.append(Gtk.Image(icon_name="view-app-grid-symbolic", pixel_size=36))
                empty.append(
                    Gtk.Label(label=self._t("apps_empty_title"), css_classes=["qm-empty-title"])
                )
                empty.append(
                    Gtk.Label(
                        label=self._t("apps_empty_subtitle"),
                        wrap=True,
                        max_width_chars=44,
                        justify=Gtk.Justification.CENTER,
                        css_classes=["qm-message"],
                    )
                )
                has_active_filters = (
                    active_view != "all"
                    or bool(self._apps_search_query.strip())
                    or self._apps_host_filter_id is not None
                    or self._apps_os_filter_val is not None
                )
                if has_active_filters and all_visible_count > 0:
                    clear_btn = Gtk.Button(
                        label=self._t("apps_clear_filters"),
                        halign=Gtk.Align.CENTER,
                        css_classes=["qm-action", "qm-secondary", "qm-btn-pad"],
                    )
                    clear_btn.connect("clicked", lambda _: self._reset_apps_filters())
                    empty.append(clear_btn)
                self._apps_content.append(empty)
                return

            if self._apps_layout_mode == "grid":
                flow = Gtk.FlowBox(valign=Gtk.Align.START, vexpand=False)
                flow.set_selection_mode(Gtk.SelectionMode.NONE)
                flow.set_column_spacing(12)
                flow.set_row_spacing(12)
                flow.set_max_children_per_line(3)
                flow.set_homogeneous(True)
                for entry in filtered:
                    flow.append(self._make_catalog_app_card(entry, compact=True))
                self._apps_content.append(flow)
            else:
                panel = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL,
                    valign=Gtk.Align.START,
                    vexpand=False,
                    css_classes=["qm-panel"],
                )
                for entry in filtered:
                    panel.append(self._make_catalog_app_card(entry, compact=False))
                self._apps_content.append(panel)

        def _reset_apps_filters(self) -> None:
            self._apps_view_override = "all"
            self._apps_search_query = ""
            self._apps_host_filter_id = None
            self._apps_os_filter_val = None
            self._apps_search_entry.set_text("")
            self._sync_apps_host_filter_dropdown()
            self._render_apps_catalog()

        def _make_app_badge(
            self,
            name: str,
            app_id: str,
            *,
            running: bool = False,
            small: bool = False,
        ) -> Any:
            badge = app_badge_label_and_icon(name, app_id)
            classes = ["qm-app-badge", badge.accent_class]
            if small:
                classes.append("qm-app-badge-sm")
            if running:
                classes.append("qm-app-badge-running")
            box = Gtk.Box(
                hexpand=False,
                vexpand=False,
                valign=Gtk.Align.CENTER,
                halign=Gtk.Align.CENTER,
                css_classes=classes,
            )
            use_icon = False
            if badge.icon_name and badge.accent_class != "qm-badge-neutral":
                display = Gdk.Display.get_default()
                if display is not None:
                    theme = Gtk.IconTheme.get_for_display(display)
                    use_icon = bool(theme and theme.has_icon(badge.icon_name))
                else:
                    use_icon = True
            if use_icon:
                box.append(
                    Gtk.Image(
                        icon_name=badge.icon_name,
                        pixel_size=14 if small else 18,
                        hexpand=True,
                        vexpand=True,
                        halign=Gtk.Align.CENTER,
                        valign=Gtk.Align.CENTER,
                    )
                )
            else:
                box.append(
                    Gtk.Label(
                        label=badge.label,
                        hexpand=True,
                        vexpand=True,
                        halign=Gtk.Align.CENTER,
                        valign=Gtk.Align.CENTER,
                        css_classes=["qm-app-badge-text"],
                    )
                )
            return box

        def _make_workspace_pills(
            self, host_device_id: str, app_id: str, max_visible: int = 2
        ) -> Optional[Any]:
            member_ws = workspaces_for_app(self._settings.workspaces, host_device_id, app_id)
            if not member_ws:
                return None
            row = Gtk.Box(spacing=5, valign=Gtk.Align.CENTER)
            for ws in member_ws[:max_visible]:
                pill = Gtk.Label(
                    label=ws.name,
                    ellipsize=Pango.EllipsizeMode.END,
                    max_width_chars=14,
                    tooltip_text=ws.name,
                    css_classes=["qm-ws-pill"],
                )
                row.append(pill)
            if len(member_ws) > max_visible:
                extra = member_ws[max_visible:]
                overflow = Gtk.Label(
                    label=f"+{len(extra)}",
                    tooltip_text=", ".join(ws.name for ws in member_ws),
                    css_classes=["qm-ws-pill-overflow"],
                )
                row.append(overflow)
            return row

        def _make_app_secondary_menu(self, entry: CatalogAppEntry) -> Any:
            button = Gtk.MenuButton(
                icon_name="view-more-horizontal-symbolic",
                width_request=28,
                valign=Gtk.Align.CENTER,
                tooltip_text=self._t("apps_more_actions"),
                css_classes=["qm-more"],
            )
            popover = Gtk.Popover()
            actions = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL, spacing=2, css_classes=["qm-menu-box"]
            )
            popover.set_child(actions)
            button.set_popover(popover)

            actions.append(
                Gtk.Label(
                    label=self._t("workspace_add_to"),
                    xalign=0,
                    css_classes=["qm-menu-header"],
                )
            )
            for ws in self._settings.workspaces:
                is_member = ws.contains_app(entry.host_device_id, entry.app_id)
                item_btn = Gtk.Button(css_classes=["flat"])
                row = Gtk.Box(spacing=8)
                if is_member:
                    row.append(Gtk.Image(icon_name="object-select-symbolic", pixel_size=14))
                else:
                    row.append(Gtk.Box(width_request=14))
                row.append(
                    Gtk.Label(
                        label=ws.name,
                        xalign=0,
                        hexpand=True,
                        ellipsize=Pango.EllipsizeMode.END,
                        max_width_chars=24,
                    )
                )
                item_btn.set_child(row)

                def on_toggle_ws(_: Any, ws_id: str = ws.workspace_id, app: CatalogAppEntry = entry) -> None:
                    popover.popdown()
                    self._toggle_app_in_workspace(ws_id, app)

                item_btn.connect("clicked", on_toggle_ws)
                actions.append(item_btn)

            new_ws_btn = Gtk.Button(css_classes=["flat"])
            new_ws_row = Gtk.Box(spacing=8)
            new_ws_row.append(Gtk.Image(icon_name="list-add-symbolic", pixel_size=14))
            new_ws_row.append(Gtk.Label(label=self._t("workspace_new_with_app"), xalign=0))
            new_ws_btn.set_child(new_ws_row)

            def on_new_ws_with_app(_: Any, app: CatalogAppEntry = entry) -> None:
                popover.popdown()
                self._open_workspace_editor_dialog(
                    initial_target=WorkspaceTarget.from_catalog_entry(app)
                )

            new_ws_btn.connect("clicked", on_new_ws_with_app)
            actions.append(new_ws_btn)

            actions.append(Gtk.Separator())

            hide_btn = Gtk.Button(css_classes=["flat"])
            hide_row = Gtk.Box(spacing=8)
            hide_row.append(
                Gtk.Image(
                    icon_name="view-reveal-symbolic" if entry.hidden else "view-conceal-symbolic",
                    pixel_size=14,
                )
            )
            hide_row.append(
                Gtk.Label(
                    label=self._t("btn_unhide_app" if entry.hidden else "btn_hide_app"),
                    xalign=0,
                )
            )
            hide_btn.set_child(hide_row)

            def on_toggle_hide(_: Any, app: CatalogAppEntry = entry) -> None:
                popover.popdown()
                self._toggle_catalog_hidden(app)

            hide_btn.connect("clicked", on_toggle_hide)
            actions.append(hide_btn)
            return button

        def _make_catalog_app_card(self, entry: CatalogAppEntry, compact: bool) -> Any:
            pin_btn = Gtk.Button(
                icon_name="starred-symbolic" if entry.pinned else "non-starred-symbolic",
                tooltip_text=self._t("btn_unpin_app" if entry.pinned else "btn_pin_app"),
                width_request=30,
                valign=Gtk.Align.CENTER,
                css_classes=["qm-action", "qm-icon"],
            )
            if entry.pinned:
                pin_btn.add_css_class("qm-star")
            pin_btn.connect("clicked", lambda _, e=entry: self._toggle_catalog_pin(e))

            more_btn = self._make_app_secondary_menu(entry)

            launch_btn = Gtk.Button(
                label=self._t("btn_launch_app"),
                width_request=96,
                sensitive=self._builder is not None,
                css_classes=["qm-action", "qm-connect"],
            )
            launch_btn.connect("clicked", lambda _, e=entry: self._launch_catalog_app(e))

            os_display = "macOS" if entry.os_kind == "macos" else entry.os_kind.capitalize()
            meta = f"{entry.host_name}  ·  {os_display}" if os_display else entry.host_name
            ws_pills = self._make_workspace_pills(
                entry.host_device_id, entry.app_id, max_visible=2 if compact else 3
            )

            if compact:
                card = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL, spacing=10, css_classes=["qm-app-card"]
                )
                top = Gtk.Box(spacing=8)
                top.append(self._make_app_badge(entry.name, entry.app_id, running=entry.running))
                top.append(Gtk.Box(hexpand=True))
                top.append(pin_btn)
                top.append(more_btn)
                card.append(top)

                title_row = Gtk.Box(spacing=6, valign=Gtk.Align.CENTER)
                title_row.append(
                    Gtk.Label(
                        label=entry.name,
                        xalign=0,
                        hexpand=True,
                        ellipsize=Pango.EllipsizeMode.END,
                        css_classes=["qm-title"],
                    )
                )
                if entry.running:
                    title_row.append(
                        Gtk.Label(
                            label=self._t("apps_view_running"),
                            css_classes=["qm-pill", "qm-pill-running"],
                        )
                    )
                if entry.hidden:
                    title_row.append(
                        Gtk.Label(
                            label=self._t("apps_hidden_badge"),
                            css_classes=["qm-pill", "qm-pill-hidden"],
                        )
                    )
                card.append(title_row)
                card.append(
                    Gtk.Label(
                        label=meta,
                        xalign=0,
                        ellipsize=Pango.EllipsizeMode.END,
                        css_classes=["qm-dim"],
                    )
                )
                if ws_pills is not None:
                    card.append(ws_pills)
                launch_btn.set_hexpand(True)
                card.append(launch_btn)
                return card

            card = Gtk.Box(spacing=12, css_classes=["qm-app-row"])
            card.append(self._make_app_badge(entry.name, entry.app_id, running=entry.running))

            info = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL, spacing=4, hexpand=True, valign=Gtk.Align.CENTER
            )
            title_row = Gtk.Box(spacing=6, valign=Gtk.Align.CENTER)
            title_row.append(
                Gtk.Label(
                    label=entry.name,
                    xalign=0,
                    ellipsize=Pango.EllipsizeMode.END,
                    css_classes=["qm-title"],
                )
            )
            if entry.running:
                title_row.append(
                    Gtk.Label(
                        label=self._t("apps_view_running"),
                        css_classes=["qm-pill", "qm-pill-running"],
                    )
                )
            if entry.hidden:
                title_row.append(
                    Gtk.Label(
                        label=self._t("apps_hidden_badge"),
                        css_classes=["qm-pill", "qm-pill-hidden"],
                    )
                )
            if ws_pills is not None:
                title_row.append(ws_pills)
            info.append(title_row)
            info.append(
                Gtk.Label(
                    label=meta,
                    xalign=0,
                    ellipsize=Pango.EllipsizeMode.END,
                    css_classes=["qm-dim"],
                )
            )
            card.append(info)

            actions = Gtk.Box(spacing=8, valign=Gtk.Align.CENTER)
            actions.append(pin_btn)
            actions.append(launch_btn)
            actions.append(more_btn)
            card.append(actions)
            return card

        # ------------------------------------------------------------------
        # Workspaces (Przestrzenie) tab, persistence & CRUD dialogs
        # ------------------------------------------------------------------

        def _build_workspaces_page(self) -> Any:
            scrolled = Gtk.ScrolledWindow(vexpand=True, hexpand=True)
            scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            self._workspaces_content = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=14,
                vexpand=False,
                valign=Gtk.Align.START,
                margin_top=4,
                margin_bottom=24,
                margin_start=28,
                margin_end=28,
            )
            scrolled.set_child(self._workspaces_content)
            return scrolled

        def _persist_workspaces(self) -> None:
            try:
                save_settings(self._settings, config_dir=cli_cfg.config_dir)
            except OSError as exc:
                self._show_banner(str(exc), is_error=True)

        def _toggle_app_in_workspace(self, workspace_id: str, entry: CatalogAppEntry) -> None:
            target = WorkspaceTarget.from_catalog_entry(entry)
            self._settings.workspaces = toggle_app_in_workspace(
                self._settings.workspaces, workspace_id, target
            )
            self._persist_workspaces()
            self._render_apps_catalog()
            self._render_workspaces_page()

        def _launch_workspace(self, workspace: SavedWorkspace) -> None:
            if self._builder is None:
                return
            launchable, unavailable = partition_workspace_targets(
                workspace, self._devices, self._catalog_apps
            )
            if not launchable:
                self._show_banner(
                    self._t("workspace_nothing_launchable", name=workspace.name),
                    is_error=True,
                )
                return
            if unavailable:
                self._show_banner(self._t("workspace_incomplete_warning"), is_error=False)
            self._set_status_bar(
                self._t("workspace_opening", name=workspace.name, count=len(launchable))
            )
            for entry in launchable:
                self._launch_catalog_app(entry)

        def _render_workspaces_page(self) -> None:
            if hasattr(self, "_ws_count"):
                ws_total = len(self._settings.workspaces)
                self._ws_count.set_label(str(ws_total))
                self._ws_count.set_visible(ws_total > 0)
            if not hasattr(self, "_workspaces_content"):
                return
            _clear_box(self._workspaces_content)

            if not self._settings.workspaces:
                self._workspaces_content.set_valign(Gtk.Align.FILL)
                empty = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL,
                    spacing=12,
                    vexpand=True,
                    valign=Gtk.Align.CENTER,
                    halign=Gtk.Align.CENTER,
                    margin_top=48,
                )
                empty.append(Gtk.Image(icon_name="view-dual-symbolic", pixel_size=40))
                empty.append(
                    Gtk.Label(
                        label=self._t("workspace_empty_title"),
                        css_classes=["qm-empty-title"],
                    )
                )
                empty.append(
                    Gtk.Label(
                        label=self._t("workspace_empty_subtitle"),
                        wrap=True,
                        max_width_chars=44,
                        justify=Gtk.Justification.CENTER,
                        css_classes=["qm-message"],
                    )
                )
                new_btn = Gtk.Button(
                    halign=Gtk.Align.CENTER,
                    margin_top=4,
                    css_classes=["qm-action", "qm-primary"],
                )
                lbl = self._button_content(new_btn, "list-add-symbolic")
                lbl.set_label(self._t("workspace_new"))
                new_btn.connect("clicked", lambda _: self._open_workspace_editor_dialog())
                empty.append(new_btn)
                self._workspaces_content.append(empty)
                return

            self._workspaces_content.set_valign(Gtk.Align.START)
            for ws in self._settings.workspaces:
                self._workspaces_content.append(self._make_workspace_card(ws))

        def _make_workspace_card(self, workspace: SavedWorkspace) -> Any:
            launchable, unavailable = partition_workspace_targets(
                workspace, self._devices, self._catalog_apps
            )
            unavailable_keys = {t.key for t in unavailable}

            card = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=10,
                vexpand=False,
                valign=Gtk.Align.START,
                css_classes=["qm-card", "qm-ws-card"],
            )

            header = Gtk.Box(spacing=12, vexpand=False, valign=Gtk.Align.CENTER)
            icon_box = Gtk.Box(
                hexpand=False,
                vexpand=False,
                valign=Gtk.Align.CENTER,
                halign=Gtk.Align.CENTER,
                css_classes=["qm-ws-badge"],
            )
            icon_box.append(
                Gtk.Image(
                    icon_name="view-dual-symbolic",
                    pixel_size=18,
                    hexpand=True,
                    vexpand=True,
                    halign=Gtk.Align.CENTER,
                    valign=Gtk.Align.CENTER,
                )
            )
            header.append(icon_box)

            title_box = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=2,
                hexpand=True,
                vexpand=False,
                valign=Gtk.Align.CENTER,
            )
            title_box.append(
                Gtk.Label(
                    label=workspace.name,
                    xalign=0,
                    ellipsize=Pango.EllipsizeMode.END,
                    css_classes=["qm-title"],
                )
            )
            count = len(workspace.targets)
            count_text = (
                self._t("workspace_app_count_one")
                if count == 1
                else self._t("workspace_app_count_many", count=count)
            )
            host_names: list[str] = []
            device_map = {d.device_id: d.name for d in self._devices}
            for target in workspace.targets:
                hname = device_map.get(target.host_device_id) or target.host_name or target.host_device_id
                if hname and hname not in host_names:
                    host_names.append(hname)
            summary = f"{count_text}  ·  {', '.join(host_names)}" if host_names else count_text
            title_box.append(
                Gtk.Label(
                    label=summary,
                    xalign=0,
                    ellipsize=Pango.EllipsizeMode.END,
                    css_classes=["qm-dim"],
                )
            )
            header.append(title_box)

            actions = Gtk.Box(spacing=8, vexpand=False, valign=Gtk.Align.CENTER)
            edit_btn = Gtk.Button(
                label=self._t("workspace_edit"),
                valign=Gtk.Align.CENTER,
                css_classes=["qm-action", "qm-secondary", "qm-ws-action"],
            )
            edit_btn.connect(
                "clicked", lambda _, w=workspace: self._open_workspace_editor_dialog(workspace=w)
            )
            actions.append(edit_btn)

            delete_btn = Gtk.Button(
                label=self._t("workspace_delete"),
                valign=Gtk.Align.CENTER,
                css_classes=["qm-action", "qm-disconnect", "qm-ws-action"],
            )
            delete_btn.connect(
                "clicked", lambda _, w=workspace: self._confirm_delete_workspace(w)
            )
            actions.append(delete_btn)

            open_btn = Gtk.Button(
                label=self._t("workspace_open"),
                valign=Gtk.Align.CENTER,
                sensitive=self._builder is not None and len(launchable) > 0,
                css_classes=["qm-action", "qm-primary", "qm-ws-action"],
            )
            open_btn.connect("clicked", lambda _, w=workspace: self._launch_workspace(w))
            actions.append(open_btn)
            header.append(actions)
            card.append(header)

            if unavailable:
                warn = Gtk.Box(spacing=8, vexpand=False, css_classes=["qm-ws-warning"])
                warn.append(
                    Gtk.Image(
                        icon_name="dialog-warning-symbolic",
                        pixel_size=15,
                        valign=Gtk.Align.CENTER,
                    )
                )
                warn.append(
                    Gtk.Label(
                        label=self._t("workspace_incomplete_warning"),
                        xalign=0,
                        wrap=True,
                        hexpand=True,
                    )
                )
                card.append(warn)

            if workspace.targets:
                chips = WrapBox(
                    col_spacing=8,
                    row_spacing=8,
                    hexpand=True,
                    vexpand=False,
                    valign=Gtk.Align.START,
                )
                for target in workspace.targets:
                    is_offline = target.key in unavailable_keys
                    chip_classes = ["qm-ws-app-chip"]
                    if is_offline:
                        chip_classes.append("qm-ws-app-chip-offline")
                    chip = Gtk.Box(
                        spacing=6,
                        hexpand=False,
                        vexpand=False,
                        halign=Gtk.Align.START,
                        valign=Gtk.Align.CENTER,
                        css_classes=chip_classes,
                    )
                    chip.append(
                        self._make_app_badge(target.app_name, target.app_id, small=True)
                    )
                    chip.append(
                        Gtk.Label(
                            label=target.app_name,
                            ellipsize=Pango.EllipsizeMode.END,
                            max_width_chars=28,
                            css_classes=["qm-ws-chip-name"],
                        )
                    )
                    resolved_host = device_map.get(target.host_device_id) or target.host_name
                    if resolved_host:
                        chip.append(
                            Gtk.Label(
                                label=f"· {resolved_host}",
                                ellipsize=Pango.EllipsizeMode.END,
                                max_width_chars=26,
                                css_classes=["qm-dim"],
                            )
                        )
                    if is_offline:
                        chip.append(
                            Gtk.Label(
                                label=self._t("workspace_offline_badge"),
                                css_classes=["qm-pill", "qm-pill-hidden"],
                            )
                        )
                    chips.append(chip)
                card.append(chips)

            return card

        def _open_workspace_editor_dialog(
            self,
            workspace: Optional[SavedWorkspace] = None,
            initial_target: Optional[WorkspaceTarget] = None,
        ) -> None:
            if not self._catalog_apps:
                self._refresh_apps_catalog()

            dialog = Gtk.Window(
                transient_for=self._window,
                modal=True,
                default_width=560,
                default_height=560,
            )
            dialog.set_title(
                self._t(
                    "workspace_dialog_edit_title"
                    if workspace is not None
                    else "workspace_dialog_new_title"
                )
            )

            outer = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=12,
                css_classes=["qm-root", "qm-dialog"],
            )
            dialog.set_child(outer)

            # Name field
            name_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
            name_lbl = Gtk.Label(label=self._t("workspace_name_label"), xalign=0, css_classes=["qm-strong"])
            name_entry = Gtk.Entry(
                hexpand=True,
                placeholder_text=self._t("workspace_name_placeholder"),
            )
            if workspace is not None:
                name_entry.set_text(workspace.name)
            name_lbl.set_mnemonic_widget(name_entry)
            name_box.append(name_lbl)
            name_box.append(name_entry)
            outer.append(name_box)

            # Apps header + search
            apps_hdr = Gtk.Box(spacing=8)
            apps_hdr.append(
                Gtk.Label(
                    label=self._t("workspace_select_apps"),
                    xalign=0,
                    hexpand=True,
                    css_classes=["qm-strong"],
                )
            )
            selected_count_lbl = Gtk.Label(css_classes=["qm-chip"])
            apps_hdr.append(selected_count_lbl)
            outer.append(apps_hdr)

            search_entry = Gtk.SearchEntry(hexpand=True, css_classes=["qm-search"])
            search_entry.set_property(
                "placeholder-text", self._t("workspace_search_apps_placeholder")
            )
            outer.append(search_entry)

            # Selection state (preserves offline targets cleanly across searches & edits)
            selected_targets: dict[tuple[str, str], WorkspaceTarget] = {}
            preserved_targets: dict[tuple[str, str], WorkspaceTarget] = {}
            if workspace is not None:
                for target in workspace.targets:
                    selected_targets[target.key] = target
                    preserved_targets[target.key] = target
            elif initial_target is not None:
                selected_targets[initial_target.key] = initial_target
                preserved_targets[initial_target.key] = initial_target

            scrolled = Gtk.ScrolledWindow(vexpand=True, hexpand=True, min_content_height=240)
            scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            checklist_box = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=4,
                css_classes=["qm-panel", "qm-checklist"],
            )
            scrolled.set_child(checklist_box)
            outer.append(scrolled)

            error_lbl = Gtk.Label(
                xalign=0,
                wrap=True,
                visible=False,
                css_classes=["badge-err"],
            )
            outer.append(error_lbl)

            def update_selected_count() -> None:
                cnt = len(selected_targets)
                selected_count_lbl.set_label(
                    self._t("workspace_app_count_one")
                    if cnt == 1
                    else self._t("workspace_app_count_many", count=cnt)
                )

            def add_checklist_row(
                target: WorkspaceTarget,
                *,
                running: bool = False,
                offline: bool = False,
            ) -> None:
                row = Gtk.Box(
                    spacing=10,
                    vexpand=False,
                    valign=Gtk.Align.START,
                    css_classes=["qm-checklist-row"],
                )
                chk = Gtk.CheckButton(
                    active=(target.key in selected_targets),
                    valign=Gtk.Align.CENTER,
                )

                def on_toggled(btn: Any, t: WorkspaceTarget = target) -> None:
                    if btn.get_active():
                        selected_targets[t.key] = t
                    else:
                        selected_targets.pop(t.key, None)
                    error_lbl.set_visible(False)
                    update_selected_count()

                chk.connect("toggled", on_toggled)
                row.append(chk)
                row.append(
                    self._make_app_badge(
                        target.app_name, target.app_id, running=running, small=True
                    )
                )

                info = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL,
                    spacing=2,
                    hexpand=True,
                    valign=Gtk.Align.CENTER,
                )
                title_row = Gtk.Box(spacing=6, valign=Gtk.Align.CENTER)
                title_row.append(
                    Gtk.Label(
                        label=target.app_name,
                        xalign=0,
                        ellipsize=Pango.EllipsizeMode.END,
                        css_classes=["qm-strong"],
                    )
                )
                if offline:
                    title_row.append(
                        Gtk.Label(
                            label=self._t("workspace_offline_badge"),
                            css_classes=["qm-pill", "qm-pill-hidden"],
                        )
                    )
                info.append(title_row)
                os_label = "macOS" if target.os_kind == "macos" else target.os_kind.capitalize()
                sub = (
                    f"{target.host_name}  ·  {os_label}"
                    if target.host_name and os_label
                    else (target.host_name or target.host_device_id)
                )
                info.append(
                    Gtk.Label(
                        label=sub,
                        xalign=0,
                        ellipsize=Pango.EllipsizeMode.END,
                        css_classes=["qm-dim"],
                    )
                )
                click = Gtk.GestureClick()
                click.connect("released", lambda *_: chk.set_active(not chk.get_active()))
                info.add_controller(click)
                row.append(info)
                checklist_box.append(row)

            def render_checklist(*_args: Any) -> None:
                _clear_box(checklist_box)
                update_selected_count()
                needle = (search_entry.get_text() or "").strip().lower()

                available = filter_catalog_entries(
                    self._catalog_apps, view="all", include_hidden=True
                )
                available.sort(key=lambda e: (e.host_name.lower(), e.name.lower()))
                available_keys = {(e.host_device_id, e.app_id) for e in available}

                # Refresh metadata on selected targets that are currently online
                for entry in available:
                    k = (entry.host_device_id, entry.app_id)
                    if k in selected_targets:
                        selected_targets[k] = WorkspaceTarget.from_catalog_entry(entry)

                offline_items = [
                    t
                    for k, t in preserved_targets.items()
                    if k not in available_keys
                    and (
                        not needle
                        or needle in f"{t.app_name} {t.app_id} {t.host_name} {t.os_kind}".lower()
                    )
                ]
                matching_available = [
                    e
                    for e in available
                    if not needle
                    or needle in f"{e.name} {e.app_id} {e.host_name} {e.os_kind}".lower()
                ]

                if offline_items:
                    checklist_box.append(
                        Gtk.Label(
                            label=self._t("workspace_offline_targets_header"),
                            xalign=0,
                            margin_start=6,
                            margin_top=4,
                            margin_bottom=2,
                            css_classes=["qm-dim"],
                        )
                    )
                    for target in offline_items:
                        add_checklist_row(target, offline=True)
                    if matching_available:
                        checklist_box.append(Gtk.Separator(margin_top=4, margin_bottom=4))

                for entry in matching_available:
                    add_checklist_row(
                        WorkspaceTarget.from_catalog_entry(entry),
                        running=entry.running,
                        offline=False,
                    )

                if not offline_items and not matching_available:
                    empty_text = (
                        self._t("no_matches")
                        if needle
                        else self._t("workspace_no_apps_available")
                    )
                    checklist_box.append(
                        Gtk.Label(
                            label=empty_text,
                            wrap=True,
                            justify=Gtk.Justification.CENTER,
                            margin_top=24,
                            margin_bottom=24,
                            css_classes=["qm-dim"],
                        )
                    )

            search_entry.connect("search-changed", render_checklist)

            def on_close(_win: Any) -> bool:
                if self._workspace_editor_refresh_cb is render_checklist:
                    self._workspace_editor_refresh_cb = None
                return False

            self._workspace_editor_refresh_cb = render_checklist
            dialog.connect("close-request", on_close)

            footer = Gtk.Box(spacing=8, halign=Gtk.Align.END)
            cancel_btn = Gtk.Button(
                label=self._t("workspace_cancel"),
                width_request=96,
                css_classes=["qm-action", "qm-secondary"],
            )
            cancel_btn.connect("clicked", lambda _: dialog.close())
            save_btn = Gtk.Button(
                label=self._t("workspace_save"),
                css_classes=["qm-action", "qm-primary"],
            )

            def on_save(*_args: Any) -> None:
                ws_name = (name_entry.get_text() or "").strip()
                if not ws_name:
                    error_lbl.set_label(self._t("workspace_err_name_required"))
                    error_lbl.set_visible(True)
                    name_entry.grab_focus()
                    return
                if not selected_targets:
                    error_lbl.set_label(self._t("workspace_err_no_apps"))
                    error_lbl.set_visible(True)
                    return

                ws_id = (
                    workspace.workspace_id
                    if workspace is not None
                    else f"ws-{uuid.uuid4().hex[:12]}"
                )
                saved = SavedWorkspace(
                    workspace_id=ws_id,
                    name=ws_name,
                    targets=tuple(selected_targets.values()),
                )
                self._settings.workspaces = upsert_workspace(self._settings.workspaces, saved)
                self._persist_workspaces()
                dialog.close()
                self._render_workspaces_page()
                self._render_apps_catalog()
                self._set_status_bar(self._t("workspace_saved_status", name=saved.name))

            save_btn.connect("clicked", on_save)
            name_entry.connect("activate", on_save)
            footer.append(cancel_btn)
            footer.append(save_btn)
            outer.append(footer)

            render_checklist()
            dialog.present()
            name_entry.grab_focus()

        def _confirm_delete_workspace(self, workspace: SavedWorkspace) -> None:
            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("workspace_confirm_delete_title"))
            dialog.set_default_size(420, 150)

            box = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=12,
                css_classes=["qm-root", "qm-dialog"],
            )
            dialog.set_child(box)

            lbl = Gtk.Label(
                label=self._t("workspace_confirm_delete_body", name=workspace.name),
                xalign=0,
                wrap=True,
                wrap_mode=Pango.WrapMode.WORD_CHAR,
            )
            box.append(lbl)

            footer = Gtk.Box(spacing=8, halign=Gtk.Align.END)
            cancel_btn = Gtk.Button(
                label=self._t("workspace_cancel"),
                width_request=90,
                css_classes=["qm-action", "qm-secondary"],
            )
            cancel_btn.connect("clicked", lambda _: dialog.close())
            del_btn = Gtk.Button(
                label=self._t("workspace_delete"),
                width_request=90,
                css_classes=["qm-action", "qm-disconnect"],
            )

            def on_confirm(_: Any) -> None:
                self._settings.workspaces = delete_workspace(
                    self._settings.workspaces, workspace.workspace_id
                )
                self._persist_workspaces()
                dialog.close()
                self._render_workspaces_page()
                self._render_apps_catalog()

            del_btn.connect("clicked", on_confirm)
            footer.append(cancel_btn)
            footer.append(del_btn)
            box.append(footer)
            dialog.present()

        def _build_info_page(self, name: str) -> Any:
            scrolled = Gtk.ScrolledWindow(vexpand=True, hexpand=True)
            scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            page = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=16,
                margin_start=28,
                margin_end=28,
                margin_bottom=24,
            )
            scrolled.set_child(page)
            if name == "settings":
                self._settings_container = page
            else:
                self._diag_box = page
            return scrolled

        def _apply_language(self, lang: str, persist: bool = False) -> None:
            self._settings.lang = lang
            self._loc = AppLocalization.for_language(lang)
            if persist:
                try:
                    save_settings(self._settings, config_dir=cli_cfg.config_dir)
                except OSError as exc:
                    self._show_banner(str(exc), is_error=True)

            (self._pl if lang == "pl" else self._en).set_active(True)
            for name, (_, title) in self._nav.items():
                title.set_label(self._t("tab_" + name))
            self._update_header()
            self._local_title.set_label(self._t("this_computer"))
            self._host_switch.set_sensitive(self._builder is not None and not self._settings.portable)
            self._host_switch_label.set_label(self._t("header_incoming_host"))
            self._host_switch.set_tooltip_text(self._t("header_incoming_host"))
            self._set_host_badge(
                self._host_state_key, self._host_badge_css, **self._host_state_kwargs
            )
            self._pair_label.set_label(self._t("btn_pair"))
            self._refresh_btn.set_tooltip_text(self._t("btn_refresh"))
            self._search_entry.set_property("placeholder-text", self._t("search_placeholder"))
            self._add_label.set_label(self._t("btn_add_pair_device"))
            self._new_workspace_label.set_label(self._t("workspace_new"))
            self._filters.set_size_request(172 if lang == "pl" else 144, 38)
            self._all.set_label(self._t("filter_all"))
            self._online.set_label(self._t("status_online"))
            self._banner_dismiss_btn.set_label(self._t("banner_dismiss"))
            self._render_device_lists()
            self._sync_apps_host_filter_dropdown()
            self._render_apps_catalog()
            self._render_workspaces_page()
            self._render_diagnostics_view()
            self._render_settings_view()
            self._render_identity_bar()

        # Background CLI runner & refresh
        # ------------------------------------------------------------------

        def _run_cli_async(
            self,
            cmd: list[str],
            on_success: Callable[[str], None],
            on_error: Optional[Callable[[str], None]] = None,
            timeout: float = 15.0,
            input_text: Optional[str] = None,
        ) -> None:
            def worker() -> None:
                try:
                    proc = self._process_tracker.run_with_timeout(
                        cmd,
                        timeout_seconds=timeout,
                        input_text=input_text,
                        env=build_child_env(),
                    )
                except (OSError, subprocess.SubprocessError) as exc:
                    err_text = self._t("hostHelp") if isinstance(exc, subprocess.TimeoutExpired) else str(exc)
                    GLib.idle_add(self._handle_async_error, err_text, on_error)
                    return

                if proc.returncode != 0:
                    err_text = _extract_error_message(proc)
                    GLib.idle_add(self._handle_async_error, err_text, on_error)
                    return

                GLib.idle_add(self._handle_async_success, proc.stdout, on_success, on_error)

            threading.Thread(target=worker, daemon=True).start()

        def _handle_async_success(
            self,
            stdout: str,
            on_success: Callable[[str], None],
            on_error: Optional[Callable[[str], None]],
        ) -> bool:
            try:
                on_success(stdout)
            except Exception as exc:
                if on_error is not None:
                    on_error(str(exc))
                else:
                    self._set_status_bar(str(exc))
            return False

        def _handle_async_error(
            self,
            message: str,
            on_error: Optional[Callable[[str], None]],
        ) -> bool:
            if on_error is not None:
                on_error(message)
            else:
                self._set_status_bar(message)
            return False

        def _refresh_all(self) -> None:
            if self._builder is None:
                self._set_status_bar(self._t("status_bar_binary_missing"))
                return
            self._last_refresh_ts = time.monotonic()
            self._refresh_in_flight = True
            self._set_status_bar(self._t("status_bar_refreshing"))

            def update_address(address: Optional[str]) -> None:
                self._local_address = address
                self._render_identity_bar()

            threading.Thread(
                target=lambda: GLib.idle_add(update_address, self._resolve_host_bind_address()),
                daemon=True,
            ).start()

            portable = self._settings.portable

            def on_devices(out: str) -> None:
                self._refresh_in_flight = False
                if portable != self._settings.portable:
                    return
                self._devices = parse_devices_json(out)
                self._render_device_lists()
                self._render_workspaces_page()
                self._set_status_bar(self._t("status_bar_ready"))
                active_tab = self._stack.get_visible_child_name()
                if active_tab == "apps":
                    self._refresh_apps_catalog(target=self._apps_host_filter_id)
                elif active_tab == "workspaces" and not self._catalog_apps:
                    self._refresh_apps_catalog()

            def on_devices_err(msg: str) -> None:
                self._refresh_in_flight = False
                self._set_status_bar(msg)

            def on_status(out: str) -> None:
                if portable != self._settings.portable:
                    return
                self._status = parse_status_json(out)
                if self._status.tailscale.status != self._network_failure:
                    self._network_failure = None
                self._render_setup()
                self._render_identity_bar()
                self._render_diagnostics_view()

            def on_diag(out: str) -> None:
                self._diagnostics = parse_diagnostics_json(out)
                self._render_diagnostics_view()

            catalog = self._builder
            if self._settings.portable:
                catalog = CliCommandBuilder(catalog.binary, Path(tempfile.gettempdir()) / uuid.uuid4().hex)
            self._run_cli_async(catalog.devices_list_cmd(), on_devices, on_error=on_devices_err)
            self._run_cli_async(
                self._builder.status_cmd(portable=self._settings.portable), on_status
            )
            self._run_cli_async(self._builder.diagnostics_cmd(), on_diag)

        def _render_identity_bar(self) -> None:
            ts = self._status.tailscale if self._status else None
            self._network_dot.set_css_classes(
                ["qm-dot", "badge-ok" if ts and ts.available else "badge-muted"]
            )
            self._network_status.set_label(
                f"{ts.online_peers} / {ts.peer_count} {self._t('status_online').lower()}"
                if ts and ts.available
                else self._t("network_unavailable")
            )
            _clear_box(self._identity_box)
            addr = self._listening_address or self._local_address
            fp = self._host_fp or (self._status.fingerprint if self._status else None)
            self._identity_box.set_visible(bool(addr or fp))
            for title, value in ((addr, addr), (self._t("diag_fp"), fp)):
                if not value:
                    continue
                button = Gtk.Button(tooltip_text=value, css_classes=["qm-copy"])
                box = Gtk.Box(spacing=4)
                box.append(
                    Gtk.Label(
                        label=title,
                        xalign=0,
                        hexpand=True,
                        max_width_chars=1,
                        ellipsize=Pango.EllipsizeMode.MIDDLE,
                    )
                )
                box.append(Gtk.Image(icon_name="edit-copy-symbolic", pixel_size=14))
                button.set_child(box)
                button.connect("clicked", lambda _, text=value: self._copy_to_clipboard(text))
                self._identity_box.append(button)

        def _on_search_changed(self, entry: Any) -> None:
            self._search_query = entry.get_text() or ""
            self._render_device_lists()

        def _is_device_session_active(self, device_id: str) -> bool:
            with self._sessions_lock:
                proc = self._active_sessions.get(device_id)
                return proc is not None

        def _render_setup(self) -> None:
            _clear_box(self._setup)
            network = self._status.tailscale if self._status else None
            offline = network and not network.available and not self._settings.allow_loopback
            first = not any(d.paired for d in self._devices) and not self._listening_address
            self._setup.set_visible(bool(offline or first))
            if not self._setup.get_visible():
                return
            self._setup.append(Gtk.Label(label=self._t("welcome" if first else "networkStart"),
                                         xalign=0, css_classes=["qm-title"]))
            self._setup.append(Gtk.Label(label=self._t("intro"), xalign=0, wrap=True))
            actions = Gtk.Box(spacing=8)
            self._setup.append(actions)

            def action(key: str, callback: Callable[[], None]) -> None:
                button = Gtk.Button(label=self._t(key), css_classes=["qm-action", "qm-secondary"])
                button.connect("clicked", lambda _: callback())
                actions.append(button)

            if offline:
                status = network.status
                steps = {
                    "not_installed": ("networkInstall", "installHelp"),
                    "needs_login": ("networkLogin", "loginHelp"),
                    "stopped": ("networkStart", "connectHelp"),
                }
                if status == "needs_approval":
                    actions.append(Gtk.Label(label=self._t("approvalHelp"), wrap=True, xalign=0))
                elif status in steps:
                    key, hint = steps[status]
                    if status == self._network_failure:
                        hint = "networkFailed"
                    self._setup.insert_child_after(
                        Gtk.Label(label=self._t(hint), wrap=True, xalign=0), actions.get_prev_sibling()
                    )
                    if self._network_busy:
                        actions.append(Gtk.Label(label=self._t("networkBusy")))
                    else:
                        action(key, lambda: self._start_network_setup(status))
                else:
                    action("networkGuide", lambda: Gtk.show_uri(
                        self._window, "https://tailscale.com/docs/install/linux", 0))
                action("retry", self._refresh_all)
            else:
                action("join", self._open_add_device_dialog)
                if not self._settings.portable:
                    action("share", self._open_pairing_dialog)

        def _start_network_setup(self, status: str) -> None:
            if self._network_busy:
                return
            self._network_busy = True
            self._network_failure = None
            self._render_setup()

            def open_browser(url: str) -> None:
                Gtk.show_uri(self._window, url, 0)

            def done(success: bool) -> None:
                self._network_busy = False
                self._network_failure = None if success else status
                self._render_setup()
                self._refresh_all()

            def worker() -> None:
                success = False
                try:
                    if status == "not_installed":
                        os_info = platform.freedesktop_os_release()
                        arch = subprocess.check_output(
                            ["/usr/bin/dpkg", "--print-architecture"], text=True, timeout=5
                        ).strip()
                        url = tailscale_download(os_info.get("ID", ""), os_info.get("VERSION_CODENAME", ""), arch)
                        GLib.idle_add(open_browser, url)
                        success = True
                    else:
                        success = connect_tailscale(lambda url: GLib.idle_add(open_browser, url))
                except (OSError, subprocess.SubprocessError):
                    if status == "not_installed":
                        GLib.idle_add(open_browser, "https://tailscale.com/download/linux")
                        success = True
                finally:
                    GLib.idle_add(done, success)

            threading.Thread(target=worker, daemon=True).start()

        def _render_device_lists(self) -> None:
            self._render_setup()
            catalog = {d.device_id: d for d in self._devices}
            for key, device in self._session_devices.items():
                catalog.setdefault(key, device)
            self._count.set_label(str(len(catalog)))
            online = self._online.get_active()
            active = set(self._session_devices)
            groups = split_and_filter_devices(
                list(catalog.values()),
                self._search_query,
                online_only=online,
                active_ids=active,
            )
            for (key, (section, heading, rows)), devices in zip(self._sections.items(), groups):
                _clear_box(rows)
                section.set_visible(bool(devices))
                heading.set_label(self._t(key))
                for device in devices:
                    rows.append(self._make_device_row(device, device.device_id in active))

            _clear_box(self._empty)
            self._empty.set_visible(not any(groups))
            if any(groups):
                return
            if online or self._search_query.strip():
                self._empty.append(Gtk.Image(icon_name="system-search-symbolic", pixel_size=32))
                self._empty.append(
                    Gtk.Label(label=self._t("no_matches"), css_classes=["qm-empty-title"])
                )
                reset = Gtk.Button(
                    label=self._t("reset_filter"),
                    halign=Gtk.Align.CENTER,
                    width_request=136,
                    css_classes=["qm-action", "qm-secondary"],
                )
                reset.connect("clicked", self._reset_filter)
                self._empty.append(reset)
            else:
                self._empty.append(self._picture("Pairing", 264, 120))
                self._empty.append(
                    Gtk.Label(label=self._t("empty_title"), css_classes=["qm-empty-title"])
                )
                self._empty.append(
                    Gtk.Label(
                        label=self._t("empty_subtitle"),
                        wrap=True,
                        max_width_chars=36,
                        justify=Gtk.Justification.CENTER,
                        css_classes=["qm-message"],
                    )
                )

        def _reset_filter(self, _button: Any) -> None:
            self._search_entry.set_text("")
            self._all.set_active(True)
            self._search_entry.grab_focus()

        def _device_menu(self, device: DeviceEntry) -> Any:
            button = Gtk.MenuButton(
                icon_name="view-more-horizontal-symbolic",
                width_request=26,
                valign=Gtk.Align.CENTER,
                tooltip_text=self._t("more_actions"),
                css_classes=["qm-more"],
            )
            popover = Gtk.Popover()
            actions = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
            popover.set_child(actions)
            button.set_popover(popover)

            def item(label: str, action: Optional[Callable[[], None]]) -> None:
                entry = Gtk.Button(css_classes=["flat"], sensitive=action is not None)
                entry.set_child(Gtk.Label(label=label, xalign=0))
                if action:

                    def activate(_: Any) -> None:
                        popover.popdown()
                        action()

                    entry.connect("clicked", activate)
                actions.append(entry)

            if device.address:
                item(self._t("copy_address"), lambda: self._copy_to_clipboard(device.address))
            if device.paired and self._builder:
                item(self._t("btn_permissions"), lambda: self._open_permissions_dialog(device))
            item(f"{self._t('btn_wake')} · {self._t('wake_planned_tooltip')}", None)
            if device.paired and self._builder:
                actions.append(Gtk.Separator())
                item(self._t("btn_revoke"), lambda: self._confirm_revoke_device(device))
            return button

        def _make_device_row(self, device: DeviceEntry, active: bool) -> Any:
            row = Gtk.Box(spacing=12, css_classes=["qm-row"])
            row.append(self._picture("Display" if device.online or active else "Offline", 46, 38))
            info = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=5,
                hexpand=True,
                valign=Gtk.Align.CENTER,
            )
            info.set_tooltip_text(
                "\n".join(
                    filter(
                        None,
                        (
                            device.name,
                            device.device_id,
                            device.address,
                            self._t("badge_paired" if device.paired else "badge_unpaired"),
                            device.permissions,
                        ),
                    )
                )
            )
            info.append(
                Gtk.Label(
                    label=device.name,
                    xalign=0,
                    ellipsize=Pango.EllipsizeMode.END,
                    css_classes=["qm-title"],
                )
            )
            route = device.connection_type.lower()
            if route == "relay":
                route = "relayed"
            path = (
                self._t("badge_" + route)
                if route in ("direct", "relayed", "manual")
                else device.connection_type
            )
            subtitle = "  ·  ".join(filter(None, (device.address or device.device_id, path)))
            info.append(
                Gtk.Label(
                    label=subtitle,
                    xalign=0,
                    wrap=True,
                    lines=2,
                    wrap_mode=Pango.WrapMode.WORD_CHAR,
                    ellipsize=Pango.EllipsizeMode.END,
                    css_classes=["qm-dim"],
                )
            )
            row.append(info)

            status = Gtk.Box(spacing=7, width_request=96)
            progress = self._waiting.get(device.device_id)
            waiting = progress.label(self._loc) if progress else None
            state = "connected" if active else "online" if device.online else "offline"
            dot = "badge-info" if active else "badge-ok" if device.online else "badge-muted"
            status.append(Gtk.Box(valign=Gtk.Align.CENTER, css_classes=["qm-dot", dot]))
            status.append(
                Gtk.Label(
                    label=waiting or self._t("status_active" if active else "networkOnly" if device.online else "status_offline"),
                    wrap=True, max_width_chars=16,
                    css_classes=["qm-" + state],
                )
            )
            row.append(status)

            if device.paired:
                fav = Gtk.Button(
                    icon_name="starred-symbolic" if device.favorite else "non-starred-symbolic",
                    tooltip_text=self._t(
                        "btn_favorite_remove" if device.favorite else "btn_favorite_add"
                    ),
                    valign=Gtk.Align.CENTER,
                    width_request=30,
                    sensitive=self._builder is not None,
                    css_classes=["qm-action", "qm-icon"],
                )
                if device.favorite:
                    fav.add_css_class("qm-star")
                fav.connect("clicked", lambda _: self._toggle_favorite(device))
                row.append(fav)
            else:
                row.append(Gtk.Box(width_request=30))

            if device.paired:
                apps_btn = Gtk.Button(
                    label=self._t("btn_apps"),
                    tooltip_text=self._t("tab_apps"),
                    width_request=84,
                    valign=Gtk.Align.CENTER,
                    sensitive=self._builder is not None and bool(device.online or active),
                    css_classes=["qm-action", "qm-secondary"],
                )
                apps_btn.connect("clicked", lambda _, dev=device: self._open_apps_for_device(dev))
                row.append(apps_btn)

            if active:
                title, style, action = "btn_cancel" if waiting else "btn_disconnect", "qm-disconnect", self._disconnect_device
            elif device.paired:
                title, style, action = "btn_connect", "qm-connect", self._connect_device
            else:
                title, style, action = (
                    "btn_pair_device",
                    "qm-secondary",
                    self._open_add_device_dialog,
                )
            button = Gtk.Button(
                label=self._t(title),
                tooltip_text=self._t("btn_desktop") if device.paired else None,
                width_request=104,
                valign=Gtk.Align.CENTER,
                css_classes=["qm-action", style],
            )
            button.set_sensitive(
                active
                or (
                    self._builder is not None
                    and (not device.paired or bool(device.can_connect and device.address))
                )
            )
            button.connect("clicked", lambda _: action(device))
            row.append(button)
            row.append(self._device_menu(device))
            return row

        def _toggle_favorite(self, device: DeviceEntry) -> None:
            if self._builder is None:
                return
            cmd = self._builder.devices_set_favorite_cmd(device.device_id, not device.favorite)
            self._run_cli_async(cmd, lambda _out: self._refresh_all())

        def _viewer_environment(self) -> dict[str, str]:
            extra: dict[str, Optional[str]] = {
                "QUICKMOTE_CAPTURE_GESTURES": "1" if self._settings.capture_gestures else "0",
                "QUICKMOTE_DESKTOP_BUS": None,
            }
            bus = self._app.get_dbus_connection()
            if bus is not None:
                extra["QUICKMOTE_DESKTOP_BUS"] = (
                    bus.get_unique_name() + self._app.get_dbus_object_path()
                )
            return build_child_env(extra=extra)

        def _detect_preferred_display_size(self) -> tuple[Optional[int], Optional[int]]:
            """Returns the active monitor's physical pixel dimensions, or ``(None, None)``."""
            try:
                window = getattr(self, "_window", None)
                display = window.get_display() if window is not None else None
                if display is None:
                    display = Gdk.Display.get_default()
                if display is None:
                    return (None, None)

                monitor = None
                if window is not None and hasattr(window, "get_surface"):
                    surface = window.get_surface()
                    if surface is not None and hasattr(display, "get_monitor_at_surface"):
                        monitor = display.get_monitor_at_surface(surface)

                if monitor is None and hasattr(display, "get_monitors"):
                    monitors = display.get_monitors()
                    if monitors is not None and monitors.get_n_items() > 0:
                        monitor = monitors.get_item(0)

                if monitor is None:
                    return (None, None)

                geometry = monitor.get_geometry()
                scale = 1.0
                if hasattr(monitor, "get_scale"):
                    raw_scale = monitor.get_scale()
                    if raw_scale and raw_scale > 0:
                        scale = float(raw_scale)
                elif hasattr(monitor, "get_scale_factor"):
                    raw_scale = monitor.get_scale_factor()
                    if raw_scale and raw_scale > 0:
                        scale = float(raw_scale)

                width = int(round(geometry.width * scale))
                height = int(round(geometry.height * scale))
                if width > 0 and height > 0:
                    return (width, height)
            except Exception:
                return (None, None)
            return (None, None)

        def _connect_device(self, device: DeviceEntry, invitation: Optional[str] = None,
                            pin: Optional[str] = None) -> None:
            if self._builder is None:
                return
            if self._settings.portable and not invitation:
                return
            target = device.device_id if device.paired else (device.address or device.name)
            preferred_width, preferred_height = self._detect_preferred_display_size()
            cmd = self._builder.connect_cmd(
                target=target,
                lang=self._settings.lang,
                input_mode=self._settings.input_mode,
                reconnect_window_secs=self._settings.reconnect_window_secs,
                pair_on_connect=invitation is not None, fingerprint=pin,
                portable=self._settings.portable,
                allow_loopback=self._settings.allow_loopback,
                preferred_width=preferred_width,
                preferred_height=preferred_height,
            )
            self._set_status_bar(self._t("status_bar_connecting", name=device.name))

            key = device.device_id
            if self._is_device_session_active(key):
                return
            try:
                proc = subprocess.Popen(
                    cmd, stdin=subprocess.PIPE if invitation else subprocess.DEVNULL,
                    env=self._viewer_environment(),
                    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace",
                )
            except OSError as exc:
                self._set_status_bar(str(exc))
                return

            with self._sessions_lock:
                self._active_sessions[key] = proc
            self._session_devices[key] = device
            self._waiting[key] = SessionProgress("connecting")
            self._render_device_lists()

            def update(progress: SessionProgress) -> bool:
                if self._active_sessions.get(key) is not proc:
                    return False
                phase = progress.phase
                if phase in ("desktopReady", "viewOnly"):
                    self._waiting[key] = SessionProgress("desktopReady")
                    if phase == "viewOnly":
                        self._show_banner(self._t(phase), is_error=False)
                elif phase == "status_active":
                    self._waiting.pop(key, None)
                    self._set_status_bar(self._t("status_bar_connected", name=device.name))
                else:
                    self._waiting[key] = progress
                    self._set_status_bar(progress.label(self._loc))
                self._render_device_lists()
                return False

            def finished() -> bool:
                with self._sessions_lock:
                    if self._active_sessions.get(key) is not proc:
                        return False
                    del self._active_sessions[key]
                self._session_devices.pop(key, None)
                self._waiting.pop(key, None)
                if proc.returncode not in (0, 130, -signal.SIGINT):
                    message = self._t("failed") if invitation else self._t("hostHelp")
                    self._show_banner(message, is_error=True)
                    self._set_status_bar(message)
                else:
                    self._set_status_bar(self._t("status_bar_disconnected", name=device.name))
                self._render_device_lists()
                self._render_diagnostics_view()
                return False

            def worker() -> None:
                if invitation and proc.stdin:
                    try:
                        with proc.stdin:
                            proc.stdin.write(invitation + "\n")
                    except BrokenPipeError:
                        pass
                assert proc.stderr is not None
                with proc.stderr:
                    for line in proc.stderr:
                        progress = session_progress(line.strip())
                        if progress:
                            GLib.idle_add(update, progress)
                proc.wait()
                GLib.idle_add(finished)

            threading.Thread(target=worker, name="quickmote-connect", daemon=True).start()

        def _disconnect_device(self, device: DeviceEntry) -> None:
            with self._sessions_lock:
                proc = self._active_sessions.get(device.device_id)
            if proc is not None and proc.poll() is None:
                threading.Thread(
                    target=terminate_process_gracefully,
                    args=(proc, signal.SIGINT, 1.8),
                    name="quickmote-disconnect",
                    daemon=True,
                ).start()
            if self._builder is not None and not self._settings.portable:
                target = device.device_id if device.paired else device.name
                self._run_cli_async(
                    self._builder.disconnect_cmd(target),
                    lambda _out: self._refresh_all(),
                    on_error=lambda _err: self._render_device_lists(),
                )

        # ------------------------------------------------------------------
        # Incoming Connections (Host) toggle & stderr event monitor
        # ------------------------------------------------------------------

        def _on_host_switch_toggled(self, switch: Any, state: bool) -> bool:
            if self._updating_host_switch:
                return False
            if state:
                self._start_host_process()
            else:
                self._resume_sharing = False
                self._stop_host_process_async()
            return False

        def _set_host_switch_programmatic(self, active: bool) -> None:
            if self._host_switch is None:
                return
            self._updating_host_switch = True
            try:
                self._host_switch.set_active(active)
                self._host_switch.set_state(active)
            finally:
                self._updating_host_switch = False

        def _resolve_host_bind_address(self) -> Optional[str]:
            ts_ip = detect_local_tailscale_ipv4()
            if ts_ip is not None:
                return f"{ts_ip}:{self._settings.host_port}"
            if self._settings.allow_loopback:
                return f"127.0.0.1:{self._settings.host_port}"
            return None

        def _start_host_process(self, interactive: bool = False) -> None:
            if self._settings.portable or self._host_state_key == "host_status_starting":
                return
            if self._builder is None:
                self._set_host_switch_programmatic(False)
                self._show_banner(self._t("status_bar_binary_missing"), is_error=True)
                return

            self._clear_banner()
            self._set_host_badge("host_status_starting", "badge-warn")
            launch = self._host_launch = object()

            def dispatch(callback: Callable, *args: Any) -> None:
                def run_if_current() -> bool:
                    if self._host_launch is launch:
                        callback(*args)
                    return False

                GLib.idle_add(run_if_current)

            def worker() -> None:
                bind_addr = self._resolve_host_bind_address()
                if bind_addr is None:
                    dispatch(self._on_host_start_failed, self._t("err_no_tailscale_ip"))
                    return

                assert self._builder is not None
                cmd = self._builder.host_cmd(
                    bind_addr=bind_addr,
                    cursor_mode=self._settings.cursor_mode,
                    unattended=not interactive,
                    fps=self._settings.host_fps,
                    allow_loopback=self._settings.allow_loopback,
                    bitrate_kbps=self._settings.max_bitrate_kbps,
                    quality_profile=self._settings.quality_profile,
                    resolution_scale=self._settings.resolution_scale,
                )
                with self._host_lock:
                    if self._host_launch is not launch:
                        return
                    try:
                        proc = subprocess.Popen(
                            cmd,
                            stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.PIPE,
                            text=True,
                            bufsize=1,
                            env=build_child_env(),
                        )
                    except OSError as exc:
                        dispatch(self._on_host_start_failed, str(exc))
                        return
                    self._host_proc = proc

                err_lines: list[str] = []
                assert proc.stderr is not None
                for raw_line in proc.stderr:
                    event = parse_host_event_line(raw_line)
                    if event is not None:
                        dispatch(self._on_host_event, event, bind_addr)
                    else:
                        cleaned = raw_line.strip()
                        if cleaned:
                            err_lines.append(cleaned)
                            if len(err_lines) > 20:
                                err_lines = err_lines[-20:]

                rc = proc.wait()
                with self._host_lock:
                    was_current = self._host_proc is proc
                    if was_current:
                        self._host_proc = None
                if was_current:
                    full_err = "\n".join(err_lines)
                    dispatch(self._on_host_exited, rc, full_err)

            threading.Thread(target=worker, name="quickmote-host-serve", daemon=True).start()

        def _on_host_start_failed(self, reason: str) -> bool:
            self._invite_pending = False
            self._set_host_switch_programmatic(False)
            self._set_host_badge("host_status_error", "badge-err")
            self._show_banner(reason, is_error=True)
            if self._resume_sharing:
                def retry() -> bool:
                    if self._resume_sharing and login_sharing(autostart) and not self._host_switch.get_active():
                        self._set_host_switch_programmatic(True)
                        self._start_host_process()
                    return False
                GLib.timeout_add_seconds(15, retry)
            return False

        def _on_host_event(self, event: HostEvent, bind_addr: str) -> bool:
            if event.kind == "ready":
                self._resume_sharing = False
                port = event.port if event.port is not None else self._settings.host_port
                self._listening_address = f"{bind_addr.rsplit(':', 1)[0]}:{port}"
                self._host_fp = event.fingerprint
                self._render_identity_bar()
                self._set_host_badge("host_status_ready", "badge-ok", port=port)
                self._render_setup()
                if self._invite_pending:
                    self._invite_pending = False
                    self._show_invitation()
            elif event.kind == "connected":
                self._set_host_badge("host_status_connected", "badge-info")
            elif event.kind == "disconnected":
                self._set_host_badge(
                    "host_status_ready", "badge-ok", port=self._settings.host_port
                )
            elif event.kind == "rejected":
                self._set_host_badge(
                    "host_status_rejected",
                    "badge-warn",
                    reason=event.reason or "unauthorized",
                )
            elif event.kind == "paired":
                if self._invite_window:
                    self._invite_window.close()
                self._test_input.set_text("")
                self._test_input.set_placeholder_text(self._t("testInput"))
                self._test_input.set_visible(True)
                self._set_status_bar(self._t("check"))
                msg = (
                    self._t("host_event_paired", peer=event.detail)
                    if event.detail
                    else self._t("host_event_paired_generic")
                )
                self._show_banner(msg + " " + self._t("check"), is_error=False)
                self._refresh_all()
            return False

        def _on_host_exited(self, returncode: int, err_message: str) -> bool:
            self._invite_pending = False
            if self._invite_window:
                self._invite_window.close()
            self._set_host_switch_programmatic(False)
            if returncode not in (0, -signal.SIGINT, 130):
                self._set_host_badge("host_status_error", "badge-err")
                msg = err_message or f"Host exited with status {returncode}"
                self._show_banner(msg, is_error=True)
            else:
                self._set_host_badge("host_status_off", "badge-muted")
            return False

        def _stop_host_process_async(self) -> None:
            self._invite_pending = False
            if self._invite_window:
                self._invite_window.close()
            self._test_input.set_visible(False)
            self._test_input.set_text("")
            self._set_host_badge("host_status_off", "badge-muted")
            self._render_setup()
            self._stop_host_process(background=True)

        def _stop_host_process(self, background: bool = False) -> None:
            with self._host_lock:
                self._host_launch = None
                proc = self._host_proc
                self._host_proc = None
            if background:
                threading.Thread(target=self._terminate_host, args=(proc,), daemon=True).start()
            else:
                self._terminate_host(proc)

        @staticmethod
        def _terminate_host(proc: Optional[subprocess.Popen[str]]) -> None:
            terminate_process_gracefully(
                proc,
                initial_signal=signal.SIGINT,
                grace_seconds=1.8,
            )

        # ------------------------------------------------------------------
        # Diagnostics view rendering
        # ------------------------------------------------------------------

        def _render_diagnostics_view(self) -> None:
            if self._diag_box is None:
                return
            _clear_box(self._diag_box)

            def card(parent: Any, title: str, rows: list[tuple[str, str]]) -> None:
                box = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL,
                    spacing=10,
                    hexpand=True,
                    valign=Gtk.Align.START,
                    css_classes=["qm-card"],
                )
                box.append(Gtk.Label(label=self._t(title), xalign=0, css_classes=["qm-title"]))
                for key, text in rows:
                    row = Gtk.Box(spacing=12)
                    row.append(
                        Gtk.Label(label=self._t(key), xalign=0, wrap=True, css_classes=["qm-dim"])
                    )
                    row.append(
                        Gtk.Label(
                            label=text,
                            xalign=1,
                            hexpand=True,
                            selectable=True,
                            wrap=True,
                            wrap_mode=Pango.WrapMode.WORD_CHAR,
                            max_width_chars=32,
                        )
                    )
                    box.append(row)
                parent.append(box)

            status = self._status
            if status:
                card(
                    self._diag_box,
                    "diag_identity",
                    [
                        ("diag_device_id", status.device_id or self._t("identity_uninitialized")),
                        ("diag_fp", status.fingerprint or "—"),
                        ("diag_storage", status.storage_mode),
                    ],
                )

            diag = self._diagnostics
            if not diag:
                self._diag_box.append(
                    Gtk.Label(label=self._t("diag_loading"), css_classes=["qm-dim"])
                )
                return
            upper = Gtk.Box(spacing=14, homogeneous=True)
            lower = Gtk.Box(spacing=14, homogeneous=True)
            self._diag_box.append(upper)
            self._diag_box.append(lower)
            touchpad_text = format_app_touchpad_status(
                self._settings.lang,
                probe_linux_touchpad_status() if self._settings.capture_gestures
                else TouchpadCaptureStatus(mode="disabled"),
            )
            card(
                upper,
                "diag_platform",
                [
                    ("diag_platform", diag.platform),
                    ("diag_encoders", ", ".join(diag.encoder_capabilities) or "—"),
                    ("diag_decoders", ", ".join(diag.decoder_capabilities) or "—"),
                    ("diag_touchpad_gestures", touchpad_text),
                ],
            )
            ts = diag.tailscale
            card(
                upper,
                "diag_tailscale",
                [
                    (
                        "diag_tailscale",
                        self._t("status_active" if ts.available else "network_unavailable"),
                    ),
                    ("diag_peers", str(ts.peer_count)),
                    ("status_online", str(ts.online_peers)),
                    ("badge_direct", str(ts.direct_peers)),
                    ("badge_relayed", str(ts.relayed_peers)),
                ],
            )
            rss = (
                f"{diag.process_rss_mb:.2f} MB"
                if diag.process_rss_mb is not None
                else self._t("diag_unmeasured")
            )
            card(
                lower,
                "diag_resources",
                [("diag_rss_mb", rss), ("diag_binary_mb", f"{diag.binary_size_mb:.2f} MB")],
            )
            with self._sessions_lock:
                session_count = len(self._active_sessions)
            card(
                lower,
                "diag_sessions",
                [
                    ("diag_paired_count", str(diag.paired_devices_active)),
                    (
                        "diag_active",
                        str(max(session_count, status.active_sessions if status else 0)),
                    ),
                ],
            )

        # ------------------------------------------------------------------
        # Settings view rendering & saving
        # ------------------------------------------------------------------

        def _render_settings_view(self) -> None:
            if self._settings_container is None:
                return
            _clear_box(self._settings_container)

            def group(key: str) -> Any:
                panel = Gtk.Box(
                    orientation=Gtk.Orientation.VERTICAL, spacing=12, css_classes=["qm-card"]
                )
                panel.append(Gtk.Label(label=self._t(key), xalign=0, css_classes=["qm-title"]))
                self._settings_container.append(panel)
                return panel

            def field(panel: Any, key: str, widget: Any) -> None:
                row = Gtk.Box(spacing=16)
                label = Gtk.Label(label=self._t(key), xalign=0, hexpand=True, wrap=True)
                label.set_mnemonic_widget(widget)
                row.append(label)
                row.append(widget)
                panel.append(row)

            host = group("settings_host")
            client = group("settings_client")
            login = Gtk.Switch(active=login_sharing(autostart), sensitive=installed and not self._settings.portable)
            field(host, "login", login)
            host.append(Gtk.Label(label=self._t("startHelp"), xalign=0, wrap=True, css_classes=["qm-dim"]))
            # Language
            lang_dd = Gtk.DropDown.new_from_strings(["English (en)", "Polski (pl)"])
            lang_dd.set_selected(1 if self._settings.lang == "pl" else 0)
            language = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, css_classes=["qm-card"])
            field(language, "settings_language", lang_dd)
            self._settings_container.prepend(language)

            # Host port
            port_adj = Gtk.Adjustment(
                value=float(self._settings.host_port),
                lower=1024.0,
                upper=65535.0,
                step_increment=1.0,
                page_increment=10.0,
                page_size=0.0,
            )
            port_spin = Gtk.SpinButton(adjustment=port_adj, climb_rate=1.0, digits=0)
            field(host, "settings_host_port", port_spin)

            fps_options = sorted({30, 60, self._settings.host_fps})
            fps = Gtk.DropDown.new_from_strings([f"{rate} FPS" for rate in fps_options])
            fps.set_selected(fps_options.index(self._settings.host_fps))
            field(host, "settings_fps", fps)

            # Cursor mode
            cursor_dd = Gtk.DropDown.new_from_strings(
                [self._t("settings_cursor_local"), self._t("settings_cursor_embedded")]
            )
            cursor_dd.set_selected(1 if self._settings.cursor_mode == "embedded" else 0)
            field(host, "settings_cursor_mode", cursor_dd)

            # Input mode
            input_dd = Gtk.DropDown.new_from_strings(
                [self._t("settings_input_auto"), self._t("settings_input_physical")]
            )
            input_dd.set_selected(1 if self._settings.input_mode == "physical" else 0)
            field(client, "settings_input_mode", input_dd)
            gestures = Gtk.Switch(active=self._settings.capture_gestures, valign=Gtk.Align.CENTER)
            field(client, "settings_capture_gestures", gestures)

            # Quality profile
            quality_keys = (
                "settings_quality_auto",
                "settings_quality_coding",
                "settings_quality_balanced",
                "settings_quality_ultra_low_latency",
                "settings_quality_max_quality",
            )
            quality_dd = Gtk.DropDown.new_from_strings([self._t(k) for k in quality_keys])
            quality_idx = (
                VALID_QUALITY_PROFILES.index(self._settings.quality_profile)
                if self._settings.quality_profile in VALID_QUALITY_PROFILES
                else 0
            )
            quality_dd.set_selected(quality_idx)
            field(host, "settings_quality_profile", quality_dd)

            # Resolution scale
            scale_keys = (
                "settings_scale_auto",
                "settings_scale_native",
                "settings_scale_75",
                "settings_scale_50",
            )
            scale_dd = Gtk.DropDown.new_from_strings([self._t(k) for k in scale_keys])
            scale_idx = (
                VALID_RESOLUTION_SCALES.index(self._settings.resolution_scale)
                if self._settings.resolution_scale in VALID_RESOLUTION_SCALES
                else 0
            )
            scale_dd.set_selected(scale_idx)
            field(host, "settings_resolution_scale", scale_dd)

            # Max bitrate (kbps, 0 = Auto)
            bitrate_adj = Gtk.Adjustment(
                value=float(self._settings.max_bitrate_kbps or 0),
                lower=0.0,
                upper=500000.0,
                step_increment=1000.0,
                page_increment=5000.0,
                page_size=0.0,
            )
            bitrate_spin = Gtk.SpinButton(adjustment=bitrate_adj, climb_rate=1.0, digits=0)
            field(host, "settings_max_bitrate", bitrate_spin)

            # Portable mode
            portable_sw = Gtk.Switch()
            portable_sw.set_active(self._settings.portable)
            portable_sw.set_halign(Gtk.Align.START)
            field(client, "settings_portable_mode", portable_sw)

            # Loopback toggle
            loop_sw = Gtk.Switch()
            loop_sw.set_active(self._settings.allow_loopback)
            loop_sw.set_halign(Gtk.Align.START)
            field(client, "settings_allow_loopback", loop_sw)

            # Seamless Apps & Experience settings
            seamless = group("settings_seamless")
            action_keys = (
                "settings_action_desktop",
                "settings_action_apps",
                "settings_action_details",
                "settings_action_remembered",
            )
            default_action_dd = Gtk.DropDown.new_from_strings([self._t(k) for k in action_keys])
            default_action_idx = (
                VALID_DEFAULT_DEVICE_ACTIONS.index(self._settings.default_device_action)
                if self._settings.default_device_action in VALID_DEFAULT_DEVICE_ACTIONS
                else 0
            )
            default_action_dd.set_selected(default_action_idx)
            field(seamless, "settings_default_device_action", default_action_dd)

            startup_keys = ("tab_devices", "tab_apps", "tab_workspaces")
            startup_dd = Gtk.DropDown.new_from_strings([self._t(k) for k in startup_keys])
            startup_idx = (
                VALID_STARTUP_TABS.index(self._settings.startup_tab)
                if self._settings.startup_tab in VALID_STARTUP_TABS
                else 0
            )
            startup_dd.set_selected(startup_idx)
            field(seamless, "settings_startup_tab", startup_dd)

            indexing_keys = (
                "settings_indexing_favorites",
                "settings_indexing_all",
                "settings_indexing_manual",
            )
            indexing_dd = Gtk.DropDown.new_from_strings([self._t(k) for k in indexing_keys])
            indexing_idx = (
                VALID_LAUNCHER_INDEXING.index(self._settings.launcher_indexing)
                if self._settings.launcher_indexing in VALID_LAUNCHER_INDEXING
                else 0
            )
            indexing_dd.set_selected(indexing_idx)
            field(seamless, "settings_launcher_indexing", indexing_dd)

            corner_dwell_sw = Gtk.Switch(
                active=self._settings.enable_corner_dwell, valign=Gtk.Align.CENTER
            )
            field(seamless, "settings_enable_corner_dwell", corner_dwell_sw)

            game_mode_sw = Gtk.Switch(
                active=self._settings.game_mode_enabled, valign=Gtk.Align.CENTER
            )
            field(seamless, "settings_game_mode_enabled", game_mode_sw)

            self._settings_feedback_label = Gtk.Label(xalign=0, wrap=True, css_classes=["qm-dim"])

            btn_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=10)
            self._settings_feedback_label.set_hexpand(True)
            btn_row.append(self._settings_feedback_label)
            save_btn = Gtk.Button(label=self._t("btn_save_settings"))
            save_btn.set_css_classes(["qm-action", "qm-primary"])

            def on_save(_btn: Any) -> None:
                if portable_sw.get_active() != self._settings.portable and (self._host_switch.get_active() or self._active_sessions):
                    self._show_banner(self._t("endShare"))
                    return
                if installed and not self._settings.portable:
                    try:
                        set_login_sharing(autostart, login.get_active() and not portable_sw.get_active())
                    except OSError:
                        self._show_banner(self._t("loginFailed"), is_error=True)
                        return
                chosen_lang = "pl" if lang_dd.get_selected() == 1 else "en"
                self._settings.host_fps = fps_options[fps.get_selected()]
                self._settings.host_port = int(port_spin.get_value_as_int())
                self._settings.cursor_mode = (
                    "embedded" if cursor_dd.get_selected() == 1 else "local"
                )
                self._settings.input_mode = (
                    "physical" if input_dd.get_selected() == 1 else "auto-translate"
                )
                self._settings.capture_gestures = gestures.get_active()
                self._gesture_action.set_state(GLib.Variant("b", self._settings.capture_gestures))
                q_sel = int(quality_dd.get_selected())
                self._settings.quality_profile = (
                    VALID_QUALITY_PROFILES[q_sel]
                    if 0 <= q_sel < len(VALID_QUALITY_PROFILES)
                    else "auto"
                )
                s_sel = int(scale_dd.get_selected())
                self._settings.resolution_scale = (
                    VALID_RESOLUTION_SCALES[s_sel]
                    if 0 <= s_sel < len(VALID_RESOLUTION_SCALES)
                    else "auto"
                )
                bitrate_val = int(bitrate_spin.get_value_as_int())
                self._settings.max_bitrate_kbps = bitrate_val if bitrate_val > 0 else None
                if self._settings.portable != portable_sw.get_active():
                    self._devices = []
                    self._status = None
                self._settings.portable = bool(portable_sw.get_active())
                self._settings.allow_loopback = bool(loop_sw.get_active())
                a_sel = int(default_action_dd.get_selected())
                self._settings.default_device_action = (
                    VALID_DEFAULT_DEVICE_ACTIONS[a_sel]
                    if 0 <= a_sel < len(VALID_DEFAULT_DEVICE_ACTIONS)
                    else "desktop"
                )
                st_sel = int(startup_dd.get_selected())
                self._settings.startup_tab = (
                    VALID_STARTUP_TABS[st_sel]
                    if 0 <= st_sel < len(VALID_STARTUP_TABS)
                    else "devices"
                )
                ix_sel = int(indexing_dd.get_selected())
                self._settings.launcher_indexing = (
                    VALID_LAUNCHER_INDEXING[ix_sel]
                    if 0 <= ix_sel < len(VALID_LAUNCHER_INDEXING)
                    else "favorites"
                )
                self._settings.enable_corner_dwell = bool(corner_dwell_sw.get_active())
                self._settings.game_mode_enabled = bool(game_mode_sw.get_active())
                self._apply_language(chosen_lang, persist=False)

                try:
                    saved = save_settings(self._settings, config_dir=cli_cfg.config_dir)
                except OSError as exc:
                    if self._settings_feedback_label is not None:
                        self._settings_feedback_label.set_label(str(exc))
                    return

                msg = (
                    self._t("settings_portable_notice")
                    if saved is None
                    else self._t("settings_saved")
                )
                if self._settings_feedback_label is not None:
                    self._settings_feedback_label.set_label(msg)
                self._refresh_all()

            save_btn.connect("clicked", on_save)
            btn_row.append(save_btn)
            self._settings_container.append(btn_row)

        # ------------------------------------------------------------------
        # Modal Dialog 1: Pairing Dialog (Generate Code/QR + Accept Client)
        # ------------------------------------------------------------------

        def _qr_texture(self, uri: str) -> Any:
            """Build an integer-scaled QR in memory. No temporary files or network requests are needed."""
            try:
                import qrcode
            except ImportError:
                return None
            try:
                code = qrcode.QRCode(border=4)
                code.add_data(uri)
                matrix = code.get_matrix()
            except (ValueError, qrcode.exceptions.DataOverflowError):
                return None
            scale = max(1, 180 // len(matrix))
            side = len(matrix) * scale
            pixels = b"".join(
                b"".join((b"\x00" if dark else b"\xff") * (3 * scale) for dark in row) * scale
                for row in matrix
            )
            return Gdk.MemoryTexture.new(
                side, side, Gdk.MemoryFormat.R8G8B8, GLib.Bytes.new(pixels), side * 3
            )

        def _open_pairing_dialog(self) -> None:
            if self._settings.portable:
                self._show_banner(self._t("settings_portable_notice"))
                return
            if self._builder is None:
                self._set_status_bar(self._t("status_bar_binary_missing"))
                return

            prompt = Gtk.MessageDialog(
                transient_for=self._window, modal=True, text=self._t("share"),
                secondary_text=self._t("consent"),
            )
            prompt.add_button(self._t("btn_cancel"), Gtk.ResponseType.CANCEL)
            prompt.add_button(self._t("invite"), Gtk.ResponseType.OK)
            picker = Gtk.CheckButton(label=self._t("picker"), active=True)
            picker.set_visible(not self._host_switch.get_active())
            prompt.get_message_area().append(picker)

            def confirm(_prompt: Any, response: int) -> None:
                interactive = picker.get_active()
                prompt.destroy()
                if response != Gtk.ResponseType.OK:
                    return
                if self._listening_address:
                    self._show_invitation()
                else:
                    self._invite_pending = True
                    self._set_host_switch_programmatic(True)
                    self._start_host_process(interactive=interactive)

            prompt.connect("response", confirm)
            prompt.present()

        def _show_invitation(self) -> None:
            if not self._listening_address:
                return
            dialog = Gtk.Window(
                transient_for=self._window,
                modal=True,
                default_width=640,
                title=self._t("dialog_pair_title"),
            )
            outer = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=16,
                css_classes=["qm-root", "qm-dialog"],
            )
            dialog.set_child(outer)
            content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=16)
            scroll = Gtk.ScrolledWindow(max_content_height=500, propagate_natural_height=True)
            scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
            scroll.set_child(content)
            outer.append(scroll)

            # Shared state for countdown timer & last generated code
            state: dict[str, Any] = {"challenge": None, "timer_id": None}

            def stop_timer() -> None:
                tid = state.get("timer_id")
                if tid is not None:
                    GLib.source_remove(tid)
                    state["timer_id"] = None

            def closed(_window: Any) -> bool:
                self._invite_window = None
                stop_timer()
                return False

            self._invite_window = dialog
            dialog.connect("close-request", closed)

            identity = Gtk.Box(spacing=16, css_classes=["qm-card"])
            content.append(identity)
            qr = Gtk.Picture(visible=False, valign=Gtk.Align.CENTER, can_shrink=False)
            identity.append(qr)
            gen_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10, hexpand=True)
            identity.append(gen_box)
            gen_box.append(
                Gtk.Label(
                    label=self._t("dialog_pair_code_label"), xalign=0, css_classes=["qm-title"]
                )
            )
            gen_grid = Gtk.Grid()
            gen_grid.set_column_spacing(12)
            gen_grid.set_row_spacing(8)

            host_name_entry = Gtk.Entry()
            host_name_entry.set_hexpand(True)
            host_name_entry.set_text(default_host_name())

            default_addr = self._listening_address
            host_addr_entry = Gtk.Entry(text=default_addr, hexpand=True, editable=False)

            gen_grid.attach(
                Gtk.Label(label=self._t("dialog_pair_host_name"), xalign=0.0), 0, 0, 1, 1
            )
            gen_grid.attach(host_name_entry, 1, 0, 1, 1)
            gen_grid.attach(
                Gtk.Label(label=self._t("dialog_pair_host_addr"), xalign=0.0), 0, 1, 1, 1
            )
            gen_grid.attach(host_addr_entry, 1, 1, 1, 1)
            code_lbl = Gtk.Label(label="---- ----")
            code_lbl.add_css_class("qm-code-large")
            code_lbl.set_selectable(True)
            code_lbl.set_halign(Gtk.Align.START)
            gen_box.append(code_lbl)

            expiry_lbl = Gtk.Label(label="")
            expiry_lbl.add_css_class("qm-dim")
            expiry_lbl.set_halign(Gtk.Align.START)
            gen_box.append(expiry_lbl)

            details = Gtk.Expander(label=self._t("dialog_pair_details"))
            details.set_child(gen_grid)
            details.set_expanded(not default_addr)
            gen_box.append(details)

            copy_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            copy_code_btn = Gtk.Button(label=self._t("dialog_pair_copy_code"))
            copy_code_btn.set_sensitive(False)
            copy_qr_btn = Gtk.Button(label=self._t("copyLink"))
            copy_qr_btn.set_sensitive(False)
            copy_row.append(copy_code_btn)
            copy_row.append(copy_qr_btn)
            gen_box.append(copy_row)
            gen_box.append(Gtk.Label(label=self._t("confirm"), xalign=0, wrap=True))
            approve = Gtk.Button(label=self._t("approve"), sensitive=False, css_classes=["qm-primary"])
            gen_box.append(approve)
            gen_btn = Gtk.Button(
                label=self._t("dialog_pair_generate_btn"), css_classes=["qm-action", "qm-secondary"]
            )
            gen_box.append(gen_btn)

            gen_err_lbl = Gtk.Label(label="")
            gen_err_lbl.set_xalign(0.0)
            gen_err_lbl.set_wrap(True)
            gen_err_lbl.set_selectable(True)
            gen_err_lbl.add_css_class("badge-err")
            gen_err_lbl.set_visible(False)
            gen_box.append(gen_err_lbl)

            acc_box = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL, spacing=10, css_classes=["qm-card"]
            )
            acc_box.append(
                Gtk.Label(
                    label=self._t("dialog_pair_tab_accept"), xalign=0, css_classes=["qm-title"]
                )
            )
            manual = Gtk.Expander(label=self._t("details"))
            manual.set_child(acc_box)
            content.append(manual)
            acc_grid = Gtk.Grid()
            acc_grid.set_column_spacing(12)
            acc_grid.set_row_spacing(8)

            acc_code_entry = Gtk.Entry()
            acc_code_entry.set_hexpand(True)
            acc_name_entry = Gtk.Entry()
            acc_name_entry.set_hexpand(True)
            acc_fp_entry = Gtk.Entry()
            acc_fp_entry.set_hexpand(True)
            acc_fp_entry.add_css_class("qm-mono")

            acc_grid.attach(
                Gtk.Label(label=self._t("dialog_pair_accept_code"), xalign=0.0), 0, 0, 1, 1
            )
            acc_grid.attach(acc_code_entry, 1, 0, 1, 1)
            acc_grid.attach(
                Gtk.Label(label=self._t("dialog_pair_peer_name"), xalign=0.0), 0, 1, 1, 1
            )
            acc_grid.attach(acc_name_entry, 1, 1, 1, 1)
            acc_grid.attach(Gtk.Label(label=self._t("dialog_pair_peer_fp"), xalign=0.0), 0, 2, 1, 1)
            acc_grid.attach(acc_fp_entry, 1, 2, 1, 1)
            acc_box.append(acc_grid)

            chk_view = Gtk.CheckButton(label=self._t("perm_view"))
            chk_view.set_active(True)
            chk_ctrl = Gtk.CheckButton(label=self._t("perm_control"))
            chk_ctrl.set_active(True)
            chk_clip = Gtk.CheckButton(label=self._t("perm_clipboard"))
            chk_clip.set_active(True)
            acc_box.append(chk_view)
            acc_box.append(chk_ctrl)
            acc_box.append(chk_clip)

            acc_btn = Gtk.Button(label=self._t("dialog_pair_accept_btn"))
            acc_btn.set_css_classes(["qm-action", "qm-primary"])
            acc_btn.set_sensitive(False)
            acc_box.append(acc_btn)

            acc_result_lbl = Gtk.Label(label="")
            acc_result_lbl.set_wrap(True)
            acc_result_lbl.set_selectable(True)
            acc_box.append(acc_result_lbl)

            def clear_invitation() -> None:
                approve.set_sensitive(False)
                acc_btn.set_sensitive(False)
                copy_code_btn.set_sensitive(False)
                copy_qr_btn.set_sensitive(False)
                qr.set_visible(False)
                code_lbl.set_label("")
                acc_code_entry.set_text("")

            def on_tick() -> bool:
                ch: Optional[PairChallengeView] = state.get("challenge")
                if ch is None:
                    state["timer_id"] = None
                    return False
                rem = ch.remaining_secs()
                if rem <= 0:
                    clear_invitation()
                    expiry_lbl.set_label(self._t("dialog_pair_expired"))
                    state["timer_id"] = None
                    return False
                expiry_lbl.set_label(
                    self._t("dialog_pair_expires", secs=f"{rem // 60}:{rem % 60:02d}")
                )
                return True

            def do_generate(_btn: Any) -> None:
                hname = (host_name_entry.get_text() or "").strip()
                haddr = (host_addr_entry.get_text() or "").strip()
                if not hname or haddr != self._listening_address:
                    gen_err_lbl.set_label(self._t("err_missing_fields"))
                    gen_err_lbl.set_visible(True)
                    return
                gen_err_lbl.set_visible(False)
                assert self._builder is not None
                cmd = self._builder.pair_generate_cmd(
                    host_name=hname,
                    addr=haddr,
                    ttl_secs=300,
                    require_approval=True,
                )

                def on_ok(out: str) -> None:
                    ch = parse_pair_challenge_json(out)
                    state["challenge"] = ch
                    approve.set_label(self._t("approve"))
                    approve.set_sensitive(True)
                    code_lbl.set_label(ch.code)
                    texture = self._qr_texture(ch.qr_uri)
                    qr.set_paintable(texture)
                    qr.set_visible(texture is not None)
                    gen_btn.set_sensitive(True)
                    acc_code_entry.set_text(ch.code)
                    copy_code_btn.set_sensitive(True)
                    copy_qr_btn.set_sensitive(True)
                    stop_timer()
                    if on_tick() and dialog.get_visible():
                        state["timer_id"] = GLib.timeout_add(1000, on_tick)

                def on_err(msg: str) -> None:
                    gen_btn.set_sensitive(True)
                    gen_err_lbl.set_label(msg)
                    gen_err_lbl.set_visible(True)

                gen_btn.set_sensitive(False)
                clear_invitation()
                self._run_cli_async(cmd, on_ok, on_error=on_err, timeout=25.0)

            def activate(_button: Any) -> None:
                approve.set_sensitive(False)
                gen_btn.set_sensitive(False)

                def approved(_out: str) -> None:
                    approve.set_label(self._t("ready"))
                    gen_btn.set_sensitive(True)
                    acc_btn.set_sensitive(on_tick())

                def failed(_msg: str) -> None:
                    gen_err_lbl.set_label(self._t("renew"))
                    gen_err_lbl.set_visible(True)
                    gen_btn.set_sensitive(True)

                self._run_cli_async(self._builder.approve_invitation_cmd(), approved,
                                    on_error=failed, input_text=state["challenge"].code + "\n")

            approve.connect("clicked", activate)

            gen_btn.connect("clicked", do_generate)
            copy_code_btn.connect(
                "clicked",
                lambda _b: self._copy_to_clipboard(code_lbl.get_label()),
            )
            copy_qr_btn.connect(
                "clicked",
                lambda _b: self._copy_to_clipboard(state["challenge"].qr_uri),
            )

            def do_accept(_btn: Any) -> None:
                code_val = (acc_code_entry.get_text() or "").strip()
                peer_name = (acc_name_entry.get_text() or "").strip()
                peer_fp = (acc_fp_entry.get_text() or "").strip()
                if not code_val or not peer_name or not peer_fp:
                    acc_result_lbl.set_label(self._t("err_missing_fields"))
                    return
                perms = [
                    name
                    for name, chk in (
                        ("view", chk_view),
                        ("control", chk_ctrl),
                        ("clipboard", chk_clip),
                    )
                    if chk.get_active()
                ]
                assert self._builder is not None
                cmd = self._builder.pair_accept_cmd(
                    code=code_val,
                    peer_name=peer_name,
                    peer_fingerprint=peer_fp,
                    permissions=perms or ["view"],
                )

                def on_ok(out: str) -> None:
                    res: PairAcceptResult = parse_pair_accept_json(out)
                    stop_timer()
                    state["challenge"] = None
                    qr.set_visible(False)
                    code_lbl.set_label("")
                    expiry_lbl.set_label("")
                    copy_code_btn.set_sensitive(False)
                    copy_qr_btn.set_sensitive(False)
                    acc_code_entry.set_text("")
                    acc_btn.set_sensitive(False)
                    acc_result_lbl.set_label(
                        self._t(
                            "dialog_pair_accepted_msg",
                            name=res.peer_name,
                            code=res.confirmation_code,
                        )
                    )
                    self._refresh_all()

                self._run_cli_async(
                    cmd,
                    on_ok,
                    on_error=lambda msg: acc_result_lbl.set_label(msg),
                )

            acc_btn.connect("clicked", do_accept)

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            close_btn = Gtk.Button(label=self._t("btn_close"))
            close_btn.connect("clicked", lambda _b: (stop_timer(), dialog.close()))
            footer.append(close_btn)
            outer.append(footer)

            dialog.present()
            if default_addr:
                do_generate(gen_btn)

        # ------------------------------------------------------------------
        # Pair a remote device by code, or add an existing trusted device manually.
        # ------------------------------------------------------------------

        def _open_add_device_dialog(self, device: Optional[DeviceEntry] = None) -> None:
            if self._builder is None:
                self._show_banner(self._t("status_bar_binary_missing"), is_error=True)
                return
            dialog = Gtk.Window(transient_for=self._window, modal=True, default_width=540)
            dialog.set_title(self._t("dialog_pair_remote_title" if device else "dialog_add_title"))
            outer = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL,
                spacing=16,
                css_classes=["qm-root", "qm-dialog"],
            )
            dialog.set_child(outer)
            tabs, _, manual = self._choice((self._t("pair_tab"), self._t("manual_tab")), 0, 34)
            tabs.set_visible(device is None and not self._settings.portable)
            outer.append(tabs)
            instructions = self._t("pairHelp")
            intro = Gtk.Label(
                label=instructions, xalign=0, wrap=True, wrap_mode=Pango.WrapMode.WORD_CHAR
            )
            outer.append(intro)

            qr_row = Gtk.Box(spacing=8, css_classes=["qm-card"])
            qr_entry = Gtk.Entry(
                hexpand=True, placeholder_text=self._t("dialog_pair_remote_qr_placeholder")
            )
            parse = Gtk.Button(label=self._t("dialog_add_parse_qr_btn"))
            qr_row.append(qr_entry)
            qr_row.append(parse)
            outer.append(qr_row)
            qr_entry.set_placeholder_text(self._t("pasteLink"))

            fields = Gtk.Box(
                orientation=Gtk.Orientation.VERTICAL, spacing=10, css_classes=["qm-card"]
            )
            outer.append(fields)

            def field(key: str, initial: str = "") -> Any:
                label = Gtk.Label(label=self._t(key), xalign=0, css_classes=["qm-dim"])
                entry = Gtk.Entry(text=initial, hexpand=True)
                label.set_mnemonic_widget(entry)
                row = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
                row.append(label)
                row.append(entry)
                fields.append(row)
                return entry

            choices = [d for d in self._devices if not d.paired and d.online and d.address]
            picker = Gtk.DropDown.new_from_strings([self._t("choose")] + [d.name for d in choices])
            fields.append(picker)
            code = field("dialog_pair_remote_code_label")
            code.set_placeholder_text(self._t("paste"))
            code.add_css_class("qm-mono")
            address = field(
                "dialog_add_addr", normalize_remote_address(device.address or "") if device else ""
            )
            name = field("dialog_add_name", device.name if device else "")
            fp = field("dialog_add_fp")
            fp.add_css_class("qm-mono")
            def selected_peer(*_args: Any) -> None:
                index = picker.get_selected()
                peer = choices[index - 1] if 0 < index <= len(choices) else None
                address.set_text(normalize_remote_address(peer.address) if peer else "")
                name.set_text(peer.name if peer else "")
                fp.set_text("")
                code.set_text("")

            picker.connect("notify::selected", selected_peer)
            if device and device in choices:
                picker.set_selected(choices.index(device) + 1)
            fields.append(Gtk.Label(label=self._t("confirm"), xalign=0, wrap=True))
            advanced = Gtk.Expander(label=self._t("details"))
            extra = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
            for entry in (address, name, fp):
                row = entry.get_parent()
                fields.remove(row)
                extra.append(row)
            advanced.set_child(extra)
            fields.append(advanced)
            permissions = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
            presets = list_permission_presets()
            preset_dd = Gtk.DropDown.new_from_strings(
                [preset_label(p.preset_id, self._settings.lang) for p in presets]
            )
            preset_desc_lbl = Gtk.Label(
                label=preset_description(presets[0].preset_id, self._settings.lang),
                xalign=0,
                wrap=True,
                css_classes=["qm-dim"],
            )
            permissions.append(
                Gtk.Label(label=self._t("preset_title"), xalign=0, css_classes=["qm-dim"])
            )
            permissions.append(preset_dd)
            permissions.append(preset_desc_lbl)
            grants = {}
            for key in ("view", "control", "clipboard"):
                check = Gtk.CheckButton(label=self._t("perm_" + key), active=True)
                permissions.append(check)
                grants[key] = check

            def on_add_preset_changed(*_args: Any) -> None:
                idx = int(preset_dd.get_selected())
                if not (0 <= idx < len(presets)):
                    return
                chosen = presets[idx]
                preset_desc_lbl.set_label(preset_description(chosen.preset_id, self._settings.lang))
                if chosen.preset_id != "custom":
                    for g_key, chk in grants.items():
                        chk.set_active(g_key in chosen.cli_permissions)

            preset_dd.connect("notify::selected", on_add_preset_changed)
            fields.append(permissions)
            favorite = Gtk.CheckButton(
                label=self._t("dialog_add_favorite"), active=bool(device and device.favorite)
            )
            favorite.set_visible(not self._settings.portable)
            fields.append(favorite)

            error = Gtk.Label(
                xalign=0,
                wrap=True,
                wrap_mode=Pango.WrapMode.WORD_CHAR,
                selectable=True,
                visible=False,
                css_classes=["badge-err"],
            )
            outer.append(error)
            footer = Gtk.Box(spacing=8, halign=Gtk.Align.END)
            cancel = Gtk.Button(
                label=self._t("btn_cancel"),
                width_request=90,
                css_classes=["qm-action", "qm-secondary"],
            )
            cancel.connect("clicked", lambda _: dialog.close())
            submit = Gtk.Button(css_classes=["qm-action", "qm-primary"])
            footer.append(cancel)
            footer.append(submit)
            outer.append(footer)

            def update_mode(*_args: Any) -> None:
                adding = manual.get_active()
                intro.set_visible(not adding)
                picker.set_visible(not adding)
                qr_row.set_visible(adding)
                advanced.set_expanded(adding)
                code.get_parent().set_visible(not adding)
                for entry, key in ((name, "dialog_add_name"), (fp, "dialog_add_fp")):
                    label = self._t(key) if adding else f"{self._t(key)} ({self._t('optional')})"
                    entry.get_parent().get_first_child().set_label(label)
                permissions.set_visible(adding)
                error.set_visible(False)
                submit.set_label(
                    self._t("dialog_add_submit" if adding else "dialog_pair_remote_submit")
                )

            def on_error(message: str) -> None:
                submit.set_sensitive(True)
                tabs.set_sensitive(True)
                error.set_label(message)
                error.set_visible(True)

            def apply_qr(raw: str) -> bool:
                if not submit.get_sensitive():
                    return False
                try:
                    info = parse_qr_pairing_uri(raw.strip())
                except AppCoreError as exc:
                    on_error(str(exc))
                    return False
                error.set_visible(False)
                picker.set_selected(0)
                name.set_text(info.host_name or info.host_device_id)
                address.set_text(normalize_remote_address(info.host_addr))
                code.set_text(info.code)
                fp.set_text(info.host_fingerprint)
                return True

            def on_submit(_widget: Any) -> None:
                if not submit.get_sensitive():
                    return
                adding = manual.get_active()
                if not adding and code.get_text().strip().startswith("quickmote://pair?"):
                    if not apply_qr(code.get_text()):
                        return
                addr = address.get_text().strip()
                peer = name.get_text().strip()
                fingerprint = fp.get_text().strip()
                token = code.get_text().strip()
                if not adding and (len(token.encode()) > 16 or len(token.splitlines()) > 1):
                    on_error(self._t("failed"))
                    return
                if not addr:
                    advanced.set_expanded(True)
                if (
                    not addr
                    or (adding and not (peer and fingerprint))
                    or (not adding and not token)
                ):
                    on_error(self._t("err_missing_fields"))
                    return

                assert self._builder is not None
                if self._settings.portable:
                    target = normalize_remote_address(addr)
                    guest = DeviceEntry(device.device_id if device else target, peer or target, target,
                                        False, False, True, "manual", None, False, False)
                    dialog.close()
                    self._connect_device(guest, token, fingerprint or None)
                    return
                if adding:
                    cmd = self._builder.devices_add_cmd(
                        name=peer,
                        addr=addr,
                        fingerprint=fingerprint,
                        permissions=[key for key, check in grants.items() if check.get_active()]
                        or ["view"],
                        favorite=favorite.get_active(),
                    )
                else:
                    cmd = self._builder.pair_remote(
                        remote_address=normalize_remote_address(addr),
                        code=token,
                        client_name=default_host_name(),
                        peer_name=peer or None,
                        expected_fingerprint=fingerprint or None,
                        favorite=favorite.get_active(),
                        allow_loopback=self._settings.allow_loopback,
                    )

                def on_success(out: str) -> None:
                    if not dialog.get_visible():
                        self._refresh_all()
                        return
                    dialog.close()
                    if not adding:
                        try:
                            paired = parse_pair_remote_json(out)
                            paired_name = paired.host_name
                            self._connect_device(DeviceEntry(
                                paired.host_device_id, paired_name, paired.address, True,
                                favorite.get_active(), True, "manual", paired.permissions, True, False,
                            ))
                        except AppCoreError:
                            paired_name = peer or addr
                        self._show_banner(self._t("dialog_pair_remote_success", name=paired_name))
                    self._refresh_all()

                error.set_visible(False)
                tabs.set_sensitive(False)
                submit.set_sensitive(False)
                self._run_cli_async(cmd, on_success, timeout=15.0 if adding else 25.0,
                                    on_error=lambda msg: on_error(msg if adding else self._t("failed")))

            manual.connect("toggled", update_mode)

            def link_changed(entry: Any) -> None:
                uri = entry.get_text().strip()
                if uri.startswith("quickmote://pair?"):
                    apply_qr(uri)

            qr_entry.connect("changed", link_changed)
            parse.connect("clicked", lambda _: apply_qr(qr_entry.get_text()))
            qr_entry.connect("activate", lambda _: apply_qr(qr_entry.get_text()))
            code.connect("changed", link_changed)
            code.connect("activate", on_submit)
            submit.connect("clicked", on_submit)
            update_mode()
            dialog.present()
            code.grab_focus()

        def _open_permissions_dialog(self, device: DeviceEntry) -> None:
            if self._builder is None:
                return

            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("dialog_perms_title"))
            dialog.set_default_size(440, 260)

            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            box.set_css_classes(["qm-root", "qm-dialog"])
            dialog.set_child(box)

            sub = Gtk.Label(label=self._t("dialog_perms_subtitle", name=device.name))
            sub.set_wrap(True)
            sub.set_wrap_mode(Pango.WrapMode.WORD_CHAR)
            sub.set_xalign(0.0)
            box.append(sub)

            current = device.permission_set()
            presets = list_permission_presets()
            preset_dd = Gtk.DropDown.new_from_strings(
                [preset_label(p.preset_id, self._settings.lang) for p in presets]
            )
            preset_desc_lbl = Gtk.Label(
                label=preset_description(presets[0].preset_id, self._settings.lang),
                xalign=0,
                wrap=True,
                css_classes=["qm-dim"],
            )
            box.append(Gtk.Label(label=self._t("preset_title"), xalign=0, css_classes=["qm-dim"]))
            box.append(preset_dd)
            box.append(preset_desc_lbl)

            chk_view = Gtk.CheckButton(label=self._t("perm_view"))
            chk_view.set_active("view" in current)
            chk_ctrl = Gtk.CheckButton(label=self._t("perm_control"))
            chk_ctrl.set_active("control" in current)
            chk_clip = Gtk.CheckButton(label=self._t("perm_clipboard"))
            chk_clip.set_active("clipboard" in current)
            box.append(chk_view)
            box.append(chk_ctrl)
            box.append(chk_clip)

            def on_perm_preset_changed(*_args: Any) -> None:
                idx = int(preset_dd.get_selected())
                if not (0 <= idx < len(presets)):
                    return
                chosen = presets[idx]
                preset_desc_lbl.set_label(preset_description(chosen.preset_id, self._settings.lang))
                if chosen.preset_id != "custom":
                    chk_view.set_active("view" in chosen.cli_permissions)
                    chk_ctrl.set_active("control" in chosen.cli_permissions)
                    chk_clip.set_active("clipboard" in chosen.cli_permissions)

            preset_dd.connect("notify::selected", on_perm_preset_changed)

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"), width_request=90, css_classes=["qm-action","qm-secondary"])
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            save_btn = Gtk.Button(label=self._t("dialog_perms_save"))
            save_btn.set_css_classes(["qm-action", "qm-primary"])

            def on_save(_btn: Any) -> None:
                assert self._builder is not None
                idx = int(preset_dd.get_selected())
                chosen = presets[idx] if 0 <= idx < len(presets) else None
                if chosen is not None and chosen.preset_id != "custom":
                    cmd = self._builder.access_set_preset_cmd(device.device_id, chosen.preset_id)
                else:
                    perms = [
                        p
                        for p, chk in (
                            ("view", chk_view),
                            ("control", chk_ctrl),
                            ("clipboard", chk_clip),
                        )
                        if chk.get_active()
                    ]
                    cmd = self._builder.devices_set_permissions_cmd(
                        device.device_id, perms or ["view"]
                    )
                self._run_cli_async(
                    cmd,
                    lambda _out: (dialog.close(), self._refresh_all()),
                )

            save_btn.connect("clicked", on_save)
            footer.append(cancel_btn)
            footer.append(save_btn)
            box.append(footer)

            dialog.present()

        # ------------------------------------------------------------------
        # Modal Dialog 4: Revoke Confirmation
        # ------------------------------------------------------------------

        def _confirm_revoke_device(self, device: DeviceEntry) -> None:
            if self._builder is None:
                return

            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("confirm_revoke_title"))
            dialog.set_default_size(420, 160)

            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            box.set_css_classes(["qm-root", "qm-dialog"])
            dialog.set_child(box)

            lbl = Gtk.Label(label=self._t("confirm_revoke_body", name=device.name))
            lbl.set_wrap(True)
            lbl.set_wrap_mode(Pango.WrapMode.WORD_CHAR)
            lbl.set_xalign(0.0)
            box.append(lbl)

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"), width_request=90, css_classes=["qm-action","qm-secondary"])
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            revoke_btn = Gtk.Button(label=self._t("btn_revoke"))
            revoke_btn.add_css_class("destructive-action")

            def on_confirm(_btn: Any) -> None:
                assert self._builder is not None
                cmd = self._builder.devices_revoke_cmd(device.device_id)

                def on_revoked(_out: str) -> None:
                    if not self._settings.portable:
                        xdg_apps = (
                            Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local" / "share")
                            / "applications"
                        )
                        cleanup_host_desktop_launchers(xdg_apps, device.device_id)
                    dialog.close()
                    self._refresh_all()

                self._run_cli_async(cmd, on_revoked)

            revoke_btn.connect("clicked", on_confirm)
            footer.append(cancel_btn)
            footer.append(revoke_btn)
            box.append(footer)

            dialog.present()

        # ------------------------------------------------------------------
        # Window / App lifecycle cleanup
        # ------------------------------------------------------------------

        def _on_close_request(self, _window: Any) -> bool:
            if not self._host_switch.get_active():
                self._stop_host_process()
                return False
            prompt = Gtk.MessageDialog(transient_for=self._window, modal=True,
                                       text=self._t("endShare"))
            prompt.add_button(self._t("btn_cancel"), Gtk.ResponseType.CANCEL)
            if not (cli_cfg.config_dir or cli_cfg.portable):
                prompt.add_button(self._t("background"), Gtk.ResponseType.APPLY)
            prompt.add_button(self._t("quitShare"), Gtk.ResponseType.ACCEPT)

            def respond(_dialog: Any, response: int) -> None:
                prompt.destroy()
                if response == Gtk.ResponseType.APPLY:
                    self._window.hide()
                elif response == Gtk.ResponseType.ACCEPT:
                    self._app.quit()

            prompt.connect("response", respond)
            prompt.present()
            return True

        def _shutdown_all_processes(self) -> None:
            with self._host_lock:
                self._host_launch = None
                host_proc = self._host_proc
                self._host_proc = None

            with self._sessions_lock:
                connect_procs = list(self._active_sessions.values())
                self._active_sessions.clear()

            with self._app_sessions_lock:
                app_procs = list(self._active_app_sessions)
                self._active_app_sessions.clear()

            long_lived: list[subprocess.Popen[str]] = []
            if host_proc is not None and host_proc.poll() is None:
                long_lived.append(host_proc)
            for proc in connect_procs:
                if proc.poll() is None:
                    long_lived.append(proc)
            for proc in app_procs:
                if proc.poll() is None:
                    long_lived.append(proc)

            threads: list[threading.Thread] = []
            if self._process_tracker.active_count > 0:
                threads.append(
                    threading.Thread(
                        target=self._process_tracker.terminate_all,
                        kwargs={"grace_seconds": 0.5},
                        name="quickmote-shutdown-cli",
                        daemon=True,
                    )
                )
            for proc in long_lived:
                threads.append(
                    threading.Thread(
                        target=terminate_process_gracefully,
                        args=(proc, signal.SIGINT, 1.8),
                        name="quickmote-shutdown-proc",
                        daemon=True,
                    )
                )

            if len(threads) == 1:
                threads[0].run()
            elif threads:
                for thread in threads:
                    thread.start()
                for thread in threads:
                    thread.join(timeout=3.5)

            self._process_tracker.terminate_all(grace_seconds=0.5)

        def _on_shutdown(self, _app: Any) -> None:
            self._shutdown_all_processes()
            atexit.unregister(self._atexit_cb)

    return QuickmoteDesktopApp()


def main(argv: Optional[Sequence[str]] = None) -> int:
    cli_cfg = parse_app_cli_args(argv)
    if cli_cfg.self_test:
        summary = run_self_test()
        sys.stdout.write(f"{summary}\n")
        sys.stdout.flush()
        return 0
    app = _create_gtk_app(cli_cfg)
    return app if isinstance(app, int) else app.run()


if __name__ == "__main__":
    raise SystemExit(main())
