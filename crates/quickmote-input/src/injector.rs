//! Host-side input injection seam (`InputInjector`), deterministic recording fake, and no-op stub.

use std::collections::{BTreeSet, HashSet};
use std::fmt;

use quickmote_protocol::{
    ButtonState, InputEventPayload, KeyState, ModifierFlags, MouseButton, TouchpadContact,
};

use crate::error::InputError;

/// Active host input injection backend kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputBackendKind {
    /// Direct GNOME Mutter RemoteDesktop D-Bus backend (`org.gnome.Mutter.RemoteDesktop`).
    MutterRemoteDesktop,
    /// Cross-compositor XDG Desktop Portal RemoteDesktop backend (`org.freedesktop.portal.RemoteDesktop`).
    XdgRemoteDesktopPortal,
    /// Native macOS CoreGraphics (`CGEvent`) host input backend.
    MacOsCgEvent,
    /// Direct Linux X11 XTest (`libX11` + `libXtst`) host input backend for isolated X11 displays.
    X11XTest,
    /// Deterministic in-memory recording injector used for benchmarks and automated tests.
    Fake,
    /// Disabled no-op injector (`--input none`).
    Disabled,
}

impl InputBackendKind {
    /// Returns a canonical lowercase string identifier for logging, JSON output, and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MutterRemoteDesktop => "mutter-remote-desktop",
            Self::XdgRemoteDesktopPortal => "xdg-remote-desktop-portal",
            Self::MacOsCgEvent => "macos-cgevent",
            Self::X11XTest => "x11-xtest",
            Self::Fake => "fake",
            Self::Disabled => "disabled",
        }
    }
}

/// Host-side seam for injecting remote pointer, scroll, keyboard, and Unicode text events.
pub trait InputInjector: Send {
    /// Returns the kind of backend powering this injector.
    fn backend_kind(&self) -> InputBackendKind;

    /// Moves the host pointer to an absolute normalized coordinate (`0..=u16::MAX`).
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if the backend rejects or fails to inject the motion event.
    fn move_pointer_absolute(&mut self, x_norm: u16, y_norm: u16) -> Result<(), InputError>;

    /// Presses or releases a mouse button at the given normalized pointer coordinates.
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if the backend fails to inject the button transition.
    fn mouse_button(
        &mut self,
        button: MouseButton,
        state: ButtonState,
        x_norm: u16,
        y_norm: u16,
    ) -> Result<(), InputError>;

    /// Injects a scroll delta expressed in 1/120th detent units (`dx_120`, `dy_120`).
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if the backend fails to inject the scroll event.
    fn scroll(&mut self, dx_120: i32, dy_120: i32) -> Result<(), InputError>;

    /// Injects a physical Linux evdev keyboard transition.
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if the backend fails to inject the key event.
    fn key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        modifiers: ModifierFlags,
    ) -> Result<(), InputError>;

    /// Injects UTF-8 text directly (for example composed Polish diacritics via XKB keysyms).
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if `text` is empty or the backend fails to inject the characters.
    fn unicode_text(&mut self, text: &str) -> Result<(), InputError>;

    /// Releases all currently pressed keys and mouse buttons to prevent stuck input state.
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if releasing active inputs fails.
    fn release_all(&mut self) -> Result<(), InputError>;

    /// Cleanly tears down the injector backend and releases any held inputs.
    fn stop(&mut self);

    /// Returns `true` when this injector supports native multitouch touchpad contact frames.
    fn supports_touchpad_multitouch(&self) -> bool {
        false
    }

    /// Injects an atomic snapshot of active multitouch touchpad contacts (`0..=5`; empty lifts
    /// all fingers).
    ///
    /// # Errors
    ///
    /// Returns [`InputError`] if the frame is invalid or host injection fails.
    fn inject_touchpad_frame(&mut self, _contacts: &[TouchpadContact]) -> Result<(), InputError> {
        Ok(())
    }

    /// Dispatches a reliable wire [`InputEventPayload`] onto the appropriate injector method.
    ///
    /// # Errors
    ///
    /// Propagates any [`InputError`] returned by the underlying injection method.
    fn apply_event(&mut self, event: &InputEventPayload) -> Result<(), InputError> {
        match event {
            InputEventPayload::MouseButton {
                button,
                state,
                x_norm,
                y_norm,
            } => self.mouse_button(*button, *state, *x_norm, *y_norm),
            InputEventPayload::MouseScroll { dx_120, dy_120 } => self.scroll(*dx_120, *dy_120),
            InputEventPayload::KeyEvent {
                evdev_code,
                state,
                modifiers,
            } => self.key_event(*evdev_code, *state, *modifiers),
            InputEventPayload::UnicodeText { text } => self.unicode_text(text),
            InputEventPayload::ReleaseAll => self.release_all(),
            InputEventPayload::TouchpadFrame { contacts } => self.inject_touchpad_frame(contacts),
        }
    }
}

/// Recorded action captured by [`FakeInputInjector`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedInputAction {
    /// Absolute pointer move to `(x_norm, y_norm)`.
    MovePointer {
        /// Normalized horizontal coordinate.
        x_norm: u16,
        /// Normalized vertical coordinate.
        y_norm: u16,
    },
    /// Mouse button press or release at `(x_norm, y_norm)`.
    MouseButton {
        /// Mouse button identifier.
        button: MouseButton,
        /// Button press or release state.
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
    /// Linux evdev key transition with accompanying modifier flags.
    KeyEvent {
        /// Linux evdev keycode.
        evdev_code: u16,
        /// Key transition state.
        state: KeyState,
        /// Active modifier flags.
        modifiers: ModifierFlags,
    },
    /// Direct UTF-8 text injection.
    UnicodeText {
        /// Injected UTF-8 string.
        text: String,
    },
    /// Explicit release of all currently held keys and buttons.
    ReleaseAll,
    /// Atomic multitouch touchpad contact frame (`0..=5` contacts; empty lifts all fingers).
    TouchpadFrame {
        /// Active finger contacts in this frame.
        contacts: Vec<TouchpadContact>,
    },
}

type ClickCallback = Box<dyn FnMut(MouseButton, ButtonState, u16, u16) + Send>;

/// Deterministic in-memory [`InputInjector`] that records every injected event and tracks live
/// pointer position, pressed buttons/keys, scroll totals, and typed Unicode strings.
#[derive(Default)]
pub struct FakeInputInjector {
    actions: Vec<RecordedInputAction>,
    pointer_position: (u16, u16),
    pressed_buttons: HashSet<MouseButton>,
    pressed_keys: BTreeSet<u16>,
    total_scroll: (i64, i64),
    typed_texts: Vec<String>,
    pointer_moves: u64,
    clicks: u64,
    mouse_button_events: u64,
    scrolls: u64,
    key_events: u64,
    unicode_events: u64,
    release_alls: u64,
    touchpad_frames: u64,
    stopped: bool,
    click_callback: Option<ClickCallback>,
}

impl fmt::Debug for FakeInputInjector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeInputInjector")
            .field("actions", &self.actions)
            .field("pointer_position", &self.pointer_position)
            .field("pressed_buttons", &self.pressed_buttons)
            .field("pressed_keys", &self.pressed_keys)
            .field("total_scroll", &self.total_scroll)
            .field("typed_texts", &self.typed_texts)
            .field("pointer_moves", &self.pointer_moves)
            .field("clicks", &self.clicks)
            .field("mouse_button_events", &self.mouse_button_events)
            .field("scrolls", &self.scrolls)
            .field("key_events", &self.key_events)
            .field("unicode_events", &self.unicode_events)
            .field("release_alls", &self.release_alls)
            .field("touchpad_frames", &self.touchpad_frames)
            .field("stopped", &self.stopped)
            .field("has_click_callback", &self.click_callback.is_some())
            .finish()
    }
}

impl FakeInputInjector {
    /// Creates an empty [`FakeInputInjector`] with pointer position `(0, 0)`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches a callback invoked synchronously whenever [`InputInjector::mouse_button`] is called.
    #[must_use]
    pub fn with_click_callback(mut self, callback: ClickCallback) -> Self {
        self.click_callback = Some(callback);
        self
    }

    /// Returns the ordered slice of all recorded input actions.
    #[must_use]
    pub fn actions(&self) -> &[RecordedInputAction] {
        &self.actions
    }

    /// Returns the most recent absolute normalized pointer position `(x_norm, y_norm)`.
    #[must_use]
    pub const fn pointer_position(&self) -> (u16, u16) {
        self.pointer_position
    }

    /// Returns the set of mouse buttons currently in the pressed state.
    #[must_use]
    pub fn pressed_buttons(&self) -> &HashSet<MouseButton> {
        &self.pressed_buttons
    }

    /// Returns the set of Linux evdev keycodes currently in the pressed state.
    #[must_use]
    pub fn pressed_keys(&self) -> &BTreeSet<u16> {
        &self.pressed_keys
    }

    /// Returns the cumulative `(dx_120, dy_120)` scroll totals injected so far.
    #[must_use]
    pub const fn total_scroll(&self) -> (i64, i64) {
        self.total_scroll
    }

    /// Returns all Unicode text payloads injected in order.
    #[must_use]
    pub fn typed_texts(&self) -> &[String] {
        &self.typed_texts
    }

    /// Returns the number of [`InputInjector::move_pointer_absolute`] calls recorded.
    #[must_use]
    pub const fn pointer_moves(&self) -> u64 {
        self.pointer_moves
    }

    /// Returns the number of mouse button press transitions (`ButtonState::Pressed`) recorded.
    #[must_use]
    pub const fn clicks(&self) -> u64 {
        self.clicks
    }

    /// Returns the total number of mouse button events (both press and release) recorded.
    #[must_use]
    pub const fn mouse_button_events(&self) -> u64 {
        self.mouse_button_events
    }

    /// Returns the number of [`InputInjector::scroll`] calls recorded.
    #[must_use]
    pub const fn scrolls(&self) -> u64 {
        self.scrolls
    }

    /// Returns the number of [`InputInjector::key_event`] calls recorded.
    #[must_use]
    pub const fn key_events(&self) -> u64 {
        self.key_events
    }

    /// Returns the number of [`InputInjector::unicode_text`] calls recorded.
    #[must_use]
    pub const fn unicode_events(&self) -> u64 {
        self.unicode_events
    }

    /// Returns the number of [`InputInjector::release_all`] calls recorded.
    #[must_use]
    pub const fn release_alls(&self) -> u64 {
        self.release_alls
    }

    /// Returns the number of [`InputInjector::inject_touchpad_frame`] calls recorded.
    #[must_use]
    pub const fn touchpad_frames(&self) -> u64 {
        self.touchpad_frames
    }

    /// Returns `true` after [`InputInjector::stop`] has been invoked.
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        self.stopped
    }
}

impl InputInjector for FakeInputInjector {
    fn backend_kind(&self) -> InputBackendKind {
        InputBackendKind::Fake
    }

    fn move_pointer_absolute(&mut self, x_norm: u16, y_norm: u16) -> Result<(), InputError> {
        self.pointer_position = (x_norm, y_norm);
        self.pointer_moves = self.pointer_moves.saturating_add(1);
        self.actions
            .push(RecordedInputAction::MovePointer { x_norm, y_norm });
        Ok(())
    }

    fn mouse_button(
        &mut self,
        button: MouseButton,
        state: ButtonState,
        x_norm: u16,
        y_norm: u16,
    ) -> Result<(), InputError> {
        self.pointer_position = (x_norm, y_norm);
        self.mouse_button_events = self.mouse_button_events.saturating_add(1);
        match state {
            ButtonState::Pressed => {
                self.clicks = self.clicks.saturating_add(1);
                self.pressed_buttons.insert(button);
            }
            ButtonState::Released => {
                self.pressed_buttons.remove(&button);
            }
        }
        self.actions.push(RecordedInputAction::MouseButton {
            button,
            state,
            x_norm,
            y_norm,
        });
        if let Some(callback) = self.click_callback.as_mut() {
            callback(button, state, x_norm, y_norm);
        }
        Ok(())
    }

    fn scroll(&mut self, dx_120: i32, dy_120: i32) -> Result<(), InputError> {
        self.total_scroll.0 = self.total_scroll.0.saturating_add(i64::from(dx_120));
        self.total_scroll.1 = self.total_scroll.1.saturating_add(i64::from(dy_120));
        self.scrolls = self.scrolls.saturating_add(1);
        self.actions
            .push(RecordedInputAction::Scroll { dx_120, dy_120 });
        Ok(())
    }

    fn key_event(
        &mut self,
        evdev_code: u16,
        state: KeyState,
        modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        match state {
            KeyState::Pressed | KeyState::Repeat => {
                self.pressed_keys.insert(evdev_code);
            }
            KeyState::Released => {
                self.pressed_keys.remove(&evdev_code);
            }
        }
        self.key_events = self.key_events.saturating_add(1);
        self.actions.push(RecordedInputAction::KeyEvent {
            evdev_code,
            state,
            modifiers,
        });
        Ok(())
    }

    fn unicode_text(&mut self, text: &str) -> Result<(), InputError> {
        if text.is_empty() {
            return Err(InputError::InvalidArgument(
                "unicode text payload must not be empty".to_owned(),
            ));
        }
        self.typed_texts.push(text.to_owned());
        self.unicode_events = self.unicode_events.saturating_add(1);
        self.actions.push(RecordedInputAction::UnicodeText {
            text: text.to_owned(),
        });
        Ok(())
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        self.pressed_buttons.clear();
        self.pressed_keys.clear();
        self.release_alls = self.release_alls.saturating_add(1);
        self.actions.push(RecordedInputAction::ReleaseAll);
        Ok(())
    }

    fn stop(&mut self) {
        self.pressed_buttons.clear();
        self.pressed_keys.clear();
        self.stopped = true;
    }

    fn supports_touchpad_multitouch(&self) -> bool {
        true
    }

    fn inject_touchpad_frame(&mut self, contacts: &[TouchpadContact]) -> Result<(), InputError> {
        self.touchpad_frames = self.touchpad_frames.saturating_add(1);
        self.actions.push(RecordedInputAction::TouchpadFrame {
            contacts: contacts.to_vec(),
        });
        Ok(())
    }
}

/// No-op [`InputInjector`] used when host input injection is explicitly disabled (`--input none`).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopInputInjector;

impl NoopInputInjector {
    /// Creates a new [`NoopInputInjector`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl InputInjector for NoopInputInjector {
    fn backend_kind(&self) -> InputBackendKind {
        InputBackendKind::Disabled
    }

    fn move_pointer_absolute(&mut self, _x_norm: u16, _y_norm: u16) -> Result<(), InputError> {
        Ok(())
    }

    fn mouse_button(
        &mut self,
        _button: MouseButton,
        _state: ButtonState,
        _x_norm: u16,
        _y_norm: u16,
    ) -> Result<(), InputError> {
        Ok(())
    }

    fn scroll(&mut self, _dx_120: i32, _dy_120: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn key_event(
        &mut self,
        _evdev_code: u16,
        _state: KeyState,
        _modifiers: ModifierFlags,
    ) -> Result<(), InputError> {
        Ok(())
    }

    fn unicode_text(&mut self, _text: &str) -> Result<(), InputError> {
        Ok(())
    }

    fn release_all(&mut self) -> Result<(), InputError> {
        Ok(())
    }

    fn stop(&mut self) {}
}
