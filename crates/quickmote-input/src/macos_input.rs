//! Native macOS CoreGraphics (`CGEvent`) host input planning and injection.
//!
//! The coordinate mapping, modifier-flag translation, click-state tracking, and UTF-16 chunking
//! live in [`MacOsEventPlanner`] so they can be compiled and exhaustively tested on any platform
//! without posting live OS input events.

use std::collections::{BTreeSet, HashSet};
#[cfg(target_os = "macos")]
use std::ffi::c_void;
#[cfg(target_os = "macos")]
use std::ptr;
#[cfg(target_os = "macos")]
use std::time::{Duration, Instant};

use quickmote_protocol::{ButtonState, KeyState, ModifierFlags, MouseButton, TouchpadContact};

use crate::error::InputError;
use crate::injector::{InputBackendKind, InputInjector};
use crate::keymap::{evdev_to_mac_keycode, mac};

/// Maximum number of UTF-16 code units (`UniChar`) accepted by Apple's
/// `CGEventKeyboardSetUnicodeString` in a single keyboard event.
pub const MAX_CG_UNICODE_UTF16_UNITS: usize = 20;

/// Minimum interval (in milliseconds) between repeated macOS cursor-visibility reveal attempts
/// when `CGCursorIsVisible()` reports the cursor is still hidden, preventing IPC bursts while
/// WindowServer processes asynchronous cursor unhide calls.
pub const CURSOR_REVEAL_MIN_INTERVAL_MS: u64 = 150;

/// Tracks when a macOS desktop host session should actively unhide/reveal the OS cursor before
/// posting synthetic `CGEvent` mouse activity.
///
/// On macOS (`WindowServer` / SkyLight), two independent hidden states prevent `ScreenCaptureKit`
/// (`showsCursor = true`) from drawing the cursor during remote desktop sessions:
/// - Typing/app auto-hide (`CGSObscureCursor` / `NSCursor.setHiddenUntilMouseMoves`), which
///   moving directly to a new coordinate leaves with `CGCursorIsVisible() == false` until a
///   zero-distance `kCGEventMouseMoved` at the current location triggers
///   `Revealed cursor for mouse activity`.
/// - Explicit cursor hiding (`CGDisplayHideCursor` / `NSCursor.hide`) held by another process,
///   which requires `SetsCursorInBackground = true` on the CoreGraphics connection plus
///   `CGDisplayShowCursor(display_id)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacOsCursorRevealTracker {
    cursor_may_be_obscured: bool,
    last_reveal_ms: Option<u64>,
}

impl Default for MacOsCursorRevealTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsCursorRevealTracker {
    /// Creates a new tracker that will reveal the cursor on the first pointer event of a desktop
    /// session.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cursor_may_be_obscured: true,
            last_reveal_ms: None,
        }
    }

    /// Marks that remote keyboard input was just injected, which may cause macOS apps (browsers,
    /// editors, terminals) to obscure the cursor until the next pointer activity.
    pub fn mark_keyboard_activity(&mut self) {
        self.cursor_may_be_obscured = true;
    }

    /// Returns `true` if the injector should issue a cursor reveal sequence before posting a
    /// desktop mouse event at `now_ms`.
    pub fn should_reveal(&mut self, now_ms: u64, os_cursor_visible: Option<bool>) -> bool {
        if self.cursor_may_be_obscured {
            self.cursor_may_be_obscured = false;
            self.last_reveal_ms = Some(now_ms);
            return true;
        }
        if os_cursor_visible == Some(false)
            && self
                .last_reveal_ms
                .is_none_or(|prev| now_ms.saturating_sub(prev) >= CURSOR_REVEAL_MIN_INTERVAL_MS)
        {
            self.last_reveal_ms = Some(now_ms);
            return true;
        }
        false
    }
}

const MULTI_CLICK_MAX_INTERVAL_MS: u64 = 500;
const MULTI_CLICK_MAX_RADIUS_PX: f64 = 5.0;
const MULTI_CLICK_MAX_COUNT: i64 = 3;

/// Pixel scroll distance corresponding to one standard 120-unit wheel detent.
const SCROLL_PIXELS_PER_DETENT: i64 = 36;
const SCROLL_DETENT_UNITS: i64 = 120;

/// Normalized centroid travel (`0.0..=1.0`) required to trigger a 3/4-finger swipe shortcut.
const TOUCHPAD_SWIPE_THRESHOLD: f64 = 0.08;
/// Minimum initial 2-finger normalized separation required to detect pinch-to-zoom.
const TOUCHPAD_PINCH_MIN_START_SPREAD: f64 = 0.05;
/// Relative spread step (`14%` per step) required per `Cmd+` / `Cmd-` pinch zoom tick.
const TOUCHPAD_PINCH_STEP_RATIO: f64 = 0.14;
/// Maximum zoom steps emitted from a single `TouchpadFrame` update.
const TOUCHPAD_PINCH_MAX_STEPS_PER_FRAME: i32 = 4;

#[derive(Debug, Clone, Default)]
struct MacOsTouchpadGestureState {
    active_finger_count: usize,
    start_centroid: (f64, f64),
    start_spread: f64,
    swipe_triggered: bool,
    pinch_steps_emitted: i32,
}

impl MacOsTouchpadGestureState {
    fn reset(&mut self) {
        self.active_finger_count = 0;
        self.start_centroid = (0.0, 0.0);
        self.start_spread = 0.0;
        self.swipe_triggered = false;
        self.pinch_steps_emitted = 0;
    }
}

/// Delay between consecutive events in a synthetic macOS gesture chord so WindowServer and Dock
/// `SymbolicHotKeys` (Mission Control, App Exposé, Spaces) never drop a 0ms down+up pulse.
#[cfg(target_os = "macos")]
const GESTURE_CHORD_STEP_DELAY: Duration = Duration::from_millis(12);

/// Returns extra hardware `CGEventFlags` bits that real Apple keyboards emit for arrow, navigation,
/// and function keys (`kCGEventFlagMaskNumericPad | kCGEventFlagMaskSecondaryFn` for arrow keys,
/// required by macOS Mission Control / App Exposé `com.apple.symbolichotkeys`).
#[must_use]
const fn hardware_extra_flags_for_mac_keycode(mac_keycode: u16) -> u64 {
    match mac_keycode {
        mac::VK_LEFT_ARROW | mac::VK_RIGHT_ARROW | mac::VK_UP_ARROW | mac::VK_DOWN_ARROW => {
            MacOsModifierMask::NUMERIC_PAD.0 | MacOsModifierMask::SECONDARY_FN.0
        }
        mac::VK_HOME
        | mac::VK_END
        | mac::VK_PAGE_UP
        | mac::VK_PAGE_DOWN
        | mac::VK_FORWARD_DELETE
        | mac::VK_F1
        | mac::VK_F2
        | mac::VK_F3
        | mac::VK_F4
        | mac::VK_F5
        | mac::VK_F6
        | mac::VK_F7
        | mac::VK_F8
        | mac::VK_F9
        | mac::VK_F10
        | mac::VK_F11
        | mac::VK_F12 => MacOsModifierMask::SECONDARY_FN.0,
        _ => 0,
    }
}

#[cfg(target_os = "macos")]
const fn is_mac_modifier_keycode(mac_keycode: u16) -> bool {
    matches!(
        mac_keycode,
        mac::VK_COMMAND
            | mac::VK_RIGHT_COMMAND
            | mac::VK_SHIFT
            | mac::VK_RIGHT_SHIFT
            | mac::VK_OPTION
            | mac::VK_RIGHT_OPTION
            | mac::VK_CONTROL
            | mac::VK_RIGHT_CONTROL
            | mac::VK_CAPS_LOCK
    )
}

fn plan_key_chord(
    modifier_keycode: u16,
    modifier_mask: u64,
    key_keycode: u16,
) -> Vec<MacOsPlannedEvent> {
    let key_flags = modifier_mask | hardware_extra_flags_for_mac_keycode(key_keycode);
    vec![
        MacOsPlannedEvent::Key {
            mac_keycode: modifier_keycode,
            key_down: true,
            flags: modifier_mask,
        },
        MacOsPlannedEvent::Key {
            mac_keycode: key_keycode,
            key_down: true,
            flags: key_flags,
        },
        MacOsPlannedEvent::Key {
            mac_keycode: key_keycode,
            key_down: false,
            flags: key_flags,
        },
        MacOsPlannedEvent::Key {
            mac_keycode: modifier_keycode,
            key_down: false,
            flags: 0,
        },
    ]
}

/// CoreGraphics display rectangle in global display point coordinates (`CGRect`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CgDisplayBounds {
    /// Horizontal origin of the display in macOS global display space (may be negative on
    /// secondary displays placed to the left of the main display).
    pub origin_x: f64,
    /// Vertical origin of the display in macOS global display space.
    pub origin_y: f64,
    /// Display width in points (must be strictly positive and finite).
    pub width: f64,
    /// Display height in points (must be strictly positive and finite).
    pub height: f64,
}

impl CgDisplayBounds {
    /// Creates and validates a [`CgDisplayBounds`] rectangle.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if any component is non-finite or if `width` or
    /// `height` is not strictly positive.
    pub fn new(origin_x: f64, origin_y: f64, width: f64, height: f64) -> Result<Self, InputError> {
        let bounds = Self {
            origin_x,
            origin_y,
            width,
            height,
        };
        bounds.validate()?;
        Ok(bounds)
    }

    /// Validates that all components are finite and `width > 0.0 && height > 0.0`.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] when the bounds are invalid.
    pub fn validate(&self) -> Result<(), InputError> {
        if !self.origin_x.is_finite()
            || !self.origin_y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
        {
            return Err(InputError::InvalidArgument(
                "CoreGraphics display bounds must contain finite values".to_owned(),
            ));
        }
        if self.width <= 0.0 || self.height <= 0.0 {
            return Err(InputError::InvalidArgument(format!(
                "CoreGraphics display bounds must have positive dimensions, got {}x{}",
                self.width, self.height
            )));
        }
        Ok(())
    }
}

/// Maps normalized remote pointer coordinates (`0..=65535`) onto a CoreGraphics global display
/// point `(x, y)` inside `bounds`.
///
/// Maps `(0, 0)` to `(bounds.origin_x, bounds.origin_y)` and `(65535, 65535)` to
/// `(bounds.origin_x + (bounds.width - 1.0).max(0.0), bounds.origin_y + (bounds.height - 1.0).max(0.0))`,
/// clamping safely within display bounds.
#[must_use]
pub fn normalized_to_cg_point(x_norm: u16, y_norm: u16, bounds: CgDisplayBounds) -> (f64, f64) {
    let max_x_offset = (bounds.width - 1.0).max(0.0);
    let max_y_offset = (bounds.height - 1.0).max(0.0);
    let x = bounds.origin_x + (f64::from(x_norm) / f64::from(u16::MAX)) * max_x_offset;
    let y = bounds.origin_y + (f64::from(y_norm) / f64::from(u16::MAX)) * max_y_offset;
    (
        x.clamp(bounds.origin_x, bounds.origin_x + max_x_offset),
        y.clamp(bounds.origin_y, bounds.origin_y + max_y_offset),
    )
}

/// Wrapper around Apple CoreGraphics `CGEventFlags` modifier mask bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MacOsModifierMask(pub u64);

impl MacOsModifierMask {
    /// Empty modifier mask (`0`).
    pub const EMPTY: Self = Self(0);
    /// Caps Lock / Alpha Shift modifier mask (`kCGEventFlagMaskAlphaShift = 0x0001_0000`).
    pub const ALPHA_SHIFT: Self = Self(0x0001_0000);
    /// Shift modifier mask (`kCGEventFlagMaskShift = 0x0002_0000`).
    pub const SHIFT: Self = Self(0x0002_0000);
    /// Control modifier mask (`kCGEventFlagMaskControl = 0x0004_0000`).
    pub const CONTROL: Self = Self(0x0004_0000);
    /// Option / Alternate modifier mask (`kCGEventFlagMaskAlternate = 0x0008_0000`).
    pub const ALTERNATE: Self = Self(0x0008_0000);
    /// Command modifier mask (`kCGEventFlagMaskCommand = 0x0010_0000`).
    pub const COMMAND: Self = Self(0x0010_0000);
    /// Numeric pad / arrow key mask (`kCGEventFlagMaskNumericPad = 0x0020_0000`).
    pub const NUMERIC_PAD: Self = Self(0x0020_0000);
    /// Secondary function key mask (`kCGEventFlagMaskSecondaryFn = 0x0080_0000`).
    pub const SECONDARY_FN: Self = Self(0x0080_0000);
}

/// Converts Quickmote wire [`ModifierFlags`] into Apple CoreGraphics `CGEventFlags` bits.
///
/// Both [`ModifierFlags::ALT`] and [`ModifierFlags::ALT_GR`] map to `kCGEventFlagMaskAlternate`,
/// [`ModifierFlags::SUPER`] maps to `kCGEventFlagMaskCommand`, and [`ModifierFlags::CAPS_LOCK`]
/// maps to `kCGEventFlagMaskAlphaShift`.
#[must_use]
pub const fn modifier_flags_to_cg_flags(flags: ModifierFlags) -> u64 {
    let mut out = 0u64;
    if flags.contains(ModifierFlags::CAPS_LOCK) {
        out |= MacOsModifierMask::ALPHA_SHIFT.0;
    }
    if flags.contains(ModifierFlags::SHIFT) {
        out |= MacOsModifierMask::SHIFT.0;
    }
    if flags.contains(ModifierFlags::CTRL) {
        out |= MacOsModifierMask::CONTROL.0;
    }
    if flags.contains(ModifierFlags::ALT) || flags.contains(ModifierFlags::ALT_GR) {
        out |= MacOsModifierMask::ALTERNATE.0;
    }
    if flags.contains(ModifierFlags::SUPER) {
        out |= MacOsModifierMask::COMMAND.0;
    }
    out
}

/// CoreGraphics mouse event kind derived from pointer motion and button transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MacOsMouseEventKind {
    /// Pointer motion with no buttons held (`kCGEventMouseMoved`).
    Moved,
    /// Left mouse button pressed (`kCGEventLeftMouseDown`).
    LeftDown,
    /// Left mouse button released (`kCGEventLeftMouseUp`).
    LeftUp,
    /// Pointer moved while left mouse button is held (`kCGEventLeftMouseDragged`).
    LeftDragged,
    /// Right mouse button pressed (`kCGEventRightMouseDown`).
    RightDown,
    /// Right mouse button released (`kCGEventRightMouseUp`).
    RightUp,
    /// Pointer moved while right mouse button is held (`kCGEventRightMouseDragged`).
    RightDragged,
    /// Non-primary mouse button pressed (`kCGEventOtherMouseDown`, `2 = Middle`, `3 = Back`, `4 = Forward`).
    OtherDown(i64),
    /// Non-primary mouse button released (`kCGEventOtherMouseUp`, `2 = Middle`, `3 = Back`, `4 = Forward`).
    OtherUp(i64),
    /// Pointer moved while a non-primary mouse button is held (`kCGEventOtherMouseDragged`).
    OtherDragged(i64),
}

/// Deterministic CoreGraphics event planned by [`MacOsEventPlanner`] before live OS posting.
#[derive(Debug, Clone, PartialEq)]
pub enum MacOsPlannedEvent {
    /// Mouse move, drag, press, or release at global display point `(x, y)`.
    Mouse {
        /// CoreGraphics mouse event kind.
        kind: MacOsMouseEventKind,
        /// Target horizontal coordinate in CoreGraphics display space.
        x: f64,
        /// Target vertical coordinate in CoreGraphics display space.
        y: f64,
        /// Multi-click count (`1..=3` for click press/release, `0` for motion/drag/release-all).
        click_state: i64,
    },
    /// Pixel-unit scroll wheel event (`kCGScrollEventUnitPixel`).
    Scroll {
        /// Horizontal scroll delta in pixels.
        delta_x_px: i32,
        /// Vertical scroll delta in pixels.
        delta_y_px: i32,
    },
    /// Virtual-keycode keyboard press or release with accompanying `CGEventFlags`.
    Key {
        /// macOS Carbon virtual keycode (`kVK_*`).
        mac_keycode: u16,
        /// `true` for key-down, `false` for key-up.
        key_down: bool,
        /// Active CoreGraphics modifier flag mask (`CGEventFlags`).
        flags: u64,
    },
    /// Direct Unicode text chunk (`<= 20` UTF-16 code units, never splitting surrogate pairs).
    UnicodeText {
        /// Valid UTF-16 code units to attach via `CGEventKeyboardSetUnicodeString`.
        utf16_units: Vec<u16>,
    },
}

/// Cross-platform stateful planner converting Quickmote remote input calls into deterministic
/// [`MacOsPlannedEvent`] sequences for CoreGraphics injection.
#[derive(Debug, Clone)]
pub struct MacOsEventPlanner {
    bounds: CgDisplayBounds,
    cursor_pos: (f64, f64),
    pressed_buttons: HashSet<MouseButton>,
    pressed_keys: BTreeSet<u16>,
    active_modifiers: ModifierFlags,
    last_click: Option<(MouseButton, (f64, f64), u64)>,
    click_count: i64,
    touchpad_gesture: MacOsTouchpadGestureState,
}

impl MacOsEventPlanner {
    /// Creates a new [`MacOsEventPlanner`] targeting `bounds`.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `bounds` fails validation.
    pub fn new(bounds: CgDisplayBounds) -> Result<Self, InputError> {
        bounds.validate()?;
        Ok(Self {
            bounds,
            cursor_pos: (bounds.origin_x, bounds.origin_y),
            pressed_buttons: HashSet::new(),
            pressed_keys: BTreeSet::new(),
            active_modifiers: ModifierFlags::empty(),
            last_click: None,
            click_count: 0,
            touchpad_gesture: MacOsTouchpadGestureState::default(),
        })
    }

    /// Returns the target display bounds.
    #[must_use]
    pub const fn bounds(&self) -> CgDisplayBounds {
        self.bounds
    }

    /// Returns the most recently planned cursor coordinates `(x, y)` in display point space.
    #[must_use]
    pub const fn cursor_pos(&self) -> (f64, f64) {
        self.cursor_pos
    }

    /// Returns the set of currently pressed mouse buttons.
    #[must_use]
    pub fn pressed_buttons(&self) -> &HashSet<MouseButton> {
        &self.pressed_buttons
    }

    /// Returns the set of currently pressed macOS virtual keycodes (`kVK_*`).
    #[must_use]
    pub fn pressed_keys(&self) -> &BTreeSet<u16> {
        &self.pressed_keys
    }

    /// Returns the most recently observed wire [`ModifierFlags`].
    #[must_use]
    pub const fn active_modifiers(&self) -> ModifierFlags {
        self.active_modifiers
    }

    /// Plans an absolute pointer movement to `(x_norm, y_norm)`, automatically selecting
    /// `LeftDragged`, `RightDragged`, `OtherDragged`, or `Moved` based on held mouse buttons.
    pub fn plan_move_pointer(&mut self, x_norm: u16, y_norm: u16) -> MacOsPlannedEvent {
        let (x, y) = normalized_to_cg_point(x_norm, y_norm, self.bounds);
        self.cursor_pos = (x, y);

        let kind = if self.pressed_buttons.contains(&MouseButton::Left) {
            MacOsMouseEventKind::LeftDragged
        } else if self.pressed_buttons.contains(&MouseButton::Right) {
            MacOsMouseEventKind::RightDragged
        } else if self.pressed_buttons.contains(&MouseButton::Middle) {
            MacOsMouseEventKind::OtherDragged(2)
        } else if self.pressed_buttons.contains(&MouseButton::Back) {
            MacOsMouseEventKind::OtherDragged(3)
        } else if self.pressed_buttons.contains(&MouseButton::Forward) {
            MacOsMouseEventKind::OtherDragged(4)
        } else {
            MacOsMouseEventKind::Moved
        };

        MacOsPlannedEvent::Mouse {
            kind,
            x,
            y,
            click_state: 0,
        }
    }

    /// Plans a mouse button press or release at `(x_norm, y_norm)` with multi-click (`1..=3`)
    /// detection within 500 ms and a 5 px radius.
    pub fn plan_mouse_button(
        &mut self,
        button: MouseButton,
        state: ButtonState,
        x_norm: u16,
        y_norm: u16,
        now_ms: u64,
    ) -> MacOsPlannedEvent {
        let (x, y) = normalized_to_cg_point(x_norm, y_norm, self.bounds);
        self.cursor_pos = (x, y);

        let click_state = match state {
            ButtonState::Pressed => {
                self.pressed_buttons.insert(button);
                let next_count = match self.last_click {
                    Some((prev_btn, (px, py), prev_ms))
                        if prev_btn == button
                            && now_ms >= prev_ms
                            && now_ms - prev_ms <= MULTI_CLICK_MAX_INTERVAL_MS
                            && (x - px).hypot(y - py) <= MULTI_CLICK_MAX_RADIUS_PX =>
                    {
                        (self.click_count + 1).min(MULTI_CLICK_MAX_COUNT)
                    }
                    _ => 1,
                };
                self.last_click = Some((button, (x, y), now_ms));
                self.click_count = next_count;
                next_count
            }
            ButtonState::Released => {
                self.pressed_buttons.remove(&button);
                match self.last_click {
                    Some((prev_btn, _, _)) if prev_btn == button && self.click_count > 0 => {
                        self.click_count
                    }
                    _ => 1,
                }
            }
        };

        let kind = match (button, state) {
            (MouseButton::Left, ButtonState::Pressed) => MacOsMouseEventKind::LeftDown,
            (MouseButton::Left, ButtonState::Released) => MacOsMouseEventKind::LeftUp,
            (MouseButton::Right, ButtonState::Pressed) => MacOsMouseEventKind::RightDown,
            (MouseButton::Right, ButtonState::Released) => MacOsMouseEventKind::RightUp,
            (MouseButton::Middle, ButtonState::Pressed) => MacOsMouseEventKind::OtherDown(2),
            (MouseButton::Middle, ButtonState::Released) => MacOsMouseEventKind::OtherUp(2),
            (MouseButton::Back, ButtonState::Pressed) => MacOsMouseEventKind::OtherDown(3),
            (MouseButton::Back, ButtonState::Released) => MacOsMouseEventKind::OtherUp(3),
            (MouseButton::Forward, ButtonState::Pressed) => MacOsMouseEventKind::OtherDown(4),
            (MouseButton::Forward, ButtonState::Released) => MacOsMouseEventKind::OtherUp(4),
        };

        MacOsPlannedEvent::Mouse {
            kind,
            x,
            y,
            click_state,
        }
    }

    /// Plans a pixel-unit scroll event from 1/120th detent deltas, returning `None` when both
    /// deltas are zero. Small non-zero deltas clamp to `±1` pixel so smooth scrolling never drops.
    #[must_use]
    pub fn plan_scroll(&mut self, dx_120: i32, dy_120: i32) -> Option<MacOsPlannedEvent> {
        if dx_120 == 0 && dy_120 == 0 {
            return None;
        }
        Some(MacOsPlannedEvent::Scroll {
            delta_x_px: scale_scroll_120_to_px(dx_120),
            delta_y_px: scale_scroll_120_to_px(dy_120),
        })
    }

    /// Plans a keyboard transition from a Linux evdev keycode into a macOS virtual keycode event.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `evdev_code` has no macOS virtual keycode
    /// mapping in [`evdev_to_mac_keycode`].
    pub fn plan_key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        modifiers: ModifierFlags,
    ) -> Result<MacOsPlannedEvent, InputError> {
        let mac_keycode = evdev_to_mac_keycode(evdev_code).ok_or_else(|| {
            InputError::InvalidArgument(format!(
                "unsupported Linux evdev keycode for macOS CoreGraphics: {evdev_code}"
            ))
        })?;

        let key_down = match state {
            KeyState::Pressed | KeyState::Repeat => {
                self.pressed_keys.insert(mac_keycode);
                true
            }
            KeyState::Released => {
                self.pressed_keys.remove(&mac_keycode);
                false
            }
        };
        self.active_modifiers = modifiers;

        Ok(MacOsPlannedEvent::Key {
            mac_keycode,
            key_down,
            flags: modifier_flags_to_cg_flags(modifiers)
                | hardware_extra_flags_for_mac_keycode(mac_keycode),
        })
    }

    /// Plans one or more [`MacOsPlannedEvent::UnicodeText`] events for `text`, splitting into
    /// chunks of at most [`MAX_CG_UNICODE_UTF16_UNITS`] (20) UTF-16 code units without ever
    /// splitting a surrogate pair.
    ///
    /// # Errors
    ///
    /// Returns [`InputError::InvalidArgument`] if `text` is empty.
    pub fn plan_unicode_text(&mut self, text: &str) -> Result<Vec<MacOsPlannedEvent>, InputError> {
        if text.is_empty() {
            return Err(InputError::InvalidArgument(
                "unicode text payload must not be empty".to_owned(),
            ));
        }

        let mut events = Vec::new();
        let mut chunk = Vec::with_capacity(MAX_CG_UNICODE_UTF16_UNITS);
        let mut buf = [0u16; 2];

        for ch in text.chars() {
            let encoded = ch.encode_utf16(&mut buf);
            if chunk.len() + encoded.len() > MAX_CG_UNICODE_UTF16_UNITS && !chunk.is_empty() {
                events.push(MacOsPlannedEvent::UnicodeText {
                    utf16_units: std::mem::take(&mut chunk),
                });
            }
            chunk.extend_from_slice(encoded);
        }

        if !chunk.is_empty() {
            events.push(MacOsPlannedEvent::UnicodeText { utf16_units: chunk });
        }

        Ok(events)
    }

    /// Translates an incoming `QM3T` multitouch [`TouchpadContact`] snapshot into native macOS
    /// shortcut key chords (`Ctrl+Arrow` for 3/4-finger Mission Control, App Exposé, and Space
    /// swipes; `Cmd+=` / `Cmd+-` for 2-finger pinch-to-zoom).
    ///
    /// An empty `contacts` slice signals finger lift and resets gesture state.
    pub fn plan_touchpad_frame(&mut self, contacts: &[TouchpadContact]) -> Vec<MacOsPlannedEvent> {
        let count = contacts.len();
        if count < 2 {
            self.touchpad_gesture.reset();
            return Vec::new();
        }

        let inv_max = 1.0 / f64::from(u16::MAX);
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        for c in contacts {
            sum_x += f64::from(c.x_norm) * inv_max;
            sum_y += f64::from(c.y_norm) * inv_max;
        }
        let centroid = (sum_x / count as f64, sum_y / count as f64);

        let spread = if count == 2 {
            let dx = (f64::from(contacts[1].x_norm) - f64::from(contacts[0].x_norm)) * inv_max;
            let dy = (f64::from(contacts[1].y_norm) - f64::from(contacts[0].y_norm)) * inv_max;
            dx.hypot(dy)
        } else {
            0.0
        };

        if self.touchpad_gesture.active_finger_count != count {
            let preserve_swipe_lock = self.touchpad_gesture.active_finger_count >= 3
                && count >= 3
                && self.touchpad_gesture.swipe_triggered;
            self.touchpad_gesture.active_finger_count = count;
            self.touchpad_gesture.start_centroid = centroid;
            self.touchpad_gesture.start_spread = spread;
            self.touchpad_gesture.swipe_triggered = preserve_swipe_lock;
            self.touchpad_gesture.pinch_steps_emitted = 0;
            return Vec::new();
        }

        if count >= 3 {
            if self.touchpad_gesture.swipe_triggered {
                return Vec::new();
            }
            let dx = centroid.0 - self.touchpad_gesture.start_centroid.0;
            let dy = centroid.1 - self.touchpad_gesture.start_centroid.1;
            if dx.abs().max(dy.abs()) < TOUCHPAD_SWIPE_THRESHOLD {
                return Vec::new();
            }
            self.touchpad_gesture.swipe_triggered = true;

            let arrow_keycode = if dy.abs() >= dx.abs() {
                if dy < 0.0 {
                    mac::VK_UP_ARROW
                } else {
                    mac::VK_DOWN_ARROW
                }
            } else if dx < 0.0 {
                // Natural macOS trackpad swipe left moves to the Space on the right.
                mac::VK_RIGHT_ARROW
            } else {
                mac::VK_LEFT_ARROW
            };
            return plan_key_chord(mac::VK_CONTROL, MacOsModifierMask::CONTROL.0, arrow_keycode);
        }

        // 2-finger pinch-to-zoom (`count == 2`).
        if self.touchpad_gesture.start_spread < TOUCHPAD_PINCH_MIN_START_SPREAD
            || spread <= f64::EPSILON
        {
            return Vec::new();
        }
        let ratio = spread / self.touchpad_gesture.start_spread;
        let step_log = TOUCHPAD_PINCH_STEP_RATIO.ln_1p();
        let target_steps = (ratio.ln() / step_log).trunc() as i32;
        let delta = (target_steps - self.touchpad_gesture.pinch_steps_emitted).clamp(
            -TOUCHPAD_PINCH_MAX_STEPS_PER_FRAME,
            TOUCHPAD_PINCH_MAX_STEPS_PER_FRAME,
        );
        if delta == 0 {
            return Vec::new();
        }
        self.touchpad_gesture.pinch_steps_emitted += delta;

        let keycode = if delta > 0 {
            mac::VK_ANSI_EQUAL
        } else {
            mac::VK_ANSI_MINUS
        };
        let mut events = Vec::with_capacity(delta.unsigned_abs() as usize * 4);
        for _ in 0..delta.unsigned_abs() {
            events.extend(plan_key_chord(
                mac::VK_COMMAND,
                MacOsModifierMask::COMMAND.0,
                keycode,
            ));
        }
        events
    }

    /// Plans key-up and mouse-up events for every currently held key and button, then resets all
    /// tracked pressed state.
    pub fn plan_release_all(&mut self) -> Vec<MacOsPlannedEvent> {
        self.touchpad_gesture.reset();
        let mut events = Vec::with_capacity(self.pressed_keys.len() + self.pressed_buttons.len());

        let held_keys: Vec<u16> = self.pressed_keys.iter().copied().collect();
        self.pressed_keys.clear();
        for mac_keycode in held_keys {
            events.push(MacOsPlannedEvent::Key {
                mac_keycode,
                key_down: false,
                flags: 0,
            });
        }

        let ordered_buttons = [
            (MouseButton::Left, MacOsMouseEventKind::LeftUp),
            (MouseButton::Right, MacOsMouseEventKind::RightUp),
            (MouseButton::Middle, MacOsMouseEventKind::OtherUp(2)),
            (MouseButton::Back, MacOsMouseEventKind::OtherUp(3)),
            (MouseButton::Forward, MacOsMouseEventKind::OtherUp(4)),
        ];
        let (x, y) = self.cursor_pos;
        for (button, kind) in ordered_buttons {
            if self.pressed_buttons.remove(&button) {
                events.push(MacOsPlannedEvent::Mouse {
                    kind,
                    x,
                    y,
                    click_state: 0,
                });
            }
        }
        self.pressed_buttons.clear();
        self.active_modifiers = ModifierFlags::empty();
        self.last_click = None;
        self.click_count = 0;

        events
    }
}

fn scale_scroll_120_to_px(delta_120: i32) -> i32 {
    if delta_120 == 0 {
        return 0;
    }
    let scaled = (i64::from(delta_120) * SCROLL_PIXELS_PER_DETENT) / SCROLL_DETENT_UNITS;
    let clamped = if delta_120 > 0 {
        scaled.max(1)
    } else {
        scaled.min(-1)
    };
    clamped.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Input routing strategy when targeting a single macOS Seamless App window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MacOsWindowInputMode {
    /// Deliver window-targeted events directly to the owning process without moving the
    /// physical Mac cursor or raising the window.
    #[default]
    Background,
    /// Activate the target application on incoming input and post events at global display
    /// coordinates inside the window's live bounds so hover, tooltips, and menus work natively.
    Foreground,
}

/// Configuration for establishing a live [`MacOsCgEventInjector`] session.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MacOsInputConfig {
    /// Optional CoreGraphics display identifier (`CGDirectDisplayID`). When `None`, the main
    /// display (`CGMainDisplayID()`) is targeted.
    pub display_id: Option<u32>,
    /// Optional explicit display bounds overriding `CGDisplayBounds(display_id)`.
    pub bounds_override: Option<CgDisplayBounds>,
}

impl MacOsInputConfig {
    /// Creates a [`MacOsInputConfig`] targeting the primary macOS display without bounds override.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            display_id: None,
            bounds_override: None,
        }
    }
}

#[cfg(target_os = "macos")]
mod ffi {
    use std::ffi::c_void;
    use std::ptr;

    pub type CGEventRef = *mut c_void;
    pub type CGEventSourceRef = *mut c_void;
    pub type CFTypeRef = *const c_void;

    pub const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
    pub const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
    pub const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    pub const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    pub const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE: i32 = 1;
    pub const K_CG_HID_EVENT_TAP: u32 = 0;
    pub const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;

    pub const WINDOW_NUMBER: u32 = 51;
    pub const WINDOW_UNDER_POINTER: u32 = 91;
    pub const WINDOW_UNDER_POINTER_HANDLING_EVENT: u32 = 92;

    pub type SetWindowLocation = unsafe extern "C" fn(CGEventRef, CGPoint);

    // AppKit requires window-local coordinates. This CoreGraphics export is
    // undocumented, so resolve it only for app sessions and fail closed.
    pub fn window_location_setter() -> Option<SetWindowLocation> {
        // SAFETY: The symbol has the supplied C ABI and CoreGraphics stays linked.
        unsafe {
            let ptr = libc::dlsym(libc::RTLD_DEFAULT, c"CGEventSetWindowLocation".as_ptr());
            (!ptr.is_null()).then(|| std::mem::transmute::<*mut c_void, SetWindowLocation>(ptr))
        }
    }

    // Allows a headless background CLI (`quickmote-cli host`) to unhide a cursor hidden by another
    // process via `CGDisplayShowCursor`. Resolved dynamically so linking never depends on private
    // SkyLight symbols.
    pub fn enable_background_cursor_control() -> bool {
        type CgsMainConnectionId = unsafe extern "C" fn() -> i32;
        type CgsSetConnectionProperty =
            unsafe extern "C" fn(i32, i32, CFTypeRef, CFTypeRef) -> i32;
        // SAFETY: Dynamically resolved CoreGraphics/SkyLight C functions are checked for null,
        // CFString key is checked and released via `CFRelease`, and CoreGraphics stays linked.
        unsafe {
            let main_cid_ptr = libc::dlsym(libc::RTLD_DEFAULT, c"CGSMainConnectionID".as_ptr());
            let set_prop_ptr =
                libc::dlsym(libc::RTLD_DEFAULT, c"CGSSetConnectionProperty".as_ptr());
            if main_cid_ptr.is_null() || set_prop_ptr.is_null() {
                return false;
            }
            let main_cid: CgsMainConnectionId =
                std::mem::transmute::<*mut c_void, CgsMainConnectionId>(main_cid_ptr);
            let set_prop: CgsSetConnectionProperty =
                std::mem::transmute::<*mut c_void, CgsSetConnectionProperty>(set_prop_ptr);
            let cid = main_cid();
            if cid == 0 {
                return false;
            }
            let key = CFStringCreateWithCString(
                ptr::null(),
                c"SetsCursorInBackground".as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if key.is_null() {
                return false;
            }
            let err = set_prop(cid, cid, key, kCFBooleanTrue);
            CFRelease(key);
            err == 0
        }
    }

    // Queries `CGCursorIsVisible()` dynamically (`boolean_t` -> `u32`) so macOS 26/27 SDK
    // deprecation headers do not break builds while still detecting hidden/obscured cursor states.
    pub fn cursor_is_visible() -> Option<bool> {
        type CgCursorIsVisible = unsafe extern "C" fn() -> u32;
        static FN: std::sync::OnceLock<Option<CgCursorIsVisible>> = std::sync::OnceLock::new();
        let query = (*FN.get_or_init(|| {
            // SAFETY: `CGCursorIsVisible` takes no arguments and returns `boolean_t` (`u32`).
            unsafe {
                let ptr = libc::dlsym(libc::RTLD_DEFAULT, c"CGCursorIsVisible".as_ptr());
                (!ptr.is_null()).then(|| std::mem::transmute::<*mut c_void, CgCursorIsVisible>(ptr))
            }
        }))?;
        // SAFETY: Read-only CoreGraphics query with no pointer arguments.
        Some(unsafe { query() != 0 })
    }

    pub fn current_cursor_location() -> Option<CGPoint> {
        // SAFETY: `CGEventCreate(NULL)` allocates an event snapshot with the current mouse
        // location; checked for null and released via `CFRelease`.
        unsafe {
            let ev = CGEventCreate(ptr::null_mut());
            if ev.is_null() {
                return None;
            }
            let loc = CGEventGetLocation(ev);
            CFRelease(ev.cast());
            (loc.x.is_finite() && loc.y.is_finite()).then_some(loc)
        }
    }

    pub const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
    pub const K_CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;

    pub const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
    pub const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
    pub const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
    pub const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
    pub const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
    pub const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
    pub const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
    pub const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
    pub const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
    pub const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
    pub const K_CG_EVENT_FLAGS_CHANGED: u32 = 12;

    pub const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
    pub const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CGPoint {
        pub x: f64,
        pub y: f64,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CGSize {
        pub width: f64,
        pub height: f64,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CGRect {
        pub origin: CGPoint,
        pub size: CGSize,
    }

    extern "C" {
        pub fn AXIsProcessTrusted() -> u8;
        pub fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
        pub fn AXUIElementCopyAttributeValue(
            element: CFTypeRef,
            attribute: CFTypeRef,
            value: *mut CFTypeRef,
        ) -> i32;
        pub fn AXUIElementSetAttributeValue(
            element: CFTypeRef,
            attribute: CFTypeRef,
            value: CFTypeRef,
        ) -> i32;
        pub static kCFBooleanTrue: CFTypeRef;
        pub fn CFStringCreateWithCString(
            alloc: CFTypeRef,
            c_str: *const i8,
            encoding: u32,
        ) -> CFTypeRef;
        pub fn CFEqual(cf1: CFTypeRef, cf2: CFTypeRef) -> u8;
        pub fn CGMainDisplayID() -> u32;
        pub fn CGDisplayBounds(display: u32) -> CGRect;
        pub fn CGDisplayShowCursor(display: u32) -> i32;
        pub fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
        pub fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
        pub fn CGEventSourceCreate(state_id: i32) -> CGEventSourceRef;
        pub fn CGEventCreateMouseEvent(
            source: CGEventSourceRef,
            mouse_type: u32,
            mouse_cursor_position: CGPoint,
            mouse_button: u32,
        ) -> CGEventRef;
        pub fn CGEventCreateScrollWheelEvent2(
            source: CGEventSourceRef,
            units: u32,
            wheel_count: u32,
            wheel1: i32,
            wheel2: i32,
            wheel3: i32,
        ) -> CGEventRef;
        pub fn CGEventCreateKeyboardEvent(
            source: CGEventSourceRef,
            virtual_key: u16,
            key_down: bool,
        ) -> CGEventRef;
        pub fn CGEventKeyboardSetUnicodeString(
            event: CGEventRef,
            string_length: usize,
            unicode_string: *const u16,
        );
        pub fn CGEventSetType(event: CGEventRef, event_type: u32);
        pub fn CGEventSetFlags(event: CGEventRef, flags: u64);
        pub fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
        pub fn CGEventSetLocation(event: CGEventRef, point: CGPoint);
        pub fn CGEventPostToPid(pid: i32, event: CGEventRef);
        pub static kCGWindowOwnerPID: CFTypeRef;
        pub static kCGWindowBounds: CFTypeRef;
        pub fn CGWindowListCopyWindowInfo(options: u32, window_id: u32) -> CFTypeRef;
        pub fn CFArrayGetCount(array: CFTypeRef) -> isize;
        pub fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
        pub fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        pub fn CFNumberGetValue(number: CFTypeRef, kind: isize, out: *mut i32) -> u8;
        pub fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut CGRect) -> bool;
        pub fn CGEventPost(tap: u32, event: CGEventRef);
        pub fn CFRelease(cf: CFTypeRef);
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
struct WindowTarget {
    id: u32,
    pid: i32,
    mode: MacOsWindowInputMode,
    #[cfg(target_os = "macos")]
    set_location: Option<ffi::SetWindowLocation>,
}

#[cfg(target_os = "macos")]
impl WindowTarget {
    fn activate_application(self) {
        // SAFETY: Accessibility trust is verified at connect time; all CoreFoundation
        // objects created or copied here are null-checked and released before returning.
        unsafe {
            let app = ffi::AXUIElementCreateApplication(self.pid);
            if app.is_null() {
                return;
            }
            let attr = ffi::CFStringCreateWithCString(
                ptr::null(),
                c"AXFrontmost".as_ptr(),
                ffi::K_CF_STRING_ENCODING_UTF8,
            );
            if !attr.is_null() {
                let mut current: ffi::CFTypeRef = ptr::null();
                let is_frontmost = ffi::AXUIElementCopyAttributeValue(app, attr, &mut current) == 0
                    && !current.is_null()
                    && ffi::CFEqual(current, ffi::kCFBooleanTrue) != 0;
                if !current.is_null() {
                    ffi::CFRelease(current);
                }
                if !is_frontmost {
                    let _ = ffi::AXUIElementSetAttributeValue(app, attr, ffi::kCFBooleanTrue);
                }
                ffi::CFRelease(attr);
            }
            ffi::CFRelease(app);
        }
    }

    fn current_bounds(self) -> Option<CgDisplayBounds> {
        // SAFETY: The one-window query owns the returned array. Both dictionary values
        // are borrowed until CFRelease. CoreGraphics defines their types for these keys.
        unsafe {
            let list = ffi::CGWindowListCopyWindowInfo(
                ffi::K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
                self.id,
            );
            if list.is_null() {
                return None;
            }
            let mut pid = 0;
            let mut rect = std::mem::zeroed::<ffi::CGRect>();
            let valid = if ffi::CFArrayGetCount(list) == 1 {
                let info = ffi::CFArrayGetValueAtIndex(list, 0);
                let owner = ffi::CFDictionaryGetValue(info, ffi::kCGWindowOwnerPID);
                let bounds = ffi::CFDictionaryGetValue(info, ffi::kCGWindowBounds);
                !owner.is_null()
                    && !bounds.is_null()
                    && ffi::CFNumberGetValue(owner, ffi::K_CF_NUMBER_SINT32_TYPE, &mut pid) != 0
                    && pid == self.pid
                    && ffi::CGRectMakeWithDictionaryRepresentation(bounds, &mut rect)
            } else {
                false
            };
            ffi::CFRelease(list);
            if !valid {
                return None;
            }
            CgDisplayBounds::new(
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height,
            )
            .ok()
        }
    }
}

/// Live macOS host [`InputInjector`] backed by Apple CoreGraphics (`CGEvent`) APIs.
///
/// On non-macOS platforms, [`MacOsCgEventInjector::connect`] immediately returns
/// [`InputError::UnsupportedPlatform`].
#[derive(Debug)]
pub struct MacOsCgEventInjector {
    #[cfg(target_os = "macos")]
    planner: MacOsEventPlanner,
    #[cfg(target_os = "macos")]
    display_id: u32,
    #[cfg(target_os = "macos")]
    cursor_reveal: MacOsCursorRevealTracker,
    #[cfg(target_os = "macos")]
    window: Option<WindowTarget>,
    #[cfg(target_os = "macos")]
    last_window_check: Option<Instant>,
    #[cfg(target_os = "macos")]
    last_activation_check: Option<Instant>,
    #[cfg(target_os = "macos")]
    event_source: *mut c_void,
    #[cfg(target_os = "macos")]
    started_at: Instant,
    #[cfg(target_os = "macos")]
    stopped: bool,
    #[cfg(not(target_os = "macos"))]
    bounds: CgDisplayBounds,
}

// SAFETY: `MacOsCgEventInjector` has exclusive ownership of its CoreFoundation `CGEventSourceRef`
// handle (`event_source`), which is only accessed via `&mut self` methods and released once in
// `stop()` / `Drop`.
#[cfg(target_os = "macos")]
unsafe impl Send for MacOsCgEventInjector {}

impl MacOsCgEventInjector {
    /// Returns `true` if the current process holds macOS Accessibility permission
    /// (`AXIsProcessTrusted()`). Always returns `false` on non-macOS platforms.
    #[must_use]
    pub fn is_accessibility_trusted() -> bool {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: `AXIsProcessTrusted` is a read-only ApplicationServices query with no
            // pointer arguments or aliasing requirements.
            unsafe { ffi::AXIsProcessTrusted() != 0 }
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// Initializes a live macOS CoreGraphics (`CGEvent`) host input injector.
    ///
    /// # Errors
    ///
    /// - Returns [`InputError::UnsupportedPlatform`] on non-macOS operating systems.
    /// - Returns [`InputError::InvalidArgument`] if `config.bounds_override` or the queried display
    ///   bounds are invalid.
    /// - Returns [`InputError::PermissionDenied`] when macOS Accessibility permission is not
    ///   granted in System Settings -> Privacy & Security -> Accessibility.
    /// - Returns [`InputError::BackendUnavailable`] if CoreGraphics fails to create a
    ///   `CGEventSource`.
    pub fn connect(config: MacOsInputConfig) -> Result<Self, InputError> {
        Self::connect_target(config, None)
    }

    /// Routes events only to the local process owning the captured window without moving the
    /// physical Mac cursor ([`MacOsWindowInputMode::Background`]).
    ///
    /// # Errors
    ///
    /// Rejects missing identities, invalid bounds and the same failures as [`Self::connect`].
    pub fn connect_window(id: u32, pid: i32, bounds: CgDisplayBounds) -> Result<Self, InputError> {
        Self::connect_window_with_mode(id, pid, bounds, MacOsWindowInputMode::Background)
    }

    /// Routes events to the captured macOS app window using the requested [`MacOsWindowInputMode`].
    ///
    /// # Errors
    ///
    /// Rejects missing identities, invalid bounds and the same failures as [`Self::connect`].
    pub fn connect_window_with_mode(
        id: u32,
        pid: i32,
        bounds: CgDisplayBounds,
        mode: MacOsWindowInputMode,
    ) -> Result<Self, InputError> {
        if id == 0 || pid <= 0 {
            return Err(InputError::InvalidArgument(
                "Invalid macOS app window identity".into(),
            ));
        }
        bounds.validate()?;
        #[cfg(target_os = "macos")]
        let set_location = match mode {
            MacOsWindowInputMode::Background => {
                Some(ffi::window_location_setter().ok_or_else(|| {
                    InputError::BackendUnavailable("macOS window-local input is unavailable".into())
                })?)
            }
            MacOsWindowInputMode::Foreground => None,
        };
        Self::connect_target(
            MacOsInputConfig {
                display_id: None,
                bounds_override: Some(bounds),
            },
            Some(WindowTarget {
                id,
                pid,
                mode,
                #[cfg(target_os = "macos")]
                set_location,
            }),
        )
    }

    fn connect_target(
        config: MacOsInputConfig,
        window: Option<WindowTarget>,
    ) -> Result<Self, InputError> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (config, window);
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }

        #[cfg(target_os = "macos")]
        {
            if let Some(bounds) = config.bounds_override {
                bounds.validate()?;
            }

            if !Self::is_accessibility_trusted() {
                return Err(InputError::PermissionDenied(
                    "macOS Accessibility permission is required for remote input injection; \
                     enable this binary in System Settings -> Privacy & Security -> Accessibility"
                        .to_owned(),
                ));
            }

            // SAFETY: `CGMainDisplayID` is a read-only CoreGraphics display query.
            let display_id = config
                .display_id
                .unwrap_or_else(|| unsafe { ffi::CGMainDisplayID() });
            let bounds = match config.bounds_override {
                Some(override_bounds) => override_bounds,
                None => {
                    // SAFETY: `CGDisplayBounds` is a read-only CoreGraphics display query taking
                    // value types.
                    let rect = unsafe { ffi::CGDisplayBounds(display_id) };
                    CgDisplayBounds::new(
                        rect.origin.x,
                        rect.origin.y,
                        rect.size.width,
                        rect.size.height,
                    )?
                }
            };

            let planner = MacOsEventPlanner::new(bounds)?;

            let state_id = if matches!(
                window.map(|w| w.mode),
                Some(MacOsWindowInputMode::Background)
            ) {
                ffi::K_CG_EVENT_SOURCE_STATE_PRIVATE
            } else {
                ffi::K_CG_EVENT_SOURCE_STATE_HID_SYSTEM_STATE
            };
            // SAFETY: `CGEventSourceCreate` returns a newly owned `CGEventSourceRef` or NULL.
            let event_source = unsafe { ffi::CGEventSourceCreate(state_id) };
            if event_source.is_null() {
                return Err(InputError::BackendUnavailable(
                    "CoreGraphics CGEventSourceCreate returned null".to_owned(),
                ));
            }
            if window.is_none() {
                let _ = ffi::enable_background_cursor_control();
            }

            Ok(Self {
                planner,
                display_id,
                cursor_reveal: MacOsCursorRevealTracker::new(),
                window,
                last_window_check: None,
                last_activation_check: None,
                event_source,
                started_at: Instant::now(),
                stopped: false,
            })
        }
    }

    /// Returns the active display bounds used for normalized-to-CoreGraphics coordinate mapping.
    #[must_use]
    pub const fn bounds(&self) -> CgDisplayBounds {
        #[cfg(target_os = "macos")]
        {
            self.planner.bounds()
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.bounds
        }
    }

    #[cfg(target_os = "macos")]
    fn ensure_active(&self) -> Result<*mut c_void, InputError> {
        if self.stopped || self.event_source.is_null() {
            return Err(InputError::BackendUnavailable(
                "macOS CGEvent injector has been stopped".to_owned(),
            ));
        }
        Ok(self.event_source)
    }

    #[cfg(target_os = "macos")]
    fn prepare_input(&mut self, motion: bool) -> Result<(), InputError> {
        self.ensure_active()?;
        if let Some(window) = self.window {
            let needs_bounds_refresh = !motion
                || !self
                    .last_window_check
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(32));
            if needs_bounds_refresh {
                self.last_window_check = None;
                self.planner.bounds = window.current_bounds().ok_or_else(|| {
                    InputError::BackendUnavailable(
                        "Captured macOS window is no longer available".into(),
                    )
                })?;
                self.last_window_check = Some(Instant::now());
            }
            if window.mode == MacOsWindowInputMode::Foreground {
                let throttle = if motion {
                    Duration::from_millis(250)
                } else {
                    Duration::from_millis(120)
                };
                if !self
                    .last_activation_check
                    .is_some_and(|t| t.elapsed() < throttle)
                {
                    window.activate_application();
                    self.last_activation_check = Some(Instant::now());
                }
            }
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn is_background_window(&self) -> bool {
        matches!(
            self.window.map(|w| w.mode),
            Some(MacOsWindowInputMode::Background)
        )
    }

    #[cfg(target_os = "macos")]
    fn post_event(&self, event: ffi::CGEventRef, pointer: bool) {
        // SAFETY: All callers pass live, non-null events. Never retry a background-mode
        // window event at the HID tap, even if the app ignores hover while unfocused.
        unsafe {
            if let Some(window) = self.window {
                if window.mode == MacOsWindowInputMode::Background {
                    if pointer {
                        let bounds = self.planner.bounds();
                        let (x, y) = self.planner.cursor_pos();
                        let local = ffi::CGPoint {
                            x: x - bounds.origin_x,
                            y: y - bounds.origin_y,
                        };
                        // The hit-test fields alone leave NSEvent.windowNumber at zero.
                        for field in [
                            ffi::WINDOW_NUMBER,
                            ffi::WINDOW_UNDER_POINTER,
                            ffi::WINDOW_UNDER_POINTER_HANDLING_EVENT,
                        ] {
                            ffi::CGEventSetIntegerValueField(event, field, i64::from(window.id));
                        }
                        if let Some(set_location) = window.set_location {
                            set_location(event, local);
                        }
                    }
                    ffi::CGEventPostToPid(window.pid, event);
                    return;
                }
            }
            ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, event);
        }
    }

    #[cfg(target_os = "macos")]
    fn ensure_desktop_cursor_visible(
        &mut self,
        source: ffi::CGEventSourceRef,
        fallback_point: ffi::CGPoint,
    ) {
        if self.window.is_some() {
            return;
        }
        let now_ms = self
            .started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        if !self
            .cursor_reveal
            .should_reveal(now_ms, ffi::cursor_is_visible())
        {
            return;
        }
        // SAFETY: `source` is a valid non-null `CGEventSourceRef`. `CGDisplayShowCursor`
        // (enabled for background CLIs via `SetsCursorInBackground` at connect time) clears
        // explicit `CGDisplayHideCursor` / `NSCursor.hide` states without underflowing, and the
        // zero-distance `kCGEventMouseMoved` at the current location clears `CGSObscureCursor`
        // (`Revealed cursor for mouse activity`) so `ScreenCaptureKit` renders the cursor.
        unsafe {
            let _ = ffi::CGDisplayShowCursor(self.display_id);
            let current_pt = ffi::current_cursor_location().unwrap_or(fallback_point);
            let wake = ffi::CGEventCreateMouseEvent(
                source,
                ffi::K_CG_EVENT_MOUSE_MOVED,
                current_pt,
                ffi::K_CG_MOUSE_BUTTON_LEFT,
            );
            if !wake.is_null() {
                ffi::CGEventPost(ffi::K_CG_HID_EVENT_TAP, wake);
                ffi::CFRelease(wake.cast());
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn post_planned_event(&mut self, event: &MacOsPlannedEvent) -> Result<(), InputError> {
        let source = self.ensure_active()?;
        match event {
            MacOsPlannedEvent::Mouse {
                kind,
                x,
                y,
                click_state,
            } => {
                let (event_type, button, other_button_number) = match *kind {
                    MacOsMouseEventKind::Moved => (
                        ffi::K_CG_EVENT_MOUSE_MOVED,
                        ffi::K_CG_MOUSE_BUTTON_LEFT,
                        None,
                    ),
                    MacOsMouseEventKind::LeftDown => (
                        ffi::K_CG_EVENT_LEFT_MOUSE_DOWN,
                        ffi::K_CG_MOUSE_BUTTON_LEFT,
                        None,
                    ),
                    MacOsMouseEventKind::LeftUp => (
                        ffi::K_CG_EVENT_LEFT_MOUSE_UP,
                        ffi::K_CG_MOUSE_BUTTON_LEFT,
                        None,
                    ),
                    MacOsMouseEventKind::LeftDragged => (
                        ffi::K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                        ffi::K_CG_MOUSE_BUTTON_LEFT,
                        None,
                    ),
                    MacOsMouseEventKind::RightDown => (
                        ffi::K_CG_EVENT_RIGHT_MOUSE_DOWN,
                        ffi::K_CG_MOUSE_BUTTON_RIGHT,
                        None,
                    ),
                    MacOsMouseEventKind::RightUp => (
                        ffi::K_CG_EVENT_RIGHT_MOUSE_UP,
                        ffi::K_CG_MOUSE_BUTTON_RIGHT,
                        None,
                    ),
                    MacOsMouseEventKind::RightDragged => (
                        ffi::K_CG_EVENT_RIGHT_MOUSE_DRAGGED,
                        ffi::K_CG_MOUSE_BUTTON_RIGHT,
                        None,
                    ),
                    MacOsMouseEventKind::OtherDown(num) => (
                        ffi::K_CG_EVENT_OTHER_MOUSE_DOWN,
                        num.max(0) as u32,
                        Some(num),
                    ),
                    MacOsMouseEventKind::OtherUp(num) => {
                        (ffi::K_CG_EVENT_OTHER_MOUSE_UP, num.max(0) as u32, Some(num))
                    }
                    MacOsMouseEventKind::OtherDragged(num) => (
                        ffi::K_CG_EVENT_OTHER_MOUSE_DRAGGED,
                        num.max(0) as u32,
                        Some(num),
                    ),
                };

                let point = ffi::CGPoint { x: *x, y: *y };
                self.ensure_desktop_cursor_visible(source, point);
                // SAFETY: `source` is a valid non-null `CGEventSourceRef`; the returned event is
                // checked for null and released via `CFRelease` immediately after posting.
                unsafe {
                    let cg_event = ffi::CGEventCreateMouseEvent(source, event_type, point, button);
                    if cg_event.is_null() {
                        return Err(InputError::InjectionFailed(
                            "CGEventCreateMouseEvent returned null".to_owned(),
                        ));
                    }
                    if *click_state > 0 {
                        ffi::CGEventSetIntegerValueField(
                            cg_event,
                            ffi::K_CG_MOUSE_EVENT_CLICK_STATE,
                            *click_state,
                        );
                    }
                    if let Some(button_number) = other_button_number {
                        ffi::CGEventSetIntegerValueField(
                            cg_event,
                            ffi::K_CG_MOUSE_EVENT_BUTTON_NUMBER,
                            button_number,
                        );
                    }
                    let active_cg_flags =
                        modifier_flags_to_cg_flags(self.planner.active_modifiers());
                    if self.is_background_window() || active_cg_flags != 0 {
                        ffi::CGEventSetFlags(cg_event, active_cg_flags);
                    }
                    self.post_event(cg_event, true);
                    ffi::CFRelease(cg_event.cast());
                }
                Ok(())
            }
            MacOsPlannedEvent::Scroll {
                delta_x_px,
                delta_y_px,
            } => {
                // SAFETY: `CGEventCreateScrollWheelEvent2` is non-variadic, `source` is valid, and
                // the returned event is checked for null and released via `CFRelease`.
                unsafe {
                    let cg_event = ffi::CGEventCreateScrollWheelEvent2(
                        source,
                        ffi::K_CG_SCROLL_EVENT_UNIT_PIXEL,
                        2,
                        *delta_y_px,
                        *delta_x_px,
                        0,
                    );
                    if cg_event.is_null() {
                        return Err(InputError::InjectionFailed(
                            "CGEventCreateScrollWheelEvent2 returned null".to_owned(),
                        ));
                    }
                    let active_cg_flags =
                        modifier_flags_to_cg_flags(self.planner.active_modifiers());
                    if self.is_background_window() || active_cg_flags != 0 {
                        ffi::CGEventSetFlags(cg_event, active_cg_flags);
                    }
                    if self.window.is_some() {
                        let (x, y) = self.planner.cursor_pos();
                        ffi::CGEventSetLocation(cg_event, ffi::CGPoint { x, y });
                    }
                    self.post_event(cg_event, true);
                    ffi::CFRelease(cg_event.cast());
                }
                Ok(())
            }
            MacOsPlannedEvent::Key {
                mac_keycode,
                key_down,
                flags,
            } => {
                // SAFETY: `source` is a valid `CGEventSourceRef`; the created event is verified
                // non-null, configured, posted, and released via `CFRelease`.
                unsafe {
                    let cg_event = ffi::CGEventCreateKeyboardEvent(source, *mac_keycode, *key_down);
                    if cg_event.is_null() {
                        return Err(InputError::InjectionFailed(
                            "CGEventCreateKeyboardEvent returned null".to_owned(),
                        ));
                    }
                    if is_mac_modifier_keycode(*mac_keycode) {
                        ffi::CGEventSetType(cg_event, ffi::K_CG_EVENT_FLAGS_CHANGED);
                    }
                    ffi::CGEventSetFlags(cg_event, *flags);
                    self.post_event(cg_event, false);
                    ffi::CFRelease(cg_event.cast());
                }
                if self.window.is_none() {
                    self.cursor_reveal.mark_keyboard_activity();
                }
                Ok(())
            }
            MacOsPlannedEvent::UnicodeText { utf16_units } => {
                // SAFETY: `utf16_units` is a valid contiguous UTF-16 slice whose pointer and
                // length are passed to `CGEventKeyboardSetUnicodeString` while the slice is live;
                // both key-down and key-up events are checked for null and released via `CFRelease`.
                unsafe {
                    let down = ffi::CGEventCreateKeyboardEvent(source, 0, true);
                    if down.is_null() {
                        return Err(InputError::InjectionFailed(
                            "CGEventCreateKeyboardEvent (unicode down) returned null".to_owned(),
                        ));
                    }
                    ffi::CGEventSetFlags(down, 0);
                    ffi::CGEventKeyboardSetUnicodeString(
                        down,
                        utf16_units.len(),
                        utf16_units.as_ptr(),
                    );
                    self.post_event(down, false);
                    ffi::CFRelease(down.cast());

                    let up = ffi::CGEventCreateKeyboardEvent(source, 0, false);
                    if up.is_null() {
                        return Err(InputError::InjectionFailed(
                            "CGEventCreateKeyboardEvent (unicode up) returned null".to_owned(),
                        ));
                    }
                    ffi::CGEventSetFlags(up, 0);
                    ffi::CGEventKeyboardSetUnicodeString(
                        up,
                        utf16_units.len(),
                        utf16_units.as_ptr(),
                    );
                    self.post_event(up, false);
                    ffi::CFRelease(up.cast());
                }
                if self.window.is_none() {
                    self.cursor_reveal.mark_keyboard_activity();
                }
                Ok(())
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for MacOsCgEventInjector {
    fn drop(&mut self) {
        self.stop();
    }
}

impl InputInjector for MacOsCgEventInjector {
    fn backend_kind(&self) -> InputBackendKind {
        InputBackendKind::MacOsCgEvent
    }

    fn supports_touchpad_multitouch(&self) -> bool {
        true
    }

    fn inject_touchpad_frame(&mut self, contacts: &[TouchpadContact]) -> Result<(), InputError> {
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(false)?;
            let events = self.planner.plan_touchpad_frame(contacts);
            for (idx, event) in events.iter().enumerate() {
                if idx > 0 {
                    std::thread::sleep(GESTURE_CHORD_STEP_DELAY);
                }
                self.post_planned_event(event)?;
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = contacts;
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }
    }

    fn move_pointer_absolute(&mut self, x_norm: u16, y_norm: u16) -> Result<(), InputError> {
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(true)?;
            let planned = self.planner.plan_move_pointer(x_norm, y_norm);
            self.post_planned_event(&planned)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (x_norm, y_norm);
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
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
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(false)?;
            let now_ms = self
                .started_at
                .elapsed()
                .as_millis()
                .min(u128::from(u64::MAX)) as u64;
            let planned = self
                .planner
                .plan_mouse_button(button, state, x_norm, y_norm, now_ms);
            self.post_planned_event(&planned)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (button, state, x_norm, y_norm);
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }
    }

    fn scroll(&mut self, dx_120: i32, dy_120: i32) -> Result<(), InputError> {
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(false)?;
            if let Some(planned) = self.planner.plan_scroll(dx_120, dy_120) {
                self.post_planned_event(&planned)?;
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (dx_120, dy_120);
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }
    }

    fn key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(false)?;
            let planned = self.planner.plan_key_event(evdev_code, state, modifiers)?;
            self.post_planned_event(&planned)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (evdev_code, state, modifiers);
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }
    }

    fn unicode_text(&mut self, text: &str) -> Result<(), InputError> {
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(false)?;
            let events = self.planner.plan_unicode_text(text)?;
            for event in &events {
                self.post_planned_event(event)?;
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = text;
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        #[cfg(target_os = "macos")]
        {
            self.prepare_input(false)?;
            let events = self.planner.plan_release_all();
            let mut first_err: Option<InputError> = None;
            for event in &events {
                if let Err(err) = self.post_planned_event(event) {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
            if let Some(err) = first_err {
                return Err(err);
            }
            Ok(())
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(InputError::UnsupportedPlatform(
                "macOS CoreGraphics CGEvent input injection is only supported on macOS".to_owned(),
            ))
        }
    }

    fn stop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if !self.stopped {
                let _ = self.release_all();
                self.stopped = true;
            }
            if !self.event_source.is_null() {
                // SAFETY: `event_source` is owned exclusively by `self` and nulled immediately
                // after `CFRelease` so it is never double-freed.
                unsafe {
                    ffi::CFRelease(self.event_source.cast());
                }
                self.event_source = ptr::null_mut();
            }
        }
    }
}
