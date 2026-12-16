//! Linux desktop capture command planners (PipeWire/GStreamer and X11/FFmpeg)
//! and explicit session-state strategy selection.

use crate::frame::{CaptureError, CapturePixelFormat, CaptureSourceKind};

/// Executable external command specification for a Linux desktop capture pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureCommandPlan {
    /// Executable program name (e.g., `"gst-launch-1.0"` or `"ffmpeg"`).
    pub program: String,
    /// Exact CLI argument vector passed to `program`.
    pub args: Vec<String>,
    /// Capture source kind represented by this plan.
    pub kind: CaptureSourceKind,
    /// Human-readable summary of the pipeline.
    pub description: String,
}

/// Snapshot of Linux graphical session state used to select a capture strategy
/// or return an explicit diagnostic error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxSessionContext {
    /// Session type string (e.g., `"wayland"`, `"x11"`, or `"tty"`).
    pub session_type: String,
    /// Whether the active desktop session is currently locked.
    pub is_locked: bool,
    /// Whether an active logged-in graphical user session exists.
    pub has_active_user_session: bool,
    /// Number of connected physical or active display outputs.
    pub connected_displays: usize,
    /// Whether `xdg-desktop-portal` ScreenCast is available on the session bus.
    pub portal_available: bool,
    /// Whether PipeWire is running and reachable.
    pub pipewire_available: bool,
    /// Whether the compositor supports creating a headless virtual monitor.
    pub virtual_monitor_supported: bool,
    /// Active X11 `DISPLAY` environment value, if present.
    pub x11_display: Option<String>,
}

/// Builds a `gst-launch-1.0` command plan reading raw frames from a PipeWire ScreenCast node.
pub fn build_pipewire_gstreamer_plan(
    node_id: u32,
    width: u32,
    height: u32,
    fps: u32,
    pixel_format: CapturePixelFormat,
) -> Result<CaptureCommandPlan, CaptureError> {
    if node_id == 0 {
        return Err(CaptureError::InvalidConfig(
            "PipeWire node_id must be greater than zero".into(),
        ));
    }
    validate_stream_params(width, height, fps, pixel_format)?;

    let gst_format = match pixel_format {
        CapturePixelFormat::Bgra8 => "BGRA",
        CapturePixelFormat::Rgb24 => "RGB",
        CapturePixelFormat::Nv12 => "NV12",
    };

    let caps =
        format!("video/x-raw,format={gst_format},width={width},height={height},framerate={fps}/1");

    Ok(CaptureCommandPlan {
        program: "gst-launch-1.0".into(),
        args: vec![
            "-q".into(),
            "pipewiresrc".into(),
            format!("path={node_id}"),
            "!".into(),
            "videoconvert".into(),
            "!".into(),
            caps,
            "!".into(),
            "fdsink".into(),
            "fd=1".into(),
        ],
        kind: CaptureSourceKind::WaylandPortalPipeWire,
        description: format!(
            "PipeWire node {node_id} via GStreamer ({width}x{height}@{fps} {pixel_format})"
        ),
    })
}

/// Builds an `ffmpeg -f x11grab` command plan emitting raw frames to stdout (`pipe:1`).
pub fn build_x11grab_ffmpeg_plan(
    display: &str,
    width: u32,
    height: u32,
    fps: u32,
    pixel_format: CapturePixelFormat,
) -> Result<CaptureCommandPlan, CaptureError> {
    if display.trim().is_empty()
        || display
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(CaptureError::InvalidConfig(format!(
            "invalid X11 display identifier '{display}'"
        )));
    }
    validate_stream_params(width, height, fps, pixel_format)?;

    let ffmpeg_pix_fmt = match pixel_format {
        CapturePixelFormat::Bgra8 => "bgra",
        CapturePixelFormat::Rgb24 => "rgb24",
        CapturePixelFormat::Nv12 => "nv12",
    };

    Ok(CaptureCommandPlan {
        program: "ffmpeg".into(),
        args: vec![
            "-hide_banner".into(),
            "-loglevel".into(),
            "error".into(),
            "-f".into(),
            "x11grab".into(),
            "-framerate".into(),
            fps.to_string(),
            "-video_size".into(),
            format!("{width}x{height}"),
            "-i".into(),
            display.to_owned(),
            "-pix_fmt".into(),
            ffmpeg_pix_fmt.into(),
            "-f".into(),
            "rawvideo".into(),
            "pipe:1".into(),
        ],
        kind: CaptureSourceKind::X11Grab,
        description: format!(
            "X11 display {display} via FFmpeg x11grab ({width}x{height}@{fps} {pixel_format})"
        ),
    })
}

/// Selects the appropriate Linux desktop capture strategy for `ctx`, or returns
/// an explicit [`CaptureError`] when session state prevents capture.
pub fn select_linux_capture_strategy(
    ctx: &LinuxSessionContext,
) -> Result<CaptureSourceKind, CaptureError> {
    if !ctx.has_active_user_session {
        return Err(CaptureError::NoActiveSession(
            "no active logged-in graphical user session (e.g., login greeter or post-reboot)"
                .into(),
        ));
    }

    if ctx.is_locked {
        return Err(CaptureError::SessionLocked(
            "active desktop session is locked; capture requires an unlocked session".into(),
        ));
    }

    match ctx.session_type.trim().to_ascii_lowercase().as_str() {
        "wayland" => {
            if !ctx.portal_available {
                return Err(CaptureError::BackendUnavailable(
                    "xdg-desktop-portal ScreenCast service is unavailable".into(),
                ));
            }
            if !ctx.pipewire_available {
                return Err(CaptureError::BackendUnavailable(
                    "PipeWire daemon is unavailable for Wayland capture".into(),
                ));
            }
            if ctx.connected_displays > 0 {
                Ok(CaptureSourceKind::WaylandPortalPipeWire)
            } else if ctx.virtual_monitor_supported {
                Ok(CaptureSourceKind::HeadlessVirtual)
            } else {
                Err(CaptureError::HeadlessNoVirtualOutput(
                    "Wayland session has 0 connected displays and no virtual monitor support"
                        .into(),
                ))
            }
        }
        "x11" => {
            let has_display = ctx
                .x11_display
                .as_deref()
                .is_some_and(|d| !d.trim().is_empty());
            if !has_display {
                return Err(CaptureError::BackendUnavailable(
                    "X11 session has no DISPLAY configured".into(),
                ));
            }
            if ctx.connected_displays > 0 {
                Ok(CaptureSourceKind::X11Grab)
            } else if ctx.virtual_monitor_supported {
                Ok(CaptureSourceKind::HeadlessVirtual)
            } else {
                Err(CaptureError::HeadlessNoVirtualOutput(
                    "X11 session has 0 connected displays and no virtual output configured".into(),
                ))
            }
        }
        other => Err(CaptureError::BackendUnavailable(format!(
            "unsupported Linux session type '{other}'"
        ))),
    }
}

fn validate_stream_params(
    width: u32,
    height: u32,
    fps: u32,
    pixel_format: CapturePixelFormat,
) -> Result<(), CaptureError> {
    if fps == 0 {
        return Err(CaptureError::InvalidConfig(
            "capture fps must be greater than zero".into(),
        ));
    }
    if pixel_format.bytes_per_frame(width, height).is_none() {
        return Err(CaptureError::InvalidConfig(format!(
            "dimensions {width}x{height} are invalid for pixel format {pixel_format}"
        )));
    }
    Ok(())
}
