//! Window-scoped input routing, cross-window TOCTOU protection, shortcut translation (including
//! macOS Command+Q safety override and Polish AltGr), clipboard isolation, and Game Mode.

use std::collections::{BTreeMap, BTreeSet};

use crate::contracts::{
    CapabilitySupport, FocusGeneration, GeometryEpoch, HostCapabilityMatrix, SurfaceId,
};
use crate::scheduler::PowerPolicy;

/// Transport channel reserved for relative mouse motion in Game Mode (`ch=4`).
pub const RELATIVE_MOUSE_CHANNEL: u8 = 4;

/// Low-level input event routed to a remote window surface.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEventKind {
    /// Key press identified by canonical HID/evdev keycode.
    KeyDown {
        /// Canonical keycode.
        keycode: u32,
    },
    /// Key release identified by canonical HID/evdev keycode.
    KeyUp {
        /// Canonical keycode.
        keycode: u32,
    },
    /// Mouse button press.
    MouseButtonDown {
        /// Button index.
        button: u8,
    },
    /// Mouse button release.
    MouseButtonUp {
        /// Button index.
        button: u8,
    },
    /// Absolute pointer move normalized to window coordinates.
    PointerMove {
        /// Horizontal coordinate.
        x: f32,
        /// Vertical coordinate.
        y: f32,
    },
    /// Relative pointer delta (used on `ch=4` during Game Mode).
    RelativeMotion {
        /// Horizontal delta.
        dx: f32,
        /// Vertical delta.
        dy: f32,
    },
}

/// Input event tagged with its target surface, expected geometry epoch, and focus generation.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedInputEvent {
    /// Target remote window surface.
    pub surface_id: SurfaceId,
    /// Geometry epoch observed by the viewer when emitting this event.
    pub geometry_epoch: GeometryEpoch,
    /// Focus generation observed by the viewer when emitting this event.
    pub focus_generation: FocusGeneration,
    /// Event payload.
    pub kind: InputEventKind,
}

/// Reason why a routed input event was dropped instead of injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputDropReason {
    /// Surface is unknown or detached.
    SurfaceNotActive,
    /// Surface is in view-only mode.
    ViewOnly,
    /// Event geometry epoch did not match current authoritative geometry epoch.
    GeometryEpochMismatch,
    /// Event focus generation did not match active focus generation.
    FocusGenerationMismatch,
    /// Single-seat shared host paused queued keystrokes immediately upon focus mismatch.
    SingleSeatPausedOnFocusMismatch,
}

/// Trigger that forces immediate release of all currently held keys and mouse buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReleaseTrigger {
    /// Window detached.
    Detach,
    /// Focus shifted to another window or local app.
    FocusChange,
    /// Modal dialog appeared over the surface.
    ModalAppeared,
    /// Session or peer trust was revoked.
    Revocation,
    /// Transport connection was lost.
    ConnectionLoss,
}

/// Per-surface input routing metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SurfaceInputState {
    geometry_epoch: GeometryEpoch,
    view_only: bool,
    detached: bool,
}

/// Routes input strictly when `geometry_epoch` and `focus_generation` match, prevents
/// cross-window TOCTOU leaks on single-seat shared hosts, and releases held inputs cleanly.
#[derive(Debug, Clone)]
pub struct WindowInputRouter {
    single_seat_shared: bool,
    single_seat_paused: bool,
    current_focus_surface: Option<SurfaceId>,
    current_focus_generation: FocusGeneration,
    surfaces: BTreeMap<SurfaceId, SurfaceInputState>,
    held_keys: BTreeSet<u32>,
    held_buttons: BTreeSet<u8>,
}

impl WindowInputRouter {
    /// Creates a new [`WindowInputRouter`].
    ///
    /// Set `single_seat_shared = true` on hosts without isolated input seats (e.g. macOS Aqua).
    #[must_use]
    pub fn new(single_seat_shared: bool) -> Self {
        Self {
            single_seat_shared,
            single_seat_paused: false,
            current_focus_surface: None,
            current_focus_generation: FocusGeneration(1),
            surfaces: BTreeMap::new(),
            held_keys: BTreeSet::new(),
            held_buttons: BTreeSet::new(),
        }
    }

    /// Registers or updates a surface's geometry epoch and view-only flag.
    pub fn register_surface(
        &mut self,
        surface_id: SurfaceId,
        geometry_epoch: GeometryEpoch,
        view_only: bool,
    ) {
        self.surfaces.insert(
            surface_id,
            SurfaceInputState {
                geometry_epoch,
                view_only,
                detached: false,
            },
        );
    }

    /// Updates a surface's authoritative geometry epoch.
    pub fn set_geometry_epoch(&mut self, surface_id: SurfaceId, epoch: GeometryEpoch) {
        if let Some(s) = self.surfaces.get_mut(&surface_id) {
            s.geometry_epoch = epoch;
        }
    }

    /// Changes focus to `surface_id`, advancing `focus_generation` and releasing all held inputs.
    pub fn set_focus(&mut self, surface_id: Option<SurfaceId>) -> Vec<InputEventKind> {
        let released = self.release_all_held(ReleaseTrigger::FocusChange);
        self.current_focus_surface = surface_id;
        self.current_focus_generation = self.current_focus_generation.next();
        self.single_seat_paused = false;
        released
    }

    /// Returns the active [`FocusGeneration`].
    #[must_use]
    pub const fn focus_generation(&self) -> FocusGeneration {
        self.current_focus_generation
    }

    /// Returns `true` when single-seat shared input is currently paused after a mismatch.
    #[must_use]
    pub const fn is_single_seat_paused(&self) -> bool {
        self.single_seat_paused
    }

    /// Resumes single-seat routing after the viewer acknowledges the new [`FocusGeneration`].
    pub fn acknowledge_focus_generation(&mut self, generation: FocusGeneration) -> bool {
        if generation == self.current_focus_generation {
            self.single_seat_paused = false;
            true
        } else {
            false
        }
    }

    /// Routes an input event strictly when geometry epoch and focus generation match.
    ///
    /// # Errors
    ///
    /// Returns [`InputDropReason`] if the event is dropped for safety or state mismatch.
    pub fn route(&mut self, event: &RoutedInputEvent) -> Result<(), InputDropReason> {
        let Some(state) = self.surfaces.get(&event.surface_id) else {
            return Err(InputDropReason::SurfaceNotActive);
        };
        if state.detached {
            return Err(InputDropReason::SurfaceNotActive);
        }
        if state.view_only {
            return Err(InputDropReason::ViewOnly);
        }
        if event.geometry_epoch != state.geometry_epoch {
            return Err(InputDropReason::GeometryEpochMismatch);
        }
        if self.current_focus_surface != Some(event.surface_id)
            || event.focus_generation != self.current_focus_generation
        {
            if self.single_seat_shared {
                self.single_seat_paused = true;
                return Err(InputDropReason::SingleSeatPausedOnFocusMismatch);
            }
            return Err(InputDropReason::FocusGenerationMismatch);
        }
        if self.single_seat_shared && self.single_seat_paused {
            return Err(InputDropReason::SingleSeatPausedOnFocusMismatch);
        }

        match event.kind {
            InputEventKind::KeyDown { keycode } => {
                self.held_keys.insert(keycode);
            }
            InputEventKind::KeyUp { keycode } => {
                self.held_keys.remove(&keycode);
            }
            InputEventKind::MouseButtonDown { button } => {
                self.held_buttons.insert(button);
            }
            InputEventKind::MouseButtonUp { button } => {
                self.held_buttons.remove(&button);
            }
            InputEventKind::PointerMove { .. } | InputEventKind::RelativeMotion { .. } => {}
        }

        Ok(())
    }

    /// Releases every currently held key and mouse button and returns synthetic release events.
    pub fn release_all_held(&mut self, trigger: ReleaseTrigger) -> Vec<InputEventKind> {
        let mut releases = Vec::with_capacity(self.held_keys.len() + self.held_buttons.len());
        for keycode in std::mem::take(&mut self.held_keys) {
            releases.push(InputEventKind::KeyUp { keycode });
        }
        for button in std::mem::take(&mut self.held_buttons) {
            releases.push(InputEventKind::MouseButtonUp { button });
        }
        if matches!(
            trigger,
            ReleaseTrigger::Detach | ReleaseTrigger::Revocation | ReleaseTrigger::ConnectionLoss
        ) {
            if let Some(surface) = self.current_focus_surface {
                if let Some(s) = self.surfaces.get_mut(&surface) {
                    s.detached = true;
                }
            }
        }
        releases
    }

    /// Returns the number of currently held keys and mouse buttons.
    #[must_use]
    pub fn held_count(&self) -> usize {
        self.held_keys.len() + self.held_buttons.len()
    }
}

/// Modifier bitflags used by [`ShortcutTranslator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modifiers {
    /// Control modifier held.
    pub ctrl: bool,
    /// Left Alt / Option modifier held.
    pub left_alt: bool,
    /// Right Alt / AltGr modifier held (critical for Polish diacritics).
    pub right_alt_gr: bool,
    /// Shift modifier held.
    pub shift: bool,
    /// Command (macOS) / Super (Linux) modifier held.
    pub meta: bool,
}

/// Canonical shortcut input passed to [`ShortcutTranslator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutChord {
    /// Canonical lowercase key name (e.g. `"q"`, `"c"`, `"a"`, `"k"`, `"tab"`, `"g"`).
    pub key: String,
    /// Active modifier keys.
    pub modifiers: Modifiers,
}

/// Context in which a shortcut chord is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShortcutContext {
    /// Viewer operating system (`true` on macOS).
    pub viewer_is_macos: bool,
    /// Whether the active remote window is a terminal emulator.
    pub target_is_terminal: bool,
    /// Whether remote input capture is currently enabled.
    pub input_capture_active: bool,
    /// Whether the remote surface is in view-only mode.
    pub view_only: bool,
    /// Whether Game Mode relative capture is currently active.
    pub game_mode_active: bool,
}

/// High-level routing decision produced by [`ShortcutTranslator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    /// Forward key or shortcut to the remote application (includes Polish AltGr and terminal Ctrl+C).
    ForwardToRemote,
    /// Open Quickmote's local window switcher.
    LocalQuickmoteSwitcher,
    /// Open Quickmote's local app launcher.
    LocalAppLauncher,
    /// Route to targeted remote window close/detach (macOS Command+Q safety override; never quits Quickmote).
    RemoteTargetedCloseOrDetach,
    /// Emergency release from Game Mode pointer capture.
    EmergencyGameModeRelease,
    /// Consume locally without quitting or leaking to remote.
    IgnoreLocal,
}

/// Translates keyboard chords with macOS Command+Q safety, Polish AltGr preservation,
/// terminal `Ctrl+C` preservation, and local launcher/switcher priority.
#[derive(Debug, Clone, Default)]
pub struct ShortcutTranslator;

impl ShortcutTranslator {
    /// Creates a new [`ShortcutTranslator`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Evaluates `chord` within `ctx` and returns the deterministic [`ShortcutAction`].
    #[must_use]
    pub fn translate(&self, chord: &ShortcutChord, ctx: ShortcutContext) -> ShortcutAction {
        let key = chord.key.to_ascii_lowercase();
        let m = chord.modifiers;

        // Emergency Game Mode release chord always takes highest priority when Game Mode is active.
        if ctx.game_mode_active && m.ctrl && m.left_alt && m.shift && key == "g" {
            return ShortcutAction::EmergencyGameModeRelease;
        }

        // macOS Command+Q safety override: ALWAYS routes to targeted remote window close/detach
        // even when input_capture_active == false or view_only == true; NEVER quits Quickmote!
        if ctx.viewer_is_macos
            && m.meta
            && !m.ctrl
            && !m.left_alt
            && !m.right_alt_gr
            && !m.shift
            && key == "q"
        {
            return ShortcutAction::RemoteTargetedCloseOrDetach;
        }

        // Preserve Polish AltGr (Right Alt + Polish base letters or Shift+AltGr) as remote text input.
        if m.right_alt_gr && !m.meta {
            return if ctx.view_only || !ctx.input_capture_active {
                ShortcutAction::IgnoreLocal
            } else {
                ShortcutAction::ForwardToRemote
            };
        }

        // Local switcher and launcher priority (e.g., Ctrl+Alt+Space for launcher, Ctrl+Alt+Tab for switcher).
        if m.ctrl && m.left_alt && !m.right_alt_gr && !m.meta {
            if key == "space" {
                return ShortcutAction::LocalAppLauncher;
            }
            if key == "tab" {
                return ShortcutAction::LocalQuickmoteSwitcher;
            }
        }

        // Terminal Ctrl+C preservation: always send SIGINT to remote terminal when capturing.
        if ctx.target_is_terminal && m.ctrl && !m.meta && !m.left_alt && !m.shift && key == "c" {
            return if ctx.view_only || !ctx.input_capture_active {
                ShortcutAction::IgnoreLocal
            } else {
                ShortcutAction::ForwardToRemote
            };
        }

        if ctx.view_only || !ctx.input_capture_active {
            ShortcutAction::IgnoreLocal
        } else {
            ShortcutAction::ForwardToRemote
        }
    }
}

/// Clipboard isolation mode for a Seamless Apps session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardMode {
    /// Clipboard is isolated inside the remote session (e.g., Ubuntu nested Wayland).
    Isolated,
    /// Clipboard synchronizes automatically with explicit permissions.
    Synchronized,
    /// Clipboard sync is disabled by default (explicit paste-on-demand only).
    Off,
}

/// Independent permission flags governing clipboard content categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClipboardRights {
    /// Allow plain/rich text clipboard operations.
    pub text: bool,
    /// Allow PNG image clipboard operations.
    pub image: bool,
    /// Allow file-list clipboard operations.
    pub file: bool,
}

impl Default for ClipboardRights {
    fn default() -> Self {
        Self {
            text: true,
            image: true,
            file: false,
        }
    }
}

/// Supported rich clipboard wire formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardFormat {
    /// UTF-8 plain text.
    PlainUtf8,
    /// HTML fragment.
    Html,
    /// Rich Text Format.
    Rtf,
    /// PNG raster image.
    Png,
}

/// Error returned when a clipboard operation is rejected by policy or bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClipboardError {
    /// Clipboard mode is `Off` and operation was not an explicit paste-on-demand.
    ClipboardDisabled,
    /// Remote sequence number was stale or replayed.
    StaleSequence,
    /// Requested clipboard category is denied by rights.
    RightDenied,
    /// Payload exceeds the configured byte limit.
    PayloadTooLarge,
    /// No mutually supported format was offered.
    UnsupportedFormat,
}

/// Session-scoped clipboard isolation engine with monotonic sequence enforcement,
/// independent text/image/file rights, and bounded rich-format negotiation.
#[derive(Debug, Clone)]
pub struct ClipboardIsolationEngine {
    mode: ClipboardMode,
    rights: ClipboardRights,
    last_remote_seq: u64,
    max_payload_bytes: usize,
}

impl ClipboardIsolationEngine {
    /// Constructs a [`ClipboardIsolationEngine`] with safe capability-derived defaults:
    /// `Isolated` on Ubuntu nested Wayland sessions and `Off` (paste-on-demand) when seat
    /// isolation is unavailable (such as macOS physical Aqua sessions).
    #[must_use]
    pub fn for_capability(matrix: &HostCapabilityMatrix) -> Self {
        let mode = if matrix.isolated_clipboard.is_supported() {
            ClipboardMode::Isolated
        } else {
            ClipboardMode::Off
        };
        Self {
            mode,
            rights: ClipboardRights::default(),
            last_remote_seq: 0,
            max_payload_bytes: 8 * 1024 * 1024,
        }
    }

    /// Returns the active [`ClipboardMode`].
    #[must_use]
    pub const fn mode(&self) -> ClipboardMode {
        self.mode
    }

    /// Sets the active [`ClipboardMode`].
    pub fn set_mode(&mut self, mode: ClipboardMode) {
        self.mode = mode;
    }

    /// Sets independent `text`, `image`, and `file` rights.
    pub fn set_rights(&mut self, rights: ClipboardRights) {
        self.rights = rights;
    }

    /// Sets the maximum allowed clipboard payload size in bytes.
    pub fn set_max_payload_bytes(&mut self, max_bytes: usize) {
        self.max_payload_bytes = max_bytes;
    }

    /// Validates an incoming remote clipboard update with monotonic `seq`, format, and byte size.
    ///
    /// # Errors
    ///
    /// Returns [`ClipboardError`] if disabled, stale, unauthorized, or oversized.
    pub fn accept_remote_update(
        &mut self,
        seq: u64,
        format: ClipboardFormat,
        payload_bytes: usize,
        is_file_list: bool,
        explicit_paste_on_demand: bool,
    ) -> Result<(), ClipboardError> {
        if self.mode == ClipboardMode::Off && !explicit_paste_on_demand {
            return Err(ClipboardError::ClipboardDisabled);
        }
        if seq <= self.last_remote_seq {
            return Err(ClipboardError::StaleSequence);
        }
        if payload_bytes > self.max_payload_bytes {
            return Err(ClipboardError::PayloadTooLarge);
        }
        self.check_rights(format, is_file_list)?;
        self.last_remote_seq = seq;
        Ok(())
    }

    /// Negotiates the preferred bounded clipboard format from `offered` given current rights.
    ///
    /// # Errors
    ///
    /// Returns [`ClipboardError::UnsupportedFormat`] if no offered format is permitted.
    pub fn negotiate_format(
        &self,
        offered: &[ClipboardFormat],
        payload_bytes: usize,
    ) -> Result<ClipboardFormat, ClipboardError> {
        if payload_bytes > self.max_payload_bytes {
            return Err(ClipboardError::PayloadTooLarge);
        }
        let preference_order = [
            ClipboardFormat::Png,
            ClipboardFormat::Html,
            ClipboardFormat::Rtf,
            ClipboardFormat::PlainUtf8,
        ];
        for candidate in preference_order {
            if offered.contains(&candidate) && self.check_rights(candidate, false).is_ok() {
                return Ok(candidate);
            }
        }
        Err(ClipboardError::UnsupportedFormat)
    }

    fn check_rights(
        &self,
        format: ClipboardFormat,
        is_file_list: bool,
    ) -> Result<(), ClipboardError> {
        if is_file_list {
            return if self.rights.file {
                Ok(())
            } else {
                Err(ClipboardError::RightDenied)
            };
        }
        match format {
            ClipboardFormat::PlainUtf8 | ClipboardFormat::Html | ClipboardFormat::Rtf => {
                if self.rights.text {
                    Ok(())
                } else {
                    Err(ClipboardError::RightDenied)
                }
            }
            ClipboardFormat::Png => {
                if self.rights.image {
                    Ok(())
                } else {
                    Err(ClipboardError::RightDenied)
                }
            }
        }
    }
}

/// Quality and power profile snapshot saved before entering Game Mode and restored on exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamProfileSnapshot {
    /// Power policy active prior to Game Mode.
    pub power_policy: PowerPolicy,
    /// Target frame rate in FPS.
    pub target_fps: u32,
    /// Low-latency high-motion tuning enabled.
    pub high_motion_low_latency: bool,
}

/// Manages Game Mode relative mouse capture (`ch=4`), emergency release, hover panel
/// suppression, per-app preferences, controller routing capability, and profile restoration.
#[derive(Debug, Clone)]
pub struct GameModeController {
    active_surface: Option<SurfaceId>,
    saved_profile: Option<StreamProfileSnapshot>,
    current_profile: StreamProfileSnapshot,
    app_preferences: BTreeMap<String, bool>,
    gamepad_capability: CapabilitySupport,
}

impl GameModeController {
    /// Creates a new [`GameModeController`] initialized from host capabilities and current profile.
    #[must_use]
    pub fn new(matrix: &HostCapabilityMatrix, initial_profile: StreamProfileSnapshot) -> Self {
        Self {
            active_surface: None,
            saved_profile: None,
            current_profile: initial_profile,
            app_preferences: BTreeMap::new(),
            gamepad_capability: matrix.virtual_gamepad.clone(),
        }
    }

    /// Returns the transport channel used for relative mouse deltas (`4`).
    #[must_use]
    pub const fn relative_mouse_channel(&self) -> u8 {
        RELATIVE_MOUSE_CHANNEL
    }

    /// Returns `true` when Game Mode is currently active.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active_surface.is_some()
    }

    /// Returns `false` while Game Mode is active so hover/corner panels never steal clicks.
    #[must_use]
    pub const fn hover_panels_enabled(&self) -> bool {
        self.active_surface.is_none()
    }

    /// Returns the host's controller/gamepad routing capability (`uinput` on Linux, `Limited` on macOS).
    #[must_use]
    pub const fn gamepad_capability(&self) -> &CapabilitySupport {
        &self.gamepad_capability
    }

    /// Returns the active stream profile.
    #[must_use]
    pub const fn current_profile(&self) -> StreamProfileSnapshot {
        self.current_profile
    }

    /// Saves a per-app Game Mode preference.
    pub fn set_app_preference(&mut self, app_id: impl Into<String>, enabled: bool) {
        self.app_preferences.insert(app_id.into(), enabled);
    }

    /// Retrieves the saved Game Mode preference for `app_id`.
    #[must_use]
    pub fn app_preference(&self, app_id: &str) -> bool {
        self.app_preferences.get(app_id).copied().unwrap_or(false)
    }

    /// Enters Game Mode for `surface_id`, snapshotting prior quality & power settings and
    /// enabling high-motion low-latency performance tuning.
    pub fn enter_game_mode(&mut self, surface_id: SurfaceId) {
        if self.active_surface.is_none() {
            self.saved_profile = Some(self.current_profile);
        }
        self.active_surface = Some(surface_id);
        self.current_profile = StreamProfileSnapshot {
            power_policy: PowerPolicy::Performance,
            target_fps: self.current_profile.target_fps.max(60),
            high_motion_low_latency: true,
        };
    }

    /// Exits Game Mode (either normally or via emergency release chord) and restores the
    /// exact quality & power settings active beforehand.
    pub fn exit_game_mode(&mut self) -> Option<SurfaceId> {
        let prev = self.active_surface.take();
        if let Some(saved) = self.saved_profile.take() {
            self.current_profile = saved;
        }
        prev
    }
}
