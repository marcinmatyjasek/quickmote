//! macOS `ScreenCaptureKit` host capture bridge (`QMMC` raw and `QMEH` direct VideoToolbox
//! encoded wire protocols, [`FrameSource`], and [`EncodedFrameSource`] seams).
//!
//! Spawns the native Swift `QuickmoteMacCapture` helper binary, negotiates startup state over
//! newline-delimited `stderr` control messages (`READY ...` / `READY_ENCODED ...` / `ERROR ...`),
//! and streams either raw tightly packed BGRA8/NV12 frames (`QMMC`, 41-byte big-endian header) or
//! direct VideoToolbox H.264/HEVC Annex-B Access Units (`QMEH`, 28-byte little-endian header) over
//! `stdout`.

use std::env;
use std::io::{self, Read, Write};
#[cfg(target_os = "macos")]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Child;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use crate::frame::CaptureSourceKind;
use crate::frame::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CapturedFrame, FrameSource,
};
use crate::linux_isolated::{
    ENCODED_AUDIO_CODEC_OPUS, ENCODED_AUDIO_HEADER_BYTES, ENCODED_AUDIO_MAGIC,
    MAX_ENCODED_AUDIO_BYTES,
};
use crate::wayland_encoded::{
    classify_unexpected_bridge_eof_with_name, read_next_qmeh_frame, BitrateTrigger,
    DirectEncoderKind, DirectVideoCodec, EncodedAudioPacket, EncodedCaptureFrame,
    EncodedFrameSource, ResizeTrigger,
};

/// Four-byte wire magic identifying a Quickmote macOS capture frame (`"QMMC"`).
pub const QMMC_MAGIC: &[u8; 4] = b"QMMC";

/// Fixed big-endian header size in bytes for each `QMMC` raw video frame packet.
///
/// Layout:
/// - `0..4`: magic (`b"QMMC"`)
/// - `4..12`: `sequence: u64` (BE, zero-based)
/// - `12..16`: `width: u32` (BE)
/// - `16..20`: `height: u32` (BE)
/// - `20`: `pixel_format: u8` (`0` = BGRA8, `1` = NV12)
/// - `21..29`: `capture_start_us: u64` (BE, monotonic microseconds)
/// - `29..37`: `capture_done_us: u64` (BE, monotonic microseconds)
/// - `37..41`: `payload_len: u32` (BE)
pub const QMMC_HEADER_BYTES: usize = 41;

/// Maximum permitted raw pixel payload size per `QMMC` packet (64 MiB).
pub const QMMC_MAX_PAYLOAD_BYTES: u32 = 64 * 1024 * 1024;

const DEFAULT_START_TIMEOUT_SECS: u64 = 15;
const AUDIO_CHANNEL_CAPACITY: usize = 32;
const MAX_QMEA_AUDIO_CHANNELS: u8 = 8;
#[cfg(target_os = "macos")]
const STDOUT_READER_CAPACITY_BYTES: usize = 256 * 1024;

/// Metadata negotiated from the `QuickmoteMacCapture` `READY` control line on `stderr`.
#[derive(Debug, Clone, PartialEq)]
pub struct MacOsCaptureReady {
    /// Active stream width in pixels.
    pub width: u32,
    /// Active stream height in pixels.
    pub height: u32,
    /// Negotiated target frame rate in frames per second.
    pub fps: u32,
    /// Negotiated tightly packed pixel format (`Bgra8` or `Nv12`).
    pub pixel_format: CapturePixelFormat,
    /// Selected macOS `CGDirectDisplayID`.
    pub display_id: u32,
    /// Total number of displays reported by `SCShareableContent`.
    pub display_count: usize,
    /// Backing scale factor of the selected display (e.g. `1.0` or `2.0`).
    pub scale_factor: f64,
}

/// Discovered macOS application window target returned by `QuickmoteMacCapture --find-window`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MacOsAppWindowTarget {
    /// CoreGraphics `CGWindowID` for `QuickmoteMacCapture --window-id`.
    pub window_id: u32,
    /// Local owner of this window. Never obtained from the remote peer.
    pub owner_pid: i32,
    /// Window origin X coordinate in CoreGraphics display points.
    pub x: f64,
    /// Window origin Y coordinate in CoreGraphics display points.
    pub y: f64,
    /// Window width in CoreGraphics display points.
    pub width: f64,
    /// Window height in CoreGraphics display points.
    pub height: f64,
    /// Whether ScreenCaptureKit reports this window as currently on-screen on the active Space.
    /// Defaults to `true` when omitted by legacy JSON payloads.
    pub on_screen: bool,
    /// Whether this window carries a non-empty window title.
    /// Defaults to `true` when omitted by legacy JSON payloads.
    pub has_title: bool,
}

/// Parses the JSON line emitted by `QuickmoteMacCapture --find-window <query>`.
#[must_use]
pub fn parse_macos_find_window_json(raw: &str) -> Option<MacOsAppWindowTarget> {
    let trimmed = raw.trim();
    if !trimmed.contains("\"found\":true") && !trimmed.contains("\"found\": true") {
        return None;
    }
    let extract_num = |key: &str| -> Option<f64> {
        let needle = format!("\"{key}\":");
        let idx = trimmed.find(&needle)?;
        let rest = trimmed[idx + needle.len()..].trim_start();
        let end = rest
            .find(|c: char| !matches!(c, '0'..='9' | '.' | '-' | '+' | 'e' | 'E'))
            .unwrap_or(rest.len());
        rest[..end].parse::<f64>().ok()
    };
    let extract_bool = |key: &str| -> Option<bool> {
        let needle = format!("\"{key}\":");
        let idx = trimmed.find(&needle)?;
        let rest = trimmed[idx + needle.len()..].trim_start();
        if rest.starts_with("true") {
            Some(true)
        } else if rest.starts_with("false") {
            Some(false)
        } else {
            None
        }
    };
    let positive_id = |key| {
        let v = extract_num(key)?;
        (v.fract() == 0.0 && v >= 1.0 && v <= f64::from(u32::MAX)).then_some(v as u32)
    };
    let window_id = positive_id("window_id")?;
    let owner_pid = i32::try_from(positive_id("owner_pid")?).ok()?;
    let x = extract_num("x")?;
    let y = extract_num("y")?;
    let width = extract_num("width")?;
    let height = extract_num("height")?;
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite() {
        return None;
    }
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(MacOsAppWindowTarget {
        window_id,
        owner_pid,
        x,
        y,
        width,
        height,
        on_screen: extract_bool("on_screen").unwrap_or(true),
        has_title: extract_bool("has_title").unwrap_or(true),
    })
}

/// Queries `QuickmoteMacCapture --find-window <query>` on macOS to locate an application's main
/// window (including off-Space windows) for single-window Seamless Apps capture and
/// window-relative input mapping.
#[must_use]
pub fn find_macos_app_window(
    query: &str,
    capture_bin: Option<&Path>,
) -> Option<MacOsAppWindowTarget> {
    find_macos_app_window_with_exclusions(query, &[], capture_bin)
}

/// Queries `QuickmoteMacCapture --find-window <query>` on macOS while optionally excluding specific
/// `CGWindowID`s that previously failed frame verification.
#[must_use]
pub fn find_macos_app_window_with_exclusions(
    query: &str,
    excluded_window_ids: &[u32],
    capture_bin: Option<&Path>,
) -> Option<MacOsAppWindowTarget> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (query, excluded_window_ids, capture_bin);
        None
    }
    #[cfg(target_os = "macos")]
    {
        let bin_path = resolve_macos_capture_binary(capture_bin).ok()?;
        let mut cmd = Command::new(bin_path);
        cmd.args(["--find-window", query]);
        let exclude_csv: Vec<String> = excluded_window_ids
            .iter()
            .copied()
            .filter(|&id| id > 0)
            .map(|id| id.to_string())
            .collect();
        if !exclude_csv.is_empty() {
            cmd.args(["--exclude-window-id", &exclude_csv.join(",")]);
        }
        let output = cmd
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        parse_macos_find_window_json(&text)
    }
}

/// Snapshot of whether a macOS application is running and how many eligible windows it owns,
/// returned by `QuickmoteMacCapture --check-app <query>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsAppState {
    /// Whether at least one non-terminated process matching the query is running.
    pub running: bool,
    /// Process IDs of matching running applications.
    pub pids: Vec<i32>,
    /// Number of eligible normal windows currently owned by matching processes.
    pub window_count: usize,
}

/// Parses the JSON line emitted by `QuickmoteMacCapture --check-app <query>`.
#[must_use]
pub fn parse_macos_check_app_json(raw: &str) -> Option<MacOsAppState> {
    let trimmed = raw.trim();
    let running = if trimmed.contains("\"running\":true") || trimmed.contains("\"running\": true") {
        true
    } else if trimmed.contains("\"running\":false") || trimmed.contains("\"running\": false") {
        false
    } else {
        return None;
    };

    let mut pids = Vec::new();
    if let Some(idx) = trimmed.find("\"pids\":") {
        let rest = trimmed[idx + "\"pids\":".len()..].trim_start();
        if let Some(after_open) = rest.strip_prefix('[') {
            if let Some(close) = after_open.find(']') {
                for part in after_open[..close].split(',') {
                    let piece = part.trim();
                    if let Ok(pid) = piece.parse::<i32>() {
                        if pid > 0 {
                            pids.push(pid);
                        }
                    }
                }
            }
        }
    }

    let window_count = trimmed
        .find("\"window_count\":")
        .and_then(|idx| {
            let rest = trimmed[idx + "\"window_count\":".len()..].trim_start();
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            rest[..end].parse::<usize>().ok()
        })
        .unwrap_or(0);

    Some(MacOsAppState {
        running,
        pids,
        window_count,
    })
}

/// Queries `QuickmoteMacCapture --check-app <query>` on macOS to determine whether an application
/// is already running and how many eligible windows it owns.
#[must_use]
pub fn check_macos_app_state(query: &str, capture_bin: Option<&Path>) -> Option<MacOsAppState> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (query, capture_bin);
        None
    }
    #[cfg(target_os = "macos")]
    {
        let bin_path = resolve_macos_capture_binary(capture_bin).ok()?;
        let output = Command::new(bin_path)
            .args(["--check-app", query])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let text = String::from_utf8(output.stdout).ok()?;
        parse_macos_check_app_json(&text)
    }
}

/// Parses the JSON line emitted by `QuickmoteMacCapture --terminate-app-pid <pid>`.
#[must_use]
pub fn parse_macos_terminate_app_json(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.contains("\"terminated\":true") || trimmed.contains("\"terminated\": true")
}

/// Politely asks macOS to quit the specified application PID via `NSRunningApplication.terminate()`
/// (equivalent to `Cmd+Q`, never `SIGKILL`).
#[must_use]
pub fn terminate_macos_app_gracefully(owner_pid: i32, capture_bin: Option<&Path>) -> bool {
    if owner_pid <= 0 {
        return false;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (owner_pid, capture_bin);
        false
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(bin_path) = resolve_macos_capture_binary(capture_bin) else {
            return false;
        };
        let Ok(output) = Command::new(bin_path)
            .args(["--terminate-app-pid", &owner_pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        String::from_utf8(output.stdout)
            .map(|text| parse_macos_terminate_app_json(&text))
            .unwrap_or(false)
    }
}

/// Configuration for connecting a [`MacOsScreenCaptureSource`] to `QuickmoteMacCapture`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsCaptureConfig {
    /// Requested output width (`0` selects the target display's native width).
    pub width: u32,
    /// Requested output height (`0` selects the target display's native height).
    pub height: u32,
    /// Percentage scale applied to the display's native resolution (`0` defaults to `100`, valid `50..=100`).
    pub scale_percent: u32,
    /// Target frame rate in frames per second (must be non-zero).
    pub fps: u32,
    /// Desired raw pixel format (`Bgra8` or `Nv12`).
    pub pixel_format: CapturePixelFormat,
    /// Optional explicit `CGDirectDisplayID` to capture (`None` selects primary display).
    pub display_id: Option<u32>,
    /// Optional explicit `CGWindowID` for single-window Seamless Apps capture (macOS 14.2+).
    pub window_id: Option<u32>,
    /// Optional hard limit on total frames emitted before returning [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// Optional explicit path to the `QuickmoteMacCapture` executable.
    pub capture_bin: Option<PathBuf>,
    /// Handshake startup timeout in seconds (`0` defaults to 15 seconds).
    pub start_timeout_secs: u64,
    /// Whether to embed the macOS host cursor inside captured video frames (`false` passes
    /// `--hide-cursor` for 0 ms client-side local cursor rendering).
    pub show_cursor: bool,
    /// When `true` and the active macOS display is ultrawide (`>= 2.1:1`), passes
    /// `--fit-height-ultrawide` so client viewport bounds preserve vertical sharpness instead of
    /// crushing a 32:9 display to 540p.
    pub fit_height_ultrawide: bool,
}

impl Default for MacOsCaptureConfig {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            scale_percent: 100,
            fps: 60,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: None,
            window_id: None,
            max_frames: None,
            capture_bin: None,
            start_timeout_secs: DEFAULT_START_TIMEOUT_SECS,
            show_cursor: true,
            fit_height_ultrawide: false,
        }
    }
}

/// Encodes a [`CapturedFrame`] into the `QMMC` 41-byte big-endian header + tight pixel payload.
pub fn encode_qmmc_frame(frame: &CapturedFrame) -> Result<Vec<u8>, CaptureError> {
    let format_byte = match frame.pixel_format {
        CapturePixelFormat::Bgra8 => 0u8,
        CapturePixelFormat::Nv12 => 1u8,
        CapturePixelFormat::Rgb24 => {
            return Err(CaptureError::InvalidConfig(
                "QMMC wire protocol only supports bgra8 and nv12 pixel formats".into(),
            ));
        }
    };

    let expected_len = frame
        .pixel_format
        .bytes_per_frame(frame.width, frame.height)
        .ok_or_else(|| {
            CaptureError::InvalidConfig(format!(
                "invalid QMMC frame dimensions {}x{} for {}",
                frame.width, frame.height, frame.pixel_format
            ))
        })?;

    if frame.data.len() != expected_len {
        return Err(CaptureError::InvalidConfig(format!(
            "QMMC payload length mismatch: expected {expected_len} bytes, got {}",
            frame.data.len()
        )));
    }

    let payload_len = u32::try_from(expected_len).map_err(|_| {
        CaptureError::InvalidConfig(format!(
            "QMMC payload length {expected_len} exceeds u32 maximum"
        ))
    })?;
    if payload_len > QMMC_MAX_PAYLOAD_BYTES {
        return Err(CaptureError::InvalidConfig(format!(
            "QMMC payload length {payload_len} exceeds {QMMC_MAX_PAYLOAD_BYTES} byte limit"
        )));
    }

    let mut out = Vec::with_capacity(QMMC_HEADER_BYTES + expected_len);
    out.extend_from_slice(QMMC_MAGIC);
    out.extend_from_slice(&frame.sequence.to_be_bytes());
    out.extend_from_slice(&frame.width.to_be_bytes());
    out.extend_from_slice(&frame.height.to_be_bytes());
    out.push(format_byte);
    out.extend_from_slice(&frame.capture_start_us.to_be_bytes());
    out.extend_from_slice(&frame.capture_done_us.to_be_bytes());
    out.extend_from_slice(&payload_len.to_be_bytes());
    out.extend_from_slice(&frame.data);
    Ok(out)
}

/// Reads and validates the next `QMMC` frame packet from `reader`.
///
/// Returns `Ok(None)` on a clean EOF right at a packet boundary. Returns an error on truncated
/// headers/payloads, invalid magic, unknown pixel format bytes, or payload length mismatches.
pub fn read_next_qmmc_frame<R: Read>(
    reader: &mut R,
) -> Result<Option<CapturedFrame>, CaptureError> {
    let mut header = [0u8; QMMC_HEADER_BYTES];
    let mut read_so_far = 0usize;
    while read_so_far < QMMC_HEADER_BYTES {
        match reader.read(&mut header[read_so_far..]) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(CaptureError::Io(format!(
                    "truncated QMMC header: expected {QMMC_HEADER_BYTES} bytes, got {read_so_far}"
                )));
            }
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(CaptureError::Io(format!(
                    "failed reading QMMC header: {err}"
                )));
            }
        }
    }

    if &header[0..4] != QMMC_MAGIC {
        return Err(CaptureError::Io(format!(
            "invalid QMMC frame magic: {:02x?}",
            &header[0..4]
        )));
    }

    let sequence = u64::from_be_bytes(header[4..12].try_into().unwrap());
    let width = u32::from_be_bytes(header[12..16].try_into().unwrap());
    let height = u32::from_be_bytes(header[16..20].try_into().unwrap());
    let pixel_format = match header[20] {
        0 => CapturePixelFormat::Bgra8,
        1 => CapturePixelFormat::Nv12,
        other => {
            return Err(CaptureError::InvalidConfig(format!(
                "unsupported QMMC pixel format byte: {other}"
            )));
        }
    };
    let capture_start_us = u64::from_be_bytes(header[21..29].try_into().unwrap());
    let capture_done_us = u64::from_be_bytes(header[29..37].try_into().unwrap());
    let payload_len = u32::from_be_bytes(header[37..41].try_into().unwrap());

    if payload_len > QMMC_MAX_PAYLOAD_BYTES {
        return Err(CaptureError::Io(format!(
            "QMMC payload length {payload_len} exceeds maximum {QMMC_MAX_PAYLOAD_BYTES}"
        )));
    }

    let expected_len = pixel_format.bytes_per_frame(width, height).ok_or_else(|| {
        CaptureError::InvalidConfig(format!(
            "invalid QMMC frame dimensions {width}x{height} for {pixel_format}"
        ))
    })?;

    if payload_len as usize != expected_len {
        return Err(CaptureError::Io(format!(
            "QMMC payload length mismatch: header declares {payload_len}, expected {expected_len} for {width}x{height} {pixel_format}"
        )));
    }

    let mut data = vec![0u8; expected_len];
    reader.read_exact(&mut data).map_err(|err| {
        CaptureError::Io(format!(
            "truncated QMMC frame payload ({expected_len} bytes expected): {err}"
        ))
    })?;

    Ok(Some(CapturedFrame {
        sequence,
        width,
        height,
        pixel_format,
        capture_start_us,
        capture_done_us,
        data,
    }))
}

/// Parses a single `stderr` control handshake line emitted by `QuickmoteMacCapture`.
///
/// Expected formats:
/// - `READY width=<u32> height=<u32> fps=<u32> pixel_format=<bgra8|nv12> display_id=<u32> displays=<usize> scale=<f64>`
/// - `ERROR code=<permission_denied|session_locked|no_display|backend_unavailable|invalid_config> detail=<message>`
pub fn parse_macos_capture_control_line(line: &str) -> Result<MacOsCaptureReady, CaptureError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(CaptureError::BackendUnavailable(
            "QuickmoteMacCapture exited without emitting READY or ERROR control line".into(),
        ));
    }

    if let Some(rest) = trimmed.strip_prefix("READY ") {
        let mut width = None;
        let mut height = None;
        let mut fps = None;
        let mut pixel_format = None;
        let mut display_id = None;
        let mut display_count = None;
        let mut scale_factor = None;

        for token in rest.split_whitespace() {
            let Some((key, val)) = token.split_once('=') else {
                continue;
            };
            match key {
                "width" => width = val.parse::<u32>().ok(),
                "height" => height = val.parse::<u32>().ok(),
                "fps" => fps = val.parse::<u32>().ok(),
                "pixel_format" => {
                    pixel_format = match val {
                        "bgra8" => Some(CapturePixelFormat::Bgra8),
                        "nv12" => Some(CapturePixelFormat::Nv12),
                        _ => None,
                    };
                }
                "display_id" => display_id = val.parse::<u32>().ok(),
                "displays" => display_count = val.parse::<usize>().ok(),
                "scale" => scale_factor = val.parse::<f64>().ok(),
                _ => {}
            }
        }

        let width = width.filter(|&w| w > 0).ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("invalid width in: {trimmed}"))
        })?;
        let height = height.filter(|&h| h > 0).ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("invalid height in: {trimmed}"))
        })?;
        let fps = fps.filter(|&f| f > 0).ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("invalid fps in: {trimmed}"))
        })?;
        let pixel_format = pixel_format.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("invalid pixel_format in: {trimmed}"))
        })?;
        let display_id = display_id.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("missing display_id in: {trimmed}"))
        })?;
        let display_count = display_count.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("missing displays count in: {trimmed}"))
        })?;
        let scale_factor = scale_factor
            .filter(|s| s.is_finite() && *s > 0.0)
            .ok_or_else(|| {
                CaptureError::BackendUnavailable(format!("invalid scale in: {trimmed}"))
            })?;

        if pixel_format.bytes_per_frame(width, height).is_none() {
            return Err(CaptureError::InvalidConfig(format!(
                "READY dimensions {width}x{height} are incompatible with {pixel_format}"
            )));
        }

        return Ok(MacOsCaptureReady {
            width,
            height,
            fps,
            pixel_format,
            display_id,
            display_count,
            scale_factor,
        });
    }

    if let Some(rest) = trimmed.strip_prefix("ERROR ") {
        return Err(parse_macos_error_detail(rest));
    }

    Err(CaptureError::BackendUnavailable(format!(
        "unexpected QuickmoteMacCapture control line: {trimmed}"
    )))
}

fn parse_macos_error_detail(rest: &str) -> CaptureError {
    let rest = rest.trim();
    let (code, detail) = if let Some(after_code) = rest.strip_prefix("code=") {
        if let Some((code_token, tail)) = after_code.split_once(char::is_whitespace) {
            let tail = tail.trim();
            let detail = tail
                .strip_prefix("detail=")
                .or_else(|| tail.strip_prefix("msg="))
                .unwrap_or(tail)
                .trim();
            (code_token, detail)
        } else {
            (after_code, "unspecified macOS capture error")
        }
    } else {
        ("backend_unavailable", rest)
    };

    let detail = if detail.is_empty() {
        "unspecified macOS capture error".to_owned()
    } else {
        detail.to_owned()
    };

    match code {
        "permission_denied" => CaptureError::PermissionDenied(detail),
        "session_locked" => CaptureError::SessionLocked(detail),
        "no_display" => CaptureError::HeadlessNoVirtualOutput(detail),
        "backend_unavailable" => CaptureError::BackendUnavailable(detail),
        "invalid_config" => CaptureError::InvalidConfig(detail),
        other => {
            CaptureError::BackendUnavailable(format!("unknown error code `{other}`: {detail}"))
        }
    }
}

/// Metadata negotiated from the `QuickmoteMacCapture --encode` `READY_ENCODED` control line on
/// `stderr`.
#[derive(Debug, Clone, PartialEq)]
pub struct MacOsEncodedReady {
    /// Active encoded stream width in pixels.
    pub width: u32,
    /// Active encoded stream height in pixels.
    pub height: u32,
    /// Negotiated target frame rate in frames per second.
    pub fps: u32,
    /// Active VideoToolbox video codec (`H264` or `Hevc`).
    pub codec: DirectVideoCodec,
    /// Selected macOS `CGDirectDisplayID`.
    pub display_id: u32,
    /// Total number of displays reported by `SCShareableContent`.
    pub display_count: usize,
    /// Backing scale factor of the selected display (e.g. `1.0` or `2.0`).
    pub scale_factor: f64,
    /// Whether Apple VideoToolbox selected hardware acceleration (`true`) or software fallback
    /// (`false`).
    pub hardware_accelerated: bool,
}

/// Configuration for connecting a [`MacOsEncodedCaptureSource`] to
/// `QuickmoteMacCapture --encode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsEncodedConfig {
    /// Requested output width (`0` selects the target display's native width).
    pub width: u32,
    /// Requested output height (`0` selects the target display's native height).
    pub height: u32,
    /// Percentage scale applied to the display's native resolution (`0` defaults to `100`, valid
    /// `50..=100`).
    pub scale_percent: u32,
    /// Target frame rate in frames per second (must be non-zero).
    pub fps: u32,
    /// Optional preferred video codec (`None` passes `--codec auto` so the helper defaults to
    /// hardware HEVC).
    pub codec: Option<DirectVideoCodec>,
    /// Target VideoToolbox bitrate in kilobits per second (must be non-zero).
    pub bitrate_kbps: u32,
    /// Maximum keyframe interval (GOP size) in frames (must be non-zero).
    pub gop_size: u32,
    /// Optional explicit `CGDirectDisplayID` to capture (`None` selects primary display).
    pub display_id: Option<u32>,
    /// Optional explicit `CGWindowID` for single-window Seamless Apps capture (macOS 14.2+).
    pub window_id: Option<u32>,
    /// Optional hard limit on total frames emitted before returning [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// Optional explicit path to the `QuickmoteMacCapture` executable.
    pub capture_bin: Option<PathBuf>,
    /// Handshake startup timeout in seconds (`0` defaults to 15 seconds).
    pub start_timeout_secs: u64,
    /// Whether to embed the macOS host cursor inside captured video frames (`false` passes
    /// `--hide-cursor` for 0 ms client-side local cursor rendering).
    pub show_cursor: bool,
    /// Whether to capture host audio via ScreenCaptureKit (`--audio`) and multiplex Opus `QMEA`
    /// packets alongside `QMEH` video frames on `stdout`.
    pub capture_audio: bool,
    /// When `true` and the active macOS display is ultrawide (`>= 2.1:1`), passes
    /// `--fit-height-ultrawide` so client viewport bounds preserve vertical sharpness instead of
    /// crushing a 32:9 display to 540p.
    pub fit_height_ultrawide: bool,
}

impl Default for MacOsEncodedConfig {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            scale_percent: 100,
            fps: 60,
            codec: None,
            bitrate_kbps: 15_000,
            gop_size: 120,
            display_id: None,
            window_id: None,
            max_frames: None,
            capture_bin: None,
            start_timeout_secs: DEFAULT_START_TIMEOUT_SECS,
            show_cursor: true,
            capture_audio: false,
            fit_height_ultrawide: false,
        }
    }
}

/// Parses a single `stderr` control handshake line emitted by `QuickmoteMacCapture --encode`.
///
/// Expected formats:
/// - `READY_ENCODED width=<u32> height=<u32> fps=<u32> codec=<h264|hevc> display_id=<u32> displays=<usize> scale=<f64> hw=<true|false>`
/// - `ERROR code=<permission_denied|session_locked|no_display|backend_unavailable|invalid_config> detail=<message>`
pub fn parse_macos_encoded_ready_line(line: &str) -> Result<MacOsEncodedReady, CaptureError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Err(CaptureError::BackendUnavailable(
            "QuickmoteMacCapture --encode exited without emitting READY_ENCODED or ERROR control line"
                .into(),
        ));
    }

    if let Some(rest) = trimmed.strip_prefix("READY_ENCODED ") {
        let mut width = None;
        let mut height = None;
        let mut fps = None;
        let mut codec = None;
        let mut display_id = None;
        let mut display_count = None;
        let mut scale_factor = None;
        let mut hardware_accelerated = None;

        for token in rest.split_whitespace() {
            let Some((key, val)) = token.split_once('=') else {
                continue;
            };
            match key {
                "width" => width = val.parse::<u32>().ok(),
                "height" => height = val.parse::<u32>().ok(),
                "fps" => fps = val.parse::<u32>().ok(),
                "codec" => {
                    codec = match val {
                        "h264" | "avc" => Some(DirectVideoCodec::H264),
                        "hevc" | "h265" => Some(DirectVideoCodec::Hevc),
                        _ => None,
                    };
                }
                "display_id" => display_id = val.parse::<u32>().ok(),
                "displays" => display_count = val.parse::<usize>().ok(),
                "scale" => scale_factor = val.parse::<f64>().ok(),
                "hw" => {
                    hardware_accelerated = match val {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    };
                }
                _ => {}
            }
        }

        let width = width
            .filter(|&w| w >= 2 && w.is_multiple_of(2))
            .ok_or_else(|| {
                CaptureError::BackendUnavailable(format!("invalid width in: {trimmed}"))
            })?;
        let height = height
            .filter(|&h| h >= 2 && h.is_multiple_of(2))
            .ok_or_else(|| {
                CaptureError::BackendUnavailable(format!("invalid height in: {trimmed}"))
            })?;
        let fps = fps.filter(|&f| f > 0).ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("invalid fps in: {trimmed}"))
        })?;
        let codec = codec.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("invalid codec in: {trimmed}"))
        })?;
        let display_id = display_id.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("missing display_id in: {trimmed}"))
        })?;
        let display_count = display_count.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("missing displays count in: {trimmed}"))
        })?;
        let scale_factor = scale_factor
            .filter(|s| s.is_finite() && *s > 0.0)
            .ok_or_else(|| {
                CaptureError::BackendUnavailable(format!("invalid scale in: {trimmed}"))
            })?;
        let hardware_accelerated = hardware_accelerated.ok_or_else(|| {
            CaptureError::BackendUnavailable(format!("missing or invalid hw flag in: {trimmed}"))
        })?;

        return Ok(MacOsEncodedReady {
            width,
            height,
            fps,
            codec,
            display_id,
            display_count,
            scale_factor,
            hardware_accelerated,
        });
    }

    if let Some(rest) = trimmed.strip_prefix("ERROR ") {
        return Err(parse_macos_error_detail(rest));
    }

    Err(CaptureError::BackendUnavailable(format!(
        "unexpected QuickmoteMacCapture --encode control line: {trimmed}"
    )))
}

/// Resolves the path to the `QuickmoteMacCapture` Swift helper binary.
///
/// Checks `explicit` first if provided; otherwise searches the current working directory and up
/// to four ancestor directories for `apps/macos-viewer/.build/release/QuickmoteMacCapture` and
/// `apps/macos-viewer/.build/debug/QuickmoteMacCapture`.
pub fn resolve_macos_capture_binary(explicit: Option<&Path>) -> Result<PathBuf, CaptureError> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        return Err(CaptureError::BackendUnavailable(format!(
            "explicit QuickmoteMacCapture binary does not exist: {}",
            path.display()
        )));
    }

    // Check sibling binary next to the current executable first (e.g. Quickmote.app/Contents/MacOS/).
    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let sibling = exe_dir.join("QuickmoteMacCapture");
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }

    let cwd = env::current_dir().map_err(|err| {
        CaptureError::Io(format!(
            "failed to read current working directory while locating QuickmoteMacCapture: {err}"
        ))
    })?;

    let relative_candidates = [
        Path::new("apps/macos-viewer/.build/release/QuickmoteMacCapture"),
        Path::new("apps/macos-viewer/.build/debug/QuickmoteMacCapture"),
    ];

    for dir in cwd.ancestors().take(5) {
        for rel in relative_candidates {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(CaptureError::BackendUnavailable(
        "QuickmoteMacCapture binary not found in apps/macos-viewer/.build/{release,debug}; build it with `(cd apps/macos-viewer && swift build)`".into(),
    ))
}

/// Live macOS `ScreenCaptureKit` frame source backed by the `QuickmoteMacCapture` subprocess
/// (or an injected [`Read`] stream in unit tests).
pub struct MacOsScreenCaptureSource {
    info: CaptureSourceInfo,
    ready: Option<MacOsCaptureReady>,
    max_frames: Option<u64>,
    frames_emitted: u64,
    stopped: bool,
    reader: Option<Box<dyn Read + Send>>,
    child: Option<Child>,
    _stdin_keepalive: Option<std::process::ChildStdin>,
    stderr_thread: Option<JoinHandle<String>>,
}

impl MacOsScreenCaptureSource {
    /// Connects to a live macOS `ScreenCaptureKit` session by spawning `QuickmoteMacCapture`.
    pub fn connect(config: MacOsCaptureConfig) -> Result<Self, CaptureError> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = config;
            Err(CaptureError::UnsupportedPlatform(
                "macOS ScreenCaptureKit host capture is only supported on macOS".into(),
            ))
        }

        #[cfg(target_os = "macos")]
        {
            validate_macos_capture_config(&config)?;
            let bin_path = resolve_macos_capture_binary(config.capture_bin.as_deref())?;

            let mut cmd = Command::new(&bin_path);
            cmd.args([
                "--width",
                &config.width.to_string(),
                "--height",
                &config.height.to_string(),
                "--fps",
                &config.fps.to_string(),
                "--pixel-format",
                config.pixel_format.as_str(),
            ]);
            if let Some(display_id) = config.display_id {
                cmd.args(["--display-id", &display_id.to_string()]);
            }
            if let Some(window_id) = config.window_id {
                cmd.args(["--window-id", &window_id.to_string()]);
            }
            let effective_scale_percent = if config.scale_percent == 0 {
                100
            } else {
                config.scale_percent
            };
            if effective_scale_percent < 100 {
                cmd.args(["--scale-percent", &effective_scale_percent.to_string()]);
            }
            if let Some(max_frames) = config.max_frames {
                cmd.args(["--frames", &max_frames.to_string()]);
            }
            if !config.show_cursor {
                cmd.arg("--hide-cursor");
            }
            if config.fit_height_ultrawide {
                cmd.arg("--fit-height-ultrawide");
            }

            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn().map_err(|err| {
                CaptureError::BackendUnavailable(format!(
                    "failed to spawn QuickmoteMacCapture ({}): {err}",
                    bin_path.display()
                ))
            })?;

            let stdin_keepalive = child.stdin.take();

            let stdout = child.stdout.take().ok_or_else(|| {
                CaptureError::Io("failed to acquire stdout pipe from QuickmoteMacCapture".into())
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                CaptureError::Io("failed to acquire stderr pipe from QuickmoteMacCapture".into())
            })?;

            let (ready_tx, ready_rx): (mpsc::Sender<String>, Receiver<String>) = mpsc::channel();
            let stderr_thread = thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut all_logs = String::new();
                let mut sent_control = false;
                let mut line = String::new();

                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if !sent_control
                                && (trimmed.starts_with("READY ") || trimmed.starts_with("ERROR "))
                            {
                                let _ = ready_tx.send(trimmed.to_owned());
                                sent_control = true;
                            } else if !trimmed.is_empty() {
                                all_logs.push_str(trimmed);
                                all_logs.push('\n');
                            }
                        }
                        Err(_) => break,
                    }
                }

                if !sent_control {
                    let fallback = all_logs.lines().last().unwrap_or("").trim().to_owned();
                    let _ = ready_tx.send(fallback);
                }

                all_logs
            });

            let timeout_secs = if config.start_timeout_secs == 0 {
                DEFAULT_START_TIMEOUT_SECS
            } else {
                config.start_timeout_secs
            };
            let wait_limit = Duration::from_secs(timeout_secs);

            let control_line = match ready_rx.recv_timeout(wait_limit) {
                Ok(line) => line,
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stderr_thread.join();
                    return Err(CaptureError::BackendUnavailable(format!(
                        "timed out waiting for QuickmoteMacCapture READY handshake after {}s",
                        wait_limit.as_secs()
                    )));
                }
            };

            let ready = match parse_macos_capture_control_line(&control_line) {
                Ok(ready) => ready,
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stderr_thread.join();
                    return Err(err);
                }
            };

            let info = CaptureSourceInfo {
                kind: CaptureSourceKind::MacOsScreenCaptureKit,
                width: ready.width,
                height: ready.height,
                fps: ready.fps,
                pixel_format: ready.pixel_format,
                display_id: format!(
                    "macos-display-{} ({}x{}@{:.1}x)",
                    ready.display_id, ready.width, ready.height, ready.scale_factor
                ),
                used_restore_token: false,
                display_picker_shown: false,
            };

            Ok(Self {
                info,
                ready: Some(ready),
                max_frames: config.max_frames,
                frames_emitted: 0,
                stopped: false,
                reader: Some(Box::new(BufReader::with_capacity(
                    STDOUT_READER_CAPACITY_BYTES,
                    stdout,
                ))),
                child: Some(child),
                _stdin_keepalive: stdin_keepalive,
                stderr_thread: Some(stderr_thread),
            })
        }
    }

    /// Creates a [`MacOsScreenCaptureSource`] backed by an arbitrary [`Read`] stream of `QMMC`
    /// packets without spawning an external process. Intended for deterministic testing.
    #[must_use]
    pub fn from_reader(info: CaptureSourceInfo, reader: Box<dyn Read + Send>) -> Self {
        Self {
            info,
            ready: None,
            max_frames: None,
            frames_emitted: 0,
            stopped: false,
            reader: Some(reader),
            child: None,
            _stdin_keepalive: None,
            stderr_thread: None,
        }
    }

    /// Returns the parsed `READY` handshake metadata when connected to a live helper process.
    #[must_use]
    pub fn ready_metadata(&self) -> Option<&MacOsCaptureReady> {
        self.ready.as_ref()
    }

    fn shutdown_child(&mut self) {
        drop(self._stdin_keepalive.take());
        drop(self.reader.take());
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "macos")]
fn validate_macos_capture_config(config: &MacOsCaptureConfig) -> Result<(), CaptureError> {
    if config.fps == 0 {
        return Err(CaptureError::InvalidConfig(
            "macOS capture fps must be greater than zero".into(),
        ));
    }
    let effective_scale_percent = if config.scale_percent == 0 {
        100
    } else {
        config.scale_percent
    };
    if !(50..=100).contains(&effective_scale_percent) {
        return Err(CaptureError::InvalidConfig(format!(
            "macOS capture scale_percent {effective_scale_percent} must be between 50 and 100"
        )));
    }
    if config.pixel_format == CapturePixelFormat::Rgb24 {
        return Err(CaptureError::InvalidConfig(
            "macOS ScreenCaptureKit capture supports only bgra8 and nv12 pixel formats".into(),
        ));
    }
    if config.width > 0
        && config.height > 0
        && config
            .pixel_format
            .bytes_per_frame(config.width, config.height)
            .is_none()
    {
        return Err(CaptureError::InvalidConfig(format!(
            "requested dimensions {}x{} are invalid for {}",
            config.width, config.height, config.pixel_format
        )));
    }
    Ok(())
}

impl FrameSource for MacOsScreenCaptureSource {
    fn source_info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        if let Some(limit) = self.max_frames {
            if self.frames_emitted >= limit {
                self.stop();
                return Err(CaptureError::EndOfStream);
            }
        }

        let Some(reader) = self.reader.as_mut() else {
            self.stopped = true;
            return Err(CaptureError::EndOfStream);
        };

        match read_next_qmmc_frame(reader)? {
            Some(frame) => {
                self.frames_emitted += 1;
                Ok(frame)
            }
            None => {
                self.stop();
                Err(CaptureError::EndOfStream)
            }
        }
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.shutdown_child();
    }
}

impl Drop for MacOsScreenCaptureSource {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Live macOS `ScreenCaptureKit` -> `VideoToolbox` direct encoded source (`QMEH` wire protocol)
/// implementing [`EncodedFrameSource`].
///
/// Spawns `QuickmoteMacCapture --encode` (or reads from an injected [`Read`] stream in unit tests)
/// so `ScreenCaptureKit` `IOSurface`-backed `CVPixelBuffer` frames are fed directly into
/// `VTCompressionSessionEncodeFrame` with zero CPU pixel copies, streaming Annex-B H.264/HEVC
/// Access Units framed with the 28-byte little-endian `QMEH` header over `stdout` and accepting
/// live `KEYFRAME` / `BITRATE <kbps>` / `STOP` control commands over `stdin`.
pub struct MacOsEncodedCaptureSource {
    info: CaptureSourceInfo,
    ready: Option<MacOsEncodedReady>,
    codec: DirectVideoCodec,
    hardware_accelerated: bool,
    is_single_window: bool,
    current_bitrate_kbps: Arc<AtomicU32>,
    max_frames: Option<u64>,
    frames_emitted: u64,
    stopped: bool,
    start_instant: Instant,
    reader: Option<Box<dyn Read + Send>>,
    stdin: Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    child: Option<Child>,
    stderr_thread: Option<JoinHandle<String>>,
    audio_tx: Option<SyncSender<EncodedAudioPacket>>,
    audio_rx: Option<Receiver<EncodedAudioPacket>>,
}

impl MacOsEncodedCaptureSource {
    /// Connects to a live macOS `ScreenCaptureKit` -> `VideoToolbox` session by spawning
    /// `QuickmoteMacCapture --encode`.
    ///
    /// # Errors
    ///
    /// - Returns [`CaptureError::UnsupportedPlatform`] on non-macOS hosts.
    /// - On macOS, returns [`CaptureError::InvalidConfig`], [`CaptureError::PermissionDenied`],
    ///   [`CaptureError::SessionLocked`], [`CaptureError::HeadlessNoVirtualOutput`],
    ///   [`CaptureError::BackendUnavailable`], or [`CaptureError::Io`].
    pub fn connect(config: MacOsEncodedConfig) -> Result<Self, CaptureError> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = config;
            Err(CaptureError::UnsupportedPlatform(
                "macOS ScreenCaptureKit VideoToolbox encoded capture is only supported on macOS"
                    .into(),
            ))
        }

        #[cfg(target_os = "macos")]
        {
            validate_macos_encoded_config(&config)?;
            let bin_path = resolve_macos_capture_binary(config.capture_bin.as_deref())?;

            let mut cmd = Command::new(&bin_path);
            cmd.args(build_macos_encoded_args(&config));

            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn().map_err(|err| {
                CaptureError::BackendUnavailable(format!(
                    "failed to spawn QuickmoteMacCapture --encode ({}): {err}",
                    bin_path.display()
                ))
            })?;

            let stdin = child.stdin.take().ok_or_else(|| {
                CaptureError::Io(
                    "failed to acquire stdin pipe from QuickmoteMacCapture --encode".into(),
                )
            })?;
            let stdout = child.stdout.take().ok_or_else(|| {
                CaptureError::Io(
                    "failed to acquire stdout pipe from QuickmoteMacCapture --encode".into(),
                )
            })?;
            let stderr = child.stderr.take().ok_or_else(|| {
                CaptureError::Io(
                    "failed to acquire stderr pipe from QuickmoteMacCapture --encode".into(),
                )
            })?;

            let (ready_tx, ready_rx): (mpsc::Sender<String>, Receiver<String>) = mpsc::channel();
            let stderr_thread = thread::spawn(move || {
                let mut reader = BufReader::new(stderr);
                let mut all_logs = String::new();
                let mut sent_control = false;
                let mut line = String::new();

                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if !sent_control
                                && (trimmed.starts_with("READY_ENCODED ")
                                    || trimmed.starts_with("ERROR "))
                            {
                                let _ = ready_tx.send(trimmed.to_owned());
                                sent_control = true;
                            } else if !trimmed.is_empty() {
                                all_logs.push_str(trimmed);
                                all_logs.push('\n');
                            }
                        }
                        Err(_) => break,
                    }
                }

                if !sent_control {
                    let fallback = all_logs.lines().last().unwrap_or("").trim().to_owned();
                    let _ = ready_tx.send(fallback);
                }

                all_logs
            });

            let timeout_secs = if config.start_timeout_secs == 0 {
                DEFAULT_START_TIMEOUT_SECS
            } else {
                config.start_timeout_secs
            };
            let wait_limit = Duration::from_secs(timeout_secs);

            let control_line = match ready_rx.recv_timeout(wait_limit) {
                Ok(line) => line,
                Err(_) => {
                    drop(stdin);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stderr_thread.join();
                    return Err(CaptureError::BackendUnavailable(format!(
                        "timed out waiting for QuickmoteMacCapture READY_ENCODED handshake after {}s",
                        wait_limit.as_secs()
                    )));
                }
            };

            let ready = match parse_macos_encoded_ready_line(&control_line) {
                Ok(ready) => ready,
                Err(err) => {
                    drop(stdin);
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stderr_thread.join();
                    return Err(err);
                }
            };

            let info = CaptureSourceInfo {
                kind: CaptureSourceKind::MacOsScreenCaptureKit,
                width: ready.width,
                height: ready.height,
                fps: ready.fps,
                pixel_format: CapturePixelFormat::Nv12,
                display_id: format!(
                    "macos-display-{}:videotoolbox-{} ({}x{}@{:.1}x)",
                    ready.display_id,
                    ready.codec.as_str(),
                    ready.width,
                    ready.height,
                    ready.scale_factor
                ),
                used_restore_token: false,
                display_picker_shown: false,
            };

            let codec = ready.codec;
            let hardware_accelerated = ready.hardware_accelerated;
            let (audio_tx, audio_rx) = if config.capture_audio {
                let (tx, rx) = mpsc::sync_channel(AUDIO_CHANNEL_CAPACITY);
                (Some(tx), Some(rx))
            } else {
                (None, None)
            };

            Ok(Self {
                info,
                ready: Some(ready),
                codec,
                hardware_accelerated,
                is_single_window: config.window_id.is_some(),
                current_bitrate_kbps: Arc::new(AtomicU32::new(config.bitrate_kbps)),
                max_frames: config.max_frames,
                frames_emitted: 0,
                stopped: false,
                start_instant: Instant::now(),
                reader: Some(Box::new(BufReader::with_capacity(
                    STDOUT_READER_CAPACITY_BYTES,
                    stdout,
                ))),
                stdin: Arc::new(Mutex::new(Some(Box::new(stdin)))),
                child: Some(child),
                stderr_thread: Some(stderr_thread),
                audio_tx,
                audio_rx,
            })
        }
    }

    /// Creates a [`MacOsEncodedCaptureSource`] backed by an arbitrary [`Read`] stream of `QMEH`
    /// (and optional interleaved `QMEA` audio) packets and an optional [`Write`] control channel
    /// without spawning an external process. Intended for deterministic testing.
    #[must_use]
    pub fn from_reader(
        info: CaptureSourceInfo,
        codec: DirectVideoCodec,
        initial_bitrate_kbps: u32,
        reader: Box<dyn Read + Send>,
        control_writer: Option<Box<dyn Write + Send>>,
    ) -> Self {
        let (audio_tx, audio_rx) = mpsc::sync_channel(AUDIO_CHANNEL_CAPACITY);
        Self {
            info,
            ready: None,
            codec,
            hardware_accelerated: true,
            is_single_window: false,
            current_bitrate_kbps: Arc::new(AtomicU32::new(initial_bitrate_kbps)),
            max_frames: None,
            frames_emitted: 0,
            stopped: false,
            start_instant: Instant::now(),
            reader: Some(reader),
            stdin: Arc::new(Mutex::new(control_writer)),
            child: None,
            stderr_thread: None,
            audio_tx: Some(audio_tx),
            audio_rx: Some(audio_rx),
        }
    }

    /// Returns the parsed `READY_ENCODED` handshake metadata when connected to a live helper
    /// process.
    #[must_use]
    pub fn ready_metadata(&self) -> Option<&MacOsEncodedReady> {
        self.ready.as_ref()
    }

    /// Returns `true` when Apple VideoToolbox selected the hardware media engine.
    #[must_use]
    pub const fn is_hardware_accelerated(&self) -> bool {
        self.hardware_accelerated
    }

    /// Updates the live VideoToolbox target bitrate (in kilobits per second) by sending
    /// `"BITRATE <kbps>\n"` over the helper's `stdin` control pipe.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::InvalidConfig`] when `bitrate_kbps == 0`,
    /// [`CaptureError::EndOfStream`] when the source has stopped or its control channel is closed,
    /// or [`CaptureError::Io`] on write failures.
    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<(), CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        write_bitrate_command(&self.stdin, &self.current_bitrate_kbps, bitrate_kbps)
    }

    fn shutdown_child(&mut self) {
        if let Some(mut stdin) = self
            .stdin
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = stdin.write_all(b"STOP\n");
            let _ = stdin.flush();
        }
        drop(self.audio_tx.take());
        drop(self.reader.take());
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(15));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

fn write_keyframe_command(
    stdin_shared: &Arc<Mutex<Option<Box<dyn Write + Send>>>>,
) -> Result<(), CaptureError> {
    let mut guard = stdin_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(stdin) = guard.as_mut() else {
        return Err(CaptureError::EndOfStream);
    };
    stdin.write_all(b"KEYFRAME\n").map_err(|err| {
        CaptureError::Io(format!(
            "failed sending KEYFRAME command to QuickmoteMacCapture --encode: {err}"
        ))
    })?;
    stdin.flush().map_err(|err| {
        CaptureError::Io(format!(
            "failed flushing KEYFRAME command to QuickmoteMacCapture --encode: {err}"
        ))
    })
}

fn write_resize_command(
    stdin_shared: &Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    width: u32,
    height: u32,
) -> Result<(), CaptureError> {
    if width < 64 || height < 64 {
        return Err(CaptureError::InvalidConfig(format!(
            "live resize dimensions {width}x{height} must be at least 64x64"
        )));
    }
    let mut guard = stdin_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(stdin) = guard.as_mut() else {
        return Err(CaptureError::EndOfStream);
    };
    let cmd = format!("RESIZE {width} {height}\n");
    stdin.write_all(cmd.as_bytes()).map_err(|err| {
        CaptureError::Io(format!(
            "failed sending RESIZE command to QuickmoteMacCapture --encode: {err}"
        ))
    })?;
    stdin.flush().map_err(|err| {
        CaptureError::Io(format!(
            "failed flushing RESIZE command to QuickmoteMacCapture --encode: {err}"
        ))
    })
}

fn write_bitrate_command(
    stdin_shared: &Arc<Mutex<Option<Box<dyn Write + Send>>>>,
    current_bitrate: &Arc<AtomicU32>,
    bitrate_kbps: u32,
) -> Result<(), CaptureError> {
    if bitrate_kbps == 0 {
        return Err(CaptureError::InvalidConfig(
            "live bitrate_kbps must be greater than zero".into(),
        ));
    }
    let mut guard = stdin_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(stdin) = guard.as_mut() else {
        return Err(CaptureError::EndOfStream);
    };
    let cmd = format!("BITRATE {bitrate_kbps}\n");
    stdin.write_all(cmd.as_bytes()).map_err(|err| {
        CaptureError::Io(format!(
            "failed sending BITRATE command to QuickmoteMacCapture --encode: {err}"
        ))
    })?;
    stdin.flush().map_err(|err| {
        CaptureError::Io(format!(
            "failed flushing BITRATE command to QuickmoteMacCapture --encode: {err}"
        ))
    })?;
    current_bitrate.store(bitrate_kbps, Ordering::Relaxed);
    Ok(())
}

#[allow(dead_code)]
fn build_macos_encoded_args(config: &MacOsEncodedConfig) -> Vec<String> {
    let mut args = vec![
        "--encode".to_owned(),
        "--width".to_owned(),
        config.width.to_string(),
        "--height".to_owned(),
        config.height.to_string(),
        "--fps".to_owned(),
        config.fps.to_string(),
        "--codec".to_owned(),
        config
            .codec
            .map_or("auto", DirectVideoCodec::as_str)
            .to_owned(),
        "--bitrate-kbps".to_owned(),
        config.bitrate_kbps.to_string(),
        "--gop-size".to_owned(),
        config.gop_size.to_string(),
    ];
    if let Some(display_id) = config.display_id {
        args.push("--display-id".to_owned());
        args.push(display_id.to_string());
    }
    if let Some(window_id) = config.window_id {
        args.push("--window-id".to_owned());
        args.push(window_id.to_string());
    }
    let effective_scale_percent = if config.scale_percent == 0 {
        100
    } else {
        config.scale_percent
    };
    if effective_scale_percent < 100 {
        args.push("--scale-percent".to_owned());
        args.push(effective_scale_percent.to_string());
    }
    if let Some(max_frames) = config.max_frames {
        args.push("--frames".to_owned());
        args.push(max_frames.to_string());
    }
    if !config.show_cursor {
        args.push("--hide-cursor".to_owned());
    }
    if config.capture_audio {
        args.push("--audio".to_owned());
    }
    if config.fit_height_ultrawide {
        args.push("--fit-height-ultrawide".to_owned());
    }
    args
}

fn read_macos_encoded_frame<R: Read>(
    reader: &mut R,
    sequence: u64,
    audio_tx: Option<&SyncSender<EncodedAudioPacket>>,
) -> Result<EncodedCaptureFrame, CaptureError> {
    let io_error = |e: io::Error| CaptureError::Io(e.to_string());
    loop {
        let mut magic = [0u8; 4];
        let mut magic_read = 0usize;
        while magic_read < 4 {
            match reader.read(&mut magic[magic_read..]) {
                Ok(0) => {
                    if magic_read == 0 {
                        return Err(CaptureError::EndOfStream);
                    }
                    return Err(CaptureError::Io(format!(
                        "truncated macOS encoded packet magic: expected 4 bytes, got {magic_read}"
                    )));
                }
                Ok(n) => magic_read += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(io_error(err)),
            }
        }

        if &magic == ENCODED_AUDIO_MAGIC {
            let mut hdr = [0u8; ENCODED_AUDIO_HEADER_BYTES];
            reader.read_exact(&mut hdr).map_err(io_error)?;
            let payload_len = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
            let sample_rate_hz = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
            let channels = hdr[8];
            let codec = hdr[9];
            let _reserved = u16::from_be_bytes([hdr[10], hdr[11]]);

            if payload_len == 0 || payload_len > MAX_ENCODED_AUDIO_BYTES {
                return Err(CaptureError::Io(format!(
                    "invalid QMEA audio payload length: {payload_len}"
                )));
            }
            if !(1..=MAX_QMEA_AUDIO_CHANNELS).contains(&channels) {
                return Err(CaptureError::Io(format!(
                    "invalid QMEA audio channel count: {channels}"
                )));
            }

            let mut payload = vec![0u8; payload_len as usize];
            reader.read_exact(&mut payload).map_err(io_error)?;

            if codec == ENCODED_AUDIO_CODEC_OPUS && sample_rate_hz > 0 {
                if let Some(tx) = audio_tx {
                    let _ = tx.try_send(EncodedAudioPacket {
                        sample_rate_hz,
                        channels,
                        payload,
                    });
                }
            }
            continue;
        }

        return read_next_qmeh_frame(&mut magic.as_slice().chain(reader), sequence, u64::MAX);
    }
}

#[cfg(target_os = "macos")]
fn validate_macos_encoded_config(config: &MacOsEncodedConfig) -> Result<(), CaptureError> {
    if config.fps == 0 {
        return Err(CaptureError::InvalidConfig(
            "macOS encoded capture fps must be greater than zero".into(),
        ));
    }
    if config.bitrate_kbps == 0 {
        return Err(CaptureError::InvalidConfig(
            "macOS encoded capture bitrate_kbps must be greater than zero".into(),
        ));
    }
    if config.gop_size == 0 {
        return Err(CaptureError::InvalidConfig(
            "macOS encoded capture gop_size must be greater than zero".into(),
        ));
    }
    let effective_scale_percent = if config.scale_percent == 0 {
        100
    } else {
        config.scale_percent
    };
    if !(50..=100).contains(&effective_scale_percent) {
        return Err(CaptureError::InvalidConfig(format!(
            "macOS encoded capture scale_percent {effective_scale_percent} must be between 50 and 100"
        )));
    }
    if config.width > 0
        && config.height > 0
        && CapturePixelFormat::Nv12
            .bytes_per_frame(config.width, config.height)
            .is_none()
    {
        return Err(CaptureError::InvalidConfig(format!(
            "requested encoded dimensions {}x{} must be even and at least 2x2",
            config.width, config.height
        )));
    }
    Ok(())
}

impl EncodedFrameSource for MacOsEncodedCaptureSource {
    fn info(&self) -> &CaptureSourceInfo {
        &self.info
    }

    fn encoder_kind(&self) -> DirectEncoderKind {
        if self.hardware_accelerated {
            DirectEncoderKind::VideoToolbox
        } else {
            DirectEncoderKind::X264
        }
    }

    fn codec(&self) -> DirectVideoCodec {
        self.codec
    }

    fn initial_bitrate_kbps(&self) -> Option<u32> {
        Some(self.current_bitrate_kbps.load(Ordering::Relaxed))
    }

    fn next_encoded_frame(&mut self) -> Result<EncodedCaptureFrame, CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        if let Some(limit) = self.max_frames {
            if self.frames_emitted >= limit {
                self.stop();
                return Err(CaptureError::EndOfStream);
            }
        }

        let Some(reader) = self.reader.as_mut() else {
            self.stopped = true;
            return Err(CaptureError::EndOfStream);
        };

        let sequence = self.frames_emitted;
        match read_macos_encoded_frame(reader, sequence, self.audio_tx.as_ref()) {
            Ok(mut frame) => {
                let capture_us = frame.capture_duration_us();
                let encode_us = frame.encode_duration_us();
                let elapsed_us =
                    u64::try_from(self.start_instant.elapsed().as_micros()).unwrap_or(u64::MAX);
                let encode_done_us = elapsed_us.max(capture_us.saturating_add(encode_us));
                let encode_start_us = encode_done_us.saturating_sub(encode_us);
                let capture_done_us = encode_start_us;
                let capture_start_us = capture_done_us.saturating_sub(capture_us);

                frame.capture_start_us = capture_start_us;
                frame.capture_done_us = capture_done_us;
                frame.encode_start_us = encode_start_us;
                frame.encode_done_us = encode_done_us;

                self.frames_emitted = self.frames_emitted.saturating_add(1);
                Ok(frame)
            }
            Err(CaptureError::EndOfStream) => {
                self.stopped = true;
                drop(
                    self.stdin
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take(),
                );
                drop(self.audio_tx.take());
                drop(self.reader.take());
                if let Some(mut child) = self.child.take() {
                    let exit_code = child.wait().ok().and_then(|status| status.code());
                    let detail = self
                        .stderr_thread
                        .take()
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();
                    Err(classify_unexpected_bridge_eof_with_name(
                        "macOS encoded bridge",
                        exit_code,
                        &detail,
                    ))
                } else {
                    Err(CaptureError::EndOfStream)
                }
            }
            Err(err) => {
                self.stopped = true;
                drop(
                    self.stdin
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take(),
                );
                drop(self.audio_tx.take());
                drop(self.reader.take());
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let detail = self
                    .stderr_thread
                    .take()
                    .and_then(|h| h.join().ok())
                    .unwrap_or_default();
                let extra = detail
                    .lines()
                    .filter(|line| !line.starts_with("READY_ENCODED "))
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" | ");
                if extra.is_empty() {
                    Err(err)
                } else {
                    Err(CaptureError::Io(format!("{err} ({extra})")))
                }
            }
        }
    }

    fn request_keyframe(&mut self) -> Result<(), CaptureError> {
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        write_keyframe_command(&self.stdin)
    }

    fn request_resize(&mut self, width: u32, height: u32) -> Result<(), CaptureError> {
        if !self.is_single_window {
            return Err(CaptureError::BackendUnavailable(
                "fixed capture size".into(),
            ));
        }
        if self.stopped {
            return Err(CaptureError::EndOfStream);
        }
        write_resize_command(&self.stdin, width, height)
    }

    fn keyframe_trigger(&self) -> Option<Arc<dyn Fn() -> Result<(), CaptureError> + Send + Sync>> {
        let stdin_shared = Arc::clone(&self.stdin);
        Some(Arc::new(move || write_keyframe_command(&stdin_shared)))
    }

    fn bitrate_trigger(&self) -> Option<BitrateTrigger> {
        let stdin_shared = Arc::clone(&self.stdin);
        let current_bitrate = Arc::clone(&self.current_bitrate_kbps);
        Some(Arc::new(move |bitrate_kbps: u32| {
            write_bitrate_command(&stdin_shared, &current_bitrate, bitrate_kbps)
        }))
    }

    fn resize_trigger(&self) -> Option<ResizeTrigger> {
        if !self.is_single_window {
            return None;
        }
        let stdin_shared = Arc::clone(&self.stdin);
        Some(Arc::new(move |width: u32, height: u32| {
            write_resize_command(&stdin_shared, width, height)
        }))
    }

    fn stop_trigger(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let stdin_shared = Arc::clone(&self.stdin);
        Some(Arc::new(move || {
            if let Some(mut stdin) = stdin_shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = stdin.write_all(b"STOP\n");
                let _ = stdin.flush();
            }
        }))
    }

    fn take_audio_rx(&mut self) -> Option<Receiver<EncodedAudioPacket>> {
        self.audio_rx.take()
    }

    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            self.shutdown_child();
        }
    }
}

impl Drop for MacOsEncodedCaptureSource {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::frame::CaptureSourceKind;

    #[test]
    fn macos_encoded_source_reports_videotoolbox_encoder_kind_when_hardware_accelerated() {
        let info = CaptureSourceInfo {
            kind: CaptureSourceKind::MacOsScreenCaptureKit,
            width: 1920,
            height: 1080,
            fps: 60,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: "macos-display-1".to_string(),
            used_restore_token: false,
            display_picker_shown: false,
        };
        let src = MacOsEncodedCaptureSource::from_reader(
            info,
            DirectVideoCodec::Hevc,
            12_000,
            Box::new(Cursor::new(Vec::<u8>::new())),
            None,
        );
        assert_eq!(src.encoder_kind(), DirectEncoderKind::VideoToolbox);
        assert!(src.encoder_kind().is_hardware());
    }

    #[cfg(unix)]
    #[test]
    fn macos_encoded_source_error_path_kills_child_before_joining_stderr_thread() {
        use std::process::{Command, Stdio};

        // Spawn a long-lived child holding stderr open; if next_encoded_frame joins stderr_thread
        // before killing the child, this test would block for 30s.
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn sleep child");
        let mut stderr = child.stderr.take().expect("stderr pipe");
        let stderr_thread = thread::spawn(move || {
            let mut out = String::new();
            let _ = stderr.read_to_string(&mut out);
            out
        });

        let info = CaptureSourceInfo {
            kind: CaptureSourceKind::MacOsScreenCaptureKit,
            width: 1920,
            height: 1080,
            fps: 60,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: "macos-display-1".to_string(),
            used_restore_token: false,
            display_picker_shown: false,
        };
        // Truncated QMEH header triggers the `Err(err)` path in `next_encoded_frame`.
        let mut src = MacOsEncodedCaptureSource {
            info,
            ready: None,
            codec: DirectVideoCodec::Hevc,
            hardware_accelerated: true,
            is_single_window: false,
            current_bitrate_kbps: Arc::new(AtomicU32::new(12_000)),
            max_frames: None,
            frames_emitted: 0,
            stopped: false,
            start_instant: Instant::now(),
            reader: Some(Box::new(Cursor::new(b"QME".to_vec()))),
            stdin: Arc::new(Mutex::new(None)),
            child: Some(child),
            stderr_thread: Some(stderr_thread),
            audio_tx: None,
            audio_rx: None,
        };

        let started = Instant::now();
        let err = src
            .next_encoded_frame()
            .expect_err("truncated header must return error");
        assert!(matches!(err, CaptureError::Io(_)));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "error path must kill child before joining stderr_thread (elapsed={:?})",
            started.elapsed()
        );
    }

    #[test]
    fn macos_encoded_source_writes_resize_command_only_for_single_window_mode() {
        let shared = Arc::new(Mutex::new(Vec::<u8>::new()));
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let info = CaptureSourceInfo {
            kind: CaptureSourceKind::MacOsScreenCaptureKit,
            width: 1280,
            height: 720,
            fps: 60,
            pixel_format: CapturePixelFormat::Nv12,
            display_id: "macos-window-42".to_string(),
            used_restore_token: false,
            display_picker_shown: false,
        };
        let mut src = MacOsEncodedCaptureSource::from_reader(
            info,
            DirectVideoCodec::Hevc,
            12_000,
            Box::new(Cursor::new(Vec::new())),
            Some(Box::new(SharedBuf(Arc::clone(&shared)))),
        );
        assert!(src.resize_trigger().is_none());
        assert!(src.request_resize(900, 600).is_err());

        src.is_single_window = true;
        let trigger = src
            .resize_trigger()
            .expect("single-window source exposes resize_trigger");
        trigger(960, 640).expect("resize trigger writes command");
        src.request_resize(1100, 700)
            .expect("request_resize writes command");
        assert!(trigger(32, 32).is_err(), "tiny dimensions must be rejected");
        let written = String::from_utf8(shared.lock().unwrap().clone()).unwrap();
        assert_eq!(written, "RESIZE 960 640\nRESIZE 1100 700\n");
    }

    #[test]
    fn macos_encoded_cli_args_include_audio_flag_only_when_enabled() {
        let desktop_cfg = MacOsEncodedConfig::default();
        assert!(!desktop_cfg.capture_audio);
        let desktop_args = build_macos_encoded_args(&desktop_cfg);
        assert!(
            !desktop_args.iter().any(|arg| arg == "--audio"),
            "desktop default must omit --audio: {desktop_args:?}"
        );

        let app_cfg = MacOsEncodedConfig {
            window_id: Some(42),
            capture_audio: true,
            ..MacOsEncodedConfig::default()
        };
        let app_args = build_macos_encoded_args(&app_cfg);
        assert!(
            app_args.iter().any(|arg| arg == "--audio"),
            "capture_audio=true must include --audio: {app_args:?}"
        );
    }

    #[test]
    fn parse_macos_check_app_and_terminate_json_handles_all_cases() {
        let running = parse_macos_check_app_json(
            r#"{"pids":[4242,4243],"running":true,"window_count":2}"#,
        )
        .expect("parse running app state");
        assert!(running.running);
        assert_eq!(running.pids, vec![4242, 4243]);
        assert_eq!(running.window_count, 2);

        let stopped =
            parse_macos_check_app_json(r#"{"pids":[],"running":false,"window_count":0}"#)
                .expect("parse stopped app state");
        assert!(!stopped.running);
        assert!(stopped.pids.is_empty());
        assert_eq!(stopped.window_count, 0);

        assert!(parse_macos_check_app_json("{}").is_none());
        assert!(parse_macos_terminate_app_json(r#"{"terminated":true}"#));
        assert!(!parse_macos_terminate_app_json(r#"{"terminated":false}"#));
        assert!(!parse_macos_terminate_app_json("{}"));
    }
}
