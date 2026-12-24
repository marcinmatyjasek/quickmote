//! MVP performance and resource target evaluation and live process measurement helpers.

use std::fs;
use std::path::Path;

use crate::error::MvpError;

/// MVP home-network performance thresholds defined for Quickmote.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MvpPerformanceTargets {
    /// Minimum target horizontal resolution in pixels (2560).
    pub target_width: u32,
    /// Minimum target vertical resolution in pixels (1440).
    pub target_height: u32,
    /// Minimum target frame rate during motion in frames per second (60.0).
    pub target_fps: f64,
    /// Strict upper bound on median (P50) click-to-display latency in milliseconds (< 30.0).
    pub max_click_p50_ms: f64,
    /// Strict upper bound on P95 click-to-display latency in milliseconds (< 50.0).
    pub max_click_p95_ms: f64,
    /// Strict upper bound on P99 click-to-display latency in milliseconds (< 80.0).
    pub max_click_p99_ms: f64,
    /// Strict upper bound on time from host selection to usable desktop in milliseconds (< 1000.0).
    pub max_time_to_usable_ms: f64,
    /// Strict upper bound on dropped frames at a fixed frame rate as a percentage (< 1.0).
    pub max_dropped_frame_pct: f64,
}

impl Default for MvpPerformanceTargets {
    fn default() -> Self {
        Self {
            target_width: 2560,
            target_height: 1440,
            target_fps: 60.0,
            max_click_p50_ms: 30.0,
            max_click_p95_ms: 50.0,
            max_click_p99_ms: 80.0,
            max_time_to_usable_ms: 1000.0,
            max_dropped_frame_pct: 1.0,
        }
    }
}

/// MVP per-installation resource usage thresholds defined for Quickmote.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MvpResourceTargets {
    /// Strict upper bound on background idle memory in MiB (< 30.0).
    pub max_idle_ram_mb: f64,
    /// Strict upper bound on background idle average CPU usage (% of one core, < 0.1).
    pub max_idle_cpu_pct: f64,
    /// Strict upper bound on main window RAM without an active session in MiB (< 80.0).
    pub max_main_window_ram_mb: f64,
    /// Strict upper bound on active 1440p session RAM in MiB (< 250.0).
    pub max_session_1440p_ram_mb: f64,
    /// Strict upper bound on hardware-accelerated 1440p 60 FPS CPU usage (% of one core, < 10.0).
    pub max_session_1440p_cpu_pct: f64,
    /// Strict upper bound on installed binary/package size in MiB (< 50.0).
    pub max_installed_size_mb: f64,
    /// Strict upper bound on time to open the application window in milliseconds (< 300.0).
    pub max_window_open_ms: f64,
}

impl Default for MvpResourceTargets {
    fn default() -> Self {
        Self {
            max_idle_ram_mb: 30.0,
            max_idle_cpu_pct: 0.1,
            max_main_window_ram_mb: 80.0,
            max_session_1440p_ram_mb: 250.0,
            max_session_1440p_cpu_pct: 10.0,
            max_installed_size_mb: 50.0,
            max_window_open_ms: 300.0,
        }
    }
}

/// Verification status for a single target evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetCheckStatus {
    /// Measurement satisfied the target threshold.
    Pass,
    /// Measurement failed the target threshold or was invalid.
    Fail,
    /// Metric was not measured in the current run and must be reported honestly.
    Unverified,
}

/// Evaluation result for a single MVP performance or resource target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetEvaluation {
    /// Human-readable metric name.
    pub metric: String,
    /// Formatted target threshold expression.
    pub target: String,
    /// Formatted observed value (or `"unmeasured"` when [`TargetCheckStatus::Unverified`]).
    pub observed: String,
    /// Outcome status of comparing `observed` against `target`.
    pub status: TargetCheckStatus,
    /// Additional context explaining passes, failures, or missing measurements.
    pub notes: String,
}

/// Measured performance metrics for an MVP evaluation run.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ObservedPerformance {
    /// Observed horizontal resolution in pixels (`0` if unmeasured).
    pub width: u32,
    /// Observed vertical resolution in pixels (`0` if unmeasured).
    pub height: u32,
    /// Observed frame rate during motion (FPS).
    pub fps: Option<f64>,
    /// Observed median (P50) click-to-display latency in milliseconds.
    pub click_p50_ms: Option<f64>,
    /// Observed P95 click-to-display latency in milliseconds.
    pub click_p95_ms: Option<f64>,
    /// Observed P99 click-to-display latency in milliseconds.
    pub click_p99_ms: Option<f64>,
    /// Observed time from selecting an available paired host to a usable desktop (ms).
    pub time_to_usable_ms: Option<f64>,
    /// Observed dropped frames percentage during fixed-frame-rate streaming.
    pub dropped_frame_pct: Option<f64>,
}

/// Measured resource usage metrics for an MVP evaluation run.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ObservedResources {
    /// Background process resident memory with no window open (MiB).
    pub idle_ram_mb: Option<f64>,
    /// Background average CPU usage with no window open (% of one core).
    pub idle_cpu_pct: Option<f64>,
    /// Resident memory with main window open and no active session (MiB).
    pub main_window_ram_mb: Option<f64>,
    /// Resident memory during an active 1440p session (MiB).
    pub session_1440p_ram_mb: Option<f64>,
    /// Average CPU usage during a hardware-accelerated 1440p 60 FPS session (% of one core).
    pub session_1440p_cpu_pct: Option<f64>,
    /// Installed application size on disk (MiB).
    pub installed_size_mb: Option<f64>,
    /// Time to open the main application window (ms).
    pub window_open_ms: Option<f64>,
}

/// Evaluates observed performance metrics against [`MvpPerformanceTargets`].
///
/// Any unmeasured (`None` or zero-resolution) metric is reported honestly as
/// [`TargetCheckStatus::Unverified`].
#[must_use]
pub fn evaluate_performance_targets(
    targets: &MvpPerformanceTargets,
    observed: &ObservedPerformance,
) -> Vec<TargetEvaluation> {
    let resolution_eval = if observed.width == 0 || observed.height == 0 {
        TargetEvaluation {
            metric: "Resolution".to_string(),
            target: format!(">= {}x{}", targets.target_width, targets.target_height),
            observed: "unmeasured".to_string(),
            status: TargetCheckStatus::Unverified,
            notes: "resolution was not measured in this run".to_string(),
        }
    } else {
        let passed =
            observed.width >= targets.target_width && observed.height >= targets.target_height;
        TargetEvaluation {
            metric: "Resolution".to_string(),
            target: format!(">= {}x{}", targets.target_width, targets.target_height),
            observed: format!("{}x{}", observed.width, observed.height),
            status: if passed {
                TargetCheckStatus::Pass
            } else {
                TargetCheckStatus::Fail
            },
            notes: if passed {
                "meets or exceeds MVP 1440p target".to_string()
            } else {
                "below MVP 2560x1440 target resolution".to_string()
            },
        }
    };

    vec![
        resolution_eval,
        eval_at_least(
            "Frame rate during motion",
            targets.target_fps,
            observed.fps,
            "FPS",
        ),
        eval_strictly_below(
            "Click-to-display latency (P50)",
            targets.max_click_p50_ms,
            observed.click_p50_ms,
            "ms",
        ),
        eval_strictly_below(
            "Click-to-display latency (P95)",
            targets.max_click_p95_ms,
            observed.click_p95_ms,
            "ms",
        ),
        eval_strictly_below(
            "Click-to-display latency (P99)",
            targets.max_click_p99_ms,
            observed.click_p99_ms,
            "ms",
        ),
        eval_strictly_below(
            "Time to usable desktop",
            targets.max_time_to_usable_ms,
            observed.time_to_usable_ms,
            "ms",
        ),
        eval_strictly_below(
            "Dropped frames",
            targets.max_dropped_frame_pct,
            observed.dropped_frame_pct,
            "%",
        ),
    ]
}

/// Evaluates observed resource metrics against [`MvpResourceTargets`].
///
/// Any unmeasured (`None`) metric is reported honestly as [`TargetCheckStatus::Unverified`].
#[must_use]
pub fn evaluate_resource_targets(
    targets: &MvpResourceTargets,
    observed: &ObservedResources,
) -> Vec<TargetEvaluation> {
    vec![
        eval_strictly_below(
            "Background idle RAM",
            targets.max_idle_ram_mb,
            observed.idle_ram_mb,
            "MB",
        ),
        eval_strictly_below(
            "Background idle CPU",
            targets.max_idle_cpu_pct,
            observed.idle_cpu_pct,
            "%",
        ),
        eval_strictly_below(
            "Main window idle RAM",
            targets.max_main_window_ram_mb,
            observed.main_window_ram_mb,
            "MB",
        ),
        eval_strictly_below(
            "1440p session RAM",
            targets.max_session_1440p_ram_mb,
            observed.session_1440p_ram_mb,
            "MB",
        ),
        eval_strictly_below(
            "1440p 60 FPS hardware session CPU",
            targets.max_session_1440p_cpu_pct,
            observed.session_1440p_cpu_pct,
            "%",
        ),
        eval_strictly_below(
            "Installed size",
            targets.max_installed_size_mb,
            observed.installed_size_mb,
            "MB",
        ),
        eval_strictly_below(
            "App window open time",
            targets.max_window_open_ms,
            observed.window_open_ms,
            "ms",
        ),
    ]
}

/// Parses a Linux `/proc/<pid>/status` document and returns `VmRSS` in MiB.
#[must_use]
pub fn parse_proc_status_rss_mb(status_text: &str) -> Option<f64> {
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib_token = rest.split_whitespace().next()?;
            let kib: u64 = kib_token.parse().ok()?;
            return Some(kib as f64 / 1024.0);
        }
    }
    None
}

/// Parses `ps -o rss= -p <pid>` output (KiB) and converts it to MiB.
#[must_use]
pub fn parse_ps_rss_kib_to_mb(ps_output: &str) -> Option<f64> {
    let kib_token = ps_output.split_whitespace().next()?;
    let kib: u64 = kib_token.parse().ok()?;
    Some(kib as f64 / 1024.0)
}

/// Measures the current process resident set size (RSS) in MiB on Linux and macOS.
///
/// Returns `None` if the platform is unsupported or the OS probe fails.
#[must_use]
pub fn measure_current_process_rss_mb() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        parse_proc_status_rss_mb(&status)
    }
    #[cfg(target_os = "macos")]
    {
        use std::process::Command;

        let pid = std::process::id().to_string();
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        parse_ps_rss_kib_to_mb(&text)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Measures the size of a regular file on disk in MiB (`bytes / (1024 * 1024)`).
pub fn measure_file_size_mb(path: &Path) -> Result<f64, MvpError> {
    let metadata = fs::metadata(path).map_err(|err| {
        MvpError::Storage(format!(
            "failed to inspect file '{}': {err}",
            path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(MvpError::InvalidInput(format!(
            "path '{}' is not a regular file",
            path.display()
        )));
    }
    Ok(metadata.len() as f64 / (1024.0 * 1024.0))
}

fn eval_at_least(
    metric: &str,
    min_target: f64,
    observed: Option<f64>,
    unit: &str,
) -> TargetEvaluation {
    let target = format!(">= {min_target:.2} {unit}");
    let Some(value) = observed else {
        return TargetEvaluation {
            metric: metric.to_string(),
            target,
            observed: "unmeasured".to_string(),
            status: TargetCheckStatus::Unverified,
            notes: "metric was not measured in this run".to_string(),
        };
    };
    if !value.is_finite() || value < 0.0 {
        return TargetEvaluation {
            metric: metric.to_string(),
            target,
            observed: format!("{value} {unit}"),
            status: TargetCheckStatus::Fail,
            notes: "invalid non-finite or negative measurement".to_string(),
        };
    }
    let passed = value >= min_target;
    TargetEvaluation {
        metric: metric.to_string(),
        target,
        observed: format!("{value:.2} {unit}"),
        status: if passed {
            TargetCheckStatus::Pass
        } else {
            TargetCheckStatus::Fail
        },
        notes: if passed {
            "meets target threshold".to_string()
        } else {
            format!("observed {value:.2} {unit} is below target >= {min_target:.2} {unit}")
        },
    }
}

fn eval_strictly_below(
    metric: &str,
    max_target: f64,
    observed: Option<f64>,
    unit: &str,
) -> TargetEvaluation {
    let target = format!("< {max_target:.2} {unit}");
    let Some(value) = observed else {
        return TargetEvaluation {
            metric: metric.to_string(),
            target,
            observed: "unmeasured".to_string(),
            status: TargetCheckStatus::Unverified,
            notes: "metric was not measured in this run".to_string(),
        };
    };
    if !value.is_finite() || value < 0.0 {
        return TargetEvaluation {
            metric: metric.to_string(),
            target,
            observed: format!("{value} {unit}"),
            status: TargetCheckStatus::Fail,
            notes: "invalid non-finite or negative measurement".to_string(),
        };
    }
    let passed = value < max_target;
    TargetEvaluation {
        metric: metric.to_string(),
        target,
        observed: format!("{value:.2} {unit}"),
        status: if passed {
            TargetCheckStatus::Pass
        } else {
            TargetCheckStatus::Fail
        },
        notes: if passed {
            "meets target threshold".to_string()
        } else {
            format!("observed {value:.2} {unit} is not below target < {max_target:.2} {unit}")
        },
    }
}
