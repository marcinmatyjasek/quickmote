//! macOS-to-Linux input translation, Polish diacritics, Wayland RemoteDesktop host injection,
//! and click-to-display latency measurement for Quickmote Milestone M3.

#![warn(missing_docs)]

pub mod error;
pub mod injector;
pub mod keymap;
pub mod latency;
pub mod macos_input;
pub mod uinput_touchpad;
pub mod wayland_input;
pub mod x11_xtest;

pub use error::InputError;
pub use injector::{
    FakeInputInjector, InputBackendKind, InputInjector, NoopInputInjector, RecordedInputAction,
};
pub use keymap::{
    char_to_xkb_keysym, evdev, evdev_to_mac_keycode, is_polish_diacritic, mac,
    mac_keycode_to_evdev, polish_char_from_option, CustomShortcutRule, InputTranslator,
    KeyMappingMode, LinuxCustomShortcutRule, LinuxKeyInput, LinuxKeyMappingMode,
    LinuxToMacInputTranslator, LocalShortcutAction, LocalShortcutBinding, LocalShortcutConfig,
    MacKeyInput,
};
pub use latency::{
    sample_bgra_region, ClickLatencyCollector, ClickLatencySummary, LatencyPercentilesMs,
    MvpLatencyTargetCheck, PixelRegion, RegionColorDetector, RgbColor, MVP_P50_TARGET_MS,
    MVP_P95_TARGET_MS, MVP_P99_TARGET_MS,
};
pub use macos_input::{
    modifier_flags_to_cg_flags, normalized_to_cg_point, CgDisplayBounds, MacOsCgEventInjector,
    MacOsCursorRevealTracker, MacOsEventPlanner, MacOsInputConfig, MacOsModifierMask,
    MacOsMouseEventKind, MacOsPlannedEvent, MacOsWindowInputMode, CURSOR_REVEAL_MIN_INTERVAL_MS,
    MAX_CG_UNICODE_UTF16_UNITS,
};
pub use uinput_touchpad::{
    RawInputEvent, TouchpadSlotState, UinputTouchpad, TOUCHPAD_HEIGHT_UNITS,
    TOUCHPAD_RESOLUTION_PER_MM, TOUCHPAD_WIDTH_UNITS,
};
pub use wayland_input::{
    format_bridge_command, normalized_to_pixel, parse_bridge_error_line, parse_bridge_ready_line,
    unicode_text_to_bridge_commands, BridgeCommand, BridgeReadyInfo, WaylandInputBackendPreference,
    WaylandInputConfig, WaylandRemoteDesktopInjector,
};
pub use x11_xtest::{
    evdev_to_x11_keycode, mouse_button_to_x11, normalized_to_x11_pixel, scroll_delta_to_x11_clicks,
    X11XTestConfig, X11XTestInjector, MAX_X11_SCROLL_CLICKS,
};
