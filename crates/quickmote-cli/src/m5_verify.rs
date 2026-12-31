//! Milestone M5 macOS host verification runner (`quickmote-cli verify-macos`).
//!
//! Runs read-only TCC/FileVault/Wake-on-Network/ScreenCaptureKit probes, live
//! `ScreenCaptureKit -> VideoToolbox` capture+encode latency benchmarks, macOS QUIC loopback
//! click-to-display verification, deterministic Linux-to-macOS input translation checks, and
//! emits an honest 5-state [`M5ExperimentMatrix`] separating confirmed observations, confirmed
//! platform limitations, and `UNVERIFIED` items.

use std::fmt::Write as _;
use std::process::Command;
use std::time::{Duration, Instant};

use quickmote_capture::{
    evaluate_macos_m5_matrix, resolve_macos_capture_binary, CaptureError, CapturePixelFormat,
    FrameSource, M5ExperimentMatrix, MacOsCaptureConfig, MacOsHostAuditSnapshot,
    MacOsScreenCaptureSource,
};
use quickmote_input::{
    evdev, evdev_to_mac_keycode, mac, mac_keycode_to_evdev, CgDisplayBounds, LinuxKeyInput,
    LinuxKeyMappingMode, LinuxToMacInputTranslator, MacOsEventPlanner, MacOsMouseEventKind,
    MacOsPlannedEvent,
};
use quickmote_media::{EncoderConfig, FrameTimestamps, PixelFormat, RawFrame, VideoDimensions};
use quickmote_probe::model::Platform;
use quickmote_probe::sanitize::{json_quote, parse_json, sanitize_text, JsonValue};
use quickmote_protocol::{ButtonState, InputEventPayload, KeyState, ModifierFlags, MouseButton};

use crate::cli::{
    ClickLatencyBenchConfig, DecoderChoice, EncoderChoice, OutputFormat, VerifyMacOsConfig,
};
use crate::error::M2Error;
use crate::runner::{
    build_encoder, current_platform_id, host_keyframe_interval, preferred_wayland_capture_format,
    run_click_latency_bench, BuiltEncoder, SCHEMA_VERSION,
};

/// Live `ScreenCaptureKit -> VideoToolbox` capture and hardware encode metrics on macOS.
#[derive(Debug, Clone, PartialEq)]
pub struct MacOsLiveBenchMetrics {
    /// Active stream width in pixels.
    pub width: u32,
    /// Active stream height in pixels.
    pub height: u32,
    /// Target capture frame rate in frames per second.
    pub fps: u32,
    /// Active video codec identifier (e.g. `"h264"` or `"hevc"`).
    pub codec: String,
    /// Active host encoder backend identifier (e.g. `"videotoolbox"`).
    pub encoder_backend: String,
    /// Whether the encoder backend uses hardware acceleration.
    pub hardware_accelerated: bool,
    /// Total frames captured from `ScreenCaptureKit`.
    pub frames_captured: u64,
    /// Total encoded packets emitted by the encoder.
    pub frames_encoded: u64,
    /// Number of captured frames containing non-zero pixel bytes.
    pub non_zero_frames: u64,
    /// Median per-frame capture latency in milliseconds.
    pub capture_p50_ms: f64,
    /// 95th-percentile per-frame capture latency in milliseconds.
    pub capture_p95_ms: f64,
    /// Median per-frame encode latency in milliseconds.
    pub encode_p50_ms: f64,
    /// 95th-percentile per-frame encode latency in milliseconds.
    pub encode_p95_ms: f64,
    /// Achieved end-to-end capture+encode throughput in frames per second.
    pub achieved_fps: f64,
    /// Average encoded bitrate in kilobits per second.
    pub avg_bitrate_kbps: f64,
}

/// Summary of the M5 QUIC loopback click-to-display verification run on the macOS host path.
#[derive(Debug, Clone, PartialEq)]
pub struct M5QuicLoopbackSummary {
    /// Negotiated codec identifier (e.g. `"h264"` or `"hevc"`).
    pub codec: String,
    /// Active host encoder backend identifier.
    pub encoder_backend: String,
    /// Active client decoder backend identifier.
    pub decoder_backend: String,
    /// Median click-to-display latency in milliseconds.
    pub p50_ms: f64,
    /// 95th-percentile click-to-display latency in milliseconds.
    pub p95_ms: f64,
    /// 99th-percentile click-to-display latency in milliseconds.
    pub p99_ms: f64,
    /// Number of completed click probes.
    pub clicks_completed: u64,
    /// Number of timed-out click probes.
    pub timeouts: u64,
    /// Whether MVP click-to-display thresholds (`P50 < 30 ms`, `P95 < 50 ms`, `P99 < 80 ms`) passed.
    pub mvp_targets_passed: bool,
    /// Whether all M3/M5 QUIC input functional checks passed.
    pub all_functional_checks_passed: bool,
}

/// Deterministic verification checks for the Linux-to-macOS input translation and `CGEvent` planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M5InputTranslationChecks {
    /// Bijective round-trip between `mac_keycode_to_evdev` and `evdev_to_mac_keycode`.
    pub evdev_mac_roundtrip_verified: bool,
    /// Linux `Ctrl+C` translates to macOS `Cmd+C` (`SUPER` modifier) under `AutoTranslate`.
    pub linux_ctrl_to_mac_cmd_verified: bool,
    /// Linux terminal `Ctrl+D` stays verbatim `Ctrl+D` under `AutoTranslate`.
    pub terminal_ctrl_preserved_verified: bool,
    /// Polish pangram `"zażółć gęślą jaźń"` converts cleanly into `<= 20`-unit UTF-16 `CGEvent` chunks.
    pub polish_diacritics_utf16_verified: bool,
    /// Pointer drag state transition and `release_all` cleanup plan cleanly without real cursor motion.
    pub drag_and_release_all_verified: bool,
}

impl M5InputTranslationChecks {
    /// Returns `true` when every deterministic Linux-to-macOS input translation check passed.
    #[must_use]
    pub const fn all_passed(&self) -> bool {
        self.evdev_mac_roundtrip_verified
            && self.linux_ctrl_to_mac_cmd_verified
            && self.terminal_ctrl_preserved_verified
            && self.polish_diacritics_utf16_verified
            && self.drag_and_release_all_verified
    }
}

/// Complete Milestone M5 macOS host verification and feasibility report.
#[derive(Debug, Clone, PartialEq)]
pub struct M5VerifyReport {
    /// JSON report schema version (`1`).
    pub schema_version: u32,
    /// Execution mode identifier (`"verify-macos"`).
    pub mode: String,
    /// Current host platform and CPU architecture string.
    pub platform: String,
    /// Whether Screen Recording TCC preflight reported granted.
    pub screen_recording_granted: bool,
    /// Whether Accessibility TCC preflight reported trusted.
    pub accessibility_trusted: bool,
    /// Observed screen lock state when available.
    pub screen_locked: Option<bool>,
    /// Observed FileVault full-disk encryption state when available.
    pub filevault_enabled: Option<bool>,
    /// Observed Wake-on-Network (`womp`) state when available.
    pub wake_on_network: Option<bool>,
    /// Number of active displays observed via `ScreenCaptureKit`.
    pub display_count: usize,
    /// Primary display width in pixels (`0` if unavailable).
    pub primary_display_width: u32,
    /// Primary display height in pixels (`0` if unavailable).
    pub primary_display_height: u32,
    /// Whether consecutive `ScreenCaptureKit` teardown + reconnect succeeded without an OS picker.
    pub reconnect_without_picker_ok: bool,
    /// Live `ScreenCaptureKit -> VideoToolbox` capture+encode metrics (when executed on macOS).
    pub live_capture_encode: Option<MacOsLiveBenchMetrics>,
    /// Live macOS QUIC loopback click-to-display metrics (when executed on macOS).
    pub quic_loopback: Option<M5QuicLoopbackSummary>,
    /// Deterministic Linux-to-macOS keymap, Polish diacritic, and `CGEvent` planner checks.
    pub linux_to_mac_input_checks: M5InputTranslationChecks,
    /// Honest five-state macOS host feasibility and verification matrix.
    pub matrix: M5ExperimentMatrix,
    /// Confirmed macOS host platform limitations documented by this audit.
    pub confirmed_limitations: Vec<String>,
    /// Items that remain `UNVERIFIED` in this local environment.
    pub unverified_items: Vec<String>,
    /// Non-fatal warnings recorded during probing or benchmarking.
    pub warnings: Vec<String>,
}

/// Parses sanitized JSON emitted by `QuickmoteMacCapture --probe-json` into a
/// [`MacOsHostAuditSnapshot`].
///
/// # Errors
///
/// Returns [`M2Error::Capture`] if `raw` is not valid JSON or lacks required boolean fields.
pub fn parse_mac_capture_probe_json(
    raw: &str,
    platform: &str,
) -> Result<MacOsHostAuditSnapshot, M2Error> {
    let root = parse_json(raw).map_err(|err| {
        M2Error::Capture(CaptureError::Io(format!(
            "failed to parse QuickmoteMacCapture --probe-json output: {err}"
        )))
    })?;

    let screen_recording_granted = required_bool(&root, "screen_recording_granted")?;
    let accessibility_trusted = required_bool(&root, "accessibility_trusted")?;
    let screen_locked = optional_bool(&root, "screen_locked");
    let filevault_enabled = optional_bool(&root, "filevault_enabled");
    let wake_on_network = optional_bool(&root, "wake_on_network");
    let live_capture_ok = optional_bool(&root, "live_capture_ok").unwrap_or(false);
    let reconnect_without_picker_ok =
        optional_bool(&root, "reconnect_without_picker_ok").unwrap_or(false);
    let frames_captured = optional_u64(&root, "frames_captured").unwrap_or(0);
    let non_zero_frames = optional_u64(&root, "non_zero_frames").unwrap_or(0);
    let capture_p50_ms = optional_f64(&root, "capture_p50_ms");
    let capture_error = root
        .get("error")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_text);

    let (display_count, primary_width, primary_height) = match root.get("displays") {
        Some(JsonValue::Array(items)) => {
            let count = items.len();
            let (pw, ph) = items
                .first()
                .map(|first| {
                    let w = optional_u64(first, "width").unwrap_or(0) as u32;
                    let h = optional_u64(first, "height").unwrap_or(0) as u32;
                    (w, h)
                })
                .unwrap_or((0, 0));
            (count, pw, ph)
        }
        _ => (0, 0, 0),
    };

    Ok(MacOsHostAuditSnapshot {
        platform: sanitize_text(platform),
        screen_recording_granted,
        accessibility_trusted,
        screen_locked,
        filevault_enabled,
        wake_on_network,
        display_count,
        primary_width,
        primary_height,
        live_capture_ok,
        frames_captured,
        non_zero_frames,
        capture_p50_ms,
        reconnect_without_picker_ok,
        capture_error,
    })
}

/// Runs deterministic offline verification of the Linux-to-macOS keymap, shortcut remapper,
/// Polish diacritic UTF-16 encoding, and `MacOsEventPlanner` drag/`release_all` semantics without
/// touching the host desktop cursor or keyboard.
#[must_use]
pub fn run_m5_input_translation_checks() -> M5InputTranslationChecks {
    // 1. Bijective evdev <-> macOS kVK round-trip across all mapped keys.
    let mut roundtrip_ok = true;
    for mac_code in 0u16..=255 {
        if let Some(ev) = mac_keycode_to_evdev(mac_code) {
            if evdev_to_mac_keycode(ev) != Some(mac_code) {
                roundtrip_ok = false;
                break;
            }
        }
    }
    roundtrip_ok = roundtrip_ok
        && evdev_to_mac_keycode(evdev::KEY_C) == Some(mac::VK_ANSI_C)
        && evdev_to_mac_keycode(evdev::KEY_ENTER) == Some(mac::VK_RETURN);

    // 2. Linux Ctrl+C -> macOS Cmd+C (SUPER flag) under AutoTranslate.
    let mut translator = LinuxToMacInputTranslator::new(LinuxKeyMappingMode::AutoTranslate);
    let ctrl_c_events = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_C,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
        characters: Some("c".to_string()),
    });
    let linux_ctrl_to_mac_cmd_verified = ctrl_c_events.iter().any(|ev| {
        matches!(
            ev,
            InputEventPayload::KeyEvent {
                evdev_code: evdev::KEY_C,
                state: KeyState::Pressed,
                modifiers,
            } if modifiers.contains(ModifierFlags::SUPER) && !modifiers.contains(ModifierFlags::CTRL)
        )
    });
    translator.reset();

    // 3. Terminal Ctrl+D preserved verbatim with CTRL modifier.
    let ctrl_d_events = translator.translate_key(&LinuxKeyInput {
        evdev_code: evdev::KEY_D,
        state: KeyState::Pressed,
        modifiers: ModifierFlags::CTRL,
        characters: None,
    });
    let terminal_ctrl_preserved_verified = ctrl_d_events
        == [InputEventPayload::KeyEvent {
            evdev_code: evdev::KEY_D,
            state: KeyState::Pressed,
            modifiers: ModifierFlags::CTRL,
        }];
    translator.reset();

    // 4. Polish diacritics ("zażółć gęślą jaźń") -> UTF-16 CGEvent chunks <= 20 units.
    let pangram = "zażółć gęślą jaźń";
    let bounds = CgDisplayBounds::new(0.0, 0.0, 2560.0, 1440.0).expect("valid bounds");
    let mut planner = MacOsEventPlanner::new(bounds).expect("valid planner bounds");
    let polish_diacritics_utf16_verified = match planner.plan_unicode_text(pangram) {
        Ok(events) if !events.is_empty() => {
            let mut decoded_units = Vec::new();
            let mut all_valid = true;
            for ev in events {
                if let MacOsPlannedEvent::UnicodeText { utf16_units } = ev {
                    if utf16_units.is_empty() || utf16_units.len() > 20 {
                        all_valid = false;
                    }
                    decoded_units.extend_from_slice(&utf16_units);
                } else {
                    all_valid = false;
                }
            }
            all_valid && String::from_utf16(&decoded_units).ok().as_deref() == Some(pangram)
        }
        _ => false,
    };

    // 5. Left button press -> drag move -> release_all releases button & key cleanly.
    let down =
        planner.plan_mouse_button(MouseButton::Left, ButtonState::Pressed, 10_000, 20_000, 100);
    let drag = planner.plan_move_pointer(30_000, 40_000);
    let key_down = planner.plan_key_event(evdev::KEY_A, KeyState::Pressed, ModifierFlags::SUPER);
    let released = planner.plan_release_all();
    let drag_and_release_all_verified = matches!(
        down,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDown,
            ..
        }
    ) && matches!(
        drag,
        MacOsPlannedEvent::Mouse {
            kind: MacOsMouseEventKind::LeftDragged,
            ..
        }
    ) && key_down.is_ok()
        && released.iter().any(|ev| {
            matches!(
                ev,
                MacOsPlannedEvent::Mouse {
                    kind: MacOsMouseEventKind::LeftUp,
                    ..
                }
            )
        })
        && released.iter().any(|ev| {
            matches!(
                ev,
                MacOsPlannedEvent::Key {
                    mac_keycode: mac::VK_ANSI_A,
                    key_down: false,
                    ..
                }
            )
        });

    M5InputTranslationChecks {
        evdev_mac_roundtrip_verified: roundtrip_ok,
        linux_ctrl_to_mac_cmd_verified,
        terminal_ctrl_preserved_verified,
        polish_diacritics_utf16_verified,
        drag_and_release_all_verified,
    }
}

/// Executes the Milestone M5 macOS host verification suite (`quickmote-cli verify-macos`).
///
/// On non-macOS hosts, honestly marks all five macOS host scenarios as `UNVERIFIED` while still
/// executing the cross-platform Linux-to-macOS input translation checks.
///
/// # Errors
///
/// Returns [`M2Error`] only if configuration is invalid or an unexpected fatal runtime error
/// occurs while running the QUIC loopback benchmark.
pub async fn run_verify_macos(config: &VerifyMacOsConfig) -> Result<M5VerifyReport, M2Error> {
    let platform_id = current_platform_id();
    let input_checks = run_m5_input_translation_checks();
    let mut warnings = Vec::new();
    let mut confirmed_limitations = Vec::new();
    let mut unverified_items = Vec::new();

    if Platform::current() != Platform::MacOs {
        let reason = format!(
            "Running on non-macOS host `{platform_id}`; live ScreenCaptureKit, VideoToolbox, CoreGraphics CGEvent, and macOS TCC/FileVault verification require a macOS host."
        );
        let matrix = M5ExperimentMatrix::unverified_for_non_macos(&platform_id, &reason);
        unverified_items.push(reason);
        unverified_items.push(
            "Live cross-host Ubuntu -> macOS streaming and remote control over Tailscale require both endpoints."
                .to_string(),
        );
        return Ok(M5VerifyReport {
            schema_version: SCHEMA_VERSION,
            mode: "verify-macos".to_string(),
            platform: platform_id,
            screen_recording_granted: false,
            accessibility_trusted: false,
            screen_locked: None,
            filevault_enabled: None,
            wake_on_network: None,
            display_count: 0,
            primary_display_width: 0,
            primary_display_height: 0,
            reconnect_without_picker_ok: false,
            live_capture_encode: None,
            quic_loopback: None,
            linux_to_mac_input_checks: input_checks,
            matrix,
            confirmed_limitations,
            unverified_items,
            warnings,
        });
    }

    // 1. Run QuickmoteMacCapture --probe-json off the async executor for live read-only host audit.
    let capture_bin = resolve_macos_capture_binary(config.capture_bin.as_deref())?;
    let probe_bin = capture_bin.clone();
    let probe_output = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&probe_bin);
        cmd.args(["--probe-json", "--probe-frames", "3"]);
        crate::m6_mvp::run_command_with_timeout(&mut cmd, Duration::from_secs(15))
    })
    .await
    .map_err(|err| {
        M2Error::Capture(CaptureError::Io(format!(
            "QuickmoteMacCapture --probe-json task panicked: {err}"
        )))
    })?
    .map_err(|err| {
        M2Error::Capture(CaptureError::Io(format!(
            "failed to run QuickmoteMacCapture --probe-json: {err}"
        )))
    })?;

    let probe_stdout = String::from_utf8_lossy(&probe_output.stdout);
    let mut snapshot = if probe_output.status.success() && !probe_stdout.trim().is_empty() {
        parse_mac_capture_probe_json(&probe_stdout, &platform_id)?
    } else {
        let stderr = sanitize_text(String::from_utf8_lossy(&probe_output.stderr).trim());
        warnings.push(format!(
            "QuickmoteMacCapture --probe-json failed (status={:?}): {stderr}",
            probe_output.status.code()
        ));
        MacOsHostAuditSnapshot {
            platform: platform_id.clone(),
            screen_recording_granted: false,
            accessibility_trusted: quickmote_input::MacOsCgEventInjector::is_accessibility_trusted(
            ),
            screen_locked: None,
            filevault_enabled: None,
            wake_on_network: None,
            display_count: 0,
            primary_width: 0,
            primary_height: 0,
            live_capture_ok: false,
            frames_captured: 0,
            non_zero_frames: 0,
            capture_p50_ms: None,
            reconnect_without_picker_ok: false,
            capture_error: Some(if stderr.is_empty() {
                "QuickmoteMacCapture --probe-json exited with non-zero status".to_string()
            } else {
                stderr
            }),
        }
    };

    // 2. Run live ScreenCaptureKit -> in-process VideoToolbox capture+encode benchmark.
    let live_capture_encode = if snapshot.screen_recording_granted && snapshot.display_count > 0 {
        let bench_cfg = config.clone();
        let bin_path = capture_bin.clone();
        match tokio::task::spawn_blocking(move || {
            run_live_macos_capture_encode(&bench_cfg, &bin_path)
        })
        .await
        .map_err(|err| {
            M2Error::Capture(CaptureError::Io(format!(
                "macOS capture+encode task panicked: {err}"
            )))
        })? {
            Ok(metrics) => {
                snapshot.live_capture_ok =
                    metrics.frames_captured > 0 && metrics.non_zero_frames > 0;
                snapshot.frames_captured = metrics.frames_captured;
                snapshot.non_zero_frames = metrics.non_zero_frames;
                snapshot.capture_p50_ms = Some(metrics.capture_p50_ms);
                Some(metrics)
            }
            Err(err) => {
                let clean = sanitize_text(&err.to_string());
                warnings.push(format!(
                    "Live macOS ScreenCaptureKit+VideoToolbox benchmark failed: {clean}"
                ));
                snapshot.live_capture_ok = false;
                snapshot.capture_error = Some(clean);
                None
            }
        }
    } else {
        warnings.push(
            "Skipping live ScreenCaptureKit+VideoToolbox capture benchmark (Screen Recording permission or active display unavailable)."
                .to_string(),
        );
        None
    };

    // 3. Run live QUIC loopback click-to-display benchmark with VideoToolbox on the macOS host path.
    let click_cfg = ClickLatencyBenchConfig {
        width: config.width,
        height: config.height,
        fps: config.fps,
        clicks: config.clicks,
        encoder: EncoderChoice::VideoToolbox,
        decoder: DecoderChoice::VideoToolbox,
        bitrate_kbps: config.bitrate_kbps,
        timeout_ms: 1000,
        color_threshold: 80.0,
        pace_realtime: config.pace_realtime,
        connect: None,
        fingerprint: None,
        allow_loopback: true,
        output_format: OutputFormat::Json,
    };
    let click_report = run_click_latency_bench(&click_cfg).await?;
    let quic_loopback = Some(M5QuicLoopbackSummary {
        codec: click_report.codec,
        encoder_backend: click_report.encoder_backend,
        decoder_backend: click_report.decoder_backend,
        p50_ms: click_report.click_latency.latency_ms.p50,
        p95_ms: click_report.click_latency.latency_ms.p95,
        p99_ms: click_report.click_latency.latency_ms.p99,
        clicks_completed: click_report.click_latency.clicks_detected,
        timeouts: click_report.click_latency.clicks_timed_out,
        mvp_targets_passed: click_report.click_latency.mvp_targets.meets_all(),
        all_functional_checks_passed: click_report
            .functional_checks
            .as_ref()
            .is_some_and(|c| c.all_passed()),
    });

    // 4. Evaluate 5-state M5 matrix & assemble honest platform limitations / unverified items.
    let matrix = evaluate_macos_m5_matrix(&snapshot);
    if snapshot.filevault_enabled == Some(true) {
        confirmed_limitations.push(
            "FileVault is enabled: unattended cold-reboot access prior to local pre-boot disk unlock is blocked by macOS security architecture."
                .to_string(),
        );
    }
    confirmed_limitations.push(
        "ScreenCaptureKit and Accessibility (CGEvent) require an active signed-in Aqua GUI session and per-bundle TCC grants (with periodic macOS Screen Recording re-consent prompts)."
            .to_string(),
    );
    confirmed_limitations.push(
        "macOS WindowServer restricts ScreenCaptureKit frames and synthetic CGEvent unlock input while the screen is locked."
            .to_string(),
    );

    if snapshot.display_count > 0 {
        unverified_items.push(
            "Headless operation without a physical monitor (headless-no-monitor): active display is attached; test separately with display disconnected or virtual display/HDMI dummy plug."
                .to_string(),
        );
    }
    if snapshot.screen_locked != Some(true) {
        unverified_items.push(
            "Locked screen capture and remote unlock (locked-screen): not triggered destructively on the active host session."
                .to_string(),
        );
    }
    unverified_items.push(
        "Live cross-host Ubuntu GTK4 client -> macOS host streaming and CGEvent control over Tailscale require an online Ubuntu client peer."
            .to_string(),
    );

    Ok(M5VerifyReport {
        schema_version: SCHEMA_VERSION,
        mode: "verify-macos".to_string(),
        platform: platform_id,
        screen_recording_granted: snapshot.screen_recording_granted,
        accessibility_trusted: snapshot.accessibility_trusted,
        screen_locked: snapshot.screen_locked,
        filevault_enabled: snapshot.filevault_enabled,
        wake_on_network: snapshot.wake_on_network,
        display_count: snapshot.display_count,
        primary_display_width: snapshot.primary_width,
        primary_display_height: snapshot.primary_height,
        reconnect_without_picker_ok: snapshot.reconnect_without_picker_ok,
        live_capture_encode,
        quic_loopback,
        linux_to_mac_input_checks: input_checks,
        matrix,
        confirmed_limitations,
        unverified_items,
        warnings,
    })
}

fn run_live_macos_capture_encode(
    config: &VerifyMacOsConfig,
    capture_bin: &std::path::Path,
) -> Result<MacOsLiveBenchMetrics, M2Error> {
    let pixel_format = preferred_wayland_capture_format(config.width, config.height);
    let capture_cfg = MacOsCaptureConfig {
        width: config.width,
        height: config.height,
        scale_percent: 100,
        fps: config.fps,
        pixel_format,
        display_id: None,
        window_id: None,
        max_frames: Some(config.frames),
        capture_bin: Some(capture_bin.to_path_buf()),
        start_timeout_secs: 10,
        show_cursor: true,
        fit_height_ultrawide: false,
    };

    let mut source = MacOsScreenCaptureSource::connect(capture_cfg)?;
    let info = source.source_info().clone();
    let dimensions = VideoDimensions::new(info.width, info.height)?;
    let media_fmt = match info.pixel_format {
        CapturePixelFormat::Bgra8 => PixelFormat::Bgra8,
        CapturePixelFormat::Rgb24 => PixelFormat::Rgb24,
        CapturePixelFormat::Nv12 => PixelFormat::Nv12,
    };
    let enc_cfg = EncoderConfig {
        dimensions,
        fps: info.fps.max(1),
        bitrate_kbps: config.bitrate_kbps,
        keyframe_interval: host_keyframe_interval(info.fps.max(1)),
        input_format: media_fmt,
        vaapi_device: None,
    };
    let BuiltEncoder {
        mut encoder,
        negotiated,
        ..
    } = build_encoder(EncoderChoice::VideoToolbox, enc_cfg)?;

    let mut capture_samples_ms = Vec::with_capacity(config.frames as usize);
    let mut encode_samples_ms = Vec::with_capacity(config.frames as usize);
    let mut frames_captured = 0u64;
    let mut frames_encoded = 0u64;
    let mut non_zero_frames = 0u64;
    let mut total_encoded_bytes = 0u64;
    let started = Instant::now();

    while frames_captured < config.frames {
        match source.next_frame() {
            Ok(captured) => {
                frames_captured = frames_captured.saturating_add(1);
                if captured.data.iter().any(|&b| b != 0) {
                    non_zero_frames = non_zero_frames.saturating_add(1);
                }
                capture_samples_ms.push(captured.capture_duration_us() as f64 / 1000.0);

                let raw = RawFrame {
                    sequence: captured.sequence,
                    dimensions,
                    pixel_format: media_fmt,
                    timestamps: FrameTimestamps {
                        capture_start_us: captured.capture_start_us,
                        capture_done_us: captured.capture_done_us,
                    },
                    data: captured.data,
                };
                let enc_t0 = Instant::now();
                let packets = encoder.encode(&raw)?;
                let enc_ms = enc_t0.elapsed().as_secs_f64() * 1000.0;
                encode_samples_ms.push(enc_ms);
                for pkt in packets {
                    frames_encoded = frames_encoded.saturating_add(1);
                    total_encoded_bytes =
                        total_encoded_bytes.saturating_add(pkt.payload.len() as u64);
                }
            }
            Err(quickmote_capture::CaptureError::EndOfStream) => break,
            Err(err) => {
                source.stop();
                return Err(M2Error::Capture(err));
            }
        }
    }
    source.stop();
    if let Ok(trailing) = encoder.finish() {
        for pkt in trailing {
            frames_encoded = frames_encoded.saturating_add(1);
            total_encoded_bytes = total_encoded_bytes.saturating_add(pkt.payload.len() as u64);
        }
    }

    let elapsed_secs = started.elapsed().as_secs_f64().max(0.001);
    let achieved_fps = frames_encoded as f64 / elapsed_secs;
    let avg_bitrate_kbps = (total_encoded_bytes as f64 * 8.0) / (elapsed_secs * 1000.0);

    Ok(MacOsLiveBenchMetrics {
        width: info.width,
        height: info.height,
        fps: info.fps.max(1),
        codec: encoder.codec().as_str().to_string(),
        encoder_backend: negotiated.backend.as_str().to_string(),
        hardware_accelerated: negotiated.backend.is_hardware(),
        frames_captured,
        frames_encoded,
        non_zero_frames,
        capture_p50_ms: percentile_ms(&mut capture_samples_ms, 0.50),
        capture_p95_ms: percentile_ms(&mut capture_samples_ms, 0.95),
        encode_p50_ms: percentile_ms(&mut encode_samples_ms, 0.50),
        encode_p95_ms: percentile_ms(&mut encode_samples_ms, 0.95),
        achieved_fps,
        avg_bitrate_kbps,
    })
}

fn percentile_ms(samples: &mut [f64], p: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let idx = ((samples.len() - 1) as f64 * p).round() as usize;
    samples[idx.min(samples.len() - 1)]
}

fn required_bool(root: &JsonValue, key: &str) -> Result<bool, M2Error> {
    match root.get(key) {
        Some(JsonValue::Bool(v)) => Ok(*v),
        _ => Err(M2Error::Capture(CaptureError::Io(format!(
            "missing or non-boolean field `{key}` in QuickmoteMacCapture probe JSON"
        )))),
    }
}

fn optional_bool(root: &JsonValue, key: &str) -> Option<bool> {
    match root.get(key) {
        Some(JsonValue::Bool(v)) => Some(*v),
        _ => None,
    }
}

fn optional_u64(root: &JsonValue, key: &str) -> Option<u64> {
    match root.get(key) {
        Some(JsonValue::Number(raw)) => raw.parse::<u64>().ok(),
        _ => None,
    }
}

fn optional_f64(root: &JsonValue, key: &str) -> Option<f64> {
    match root.get(key) {
        Some(JsonValue::Number(raw)) => raw.parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

fn fmt_f64(value: f64) -> String {
    if value.is_finite() {
        format!("{value:.3}")
    } else {
        "0.000".to_string()
    }
}

fn opt_bool_json(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "null",
    }
}

/// Formats an [`M5VerifyReport`] as plain text or sanitized RFC 8259 JSON.
#[must_use]
pub fn format_m5_verify_report(report: &M5VerifyReport, format: OutputFormat) -> String {
    match format {
        OutputFormat::Text => render_m5_verify_text(report),
        OutputFormat::Json => render_m5_verify_json(report),
    }
}

/// Renders an [`M5VerifyReport`] as a concise human-readable English text report.
#[must_use]
pub fn render_m5_verify_text(report: &M5VerifyReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Quickmote M5 macOS Host Verification Report");
    let _ = writeln!(out, "===========================================");
    let _ = writeln!(
        out,
        "Platform                 : {}",
        sanitize_text(&report.platform)
    );
    let _ = writeln!(
        out,
        "Screen Recording Granted : {}",
        report.screen_recording_granted
    );
    let _ = writeln!(
        out,
        "Accessibility Trusted    : {}",
        report.accessibility_trusted
    );
    let _ = writeln!(out, "Screen Locked            : {:?}", report.screen_locked);
    let _ = writeln!(
        out,
        "FileVault Enabled        : {:?}",
        report.filevault_enabled
    );
    let _ = writeln!(
        out,
        "Wake on Network (womp)   : {:?}",
        report.wake_on_network
    );
    let _ = writeln!(
        out,
        "Active Displays          : {} ({}x{})",
        report.display_count, report.primary_display_width, report.primary_display_height
    );
    let _ = writeln!(
        out,
        "Reconnect Without Picker : {}",
        report.reconnect_without_picker_ok
    );
    let _ = writeln!(
        out,
        "Linux->Mac Input Checks  : {}",
        if report.linux_to_mac_input_checks.all_passed() {
            "PASS"
        } else {
            "FAIL"
        }
    );

    if let Some(live) = &report.live_capture_encode {
        let _ = writeln!(out, "\nLive ScreenCaptureKit -> VideoToolbox Benchmark");
        let _ = writeln!(
            out,
            "  Stream  : {}x{} @ {} FPS ({}, {}, hw={})",
            live.width,
            live.height,
            live.fps,
            live.codec,
            live.encoder_backend,
            live.hardware_accelerated
        );
        let _ = writeln!(
            out,
            "  Frames  : captured={}, encoded={}, non_zero={}",
            live.frames_captured, live.frames_encoded, live.non_zero_frames
        );
        let _ = writeln!(
            out,
            "  Capture : P50={:.3} ms, P95={:.3} ms",
            live.capture_p50_ms, live.capture_p95_ms
        );
        let _ = writeln!(
            out,
            "  Encode  : P50={:.3} ms, P95={:.3} ms, {:.1} FPS, {:.0} kbps",
            live.encode_p50_ms, live.encode_p95_ms, live.achieved_fps, live.avg_bitrate_kbps
        );
    }

    if let Some(loopback) = &report.quic_loopback {
        let _ = writeln!(out, "\nQUIC Loopback Click-to-Display Verification");
        let _ = writeln!(
            out,
            "  Pipeline : codec={}, encoder={}, decoder={}",
            loopback.codec, loopback.encoder_backend, loopback.decoder_backend
        );
        let _ = writeln!(
            out,
            "  Latency  : P50={:.3} ms, P95={:.3} ms, P99={:.3} ms (clicks={}, timeouts={}, mvp_pass={})",
            loopback.p50_ms,
            loopback.p95_ms,
            loopback.p99_ms,
            loopback.clicks_completed,
            loopback.timeouts,
            loopback.mvp_targets_passed
        );
    }

    let _ = writeln!(out, "\nFive-State macOS Host Matrix");
    for row in &report.matrix.scenarios {
        let _ = writeln!(
            out,
            "  - {} [{}] limitation={} | {} | {}",
            row.scenario.as_str(),
            row.status.as_str(),
            row.confirmed_limitation,
            sanitize_text(&row.evidence),
            sanitize_text(&row.reason)
        );
    }

    if !report.confirmed_limitations.is_empty() {
        let _ = writeln!(out, "\nConfirmed Platform Limitations");
        for item in &report.confirmed_limitations {
            let _ = writeln!(out, "  - {}", sanitize_text(item));
        }
    }
    if !report.unverified_items.is_empty() {
        let _ = writeln!(out, "\nUnverified Items");
        for item in &report.unverified_items {
            let _ = writeln!(out, "  - {}", sanitize_text(item));
        }
    }
    if !report.warnings.is_empty() {
        let _ = writeln!(out, "\nWarnings");
        for w in &report.warnings {
            let _ = writeln!(out, "  - {}", sanitize_text(w));
        }
    }
    out
}

/// Renders an [`M5VerifyReport`] as sanitized RFC 8259 JSON.
#[must_use]
pub fn render_m5_verify_json(report: &M5VerifyReport) -> String {
    let mut out = String::with_capacity(2048);
    out.push('{');
    let _ = write!(out, "\"schema_version\":{},", report.schema_version);
    let _ = write!(
        out,
        "\"mode\":{},",
        json_quote(&sanitize_text(&report.mode))
    );
    let _ = write!(
        out,
        "\"platform\":{},",
        json_quote(&sanitize_text(&report.platform))
    );
    let _ = write!(
        out,
        "\"screen_recording_granted\":{},",
        report.screen_recording_granted
    );
    let _ = write!(
        out,
        "\"accessibility_trusted\":{},",
        report.accessibility_trusted
    );
    let _ = write!(
        out,
        "\"screen_locked\":{},",
        opt_bool_json(report.screen_locked)
    );
    let _ = write!(
        out,
        "\"filevault_enabled\":{},",
        opt_bool_json(report.filevault_enabled)
    );
    let _ = write!(
        out,
        "\"wake_on_network\":{},",
        opt_bool_json(report.wake_on_network)
    );
    let _ = write!(out, "\"display_count\":{},", report.display_count);
    let _ = write!(
        out,
        "\"primary_display_width\":{},",
        report.primary_display_width
    );
    let _ = write!(
        out,
        "\"primary_display_height\":{},",
        report.primary_display_height
    );
    let _ = write!(
        out,
        "\"reconnect_without_picker_ok\":{},",
        report.reconnect_without_picker_ok
    );

    out.push_str("\"live_capture_encode\":");
    if let Some(live) = &report.live_capture_encode {
        out.push('{');
        let _ = write!(out, "\"width\":{},", live.width);
        let _ = write!(out, "\"height\":{},", live.height);
        let _ = write!(out, "\"fps\":{},", live.fps);
        let _ = write!(
            out,
            "\"codec\":{},",
            json_quote(&sanitize_text(&live.codec))
        );
        let _ = write!(
            out,
            "\"encoder_backend\":{},",
            json_quote(&sanitize_text(&live.encoder_backend))
        );
        let _ = write!(
            out,
            "\"hardware_accelerated\":{},",
            live.hardware_accelerated
        );
        let _ = write!(out, "\"frames_captured\":{},", live.frames_captured);
        let _ = write!(out, "\"frames_encoded\":{},", live.frames_encoded);
        let _ = write!(out, "\"non_zero_frames\":{},", live.non_zero_frames);
        let _ = write!(out, "\"capture_p50_ms\":{},", fmt_f64(live.capture_p50_ms));
        let _ = write!(out, "\"capture_p95_ms\":{},", fmt_f64(live.capture_p95_ms));
        let _ = write!(out, "\"encode_p50_ms\":{},", fmt_f64(live.encode_p50_ms));
        let _ = write!(out, "\"encode_p95_ms\":{},", fmt_f64(live.encode_p95_ms));
        let _ = write!(out, "\"achieved_fps\":{},", fmt_f64(live.achieved_fps));
        let _ = write!(
            out,
            "\"avg_bitrate_kbps\":{}",
            fmt_f64(live.avg_bitrate_kbps)
        );
        out.push('}');
    } else {
        out.push_str("null");
    }

    out.push_str(",\"quic_loopback\":");
    if let Some(lb) = &report.quic_loopback {
        out.push('{');
        let _ = write!(out, "\"codec\":{},", json_quote(&sanitize_text(&lb.codec)));
        let _ = write!(
            out,
            "\"encoder_backend\":{},",
            json_quote(&sanitize_text(&lb.encoder_backend))
        );
        let _ = write!(
            out,
            "\"decoder_backend\":{},",
            json_quote(&sanitize_text(&lb.decoder_backend))
        );
        let _ = write!(out, "\"p50_ms\":{},", fmt_f64(lb.p50_ms));
        let _ = write!(out, "\"p95_ms\":{},", fmt_f64(lb.p95_ms));
        let _ = write!(out, "\"p99_ms\":{},", fmt_f64(lb.p99_ms));
        let _ = write!(out, "\"clicks_completed\":{},", lb.clicks_completed);
        let _ = write!(out, "\"timeouts\":{},", lb.timeouts);
        let _ = write!(out, "\"mvp_targets_passed\":{},", lb.mvp_targets_passed);
        let _ = write!(
            out,
            "\"all_functional_checks_passed\":{}",
            lb.all_functional_checks_passed
        );
        out.push('}');
    } else {
        out.push_str("null");
    }

    let c = &report.linux_to_mac_input_checks;
    out.push_str(",\"linux_to_mac_input_checks\":{");
    let _ = write!(
        out,
        "\"evdev_mac_roundtrip_verified\":{},",
        c.evdev_mac_roundtrip_verified
    );
    let _ = write!(
        out,
        "\"linux_ctrl_to_mac_cmd_verified\":{},",
        c.linux_ctrl_to_mac_cmd_verified
    );
    let _ = write!(
        out,
        "\"terminal_ctrl_preserved_verified\":{},",
        c.terminal_ctrl_preserved_verified
    );
    let _ = write!(
        out,
        "\"polish_diacritics_utf16_verified\":{},",
        c.polish_diacritics_utf16_verified
    );
    let _ = write!(
        out,
        "\"drag_and_release_all_verified\":{},",
        c.drag_and_release_all_verified
    );
    let _ = write!(out, "\"all_passed\":{}", c.all_passed());
    out.push('}');

    out.push_str(",\"matrix\":{\"host_platform\":");
    out.push_str(&json_quote(&sanitize_text(&report.matrix.host_platform)));
    out.push_str(",\"scenarios\":[");
    for (idx, row) in report.matrix.scenarios.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push('{');
        let _ = write!(out, "\"scenario\":{},", json_quote(row.scenario.as_str()));
        let _ = write!(out, "\"status\":{},", json_quote(row.status.as_str()));
        let _ = write!(
            out,
            "\"confirmed_limitation\":{},",
            row.confirmed_limitation
        );
        let _ = write!(
            out,
            "\"evidence\":{},",
            json_quote(&sanitize_text(&row.evidence))
        );
        let _ = write!(
            out,
            "\"reason\":{},",
            json_quote(&sanitize_text(&row.reason))
        );
        let _ = write!(
            out,
            "\"mitigation\":{}",
            json_quote(&sanitize_text(&row.mitigation))
        );
        out.push('}');
    }
    out.push_str("]}");

    push_json_str_array(
        &mut out,
        ",\"confirmed_limitations\":",
        &report.confirmed_limitations,
    );
    push_json_str_array(&mut out, ",\"unverified_items\":", &report.unverified_items);
    push_json_str_array(&mut out, ",\"warnings\":", &report.warnings);

    out.push_str("}\n");
    out
}

fn push_json_str_array(out: &mut String, prefix: &str, items: &[String]) {
    out.push_str(prefix);
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&json_quote(&sanitize_text(item)));
    }
    out.push(']');
}
