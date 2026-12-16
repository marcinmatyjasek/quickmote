//! Live Linux Wayland ScreenCast + PipeWire capture source.
//!
//! Supports two Wayland ScreenCast D-Bus backends behind a single [`FrameSource`] seam:
//! - **Direct GNOME Mutter (`org.gnome.Mutter.ScreenCast`):** Zero-picker `RecordMonitor` and
//!   `RecordVirtual` capture on unsandboxed GNOME Wayland sessions without requiring an
//!   interactive display picker or prior `restore_token`.
//! - **XDG Desktop Portal (`org.freedesktop.portal.ScreenCast`):** Cross-compositor portal
//!   capture with atomic `0600` `restore_token` persistence and rotation via [`FileTokenStore`].
//!
//! In [`WaylandBackendPreference::Auto`] mode (default), Mutter direct is attempted first and
//! automatically falls back to `xdg-desktop-portal` when unavailable or restricted.

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::frame::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CaptureSourceKind, CapturedFrame,
    FrameSource,
};
use crate::portal::{PortalCursorMode, PortalSourceType};
use crate::token_store::{validate_profile, FileTokenStore, RestoreTokenStore};

/// Environment variable overriding the default restore token store directory.
pub const TOKEN_DIR_ENV: &str = "QUICKMOTE_TOKEN_DIR";

/// Default token store profile used for primary Wayland desktop capture.
pub const DEFAULT_PORTAL_PROFILE: &str = "default";

/// Preferred Wayland ScreenCast D-Bus backend strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaylandBackendPreference {
    /// Try direct GNOME `org.gnome.Mutter.ScreenCast` first (zero display picker), falling back
    /// to `org.freedesktop.portal.ScreenCast` with `restore_token` when Mutter is unavailable.
    #[default]
    Auto,
    /// Require direct GNOME `org.gnome.Mutter.ScreenCast` (`RecordMonitor` / `RecordVirtual`).
    MutterDirect,
    /// Require `org.freedesktop.portal.ScreenCast` (`restore_token` lifecycle).
    XdgPortal,
}

impl WaylandBackendPreference {
    /// Returns the CLI/wire identifier for this backend preference.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::MutterDirect => "mutter",
            Self::XdgPortal => "portal",
        }
    }
}

/// Maps [`PortalCursorMode`] to Mutter's `MetaScreenCastCursorMode` uint32 enum.
#[must_use]
pub const fn mutter_cursor_mode(mode: PortalCursorMode) -> u32 {
    match mode {
        PortalCursorMode::Hidden => 0,
        PortalCursorMode::Embedded => 1,
        PortalCursorMode::Metadata => 2,
    }
}

const WAYLAND_BRIDGE_SCRIPT: &str = r#"
import os
import signal
import subprocess
import sys
import time
import gi

gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib

PORTAL_BUS = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
SCREENCAST_IFACE = "org.freedesktop.portal.ScreenCast"
REQUEST_IFACE = "org.freedesktop.portal.Request"
SESSION_IFACE = "org.freedesktop.portal.Session"

MUTTER_SC_BUS = "org.gnome.Mutter.ScreenCast"
MUTTER_SC_PATH = "/org/gnome/Mutter/ScreenCast"
MUTTER_SC_SESSION_IFACE = "org.gnome.Mutter.ScreenCast.Session"
MUTTER_SC_STREAM_IFACE = "org.gnome.Mutter.ScreenCast.Stream"
MUTTER_DC_BUS = "org.gnome.Mutter.DisplayConfig"
MUTTER_DC_PATH = "/org/gnome/Mutter/DisplayConfig"


def emit_error(code, message):
    clean = str(message).replace("\n", " ").replace("\r", " ").strip()
    sys.stderr.write(f"ERROR code={code} msg={clean}\n")
    sys.stderr.flush()


def resolve_mutter_monitor(bus, requested_connector, fallback_w, fallback_h):
    state = bus.call_sync(
        MUTTER_DC_BUS,
        MUTTER_DC_PATH,
        MUTTER_DC_BUS,
        "GetCurrentState",
        None,
        None,
        Gio.DBusCallFlags.NONE,
        5000,
        None,
    ).unpack()
    monitors = state[1]
    logical_monitors = state[2] if len(state) > 2 else []

    primary_connector = None
    for lm in logical_monitors:
        # (x, y, scale, transform, primary, monitors_list, props)
        if len(lm) >= 6 and bool(lm[4]) and lm[5]:
            primary_connector = lm[5][0][0]
            break

    chosen = None
    for mon in monitors:
        connector = mon[0][0]
        if requested_connector and connector == requested_connector:
            chosen = mon
            break
        if not requested_connector and primary_connector and connector == primary_connector:
            chosen = mon
            break
    if chosen is None and monitors:
        chosen = monitors[0]
    if chosen is None:
        raise RuntimeError("no active monitor reported by org.gnome.Mutter.DisplayConfig")

    connector = chosen[0][0]
    stream_w, stream_h = fallback_w, fallback_h
    for mode in chosen[1]:
        # (id, width, height, refresh_rate, preferred_scale, supported_scales, props)
        props = mode[6] if len(mode) > 6 and isinstance(mode[6], dict) else {}
        if props.get("is-current"):
            stream_w, stream_h = int(mode[1]), int(mode[2])
            break
    return connector, stream_w, stream_h


def main():
    if len(sys.argv) != 10:
        emit_error("invalid_config", "expected 9 arguments to Wayland ScreenCast bridge")
        return 2

    backend_pref = sys.argv[1]  # auto | mutter | portal
    types_mask = int(sys.argv[2])
    portal_cursor_mode = int(sys.argv[3])
    mutter_cursor_mode = int(sys.argv[4])
    persist_mode = int(sys.argv[5])
    width = int(sys.argv[6])
    height = int(sys.argv[7])
    fps = int(sys.argv[8])
    gst_format = sys.argv[9]

    allow_interactive = os.environ.get("QUICKMOTE_ALLOW_INTERACTIVE", "1") == "1"
    start_timeout_secs = int(os.environ.get("QUICKMOTE_START_TIMEOUT_SECS", "60"))
    requested_connector = os.environ.get("QUICKMOTE_CONNECTOR", "").strip()

    restore_token = sys.stdin.readline().strip()
    used_token = bool(restore_token)

    bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    sender = bus.get_unique_name().lstrip(":").replace(".", "_")
    pid = os.getpid()
    counter = [0]

    cleanup_fn = [lambda: None]
    gst_proc = [None]

    def next_token(prefix):
        counter[0] += 1
        return f"quickmote_{prefix}_{pid}_{counter[0]}"

    def handle_term(_signum, _frame):
        proc = gst_proc[0]
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
        try:
            cleanup_fn[0]()
        except Exception:
            pass
        sys.exit(0)

    signal.signal(signal.SIGTERM, handle_term)
    signal.signal(signal.SIGINT, handle_term)

    def run_gstreamer_and_wait(node_id, pw_fd, ready_line):
        # Omit fixed framerate + videorate so damage-driven Wayland PipeWire frames emit
        # immediately with zero 1-frame hold latency and no synthetic duplicate bursts.
        caps = f"video/x-raw,format={gst_format},width={width},height={height}"
        gst_cmd = ["gst-launch-1.0", "-q", "pipewiresrc"]
        pass_fds = ()
        if pw_fd is not None:
            os.set_inheritable(pw_fd, True)
            gst_cmd.append(f"fd={pw_fd}")
            pass_fds = (pw_fd,)
        gst_cmd.extend([
            f"path={int(node_id)}",
            "do-timestamp=true",
            "!",
            "videoconvert",
            "n-threads=4",
            "!",
            "videoscale",
            "n-threads=4",
            "method=bilinear",
            "!",
            caps,
            "!",
            "queue",
            "leaky=downstream",
            "max-size-buffers=1",
            "max-size-bytes=0",
            "max-size-time=0",
            "!",
            "fdsink",
            "fd=1",
            "sync=false",
        ])

        proc = subprocess.Popen(
            gst_cmd,
            stdin=subprocess.DEVNULL,
            stdout=sys.stdout.fileno(),
            stderr=subprocess.PIPE,
            pass_fds=pass_fds,
        )
        gst_proc[0] = proc
        if pw_fd is not None:
            os.close(pw_fd)

        sys.stderr.write(f"{ready_line}\n")
        sys.stderr.flush()

        gst_rc = proc.wait()
        gst_err = ""
        if proc.stderr is not None:
            gst_err = proc.stderr.read().decode("utf-8", errors="replace").strip()
        if gst_rc != 0 and gst_err:
            sys.stderr.write(f"GST_ERROR {gst_err}\n")
            sys.stderr.flush()
        cleanup_fn[0]()
        return 0

    def try_mutter_direct():
        t_start = time.monotonic()
        sess_path = bus.call_sync(
            MUTTER_SC_BUS,
            MUTTER_SC_PATH,
            MUTTER_SC_BUS,
            "CreateSession",
            GLib.Variant("(a{sv})", ({},)),
            GLib.VariantType("(o)"),
            Gio.DBusCallFlags.NONE,
            5000,
            None,
        ).unpack()[0]

        def stop_mutter():
            try:
                bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "Stop",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    2000,
                    None,
                )
            except Exception:
                pass

        cleanup_fn[0] = stop_mutter

        try:
            virtual_only = types_mask == 4
            if virtual_only:
                stream_w, stream_h = width, height
                stream_path = bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "RecordVirtual",
                    GLib.Variant(
                        "(a{sv})",
                        ({
                            "cursor-mode": GLib.Variant("u", mutter_cursor_mode),
                            "is-platform": GLib.Variant("b", False),
                        },),
                    ),
                    GLib.VariantType("(o)"),
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                ).unpack()[0]
            else:
                connector, stream_w, stream_h = resolve_mutter_monitor(
                    bus, requested_connector, width, height
                )
                stream_path = bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "RecordMonitor",
                    GLib.Variant(
                        "(sa{sv})",
                        (connector, {"cursor-mode": GLib.Variant("u", mutter_cursor_mode)}),
                    ),
                    GLib.VariantType("(o)"),
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                ).unpack()[0]

            loop = GLib.MainLoop()
            got = {"node_id": None, "timed_out": False}

            def on_pw(_c, _s, _p, _i, _sig, params):
                got["node_id"] = int(params.unpack()[0])
                if loop.is_running():
                    loop.quit()

            sub = bus.signal_subscribe(
                MUTTER_SC_BUS,
                MUTTER_SC_STREAM_IFACE,
                "PipeWireStreamAdded",
                stream_path,
                None,
                Gio.DBusSignalFlags.NONE,
                on_pw,
            )
            try:
                bus.call_sync(
                    MUTTER_SC_BUS,
                    sess_path,
                    MUTTER_SC_SESSION_IFACE,
                    "Start",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    5000,
                    None,
                )
                if got["node_id"] is None:
                    tid = GLib.timeout_add_seconds(
                        5, lambda: (got.__setitem__("timed_out", True), loop.quit(), False)[2]
                    )
                    loop.run()
                    if not got["timed_out"]:
                        GLib.source_remove(tid)
            finally:
                bus.signal_unsubscribe(sub)

            if got["node_id"] is None or got["node_id"] <= 0:
                stop_mutter()
                raise RuntimeError("Mutter ScreenCast did not emit a PipeWire stream node")

            elapsed_ms = int((time.monotonic() - t_start) * 1000)
            ready = (
                f"READY backend=mutter-screencast node_id={got['node_id']} "
                f"stream_width={stream_w} stream_height={stream_h} "
                f"used_restore_token=false display_picker_shown=false "
                f"start_elapsed_ms={elapsed_ms} restore_token="
            )
            return run_gstreamer_and_wait(got["node_id"], None, ready)
        except Exception:
            stop_mutter()
            raise

    def run_xdg_portal():
        if not used_token and not allow_interactive:
            emit_error(
                "permission_denied",
                "no persisted ScreenCast restore_token for unattended xdg-desktop-portal capture",
            )
            return 1

        session_handle = [None]

        def close_portal():
            if session_handle[0]:
                try:
                    bus.call_sync(
                        PORTAL_BUS,
                        session_handle[0],
                        SESSION_IFACE,
                        "Close",
                        None,
                        None,
                        Gio.DBusCallFlags.NONE,
                        2000,
                        None,
                    )
                except Exception:
                    pass

        cleanup_fn[0] = close_portal

        # 1. CreateSession
        req_tok = next_token("create")
        sess_tok = next_token("sess")
        create_opts = {
            "handle_token": GLib.Variant("s", req_tok),
            "session_handle_token": GLib.Variant("s", sess_tok),
        }
        expected_create = f"/org/freedesktop/portal/desktop/request/{sender}/{req_tok}"
        loop = GLib.MainLoop()
        create_res = {"done": False, "code": None, "results": None, "timed_out": False}

        def on_create(_c, _s, _p, _i, _sig, params):
            code, res_dict = params.unpack()
            create_res["done"] = True
            create_res["code"] = int(code)
            create_res["results"] = res_dict
            if loop.is_running():
                loop.quit()

        sub = bus.signal_subscribe(
            PORTAL_BUS,
            REQUEST_IFACE,
            "Response",
            expected_create,
            None,
            Gio.DBusSignalFlags.NONE,
            on_create,
        )
        try:
            bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                SCREENCAST_IFACE,
                "CreateSession",
                GLib.Variant("(a{sv})", (create_opts,)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            if not create_res["done"]:
                tid = GLib.timeout_add_seconds(
                    10, lambda: (create_res.__setitem__("timed_out", True), loop.quit(), False)[2]
                )
                loop.run()
                if not create_res["timed_out"]:
                    GLib.source_remove(tid)
        finally:
            bus.signal_unsubscribe(sub)

        if not create_res["done"] or create_res["code"] != 0:
            emit_error("backend_unavailable", f"CreateSession failed (code={create_res['code']})")
            return 1

        session_handle[0] = create_res["results"].get("session_handle")
        if not session_handle[0]:
            emit_error("backend_unavailable", "CreateSession returned no session_handle")
            return 1

        # 2. SelectSources
        sel_tok = next_token("select")
        expected_sel = f"/org/freedesktop/portal/desktop/request/{sender}/{sel_tok}"
        sel_opts = {
            "handle_token": GLib.Variant("s", sel_tok),
            "types": GLib.Variant("u", types_mask),
            "cursor_mode": GLib.Variant("u", portal_cursor_mode),
            "persist_mode": GLib.Variant("u", persist_mode),
        }
        if used_token:
            sel_opts["restore_token"] = GLib.Variant("s", restore_token)

        loop2 = GLib.MainLoop()
        sel_res = {"done": False, "code": None, "timed_out": False}

        def on_sel(_c, _s, _p, _i, _sig, params):
            code, _ = params.unpack()
            sel_res["done"] = True
            sel_res["code"] = int(code)
            if loop2.is_running():
                loop2.quit()

        sub2 = bus.signal_subscribe(
            PORTAL_BUS,
            REQUEST_IFACE,
            "Response",
            expected_sel,
            None,
            Gio.DBusSignalFlags.NONE,
            on_sel,
        )
        try:
            bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                SCREENCAST_IFACE,
                "SelectSources",
                GLib.Variant("(oa{sv})", (session_handle[0], sel_opts)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            if not sel_res["done"]:
                tid2 = GLib.timeout_add_seconds(
                    10, lambda: (sel_res.__setitem__("timed_out", True), loop2.quit(), False)[2]
                )
                loop2.run()
                if not sel_res["timed_out"]:
                    GLib.source_remove(tid2)
        finally:
            bus.signal_unsubscribe(sub2)

        if not sel_res["done"] or sel_res["code"] != 0:
            emit_error("backend_unavailable", f"SelectSources failed (code={sel_res['code']})")
            close_portal()
            return 1

        # 3. Start
        start_tok = next_token("start")
        expected_start = f"/org/freedesktop/portal/desktop/request/{sender}/{start_tok}"
        start_opts = {"handle_token": GLib.Variant("s", start_tok)}
        loop3 = GLib.MainLoop()
        start_res = {"done": False, "code": None, "results": None, "timed_out": False}
        t_start = time.monotonic()

        def on_start(_c, _s, _p, _i, _sig, params):
            code, res_dict = params.unpack()
            start_res["done"] = True
            start_res["code"] = int(code)
            start_res["results"] = res_dict
            if loop3.is_running():
                loop3.quit()

        def on_start_timeout():
            start_res["timed_out"] = True
            try:
                bus.call_sync(
                    PORTAL_BUS,
                    expected_start,
                    REQUEST_IFACE,
                    "Close",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    2000,
                    None,
                )
            except Exception:
                pass
            if loop3.is_running():
                loop3.quit()
            return False

        sub3 = bus.signal_subscribe(
            PORTAL_BUS,
            REQUEST_IFACE,
            "Response",
            expected_start,
            None,
            Gio.DBusSignalFlags.NONE,
            on_start,
        )
        try:
            bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                SCREENCAST_IFACE,
                "Start",
                GLib.Variant("(osa{sv})", (session_handle[0], "", start_opts)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            if not start_res["done"]:
                tid3 = GLib.timeout_add_seconds(max(1, start_timeout_secs), on_start_timeout)
                loop3.run()
                if not start_res["timed_out"]:
                    GLib.source_remove(tid3)
        finally:
            bus.signal_unsubscribe(sub3)

        start_elapsed_ms = int((time.monotonic() - t_start) * 1000)

        if start_res["timed_out"]:
            close_portal()
            if used_token and not allow_interactive:
                emit_error(
                    "restore_token_rejected",
                    "stored restore_token triggered interactive picker timeout in unattended mode",
                )
            else:
                emit_error(
                    "permission_denied",
                    f"portal ScreenCast.Start timed out after {start_timeout_secs}s",
                )
            return 1

        if not start_res["done"]:
            close_portal()
            emit_error("backend_unavailable", "portal ScreenCast.Start returned no response")
            return 1

        if start_res["code"] == 1:
            close_portal()
            emit_error("permission_denied", "portal ScreenCast request was cancelled by user")
            return 1
        if start_res["code"] != 0:
            close_portal()
            emit_error(
                "backend_unavailable",
                f"portal ScreenCast.Start failed with response code {start_res['code']}",
            )
            return 1

        res_dict = start_res["results"] or {}
        streams = res_dict.get("streams") or []
        if not streams:
            close_portal()
            emit_error("backend_unavailable", "portal ScreenCast.Start returned no PipeWire streams")
            return 1

        node_id, props = streams[0]
        stream_size = props.get("size") if isinstance(props, dict) else None
        stream_w = int(stream_size[0]) if stream_size and len(stream_size) >= 2 else width
        stream_h = int(stream_size[1]) if stream_size and len(stream_size) >= 2 else height
        new_token = res_dict.get("restore_token") or ""
        display_picker_shown = (not used_token) or (start_elapsed_ms > 1500)

        # 4. OpenPipeWireRemote
        reply_fd, fd_list = bus.call_with_unix_fd_list_sync(
            PORTAL_BUS,
            PORTAL_PATH,
            SCREENCAST_IFACE,
            "OpenPipeWireRemote",
            GLib.Variant("(oa{sv})", (session_handle[0], {})),
            GLib.VariantType("(h)"),
            Gio.DBusCallFlags.NONE,
            10000,
            None,
            None,
        )
        fd_index = reply_fd.unpack()[0]
        pw_fd = fd_list.steal_fds()[fd_index]

        ready = (
            f"READY backend=xdg-desktop-portal node_id={int(node_id)} "
            f"stream_width={stream_w} stream_height={stream_h} "
            f"used_restore_token={'true' if used_token else 'false'} "
            f"display_picker_shown={'true' if display_picker_shown else 'false'} "
            f"start_elapsed_ms={start_elapsed_ms} restore_token={new_token}"
        )
        return run_gstreamer_and_wait(int(node_id), pw_fd, ready)

    try:
        if backend_pref == "mutter":
            try:
                return try_mutter_direct()
            except Exception as exc:
                emit_error("backend_unavailable", f"Mutter direct ScreenCast failed: {exc}")
                return 1
        elif backend_pref == "portal":
            return run_xdg_portal()
        else:
            try:
                return try_mutter_direct()
            except Exception as mutter_exc:
                sys.stderr.write(f"FALLBACK mutter->portal: {mutter_exc}\n")
                sys.stderr.flush()
                return run_xdg_portal()
    except Exception as exc:
        emit_error("io", str(exc))
        try:
            cleanup_fn[0]()
        except Exception:
            pass
        return 1


if __name__ == "__main__":
    sys.exit(main())
"#;

/// Configuration for live Wayland ScreenCast + PipeWire capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandPortalCaptureConfig {
    /// Target frame width in pixels after scaling.
    pub width: u32,
    /// Target frame height in pixels after scaling.
    pub height: u32,
    /// Target capture frame rate in frames per second.
    pub fps: u32,
    /// Raw pixel format emitted to the pipeline.
    pub pixel_format: CapturePixelFormat,
    /// Optional frame limit before returning [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// Logical token store profile name (e.g., `"default"` or `"virtual"`).
    pub profile: String,
    /// Directory storing atomic `0600` restore token files.
    pub token_store_dir: PathBuf,
    /// Allowed portal source types (`Monitor`, `Window`, `Virtual`).
    pub source_types: Vec<PortalSourceType>,
    /// Requested cursor rendering mode.
    pub cursor_mode: PortalCursorMode,
    /// Whether an interactive portal display picker dialog is allowed when falling back to
    /// `xdg-desktop-portal`. When `false`, portal fallback requires a persisted `restore_token`.
    pub allow_interactive: bool,
    /// Timeout in seconds waiting for `ScreenCast.Start` portal response.
    pub start_timeout_secs: u32,
    /// Preferred Wayland ScreenCast D-Bus backend (`Auto`, `MutterDirect`, or `XdgPortal`).
    pub backend_preference: WaylandBackendPreference,
    /// Optional monitor connector name (e.g., `"eDP-1"`) for direct Mutter `RecordMonitor`.
    pub connector: Option<String>,
}

/// Parsed handshake metadata emitted by the Wayland capture bridge once streaming begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandBridgeReady {
    /// Active Wayland backend (`"mutter-screencast"` or `"xdg-desktop-portal"`).
    pub backend: String,
    /// PipeWire node identifier returned by Mutter or `ScreenCast.Start`.
    pub pipewire_node_id: u32,
    /// Source stream width reported by the compositor or portal.
    pub stream_width: u32,
    /// Source stream height reported by the compositor or portal.
    pub stream_height: u32,
    /// Whether a stored `restore_token` was passed to `SelectSources`.
    pub used_restore_token: bool,
    /// Whether an interactive display picker dialog was observed.
    pub display_picker_shown: bool,
    /// Elapsed milliseconds spent establishing the ScreenCast stream.
    pub start_elapsed_ms: u64,
    /// Optional new or rotated `restore_token` issued by the portal.
    pub restore_token: Option<String>,
}

/// Resolves the default directory for storing Quickmote portal restore tokens.
///
/// Uses `QUICKMOTE_TOKEN_DIR` if set, otherwise `$XDG_CONFIG_HOME/quickmote/restore-tokens`,
/// otherwise `$HOME/.config/quickmote/restore-tokens`.
pub fn default_restore_token_dir() -> Result<PathBuf, CaptureError> {
    if let Ok(explicit) = env::var(TOKEN_DIR_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed)
                .join("quickmote")
                .join("restore-tokens"));
        }
    }
    if let Ok(home) = env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed)
                .join(".config")
                .join("quickmote")
                .join("restore-tokens"));
        }
    }
    Err(CaptureError::InvalidConfig(
        "cannot determine restore token directory: neither QUICKMOTE_TOKEN_DIR, XDG_CONFIG_HOME, nor HOME is set"
            .into(),
    ))
}

/// Checks whether a persisted `restore_token` currently exists in `token_dir` for `profile`.
pub fn has_persisted_restore_token(token_dir: &Path, profile: &str) -> Result<bool, CaptureError> {
    let store = FileTokenStore::new(token_dir);
    Ok(store.load(profile)?.is_some())
}

/// Builds and validates the GStreamer raw video caps string for PipeWire capture.
pub fn build_wayland_gstreamer_caps(
    width: u32,
    height: u32,
    fps: u32,
    pixel_format: CapturePixelFormat,
) -> Result<(String, &'static str), CaptureError> {
    if fps == 0 {
        return Err(CaptureError::InvalidConfig(
            "capture fps must be greater than zero".into(),
        ));
    }
    if pixel_format.bytes_per_frame(width, height).is_none() {
        return Err(CaptureError::InvalidConfig(format!(
            "dimensions {width}x{height} are invalid for pixel format {pixel_format}"
        )));
    }
    let gst_format = match pixel_format {
        CapturePixelFormat::Bgra8 => "BGRA",
        CapturePixelFormat::Rgb24 => "RGB",
        CapturePixelFormat::Nv12 => "NV12",
    };
    let caps =
        format!("video/x-raw,format={gst_format},width={width},height={height},framerate={fps}/1");
    Ok((caps, gst_format))
}

/// Builds the `gst-launch-1.0` argument list used by the Wayland PipeWire capture bridge,
/// including a single-frame downstream-leaky queue and unsynced `fdsink` to prevent frame
/// backlog latency under backpressure.
///
/// # Errors
///
/// Returns [`CaptureError::InvalidConfig`] if `node_id` is zero, `pw_fd` is negative, or
/// the target dimensions, frame rate, or pixel format are invalid.
pub fn wayland_gstreamer_pipeline_args(
    node_id: u32,
    pw_fd: Option<i32>,
    width: u32,
    height: u32,
    fps: u32,
    pixel_format: CapturePixelFormat,
) -> Result<Vec<String>, CaptureError> {
    if node_id == 0 {
        return Err(CaptureError::InvalidConfig(
            "PipeWire node_id must be greater than zero".into(),
        ));
    }
    if let Some(fd) = pw_fd {
        if fd < 0 {
            return Err(CaptureError::InvalidConfig(
                "PipeWire file descriptor must be non-negative".into(),
            ));
        }
    }
    let (_, gst_format) = build_wayland_gstreamer_caps(width, height, fps, pixel_format)?;
    let caps = format!("video/x-raw,format={gst_format},width={width},height={height}");

    let mut args = vec!["-q".to_string(), "pipewiresrc".to_string()];
    if let Some(fd) = pw_fd {
        args.push(format!("fd={fd}"));
    }
    args.extend([
        format!("path={node_id}"),
        "do-timestamp=true".to_string(),
        "!".to_string(),
        "videoconvert".to_string(),
        "n-threads=4".to_string(),
        "!".to_string(),
        "videoscale".to_string(),
        "n-threads=4".to_string(),
        "method=bilinear".to_string(),
        "!".to_string(),
        caps,
        "!".to_string(),
        "queue".to_string(),
        "leaky=downstream".to_string(),
        "max-size-buffers=1".to_string(),
        "max-size-bytes=0".to_string(),
        "max-size-time=0".to_string(),
        "!".to_string(),
        "fdsink".to_string(),
        "fd=1".to_string(),
        "sync=false".to_string(),
    ]);
    Ok(args)
}

/// Parses a single control handshake line (`READY ...` or `ERROR ...`) emitted by the Wayland
/// ScreenCast bridge.
pub fn parse_wayland_bridge_control_line(line: &str) -> Result<WaylandBridgeReady, CaptureError> {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("ERROR ") {
        let mut code = "io";
        let mut msg = rest;
        if let Some(after_code) = rest.strip_prefix("code=") {
            if let Some((c, remainder)) = after_code.split_once(" msg=") {
                code = c.trim();
                msg = remainder.trim();
            } else {
                code = after_code.trim();
                msg = "";
            }
        }
        return Err(match code {
            "invalid_config" => CaptureError::InvalidConfig(msg.to_string()),
            "permission_denied" => CaptureError::PermissionDenied(msg.to_string()),
            "restore_token_rejected" => CaptureError::RestoreTokenRejected(msg.to_string()),
            "backend_unavailable" => CaptureError::BackendUnavailable(msg.to_string()),
            _ => CaptureError::Io(msg.to_string()),
        });
    }

    let Some(rest) = trimmed.strip_prefix("READY ") else {
        return Err(CaptureError::Io(format!(
            "unexpected Wayland portal bridge output: {trimmed}"
        )));
    };

    let mut backend = "xdg-desktop-portal".to_string();
    let mut node_id: Option<u32> = None;
    let mut stream_width: Option<u32> = None;
    let mut stream_height: Option<u32> = None;
    let mut used_restore_token: Option<bool> = None;
    let mut display_picker_shown: Option<bool> = None;
    let mut start_elapsed_ms: u64 = 0;
    let mut restore_token: Option<String> = None;

    for token in rest.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        match key {
            "backend" if !value.is_empty() => {
                backend = value.to_string();
            }
            "node_id" => {
                node_id = value.parse::<u32>().ok().filter(|&id| id > 0);
            }
            "stream_width" => {
                stream_width = value.parse::<u32>().ok().filter(|&w| w > 0);
            }
            "stream_height" => {
                stream_height = value.parse::<u32>().ok().filter(|&h| h > 0);
            }
            "used_restore_token" => {
                used_restore_token = match value {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
            "display_picker_shown" => {
                display_picker_shown = match value {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
            }
            "start_elapsed_ms" => {
                start_elapsed_ms = value.parse::<u64>().unwrap_or(0);
            }
            "restore_token" if !value.is_empty() => {
                restore_token = Some(value.to_string());
            }
            _ => {}
        }
    }

    Ok(WaylandBridgeReady {
        backend,
        pipewire_node_id: node_id
            .ok_or_else(|| CaptureError::Io("missing valid node_id in READY line".into()))?,
        stream_width: stream_width
            .ok_or_else(|| CaptureError::Io("missing valid stream_width in READY line".into()))?,
        stream_height: stream_height
            .ok_or_else(|| CaptureError::Io("missing valid stream_height in READY line".into()))?,
        used_restore_token: used_restore_token.ok_or_else(|| {
            CaptureError::Io("missing valid used_restore_token in READY line".into())
        })?,
        display_picker_shown: display_picker_shown.ok_or_else(|| {
            CaptureError::Io("missing valid display_picker_shown in READY line".into())
        })?,
        start_elapsed_ms,
        restore_token,
    })
}

/// Live Wayland ScreenCast + PipeWire [`FrameSource`] implementation.
pub struct WaylandPortalFrameSource {
    info: CaptureSourceInfo,
    active_backend: String,
    frame_size: usize,
    max_frames: Option<u64>,
    frames_emitted: u64,
    stopped: bool,
    start_instant: Instant,
    rotated_token: bool,
    stream_width: u32,
    stream_height: u32,
    child: Option<Child>,
    stdout: Option<ChildStdout>,
    stderr_thread: Option<JoinHandle<String>>,
}

impl std::fmt::Debug for WaylandPortalFrameSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaylandPortalFrameSource")
            .field("active_backend", &self.active_backend)
            .field("info", &self.info)
            .field("frames_emitted", &self.frames_emitted)
            .field("rotated_token", &self.rotated_token)
            .field("stopped", &self.stopped)
            .finish()
    }
}

impl WaylandPortalFrameSource {
    /// Connects to Wayland ScreenCast (preferring direct GNOME Mutter when configured, or
    /// `org.freedesktop.portal.ScreenCast`), starts a PipeWire capture stream, and persists or
    /// rotates any portal `restore_token` atomically via [`FileTokenStore`].
    pub fn connect(config: WaylandPortalCaptureConfig) -> Result<Self, CaptureError> {
        validate_profile(&config.profile)?;
        if config.source_types.is_empty() {
            return Err(CaptureError::InvalidConfig(
                "Wayland capture requires at least one PortalSourceType".into(),
            ));
        }
        let (_caps, gst_format) = build_wayland_gstreamer_caps(
            config.width,
            config.height,
            config.fps,
            config.pixel_format,
        )?;
        let frame_size = config
            .pixel_format
            .bytes_per_frame(config.width, config.height)
            .ok_or_else(|| CaptureError::InvalidConfig("invalid frame dimensions".into()))?;

        let mut token_store = FileTokenStore::new(&config.token_store_dir);
        let stored_token = token_store.load(&config.profile)?;

        if config.backend_preference == WaylandBackendPreference::XdgPortal
            && stored_token.is_none()
            && !config.allow_interactive
        {
            return Err(CaptureError::PermissionDenied(format!(
                "no persisted ScreenCast restore_token for profile `{}`; run interactively once with `--source wayland --wayland-backend portal` to grant permission",
                config.profile
            )));
        }

        let types_mask = config
            .source_types
            .iter()
            .fold(0u32, |acc, ty| acc | ty.as_u32());
        let timeout_secs = if config.start_timeout_secs == 0 {
            if config.allow_interactive {
                60
            } else {
                5
            }
        } else {
            config.start_timeout_secs
        };

        let mut cmd = Command::new("python3");
        cmd.args([
            "-u",
            "-c",
            WAYLAND_BRIDGE_SCRIPT,
            config.backend_preference.as_str(),
            &types_mask.to_string(),
            &config.cursor_mode.as_u32().to_string(),
            &mutter_cursor_mode(config.cursor_mode).to_string(),
            "2", // PersistMode::UntilRevoked
            &config.width.to_string(),
            &config.height.to_string(),
            &config.fps.to_string(),
            gst_format,
        ])
        .env(
            "QUICKMOTE_ALLOW_INTERACTIVE",
            if config.allow_interactive { "1" } else { "0" },
        )
        .env("QUICKMOTE_START_TIMEOUT_SECS", timeout_secs.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        if let Some(connector) = config.connector.as_deref() {
            cmd.env("QUICKMOTE_CONNECTOR", connector);
        }

        let mut child = cmd.spawn().map_err(|err| {
            CaptureError::BackendUnavailable(format!(
                "failed to spawn Wayland ScreenCast bridge (requires python3 + PyGObject Gio + gst-launch-1.0): {err}"
            ))
        })?;

        if let Some(mut stdin) = child.stdin.take() {
            if let Some(token) = stored_token.as_deref() {
                let _ = writeln!(stdin, "{token}");
            } else {
                let _ = writeln!(stdin);
            }
        }

        let stdout = child.stdout.take().ok_or_else(|| {
            CaptureError::Io("failed to acquire stdout pipe from Wayland capture bridge".into())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            CaptureError::Io("failed to acquire stderr pipe from Wayland capture bridge".into())
        })?;

        let (ready_tx, ready_rx): (mpsc::Sender<String>, Receiver<String>) = mpsc::channel();
        let stderr_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut all_logs = String::new();
            let mut sent_control = false;
            let mut line = String::new();

            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if !sent_control
                            && (trimmed.starts_with("READY ") || trimmed.starts_with("ERROR "))
                        {
                            let _ = ready_tx.send(trimmed.to_string());
                            sent_control = true;
                        } else if !trimmed.is_empty() {
                            all_logs.push_str(trimmed);
                            all_logs.push('\n');
                        }
                    }
                    Err(_) => break,
                }
            }

            if !sent_control {
                let fallback = all_logs.lines().last().unwrap_or("").trim().to_string();
                let _ = ready_tx.send(fallback);
            }

            all_logs
        });

        let wait_limit = Duration::from_secs(u64::from(timeout_secs).saturating_add(15));
        let control_line = match ready_rx.recv_timeout(wait_limit) {
            Ok(line) => line,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(CaptureError::BackendUnavailable(format!(
                    "timed out waiting for Wayland ScreenCast handshake after {}s",
                    wait_limit.as_secs()
                )));
            }
        };

        let ready = match parse_wayland_bridge_control_line(&control_line) {
            Ok(ready) => ready,
            Err(err) => {
                if matches!(err, CaptureError::RestoreTokenRejected(_)) {
                    let _ = token_store.clear(&config.profile);
                }
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(err);
            }
        };

        let mut rotated_token = false;
        if let Some(new_token) = ready.restore_token.as_deref() {
            let changed = stored_token.as_deref() != Some(new_token);
            if changed {
                token_store.save(&config.profile, new_token)?;
                rotated_token = stored_token.is_some();
            }
        }

        let is_virtual_only =
            config.source_types.len() == 1 && config.source_types[0] == PortalSourceType::Virtual;
        let kind = if is_virtual_only {
            CaptureSourceKind::HeadlessVirtual
        } else {
            CaptureSourceKind::WaylandPortalPipeWire
        };

        let info = CaptureSourceInfo {
            kind,
            width: config.width,
            height: config.height,
            fps: config.fps,
            pixel_format: config.pixel_format,
            display_id: format!(
                "{}:pipewire-node-{} ({}x{})",
                ready.backend, ready.pipewire_node_id, ready.stream_width, ready.stream_height
            ),
            used_restore_token: ready.used_restore_token,
            display_picker_shown: ready.display_picker_shown,
        };

        Ok(Self {
            info,
            active_backend: ready.backend,
            frame_size,
            max_frames: config.max_frames,
            frames_emitted: 0,
            stopped: false,
            start_instant: Instant::now(),
            rotated_token,
            stream_width: ready.stream_width,
            stream_height: ready.stream_height,
            child: Some(child),
            stdout: Some(stdout),
            stderr_thread: Some(stderr_thread),
        })
    }

    /// Returns the active Wayland D-Bus backend (`"mutter-screencast"` or `"xdg-desktop-portal"`).
    #[must_use]
    pub fn active_backend(&self) -> &str {
        &self.active_backend
    }

    /// Returns whether the portal issued a rotated `restore_token` that replaced the stored token.
    #[must_use]
    pub const fn rotated_token(&self) -> bool {
        self.rotated_token
    }

    /// Returns the native stream resolution reported by the compositor or portal prior to scaling.
    #[must_use]
    pub const fn native_stream_dimensions(&self) -> (u32, u32) {
        (self.stream_width, self.stream_height)
    }

    fn shutdown_child(&mut self) {
        drop(self.stdout.take());
        if let Some(mut child) = self.child.take() {
            // Closing stdout stops GStreamer fdsink so the bridge can close/stop the session cleanly.
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl FrameSource for WaylandPortalFrameSource {
    fn source_info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        if let Some(limit) = self.max_frames {
            if self.frames_emitted >= limit {
                self.stop();
                return Err(CaptureError::EndOfStream);
            }
        }

        let Some(stdout) = self.stdout.as_mut() else {
            self.stopped = true;
            return Err(CaptureError::EndOfStream);
        };

        let capture_start_us =
            u64::try_from(self.start_instant.elapsed().as_micros()).unwrap_or(u64::MAX);
        let mut buf = vec![0u8; self.frame_size];
        if let Err(err) = stdout.read_exact(&mut buf) {
            self.stopped = true;
            let detail = self
                .stderr_thread
                .take()
                .and_then(|h| h.join().ok())
                .unwrap_or_default();
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if err.kind() == std::io::ErrorKind::UnexpectedEof && self.frames_emitted > 0 {
                return Err(CaptureError::EndOfStream);
            }
            let extra = detail
                .lines()
                .filter(|line| !line.starts_with("READY "))
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(CaptureError::Io(if extra.is_empty() {
                format!(
                    "failed reading PipeWire frame {}: {err}",
                    self.frames_emitted
                )
            } else {
                format!(
                    "failed reading PipeWire frame {}: {err} ({extra})",
                    self.frames_emitted
                )
            }));
        }
        let capture_done_us =
            u64::try_from(self.start_instant.elapsed().as_micros()).unwrap_or(u64::MAX);

        let sequence = self.frames_emitted;
        self.frames_emitted = self.frames_emitted.saturating_add(1);

        Ok(CapturedFrame {
            sequence,
            width: self.info.width,
            height: self.info.height,
            pixel_format: self.info.pixel_format,
            capture_start_us,
            capture_done_us,
            data: buf,
        })
    }

    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.shutdown_child();
        }
    }
}

impl Drop for WaylandPortalFrameSource {
    fn drop(&mut self) {
        self.shutdown_child();
    }
}

#[cfg(test)]
mod tests {
    use super::WAYLAND_BRIDGE_SCRIPT;

    #[test]
    fn wayland_bridge_script_includes_leaky_queue_before_unsynced_fdsink() {
        let queue_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"queue\"")
            .expect("bridge script must include queue element");
        let leaky_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"leaky=downstream\"")
            .expect("bridge script must set leaky=downstream");
        let max_buffers_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"max-size-buffers=1\"")
            .expect("bridge script must cap queue to 1 buffer");
        let max_bytes_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"max-size-bytes=0\"")
            .expect("bridge script must disable byte queue limit");
        let max_time_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"max-size-time=0\"")
            .expect("bridge script must disable time queue limit");
        let fdsink_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"fdsink\"")
            .expect("bridge script must include fdsink");
        let sync_false_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"sync=false\"")
            .expect("bridge script must set sync=false on fdsink");

        assert!(queue_idx < leaky_idx);
        assert!(leaky_idx < max_buffers_idx);
        assert!(max_buffers_idx < max_bytes_idx);
        assert!(max_bytes_idx < max_time_idx);
        assert!(max_time_idx < fdsink_idx);
        assert!(fdsink_idx < sync_false_idx);
    }

    #[test]
    fn wayland_bridge_script_enables_multithreaded_videoconvert() {
        let videoconvert_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"videoconvert\"")
            .expect("bridge script must include videoconvert element");
        let threads_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"n-threads=4\"")
            .expect("bridge script must configure videoconvert with n-threads=4");
        let videoscale_idx = WAYLAND_BRIDGE_SCRIPT
            .find("\"videoscale\"")
            .expect("bridge script must include videoscale element");

        assert!(videoconvert_idx < threads_idx);
        assert!(threads_idx < videoscale_idx);
    }
}
