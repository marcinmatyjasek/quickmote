//! macOS `ScreenCaptureKit` host capture bridge (`QMMC` wire protocol and [`FrameSource`] seam).
//!
//! Spawns the native Swift `QuickmoteMacCapture` helper binary, negotiates startup state over
//! newline-delimited `stderr` control messages (`READY ...` / `ERROR ...`), and streams raw
//! tightly packed BGRA8 or NV12 frames framed with the 41-byte big-endian `QMMC` header over
//! `stdout`.

use std::env;
use std::io::{self, Read};
#[cfg(target_os = "macos")]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Child;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use crate::frame::CaptureSourceKind;
use crate::frame::{
    CaptureError, CapturePixelFormat, CaptureSourceInfo, CapturedFrame, FrameSource,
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
    /// Optional hard limit on total frames emitted before returning [`CaptureError::EndOfStream`].
    pub max_frames: Option<u64>,
    /// Optional explicit path to the `QuickmoteMacCapture` executable.
    pub capture_bin: Option<PathBuf>,
    /// Handshake startup timeout in seconds (`0` defaults to 15 seconds).
    pub start_timeout_secs: u64,
    /// Whether to embed the macOS host cursor inside captured video frames (`false` passes
    /// `--hide-cursor` for 0 ms client-side local cursor rendering).
    pub show_cursor: bool,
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
            max_frames: None,
            capture_bin: None,
            start_timeout_secs: DEFAULT_START_TIMEOUT_SECS,
            show_cursor: true,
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

        return Err(match code {
            "permission_denied" => CaptureError::PermissionDenied(detail),
            "session_locked" => CaptureError::SessionLocked(detail),
            "no_display" => CaptureError::HeadlessNoVirtualOutput(detail),
            "backend_unavailable" => CaptureError::BackendUnavailable(detail),
            "invalid_config" => CaptureError::InvalidConfig(detail),
            other => {
                CaptureError::BackendUnavailable(format!("unknown error code `{other}`: {detail}"))
            }
        });
    }

    Err(CaptureError::BackendUnavailable(format!(
        "unexpected QuickmoteMacCapture control line: {trimmed}"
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
                reader: Some(Box::new(BufReader::new(stdout))),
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
