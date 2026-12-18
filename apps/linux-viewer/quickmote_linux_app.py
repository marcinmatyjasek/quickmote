#!/usr/bin/env python3
"""Native Linux GTK4 desktop application for Quickmote.

Orchestrates the ``quickmote-m2`` Rust binary to manage paired & Tailscale
devices, generate/redeem single-use pairing codes and ``quickmote://pair`` QR
URIs, toggle incoming Wayland host connections, configure permissions and
settings, inspect sanitized diagnostics, and launch remote desktop sessions
in ``quickmote_linux_viewer.py`` without using the CLI.
"""

from __future__ import annotations

import importlib
import json
from pathlib import Path
import signal
import subprocess
import sys
import threading
import time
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
    CliCommandBuilder,
    DeviceEntry,
    DiagnosticsSnapshot,
    HostEvent,
    PairAcceptResult,
    PairChallengeView,
    PairRemoteResult,
    StatusSnapshot,
    VALID_QUALITY_PROFILES,
    VALID_RESOLUTION_SCALES,
    default_host_name,
    detect_local_tailscale_ipv4,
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
    resolve_viewer_script,
    run_self_test,
    save_settings,
    split_and_filter_devices,
)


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


def _run_gtk_app(cli_cfg: AppCliConfig) -> int:
    loaded = load_gtk_or_report()
    if isinstance(loaded, int):
        return loaded
    Gtk, Gdk, GLib, Gio = loaded

    settings = load_settings(config_dir=cli_cfg.config_dir, portable=cli_cfg.portable)
    if cli_cfg.portable:
        settings.portable = True
    if cli_cfg.lang in ("en", "pl") and ("--lang" in sys.argv):
        settings.lang = cli_cfg.lang

    binary_path = resolve_quickmote_binary()
    viewer_script = resolve_viewer_script()

    class QuickmoteDesktopApp:
        """Native GTK4 main window and background subprocess orchestrator."""

        def __init__(self) -> None:
            self._app = Gtk.Application(
                application_id="dev.quickmote.DesktopApp",
                flags=Gio.ApplicationFlags.NON_UNIQUE,
            )
            self._app.connect("activate", self._on_activate)
            self._app.connect("shutdown", self._on_shutdown)

            self._settings: AppSettings = settings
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
            self._status: Optional[StatusSnapshot] = None
            self._diagnostics: Optional[DiagnosticsSnapshot] = None
            self._search_query: str = ""

            # Active subprocess state
            self._host_lock = threading.Lock()
            self._host_proc: Optional[subprocess.Popen[str]] = None
            self._host_state_key: str = "host_status_off"
            self._host_state_kwargs: dict[str, Any] = {}
            self._host_badge_css: str = "badge-muted"
            self._updating_host_switch: bool = False

            self._sessions_lock = threading.Lock()
            self._active_sessions: dict[str, subprocess.Popen[str]] = {}

            # Top-level UI references
            self._window: Any = None
            self._host_switch: Any = None
            self._host_switch_label: Any = None
            self._host_badge_label: Any = None
            self._pair_btn: Any = None
            self._lang_btn: Any = None
            self._refresh_btn: Any = None
            self._stack: Any = None
            self._banner_box: Any = None
            self._banner_label: Any = None
            self._banner_dismiss_btn: Any = None
            self._status_bar_label: Any = None
            self._identity_bar_label: Any = None

            # Devices page references
            self._search_entry: Any = None
            self._add_device_btn: Any = None
            self._favorites_heading: Any = None
            self._favorites_list: Any = None
            self._others_heading: Any = None
            self._others_list: Any = None

            # Diagnostics page references
            self._diag_heading: Any = None
            self._diag_box: Any = None

            # Settings page references
            self._settings_heading: Any = None
            self._settings_container: Any = None
            self._settings_feedback_label: Any = None

        def run(self) -> int:
            try:
                return int(self._app.run([]))
            finally:
                self._stop_host_process()

        # ------------------------------------------------------------------
        # Styling & localization helpers
        # ------------------------------------------------------------------

        def _t(self, key: str, **kwargs: Any) -> str:
            return self._loc.t(key, **kwargs)

        def _install_css(self) -> None:
            css = """
            .qm-title {
                font-weight: 700;
                font-size: 15px;
            }
            .qm-section-title {
                font-weight: 700;
                font-size: 13px;
                opacity: 0.8;
                margin-top: 8px;
                margin-bottom: 4px;
            }
            .qm-card {
                border-radius: 10px;
                padding: 10px 14px;
                background-color: alpha(currentColor, 0.04);
                border: 1px solid alpha(currentColor, 0.12);
            }
            .qm-badge {
                border-radius: 999px;
                padding: 2px 9px;
                font-size: 11px;
                font-weight: 600;
            }
            .badge-muted {
                background-color: alpha(currentColor, 0.10);
            }
            .badge-ok {
                background-color: rgba(46, 160, 67, 0.22);
                color: #2ea043;
            }
            .badge-info {
                background-color: rgba(56, 139, 253, 0.22);
                color: #388bfd;
            }
            .badge-warn {
                background-color: rgba(210, 153, 34, 0.22);
                color: #d29922;
            }
            .badge-err {
                background-color: rgba(248, 81, 73, 0.22);
                color: #f85149;
            }
            .qm-dot-online {
                color: #2ea043;
                font-size: 14px;
            }
            .qm-dot-offline {
                opacity: 0.35;
                font-size: 14px;
            }
            .qm-mono {
                font-family: monospace;
            }
            .qm-code-large {
                font-family: monospace;
                font-size: 26px;
                font-weight: 700;
                letter-spacing: 3px;
                padding: 8px 14px;
                border-radius: 8px;
                background-color: alpha(currentColor, 0.07);
            }
            .qm-status-bar {
                padding: 6px 14px;
                border-top: 1px solid alpha(currentColor, 0.12);
                font-size: 12px;
                opacity: 0.85;
            }
            .qm-dim {
                opacity: 0.72;
                font-size: 12px;
            }
            .qm-banner {
                padding: 10px 14px;
                border-bottom: 1px solid alpha(currentColor, 0.14);
                font-size: 13px;
            }
            .qm-banner-info {
                background-color: rgba(46, 160, 67, 0.15);
                color: #2ea043;
            }
            .qm-banner-error {
                background-color: rgba(248, 81, 73, 0.16);
                color: #f85149;
            }
            """
            provider = Gtk.CssProvider()
            if hasattr(provider, "load_from_string"):
                provider.load_from_string(css)
            else:
                provider.load_from_data(css.encode("utf-8"))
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
            if self._status_bar_label is not None:
                self._status_bar_label.set_label(message)

        def _show_banner(self, message: str, is_error: bool = False) -> None:
            if self._banner_box is None or self._banner_label is None:
                self._set_status_bar(message)
                return
            self._banner_box.remove_css_class("qm-banner-error")
            self._banner_box.remove_css_class("qm-banner-info")
            self._banner_box.add_css_class(
                "qm-banner-error" if is_error else "qm-banner-info"
            )
            self._banner_label.set_label(message)
            self._banner_box.set_visible(True)
            first_line = message.splitlines()[0] if message else ""
            if first_line:
                self._set_status_bar(first_line)

        def _clear_banner(self) -> None:
            if self._banner_box is not None:
                self._banner_box.set_visible(False)
            if self._banner_label is not None:
                self._banner_label.set_label("")

        def _set_host_badge(self, key: str, css_class: str, **kwargs: Any) -> None:
            self._host_state_key = key
            self._host_state_kwargs = dict(kwargs)
            self._host_badge_css = css_class
            if self._host_badge_label is None:
                return
            for cls in ("badge-muted", "badge-ok", "badge-info", "badge-warn", "badge-err"):
                self._host_badge_label.remove_css_class(cls)
            self._host_badge_label.add_css_class(css_class)
            self._host_badge_label.set_label(self._t(key, **kwargs))

        # ------------------------------------------------------------------
        # Main window construction
        # ------------------------------------------------------------------

        def _on_activate(self, _app: Any) -> None:
            self._install_css()

            window = Gtk.ApplicationWindow(application=self._app)
            window.set_title(self._t("app_title"))
            window.set_default_size(980, 680)
            window.connect("close-request", self._on_close_request)
            self._window = window

            # Header bar
            header = Gtk.HeaderBar()
            window.set_titlebar(header)

            start_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            title_lbl = Gtk.Label(label=self._t("app_title"))
            title_lbl.add_css_class("qm-title")
            start_box.append(title_lbl)

            sep = Gtk.Separator(orientation=Gtk.Orientation.VERTICAL)
            start_box.append(sep)

            host_lbl = Gtk.Label(label=self._t("header_incoming_host"))
            start_box.append(host_lbl)
            self._host_switch_label = host_lbl

            host_switch = Gtk.Switch()
            host_switch.set_valign(Gtk.Align.CENTER)
            host_switch.connect("state-set", self._on_host_switch_toggled)
            start_box.append(host_switch)
            self._host_switch = host_switch

            host_badge = Gtk.Label(label=self._t("host_status_off"))
            host_badge.add_css_class("qm-badge")
            host_badge.add_css_class("badge-muted")
            host_badge.set_valign(Gtk.Align.CENTER)
            start_box.append(host_badge)
            self._host_badge_label = host_badge

            header.pack_start(start_box)

            # View stack + header stack switcher
            stack = Gtk.Stack()
            stack.set_transition_type(Gtk.StackTransitionType.CROSSFADE)
            stack.set_vexpand(True)
            stack.set_hexpand(True)
            self._stack = stack

            switcher = Gtk.StackSwitcher()
            switcher.set_stack(stack)
            header.set_title_widget(switcher)

            # End controls: Pair, EN/PL toggle, Refresh
            refresh_btn = Gtk.Button(label=self._t("btn_refresh"))
            refresh_btn.connect("clicked", lambda _b: self._refresh_all())
            header.pack_end(refresh_btn)
            self._refresh_btn = refresh_btn

            lang_btn = Gtk.Button(label="PL" if self._loc.lang == "en" else "EN")
            lang_btn.connect("clicked", lambda _b: self._toggle_language())
            header.pack_end(lang_btn)
            self._lang_btn = lang_btn

            pair_btn = Gtk.Button(label=self._t("btn_pair"))
            pair_btn.connect("clicked", lambda _b: self._open_pairing_dialog())
            header.pack_end(pair_btn)
            self._pair_btn = pair_btn

            # Root layout: notification banner + stack + bottom status bar
            root_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=0)
            window.set_child(root_box)

            banner_box = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=10)
            banner_box.add_css_class("qm-banner")
            banner_box.set_visible(False)

            banner_lbl = Gtk.Label(label="")
            banner_lbl.set_xalign(0.0)
            banner_lbl.set_hexpand(True)
            banner_lbl.set_wrap(True)
            banner_lbl.set_selectable(True)
            banner_box.append(banner_lbl)
            self._banner_label = banner_lbl

            banner_dismiss_btn = Gtk.Button(label=self._t("banner_dismiss"))
            banner_dismiss_btn.set_valign(Gtk.Align.START)
            banner_dismiss_btn.connect("clicked", lambda _b: self._clear_banner())
            banner_box.append(banner_dismiss_btn)
            self._banner_dismiss_btn = banner_dismiss_btn

            root_box.append(banner_box)
            self._banner_box = banner_box

            devices_page = self._build_devices_page()
            diagnostics_page = self._build_diagnostics_page()
            settings_page = self._build_settings_page()

            stack.add_titled(devices_page, "devices", self._t("tab_devices"))
            stack.add_titled(diagnostics_page, "diagnostics", self._t("tab_diagnostics"))
            stack.add_titled(settings_page, "settings", self._t("tab_settings"))
            root_box.append(stack)

            # Status bar
            status_bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
            status_bar.add_css_class("qm-status-bar")
            status_lbl = Gtk.Label(label=self._t("status_bar_ready"))
            status_lbl.set_xalign(0.0)
            status_lbl.set_hexpand(True)
            status_lbl.set_ellipsize(3)  # PANGO_ELLIPSIZE_END
            status_bar.append(status_lbl)
            self._status_bar_label = status_lbl

            ident_lbl = Gtk.Label(label="")
            ident_lbl.set_xalign(1.0)
            ident_lbl.add_css_class("qm-mono")
            status_bar.append(ident_lbl)
            self._identity_bar_label = ident_lbl
            root_box.append(status_bar)

            window.present()

            if self._builder is None:
                self._set_status_bar(self._t("status_bar_binary_missing"))
            else:
                self._refresh_all()

        def _build_devices_page(self) -> Any:
            page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            page.set_margin_top(14)
            page.set_margin_bottom(14)
            page.set_margin_start(16)
            page.set_margin_end(16)

            top_bar = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=10)
            search = Gtk.SearchEntry()
            search.set_hexpand(True)
            search.set_placeholder_text(self._t("search_placeholder"))
            search.connect("search-changed", self._on_search_changed)
            top_bar.append(search)
            self._search_entry = search

            add_btn = Gtk.Button(label=self._t("btn_add_pair_device"))
            add_btn.add_css_class("suggested-action")
            add_btn.connect("clicked", lambda _b: self._open_add_device_dialog())
            top_bar.append(add_btn)
            self._add_device_btn = add_btn
            page.append(top_bar)

            scrolled = Gtk.ScrolledWindow()
            scrolled.set_vexpand(True)
            scrolled.set_hexpand(True)
            scrolled.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)

            content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            content.set_margin_bottom(12)

            fav_heading = Gtk.Label(label=self._t("section_favorites"))
            fav_heading.set_xalign(0.0)
            fav_heading.add_css_class("qm-section-title")
            content.append(fav_heading)
            self._favorites_heading = fav_heading

            fav_list = Gtk.ListBox()
            fav_list.set_selection_mode(Gtk.SelectionMode.NONE)
            fav_list.add_css_class("boxed-list")
            content.append(fav_list)
            self._favorites_list = fav_list

            others_heading = Gtk.Label(label=self._t("section_other_devices"))
            others_heading.set_xalign(0.0)
            others_heading.add_css_class("qm-section-title")
            content.append(others_heading)
            self._others_heading = others_heading

            others_list = Gtk.ListBox()
            others_list.set_selection_mode(Gtk.SelectionMode.NONE)
            others_list.add_css_class("boxed-list")
            content.append(others_list)
            self._others_list = others_list

            scrolled.set_child(content)
            page.append(scrolled)

            self._render_device_lists()
            return page

        def _build_diagnostics_page(self) -> Any:
            scrolled = Gtk.ScrolledWindow()
            scrolled.set_vexpand(True)
            scrolled.set_hexpand(True)

            page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            page.set_margin_top(16)
            page.set_margin_bottom(16)
            page.set_margin_start(18)
            page.set_margin_end(18)

            heading = Gtk.Label(label=self._t("diag_title"))
            heading.set_xalign(0.0)
            heading.add_css_class("qm-title")
            page.append(heading)
            self._diag_heading = heading

            diag_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
            diag_box.add_css_class("qm-card")
            page.append(diag_box)
            self._diag_box = diag_box

            scrolled.set_child(page)
            self._render_diagnostics_view()
            return scrolled

        def _build_settings_page(self) -> Any:
            scrolled = Gtk.ScrolledWindow()
            scrolled.set_vexpand(True)
            scrolled.set_hexpand(True)

            page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            page.set_margin_top(16)
            page.set_margin_bottom(16)
            page.set_margin_start(18)
            page.set_margin_end(18)

            heading = Gtk.Label(label=self._t("settings_title"))
            heading.set_xalign(0.0)
            heading.add_css_class("qm-title")
            page.append(heading)
            self._settings_heading = heading

            container = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            container.add_css_class("qm-card")
            page.append(container)
            self._settings_container = container

            feedback = Gtk.Label(label="")
            feedback.set_xalign(0.0)
            feedback.add_css_class("qm-dim")
            page.append(feedback)
            self._settings_feedback_label = feedback

            scrolled.set_child(page)
            self._render_settings_view()
            return scrolled

        # ------------------------------------------------------------------
        # Dynamic re-localization
        # ------------------------------------------------------------------

        def _toggle_language(self) -> None:
            new_lang = "pl" if self._loc.lang == "en" else "en"
            self._apply_language(new_lang, persist=True)

        def _apply_language(self, lang: str, persist: bool = False) -> None:
            self._settings.lang = "pl" if lang == "pl" else "en"
            self._loc = AppLocalization.for_language(self._settings.lang)
            if persist:
                try:
                    save_settings(self._settings, config_dir=cli_cfg.config_dir)
                except OSError:
                    pass

            if self._window is not None:
                self._window.set_title(self._t("app_title"))
            if self._host_switch_label is not None:
                self._host_switch_label.set_label(self._t("header_incoming_host"))
            if self._host_badge_label is not None:
                self._host_badge_label.set_label(
                    self._t(self._host_state_key, **self._host_state_kwargs)
                )
            if self._pair_btn is not None:
                self._pair_btn.set_label(self._t("btn_pair"))
            if self._refresh_btn is not None:
                self._refresh_btn.set_label(self._t("btn_refresh"))
            if self._lang_btn is not None:
                self._lang_btn.set_label("PL" if self._loc.lang == "en" else "EN")
            if self._stack is not None:
                for name, key in (
                    ("devices", "tab_devices"),
                    ("diagnostics", "tab_diagnostics"),
                    ("settings", "tab_settings"),
                ):
                    child = self._stack.get_child_by_name(name)
                    if child is not None:
                        page = self._stack.get_page(child)
                        if page is not None:
                            page.set_title(self._t(key))
            if self._search_entry is not None:
                self._search_entry.set_placeholder_text(self._t("search_placeholder"))
            if self._add_device_btn is not None:
                self._add_device_btn.set_label(self._t("btn_add_pair_device"))
            if self._favorites_heading is not None:
                self._favorites_heading.set_label(self._t("section_favorites"))
            if self._others_heading is not None:
                self._others_heading.set_label(self._t("section_other_devices"))
            if self._diag_heading is not None:
                self._diag_heading.set_label(self._t("diag_title"))
            if self._settings_heading is not None:
                self._settings_heading.set_label(self._t("settings_title"))
            if self._banner_dismiss_btn is not None:
                self._banner_dismiss_btn.set_label(self._t("banner_dismiss"))

            self._render_device_lists()
            self._render_diagnostics_view()
            self._render_settings_view()
            self._render_identity_bar()

        # ------------------------------------------------------------------
        # Background CLI runner & refresh
        # ------------------------------------------------------------------

        def _run_cli_async(
            self,
            cmd: list[str],
            on_success: Callable[[str], None],
            on_error: Optional[Callable[[str], None]] = None,
            timeout: float = 15.0,
        ) -> None:
            def worker() -> None:
                try:
                    proc = subprocess.run(
                        cmd,
                        capture_output=True,
                        text=True,
                        timeout=timeout,
                        check=False,
                    )
                except (OSError, subprocess.SubprocessError) as exc:
                    err_text = str(exc)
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
            self._set_status_bar(self._t("status_bar_refreshing"))

            def on_devices(out: str) -> None:
                self._devices = parse_devices_json(out)
                self._render_device_lists()
                self._set_status_bar(self._t("status_bar_ready"))

            def on_status(out: str) -> None:
                self._status = parse_status_json(out)
                self._render_identity_bar()
                self._render_diagnostics_view()

            def on_diag(out: str) -> None:
                self._diagnostics = parse_diagnostics_json(out)
                self._render_diagnostics_view()

            self._run_cli_async(self._builder.devices_list_cmd(), on_devices)
            self._run_cli_async(
                self._builder.status_cmd(portable=self._settings.portable), on_status
            )
            self._run_cli_async(self._builder.diagnostics_cmd(), on_diag)

        def _render_identity_bar(self) -> None:
            if self._identity_bar_label is None:
                return
            if self._status is None:
                self._identity_bar_label.set_label("")
                return
            dev_id = self._status.device_id or self._t("identity_uninitialized")
            text = self._t(
                "status_bar_identity",
                device_id=dev_id,
                storage=self._status.storage_mode,
                tailscale=self._status.tailscale.status,
            )
            self._identity_bar_label.set_label(text)

        # ------------------------------------------------------------------
        # Devices list rendering & actions
        # ------------------------------------------------------------------

        def _on_search_changed(self, entry: Any) -> None:
            self._search_query = entry.get_text() or ""
            self._render_device_lists()

        def _is_device_session_active(self, device_id: str) -> bool:
            with self._sessions_lock:
                proc = self._active_sessions.get(device_id)
                if proc is None:
                    return False
                if proc.poll() is not None:
                    del self._active_sessions[device_id]
                    return False
                return True

        def _render_device_lists(self) -> None:
            if self._favorites_list is None or self._others_list is None:
                return
            _clear_box(self._favorites_list)
            _clear_box(self._others_list)

            favorites, others = split_and_filter_devices(self._devices, self._search_query)

            if not favorites:
                empty = Gtk.Label(label=self._t("empty_favorites"))
                empty.set_xalign(0.0)
                empty.set_margin_top(10)
                empty.set_margin_bottom(10)
                empty.set_margin_start(12)
                empty.set_margin_end(12)
                empty.add_css_class("qm-dim")
                self._favorites_list.append(empty)
            else:
                for dev in favorites:
                    self._favorites_list.append(self._make_device_row(dev))

            if not others:
                empty = Gtk.Label(label=self._t("empty_other_devices"))
                empty.set_xalign(0.0)
                empty.set_margin_top(10)
                empty.set_margin_bottom(10)
                empty.set_margin_start(12)
                empty.set_margin_end(12)
                empty.add_css_class("qm-dim")
                self._others_list.append(empty)
            else:
                for dev in others:
                    self._others_list.append(self._make_device_row(dev))

        def _connection_type_badge(self, conn_type: str) -> tuple[str, str]:
            norm = conn_type.strip().lower()
            if norm == "direct":
                return (self._t("badge_direct"), "badge-ok")
            if norm == "relayed":
                return (self._t("badge_relayed"), "badge-warn")
            if norm == "manual":
                return (self._t("badge_manual"), "badge-info")
            return (conn_type or self._t("status_offline"), "badge-muted")

        def _make_device_row(self, device: DeviceEntry) -> Any:
            row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=12)
            row.set_margin_top(10)
            row.set_margin_bottom(10)
            row.set_margin_start(12)
            row.set_margin_end(12)

            # Online indicator dot
            dot = Gtk.Label(label="●")
            dot.add_css_class("qm-dot-online" if device.online else "qm-dot-offline")
            dot.set_tooltip_text(
                self._t("status_online") if device.online else self._t("status_offline")
            )
            row.append(dot)

            # Left info stack
            info_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
            info_box.set_hexpand(True)

            top_line = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            name_lbl = Gtk.Label(label=device.name)
            name_lbl.set_xalign(0.0)
            name_lbl.add_css_class("qm-title")
            top_line.append(name_lbl)

            conn_text, conn_css = self._connection_type_badge(device.connection_type)
            conn_badge = Gtk.Label(label=conn_text)
            conn_badge.add_css_class("qm-badge")
            conn_badge.add_css_class(conn_css)
            top_line.append(conn_badge)

            pair_badge = Gtk.Label(
                label=self._t("badge_paired") if device.paired else self._t("badge_unpaired")
            )
            pair_badge.add_css_class("qm-badge")
            pair_badge.add_css_class("badge-info" if device.paired else "badge-muted")
            top_line.append(pair_badge)
            info_box.append(top_line)

            addr_text = device.address or "—"
            perms_text = device.permissions or self._t("label_no_permissions")
            sub_lbl = Gtk.Label(
                label=f"{addr_text}  •  ID: {device.device_id}  •  {self._t('label_permissions')}: {perms_text}"
            )
            sub_lbl.set_xalign(0.0)
            sub_lbl.add_css_class("qm-dim")
            sub_lbl.add_css_class("qm-mono")
            sub_lbl.set_ellipsize(3)
            info_box.append(sub_lbl)
            row.append(info_box)

            # Right action buttons
            actions = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=6)
            actions.set_valign(Gtk.Align.CENTER)

            # Favorite toggle
            fav_btn = Gtk.Button(label="★" if device.favorite else "☆")
            fav_btn.set_tooltip_text(
                self._t("btn_favorite_remove") if device.favorite else self._t("btn_favorite_add")
            )
            fav_btn.set_sensitive(device.paired and self._builder is not None)
            fav_btn.connect(
                "clicked",
                lambda _b, d=device: self._toggle_favorite(d),
            )
            actions.append(fav_btn)

            # Connect / Disconnect / Pair
            is_active = self._is_device_session_active(device.device_id)
            if is_active:
                conn_btn = Gtk.Button(label=self._t("btn_disconnect"))
                conn_btn.add_css_class("destructive-action")
                conn_btn.connect("clicked", lambda _b, d=device: self._disconnect_device(d))
            elif not device.paired:
                conn_btn = Gtk.Button(label=self._t("btn_pair_device"))
                conn_btn.add_css_class("suggested-action")
                conn_btn.set_sensitive(self._builder is not None)
                conn_btn.connect(
                    "clicked", lambda _b, d=device: self._open_pair_remote_dialog(d)
                )
            else:
                conn_btn = Gtk.Button(label=self._t("btn_connect"))
                conn_btn.add_css_class("suggested-action")
                conn_btn.set_sensitive(device.can_connect and self._builder is not None)
                conn_btn.connect("clicked", lambda _b, d=device: self._connect_device(d))
            actions.append(conn_btn)

            # Permissions
            perms_btn = Gtk.Button(label=self._t("btn_permissions"))
            perms_btn.set_sensitive(device.paired and self._builder is not None)
            perms_btn.connect("clicked", lambda _b, d=device: self._open_permissions_dialog(d))
            actions.append(perms_btn)

            # Revoke
            revoke_btn = Gtk.Button(label=self._t("btn_revoke"))
            revoke_btn.set_sensitive(device.paired and self._builder is not None)
            revoke_btn.connect("clicked", lambda _b, d=device: self._confirm_revoke_device(d))
            actions.append(revoke_btn)

            # Disabled Wake button ("Planned for 0.3")
            wake_btn = Gtk.Button(label=self._t("btn_wake"))
            wake_btn.set_sensitive(False)
            wake_btn.set_tooltip_text(self._t("wake_planned_tooltip"))
            actions.append(wake_btn)

            row.append(actions)
            return row

        def _toggle_favorite(self, device: DeviceEntry) -> None:
            if self._builder is None:
                return
            cmd = self._builder.devices_set_favorite_cmd(device.device_id, not device.favorite)
            self._run_cli_async(cmd, lambda _out: self._refresh_all())

        def _connect_device(self, device: DeviceEntry) -> None:
            if self._builder is None:
                return
            target = device.device_id if device.paired else (device.address or device.name)
            cmd = self._builder.connect_cmd(
                target=target,
                lang=self._settings.lang,
                input_mode=self._settings.input_mode,
                reconnect_window_secs=self._settings.reconnect_window_secs,
                portable=self._settings.portable,
                allow_loopback=self._settings.allow_loopback,
            )
            self._set_status_bar(self._t("status_bar_connecting", name=device.name))

            def worker() -> None:
                try:
                    proc = subprocess.Popen(
                        cmd,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    )
                except OSError as exc:
                    GLib.idle_add(self._set_status_bar, str(exc))
                    return

                with self._sessions_lock:
                    self._active_sessions[device.device_id] = proc
                GLib.idle_add(self._on_session_started, device.name)

                _out, err = proc.communicate()
                with self._sessions_lock:
                    if self._active_sessions.get(device.device_id) is proc:
                        del self._active_sessions[device.device_id]

                err_line = (err or "").strip().splitlines()[-1] if (err or "").strip() else ""
                GLib.idle_add(
                    self._on_session_ended,
                    device.name,
                    proc.returncode,
                    err_line,
                )

            threading.Thread(target=worker, name=f"qm-connect-{device.device_id}", daemon=True).start()

        def _on_session_started(self, name: str) -> bool:
            self._set_status_bar(self._t("status_bar_connected", name=name))
            self._render_device_lists()
            return False

        def _on_session_ended(self, name: str, returncode: int, err_line: str) -> bool:
            if returncode != 0 and err_line:
                self._set_status_bar(f"{name}: {err_line}")
            else:
                self._set_status_bar(self._t("status_bar_disconnected", name=name))
            self._render_device_lists()
            return False

        def _disconnect_device(self, device: DeviceEntry) -> None:
            with self._sessions_lock:
                proc = self._active_sessions.get(device.device_id)
            if proc is not None and proc.poll() is None:
                try:
                    proc.send_signal(signal.SIGINT)
                except OSError:
                    pass
            if self._builder is not None:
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

        def _start_host_process(self) -> None:
            if self._builder is None:
                self._set_host_switch_programmatic(False)
                self._show_banner(self._t("status_bar_binary_missing"), is_error=True)
                return

            self._clear_banner()
            self._set_host_badge("host_status_starting", "badge-warn")

            def worker() -> None:
                bind_addr = self._resolve_host_bind_address()
                if bind_addr is None:
                    GLib.idle_add(self._on_host_start_failed, self._t("err_no_tailscale_ip"))
                    return

                assert self._builder is not None
                cmd = self._builder.host_cmd(
                    bind_addr=bind_addr,
                    cursor_mode=self._settings.cursor_mode,
                    fps=self._settings.host_fps,
                    allow_loopback=self._settings.allow_loopback,
                    bitrate_kbps=self._settings.max_bitrate_kbps,
                    quality_profile=self._settings.quality_profile,
                    resolution_scale=self._settings.resolution_scale,
                )
                try:
                    proc = subprocess.Popen(
                        cmd,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.PIPE,
                        text=True,
                        bufsize=1,
                    )
                except OSError as exc:
                    GLib.idle_add(self._on_host_start_failed, str(exc))
                    return

                with self._host_lock:
                    self._host_proc = proc

                err_lines: list[str] = []
                assert proc.stderr is not None
                for raw_line in proc.stderr:
                    event = parse_host_event_line(raw_line)
                    if event is not None:
                        GLib.idle_add(self._on_host_event, event)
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
                    GLib.idle_add(self._on_host_exited, rc, full_err)

            threading.Thread(target=worker, name="quickmote-host-serve", daemon=True).start()

        def _on_host_start_failed(self, reason: str) -> bool:
            self._set_host_switch_programmatic(False)
            self._set_host_badge("host_status_error", "badge-err")
            self._show_banner(reason, is_error=True)
            return False

        def _on_host_event(self, event: HostEvent) -> bool:
            if event.kind == "ready":
                port = event.port if event.port is not None else self._settings.host_port
                self._set_host_badge("host_status_ready", "badge-ok", port=port)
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
                msg = (
                    self._t("host_event_paired", peer=event.detail)
                    if event.detail
                    else self._t("host_event_paired_generic")
                )
                self._show_banner(msg, is_error=False)
                self._refresh_all()
            return False

        def _on_host_exited(self, returncode: int, err_message: str) -> bool:
            self._set_host_switch_programmatic(False)
            if returncode not in (0, -signal.SIGINT, 130):
                self._set_host_badge("host_status_error", "badge-err")
                msg = err_message or f"Host exited with status {returncode}"
                self._show_banner(msg, is_error=True)
            else:
                self._set_host_badge("host_status_off", "badge-muted")
            return False

        def _stop_host_process_async(self) -> None:
            def worker() -> None:
                self._stop_host_process()
                GLib.idle_add(self._set_host_badge, "host_status_off", "badge-muted")

            threading.Thread(target=worker, daemon=True).start()

        def _stop_host_process(self) -> None:
            with self._host_lock:
                proc = self._host_proc
                self._host_proc = None
            if proc is None or proc.poll() is not None:
                return
            try:
                proc.send_signal(signal.SIGINT)
                proc.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                try:
                    proc.terminate()
                    proc.wait(timeout=1.5)
                except (OSError, subprocess.TimeoutExpired):
                    try:
                        proc.kill()
                    except OSError:
                        pass
            except OSError:
                pass

        # ------------------------------------------------------------------
        # Diagnostics view rendering
        # ------------------------------------------------------------------

        def _render_diagnostics_view(self) -> None:
            if self._diag_box is None:
                return
            _clear_box(self._diag_box)

            if self._diagnostics is None:
                lbl = Gtk.Label(label=self._t("diag_loading"))
                lbl.set_xalign(0.0)
                lbl.add_css_class("qm-dim")
                self._diag_box.append(lbl)
                return

            diag = self._diagnostics
            ts = diag.tailscale
            rows = [
                (self._t("diag_platform"), diag.platform),
                (
                    self._t("diag_encoders"),
                    ", ".join(diag.encoder_capabilities) if diag.encoder_capabilities else "—",
                ),
                (
                    self._t("diag_decoders"),
                    ", ".join(diag.decoder_capabilities) if diag.decoder_capabilities else "—",
                ),
                (
                    self._t("diag_tailscale"),
                    self._t(
                        "diag_tailscale_summary",
                        status=ts.status,
                        peers=ts.peer_count,
                        online=ts.online_peers,
                        direct=ts.direct_peers,
                        relayed=ts.relayed_peers,
                    ),
                ),
                (
                    self._t("diag_rss_mb"),
                    f"{diag.process_rss_mb:.2f} MB"
                    if diag.process_rss_mb is not None
                    else self._t("diag_unmeasured"),
                ),
                (self._t("diag_binary_mb"), f"{diag.binary_size_mb:.2f} MB"),
                (self._t("diag_paired_count"), str(diag.paired_devices_active)),
            ]
            if self._status is not None and self._status.fingerprint:
                rows.append(("SHA-256", self._status.fingerprint))

            grid = Gtk.Grid()
            grid.set_column_spacing(20)
            grid.set_row_spacing(10)
            for idx, (label_text, value_text) in enumerate(rows):
                k = Gtk.Label(label=label_text)
                k.set_xalign(0.0)
                k.add_css_class("qm-dim")
                v = Gtk.Label(label=value_text)
                v.set_xalign(0.0)
                v.set_selectable(True)
                v.set_wrap(True)
                v.add_css_class("qm-mono")
                grid.attach(k, 0, idx, 1, 1)
                grid.attach(v, 1, idx, 1, 1)
            self._diag_box.append(grid)

        # ------------------------------------------------------------------
        # Settings view rendering & saving
        # ------------------------------------------------------------------

        def _render_settings_view(self) -> None:
            if self._settings_container is None:
                return
            _clear_box(self._settings_container)

            grid = Gtk.Grid()
            grid.set_column_spacing(20)
            grid.set_row_spacing(12)

            # Language
            lang_lbl = Gtk.Label(label=self._t("settings_language"))
            lang_lbl.set_xalign(0.0)
            lang_dd = Gtk.DropDown.new_from_strings(["English (en)", "Polski (pl)"])
            lang_dd.set_selected(1 if self._settings.lang == "pl" else 0)
            grid.attach(lang_lbl, 0, 0, 1, 1)
            grid.attach(lang_dd, 1, 0, 1, 1)

            # Host port
            port_lbl = Gtk.Label(label=self._t("settings_host_port"))
            port_lbl.set_xalign(0.0)
            port_adj = Gtk.Adjustment(
                value=float(self._settings.host_port),
                lower=1024.0,
                upper=65535.0,
                step_increment=1.0,
                page_increment=10.0,
                page_size=0.0,
            )
            port_spin = Gtk.SpinButton(adjustment=port_adj, climb_rate=1.0, digits=0)
            grid.attach(port_lbl, 0, 1, 1, 1)
            grid.attach(port_spin, 1, 1, 1, 1)

            # Cursor mode
            cursor_lbl = Gtk.Label(label=self._t("settings_cursor_mode"))
            cursor_lbl.set_xalign(0.0)
            cursor_dd = Gtk.DropDown.new_from_strings(
                [self._t("settings_cursor_local"), self._t("settings_cursor_embedded")]
            )
            cursor_dd.set_selected(1 if self._settings.cursor_mode == "embedded" else 0)
            grid.attach(cursor_lbl, 0, 2, 1, 1)
            grid.attach(cursor_dd, 1, 2, 1, 1)

            # Input mode
            input_lbl = Gtk.Label(label=self._t("settings_input_mode"))
            input_lbl.set_xalign(0.0)
            input_dd = Gtk.DropDown.new_from_strings(
                [self._t("settings_input_auto"), self._t("settings_input_physical")]
            )
            input_dd.set_selected(1 if self._settings.input_mode == "physical" else 0)
            grid.attach(input_lbl, 0, 3, 1, 1)
            grid.attach(input_dd, 1, 3, 1, 1)

            # Quality profile
            quality_lbl = Gtk.Label(label=self._t("settings_quality_profile"))
            quality_lbl.set_xalign(0.0)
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
            grid.attach(quality_lbl, 0, 4, 1, 1)
            grid.attach(quality_dd, 1, 4, 1, 1)

            # Resolution scale
            scale_lbl = Gtk.Label(label=self._t("settings_resolution_scale"))
            scale_lbl.set_xalign(0.0)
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
            grid.attach(scale_lbl, 0, 5, 1, 1)
            grid.attach(scale_dd, 1, 5, 1, 1)

            # Max bitrate (kbps, 0 = Auto)
            bitrate_lbl = Gtk.Label(label=self._t("settings_max_bitrate"))
            bitrate_lbl.set_xalign(0.0)
            bitrate_adj = Gtk.Adjustment(
                value=float(self._settings.max_bitrate_kbps or 0),
                lower=0.0,
                upper=500000.0,
                step_increment=1000.0,
                page_increment=5000.0,
                page_size=0.0,
            )
            bitrate_spin = Gtk.SpinButton(adjustment=bitrate_adj, climb_rate=1.0, digits=0)
            grid.attach(bitrate_lbl, 0, 6, 1, 1)
            grid.attach(bitrate_spin, 1, 6, 1, 1)

            # Portable mode
            portable_lbl = Gtk.Label(label=self._t("settings_portable_mode"))
            portable_lbl.set_xalign(0.0)
            portable_sw = Gtk.Switch()
            portable_sw.set_active(self._settings.portable)
            portable_sw.set_halign(Gtk.Align.START)
            grid.attach(portable_lbl, 0, 7, 1, 1)
            grid.attach(portable_sw, 1, 7, 1, 1)

            # Loopback toggle
            loop_lbl = Gtk.Label(label=self._t("settings_allow_loopback"))
            loop_lbl.set_xalign(0.0)
            loop_sw = Gtk.Switch()
            loop_sw.set_active(self._settings.allow_loopback)
            loop_sw.set_halign(Gtk.Align.START)
            grid.attach(loop_lbl, 0, 8, 1, 1)
            grid.attach(loop_sw, 1, 8, 1, 1)

            self._settings_container.append(grid)

            btn_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=10)
            btn_row.set_margin_top(6)
            save_btn = Gtk.Button(label=self._t("btn_save_settings"))
            save_btn.add_css_class("suggested-action")

            def on_save(_btn: Any) -> None:
                chosen_lang = "pl" if lang_dd.get_selected() == 1 else "en"
                self._settings.host_port = int(port_spin.get_value_as_int())
                self._settings.cursor_mode = (
                    "embedded" if cursor_dd.get_selected() == 1 else "local"
                )
                self._settings.input_mode = (
                    "physical" if input_dd.get_selected() == 1 else "auto-translate"
                )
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
                self._settings.portable = bool(portable_sw.get_active())
                self._settings.allow_loopback = bool(loop_sw.get_active())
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
                self._set_status_bar(msg)

            save_btn.connect("clicked", on_save)
            btn_row.append(save_btn)
            self._settings_container.append(btn_row)

        # ------------------------------------------------------------------
        # Modal Dialog 1: Pairing Dialog (Generate Code/QR + Accept Client)
        # ------------------------------------------------------------------

        def _open_pairing_dialog(self) -> None:
            if self._builder is None:
                self._set_status_bar(self._t("status_bar_binary_missing"))
                return

            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("dialog_pair_title"))
            dialog.set_default_size(560, 440)

            outer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
            outer.set_margin_top(16)
            outer.set_margin_bottom(16)
            outer.set_margin_start(16)
            outer.set_margin_end(16)
            dialog.set_child(outer)

            pstack = Gtk.Stack()
            pswitcher = Gtk.StackSwitcher()
            pswitcher.set_stack(pstack)
            pswitcher.set_halign(Gtk.Align.CENTER)
            outer.append(pswitcher)
            outer.append(pstack)

            # Shared state for countdown timer & last generated code
            state: dict[str, Any] = {"challenge": None, "timer_id": None}

            def stop_timer() -> None:
                tid = state.get("timer_id")
                if tid is not None:
                    GLib.source_remove(tid)
                    state["timer_id"] = None

            dialog.connect("close-request", lambda _w: (stop_timer(), False)[1])

            # Ensure the QUIC host listener is active so remote 1-step pairing succeeds immediately.
            if self._host_proc is None and self._host_switch is not None and not self._host_switch.get_active():
                self._host_switch.set_active(True)

            # --- Tab 1: Generate Code / QR ---
            gen_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            gen_grid = Gtk.Grid()
            gen_grid.set_column_spacing(12)
            gen_grid.set_row_spacing(8)

            host_name_entry = Gtk.Entry()
            host_name_entry.set_hexpand(True)
            host_name_entry.set_text(default_host_name())

            default_addr = self._resolve_host_bind_address() or f"127.0.0.1:{self._settings.host_port}"
            host_addr_entry = Gtk.Entry()
            host_addr_entry.set_hexpand(True)
            host_addr_entry.set_text(default_addr)

            gen_grid.attach(Gtk.Label(label=self._t("dialog_pair_host_name"), xalign=0.0), 0, 0, 1, 1)
            gen_grid.attach(host_name_entry, 1, 0, 1, 1)
            gen_grid.attach(Gtk.Label(label=self._t("dialog_pair_host_addr"), xalign=0.0), 0, 1, 1, 1)
            gen_grid.attach(host_addr_entry, 1, 1, 1, 1)
            gen_box.append(gen_grid)

            gen_btn = Gtk.Button(label=self._t("dialog_pair_generate_btn"))
            gen_btn.add_css_class("suggested-action")
            gen_box.append(gen_btn)

            code_lbl = Gtk.Label(label="---- ----")
            code_lbl.add_css_class("qm-code-large")
            code_lbl.set_selectable(True)
            code_lbl.set_halign(Gtk.Align.CENTER)
            gen_box.append(code_lbl)

            expiry_lbl = Gtk.Label(label="")
            expiry_lbl.add_css_class("qm-dim")
            expiry_lbl.set_halign(Gtk.Align.CENTER)
            gen_box.append(expiry_lbl)

            qr_entry = Gtk.Entry()
            qr_entry.set_editable(False)
            qr_entry.add_css_class("qm-mono")
            gen_box.append(Gtk.Label(label=self._t("dialog_pair_qr_label"), xalign=0.0))
            gen_box.append(qr_entry)

            copy_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            copy_code_btn = Gtk.Button(label=self._t("dialog_pair_copy_code"))
            copy_code_btn.set_sensitive(False)
            copy_qr_btn = Gtk.Button(label=self._t("dialog_pair_copy_qr"))
            copy_qr_btn.set_sensitive(False)
            copy_row.append(copy_code_btn)
            copy_row.append(copy_qr_btn)
            gen_box.append(copy_row)

            gen_err_lbl = Gtk.Label(label="")
            gen_err_lbl.set_xalign(0.0)
            gen_err_lbl.set_wrap(True)
            gen_err_lbl.set_selectable(True)
            gen_err_lbl.add_css_class("badge-err")
            gen_err_lbl.set_visible(False)
            gen_box.append(gen_err_lbl)

            # --- Tab 2: Accept Client ---
            acc_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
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

            acc_grid.attach(Gtk.Label(label=self._t("dialog_pair_accept_code"), xalign=0.0), 0, 0, 1, 1)
            acc_grid.attach(acc_code_entry, 1, 0, 1, 1)
            acc_grid.attach(Gtk.Label(label=self._t("dialog_pair_peer_name"), xalign=0.0), 0, 1, 1, 1)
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
            acc_btn.add_css_class("suggested-action")
            acc_box.append(acc_btn)

            acc_result_lbl = Gtk.Label(label="")
            acc_result_lbl.set_wrap(True)
            acc_result_lbl.set_selectable(True)
            acc_box.append(acc_result_lbl)

            pstack.add_titled(gen_box, "generate", self._t("dialog_pair_tab_generate"))
            pstack.add_titled(acc_box, "accept", self._t("dialog_pair_tab_accept"))

            def on_tick() -> bool:
                ch: Optional[PairChallengeView] = state.get("challenge")
                if ch is None:
                    state["timer_id"] = None
                    return False
                rem = ch.remaining_secs()
                if rem <= 0:
                    expiry_lbl.set_label(self._t("dialog_pair_expired"))
                    state["timer_id"] = None
                    return False
                expiry_lbl.set_label(self._t("dialog_pair_expires", secs=rem))
                return True

            def do_generate(_btn: Any) -> None:
                hname = (host_name_entry.get_text() or "").strip()
                haddr = (host_addr_entry.get_text() or "").strip()
                if not hname or not haddr:
                    gen_err_lbl.set_label(self._t("err_missing_fields"))
                    gen_err_lbl.set_visible(True)
                    return
                gen_err_lbl.set_visible(False)
                assert self._builder is not None
                cmd = self._builder.pair_generate_cmd(
                    host_name=hname,
                    addr=haddr,
                    ttl_secs=300,
                    portable=self._settings.portable,
                )

                def on_ok(out: str) -> None:
                    ch = parse_pair_challenge_json(out)
                    state["challenge"] = ch
                    code_lbl.set_label(ch.code)
                    qr_entry.set_text(ch.qr_uri)
                    acc_code_entry.set_text(ch.code)
                    copy_code_btn.set_sensitive(True)
                    copy_qr_btn.set_sensitive(True)
                    stop_timer()
                    on_tick()
                    state["timer_id"] = GLib.timeout_add(1000, on_tick)

                def on_err(msg: str) -> None:
                    gen_err_lbl.set_label(msg)
                    gen_err_lbl.set_visible(True)

                self._run_cli_async(cmd, on_ok, on_error=on_err)

            gen_btn.connect("clicked", do_generate)
            copy_code_btn.connect(
                "clicked",
                lambda _b: self._copy_to_clipboard(code_lbl.get_label()),
            )
            copy_qr_btn.connect(
                "clicked",
                lambda _b: self._copy_to_clipboard(qr_entry.get_text()),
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

        # ------------------------------------------------------------------
        # Modal Dialog 1b: 1-Step Remote QUIC Pairing (from unpaired device row)
        # ------------------------------------------------------------------

        def _open_pair_remote_dialog(self, device: DeviceEntry) -> None:
            if self._builder is None:
                self._show_banner(self._t("status_bar_binary_missing"), is_error=True)
                return

            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("dialog_pair_remote_title"))
            dialog.set_default_size(540, 380)

            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            box.set_margin_top(16)
            box.set_margin_bottom(16)
            box.set_margin_start(16)
            box.set_margin_end(16)
            dialog.set_child(box)

            intro_lbl = Gtk.Label(
                label=self._t("dialog_pair_remote_instructions", name=device.name)
            )
            intro_lbl.set_xalign(0.0)
            intro_lbl.set_wrap(True)
            box.append(intro_lbl)

            qr_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            qr_entry = Gtk.Entry()
            qr_entry.set_hexpand(True)
            qr_entry.set_placeholder_text(self._t("dialog_pair_remote_qr_placeholder"))
            qr_entry.add_css_class("qm-mono")
            parse_btn = Gtk.Button(label=self._t("dialog_add_parse_qr_btn"))
            qr_row.append(qr_entry)
            qr_row.append(parse_btn)
            box.append(qr_row)

            grid = Gtk.Grid()
            grid.set_column_spacing(12)
            grid.set_row_spacing(8)

            name_entry = Gtk.Entry()
            name_entry.set_hexpand(True)
            name_entry.set_text(device.name)

            addr_entry = Gtk.Entry()
            addr_entry.set_hexpand(True)
            addr_entry.add_css_class("qm-mono")
            addr_entry.set_text(normalize_remote_address(device.address or ""))

            code_entry = Gtk.Entry()
            code_entry.set_hexpand(True)
            code_entry.set_placeholder_text(
                self._t("dialog_pair_remote_code_placeholder")
            )
            code_entry.add_css_class("qm-mono")

            grid.attach(Gtk.Label(label=self._t("dialog_add_name"), xalign=0.0), 0, 0, 1, 1)
            grid.attach(name_entry, 1, 0, 1, 1)
            grid.attach(Gtk.Label(label=self._t("dialog_add_addr"), xalign=0.0), 0, 1, 1, 1)
            grid.attach(addr_entry, 1, 1, 1, 1)
            grid.attach(
                Gtk.Label(label=self._t("dialog_pair_remote_code_label"), xalign=0.0),
                0,
                2,
                1,
                1,
            )
            grid.attach(code_entry, 1, 2, 1, 1)
            box.append(grid)

            chk_fav = Gtk.CheckButton(label=self._t("dialog_add_favorite"))
            chk_fav.set_active(device.favorite)
            box.append(chk_fav)

            err_lbl = Gtk.Label(label="")
            err_lbl.set_xalign(0.0)
            err_lbl.set_wrap(True)
            err_lbl.set_selectable(True)
            err_lbl.add_css_class("badge-err")
            err_lbl.set_visible(False)
            box.append(err_lbl)

            qr_state: dict[str, Optional[str]] = {
                "expected_fp": None,
                "qr_addr": None,
            }

            def apply_qr_text(raw_uri: str) -> bool:
                trimmed = raw_uri.strip()
                if not trimmed:
                    return False
                try:
                    info = parse_qr_pairing_uri(trimmed)
                except AppCoreError as exc:
                    err_lbl.set_label(str(exc))
                    err_lbl.set_visible(True)
                    return False
                err_lbl.set_visible(False)
                normalized_qr_addr = normalize_remote_address(info.host_addr)
                if info.host_name:
                    name_entry.set_text(info.host_name)
                addr_entry.set_text(normalized_qr_addr)
                code_entry.set_text(info.code)
                qr_state["expected_fp"] = info.host_fingerprint
                qr_state["qr_addr"] = normalized_qr_addr
                return True

            parse_btn.connect("clicked", lambda _w: apply_qr_text(qr_entry.get_text() or ""))
            qr_entry.connect("activate", lambda _w: apply_qr_text(qr_entry.get_text() or ""))

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"))
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            pair_btn = Gtk.Button(label=self._t("dialog_pair_remote_submit"))
            pair_btn.add_css_class("suggested-action")

            def on_submit(_widget: Any) -> None:
                raw_code = (code_entry.get_text() or "").strip()
                if raw_code.startswith("quickmote://pair?"):
                    if not apply_qr_text(raw_code):
                        return
                    raw_code = (code_entry.get_text() or "").strip()

                name_val = (name_entry.get_text() or "").strip()
                addr_val = (addr_entry.get_text() or "").strip()
                if not addr_val or not raw_code:
                    err_lbl.set_label(self._t("err_missing_fields"))
                    err_lbl.set_visible(True)
                    return

                err_lbl.set_visible(False)
                normalized_addr = normalize_remote_address(addr_val)
                pinned_fp = (
                    qr_state["expected_fp"]
                    if qr_state["qr_addr"] == normalized_addr
                    else None
                )

                assert self._builder is not None
                cmd = self._builder.pair_remote(
                    remote_address=normalized_addr,
                    code=raw_code,
                    client_name=default_host_name(),
                    peer_name=name_val or None,
                    expected_fingerprint=pinned_fp,
                    favorite=bool(chk_fav.get_active()),
                    allow_loopback=self._settings.allow_loopback,
                )

                pair_btn.set_sensitive(False)
                self._set_status_bar(
                    self._t("dialog_pair_remote_pairing", name=name_val or device.name)
                )

                def on_ok(out: str) -> None:
                    try:
                        res: PairRemoteResult = parse_pair_remote_json(out)
                        paired_name = res.host_name
                    except AppCoreError:
                        paired_name = name_val or device.name
                    dialog.close()
                    self._show_banner(
                        self._t("dialog_pair_remote_success", name=paired_name),
                        is_error=False,
                    )
                    self._refresh_all()

                def on_err(msg: str) -> None:
                    pair_btn.set_sensitive(True)
                    err_lbl.set_label(msg)
                    err_lbl.set_visible(True)

                self._run_cli_async(cmd, on_ok, on_error=on_err, timeout=20.0)

            pair_btn.connect("clicked", on_submit)
            code_entry.connect("activate", on_submit)
            footer.append(cancel_btn)
            footer.append(pair_btn)
            box.append(footer)

            dialog.present()
            code_entry.grab_focus()

        # ------------------------------------------------------------------
        # Modal Dialog 2: Add / Pair Device Dialog (QR URI auto-fill + manual)
        # ------------------------------------------------------------------

        def _open_add_device_dialog(self) -> None:
            if self._builder is None:
                self._set_status_bar(self._t("status_bar_binary_missing"))
                return

            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("dialog_add_title"))
            dialog.set_default_size(540, 420)

            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            box.set_margin_top(16)
            box.set_margin_bottom(16)
            box.set_margin_start(16)
            box.set_margin_end(16)
            dialog.set_child(box)

            box.append(Gtk.Label(label=self._t("dialog_add_qr_hint"), xalign=0.0))
            qr_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            qr_entry = Gtk.Entry()
            qr_entry.set_hexpand(True)
            qr_entry.set_placeholder_text("quickmote://pair?host=...&fp=...&code=...&addr=...")
            qr_entry.add_css_class("qm-mono")
            parse_btn = Gtk.Button(label=self._t("dialog_add_parse_qr_btn"))
            qr_row.append(qr_entry)
            qr_row.append(parse_btn)
            box.append(qr_row)

            grid = Gtk.Grid()
            grid.set_column_spacing(12)
            grid.set_row_spacing(8)

            name_entry = Gtk.Entry()
            name_entry.set_hexpand(True)
            addr_entry = Gtk.Entry()
            addr_entry.set_hexpand(True)
            fp_entry = Gtk.Entry()
            fp_entry.set_hexpand(True)
            fp_entry.add_css_class("qm-mono")

            grid.attach(Gtk.Label(label=self._t("dialog_add_name"), xalign=0.0), 0, 0, 1, 1)
            grid.attach(name_entry, 1, 0, 1, 1)
            grid.attach(Gtk.Label(label=self._t("dialog_add_addr"), xalign=0.0), 0, 1, 1, 1)
            grid.attach(addr_entry, 1, 1, 1, 1)
            grid.attach(Gtk.Label(label=self._t("dialog_add_fp"), xalign=0.0), 0, 2, 1, 1)
            grid.attach(fp_entry, 1, 2, 1, 1)
            box.append(grid)

            chk_view = Gtk.CheckButton(label=self._t("perm_view"))
            chk_view.set_active(True)
            chk_ctrl = Gtk.CheckButton(label=self._t("perm_control"))
            chk_ctrl.set_active(True)
            chk_clip = Gtk.CheckButton(label=self._t("perm_clipboard"))
            chk_clip.set_active(True)
            chk_fav = Gtk.CheckButton(label=self._t("dialog_add_favorite"))
            box.append(chk_view)
            box.append(chk_ctrl)
            box.append(chk_clip)
            box.append(chk_fav)

            err_lbl = Gtk.Label(label="")
            err_lbl.set_xalign(0.0)
            err_lbl.set_wrap(True)
            err_lbl.add_css_class("badge-err")
            err_lbl.set_visible(False)
            box.append(err_lbl)

            def apply_qr(_widget: Any) -> None:
                raw_uri = (qr_entry.get_text() or "").strip()
                if not raw_uri:
                    return
                try:
                    info = parse_qr_pairing_uri(raw_uri)
                except AppCoreError as exc:
                    err_lbl.set_label(str(exc))
                    err_lbl.set_visible(True)
                    return
                err_lbl.set_visible(False)
                name_entry.set_text(info.host_name or info.host_device_id)
                addr_entry.set_text(info.host_addr)
                fp_entry.set_text(info.host_fingerprint)

            parse_btn.connect("clicked", apply_qr)
            qr_entry.connect("activate", apply_qr)

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"))
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            save_btn = Gtk.Button(label=self._t("dialog_add_submit"))
            save_btn.add_css_class("suggested-action")

            def on_submit(_btn: Any) -> None:
                name_val = (name_entry.get_text() or "").strip()
                addr_val = (addr_entry.get_text() or "").strip()
                fp_val = (fp_entry.get_text() or "").strip()
                if not name_val or not addr_val or not fp_val:
                    err_lbl.set_label(self._t("err_missing_fields"))
                    err_lbl.set_visible(True)
                    return
                err_lbl.set_visible(False)
                perms = [
                    p
                    for p, chk in (
                        ("view", chk_view),
                        ("control", chk_ctrl),
                        ("clipboard", chk_clip),
                    )
                    if chk.get_active()
                ]
                assert self._builder is not None
                cmd = self._builder.devices_add_cmd(
                    name=name_val,
                    addr=addr_val,
                    fingerprint=fp_val,
                    permissions=perms or ["view"],
                    favorite=bool(chk_fav.get_active()),
                )

                def on_ok(_out: str) -> None:
                    dialog.close()
                    self._refresh_all()

                def on_err(msg: str) -> None:
                    err_lbl.set_label(msg)
                    err_lbl.set_visible(True)

                self._run_cli_async(cmd, on_ok, on_error=on_err)

            save_btn.connect("clicked", on_submit)
            footer.append(cancel_btn)
            footer.append(save_btn)
            box.append(footer)

            dialog.present()

        # ------------------------------------------------------------------
        # Modal Dialog 3: Permissions Dialog
        # ------------------------------------------------------------------

        def _open_permissions_dialog(self, device: DeviceEntry) -> None:
            if self._builder is None:
                return

            dialog = Gtk.Window(transient_for=self._window, modal=True)
            dialog.set_title(self._t("dialog_perms_title"))
            dialog.set_default_size(400, 230)

            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=10)
            box.set_margin_top(16)
            box.set_margin_bottom(16)
            box.set_margin_start(16)
            box.set_margin_end(16)
            dialog.set_child(box)

            sub = Gtk.Label(label=self._t("dialog_perms_subtitle", name=device.name))
            sub.set_xalign(0.0)
            box.append(sub)

            current = device.permission_set()
            chk_view = Gtk.CheckButton(label=self._t("perm_view"))
            chk_view.set_active("view" in current)
            chk_ctrl = Gtk.CheckButton(label=self._t("perm_control"))
            chk_ctrl.set_active("control" in current)
            chk_clip = Gtk.CheckButton(label=self._t("perm_clipboard"))
            chk_clip.set_active("clipboard" in current)
            box.append(chk_view)
            box.append(chk_ctrl)
            box.append(chk_clip)

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"))
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            save_btn = Gtk.Button(label=self._t("dialog_perms_save"))
            save_btn.add_css_class("suggested-action")

            def on_save(_btn: Any) -> None:
                perms = [
                    p
                    for p, chk in (
                        ("view", chk_view),
                        ("control", chk_ctrl),
                        ("clipboard", chk_clip),
                    )
                    if chk.get_active()
                ]
                assert self._builder is not None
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
            box.set_margin_top(16)
            box.set_margin_bottom(16)
            box.set_margin_start(16)
            box.set_margin_end(16)
            dialog.set_child(box)

            lbl = Gtk.Label(label=self._t("confirm_revoke_body", name=device.name))
            lbl.set_wrap(True)
            lbl.set_xalign(0.0)
            box.append(lbl)

            footer = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=8)
            footer.set_halign(Gtk.Align.END)
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"))
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            revoke_btn = Gtk.Button(label=self._t("btn_revoke"))
            revoke_btn.add_css_class("destructive-action")

            def on_confirm(_btn: Any) -> None:
                assert self._builder is not None
                cmd = self._builder.devices_revoke_cmd(device.device_id)
                self._run_cli_async(
                    cmd,
                    lambda _out: (dialog.close(), self._refresh_all()),
                )

            revoke_btn.connect("clicked", on_confirm)
            footer.append(cancel_btn)
            footer.append(revoke_btn)
            box.append(footer)

            dialog.present()

        # ------------------------------------------------------------------
        # Window / App lifecycle cleanup
        # ------------------------------------------------------------------

        def _on_close_request(self, _window: Any) -> bool:
            self._stop_host_process()
            return False

        def _on_shutdown(self, _app: Any) -> None:
            self._stop_host_process()

    return QuickmoteDesktopApp().run()


def main(argv: Optional[Sequence[str]] = None) -> int:
    cli_cfg = parse_app_cli_args(argv)
    if cli_cfg.self_test:
        summary = run_self_test()
        sys.stdout.write(f"{summary}\n")
        sys.stdout.flush()
        return 0
    return _run_gtk_app(cli_cfg)


if __name__ == "__main__":
    raise SystemExit(main())
