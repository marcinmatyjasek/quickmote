//! Host pre-session display/lock state restoration and single-client exclusivity.

use std::time::Duration;

use crate::error::MvpError;

/// Default grace period before a host restores pre-session state after a disconnect (2 minutes).
pub const DEFAULT_RESTORE_GRACE_WINDOW: Duration = Duration::from_secs(120);

/// Mode configuration of a single display on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayMode {
    /// Platform display identifier (for example `DP-1` or `CGDirectDisplayID`).
    pub display_id: String,
    /// Horizontal resolution in pixels.
    pub width: u32,
    /// Vertical resolution in pixels.
    pub height: u32,
    /// Display scaling factor expressed as a percentage (for example `100` or `200`).
    pub scale_percent: u32,
    /// Refresh rate in Hertz.
    pub refresh_hz: u32,
    /// Whether this display is the primary desktop monitor.
    pub primary: bool,
}

/// Snapshot of all displays configured on the host.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DisplayLayoutSnapshot {
    /// Active displays captured at the moment of the snapshot.
    pub displays: Vec<DisplayMode>,
}

/// User-configurable host state restoration policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostRestoreSettings {
    /// Restore the host's pre-session display layout and resolution when the session ends.
    pub restore_display_layout: bool,
    /// Lock the host screen again when the session ends if it was locked beforehand.
    pub relock_if_previously_locked: bool,
}

impl Default for HostRestoreSettings {
    fn default() -> Self {
        Self {
            restore_display_layout: true,
            relock_if_previously_locked: true,
        }
    }
}

/// Captured host desktop state before a remote session changes display settings or unlocks the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreSessionState {
    /// Whether the host screen was locked before the remote session began.
    pub was_locked: bool,
    /// Display layout active on the host before the remote session began.
    pub display_layout: DisplayLayoutSnapshot,
    /// Guarantee that open desktop applications remain running across session end.
    pub preserve_open_apps: bool,
    /// Guarantee that the local desktop user stays signed in across session end.
    pub keep_user_signed_in: bool,
}

/// Platform seam for capturing and restoring host display and lock state.
pub trait HostStateBackend {
    /// Captures the host's pre-session lock state and display layout.
    fn capture_pre_session_state(&self) -> Result<PreSessionState, MvpError>;

    /// Applies an optional remote session display layout while a client is connected.
    fn apply_session_display_layout(
        &mut self,
        layout: &DisplayLayoutSnapshot,
    ) -> Result<(), MvpError>;

    /// Restores a previously captured display layout.
    fn restore_display_layout(&mut self, layout: &DisplayLayoutSnapshot) -> Result<(), MvpError>;

    /// Locks the host screen without signing the user out or closing applications.
    fn lock_screen(&mut self) -> Result<(), MvpError>;
}

/// Deterministic in-memory [`HostStateBackend`] recording every host state operation for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeHostStateBackend {
    /// Pre-session state returned by [`HostStateBackend::capture_pre_session_state`].
    pub pre_session_state: PreSessionState,
    /// Display layouts applied during remote sessions.
    pub applied_layouts: Vec<DisplayLayoutSnapshot>,
    /// Display layouts restored when sessions ended.
    pub restored_layouts: Vec<DisplayLayoutSnapshot>,
    /// Number of times [`HostStateBackend::lock_screen`] was invoked.
    pub lock_calls: usize,
    /// Always `false`: Quickmote never terminates open desktop applications.
    pub apps_terminated: bool,
    /// Always `false`: Quickmote never signs the local user out.
    pub signed_out: bool,
}

impl FakeHostStateBackend {
    /// Creates a new fake backend returning the given `pre_session_state`.
    #[must_use]
    pub fn new(pre_session_state: PreSessionState) -> Self {
        Self {
            pre_session_state,
            applied_layouts: Vec::new(),
            restored_layouts: Vec::new(),
            lock_calls: 0,
            apps_terminated: false,
            signed_out: false,
        }
    }
}

impl HostStateBackend for FakeHostStateBackend {
    fn capture_pre_session_state(&self) -> Result<PreSessionState, MvpError> {
        Ok(self.pre_session_state.clone())
    }

    fn apply_session_display_layout(
        &mut self,
        layout: &DisplayLayoutSnapshot,
    ) -> Result<(), MvpError> {
        self.applied_layouts.push(layout.clone());
        Ok(())
    }

    fn restore_display_layout(&mut self, layout: &DisplayLayoutSnapshot) -> Result<(), MvpError> {
        self.restored_layouts.push(layout.clone());
        Ok(())
    }

    fn lock_screen(&mut self) -> Result<(), MvpError> {
        self.lock_calls = self.lock_calls.saturating_add(1);
        Ok(())
    }
}

/// Event that caused the host to end a session and restore pre-session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreTrigger {
    /// Client explicitly ended or cancelled the session.
    ClientCancelled,
    /// Disconnect grace window expired without the client reconnecting.
    DisconnectTimeout,
    /// Host service shut down while a session was active.
    HostShutdown,
}

/// Summary of actions taken when restoring host state at session end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Trigger that initiated the restoration.
    pub trigger: RestoreTrigger,
    /// Whether the pre-session display layout was restored.
    pub restored_layout: bool,
    /// Whether the host screen was locked again.
    pub relocked_screen: bool,
    /// Whether open desktop applications were preserved.
    pub preserved_apps: bool,
    /// Whether the local user remained signed in.
    pub kept_user_signed_in: bool,
}

/// Manages single-client session ownership, pre-session snapshots, and 2-minute disconnect restoration.
#[derive(Debug)]
pub struct HostLifecycleManager<B: HostStateBackend> {
    backend: B,
    settings: HostRestoreSettings,
    grace_window: Duration,
    active_client: Option<String>,
    pre_session: Option<PreSessionState>,
    disconnected_at_ms: Option<u64>,
}

impl<B: HostStateBackend> HostLifecycleManager<B> {
    /// Creates a new lifecycle manager with the given backend, restoration settings, and grace window.
    #[must_use]
    pub fn new(backend: B, settings: HostRestoreSettings, grace_window: Duration) -> Self {
        Self {
            backend,
            settings,
            grace_window,
            active_client: None,
            pre_session: None,
            disconnected_at_ms: None,
        }
    }

    /// Creates a new lifecycle manager using [`DEFAULT_RESTORE_GRACE_WINDOW`].
    #[must_use]
    pub fn with_default_grace(backend: B, settings: HostRestoreSettings) -> Self {
        Self::new(backend, settings, DEFAULT_RESTORE_GRACE_WINDOW)
    }

    /// Returns a shared reference to the underlying backend.
    #[must_use]
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the underlying backend.
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Returns the active [`HostRestoreSettings`].
    #[must_use]
    pub fn settings(&self) -> &HostRestoreSettings {
        &self.settings
    }

    /// Updates [`HostRestoreSettings`] for subsequent session endings.
    pub fn set_settings(&mut self, settings: HostRestoreSettings) {
        self.settings = settings;
    }

    /// Returns the identifier of the currently active client, if any.
    #[must_use]
    pub fn active_client(&self) -> Option<&str> {
        self.active_client.as_deref()
    }

    /// Returns the captured [`PreSessionState`] for the active session, if any.
    #[must_use]
    pub fn pre_session_state(&self) -> Option<&PreSessionState> {
        self.pre_session.as_ref()
    }

    /// Returns whether the active session is currently in the post-disconnect grace window.
    #[must_use]
    pub fn is_in_grace_period(&self) -> bool {
        self.disconnected_at_ms.is_some()
    }

    /// Starts (or updates layout for) a remote session for `client_id`.
    ///
    /// Captures pre-session host state once on initial session start and enforces MVP
    /// single-client exclusivity: if another client holds the session, returns [`MvpError::HostBusy`].
    pub fn on_session_start(
        &mut self,
        client_id: &str,
        session_layout: Option<&DisplayLayoutSnapshot>,
    ) -> Result<(), MvpError> {
        if client_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "client_id must not be empty".to_string(),
            ));
        }

        if let Some(current) = &self.active_client {
            if current != client_id {
                return Err(MvpError::HostBusy(format!(
                    "host already controlled by client '{current}'; explicit transfer confirmation required"
                )));
            }
            self.disconnected_at_ms = None;
            if let Some(layout) = session_layout {
                self.backend.apply_session_display_layout(layout)?;
            }
            return Ok(());
        }

        let snapshot = self.backend.capture_pre_session_state()?;
        if let Some(layout) = session_layout {
            self.backend.apply_session_display_layout(layout)?;
        }
        self.active_client = Some(client_id.to_string());
        self.pre_session = Some(snapshot);
        self.disconnected_at_ms = None;
        Ok(())
    }

    /// Transfers active host control to `incoming_client_id` when explicitly confirmed.
    ///
    /// Rejects unconfirmed requests with [`MvpError::HostBusy`]. Preserves the original
    /// pre-session state snapshot across the handoff without restoring or locking between clients.
    pub fn request_control_transfer(
        &mut self,
        incoming_client_id: &str,
        confirmed: bool,
    ) -> Result<(), MvpError> {
        if incoming_client_id.trim().is_empty() {
            return Err(MvpError::InvalidInput(
                "incoming_client_id must not be empty".to_string(),
            ));
        }
        if !confirmed {
            return Err(MvpError::HostBusy(
                "control transfer to another paired device requires explicit confirmation"
                    .to_string(),
            ));
        }

        if self.pre_session.is_none() {
            self.pre_session = Some(self.backend.capture_pre_session_state()?);
        }
        self.active_client = Some(incoming_client_id.to_string());
        self.disconnected_at_ms = None;
        Ok(())
    }

    /// Marks the active client as disconnected at monotonic timestamp `now_ms`.
    ///
    /// Enters the configured grace window without restoring host state yet. Duplicate
    /// disconnect notifications preserve the original timestamp so the grace window is not extended.
    pub fn on_client_disconnected(&mut self, now_ms: u64) {
        if self.active_client.is_some() && self.disconnected_at_ms.is_none() {
            self.disconnected_at_ms = Some(now_ms);
        }
    }

    /// Handles a client reconnection attempt at `now_ms`.
    ///
    /// Returns `Ok(true)` if the same client reconnected within the grace window (cancelling
    /// restoration and preserving open apps), `Ok(false)` if no session is active or the grace
    /// window has already elapsed, or `Err(MvpError::HostBusy)` if a different client attempts to
    /// reconnect without control transfer.
    pub fn on_client_reconnected(
        &mut self,
        client_id: &str,
        now_ms: u64,
    ) -> Result<bool, MvpError> {
        let Some(current) = &self.active_client else {
            return Ok(false);
        };
        if current != client_id {
            return Err(MvpError::HostBusy(format!(
                "host session belongs to client '{current}'; cannot resume for '{client_id}'"
            )));
        }

        let Some(disconnected_at) = self.disconnected_at_ms else {
            return Ok(true);
        };

        let elapsed_ms = now_ms.saturating_sub(disconnected_at);
        let grace_ms = duration_to_ms(self.grace_window);
        if elapsed_ms < grace_ms {
            self.disconnected_at_ms = None;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Immediately ends the session and restores host state per [`HostRestoreSettings`].
    pub fn on_client_cancelled(&mut self) -> Result<Option<RestoreOutcome>, MvpError> {
        self.restore_and_clear(RestoreTrigger::ClientCancelled)
    }

    /// Ends any active session during host service shutdown and restores host state.
    pub fn on_host_shutdown(&mut self) -> Result<Option<RestoreOutcome>, MvpError> {
        self.restore_and_clear(RestoreTrigger::HostShutdown)
    }

    /// Checks whether the disconnect grace window has expired at `now_ms` and restores host state if so.
    pub fn poll_timeout(&mut self, now_ms: u64) -> Result<Option<RestoreOutcome>, MvpError> {
        let Some(disconnected_at) = self.disconnected_at_ms else {
            return Ok(None);
        };
        let elapsed_ms = now_ms.saturating_sub(disconnected_at);
        let grace_ms = duration_to_ms(self.grace_window);
        if elapsed_ms >= grace_ms {
            self.restore_and_clear(RestoreTrigger::DisconnectTimeout)
        } else {
            Ok(None)
        }
    }

    fn restore_and_clear(
        &mut self,
        trigger: RestoreTrigger,
    ) -> Result<Option<RestoreOutcome>, MvpError> {
        let Some(pre_session) = self.pre_session.take() else {
            return Ok(None);
        };

        self.active_client = None;
        self.disconnected_at_ms = None;

        let mut restored_layout = false;
        let mut layout_error: Option<MvpError> = None;
        if self.settings.restore_display_layout {
            match self
                .backend
                .restore_display_layout(&pre_session.display_layout)
            {
                Ok(()) => restored_layout = true,
                Err(err) => layout_error = Some(err),
            }
        }

        // Security invariant: never let a display-restoration error bypass re-locking a
        // previously locked workstation.
        let mut relocked_screen = false;
        let mut lock_error: Option<MvpError> = None;
        if self.settings.relock_if_previously_locked && pre_session.was_locked {
            match self.backend.lock_screen() {
                Ok(()) => relocked_screen = true,
                Err(err) => lock_error = Some(err),
            }
        }

        match (layout_error, lock_error) {
            (Some(l_err), Some(k_err)) => Err(MvpError::HostState(format!(
                "display restoration failed ({l_err}); screen relock also failed ({k_err})"
            ))),
            (Some(l_err), None) => Err(l_err),
            (None, Some(k_err)) => Err(k_err),
            (None, None) => Ok(Some(RestoreOutcome {
                trigger,
                restored_layout,
                relocked_screen,
                preserved_apps: pre_session.preserve_open_apps,
                kept_user_signed_in: pre_session.keep_user_signed_in,
            })),
        }
    }
}

fn duration_to_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Real-time lock and availability state of the host interactive desktop session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostSessionLockState {
    /// Interactive user desktop session is active and unlocked.
    ActiveUnlocked,
    /// Interactive user desktop session exists, but the screen is currently locked.
    LockedDesktop,
    /// No interactive user desktop session is signed in.
    NoSession,
    /// Host lock state could not be determined reliably.
    Unknown,
    /// Host is at a pre-boot or pre-login boundary where user-session capture is unavailable.
    PrebootUnavailable,
}

impl HostSessionLockState {
    /// Returns `true` when the desktop session is explicitly locked.
    #[must_use]
    pub const fn is_locked(self) -> bool {
        matches!(self, Self::LockedDesktop)
    }

    /// Returns `true` when an active unlocked user desktop session is available for capture.
    #[must_use]
    pub const fn can_capture_desktop(self) -> bool {
        matches!(self, Self::ActiveUnlocked)
    }
}

/// Platform seam for observing the host's live session lock state and local console activity.
pub trait HostLockMonitor {
    /// Queries the host's current [`HostSessionLockState`].
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::HostState`] if the platform lock query fails.
    fn current_lock_state(&self) -> Result<HostSessionLockState, MvpError>;

    /// Reports whether local physical console activity (keyboard, mouse, or local unlock) was
    /// detected during the remote session window.
    ///
    /// # Errors
    ///
    /// Returns [`MvpError::HostState`] if the platform activity query fails.
    fn local_console_activity_detected(&self) -> Result<bool, MvpError> {
        Ok(false)
    }
}

/// Deterministic in-memory [`HostLockMonitor`] for tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeHostLockMonitor {
    /// Lock state returned by [`HostLockMonitor::current_lock_state`].
    pub lock_state: HostSessionLockState,
    /// Local console activity flag returned by [`HostLockMonitor::local_console_activity_detected`].
    pub local_activity: bool,
}

impl FakeHostLockMonitor {
    /// Creates a new [`FakeHostLockMonitor`] with the given state and local activity flag.
    #[must_use]
    pub const fn new(lock_state: HostSessionLockState, local_activity: bool) -> Self {
        Self {
            lock_state,
            local_activity,
        }
    }
}

impl HostLockMonitor for FakeHostLockMonitor {
    fn current_lock_state(&self) -> Result<HostSessionLockState, MvpError> {
        Ok(self.lock_state)
    }

    fn local_console_activity_detected(&self) -> Result<bool, MvpError> {
        Ok(self.local_activity)
    }
}

/// Safety guard ensuring Quickmote only relocks a host screen when Quickmote itself unlocked it,
/// zero other remote sessions remain active, and no local user console activity occurred.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SafeRelockGuard {
    /// Whether Quickmote unlocked the host workstation for remote access.
    pub unlocked_by_quickmote: bool,
    /// Number of currently active remote sessions on the host.
    pub active_remote_sessions: usize,
    /// Whether local console activity was observed since Quickmote unlocked the host.
    pub local_console_activity_detected: bool,
}

impl SafeRelockGuard {
    /// Creates a new [`SafeRelockGuard`] in its default inert state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            unlocked_by_quickmote: false,
            active_remote_sessions: 0,
            local_console_activity_detected: false,
        }
    }

    /// Records that Quickmote unlocked the host screen for remote access.
    pub fn record_quickmote_unlock(&mut self) {
        self.unlocked_by_quickmote = true;
        self.local_console_activity_detected = false;
    }

    /// Increments the active remote session counter.
    pub fn on_remote_session_started(&mut self) {
        self.active_remote_sessions = self.active_remote_sessions.saturating_add(1);
    }

    /// Decrements the active remote session counter without underflowing.
    pub fn on_remote_session_ended(&mut self) {
        self.active_remote_sessions = self.active_remote_sessions.saturating_sub(1);
    }

    /// Marks that local console activity occurred, suppressing subsequent automatic relock.
    pub fn record_local_console_activity(&mut self) {
        self.local_console_activity_detected = true;
    }

    /// Queries a [`HostLockMonitor`], latches any observed local console activity, and returns
    /// the current [`HostSessionLockState`].
    ///
    /// # Errors
    ///
    /// Propagates any [`MvpError::HostState`] returned by `monitor`.
    pub fn observe_lock_monitor(
        &mut self,
        monitor: &dyn HostLockMonitor,
    ) -> Result<HostSessionLockState, MvpError> {
        let state = monitor.current_lock_state()?;
        if monitor.local_console_activity_detected()? {
            self.local_console_activity_detected = true;
        }
        Ok(state)
    }

    /// Returns `true` strictly when Quickmote unlocked the host, zero remote sessions remain
    /// active, and no local user activity was detected.
    #[must_use]
    pub const fn should_relock(&self) -> bool {
        self.unlocked_by_quickmote
            && self.active_remote_sessions == 0
            && !self.local_console_activity_detected
    }

    /// Returns `true` when [`Self::should_relock`] is satisfied and `current_state` is
    /// [`HostSessionLockState::ActiveUnlocked`].
    #[must_use]
    pub const fn should_relock_with_state(&self, current_state: HostSessionLockState) -> bool {
        self.should_relock() && matches!(current_state, HostSessionLockState::ActiveUnlocked)
    }

    /// Relocks the host via `backend` if and only if [`Self::should_relock`] returns `true`.
    ///
    /// Clears `unlocked_by_quickmote` on successful relock so repeated calls do not double-lock.
    ///
    /// # Errors
    ///
    /// Propagates any [`MvpError`] returned by [`HostStateBackend::lock_screen`].
    pub fn try_relock<B: HostStateBackend>(&mut self, backend: &mut B) -> Result<bool, MvpError> {
        if !self.should_relock() {
            return Ok(false);
        }
        backend.lock_screen()?;
        self.unlocked_by_quickmote = false;
        Ok(true)
    }

    /// Resets all tracked state back to default.
    pub fn reset(&mut self) {
        *self = Self::new();
    }
}
