//! Five-state Milestone M5 macOS host capture verification and platform-limitation audit matrix.

use std::fmt;

use crate::matrix::ExperimentStatus;

/// The five mandatory macOS host capture validation scenarios for Milestone M5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum M5ScenarioId {
    /// Active unlocked macOS desktop session with a connected physical monitor.
    ActiveDesktopWithMonitor,
    /// Subsequent ScreenCaptureKit reconnect without an interactive picker prompt.
    ReconnectWithoutPicker,
    /// Headless Mac host with no physical display connected.
    HeadlessNoMonitor,
    /// Active desktop session while the macOS lock screen is engaged.
    LockedScreen,
    /// Post-reboot login screen and FileVault pre-boot state.
    PostRebootAndFileVault,
}

impl M5ScenarioId {
    /// Returns all five M5 experiment scenarios in canonical order.
    #[must_use]
    pub const fn all() -> [Self; 5] {
        [
            Self::ActiveDesktopWithMonitor,
            Self::ReconnectWithoutPicker,
            Self::HeadlessNoMonitor,
            Self::LockedScreen,
            Self::PostRebootAndFileVault,
        ]
    }

    /// Returns a stable hyphenated identifier for this scenario.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ActiveDesktopWithMonitor => "active-desktop-with-monitor",
            Self::ReconnectWithoutPicker => "reconnect-without-picker",
            Self::HeadlessNoMonitor => "headless-no-monitor",
            Self::LockedScreen => "locked-screen",
            Self::PostRebootAndFileVault => "post-reboot-and-filevault",
        }
    }
}

impl fmt::Display for M5ScenarioId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Recorded outcome, platform-limitation flag, evidence, explanation, and mitigation guidance for
/// one Milestone M5 macOS host scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M5ScenarioResult {
    /// Scenario identifier.
    pub scenario: M5ScenarioId,
    /// Verification outcome (`Passed`, `Failed`, or `Unverified`).
    pub status: ExperimentStatus,
    /// Whether this scenario reflects a confirmed macOS operating-system platform limitation.
    pub confirmed_limitation: bool,
    /// Observable evidence collected during non-destructive probing (empty when unavailable).
    pub evidence: String,
    /// Explanatory context or reason why a scenario passed, failed, or remained unverified.
    pub reason: String,
    /// Recommended operational or engineering mitigation for operators.
    pub mitigation: String,
}

/// Complete five-scenario Milestone M5 macOS host capture audit matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M5ExperimentMatrix {
    /// Platform string where this matrix was recorded (e.g., `"macos-aarch64"` or `"linux-x86_64"`).
    pub host_platform: String,
    /// Per-scenario outcomes.
    pub scenarios: Vec<M5ScenarioResult>,
}

impl M5ExperimentMatrix {
    /// Builds an honest matrix marking all five macOS M5 scenarios as [`ExperimentStatus::Unverified`]
    /// when running on a non-macOS host.
    #[must_use]
    pub fn unverified_for_non_macos(platform: &str, reason: &str) -> Self {
        let scenarios = M5ScenarioId::all()
            .into_iter()
            .map(|scenario| M5ScenarioResult {
                scenario,
                status: ExperimentStatus::Unverified,
                confirmed_limitation: false,
                evidence: String::new(),
                reason: reason.to_owned(),
                mitigation: default_mitigation(scenario).to_owned(),
            })
            .collect();

        Self {
            host_platform: platform.to_owned(),
            scenarios,
        }
    }

    /// Returns `true` if every scenario in [`M5ScenarioId::all`] appears exactly once.
    #[must_use]
    pub fn all_scenarios_present(&self) -> bool {
        let required = M5ScenarioId::all();
        self.scenarios.len() == required.len()
            && required.iter().all(|expected| {
                self.scenarios
                    .iter()
                    .filter(|result| result.scenario == *expected)
                    .count()
                    == 1
            })
    }
}

/// Sanitized snapshot of live macOS host permissions, displays, power/FileVault state, and
/// `ScreenCaptureKit` probe results used to evaluate [`M5ExperimentMatrix`].
#[derive(Debug, Clone, PartialEq)]
pub struct MacOsHostAuditSnapshot {
    /// Target host platform identifier (e.g. `"macos-aarch64"`).
    pub platform: String,
    /// Whether `CGPreflightScreenCaptureAccess()` reported Screen Recording permission granted.
    pub screen_recording_granted: bool,
    /// Whether `AXIsProcessTrusted()` reported Accessibility permission granted for input injection.
    pub accessibility_trusted: bool,
    /// Whether `CGSessionCopyCurrentDictionary()` reported the screen locked (`None` if unknown).
    pub screen_locked: Option<bool>,
    /// FileVault full-disk encryption state from `fdesetup status` (`None` if unavailable).
    pub filevault_enabled: Option<bool>,
    /// Wake-on-Network (`womp`) state from `pmset -g` (`None` if unavailable).
    pub wake_on_network: Option<bool>,
    /// Number of active displays reported by `SCShareableContent`.
    pub display_count: usize,
    /// Native pixel width of the primary display (`0` if headless).
    pub primary_width: u32,
    /// Native pixel height of the primary display (`0` if headless).
    pub primary_height: u32,
    /// Whether the live `SCStream` capture probe succeeded with non-zero frames.
    pub live_capture_ok: bool,
    /// Number of complete frames received during the initial `SCStream` probe.
    pub frames_captured: u64,
    /// Number of captured frames containing non-zero pixel data.
    pub non_zero_frames: u64,
    /// Median per-frame capture/pack latency in milliseconds, if measured.
    pub capture_p50_ms: Option<f64>,
    /// Whether an immediate second `SCStream` session succeeded without an interactive picker.
    pub reconnect_without_picker_ok: bool,
    /// Optional diagnostic error string from the live capture probe.
    pub capture_error: Option<String>,
}

/// Evaluates a sanitized [`MacOsHostAuditSnapshot`] into a complete five-state
/// [`M5ExperimentMatrix`], reporting verified passes, failures, and honest `UNVERIFIED` /
/// confirmed OS platform limitations.
#[must_use]
pub fn evaluate_macos_m5_matrix(snapshot: &MacOsHostAuditSnapshot) -> M5ExperimentMatrix {
    let scenarios = vec![
        evaluate_active_desktop(snapshot),
        evaluate_reconnect_without_picker(snapshot),
        evaluate_headless_no_monitor(snapshot),
        evaluate_locked_screen(snapshot),
        evaluate_post_reboot_and_filevault(snapshot),
    ];

    M5ExperimentMatrix {
        host_platform: snapshot.platform.clone(),
        scenarios,
    }
}

fn evaluate_active_desktop(snapshot: &MacOsHostAuditSnapshot) -> M5ScenarioResult {
    let p50_str = snapshot
        .capture_p50_ms
        .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.2}ms"));
    let evidence = format!(
        "displays={} primary={}x{} frames={}/{} non_zero capture_p50={} screen_recording={} accessibility={}",
        snapshot.display_count,
        snapshot.primary_width,
        snapshot.primary_height,
        snapshot.non_zero_frames,
        snapshot.frames_captured,
        p50_str,
        snapshot.screen_recording_granted,
        snapshot.accessibility_trusted,
    );

    if snapshot.screen_recording_granted
        && snapshot.live_capture_ok
        && snapshot.frames_captured > 0
        && snapshot.non_zero_frames > 0
    {
        M5ScenarioResult {
            scenario: M5ScenarioId::ActiveDesktopWithMonitor,
            status: ExperimentStatus::Passed,
            confirmed_limitation: false,
            evidence,
            reason: "ScreenCaptureKit delivered live non-zero frames on the active desktop session"
                .into(),
            mitigation: default_mitigation(M5ScenarioId::ActiveDesktopWithMonitor).into(),
        }
    } else if snapshot.screen_recording_granted
        && !snapshot.live_capture_ok
        && snapshot.capture_error.is_some()
    {
        M5ScenarioResult {
            scenario: M5ScenarioId::ActiveDesktopWithMonitor,
            status: ExperimentStatus::Failed,
            confirmed_limitation: false,
            evidence,
            reason: format!(
                "live ScreenCaptureKit capture failed despite Screen Recording permission: {}",
                snapshot.capture_error.as_deref().unwrap_or("unknown error")
            ),
            mitigation: default_mitigation(M5ScenarioId::ActiveDesktopWithMonitor).into(),
        }
    } else {
        let reason = if !snapshot.screen_recording_granted {
            "Screen Recording TCC permission is not granted for this process".to_owned()
        } else if snapshot.display_count == 0 {
            "no physical or virtual display is currently attached".to_owned()
        } else {
            "live ScreenCaptureKit desktop capture probe was not executed".to_owned()
        };
        M5ScenarioResult {
            scenario: M5ScenarioId::ActiveDesktopWithMonitor,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: false,
            evidence,
            reason,
            mitigation: default_mitigation(M5ScenarioId::ActiveDesktopWithMonitor).into(),
        }
    }
}

fn evaluate_reconnect_without_picker(snapshot: &MacOsHostAuditSnapshot) -> M5ScenarioResult {
    let evidence = format!(
        "live_capture_ok={} reconnect_without_picker_ok={} screen_recording={}",
        snapshot.live_capture_ok,
        snapshot.reconnect_without_picker_ok,
        snapshot.screen_recording_granted
    );

    if snapshot.reconnect_without_picker_ok {
        M5ScenarioResult {
            scenario: M5ScenarioId::ReconnectWithoutPicker,
            status: ExperimentStatus::Passed,
            confirmed_limitation: false,
            evidence,
            reason: "second consecutive SCStream session started and produced non-zero frames with zero picker UI".into(),
            mitigation: default_mitigation(M5ScenarioId::ReconnectWithoutPicker).into(),
        }
    } else if snapshot.live_capture_ok {
        M5ScenarioResult {
            scenario: M5ScenarioId::ReconnectWithoutPicker,
            status: ExperimentStatus::Failed,
            confirmed_limitation: false,
            evidence,
            reason: format!(
                "initial SCStream succeeded but immediate reconnect failed: {}",
                snapshot
                    .capture_error
                    .as_deref()
                    .unwrap_or("no frame received")
            ),
            mitigation: default_mitigation(M5ScenarioId::ReconnectWithoutPicker).into(),
        }
    } else {
        M5ScenarioResult {
            scenario: M5ScenarioId::ReconnectWithoutPicker,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: false,
            evidence,
            reason:
                "cannot verify reconnect without an initial successful ScreenCaptureKit session"
                    .into(),
            mitigation: default_mitigation(M5ScenarioId::ReconnectWithoutPicker).into(),
        }
    }
}

fn evaluate_headless_no_monitor(snapshot: &MacOsHostAuditSnapshot) -> M5ScenarioResult {
    let evidence = format!(
        "display_count={} live_capture_ok={}",
        snapshot.display_count, snapshot.live_capture_ok
    );

    if snapshot.display_count == 0 && snapshot.live_capture_ok {
        M5ScenarioResult {
            scenario: M5ScenarioId::HeadlessNoMonitor,
            status: ExperimentStatus::Passed,
            confirmed_limitation: false,
            evidence,
            reason: "capture succeeded while headless with zero physical displays".into(),
            mitigation: default_mitigation(M5ScenarioId::HeadlessNoMonitor).into(),
        }
    } else if snapshot.display_count == 0 && !snapshot.live_capture_ok {
        M5ScenarioResult {
            scenario: M5ScenarioId::HeadlessNoMonitor,
            status: ExperimentStatus::Failed,
            confirmed_limitation: true,
            evidence,
            reason: "macOS ScreenCaptureKit requires at least one active display; headless host reported 0 displays".into(),
            mitigation: default_mitigation(M5ScenarioId::HeadlessNoMonitor).into(),
        }
    } else {
        M5ScenarioResult {
            scenario: M5ScenarioId::HeadlessNoMonitor,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: false,
            evidence,
            reason: format!(
                "{} physical/active display(s) attached; monitor cannot be safely disconnected automatically during audit",
                snapshot.display_count
            ),
            mitigation: default_mitigation(M5ScenarioId::HeadlessNoMonitor).into(),
        }
    }
}

fn evaluate_locked_screen(snapshot: &MacOsHostAuditSnapshot) -> M5ScenarioResult {
    let locked_label = match snapshot.screen_locked {
        Some(true) => "locked",
        Some(false) => "unlocked",
        None => "unknown",
    };
    let evidence = format!(
        "screen_state={} live_capture_ok={}",
        locked_label, snapshot.live_capture_ok
    );

    if snapshot.screen_locked == Some(true) && !snapshot.live_capture_ok {
        M5ScenarioResult {
            scenario: M5ScenarioId::LockedScreen,
            status: ExperimentStatus::Failed,
            confirmed_limitation: true,
            evidence,
            reason: "macOS WindowServer/TCC blocks ScreenCaptureKit frame capture and CGEvent input injection while the lock screen is active".into(),
            mitigation: default_mitigation(M5ScenarioId::LockedScreen).into(),
        }
    } else if snapshot.screen_locked == Some(true) && snapshot.live_capture_ok {
        M5ScenarioResult {
            scenario: M5ScenarioId::LockedScreen,
            status: ExperimentStatus::Passed,
            confirmed_limitation: false,
            evidence,
            reason: "ScreenCaptureKit produced live frames while screen_locked reported true"
                .into(),
            mitigation: default_mitigation(M5ScenarioId::LockedScreen).into(),
        }
    } else {
        M5ScenarioResult {
            scenario: M5ScenarioId::LockedScreen,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: false,
            evidence,
            reason: "macOS ScreenCaptureKit and CGEvent are restricted by WindowServer/TCC on the lock screen; lock-screen state was not triggered destructively during audit".into(),
            mitigation: default_mitigation(M5ScenarioId::LockedScreen).into(),
        }
    }
}

fn evaluate_post_reboot_and_filevault(snapshot: &MacOsHostAuditSnapshot) -> M5ScenarioResult {
    let fv_label = match snapshot.filevault_enabled {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    };
    let womp_label = match snapshot.wake_on_network {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    };
    let evidence = format!("filevault={fv_label}, womp={womp_label}");

    match snapshot.filevault_enabled {
        Some(true) => M5ScenarioResult {
            scenario: M5ScenarioId::PostRebootAndFileVault,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: true,
            evidence,
            reason: "FileVault full-disk encryption blocks pre-boot networking/Tailscale until local disk unlock, and macOS Aqua GUI user agents require interactive sign-in before ScreenCaptureKit and Accessibility run; reboot was not triggered destructively".into(),
            mitigation: default_mitigation(M5ScenarioId::PostRebootAndFileVault).into(),
        },
        Some(false) => M5ScenarioResult {
            scenario: M5ScenarioId::PostRebootAndFileVault,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: true,
            evidence,
            reason: "FileVault is off, but macOS Aqua GUI session still requires interactive user sign-in before ScreenCaptureKit and Accessibility host agents can capture or inject input; reboot was not triggered destructively".into(),
            mitigation: default_mitigation(M5ScenarioId::PostRebootAndFileVault).into(),
        },
        None => M5ScenarioResult {
            scenario: M5ScenarioId::PostRebootAndFileVault,
            status: ExperimentStatus::Unverified,
            confirmed_limitation: false,
            evidence,
            reason: "FileVault status could not be determined and post-reboot state was not triggered destructively".into(),
            mitigation: default_mitigation(M5ScenarioId::PostRebootAndFileVault).into(),
        },
    }
}

const fn default_mitigation(scenario: M5ScenarioId) -> &'static str {
    match scenario {
        M5ScenarioId::ActiveDesktopWithMonitor => {
            "Grant Screen Recording and Accessibility TCC permissions to the signed host binary in System Settings > Privacy & Security."
        }
        M5ScenarioId::ReconnectWithoutPicker => {
            "Preserve a stable code signature and LaunchAgent/app bundle identity so macOS Screen Recording TCC persists across reconnects."
        }
        M5ScenarioId::HeadlessNoMonitor => {
            "Attach an HDMI/DisplayPort dummy plug or configure a macOS virtual display driver (e.g. CGVirtualDisplay) so ScreenCaptureKit always has an active display surface."
        }
        M5ScenarioId::LockedScreen => {
            "Keep the host unlocked during unattended sessions (or prevent idle lock via caffeinate/power settings) and unlock locally or via macOS Screen Sharing if locked."
        }
        M5ScenarioId::PostRebootAndFileVault => {
            "Unlock FileVault at the local console (or use `fdesetup authrestart` for planned reboots), enable Wake-on-Network (`womp`), and sign into the Aqua GUI session before connecting."
        }
    }
}
