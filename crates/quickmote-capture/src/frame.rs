//! Core capture data structures, error taxonomy, and [`FrameSource`] trait seam.

use std::error::Error;
use std::fmt;

/// Pixel layout of captured desktop frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CapturePixelFormat {
    /// 32-bit little-endian BGRA (4 bytes per pixel).
    Bgra8,
    /// 24-bit packed RGB (3 bytes per pixel).
    Rgb24,
    /// 4:2:0 semi-planar YUV (full-res Y plane + interleaved half-res UV plane).
    Nv12,
}

impl CapturePixelFormat {
    /// Returns the exact byte size of a single frame with the given dimensions,
    /// or `None` if dimensions are zero, incompatible with chroma subsampling,
    /// or overflow `usize`.
    pub fn bytes_per_frame(self, width: u32, height: u32) -> Option<usize> {
        if width == 0 || height == 0 {
            return None;
        }
        let w = usize::try_from(width).ok()?;
        let h = usize::try_from(height).ok()?;
        match self {
            Self::Bgra8 => w.checked_mul(h)?.checked_mul(4),
            Self::Rgb24 => w.checked_mul(h)?.checked_mul(3),
            Self::Nv12 => {
                if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
                    return None;
                }
                let y_plane = w.checked_mul(h)?;
                let uv_plane = w.checked_mul(h / 2)?;
                y_plane.checked_add(uv_plane)
            }
        }
    }

    /// Returns a stable lowercase identifier for this pixel format.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Bgra8 => "bgra8",
            Self::Rgb24 => "rgb24",
            Self::Nv12 => "nv12",
        }
    }
}

impl fmt::Display for CapturePixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Capture backend category used to produce frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureSourceKind {
    /// Deterministic in-process test pattern generator.
    Synthetic,
    /// Wayland `xdg-desktop-portal` ScreenCast + PipeWire stream.
    WaylandPortalPipeWire,
    /// X11 screen grabber (`x11grab`).
    X11Grab,
    /// Headless virtual monitor output.
    HeadlessVirtual,
    /// Linux isolated single-app kiosk session (`Xvfb` + `weston --shell=kiosk` + `ximagesrc`).
    LinuxIsolatedKiosk,
    /// macOS `ScreenCaptureKit` (`SCStream`) host capture bridge.
    MacOsScreenCaptureKit,
}

impl CaptureSourceKind {
    /// Returns a stable hyphenated identifier for this capture source kind.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Synthetic => "synthetic",
            Self::WaylandPortalPipeWire => "wayland-portal-pipewire",
            Self::X11Grab => "x11grab",
            Self::HeadlessVirtual => "headless-virtual",
            Self::LinuxIsolatedKiosk => "linux-isolated-kiosk",
            Self::MacOsScreenCaptureKit => "macos-screencapturekit",
        }
    }
}

impl fmt::Display for CaptureSourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata describing an active capture source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSourceInfo {
    /// Capture backend kind.
    pub kind: CaptureSourceKind,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Target capture frame rate in frames per second.
    pub fps: u32,
    /// Pixel format produced by this source.
    pub pixel_format: CapturePixelFormat,
    /// Display or stream identifier.
    pub display_id: String,
    /// Whether this capture session reused a persisted portal restore token.
    pub used_restore_token: bool,
    /// Whether an interactive OS display picker was shown to establish capture.
    pub display_picker_shown: bool,
}

/// A single captured raw frame with monotonic microsecond timing marks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFrame {
    /// Zero-based monotonically increasing frame sequence number.
    pub sequence: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Pixel layout of [`Self::data`].
    pub pixel_format: CapturePixelFormat,
    /// Monotonic microsecond timestamp when capture of this frame began.
    pub capture_start_us: u64,
    /// Monotonic microsecond timestamp when capture of this frame completed.
    pub capture_done_us: u64,
    /// Raw pixel payload sized according to [`CapturePixelFormat::bytes_per_frame`].
    pub data: Vec<u8>,
}

impl CapturedFrame {
    /// Returns the elapsed capture duration in microseconds, saturating at zero.
    pub const fn capture_duration_us(&self) -> u64 {
        self.capture_done_us.saturating_sub(self.capture_start_us)
    }
}

/// Structured error type for desktop capture configuration, session state,
/// portal permissions, and stream I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureError {
    /// Caller supplied invalid capture configuration or arguments.
    InvalidConfig(String),
    /// The host desktop session is currently locked.
    SessionLocked(String),
    /// No active graphical user session exists (e.g., post-reboot login screen).
    NoActiveSession(String),
    /// Capture permission was denied or cancelled by the user or portal.
    PermissionDenied(String),
    /// Host is headless (no connected monitors) and has no virtual output available.
    HeadlessNoVirtualOutput(String),
    /// Persisted ScreenCast restore token was rejected or expired by the portal.
    RestoreTokenRejected(String),
    /// Required capture backend (portal, PipeWire, X11 display, etc.) is unavailable.
    BackendUnavailable(String),
    /// Requested capture source is not supported on the current operating system or platform.
    UnsupportedPlatform(String),
    /// Capture source reached its configured frame limit or was stopped.
    EndOfStream,
    /// Underlying filesystem or process I/O error.
    Io(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid capture configuration: {msg}"),
            Self::SessionLocked(msg) => write!(f, "desktop session is locked: {msg}"),
            Self::NoActiveSession(msg) => write!(f, "no active graphical user session: {msg}"),
            Self::PermissionDenied(msg) => write!(f, "capture permission denied: {msg}"),
            Self::HeadlessNoVirtualOutput(msg) => {
                write!(f, "headless host without virtual monitor support: {msg}")
            }
            Self::RestoreTokenRejected(msg) => {
                write!(f, "portal restore_token rejected or expired: {msg}")
            }
            Self::BackendUnavailable(msg) => write!(f, "capture backend unavailable: {msg}"),
            Self::UnsupportedPlatform(msg) => write!(f, "unsupported capture platform: {msg}"),
            Self::EndOfStream => write!(f, "capture source reached end of stream"),
            Self::Io(msg) => write!(f, "capture I/O error: {msg}"),
        }
    }
}

impl Error for CaptureError {}

/// Synchronous pull-based seam for desktop and synthetic frame sources.
pub trait FrameSource {
    /// Returns static metadata describing this capture source.
    fn source_info(&self) -> &CaptureSourceInfo;

    /// Captures and returns the next frame, or [`CaptureError::EndOfStream`] once finished.
    fn next_frame(&mut self) -> Result<CapturedFrame, CaptureError>;

    /// Stops capture; subsequent calls to [`Self::next_frame`] return [`CaptureError::EndOfStream`].
    fn stop(&mut self);
}
