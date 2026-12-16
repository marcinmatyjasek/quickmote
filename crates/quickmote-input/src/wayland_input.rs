//! Live Linux Wayland RemoteDesktop host input injector.
//!
//! Supports two Wayland D-Bus input injection backends behind [`InputInjector`]:
//! - **Direct GNOME Mutter (`org.gnome.Mutter.RemoteDesktop`):** Direct session setup without an
//!   interactive portal consent dialog on unsandboxed GNOME Wayland hosts.
//! - **XDG Desktop Portal (`org.freedesktop.portal.RemoteDesktop`):** Cross-compositor portal
//!   session with `persist_mode = 2` and atomic `0600` `restore_token` persistence via
//!   [`quickmote_capture::FileTokenStore`].
//!
//! On non-Linux hosts, [`WaylandRemoteDesktopInjector::connect`] immediately returns
//! [`InputError::UnsupportedPlatform`] without spawning any child process.

#[cfg(target_os = "linux")]
use std::collections::{BTreeSet, HashSet};
#[cfg(target_os = "linux")]
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Child, ChildStdin, Command, Stdio};
#[cfg(target_os = "linux")]
use std::thread::{self, JoinHandle};

use quickmote_capture::{default_restore_token_dir, DEFAULT_PORTAL_PROFILE};
#[cfg(target_os = "linux")]
use quickmote_capture::{FileTokenStore, RestoreTokenStore};
use quickmote_protocol::{ButtonState, KeyState, ModifierFlags, MouseButton, TouchpadContact};

use crate::error::InputError;
use crate::injector::{InputBackendKind, InputInjector};
use crate::keymap::{char_to_xkb_keysym, evdev};
use crate::uinput_touchpad::UinputTouchpad;

/// Preferred Wayland RemoteDesktop D-Bus backend strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WaylandInputBackendPreference {
    /// Try direct GNOME `org.gnome.Mutter.RemoteDesktop` first, falling back to
    /// `org.freedesktop.portal.RemoteDesktop` when Mutter is unavailable.
    #[default]
    Auto,
    /// Require direct GNOME `org.gnome.Mutter.RemoteDesktop`.
    MutterDirect,
    /// Require `org.freedesktop.portal.RemoteDesktop` with `restore_token` persistence.
    XdgPortal,
}

impl WaylandInputBackendPreference {
    /// Returns the canonical lowercase CLI/wire identifier for this backend preference.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::MutterDirect => "mutter",
            Self::XdgPortal => "portal",
        }
    }
}

/// Configuration for establishing a live [`WaylandRemoteDesktopInjector`] session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandInputConfig {
    /// Preferred Wayland RemoteDesktop backend (`Auto`, `MutterDirect`, or `XdgPortal`).
    pub backend_preference: WaylandInputBackendPreference,
    /// Target remote display width in pixels for normalized pointer mapping.
    pub display_width: u32,
    /// Target remote display height in pixels for normalized pointer mapping.
    pub display_height: u32,
    /// Logical token store profile name used for portal `restore_token` persistence.
    pub profile: String,
    /// Directory storing atomic `0600` portal restore token files.
    pub token_store_dir: PathBuf,
    /// Whether an interactive portal consent dialog is allowed when no stored token is present.
    pub allow_interactive: bool,
    /// Timeout in seconds while waiting for the Wayland RemoteDesktop session handshake.
    pub start_timeout_secs: u64,
}

impl WaylandInputConfig {
    /// Creates a [`WaylandInputConfig`] for a `display_width x display_height` display using
    /// Quickmote's default restore-token directory and profile.
    #[must_use]
    pub fn new(display_width: u32, display_height: u32) -> Self {
        let token_store_dir = default_restore_token_dir()
            .unwrap_or_else(|_| PathBuf::from(".quickmote-restore-tokens"));
        Self {
            backend_preference: WaylandInputBackendPreference::Auto,
            display_width,
            display_height,
            profile: format!("{DEFAULT_PORTAL_PROFILE}-input"),
            token_store_dir,
            allow_interactive: false,
            start_timeout_secs: 15,
        }
    }
}

/// Maps a normalized `0..=65535` coordinate onto pixel space `0.0..=(extent - 1)`.
///
/// Returns `0.0` if `extent <= 1`.
#[must_use]
pub fn normalized_to_pixel(norm: u16, extent: u32) -> f64 {
    if extent <= 1 {
        return 0.0;
    }
    (f64::from(norm) / f64::from(u16::MAX)) * f64::from(extent - 1)
}

/// Line-oriented command sent over stdin to the Python `gi` Wayland RemoteDesktop bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeCommand {
    /// Absolute pointer move in normalized `0..=65535` coordinates.
    Move {
        /// Normalized horizontal coordinate.
        x_norm: u16,
        /// Normalized vertical coordinate.
        y_norm: u16,
    },
    /// Mouse button press or release at the given normalized coordinates.
    Button {
        /// Mouse button identifier.
        button: MouseButton,
        /// Button press or release transition.
        state: ButtonState,
        /// Normalized horizontal coordinate.
        x_norm: u16,
        /// Normalized vertical coordinate.
        y_norm: u16,
    },
    /// Scroll wheel or trackpad delta in 1/120th detent increments.
    Scroll {
        /// Horizontal scroll delta.
        dx_120: i32,
        /// Vertical scroll delta.
        dy_120: i32,
    },
    /// Physical Linux evdev keyboard transition.
    Key {
        /// Linux evdev keycode.
        evdev_code: u16,
        /// Key press, release, or auto-repeat state.
        state: KeyState,
    },
    /// Direct XKB keysym transition (used for composed Unicode and Polish diacritics).
    Keysym {
        /// XKB keysym value.
        keysym: u32,
        /// Key press, release, or auto-repeat state.
        state: KeyState,
    },
    /// Release all currently pressed keys and buttons.
    ReleaseAll,
    /// Gracefully close the bridge process and RemoteDesktop session.
    Quit,
}

const fn key_state_wire(state: KeyState) -> u8 {
    match state {
        KeyState::Released => 0,
        KeyState::Pressed | KeyState::Repeat => 1,
    }
}

/// Formats a [`BridgeCommand`] into a single sanitized protocol line (without trailing newline)
/// suitable for writing to the Python `gi` RemoteDesktop bridge stdin.
#[must_use]
pub fn format_bridge_command(
    cmd: &BridgeCommand,
    display_width: u32,
    display_height: u32,
) -> String {
    match *cmd {
        BridgeCommand::Move { x_norm, y_norm } => {
            let x_px = normalized_to_pixel(x_norm, display_width);
            let y_px = normalized_to_pixel(y_norm, display_height);
            format!("MOVE {x_px:.3} {y_px:.3}")
        }
        BridgeCommand::Button {
            button,
            state,
            x_norm,
            y_norm,
        } => {
            let x_px = normalized_to_pixel(x_norm, display_width);
            let y_px = normalized_to_pixel(y_norm, display_height);
            let pressed = u8::from(state.is_pressed());
            format!(
                "BUTTON {} {pressed} {x_px:.3} {y_px:.3}",
                button.linux_evdev_code()
            )
        }
        BridgeCommand::Scroll { dx_120, dy_120 } => format!("SCROLL {dx_120} {dy_120}"),
        BridgeCommand::Key { evdev_code, state } => {
            format!("KEY {evdev_code} {}", key_state_wire(state))
        }
        BridgeCommand::Keysym { keysym, state } => {
            format!("KEYSYM {keysym} {}", key_state_wire(state))
        }
        BridgeCommand::ReleaseAll => "RELEASE_ALL".to_owned(),
        BridgeCommand::Quit => "QUIT".to_owned(),
    }
}

/// Converts a UTF-8 string into a safe sequence of [`BridgeCommand`] entries, neutralizing
/// control characters and newlines so arbitrary text can never inject bridge protocol commands.
///
/// Printable characters (including all 18 Polish diacritics) are emitted as `Keysym` press +
/// release pairs using [`char_to_xkb_keysym`]. Newlines (`\n`) and tabs (`\t`) are mapped to
/// physical `KEY_ENTER` and `KEY_TAB` events, while `\r`, `\0`, and other C0/C1 control
/// characters are skipped.
#[must_use]
pub fn unicode_text_to_bridge_commands(text: &str) -> Vec<BridgeCommand> {
    let mut cmds = Vec::with_capacity(text.chars().count() * 2);
    for ch in text.chars() {
        match ch {
            '\n' => {
                cmds.push(BridgeCommand::Key {
                    evdev_code: evdev::KEY_ENTER,
                    state: KeyState::Pressed,
                });
                cmds.push(BridgeCommand::Key {
                    evdev_code: evdev::KEY_ENTER,
                    state: KeyState::Released,
                });
            }
            '\t' => {
                cmds.push(BridgeCommand::Key {
                    evdev_code: evdev::KEY_TAB,
                    state: KeyState::Pressed,
                });
                cmds.push(BridgeCommand::Key {
                    evdev_code: evdev::KEY_TAB,
                    state: KeyState::Released,
                });
            }
            c if c.is_control() => {}
            c => {
                let keysym = char_to_xkb_keysym(c);
                cmds.push(BridgeCommand::Keysym {
                    keysym,
                    state: KeyState::Pressed,
                });
                cmds.push(BridgeCommand::Keysym {
                    keysym,
                    state: KeyState::Released,
                });
            }
        }
    }
    cmds
}

/// Handshake metadata emitted by the Python Wayland RemoteDesktop bridge once ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeReadyInfo {
    /// Active RemoteDesktop backend selected by the bridge.
    pub backend: InputBackendKind,
    /// Whether an existing portal `restore_token` was passed to `SelectDevices`.
    pub used_restore_token: bool,
    /// Optional newly issued or rotated portal `restore_token` to persist atomically.
    pub restore_token: Option<String>,
}

/// Parses an `ERROR code=<code> msg=<message>` control line emitted by the bridge.
///
/// Returns `None` if `line` does not start with `ERROR `.
#[must_use]
pub fn parse_bridge_error_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("ERROR ")?;
    if let Some(after_code) = rest.strip_prefix("code=") {
        if let Some((code, msg)) = after_code.split_once(" msg=") {
            return Some((code.trim().to_owned(), msg.trim().to_owned()));
        }
        return Some((after_code.trim().to_owned(), String::new()));
    }
    Some(("backend_unavailable".to_owned(), rest.trim().to_owned()))
}

/// Parses a `READY ...` or `ERROR ...` handshake line emitted by the Wayland input bridge.
///
/// # Errors
///
/// Returns a typed [`InputError`] if the line is an `ERROR` response, malformed, missing
/// required fields, or identifies an unknown backend.
pub fn parse_bridge_ready_line(line: &str) -> Result<BridgeReadyInfo, InputError> {
    if let Some((code, msg)) = parse_bridge_error_line(line) {
        return Err(map_bridge_error(&code, msg));
    }

    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix("READY ") else {
        return Err(InputError::BackendUnavailable(format!(
            "unexpected Wayland input bridge handshake line: '{trimmed}'"
        )));
    };

    let mut backend: Option<InputBackendKind> = None;
    let mut used_restore_token = false;
    let mut restore_token: Option<String> = None;

    for token in rest.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            continue;
        };
        match key {
            "backend" => {
                backend = match value {
                    "mutter-remote-desktop" | "mutter" => {
                        Some(InputBackendKind::MutterRemoteDesktop)
                    }
                    "xdg-remote-desktop-portal" | "portal" => {
                        Some(InputBackendKind::XdgRemoteDesktopPortal)
                    }
                    other => {
                        return Err(InputError::BackendUnavailable(format!(
                            "unknown Wayland input backend '{other}'"
                        )));
                    }
                };
            }
            "used_restore_token" => {
                used_restore_token = match value {
                    "true" => true,
                    "false" => false,
                    other => {
                        return Err(InputError::InvalidArgument(format!(
                            "invalid used_restore_token boolean '{other}'"
                        )));
                    }
                };
            }
            "restore_token" if !value.is_empty() => {
                restore_token = Some(value.to_owned());
            }
            _ => {}
        }
    }

    let backend = backend.ok_or_else(|| {
        InputError::BackendUnavailable(
            "Wayland input bridge READY line is missing required 'backend' field".to_owned(),
        )
    })?;

    Ok(BridgeReadyInfo {
        backend,
        used_restore_token,
        restore_token,
    })
}

fn map_bridge_error(code: &str, msg: String) -> InputError {
    match code {
        "unsupported_platform" => InputError::UnsupportedPlatform(msg),
        "permission_denied" => InputError::PermissionDenied(msg),
        "invalid_config" | "invalid_argument" => InputError::InvalidArgument(msg),
        "injection_failed" => InputError::InjectionFailed(msg),
        _ => InputError::BackendUnavailable(msg),
    }
}

/// Returns the embedded Python `gi` Wayland RemoteDesktop D-Bus bridge script.
#[must_use]
pub const fn wayland_bridge_script() -> &'static str {
    WAYLAND_INPUT_BRIDGE_SCRIPT
}

const WAYLAND_INPUT_BRIDGE_SCRIPT: &str = r#"
import os
import select
import signal
import sys
import time
import gi

gi.require_version("Gio", "2.0")
gi.require_version("GLib", "2.0")
from gi.repository import Gio, GLib

MUTTER_RD_BUS = "org.gnome.Mutter.RemoteDesktop"
MUTTER_RD_PATH = "/org/gnome/Mutter/RemoteDesktop"
MUTTER_RD_SESSION_IFACE = "org.gnome.Mutter.RemoteDesktop.Session"
MUTTER_SC_BUS = "org.gnome.Mutter.ScreenCast"
MUTTER_SC_PATH = "/org/gnome/Mutter/ScreenCast"
MUTTER_SC_SESSION_IFACE = "org.gnome.Mutter.ScreenCast.Session"
MUTTER_DC_BUS = "org.gnome.Mutter.DisplayConfig"
MUTTER_DC_PATH = "/org/gnome/Mutter/DisplayConfig"

PORTAL_BUS = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
PORTAL_RD_IFACE = "org.freedesktop.portal.RemoteDesktop"
PORTAL_SC_IFACE = "org.freedesktop.portal.ScreenCast"
PORTAL_REQUEST_IFACE = "org.freedesktop.portal.Request"
PORTAL_SESSION_IFACE = "org.freedesktop.portal.Session"


def emit_error(code, message):
    clean = str(message).replace("\n", " ").replace("\r", " ").strip()
    sys.stdout.write(f"ERROR code={code} msg={clean}\n")
    sys.stdout.flush()


def resolve_primary_monitor(bus):
    try:
        state = bus.call_sync(
            MUTTER_DC_BUS,
            MUTTER_DC_PATH,
            MUTTER_DC_BUS,
            "GetCurrentState",
            None,
            None,
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        ).unpack()
        monitors = state[1]
        logical_monitors = state[2] if len(state) > 2 else []

        def find_mode_size(connector_name):
            for mon in monitors:
                if not mon or not mon[0] or mon[0][0] != connector_name:
                    continue
                for mode in mon[1]:
                    props = mode[6] if len(mode) > 6 and isinstance(mode[6], dict) else {}
                    if props.get("is-current"):
                        return (float(mode[1]), float(mode[2]))
                if mon[1]:
                    return (float(mon[1][0][1]), float(mon[1][0][2]))
            return None

        for lm in logical_monitors:
            # (x, y, scale, transform, primary, monitors_list, props)
            if len(lm) >= 6 and bool(lm[4]) and lm[5]:
                connector = lm[5][0][0]
                scale = float(lm[2]) if lm[2] and float(lm[2]) > 0.0 else 1.0
                phys = find_mode_size(connector)
                if phys:
                    return (connector, phys[0] / scale, phys[1] / scale, phys[0], phys[1])
                return (connector, None, None, None, None)
        if monitors and monitors[0] and monitors[0][0]:
            connector = monitors[0][0][0]
            phys = find_mode_size(connector)
            if phys:
                return (connector, phys[0], phys[1], phys[0], phys[1])
            return (connector, None, None, None, None)
    except Exception:
        return (None, None, None, None, None)
    return (None, None, None, None, None)


class MutterBackend:
    def __init__(self, bus, coord_w, coord_h):
        self.bus = bus
        self.coord_w = max(1.0, float(coord_w))
        self.coord_h = max(1.0, float(coord_h))
        self.stream_w = self.coord_w
        self.stream_h = self.coord_h
        self.session_path = None
        self.sc_session_path = None
        self.stream_path = None
        self.abs_stream_id = None
        self.last_x = 0.0
        self.last_y = 0.0
        self.has_pos = False
        self.pressed_buttons = set()
        self.pressed_keys = set()
        self.pressed_keysyms = set()
        self.scroll_acc_x = 0
        self.scroll_acc_y = 0

    def _attach_screencast_stream(self):
        try:
            prop = self.bus.call_sync(
                MUTTER_RD_BUS,
                self.session_path,
                "org.freedesktop.DBus.Properties",
                "Get",
                GLib.Variant("(ss)", (MUTTER_RD_SESSION_IFACE, "SessionId")),
                GLib.VariantType("(v)"),
                Gio.DBusCallFlags.NONE,
                3000,
                None,
            )
            session_id = prop.unpack()[0]
            sc_reply = self.bus.call_sync(
                MUTTER_SC_BUS,
                MUTTER_SC_PATH,
                MUTTER_SC_BUS,
                "CreateSession",
                GLib.Variant("(a{sv})", ({"remote-desktop-session-id": GLib.Variant("s", session_id)},)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                3000,
                None,
            )
            self.sc_session_path = sc_reply.unpack()[0]
            connector, logical_w, logical_h, phys_w, phys_h = resolve_primary_monitor(self.bus)
            if logical_w and logical_h:
                self.stream_w = logical_w
                self.stream_h = logical_h
            elif phys_w and phys_h:
                self.stream_w = phys_w
                self.stream_h = phys_h
            if connector:
                stream_reply = self.bus.call_sync(
                    MUTTER_SC_BUS,
                    self.sc_session_path,
                    MUTTER_SC_SESSION_IFACE,
                    "RecordMonitor",
                    GLib.Variant("(sa{sv})", (connector, {"cursor-mode": GLib.Variant("u", 0)})),
                    GLib.VariantType("(o)"),
                    Gio.DBusCallFlags.NONE,
                    3000,
                    None,
                )
                self.stream_path = stream_reply.unpack()[0]
        except Exception as exc:
            sys.stderr.write(f"WARN mutter-abs-stream: {exc}\n")
            sys.stderr.flush()
            self.stream_path = None

    def _resolve_stream_abs_params(self):
        if not self.stream_path:
            return
        mapping_id = None
        try:
            params_reply = self.bus.call_sync(
                MUTTER_SC_BUS,
                self.stream_path,
                "org.freedesktop.DBus.Properties",
                "Get",
                GLib.Variant("(ss)", ("org.gnome.Mutter.ScreenCast.Stream", "Parameters")),
                GLib.VariantType("(v)"),
                Gio.DBusCallFlags.NONE,
                3000,
                None,
            )
            params = params_reply.unpack()[0]
            if isinstance(params, dict):
                size = params.get("size")
                if size and len(size) == 2 and size[0] > 0 and size[1] > 0:
                    self.stream_w = float(size[0])
                    self.stream_h = float(size[1])
                mid = params.get("mapping-id")
                if isinstance(mid, str) and mid:
                    mapping_id = mid
        except Exception as exc:
            sys.stderr.write(f"WARN mutter-stream-params: {exc}\n")
            sys.stderr.flush()

        # Probe NotifyPointerMotionAbsolute once to pick the accepted stream identifier
        # (stream object path vs mapping-id) cleanly across GNOME Mutter versions.
        candidates = []
        if self.stream_path:
            candidates.append(self.stream_path)
        if mapping_id and mapping_id not in candidates:
            candidates.append(mapping_id)

        for candidate in candidates:
            try:
                self._call(
                    "NotifyPointerMotionAbsolute",
                    GLib.Variant("(sdd)", (candidate, self.stream_w * 0.5, self.stream_h * 0.5)),
                )
                self.abs_stream_id = candidate
                sys.stderr.write(
                    f"INFO mutter-abs active stream_size={int(self.stream_w)}x{int(self.stream_h)} "
                    f"coord_size={int(self.coord_w)}x{int(self.coord_h)}\n"
                )
                sys.stderr.flush()
                return
            except Exception as exc:
                sys.stderr.write(f"WARN mutter-abs-probe: {exc}\n")
                sys.stderr.flush()

        self.abs_stream_id = None

    def _scale_xy(self, x, y):
        nx = max(0.0, min(1.0, float(x) / max(1.0, self.coord_w - 1.0)))
        ny = max(0.0, min(1.0, float(y) / max(1.0, self.coord_h - 1.0)))
        return (nx * max(1.0, self.stream_w - 1.0), ny * max(1.0, self.stream_h - 1.0))

    def start(self):
        reply = self.bus.call_sync(
            MUTTER_RD_BUS,
            MUTTER_RD_PATH,
            MUTTER_RD_BUS,
            "CreateSession",
            None,
            GLib.VariantType("(o)"),
            Gio.DBusCallFlags.NONE,
            5000,
            None,
        )
        self.session_path = reply.unpack()[0]
        self._attach_screencast_stream()
        self.bus.call_sync(
            MUTTER_RD_BUS,
            self.session_path,
            MUTTER_RD_SESSION_IFACE,
            "Start",
            None,
            None,
            Gio.DBusCallFlags.NONE,
            5000,
            None,
        )
        self._resolve_stream_abs_params()
        return "READY backend=mutter-remote-desktop used_restore_token=false restore_token="

    def _call(self, method, variant):
        self.bus.call_sync(
            MUTTER_RD_BUS,
            self.session_path,
            MUTTER_RD_SESSION_IFACE,
            method,
            variant,
            None,
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        )

    def _call_async(self, method, variant):
        msg = Gio.DBusMessage.new_method_call(
            MUTTER_RD_BUS,
            self.session_path,
            MUTTER_RD_SESSION_IFACE,
            method,
        )
        msg.set_flags(Gio.DBusMessageFlags.NO_REPLY_EXPECTED)
        if variant is not None:
            msg.set_body(variant)
        self.bus.send_message(msg, Gio.DBusSendMessageFlags.NONE)

    def move(self, x, y):
        sx, sy = self._scale_xy(x, y)
        if self.abs_stream_id:
            self.last_x, self.last_y = sx, sy
            self.has_pos = True
            self._call_async(
                "NotifyPointerMotionAbsolute",
                GLib.Variant("(sdd)", (self.abs_stream_id, float(sx), float(sy))),
            )
            return
        if not self.has_pos:
            # Home cursor to top-left origin when absolute stream binding is unavailable.
            self._call_async("NotifyPointerMotionRelative", GLib.Variant("(dd)", (-16384.0, -16384.0)))
            dx, dy = sx, sy
            self.has_pos = True
        else:
            dx = sx - self.last_x
            dy = sy - self.last_y
        self.last_x, self.last_y = sx, sy
        self._call_async("NotifyPointerMotionRelative", GLib.Variant("(dd)", (float(dx), float(dy))))

    def button(self, code, pressed, x, y):
        self.move(x, y)
        is_pressed = bool(pressed)
        if is_pressed:
            self.pressed_buttons.add(code)
        else:
            self.pressed_buttons.discard(code)
        self._call_async("NotifyPointerButton", GLib.Variant("(ib)", (int(code), is_pressed)))

    def scroll(self, dx_120, dy_120):
        # AppKit scrollingDeltaY is positive-up; Wayland vertical axis (0) is positive-down.
        # Use NotifyPointerAxisDiscrete with a 1/120th accumulator so both discrete mouse wheels
        # and smooth macOS trackpad gestures scroll reliably across all Wayland/XWayland browsers.
        step_unit = 60
        if dy_120 != 0:
            delta_y = -int(dy_120)
            if (self.scroll_acc_y > 0 and delta_y < 0) or (self.scroll_acc_y < 0 and delta_y > 0):
                self.scroll_acc_y = 0
            self.scroll_acc_y += delta_y
            steps_y = int(self.scroll_acc_y / step_unit)
            if steps_y != 0:
                self.scroll_acc_y -= steps_y * step_unit
                self._call_async("NotifyPointerAxisDiscrete", GLib.Variant("(ui)", (0, int(steps_y))))
        if dx_120 != 0:
            delta_x = -int(dx_120)
            if (self.scroll_acc_x > 0 and delta_x < 0) or (self.scroll_acc_x < 0 and delta_x > 0):
                self.scroll_acc_x = 0
            self.scroll_acc_x += delta_x
            steps_x = int(self.scroll_acc_x / step_unit)
            if steps_x != 0:
                self.scroll_acc_x -= steps_x * step_unit
                self._call_async("NotifyPointerAxisDiscrete", GLib.Variant("(ui)", (1, int(steps_x))))

    def key(self, evdev_code, pressed):
        is_pressed = bool(pressed)
        if is_pressed:
            self.pressed_keys.add(evdev_code)
        else:
            self.pressed_keys.discard(evdev_code)
        self._call_async("NotifyKeyboardKeycode", GLib.Variant("(ub)", (int(evdev_code), is_pressed)))

    def keysym(self, sym, pressed):
        is_pressed = bool(pressed)
        if is_pressed:
            self.pressed_keysyms.add(sym)
        else:
            self.pressed_keysyms.discard(sym)
        self._call_async("NotifyKeyboardKeysym", GLib.Variant("(ub)", (int(sym), is_pressed)))

    def release_all(self):
        for code in list(self.pressed_buttons):
            try:
                self._call("NotifyPointerButton", GLib.Variant("(ib)", (int(code), False)))
            except Exception:
                pass
        self.pressed_buttons.clear()
        for code in list(self.pressed_keys):
            try:
                self._call("NotifyKeyboardKeycode", GLib.Variant("(ub)", (int(code), False)))
            except Exception:
                pass
        self.pressed_keys.clear()
        for sym in list(self.pressed_keysyms):
            try:
                self._call("NotifyKeyboardKeysym", GLib.Variant("(ub)", (int(sym), False)))
            except Exception:
                pass
        self.pressed_keysyms.clear()

    def stop(self):
        self.release_all()
        if self.sc_session_path:
            try:
                self.bus.call_sync(
                    MUTTER_SC_BUS,
                    self.sc_session_path,
                    MUTTER_SC_SESSION_IFACE,
                    "Stop",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    3000,
                    None,
                )
            except Exception:
                pass
            self.sc_session_path = None
            self.stream_path = None
        if self.session_path:
            try:
                self._call("Stop", None)
            except Exception:
                pass
            self.session_path = None


class PortalBackend:
    def __init__(self, bus, allow_interactive, start_timeout_secs, existing_token, coord_w, coord_h):
        self.bus = bus
        self.allow_interactive = allow_interactive
        self.start_timeout_secs = start_timeout_secs
        self.existing_token = existing_token
        self.coord_w = max(1.0, float(coord_w))
        self.coord_h = max(1.0, float(coord_h))
        self.stream_w = self.coord_w
        self.stream_h = self.coord_h
        self.session_handle = None
        self.stream_node_id = None
        self.last_x = 0.0
        self.last_y = 0.0
        self.has_pos = False
        self.pressed_buttons = set()
        self.pressed_keys = set()
        self.pressed_keysyms = set()
        self.scroll_acc_x = 0
        self.scroll_acc_y = 0
        self.req_seq = 0

    def _sender_part(self):
        return self.bus.get_unique_name().lstrip(":").replace(".", "_")

    def _portal_request(self, method, variant_sig, args_tuple, timeout_secs, iface=PORTAL_RD_IFACE):
        self.req_seq += 1
        token = f"quickmote_in_{os.getpid()}_{self.req_seq}"
        expected_path = f"/org/freedesktop/portal/desktop/request/{self._sender_part()}/{token}"
        loop = GLib.MainLoop()
        result = {"done": False, "code": 2, "results": {}}

        def on_response(_conn, _sender, _path, _iface, _signal, params):
            code, res_dict = params.unpack()
            result["done"] = True
            result["code"] = int(code)
            result["results"] = res_dict or {}
            loop.quit()

        sub_id = self.bus.signal_subscribe(
            PORTAL_BUS,
            PORTAL_REQUEST_IFACE,
            "Response",
            expected_path,
            None,
            Gio.DBusSignalFlags.NO_MATCH_RULE,
            on_response,
        )
        timed_out = [False]

        def on_timeout():
            timed_out[0] = True
            loop.quit()
            return False

        timeout_id = GLib.timeout_add_seconds(max(1, int(timeout_secs)), on_timeout)
        try:
            args_list = list(args_tuple)
            opts = dict(args_list[-1])
            opts["handle_token"] = GLib.Variant("s", token)
            args_list[-1] = opts
            self.bus.call_sync(
                PORTAL_BUS,
                PORTAL_PATH,
                iface,
                method,
                GLib.Variant(variant_sig, tuple(args_list)),
                GLib.VariantType("(o)"),
                Gio.DBusCallFlags.NONE,
                10000,
                None,
            )
            loop.run()
        finally:
            if not timed_out[0]:
                GLib.source_remove(timeout_id)
            self.bus.signal_unsubscribe(sub_id)
        return result, timed_out[0]

    def start(self):
        if not self.existing_token and not self.allow_interactive:
            raise PermissionError(
                "xdg-desktop-portal RemoteDesktop requires a persisted restore_token or interactive consent"
            )
        session_token = f"quickmote_rd_sess_{os.getpid()}"
        res, timed_out = self._portal_request(
            "CreateSession",
            "(a{sv})",
            ({"session_handle_token": GLib.Variant("s", session_token)},),
            10,
        )
        if timed_out or not res["done"] or res["code"] != 0:
            raise RuntimeError(f"portal RemoteDesktop.CreateSession failed (code={res['code']})")
        self.session_handle = res["results"].get("session_handle")
        if not self.session_handle:
            raise RuntimeError("portal RemoteDesktop.CreateSession returned no session_handle")

        select_opts = {
            "types": GLib.Variant("u", 3),  # keyboard (1) | pointer (2)
            "persist_mode": GLib.Variant("u", 2),
        }
        used_token = bool(self.existing_token)
        if self.existing_token:
            select_opts["restore_token"] = GLib.Variant("s", self.existing_token)

        res, timed_out = self._portal_request(
            "SelectDevices",
            "(oa{sv})",
            (self.session_handle, select_opts),
            10,
        )
        if timed_out or not res["done"] or res["code"] != 0:
            raise RuntimeError(f"portal RemoteDesktop.SelectDevices failed (code={res['code']})")

        try:
            self._portal_request(
                "SelectSources",
                "(oa{sv})",
                (self.session_handle, {"types": GLib.Variant("u", 1), "multiple": GLib.Variant("b", False)}),
                10,
                iface=PORTAL_SC_IFACE,
            )
        except Exception:
            pass

        res, timed_out = self._portal_request(
            "Start",
            "(osa{sv})",
            (self.session_handle, "", {}),
            self.start_timeout_secs,
        )
        if timed_out:
            raise PermissionError("portal RemoteDesktop.Start timed out waiting for user approval")
        if not res["done"] or res["code"] == 1:
            raise PermissionError("portal RemoteDesktop.Start was cancelled by user")
        if res["code"] != 0:
            raise RuntimeError(f"portal RemoteDesktop.Start failed (code={res['code']})")

        streams = res["results"].get("streams") or []
        if streams and len(streams[0]) >= 1:
            self.stream_node_id = int(streams[0][0])
            if len(streams[0]) >= 2 and isinstance(streams[0][1], dict):
                size = streams[0][1].get("size")
                if size and len(size) == 2 and size[0] > 0 and size[1] > 0:
                    self.stream_w = float(size[0])
                    self.stream_h = float(size[1])

        new_token = res["results"].get("restore_token") or ""
        return (
            f"READY backend=xdg-remote-desktop-portal "
            f"used_restore_token={'true' if used_token else 'false'} "
            f"restore_token={new_token}"
        )

    def _call(self, method, variant):
        self.bus.call_sync(
            PORTAL_BUS,
            PORTAL_PATH,
            PORTAL_RD_IFACE,
            method,
            variant,
            None,
            Gio.DBusCallFlags.NONE,
            3000,
            None,
        )

    def _call_async(self, method, variant):
        msg = Gio.DBusMessage.new_method_call(
            PORTAL_BUS,
            PORTAL_PATH,
            PORTAL_RD_IFACE,
            method,
        )
        msg.set_flags(Gio.DBusMessageFlags.NO_REPLY_EXPECTED)
        if variant is not None:
            msg.set_body(variant)
        self.bus.send_message(msg, Gio.DBusSendMessageFlags.NONE)

    def _scale_xy(self, x, y):
        nx = max(0.0, min(1.0, float(x) / max(1.0, self.coord_w - 1.0)))
        ny = max(0.0, min(1.0, float(y) / max(1.0, self.coord_h - 1.0)))
        return (nx * max(1.0, self.stream_w - 1.0), ny * max(1.0, self.stream_h - 1.0))

    def move(self, x, y):
        sx, sy = self._scale_xy(x, y)
        if self.stream_node_id is not None:
            self.last_x, self.last_y = sx, sy
            self.has_pos = True
            self._call_async(
                "NotifyPointerMotionAbsolute",
                GLib.Variant(
                    "(oa{sv}udd)",
                    (self.session_handle, {}, int(self.stream_node_id), float(sx), float(sy)),
                ),
            )
            return
        if not self.has_pos:
            self._call_async(
                "NotifyPointerMotion",
                GLib.Variant("(oa{sv}dd)", (self.session_handle, {}, -16384.0, -16384.0)),
            )
            dx, dy = sx, sy
            self.has_pos = True
        else:
            dx = sx - self.last_x
            dy = sy - self.last_y
        self.last_x, self.last_y = sx, sy
        self._call_async(
            "NotifyPointerMotion",
            GLib.Variant("(oa{sv}dd)", (self.session_handle, {}, float(dx), float(dy))),
        )

    def button(self, code, pressed, x, y):
        self.move(x, y)
        state = 1 if pressed else 0
        if pressed:
            self.pressed_buttons.add(code)
        else:
            self.pressed_buttons.discard(code)
        self._call_async(
            "NotifyPointerButton",
            GLib.Variant("(oa{sv}iu)", (self.session_handle, {}, int(code), state)),
        )

    def scroll(self, dx_120, dy_120):
        # AppKit scrollingDeltaY is positive-up; Wayland vertical axis (0) is positive-down.
        step_unit = 60
        if dy_120 != 0:
            delta_y = -int(dy_120)
            if (self.scroll_acc_y > 0 and delta_y < 0) or (self.scroll_acc_y < 0 and delta_y > 0):
                self.scroll_acc_y = 0
            self.scroll_acc_y += delta_y
            steps_y = int(self.scroll_acc_y / step_unit)
            if steps_y != 0:
                self.scroll_acc_y -= steps_y * step_unit
                self._call_async(
                    "NotifyPointerAxisDiscrete",
                    GLib.Variant("(oa{sv}ui)", (self.session_handle, {}, 0, int(steps_y))),
                )
        if dx_120 != 0:
            delta_x = -int(dx_120)
            if (self.scroll_acc_x > 0 and delta_x < 0) or (self.scroll_acc_x < 0 and delta_x > 0):
                self.scroll_acc_x = 0
            self.scroll_acc_x += delta_x
            steps_x = int(self.scroll_acc_x / step_unit)
            if steps_x != 0:
                self.scroll_acc_x -= steps_x * step_unit
                self._call_async(
                    "NotifyPointerAxisDiscrete",
                    GLib.Variant("(oa{sv}ui)", (self.session_handle, {}, 1, int(steps_x))),
                )

    def key(self, evdev_code, pressed):
        state = 1 if pressed else 0
        if pressed:
            self.pressed_keys.add(evdev_code)
        else:
            self.pressed_keys.discard(evdev_code)
        self._call_async(
            "NotifyKeyboardKeycode",
            GLib.Variant("(oa{sv}iu)", (self.session_handle, {}, int(evdev_code), state)),
        )

    def keysym(self, sym, pressed):
        state = 1 if pressed else 0
        if pressed:
            self.pressed_keysyms.add(sym)
        else:
            self.pressed_keysyms.discard(sym)
        self._call_async(
            "NotifyKeyboardKeysym",
            GLib.Variant("(oa{sv}iu)", (self.session_handle, {}, int(sym), state)),
        )

    def release_all(self):
        for code in list(self.pressed_buttons):
            try:
                self._call(
                    "NotifyPointerButton",
                    GLib.Variant("(oa{sv}iu)", (self.session_handle, {}, int(code), 0)),
                )
            except Exception:
                pass
        self.pressed_buttons.clear()
        for code in list(self.pressed_keys):
            try:
                self._call(
                    "NotifyKeyboardKeycode",
                    GLib.Variant("(oa{sv}iu)", (self.session_handle, {}, int(code), 0)),
                )
            except Exception:
                pass
        self.pressed_keys.clear()
        for sym in list(self.pressed_keysyms):
            try:
                self._call(
                    "NotifyKeyboardKeysym",
                    GLib.Variant("(oa{sv}iu)", (self.session_handle, {}, int(sym), 0)),
                )
            except Exception:
                pass
        self.pressed_keysyms.clear()

    def stop(self):
        self.release_all()
        if self.session_handle:
            try:
                self.bus.call_sync(
                    PORTAL_BUS,
                    self.session_handle,
                    PORTAL_SESSION_IFACE,
                    "Close",
                    None,
                    None,
                    Gio.DBusCallFlags.NONE,
                    3000,
                    None,
                )
            except Exception:
                pass
            self.session_handle = None


def main():
    if len(sys.argv) != 4:
        emit_error("invalid_config", "expected 3 arguments to Wayland input bridge")
        return 2

    backend_pref = sys.argv[1]
    allow_interactive = sys.argv[2] == "1"
    start_timeout_secs = int(sys.argv[3])
    existing_token = os.environ.get("QUICKMOTE_INPUT_RESTORE_TOKEN", "").strip()
    coord_w = int(os.environ.get("QUICKMOTE_INPUT_COORD_WIDTH", "1920") or "1920")
    coord_h = int(os.environ.get("QUICKMOTE_INPUT_COORD_HEIGHT", "1080") or "1080")

    try:
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    except Exception as exc:
        emit_error("backend_unavailable", f"failed to connect to session D-Bus: {exc}")
        return 1

    backend = None
    ready_line = None

    try:
        if backend_pref == "mutter":
            backend = MutterBackend(bus, coord_w, coord_h)
            ready_line = backend.start()
        elif backend_pref == "portal":
            backend = PortalBackend(bus, allow_interactive, start_timeout_secs, existing_token, coord_w, coord_h)
            ready_line = backend.start()
        else:
            try:
                backend = MutterBackend(bus, coord_w, coord_h)
                ready_line = backend.start()
            except Exception as mutter_exc:
                sys.stderr.write(f"FALLBACK mutter->portal: {mutter_exc}\n")
                sys.stderr.flush()
                backend = PortalBackend(bus, allow_interactive, start_timeout_secs, existing_token, coord_w, coord_h)
                ready_line = backend.start()
    except PermissionError as exc:
        if backend:
            backend.stop()
        emit_error("permission_denied", str(exc))
        return 1
    except Exception as exc:
        if backend:
            backend.stop()
        emit_error("backend_unavailable", str(exc))
        return 1

    def handle_signal(_sig, _frame):
        raise SystemExit(0)

    signal.signal(signal.SIGTERM, handle_signal)
    signal.signal(signal.SIGINT, handle_signal)

    sys.stdout.write(ready_line + "\n")
    sys.stdout.flush()

    try:
        fd = sys.stdin.fileno()
        buf = b""
        last_recover_at = 0.0

        def dispatch_safely(fn, *args):
            nonlocal last_recover_at
            try:
                fn(*args)
            except Exception as exc:
                sys.stderr.write(f"WARN input_cmd_failed: {exc}\n")
                sys.stderr.flush()
                now = time.monotonic()
                if isinstance(backend, MutterBackend) and (now - last_recover_at) >= 2.0:
                    last_recover_at = now
                    try:
                        backend.stop()
                        backend.start()
                        sys.stderr.write("INFO mutter-remote-desktop recovered\n")
                        sys.stderr.flush()
                    except Exception as rec_exc:
                        sys.stderr.write(f"WARN mutter-remote-desktop recovery failed: {rec_exc}\n")
                        sys.stderr.flush()

        while True:
            chunk = os.read(fd, 8192)
            if not chunk:
                break
            buf += chunk
            # Drain any additional buffered bytes immediately so stale MOVE commands coalesce.
            while select.select([fd], [], [], 0)[0]:
                more = os.read(fd, 8192)
                if not more:
                    break
                buf += more

            lines = buf.split(b"\n")
            buf = lines.pop()
            pending_move = None
            should_quit = False
            for raw_bytes in lines:
                parts = raw_bytes.decode("utf-8", errors="replace").strip().split()
                if not parts:
                    continue
                op = parts[0]
                if op == "MOVE" and len(parts) == 3:
                    pending_move = (float(parts[1]), float(parts[2]))
                    continue
                if pending_move is not None:
                    dispatch_safely(backend.move, pending_move[0], pending_move[1])
                    pending_move = None
                if op == "BUTTON" and len(parts) == 5:
                    dispatch_safely(
                        backend.button,
                        int(parts[1]),
                        int(parts[2]),
                        float(parts[3]),
                        float(parts[4]),
                    )
                elif op == "SCROLL" and len(parts) == 3:
                    dispatch_safely(backend.scroll, int(parts[1]), int(parts[2]))
                elif op == "KEY" and len(parts) == 3:
                    dispatch_safely(backend.key, int(parts[1]), int(parts[2]))
                elif op == "KEYSYM" and len(parts) == 3:
                    dispatch_safely(backend.keysym, int(parts[1]), int(parts[2]))
                elif op == "RELEASE_ALL":
                    dispatch_safely(backend.release_all)
                elif op == "QUIT":
                    should_quit = True
                    break
            if pending_move is not None and not should_quit:
                dispatch_safely(backend.move, pending_move[0], pending_move[1])
            if should_quit:
                break
    except Exception as exc:
        sys.stderr.write(f"ERROR code=injection_failed msg={exc}\n")
        sys.stderr.flush()
        return 1
    finally:
        backend.stop()
    return 0


if __name__ == "__main__":
    sys.exit(main())
"#;

/// Live Linux Wayland RemoteDesktop [`InputInjector`] backed by GNOME Mutter or
/// `xdg-desktop-portal` over session D-Bus.
pub struct WaylandRemoteDesktopInjector {
    backend_kind: InputBackendKind,
    display_width: u32,
    display_height: u32,
    ready_info: BridgeReadyInfo,
    uinput_touchpad: Option<UinputTouchpad>,
    touchpad_warning: Option<String>,
    #[cfg(target_os = "linux")]
    child: Option<Child>,
    #[cfg(target_os = "linux")]
    stdin: Option<ChildStdin>,
    #[cfg(target_os = "linux")]
    stderr_thread: Option<JoinHandle<String>>,
    #[cfg(target_os = "linux")]
    pressed_buttons: HashSet<MouseButton>,
    #[cfg(target_os = "linux")]
    pressed_keys: BTreeSet<u16>,
}

impl std::fmt::Debug for WaylandRemoteDesktopInjector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaylandRemoteDesktopInjector")
            .field("backend_kind", &self.backend_kind)
            .field("display_width", &self.display_width)
            .field("display_height", &self.display_height)
            .field("ready_info", &self.ready_info)
            .field("has_uinput_touchpad", &self.uinput_touchpad.is_some())
            .field("touchpad_warning", &self.touchpad_warning)
            .finish()
    }
}

impl WaylandRemoteDesktopInjector {
    /// Connects to the host Wayland RemoteDesktop D-Bus backend according to `config`.
    ///
    /// On non-Linux hosts, immediately returns [`InputError::UnsupportedPlatform`] without
    /// spawning any subprocess.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if display dimensions are zero,
    /// [`InputError::UnsupportedPlatform`] on non-Linux systems, or a permission/backend error
    /// if the D-Bus RemoteDesktop session cannot be established.
    pub fn connect(config: WaylandInputConfig) -> Result<Self, InputError> {
        if config.display_width == 0 || config.display_height == 0 {
            return Err(InputError::InvalidArgument(
                "display_width and display_height must be greater than zero".to_owned(),
            ));
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = config;
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }

        #[cfg(target_os = "linux")]
        {
            Self::connect_linux(config)
        }
    }

    /// Returns the handshake metadata reported by the active Wayland input bridge.
    #[must_use]
    pub fn ready_info(&self) -> &BridgeReadyInfo {
        &self.ready_info
    }

    /// Returns a human-readable warning if native `/dev/uinput` multitouch touchpad injection
    /// could not be initialized and the session fell back to scroll/shortcut gestures.
    #[must_use]
    pub fn touchpad_warning(&self) -> Option<&str> {
        self.touchpad_warning.as_deref()
    }

    #[cfg(target_os = "linux")]
    fn connect_linux(config: WaylandInputConfig) -> Result<Self, InputError> {
        let mut token_store = FileTokenStore::new(&config.token_store_dir);
        let existing_token =
            if config.backend_preference != WaylandInputBackendPreference::MutterDirect {
                token_store
                    .load(&config.profile)
                    .map_err(|err| InputError::InvalidArgument(err.to_string()))?
            } else {
                None
            };

        let mut cmd = Command::new("python3");
        cmd.arg("-u")
            .arg("-c")
            .arg(WAYLAND_INPUT_BRIDGE_SCRIPT)
            .arg(config.backend_preference.as_str())
            .arg(if config.allow_interactive { "1" } else { "0" })
            .arg(config.start_timeout_secs.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        cmd.env(
            "QUICKMOTE_INPUT_COORD_WIDTH",
            config.display_width.to_string(),
        )
        .env(
            "QUICKMOTE_INPUT_COORD_HEIGHT",
            config.display_height.to_string(),
        );
        if let Some(token) = existing_token {
            cmd.env("QUICKMOTE_INPUT_RESTORE_TOKEN", token);
        } else {
            cmd.env_remove("QUICKMOTE_INPUT_RESTORE_TOKEN");
        }

        let mut child = cmd.spawn().map_err(|err| {
            InputError::BackendUnavailable(format!(
                "failed to spawn python3 Wayland RemoteDesktop bridge: {err}"
            ))
        })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            InputError::BackendUnavailable("failed to capture bridge stdin pipe".to_owned())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            InputError::BackendUnavailable("failed to capture bridge stdout pipe".to_owned())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            InputError::BackendUnavailable("failed to capture bridge stderr pipe".to_owned())
        })?;

        let stderr_thread = thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut buf = String::new();
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                if buf.len() < 4096 {
                    buf.push_str(&line);
                }
                line.clear();
            }
            buf
        });

        let mut stdout_reader = BufReader::new(stdout);
        let mut first_line = String::new();
        let bytes_read = stdout_reader.read_line(&mut first_line).map_err(|err| {
            InputError::BackendUnavailable(format!("failed reading bridge handshake: {err}"))
        })?;

        if bytes_read == 0 {
            let _ = child.kill();
            let _ = child.wait();
            let stderr_out = stderr_thread.join().unwrap_or_default();
            let detail = stderr_out.trim();
            return Err(InputError::BackendUnavailable(if detail.is_empty() {
                "Wayland input bridge exited before reporting readiness".to_owned()
            } else {
                format!("Wayland input bridge exited before readiness: {detail}")
            }));
        }

        let ready_info = match parse_bridge_ready_line(&first_line) {
            Ok(info) => info,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(err);
            }
        };

        if let Some(new_token) = ready_info.restore_token.as_deref() {
            if let Err(err) = token_store.save(&config.profile, new_token) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stderr_thread.join();
                return Err(InputError::InjectionFailed(format!(
                    "failed to persist portal restore_token: {err}"
                )));
            }
        }

        let (uinput_touchpad, touchpad_warning) = match UinputTouchpad::open() {
            Ok(tp) => (Some(tp), None),
            Err(err) => (
                None,
                Some(format!(
                    "Virtual multitouch touchpad unavailable ({err}); falling back to scroll/shortcut gestures. To enable native 1:1 gestures on Ubuntu, grant /dev/uinput access via udev."
                )),
            ),
        };

        Ok(Self {
            backend_kind: ready_info.backend,
            display_width: config.display_width,
            display_height: config.display_height,
            ready_info,
            uinput_touchpad,
            touchpad_warning,
            child: Some(child),
            stdin: Some(stdin),
            stderr_thread: Some(stderr_thread),
            pressed_buttons: HashSet::new(),
            pressed_keys: BTreeSet::new(),
        })
    }

    #[cfg(target_os = "linux")]
    fn send_command(&mut self, cmd: &BridgeCommand) -> Result<(), InputError> {
        let stdin = self.stdin.as_mut().ok_or_else(|| {
            InputError::InjectionFailed(
                "Wayland RemoteDesktop injector is already stopped".to_owned(),
            )
        })?;
        let line = format_bridge_command(cmd, self.display_width, self.display_height);
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .map_err(|err| {
                InputError::InjectionFailed(format!(
                    "failed writing command to Wayland input bridge: {err}"
                ))
            })
    }
}

impl InputInjector for WaylandRemoteDesktopInjector {
    fn backend_kind(&self) -> InputBackendKind {
        self.backend_kind
    }

    fn move_pointer_absolute(&mut self, x_norm: u16, y_norm: u16) -> Result<(), InputError> {
        #[cfg(target_os = "linux")]
        {
            self.send_command(&BridgeCommand::Move { x_norm, y_norm })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (x_norm, y_norm);
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }
    }

    fn mouse_button(
        &mut self,
        button: MouseButton,
        state: ButtonState,
        x_norm: u16,
        y_norm: u16,
    ) -> Result<(), InputError> {
        #[cfg(target_os = "linux")]
        {
            match state {
                ButtonState::Pressed => {
                    self.pressed_buttons.insert(button);
                }
                ButtonState::Released => {
                    self.pressed_buttons.remove(&button);
                }
            }
            self.send_command(&BridgeCommand::Button {
                button,
                state,
                x_norm,
                y_norm,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (button, state, x_norm, y_norm);
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }
    }

    fn scroll(&mut self, dx_120: i32, dy_120: i32) -> Result<(), InputError> {
        #[cfg(target_os = "linux")]
        {
            self.send_command(&BridgeCommand::Scroll { dx_120, dy_120 })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (dx_120, dy_120);
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }
    }

    fn key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        _modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        #[cfg(target_os = "linux")]
        {
            match state {
                KeyState::Pressed | KeyState::Repeat => {
                    self.pressed_keys.insert(evdev_code);
                }
                KeyState::Released => {
                    self.pressed_keys.remove(&evdev_code);
                }
            }
            self.send_command(&BridgeCommand::Key { evdev_code, state })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (evdev_code, state);
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }
    }

    fn unicode_text(&mut self, text: &str) -> Result<(), InputError> {
        if text.is_empty() {
            return Err(InputError::InvalidArgument(
                "unicode text payload must not be empty".to_owned(),
            ));
        }
        #[cfg(target_os = "linux")]
        {
            for cmd in unicode_text_to_bridge_commands(text) {
                self.send_command(&cmd)?;
            }
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        #[cfg(target_os = "linux")]
        {
            self.pressed_buttons.clear();
            self.pressed_keys.clear();
            if let Some(tp) = self.uinput_touchpad.as_mut() {
                let _ = tp.release_all();
            }
            self.send_command(&BridgeCommand::ReleaseAll)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(InputError::UnsupportedPlatform(
                "Wayland RemoteDesktop input injection is only supported on Linux".to_owned(),
            ))
        }
    }

    fn stop(&mut self) {
        if let Some(tp) = self.uinput_touchpad.as_mut() {
            let _ = tp.release_all();
        }
        #[cfg(target_os = "linux")]
        {
            if self.stdin.is_some() {
                let _ = self.release_all();
                let _ = self.send_command(&BridgeCommand::Quit);
                self.stdin = None;
            }
            if let Some(mut child) = self.child.take() {
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
                let mut exited = false;
                while std::time::Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            exited = true;
                            break;
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                        Err(_) => break,
                    }
                }
                if !exited {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            if let Some(handle) = self.stderr_thread.take() {
                let _ = handle.join();
            }
        }
    }

    fn supports_touchpad_multitouch(&self) -> bool {
        self.uinput_touchpad.is_some()
    }

    fn inject_touchpad_frame(&mut self, contacts: &[TouchpadContact]) -> Result<(), InputError> {
        if let Some(tp) = self.uinput_touchpad.as_mut() {
            tp.inject_frame(contacts)
        } else {
            Ok(())
        }
    }
}

impl Drop for WaylandRemoteDesktopInjector {
    fn drop(&mut self) {
        self.stop();
    }
}
