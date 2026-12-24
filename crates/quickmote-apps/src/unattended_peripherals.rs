//! Host lock-state monitoring & frame redaction, redacted remote authentication boundaries,
//! Wake-on-LAN relay & bounded offline launch recovery, per-app audio matching, and peripherals.

use std::collections::{BTreeMap, BTreeSet};

use crate::contracts::{CapabilitySupport, HostCapabilityMatrix, HostOsFamily};

/// Observed lock/session state of a remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostLockState {
    /// User graphical session is active and unlocked.
    ActiveUnlocked,
    /// User graphical session exists but screen is locked.
    LockedDesktop,
    /// No active graphical user session exists.
    NoSession,
    /// Lock state could not be determined safely.
    Unknown,
    /// Host is at pre-boot / FileVault / disk encryption prompt and unavailable.
    PrebootUnavailable,
}

/// Reachability vs power state distinction for offline hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostPowerState {
    /// Host is reachable online.
    Online,
    /// Host is unreachable over network/Tailscale while power state is unknown or running.
    OfflineUnreachable,
    /// Host explicitly reported shutdown or deep sleep (powered off).
    PoweredOff,
}

/// Parses OS lock-state probes and enforces strict frame redaction whenever the host is
/// not confirmed [`HostLockState::ActiveUnlocked`].
#[derive(Debug, Clone, Copy, Default)]
pub struct HostLockStateMonitor;

impl HostLockStateMonitor {
    /// Creates a new [`HostLockStateMonitor`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Parses textual output of macOS `CGSessionCopyCurrentDictionary`.
    #[must_use]
    pub fn parse_macos_cg_session(output: &str) -> HostLockState {
        let trimmed = output.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return HostLockState::NoSession;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("filevault") || lower.contains("preboot") {
            return HostLockState::PrebootUnavailable;
        }
        let screen_locked = has_truthy_key(&lower, "cgssessionscreenislocked");
        if screen_locked == Some(true) {
            return HostLockState::LockedDesktop;
        }
        let on_console = has_truthy_key(&lower, "kcgsessiononconsolekey");
        let login_done = has_truthy_key(&lower, "kcgsessionloginwindowdonekey")
            .or_else(|| has_truthy_key(&lower, "kcgssessionloginwindowdonekey"));

        if on_console == Some(false) {
            return HostLockState::NoSession;
        }
        if screen_locked == Some(false) && (on_console == Some(true) || login_done == Some(true)) {
            return HostLockState::ActiveUnlocked;
        }
        if on_console == Some(true) && screen_locked.is_none() {
            // macOS omits CGSSessionScreenIsLocked when unlocked on some versions.
            return HostLockState::ActiveUnlocked;
        }
        HostLockState::Unknown
    }

    /// Parses Linux `loginctl show-session` key=value output and optional
    /// `org.gnome.ScreenSaver` `GetActive` output (`"true"` / `"false"`).
    #[must_use]
    pub fn parse_linux_session_state(
        loginctl_output: &str,
        gnome_screensaver_active: Option<&str>,
    ) -> HostLockState {
        if let Some(gs) = gnome_screensaver_active {
            let gs_lower = gs.trim().to_ascii_lowercase();
            if gs_lower.contains("true") {
                return HostLockState::LockedDesktop;
            }
        }

        let mut locked_hint: Option<bool> = None;
        let mut active: Option<bool> = None;
        let mut state: Option<String> = None;

        for line in loginctl_output.lines() {
            let Some((k, v)) = line.trim().split_once('=') else {
                continue;
            };
            match k.trim() {
                "LockedHint" => locked_hint = parse_bool_token(v),
                "Active" => active = parse_bool_token(v),
                "State" => state = Some(v.trim().to_ascii_lowercase()),
                _ => {}
            }
        }

        if locked_hint == Some(true) {
            return HostLockState::LockedDesktop;
        }
        if matches!(state.as_deref(), Some("closing")) || active == Some(false) {
            return HostLockState::NoSession;
        }
        if active == Some(true)
            && (locked_hint == Some(false) || state.as_deref() == Some("active"))
        {
            return HostLockState::ActiveUnlocked;
        }
        HostLockState::Unknown
    }

    /// Returns `true` whenever video frames MUST be redacted (any state other than
    /// confirmed [`HostLockState::ActiveUnlocked`]).
    #[must_use]
    pub const fn should_redact_frames(lock_state: HostLockState) -> bool {
        !matches!(lock_state, HostLockState::ActiveUnlocked)
    }

    /// Classifies host reachability separately from confirmed powered-off state.
    #[must_use]
    pub const fn classify_power_state(
        reachable: bool,
        explicit_shutdown_recorded: bool,
    ) -> HostPowerState {
        if reachable {
            HostPowerState::Online
        } else if explicit_shutdown_recorded {
            HostPowerState::PoweredOff
        } else {
            HostPowerState::OfflineUnreachable
        }
    }
}

fn has_truthy_key(lower_text: &str, key: &str) -> Option<bool> {
    for line in lower_text.lines() {
        if let Some(pos) = line.find(key) {
            let rest = &line[pos + key.len()..];
            if let Some((_, val)) = rest.split_once('=').or_else(|| rest.split_once(':')) {
                let clean = val
                    .trim()
                    .trim_end_matches(';')
                    .trim_end_matches(',')
                    .trim();
                if matches!(clean, "1" | "true" | "yes") {
                    return Some(true);
                }
                if matches!(clean, "0" | "false" | "no") {
                    return Some(false);
                }
            }
        }
    }
    None
}

fn parse_bool_token(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Active logging/telemetry redaction state during sensitive authentication entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedactedAuthState {
    /// Whether redacted authentication mode is currently active.
    pub active: bool,
    /// Keystroke diagnostic logging (strictly `false` during redacted auth).
    pub keystroke_logging_enabled: bool,
    /// Pipe/IPC payload logging (strictly `false` during redacted auth).
    pub pipe_logging_enabled: bool,
    /// Telemetry logging (strictly `false` during redacted auth).
    pub telemetry_logging_enabled: bool,
}

/// Error returned when remote authentication is disabled or unsupported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteAuthError {
    /// Remote authentication is globally disabled by policy.
    GloballyDisabled,
    /// Host OS lock screen cannot be unlocked by an unprivileged service.
    UnlockLimited(CapabilitySupport),
}

/// Coordinates redacted remote authentication, global disable switch, and honest
/// `Limited` reporting for unprivileged macOS `loginwindow` / GNOME Wayland unlock.
#[derive(Debug, Clone)]
pub struct RemoteAuthCoordinator {
    globally_enabled: bool,
    unlock_capability: CapabilitySupport,
    redacted_state: RedactedAuthState,
}

impl RemoteAuthCoordinator {
    /// Creates a new [`RemoteAuthCoordinator`] initialized from host capabilities.
    #[must_use]
    pub fn new(matrix: &HostCapabilityMatrix) -> Self {
        Self {
            globally_enabled: true,
            unlock_capability: matrix.remote_unlock.clone(),
            redacted_state: RedactedAuthState {
                active: false,
                keystroke_logging_enabled: false,
                pipe_logging_enabled: false,
                telemetry_logging_enabled: true,
            },
        }
    }

    /// Sets the global enable/disable switch for remote authentication.
    pub fn set_globally_enabled(&mut self, enabled: bool) {
        self.globally_enabled = enabled;
        if !enabled {
            self.end_redacted_auth();
        }
    }

    /// Returns the host's lock-screen unlock capability (`Limited` on unprivileged macOS & GNOME).
    #[must_use]
    pub const fn unlock_capability(&self) -> &CapabilitySupport {
        &self.unlock_capability
    }

    /// Enters redacted authentication mode for in-session password/elevation prompts,
    /// immediately disabling keystroke, pipe, and telemetry logging.
    ///
    /// # Errors
    ///
    /// Returns [`RemoteAuthError::GloballyDisabled`] if remote auth is disabled globally.
    pub fn begin_redacted_auth(&mut self) -> Result<RedactedAuthState, RemoteAuthError> {
        if !self.globally_enabled {
            return Err(RemoteAuthError::GloballyDisabled);
        }
        self.redacted_state = RedactedAuthState {
            active: true,
            keystroke_logging_enabled: false,
            pipe_logging_enabled: false,
            telemetry_logging_enabled: false,
        };
        Ok(self.redacted_state)
    }

    /// Exits redacted authentication mode.
    pub fn end_redacted_auth(&mut self) {
        self.redacted_state.active = false;
        self.redacted_state.keystroke_logging_enabled = false;
        self.redacted_state.pipe_logging_enabled = false;
        self.redacted_state.telemetry_logging_enabled = true;
    }

    /// Attempts an unprivileged OS lock-screen unlock, checking the global switch and host capability.
    ///
    /// # Errors
    ///
    /// Returns [`RemoteAuthError::GloballyDisabled`] or [`RemoteAuthError::UnlockLimited`].
    pub fn request_lock_screen_unlock(&self) -> Result<(), RemoteAuthError> {
        if !self.globally_enabled {
            return Err(RemoteAuthError::GloballyDisabled);
        }
        if self.unlock_capability.is_limited() {
            return Err(RemoteAuthError::UnlockLimited(
                self.unlock_capability.clone(),
            ));
        }
        Ok(())
    }

    /// Returns current [`RedactedAuthState`].
    #[must_use]
    pub const fn redacted_state(&self) -> RedactedAuthState {
        self.redacted_state
    }
}

/// Per-device policy when launching an app on an offline/sleeping host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WakePolicy {
    /// Inform the user without sending a wake packet automatically.
    Inform,
    /// Send wake packet automatically when eligible.
    Automatic,
    /// Ask the user before waking (default).
    #[default]
    Ask,
}

/// Paired peer candidate considered for LAN Wake-on-LAN relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanPeerCandidate {
    /// Peer device identifier.
    pub device_id: String,
    /// Whether this peer is cryptographically paired with the owner.
    pub paired: bool,
    /// Whether this peer is currently online and reachable.
    pub online: bool,
    /// Logical subnet key (e.g. `"192.168.1.0/24"`).
    pub subnet_id: String,
}

/// Queued offline launch waiting for a waking host to recover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingOfflineLaunch {
    /// Unique launch queue identifier.
    pub queue_id: String,
    /// Target host device identifier.
    pub host_device_id: String,
    /// Target application identifier.
    pub app_id: String,
    /// Monotonic expiration timestamp (milliseconds).
    pub expires_at_ms: u64,
    /// Whether this entry has already executed or been cancelled.
    pub consumed: bool,
}

/// Coordinates per-device wake policies, paired LAN WoL relay selection, bounded at-most-once
/// offline launch recovery, and zero idle probing in Desktop-only mode.
#[derive(Debug, Clone, Default)]
pub struct WakeCoordinator {
    device_policies: BTreeMap<String, WakePolicy>,
    pending_launches: BTreeMap<String, PendingOfflineLaunch>,
    max_pending_launches: usize,
}

impl WakeCoordinator {
    /// Creates a new [`WakeCoordinator`] with a bounded offline launch queue capacity.
    #[must_use]
    pub fn new(max_pending_launches: usize) -> Self {
        Self {
            device_policies: BTreeMap::new(),
            pending_launches: BTreeMap::new(),
            max_pending_launches: max_pending_launches.max(1),
        }
    }

    /// Sets the [`WakePolicy`] for a specific host device.
    pub fn set_device_policy(&mut self, host_device_id: impl Into<String>, policy: WakePolicy) {
        self.device_policies.insert(host_device_id.into(), policy);
    }

    /// Returns the effective [`WakePolicy`] for `host_device_id` (defaults to [`WakePolicy::Ask`]).
    #[must_use]
    pub fn device_policy(&self, host_device_id: &str) -> WakePolicy {
        self.device_policies
            .get(host_device_id)
            .copied()
            .unwrap_or(WakePolicy::Ask)
    }

    /// Selects a paired, online peer on the same LAN subnet as `target_subnet_id` to act as
    /// Wake-on-LAN relay (excluding the sleeping target itself).
    #[must_use]
    pub fn select_wol_relay<'a>(
        target_device_id: &str,
        target_subnet_id: &str,
        peers: &'a [LanPeerCandidate],
    ) -> Option<&'a LanPeerCandidate> {
        peers
            .iter()
            .filter(|p| {
                p.device_id != target_device_id
                    && p.paired
                    && p.online
                    && p.subnet_id == target_subnet_id
            })
            .min_by(|a, b| a.device_id.cmp(&b.device_id))
    }

    /// Enqueues a bounded offline launch with an expiration timestamp.
    ///
    /// Returns `false` if the queue is at capacity and cannot accept more pending launches.
    pub fn queue_offline_launch(&mut self, launch: PendingOfflineLaunch) -> bool {
        let active_count = self
            .pending_launches
            .values()
            .filter(|l| !l.consumed)
            .count();
        if active_count >= self.max_pending_launches
            && !self.pending_launches.contains_key(&launch.queue_id)
        {
            return false;
        }
        self.pending_launches
            .insert(launch.queue_id.clone(), launch);
        true
    }

    /// Cancels a pending offline launch so it will never execute when the host recovers.
    pub fn cancel_offline_launch(&mut self, queue_id: &str) -> bool {
        if let Some(item) = self.pending_launches.get_mut(queue_id) {
            item.consumed = true;
            true
        } else {
            false
        }
    }

    /// Drains non-expired, uncancelled pending launches for `host_device_id` upon recovery,
    /// guaranteeing each queued launch fires **at most once**.
    pub fn on_host_recovered(
        &mut self,
        host_device_id: &str,
        now_ms: u64,
    ) -> Vec<PendingOfflineLaunch> {
        let mut ready = Vec::new();
        for item in self.pending_launches.values_mut() {
            if item.host_device_id != host_device_id || item.consumed {
                continue;
            }
            item.consumed = true;
            if now_ms <= item.expires_at_ms {
                ready.push(item.clone());
            }
        }
        ready
    }

    /// Returns target device IDs to probe while idle.
    ///
    /// Strictly returns an empty list in Desktop-only mode (`apps_mode_enabled == false`) so
    /// zero idle background probes occur.
    #[must_use]
    pub fn idle_probe_targets(&self, apps_mode_enabled: bool, now_ms: u64) -> Vec<String> {
        if !apps_mode_enabled {
            return Vec::new();
        }
        let mut targets = BTreeSet::new();
        for item in self.pending_launches.values() {
            if !item.consumed && now_ms <= item.expires_at_ms {
                targets.insert(item.host_device_id.clone());
            }
        }
        targets.into_iter().collect()
    }
}

/// PipeWire audio node metadata used for Linux per-app audio matching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeWireAudioNode {
    /// PipeWire node identifier.
    pub node_id: u32,
    /// Process ID owning the audio stream.
    pub process_id: u32,
    /// Optional cgroup path (used to match helper/renderer child processes).
    pub cgroup_path: Option<String>,
}

/// Local peripheral forwarding kind requiring explicit user consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LocalMediaPeripheral {
    /// Local microphone forwarded to remote app.
    Microphone,
    /// Local camera forwarded to remote app.
    Camera,
}

/// Raw stylus / drawing tablet sample before HiDPI scale normalization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawTabletSample {
    /// Logical X coordinate inside viewer surface.
    pub x: f32,
    /// Logical Y coordinate inside viewer surface.
    pub y: f32,
    /// Raw pressure value (clamped to `0.0..=1.0`).
    pub pressure: f32,
    /// Horizontal tilt in degrees (`-90.0..=90.0`).
    pub tilt_x: f32,
    /// Vertical tilt in degrees (`-90.0..=90.0`).
    pub tilt_y: f32,
}

/// Normalized drawing tablet sample ready for remote host injection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransformedTabletSample {
    /// Host physical X coordinate after scale transformation.
    pub host_x: f32,
    /// Host physical Y coordinate after scale transformation.
    pub host_y: f32,
    /// Clamped normalized pressure (`0.0..=1.0`).
    pub pressure: f32,
    /// Clamped tilt X (`-90.0..=90.0`).
    pub tilt_x: f32,
    /// Clamped tilt Y (`-90.0..=90.0`).
    pub tilt_y: f32,
}

/// Bounded copy-only virtual printer job submitted by a remote application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualPrintJob {
    /// Unique print job identifier.
    pub job_id: String,
    /// Document byte payload size.
    pub pdf_bytes: usize,
    /// Page count.
    pub pages: u32,
}

/// Manages per-app audio matching (macOS 14.2+ gated / Linux PipeWire PID+cgroup),
/// explicit mic/camera consent & live indicators, virtual printer sink, tablet scaling,
/// and scoped USB capability reporting.
#[derive(Debug, Clone)]
pub struct AudioAndPeripheralManager {
    capabilities: HostCapabilityMatrix,
    consented_peripherals: BTreeSet<LocalMediaPeripheral>,
    active_peripherals: BTreeSet<LocalMediaPeripheral>,
    max_print_job_bytes: usize,
    print_queue: Vec<VirtualPrintJob>,
}

impl AudioAndPeripheralManager {
    /// Creates a new [`AudioAndPeripheralManager`] backed by `capabilities`.
    #[must_use]
    pub fn new(capabilities: HostCapabilityMatrix, max_print_job_bytes: usize) -> Self {
        Self {
            capabilities,
            consented_peripherals: BTreeSet::new(),
            active_peripherals: BTreeSet::new(),
            max_print_job_bytes,
            print_queue: Vec::new(),
        }
    }

    /// Returns whether per-app audio capture is supported on this host (runtime-gated on macOS 14.2+).
    #[must_use]
    pub const fn per_app_audio_capability(&self) -> &CapabilitySupport {
        &self.capabilities.app_audio_capture
    }

    /// Returns whether per-app audio can be selected for the given host OS and version.
    #[must_use]
    pub const fn can_select_per_app_audio(&self) -> bool {
        match self.capabilities.os_family {
            HostOsFamily::MacOs => {
                self.capabilities.os_version.at_least(14, 2)
                    && self.capabilities.app_audio_capture.is_supported()
            }
            HostOsFamily::LinuxWayland => self.capabilities.app_audio_capture.is_supported(),
            HostOsFamily::WindowsPlanned => false,
        }
    }

    /// Matches Linux PipeWire audio nodes belonging to `target_pids` or sharing `target_cgroup_prefix`
    /// (captures helper/audio renderer subprocesses inside the same app cgroup).
    #[must_use]
    pub fn match_linux_pipewire_nodes(
        nodes: &[PipeWireAudioNode],
        target_pids: &BTreeSet<u32>,
        target_cgroup_prefix: Option<&str>,
    ) -> Vec<u32> {
        nodes
            .iter()
            .filter(|node| {
                let pid_match = target_pids.contains(&node.process_id);
                let cgroup_match = target_cgroup_prefix.is_some_and(|prefix| {
                    node.cgroup_path
                        .as_deref()
                        .is_some_and(|cg| cg.starts_with(prefix))
                });
                pid_match || cgroup_match
            })
            .map(|node| node.node_id)
            .collect()
    }

    /// Grants explicit user consent for forwarding a local microphone or camera.
    pub fn grant_media_consent(&mut self, peripheral: LocalMediaPeripheral) {
        self.consented_peripherals.insert(peripheral);
    }

    /// Revokes consent and immediately stops forwarding `peripheral`.
    pub fn revoke_media_consent(&mut self, peripheral: LocalMediaPeripheral) {
        self.consented_peripherals.remove(&peripheral);
        self.active_peripherals.remove(&peripheral);
    }

    /// Starts forwarding a local microphone or camera ONLY if explicit consent was granted.
    pub fn start_media_forwarding(&mut self, peripheral: LocalMediaPeripheral) -> bool {
        if !self.consented_peripherals.contains(&peripheral) {
            return false;
        }
        self.active_peripherals.insert(peripheral);
        true
    }

    /// Stops forwarding `peripheral` and clears its live indicator.
    pub fn stop_media_forwarding(&mut self, peripheral: LocalMediaPeripheral) {
        self.active_peripherals.remove(&peripheral);
    }

    /// Returns the set of currently active mic/camera forwarding indicators for UI display.
    #[must_use]
    pub const fn active_media_indicators(&self) -> &BTreeSet<LocalMediaPeripheral> {
        &self.active_peripherals
    }

    /// Accepts a bounded virtual printer job if within `max_print_job_bytes`.
    pub fn submit_print_job(&mut self, job: VirtualPrintJob) -> bool {
        if job.pdf_bytes == 0 || job.pdf_bytes > self.max_print_job_bytes || job.pages == 0 {
            return false;
        }
        self.print_queue.push(job);
        true
    }

    /// Returns queued virtual printer jobs.
    #[must_use]
    pub fn print_queue(&self) -> &[VirtualPrintJob] {
        &self.print_queue
    }

    /// Transforms a viewer stylus/tablet sample into host coordinates applying HiDPI scale
    /// and clamping pressure (`0.0..=1.0`) and tilt (`-90.0..=90.0`).
    #[must_use]
    pub fn transform_tablet_sample(
        sample: RawTabletSample,
        viewer_to_host_scale_x: f32,
        viewer_to_host_scale_y: f32,
    ) -> TransformedTabletSample {
        TransformedTabletSample {
            host_x: (sample.x * viewer_to_host_scale_x).max(0.0),
            host_y: (sample.y * viewer_to_host_scale_y).max(0.0),
            pressure: sample.pressure.clamp(0.0, 1.0),
            tilt_x: sample.tilt_x.clamp(-90.0, 90.0),
            tilt_y: sample.tilt_y.clamp(-90.0, 90.0),
        }
    }

    /// Returns the scoped USB forwarding capability matrix entry (`Limited` for DriverKit / `usbip`).
    #[must_use]
    pub const fn usb_forwarding_capability(&self) -> &CapabilitySupport {
        &self.capabilities.usb_forwarding
    }
}
