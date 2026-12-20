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
    StatusSnapshot,
    VALID_QUALITY_PROFILES,
    VALID_RESOLUTION_SCALES,
    default_host_name,
    detect_local_tailscale_ipv4,
    format_app_touchpad_status,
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


from evdev_touchpad import probe_linux_touchpad_status  # noqa: E402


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


def _create_gtk_app(cli_cfg: AppCliConfig) -> Any:
    loaded = load_gtk_or_report()
    if isinstance(loaded, int):
        return loaded
    Gtk, Gdk, GLib, Gio = loaded
    from gi.repository import Pango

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

            self._local_address: Optional[str] = None
            self._listening_address: Optional[str] = None
            self._host_fp: Optional[str] = None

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
            self._refresh_btn.connect("clicked", lambda _: self._refresh_all())
            header.append(self._refresh_btn)
            self._add_device_btn = Gtk.Button(css_classes=["qm-action", "qm-primary"])
            self._add_label = self._button_content(self._add_device_btn, "list-add-symbolic")
            self._add_device_btn.connect("clicked", lambda _: self._open_add_device_dialog())
            header.append(self._add_device_btn)
            detail.append(header)

            self._stack.add_named(self._build_devices_page(), "devices")
            self._stack.add_named(self._build_info_page("diagnostics"), "diagnostics")
            self._stack.add_named(self._build_info_page("settings"), "settings")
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
            window.present()
            self._refresh_all()

        def _update_header(self, *_args: Any) -> None:
            tab = self._stack.get_visible_child_name()
            self._heading.set_label(self._t("tab_" + tab))
            self._nav[tab][0].set_active(True)
            self._add_device_btn.set_visible(tab == "devices")
            self._refresh_btn.set_visible(tab != "settings")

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
            self._host_switch_label.set_label(self._t("header_incoming_host"))
            self._host_switch.set_tooltip_text(self._t("header_incoming_host"))
            self._set_host_badge(
                self._host_state_key, self._host_badge_css, **self._host_state_kwargs
            )
            self._pair_label.set_label(self._t("btn_pair"))
            self._refresh_btn.set_tooltip_text(self._t("btn_refresh"))
            self._search_entry.set_placeholder_text(self._t("search_placeholder"))
            self._add_label.set_label(self._t("btn_add_pair_device"))
            self._filters.set_size_request(172 if lang == "pl" else 144, 38)
            self._all.set_label(self._t("filter_all"))
            self._online.set_label(self._t("status_online"))
            self._banner_dismiss_btn.set_label(self._t("banner_dismiss"))
            self._render_device_lists()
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

            def update_address(address: Optional[str]) -> None:
                self._local_address = address
                self._render_identity_bar()

            threading.Thread(
                target=lambda: GLib.idle_add(update_address, self._resolve_host_bind_address()),
                daemon=True,
            ).start()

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
                if proc is None:
                    return False
                if proc.poll() is not None:
                    del self._active_sessions[device_id]
                    return False
                return True

        def _render_device_lists(self) -> None:
            self._count.set_label(str(len(self._devices)))
            online = self._online.get_active()
            active = {
                d.device_id for d in self._devices if self._is_device_session_active(d.device_id)
            }
            groups = split_and_filter_devices(
                self._devices,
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
            state = "connected" if active else "online" if device.online else "offline"
            dot = "badge-info" if active else "badge-ok" if device.online else "badge-muted"
            status.append(Gtk.Box(valign=Gtk.Align.CENTER, css_classes=["qm-dot", dot]))
            status.append(
                Gtk.Label(
                    label=self._t("status_active" if active else "status_" + state),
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

            if active:
                title, style, action = "btn_disconnect", "qm-disconnect", self._disconnect_device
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
            self._render_diagnostics_view()
            return False

        def _on_session_ended(self, name: str, returncode: int, err_line: str) -> bool:
            if returncode != 0 and err_line:
                self._set_status_bar(f"{name}: {err_line}")
            else:
                self._set_status_bar(self._t("status_bar_disconnected", name=name))
            self._render_device_lists()
            self._render_diagnostics_view()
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
                        GLib.idle_add(self._on_host_event, event, bind_addr)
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

        def _on_host_event(self, event: HostEvent, bind_addr: str) -> bool:
            if event.kind == "ready":
                port = event.port if event.port is not None else self._settings.host_port
                self._listening_address = f"{bind_addr.rsplit(':', 1)[0]}:{port}"
                self._host_fp = event.fingerprint
                self._render_identity_bar()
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
                self._settings.lang, probe_linux_touchpad_status()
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

            self._settings_feedback_label = Gtk.Label(xalign=0, wrap=True, css_classes=["qm-dim"])

            btn_row = Gtk.Box(orientation=Gtk.Orientation.HORIZONTAL, spacing=10)
            self._settings_feedback_label.set_hexpand(True)
            btn_row.append(self._settings_feedback_label)
            save_btn = Gtk.Button(label=self._t("btn_save_settings"))
            save_btn.set_css_classes(["qm-action", "qm-primary"])

            def on_save(_btn: Any) -> None:
                chosen_lang = "pl" if lang_dd.get_selected() == 1 else "en"
                self._settings.host_fps = fps_options[fps.get_selected()]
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
            if self._builder is None:
                self._set_status_bar(self._t("status_bar_binary_missing"))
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

            dialog.connect("close-request", lambda _w: (stop_timer(), False)[1])

            # Ensure the QUIC host listener is active so remote 1-step pairing succeeds immediately.
            if (
                self._host_proc is None
                and self._host_switch is not None
                and not self._host_switch.get_active()
            ):
                self._host_switch.set_active(True)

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

            default_addr = (
                self._listening_address
                or self._local_address
                or self._resolve_host_bind_address()
                or ""
            )
            host_addr_entry = Gtk.Entry()
            host_addr_entry.set_hexpand(True)
            host_addr_entry.set_text(default_addr)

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
            copy_qr_btn = Gtk.Button(label=self._t("dialog_pair_copy_qr"))
            copy_qr_btn.set_sensitive(False)
            copy_row.append(copy_code_btn)
            copy_row.append(copy_qr_btn)
            gen_box.append(copy_row)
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
            content.append(acc_box)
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
            acc_box.append(acc_btn)

            acc_result_lbl = Gtk.Label(label="")
            acc_result_lbl.set_wrap(True)
            acc_result_lbl.set_selectable(True)
            acc_box.append(acc_result_lbl)

            def on_tick() -> bool:
                ch: Optional[PairChallengeView] = state.get("challenge")
                if ch is None:
                    state["timer_id"] = None
                    return False
                rem = ch.remaining_secs()
                if rem <= 0:
                    copy_code_btn.set_sensitive(False)
                    copy_qr_btn.set_sensitive(False)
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
                self._run_cli_async(cmd, on_ok, on_error=on_err)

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
            tabs.set_visible(device is None)
            outer.append(tabs)
            instructions = (
                self._t("dialog_pair_remote_instructions", name=device.name)
                if device
                else self._t("pair_instructions")
            )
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

            code = field("dialog_pair_remote_code_label")
            code.set_placeholder_text(self._t("dialog_pair_remote_code_placeholder"))
            code.add_css_class("qm-mono")
            address = field(
                "dialog_add_addr", normalize_remote_address(device.address or "") if device else ""
            )
            name = field("dialog_add_name", device.name if device else "")
            fp = field("dialog_add_fp")
            fp.add_css_class("qm-mono")
            permissions = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
            grants = {}
            for key in ("view", "control", "clipboard"):
                check = Gtk.CheckButton(label=self._t("perm_" + key), active=True)
                permissions.append(check)
                grants[key] = check
            fields.append(permissions)
            favorite = Gtk.CheckButton(
                label=self._t("dialog_add_favorite"), active=bool(device and device.favorite)
            )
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
                if (
                    not addr
                    or (adding and not (peer and fingerprint))
                    or (not adding and not token)
                ):
                    on_error(self._t("err_missing_fields"))
                    return

                assert self._builder is not None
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
                    dialog.close()
                    if not adding:
                        try:
                            paired_name = parse_pair_remote_json(out).host_name
                        except AppCoreError:
                            paired_name = peer or addr
                        self._show_banner(self._t("dialog_pair_remote_success", name=paired_name))
                    self._refresh_all()

                error.set_visible(False)
                tabs.set_sensitive(False)
                submit.set_sensitive(False)
                self._run_cli_async(cmd, on_success, on_error=on_error, timeout=20.0)

            manual.connect("toggled", update_mode)

            def link_changed(entry: Any) -> None:
                uri = entry.get_text().strip()
                if uri.startswith("quickmote://pair?"):
                    apply_qr(uri)

            qr_entry.connect("changed", link_changed)
            parse.connect("clicked", lambda _: apply_qr(qr_entry.get_text()))
            qr_entry.connect("activate", lambda _: apply_qr(qr_entry.get_text()))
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
            cancel_btn = Gtk.Button(label=self._t("btn_cancel"), width_request=90, css_classes=["qm-action","qm-secondary"])
            cancel_btn.connect("clicked", lambda _b: dialog.close())
            save_btn = Gtk.Button(label=self._t("dialog_perms_save"))
            save_btn.set_css_classes(["qm-action", "qm-primary"])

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
