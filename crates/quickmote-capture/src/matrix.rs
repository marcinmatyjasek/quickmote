//! Five-state Milestone M1 Ubuntu session-capture experiment matrix types.

use std::fmt;

/// The five mandatory Ubuntu desktop capture validation scenarios for Milestone M1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum M1ScenarioId {
    /// Active unlocked desktop session with a connected physical monitor.
    ActiveDesktopWithMonitor,
    /// Subsequent reconnect reusing a persisted `restore_token` with no display picker.
    ReconnectWithoutDisplayPicker,
    /// Headless host with no physical monitor connected.
    HeadlessNoMonitor,
    /// Active desktop session while the lock screen is engaged.
    LockedScreen,
    /// Post-reboot / login screen state with no active logged-in desktop session.
    NoActiveSessionAndPostReboot,
}

impl M1ScenarioId {
    /// Returns all five M1 experiment scenarios in canonical order.
    pub const fn all() -> [Self; 5] {
        [
            Self::ActiveDesktopWithMonitor,
            Self::ReconnectWithoutDisplayPicker,
            Self::HeadlessNoMonitor,
            Self::LockedScreen,
            Self::NoActiveSessionAndPostReboot,
        ]
    }

    /// Returns a stable hyphenated identifier for this scenario.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ActiveDesktopWithMonitor => "active-desktop-with-monitor",
            Self::ReconnectWithoutDisplayPicker => "reconnect-without-display-picker",
            Self::HeadlessNoMonitor => "headless-no-monitor",
            Self::LockedScreen => "locked-screen",
            Self::NoActiveSessionAndPostReboot => "no-active-session-and-post-reboot",
        }
    }
}

impl fmt::Display for M1ScenarioId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Verification outcome for a single M1 experiment scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExperimentStatus {
    /// Observed behavior satisfied the scenario requirement on a real target host.
    Passed,
    /// Observed behavior failed to satisfy the scenario requirement.
    Failed,
    /// Scenario could not be executed in the current environment (reported honestly).
    Unverified,
}

impl ExperimentStatus {
    /// Returns the uppercase status label (`"PASSED"`, `"FAILED"`, or `"UNVERIFIED"`).
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Passed => "PASSED",
            Self::Failed => "FAILED",
            Self::Unverified => "UNVERIFIED",
        }
    }
}

impl fmt::Display for ExperimentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Recorded outcome, evidence, and explanation for one M1 scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M1ScenarioResult {
    /// Scenario identifier.
    pub scenario: M1ScenarioId,
    /// Verification outcome (`Passed`, `Failed`, or `Unverified`).
    pub status: ExperimentStatus,
    /// Observable evidence collected during execution (empty when unverified).
    pub evidence: String,
    /// Explanatory context or reason why a scenario failed or remained unverified.
    pub reason: String,
}

/// Complete five-scenario M1 capture verification matrix for a host platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M1ExperimentMatrix {
    /// Platform string where this matrix was recorded (e.g., `"linux-x86_64"` or `"macos-aarch64"`).
    pub host_platform: String,
    /// Per-scenario outcomes.
    pub scenarios: Vec<M1ScenarioResult>,
}

impl M1ExperimentMatrix {
    /// Builds an honest matrix marking all five Linux M1 scenarios as [`ExperimentStatus::Unverified`]
    /// when running on a non-Linux development host.
    pub fn unverified_for_non_linux(platform: &str, reason: &str) -> Self {
        let scenarios = M1ScenarioId::all()
            .into_iter()
            .map(|scenario| M1ScenarioResult {
                scenario,
                status: ExperimentStatus::Unverified,
                evidence: String::new(),
                reason: reason.to_owned(),
            })
            .collect();

        Self {
            host_platform: platform.to_owned(),
            scenarios,
        }
    }

    /// Returns `true` if every scenario in [`M1ScenarioId::all`] appears exactly once.
    pub fn all_scenarios_present(&self) -> bool {
        let required = M1ScenarioId::all();
        self.scenarios.len() == required.len()
            && required.iter().all(|expected| {
                self.scenarios
                    .iter()
                    .filter(|r| r.scenario == *expected)
                    .count()
                    == 1
            })
    }
}
